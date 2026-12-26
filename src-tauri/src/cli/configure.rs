//! `pr-review-orchestrator configure`: a tela de Configurações pelo terminal, para o servidor.

use std::net::IpAddr;

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::bitbucket::{self, client::Client};
use crate::error::AppResult;
use crate::hosting::{Kind, Provider};
use crate::review::budget;
use crate::secrets::{self, EnvFileStore, SecretKind, SecretStore};
use crate::{db, github};

const USAGE: &str = "\
uso: pr-review-orchestrator configure [opções]

Grava só o que for passado e confere o acesso aos provedores. Sem opções, mostra o que está salvo.

  --email <e>             email da conta Atlassian
  --workspace <w>         workspace do Bitbucket
  --bitbucket-repos <l>   repositórios do Bitbucket, separados por vírgula
  --github-repos <l>      repositórios do GitHub (owner/repo), separados por vírgula
  --github-auth <m>       token (cofre ou variável) ou gh (GitHub CLI)
  --repos-root <pasta>    pasta dos clones locais
  --jira-site <site>      ex.: empresa.atlassian.net
  --scope <s>             mine (PRs da sua conta) ou all (todos os PRs abertos)
  --webhook-port <n>      porta do serve
  --webhook-bind <ip>     endereço do serve
  --daily-budget <usd>    teto de gasto por dia do que começa sozinho (padrão 50; 0 tira o teto)
  --repo-daily-budget <usd>  o mesmo, por repositório (padrão: sem teto)
  --no-check              não confere o acesso aos provedores

Os tokens vêm do cofre, de CRIVO_SECRET_BITBUCKET_TOKEN(_FILE), de CRIVO_SECRET_GITHUB_TOKEN(_FILE)
ou de credencial do systemd; nunca por opção, que ficaria no histórico do shell.

saída: 0 ok, 1 um provedor recusou, 2 erro de uso.";

const KEYS: [&str; 12] = [
    "bitbucket.email", "bitbucket.workspace", "bitbucket.repos", "github.repos", "github.auth_mode",
    "repos.root", "jira.site", "sync.scope", "webhook.port", "webhook.bind", budget::DAILY, budget::REPO_DAILY,
];

#[derive(Debug, Default, PartialEq)]
struct Args {
    set: Vec<(&'static str, Value)>,
    no_check: bool,
}

fn list(v: &str) -> Vec<&str> {
    v.split(',').map(str::trim).filter(|s| !s.is_empty()).collect()
}

fn usd(opt: &str, v: &str) -> Result<Value, String> {
    let n = v.replace(',', ".").parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0);
    n.map(|n| json!(n)).ok_or_else(|| format!("{opt} precisa de um valor em dólares, não {v}"))
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv.iter();
    while let Some(opt) = it.next() {
        if opt == "--no-check" {
            a.no_check = true;
            continue;
        }
        let v = it.next().map(|v| v.trim()).ok_or_else(|| format!("{opt} precisa de um valor"))?;
        let one_of = |ok: &[&str]| {
            if ok.contains(&v) { Ok(json!(v)) } else { Err(format!("{opt} aceita {}, não {v}", ok.join(" ou "))) }
        };
        a.set.push(match opt.as_str() {
            "--email" => ("bitbucket.email", json!(v)),
            "--workspace" => ("bitbucket.workspace", json!(v)),
            "--bitbucket-repos" => ("bitbucket.repos", json!(list(v))),
            "--github-repos" => {
                let repos = json!(list(v));
                github::configured_repos(Some(repos.clone())).map_err(|e| e.to_string())?;
                ("github.repos", repos)
            }
            "--github-auth" => ("github.auth_mode", one_of(&["token", "gh"])?),
            "--repos-root" => ("repos.root", json!(v)),
            "--jira-site" => ("jira.site", json!(v)),
            "--scope" => ("sync.scope", one_of(&["mine", "all"])?),
            "--webhook-port" => {
                let port = v.parse::<u16>().ok().filter(|p| *p > 0);
                ("webhook.port", json!(port.ok_or_else(|| format!("{opt} precisa de 1 a 65535, não {v}"))?))
            }
            "--webhook-bind" => {
                let ip: IpAddr = v.parse().map_err(|_| format!("{opt} precisa de um IP, não {v}"))?;
                ("webhook.bind", json!(ip.to_string()))
            }
            "--daily-budget" => (budget::DAILY, usd(opt, v)?),
            "--repo-daily-budget" => (budget::REPO_DAILY, usd(opt, v)?),
            other => return Err(format!("argumento desconhecido: {other}")),
        });
    }
    Ok(a)
}

pub fn run(argv: &[String]) -> i32 {
    if argv.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return 0;
    }
    let a = match parse(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return 2;
        }
    };
    let result = open().and_then(|conn| {
        for (key, value) in &a.set {
            db::set_setting(&conn, key, value)?;
        }
        show(&conn)?;
        Ok(conn)
    });
    let conn = match result {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if a.no_check || a.set.is_empty() {
        return 0;
    }
    tauri::async_runtime::block_on(check(conn))
}

/// Abre o banco do app, criando-o na primeira vez (pasta só do usuário).
fn open() -> AppResult<Connection> {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::data_dir_headless();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    db::open(&dir.join("app.db"))
}

fn show(conn: &Connection) -> AppResult<()> {
    for key in KEYS {
        if let Some(v) = db::get_setting(conn, key)? {
            println!("{key} = {v}");
        }
    }
    Ok(())
}

async fn check(conn: Connection) -> i32 {
    let store = EnvFileStore::new();
    let kinds = Provider::configured(&conn).unwrap_or_default();
    if kinds.is_empty() {
        println!("nenhum provedor configurado");
    }
    let mut code = 0;
    for kind in kinds {
        let done = match kind {
            Kind::Bitbucket => check_bitbucket(&conn, &store).await,
            Kind::Github => check_github(&conn, &store).await,
        };
        match done {
            Ok(who) => println!("{}: ok, como {who}", kind.name()),
            Err(e) => {
                eprintln!("{}: {e}", kind.name());
                code = 1;
            }
        }
    }
    code
}

async fn check_bitbucket(conn: &Connection, store: &dyn SecretStore) -> AppResult<String> {
    let (email, workspace) = bitbucket::account_settings(conn)?;
    let token = store.get(&SecretKind::Bitbucket.account())?.ok_or_else(|| {
        crate::error::AppError::Invalid("sem token (CRIVO_SECRET_BITBUCKET_TOKEN_FILE ou o cofre)".into())
    })?;
    let account = bitbucket::validate(&Client::new(&email, &token)?, &workspace).await?;
    secrets::register(conn, SecretKind::Bitbucket)?;
    bitbucket::record_validation(conn, &account)?;
    Ok(email)
}

async fn check_github(conn: &Connection, store: &dyn SecretStore) -> AppResult<String> {
    let mode = db::get_setting(conn, "github.auth_mode")?.and_then(|v| v.as_str().map(str::to_owned));
    let token = github::token(mode.as_deref().unwrap_or("gh"), store).await?;
    let user: github::User = github::Api::new(token)?.get("/user").await?;
    Ok(user.login)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn listas_e_opcoes() {
        let a = parse(&args(&["--github-repos", "acme/site, acme/api", "--scope", "all", "--no-check"])).unwrap();
        assert!(a.no_check);
        assert_eq!(a.set, [("github.repos", json!(["acme/site", "acme/api"])), ("sync.scope", json!("all"))]);
    }

    #[test]
    fn valores_invalidos_sao_recusados() {
        for bad in [
            vec!["--scope", "tudo"], vec!["--webhook-port", "0"], vec!["--webhook-bind", "localhost"],
            vec!["--github-repos", "sem-dono"], vec!["--github-auth", "senha"], vec!["--email"], vec!["--token", "x"],
        ] {
            assert!(parse(&args(&bad)).is_err(), "{bad:?}");
        }
    }
}
