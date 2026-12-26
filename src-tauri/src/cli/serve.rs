//! `pr-review-orchestrator serve`: recebe os webhooks do Bitbucket Cloud e do GitHub em `POST /webhook`.
//!
//! - PR criado ou atualizado: revisa a task inteira e publica o resultado no PR
//!   (`webhook::review_job`);
//! - comentário dirigido ao usuário do token: responde pelo chat do review
//!   (`webhook::comment_job`).
//!
//! Um processo só mexe no banco: o `serve` pega a mesma trava do `review-open`
//! (`review-open.lock`) e não sobe com a janela do app aberta. Ctrl+C ou SIGTERM param de
//! aceitar eventos, cancelam os reviews e as respostas em andamento, esperam os `claude`
//! saírem e removem os worktrees, como o `-p`.

use std::io::{BufRead, IsTerminal, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rusqlite::Connection;

use super::{STOP, cli_host, install_signals, set_assets_from_exe};
use crate::db;
use crate::review::{self, CliHost, Host};
use crate::secrets::{KeyringStore, SecretStore};
use crate::webhook::receiver::{self, End, Log};
use crate::webhook::review_job::{Config, MAX_PARALLEL_LIMIT};
use crate::webhook::SECRET_ACCOUNT;

const USAGE: &str = "\
uso: pr-review-orchestrator serve [opções]

Recebe os webhooks do Bitbucket Cloud e do GitHub em POST /webhook. PR criado ou atualizado: revisa a
task inteira e publica no PR os bugs e as melhorias. Comentário que
responde ou menciona o usuário do token: responde pelo chat do review.

Antes, grave o segredo do webhook (o mesmo cadastrado no provedor):
  pr-review-orchestrator serve --set-secret      (lê o segredo da entrada padrão)

opções (valem sobre webhook.port, webhook.bind e webhook.max_parallel das configurações):
  --port <n>          porta (padrão: 80)
  --bind <ip>         endereço (padrão: 0.0.0.0)
  --max-parallel <n>  PRs ao mesmo tempo, somando reviews e respostas (1 a 32; padrão: 5)
  --set-secret        grava o segredo do webhook no cofre e sai
  -h, --help          mostra esta ajuda

Não sobe com a janela do app aberta (sai com 1) nem com outro serve ou review-open rodando
(sai com 75). Enquanto o serve está no ar, ele segura o review-open.lock: o review-open do cron
sai na hora sem fazer nada (a rodada de recuperação só vale com o serve parado). A porta 80
precisa de permissão: setcap cap_net_bind_service=+ep no binário ou a unit do systemd com
AmbientCapabilities=CAP_NET_BIND_SERVICE.

saída: 0 parada normal, 1 erro de execução (inclusive o receptor HTTP parar sozinho), 2 erro de
uso ou de configuração, 75 trava ocupada (outro serve ou review-open; o systemd tenta de novo),
130 sinal (Ctrl+C ou SIGTERM).";

const DEFAULT_PORT: u16 = 80;
/// `EX_TEMPFAIL` do sysexits: a trava está ocupada agora; o `Restart=on-failure` tenta de novo.
const EX_TEMPFAIL: i32 = 75;
const DEFAULT_BIND: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
const TICK: Duration = Duration::from_millis(200);

#[derive(Debug, Default, PartialEq)]
struct Args {
    port: Option<u16>,
    bind: Option<IpAddr>,
    max_parallel: Option<usize>,
    set_secret: bool,
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} precisa de um valor"));
        match arg.as_str() {
            "--port" => {
                let v = value(arg)?;
                let p: u16 = v.parse().ok().filter(|p| *p > 0).ok_or_else(|| format!("--port precisa de um número de 1 a 65535, não {v}"))?;
                a.port = Some(p);
            }
            "--bind" => {
                let v = value(arg)?;
                a.bind = Some(v.parse().map_err(|_| format!("--bind precisa de um endereço IP (ex.: 127.0.0.1), não {v}"))?);
            }
            "--max-parallel" => {
                let v = value(arg)?;
                let n: usize = v
                    .parse()
                    .ok()
                    .filter(|n| (1..=MAX_PARALLEL_LIMIT).contains(n))
                    .ok_or_else(|| format!("--max-parallel precisa de um número de 1 a {MAX_PARALLEL_LIMIT}, não {v}"))?;
                a.max_parallel = Some(n);
            }
            "--set-secret" => a.set_secret = true,
            other => return Err(format!("argumento desconhecido: {other}")),
        }
    }
    if a.set_secret && (a.port.is_some() || a.bind.is_some() || a.max_parallel.is_some()) {
        return Err("--set-secret não combina com outras opções".into());
    }
    Ok(a)
}

fn exit_code(end: End) -> i32 {
    match end {
        End::Stopped => 130,
        End::ServerDied => 1,
    }
}

/// Resultado da trava: o `File` dela, ou o código de saída e a mensagem.
fn lock_outcome<T>(r: Result<Option<T>, String>) -> Result<T, (i32, String)> {
    match r {
        Ok(Some(l)) => Ok(l),
        Ok(None) => Err((
            EX_TEMPFAIL,
            "outro serve (ou um review-open) segura o review-open.lock; saindo (código 75, o systemd tenta de novo)".into(),
        )),
        Err(e) => Err((1, e)),
    }
}

/// A janela do app está aberta? (`app.pid` na pasta de dados com o processo vivo e deste
/// programa.)
pub(super) fn app_open(dir: &Path) -> bool {
    review::pid_alive(&dir.join(crate::APP_PID_FILE))
}

/// Endereço, porta e configuração dos jobs: as flags valem sobre `settings`.
#[derive(Debug, PartialEq)]
struct Setup {
    addr: SocketAddr,
    cfg: Config,
}

fn setup(conn: &Connection, a: &Args) -> Result<Setup, String> {
    let get = |k: &str| db::get_setting(conn, k).map_err(|e| format!("não li {k}: {e}"));
    let port = match (a.port, get("webhook.port")?) {
        (Some(p), _) => p,
        (None, None) => DEFAULT_PORT,
        (None, Some(v)) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|p| *p > 0)
            .ok_or_else(|| format!("webhook.port inválido nas configurações: {v}"))?,
    };
    let bind = match (a.bind, get("webhook.bind")?) {
        (Some(b), _) => b,
        (None, None) => DEFAULT_BIND,
        (None, Some(v)) => v
            .as_str()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| format!("webhook.bind inválido nas configurações: {v}"))?,
    };
    let mut cfg = Config::load(conn).map_err(|e| format!("não li as configurações do webhook: {e}"))?;
    if let Some(n) = a.max_parallel {
        cfg.max_parallel = n;
    }
    Ok(Setup { addr: SocketAddr::new(bind, port), cfg })
}

/// Lê o segredo da entrada padrão (sem eco no terminal) e grava no cofre.
fn set_secret() -> i32 {
    let secret = match read_secret() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("não consegui ler o segredo: {e}");
            return 1;
        }
    };
    let secret = secret.trim();
    if secret.is_empty() {
        eprintln!("segredo vazio; nada gravado");
        return 2;
    }
    match KeyringStore.set(SECRET_ACCOUNT, secret) {
        Ok(()) => {
            eprintln!("segredo do webhook gravado no cofre");
            0
        }
        Err(e) => {
            eprintln!(
                "não consegui gravar o segredo no cofre: {e}\n\
                 Sem cofre do sistema, forneça o segredo sem gravá-lo: CRIVO_SECRET_WEBHOOK_SECRET_FILE (arquivo \
                 com modo 600), CRIVO_SECRET_WEBHOOK_SECRET ou uma credencial do systemd chamada \
                 \"webhook-secret\" (LoadCredential=)"
            );
            1
        }
    }
}

fn read_secret() -> std::io::Result<String> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        let mut s = String::new();
        stdin.lock().read_to_string(&mut s)?;
        return Ok(s);
    }
    eprint!("segredo do webhook (não aparece na tela): ");
    let fd = libc::STDIN_FILENO;
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    let echo_off = unsafe { libc::tcgetattr(fd, &mut old) } == 0 && {
        let mut t = old;
        t.c_lflag &= !libc::ECHO;
        let r = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) };
        r == 0
    };
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if echo_off {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
    }
    eprintln!();
    read.map(|_| line)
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
    if a.set_secret {
        return set_secret();
    }
    let _lock = match lock_outcome(super::open::take_lock()) {
        Ok(l) => l,
        Err((code, msg)) => {
            eprintln!("{msg}");
            return code;
        }
    };
    let dir = crate::data_dir_headless();
    if app_open(&dir) {
        eprintln!("a janela do app está aberta; feche-a antes de subir o serve (os dois mexeriam no mesmo banco)");
        return 1;
    }
    let s = {
        let db_path = dir.join("app.db");
        if !db_path.exists() {
            eprintln!("banco não encontrado em {}; rode `pr-review-orchestrator configure`", db_path.display());
            return 2;
        }
        let read = db::open(&db_path).map_err(|e| format!("erro ao abrir o banco: {e}")).and_then(|c| setup(&c, &a));
        match read {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    set_assets_from_exe();
    let cli = match cli_host(false, s.cfg.max_parallel) {
        Ok(c) => c,
        Err(code) => return code,
    };
    match cli.state.db.lock() {
        Ok(conn) => {
            if let Err(e) = review::mark_interrupted(&conn) {
                eprintln!("não consegui marcar as execuções interrompidas: {e}");
                return 1;
            }
        }
        Err(_) => {
            eprintln!("banco indisponível");
            return 1;
        }
    }
    install_signals();
    tauri::async_runtime::block_on(main(cli, s))
}

/// Tamanho mínimo do segredo, o mesmo da tela.
use crate::webhook::control::MIN_SECRET;

fn webhook_secret(cli: &CliHost) -> Result<String, String> {
    cli.state
        .secrets
        .get(SECRET_ACCOUNT)
        .map_err(|e| format!("não consegui ler o segredo do webhook: {e}"))?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            "o segredo do webhook não está configurado; grave no cofre com: pr-review-orchestrator serve --set-secret, \
             ou informe por CRIVO_SECRET_WEBHOOK_SECRET_FILE, CRIVO_SECRET_WEBHOOK_SECRET ou uma credencial do systemd \
             \"webhook-secret\""
                .into()
        })
}

async fn wait_stop() {
    while !STOP.load(Ordering::SeqCst) {
        tokio::time::sleep(TICK).await;
    }
}

async fn main(cli: Arc<CliHost>, s: Setup) -> i32 {
    let secret = match webhook_secret(&cli) {
        // o segredo é a única porta do receptor, que pode estar aberto para a internet
        Ok(s) if s.trim().len() < MIN_SECRET => {
            eprintln!("o segredo do webhook tem menos de {MIN_SECRET} caracteres; gere outro (ex.: openssl rand -hex 32)");
            return 2;
        }
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let accounts = match receiver::accounts(&cli.state, true).await {
        Ok(a) => a,
        Err((code, e)) => {
            eprintln!("{e}");
            return code;
        }
    };
    let listener = match tokio::net::TcpListener::bind(s.addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && s.addr.port() < 1024 => {
            eprintln!(
                "sem permissão para ouvir na porta {} ({e}). Dê a permissão ao binário com \
                 `sudo setcap cap_net_bind_service=+ep /usr/bin/pr-review-orchestrator`, rode pela unit do \
                 systemd (packaging/systemd/pr-review-serve.service, com AmbientCapabilities=CAP_NET_BIND_SERVICE) \
                 ou use --port acima de 1023",
                s.addr.port()
            );
            return 1;
        }
        Err(e) => {
            eprintln!("não consegui ouvir em {}: {e}", s.addr);
            return 1;
        }
    };
    // worktrees de chat que um serve anterior (ou o app) deixou
    if let Ok(root) = cli.state.db.lock().map_err(|_| ()).and_then(|c| review::repos_root(&c).map_err(|_| ())) {
        let stale = review::chat::stale_worktrees(&crate::data_dir_headless().join("runs"));
        review::chat::cleanup_worktrees(stale, root).await;
    }
    eprintln!(
        "serve: ouvindo em http://{}/webhook ({}, até {} PR(s) ao mesmo tempo, melhorias {})",
        s.addr,
        accounts.keys().map(|k| k.name()).collect::<Vec<_>>().join(" e "),
        s.cfg.max_parallel,
        if s.cfg.post_improvements { "publicadas" } else { "não publicadas" }
    );

    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    tokio::spawn(async move {
        wait_stop().await;
        signal.store(true, Ordering::SeqCst);
    });
    let host = Host::Cli(cli.clone());
    let end = receiver::run(host, listener, secret.trim().as_bytes().to_vec(), accounts, s.cfg, stop, Log::default()).await;
    let root = cli.state.db.lock().ok().and_then(|c| review::repos_root(&c).ok());
    if let Some(root) = root {
        let stale = review::chat::stale_worktrees(&crate::data_dir_headless().join("runs"));
        review::chat::cleanup_worktrees(stale, root).await;
    }
    eprintln!("serve: parado");
    exit_code(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn flags_validas() {
        let a = parse(&args(&["--port", "8080", "--bind", "127.0.0.1", "--max-parallel", "3"])).unwrap();
        assert_eq!(a.port, Some(8080));
        assert_eq!(a.bind, Some("127.0.0.1".parse().unwrap()));
        assert_eq!(a.max_parallel, Some(3));
        assert!(!a.set_secret);
        assert_eq!(parse(&[]).unwrap(), Args::default());
        assert_eq!(parse(&args(&["--bind", "::1"])).unwrap().bind, Some("::1".parse().unwrap()));
    }

    #[test]
    fn porta_invalida_e_erro() {
        for p in ["0", "65536", "x", "-1"] {
            assert!(parse(&args(&["--port", p])).is_err(), "porta {p}");
        }
        assert!(parse(&args(&["--port"])).is_err(), "sem valor");
        assert!(parse(&args(&["--bind", "localhost"])).is_err(), "bind precisa ser IP");
        assert!(parse(&args(&["--max-parallel", "0"])).is_err());
        assert!(parse(&args(&["--max-parallel", "33"])).is_err(), "teto de 32");
        assert!(parse(&args(&["--max-parallel", "99999999999999"])).is_err());
        assert_eq!(parse(&args(&["--max-parallel", "32"])).unwrap().max_parallel, Some(32));
    }

    #[test]
    fn codigos_de_saida() {
        // trava ocupada (outro serve ou review-open): 75, para o systemd tentar de novo
        assert_eq!(lock_outcome::<()>(Ok(None)).unwrap_err().0, 75);
        assert_eq!(lock_outcome::<()>(Err("não abri".into())).unwrap_err().0, 1);
        assert_eq!(lock_outcome(Ok(Some(7))).unwrap(), 7);
        assert_eq!(exit_code(End::Stopped), 130);
        assert_eq!(exit_code(End::ServerDied), 1, "o receptor HTTP morreu: erro, não sinal");
    }

    #[test]
    fn flag_desconhecida_e_erro() {
        let e = parse(&args(&["--porta", "80"])).unwrap_err();
        assert!(e.contains("--porta"), "{e}");
    }

    #[test]
    fn set_secret_sozinho() {
        assert_eq!(parse(&args(&["--set-secret"])).unwrap(), Args { set_secret: true, ..Args::default() });
        assert!(parse(&args(&["--set-secret", "--port", "80"])).is_err(), "--set-secret não combina com outras opções");
    }

    #[test]
    fn flags_valem_sobre_as_configuracoes() {
        use serde_json::json;
        let conn = crate::db::open_in_memory().unwrap();
        // sem nada salvo: 0.0.0.0:80, 5 ao mesmo tempo, melhorias publicadas
        let s = setup(&conn, &Args::default()).unwrap();
        assert_eq!(s.addr, "0.0.0.0:80".parse().unwrap());
        assert_eq!(s.cfg, Config { publish: true, scope: Some(crate::hosting::Scope::All), post_improvements: true, max_parallel: 5 });
        db::set_setting(&conn, "webhook.port", &json!(8080)).unwrap();
        db::set_setting(&conn, "webhook.bind", &json!("127.0.0.1")).unwrap();
        db::set_setting(&conn, "webhook.max_parallel", &json!(2)).unwrap();
        db::set_setting(&conn, "webhook.post_improvements", &json!(false)).unwrap();
        let s = setup(&conn, &Args::default()).unwrap();
        assert_eq!(s.addr, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(s.cfg, Config { publish: true, scope: Some(crate::hosting::Scope::All), post_improvements: false, max_parallel: 2 });
        let a = parse(&args(&["--port", "9000", "--bind", "::1", "--max-parallel", "7"])).unwrap();
        let s = setup(&conn, &a).unwrap();
        assert_eq!(s.addr, "[::1]:9000".parse().unwrap());
        assert_eq!(s.cfg, Config { publish: true, scope: Some(crate::hosting::Scope::All), post_improvements: false, max_parallel: 7 });
        // valor salvo inválido é erro, não cai no padrão (bind 0.0.0.0 por engano abriria a porta)
        db::set_setting(&conn, "webhook.bind", &json!("localhost")).unwrap();
        assert!(setup(&conn, &Args::default()).unwrap_err().contains("webhook.bind"));
        db::set_setting(&conn, "webhook.bind", &json!("127.0.0.1")).unwrap();
        db::set_setting(&conn, "webhook.port", &json!(70000)).unwrap();
        assert!(setup(&conn, &Args::default()).unwrap_err().contains("webhook.port"));
        db::set_setting(&conn, "webhook.port", &json!(8080)).unwrap();
        db::set_setting(&conn, "webhook.max_parallel", &json!(100)).unwrap();
        assert!(setup(&conn, &Args::default()).unwrap_err().contains("webhook.max_parallel"));
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn serve_recusa_subir_com_o_app_aberto() {
        // sem app.pid: livre
        let d = tmp("sem-pid");
        assert!(!app_open(&d));
        // PID que não existe
        let d2 = tmp("pid-morto");
        std::fs::write(d2.join(crate::APP_PID_FILE), "999999999").unwrap();
        assert!(!app_open(&d2));
        // arquivo velho com lixo
        let d3 = tmp("pid-lixo");
        std::fs::write(d3.join(crate::APP_PID_FILE), "não é pid").unwrap();
        assert!(!app_open(&d3));
        // PID vivo, mas de outro programa (o próprio teste): o nome do executável não bate
        let d4 = tmp("pid-outro");
        std::fs::write(d4.join(crate::APP_PID_FILE), std::process::id().to_string()).unwrap();
        assert!(!app_open(&d4));
        for d in [d, d2, d3, d4] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
