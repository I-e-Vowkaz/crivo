//! `pr-review-orchestrator review-open`: a rodada do agente autônomo. Atualiza os PRs abertos
//! (todos, não só os meus), escolhe os que ainda não foram revisados nos commits de agora e
//! revisa até `--max` deles, com o mesmo pipeline do `-p`. Com `--post`,
//! publica no PR o que cada review achou.
//!
//! Pensado para um cron (ou para o que um webhook aciona):
//! - **trava:** um `flock` em `review-open.lock` na pasta de dados. Rodada anterior ainda viva
//!   faz esta sair sem fazer nada (saída 0). O sistema solta a trava quando o processo morre,
//!   mesmo por falha, então não sobra trava velha;
//! - **teto:** `--max` PRs por rodada (padrão 10), do mais recente para o mais antigo. O resto
//!   fica para a próxima, e uma onda de PRs não vira uma conta grande de uma vez;
//! - **paralelismo:** vale o limite de 5 reviews do processo. A trava garante um processo só.

use std::fs::File;
use std::sync::atomic::Ordering;
use std::time::Instant;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;

use super::{DEFAULT_SLOTS, STOP, cli_host, install_signals, set_assets_from_exe};
use crate::hosting::{self, RepoRef, Scope};
use crate::commands;
use crate::error::AppResult;
use crate::review::{self, Host, publish::{self, Opts}};

const DEFAULT_MAX: usize = 10;

const USAGE: &str = "\
uso: pr-review-orchestrator review-open [opções]

Revisa os PRs abertos que ainda não têm review nos commits atuais, até --max por rodada,
do mais recente para o mais antigo. Atualiza os PRs antes (todos os abertos dos
repositórios monitorados, não só os seus). Rascunho e PR de quem não é membro do repositório
ficam de fora. Para no teto diário de gasto (ver `configure --help`).

Se outra rodada ainda estiver rodando, sai sem fazer nada.

opções:
  --max <n>              teto de PRs por rodada (padrão: 10)
  --repo <slug>          só neste repositório
  --post                 publica no PR os bugs e requisitos de cada review concluído
  --post-improvements    com --post, publica também as melhorias técnicas
  --retry-failed         revisa de novo o PR cujo último review nos mesmos commits falhou
  --no-sync              não atualiza os PRs antes (usa o que o último sync trouxe)
  --dry-run              só lista o que seria revisado
  --output-format text|json  formato do relatório no stdout (padrão: text)
  -h, --help             mostra esta ajuda

saída: 0 se tudo concluiu (ou se não havia nada, ou se outra rodada está ativa), 1 se algum
review ou publicação falhou, 2 erro de uso, 130 se foi cancelado.";

#[derive(Debug, Default, PartialEq)]
struct Args {
    max: Option<usize>,
    repo: Option<String>,
    post: bool,
    post_improvements: bool,
    retry_failed: bool,
    no_sync: bool,
    dry_run: bool,
    json: bool,
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} precisa de um valor"));
        match arg.as_str() {
            "--max" => {
                let n: usize = value(arg)?.parse().map_err(|_| "--max precisa de um número inteiro".to_owned())?;
                if n == 0 {
                    return Err("--max precisa ser pelo menos 1".into());
                }
                a.max = Some(n);
            }
            "--repo" => a.repo = Some(value(arg)?),
            "--post" => a.post = true,
            "--post-improvements" => {
                a.post = true;
                a.post_improvements = true;
            }
            "--retry-failed" => a.retry_failed = true,
            "--no-sync" => a.no_sync = true,
            "--dry-run" => a.dry_run = true,
            "--output-format" => match value(arg)?.as_str() {
                "text" => a.json = false,
                "json" => a.json = true,
                other => return Err(format!("--output-format aceita text ou json, não {other}")),
            },
            other => return Err(format!("argumento desconhecido: {other}")),
        }
    }
    Ok(a)
}

/// PR que a rodada vai revisar.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pending {
    pub pr_id: i64,
    #[serde(skip)]
    pub repo: RepoRef,
    pub label: String,
    pub title: String,
    pub author: Option<String>,
    pub updated_on: String,
}

/// PRs abertos de outras pessoas que ainda não têm review nos commits de origem e destino de
/// agora, nem um review em andamento. Review que falhou nesses commits só volta com
/// `retry_failed` (senão um PR que sempre falha seria pago a cada rodada). Do mais recente para
/// o mais antigo, até `max`.
pub fn pending(conn: &Connection, repo: Option<&str>, retry_failed: bool, max: usize) -> AppResult<Vec<Pending>> {
    let mut stmt = conn.prepare(
        "SELECT p.id, r.slug, p.bb_id, p.title, p.author_name, p.updated_on, r.provider, r.workspace
         FROM pull_requests p
         JOIN repositories r ON r.id = p.repository_id
         WHERE p.state = 'OPEN'
           AND p.category = 'review_requested'
           AND p.external = 0 AND p.draft = 0
           AND NOT EXISTS (
                SELECT 1 FROM review_runs rr
                WHERE rr.pr_id = p.id
                  AND (rr.status = 'running'
                       OR ((rr.status = 'completed' OR (rr.status = 'failed' AND ?1 = 0))
                           AND substr(rr.source_sha, 1, length(p.source_sha)) = p.source_sha
                           AND substr(rr.dest_sha, 1, length(p.dest_sha)) = p.dest_sha)))
         ORDER BY p.updated_on DESC, p.id DESC",
    )?;
    let rows: Vec<(RepoRef, Pending)> = stmt
        .query_map([retry_failed as i64], |r| {
            let rr = RepoRef::from_row(&r.get::<_, String>(6)?, r.get(7)?, r.get(1)?)?;
            let p = Pending {
                pr_id: r.get(0)?,
                repo: rr.clone(),
                label: rr.label(r.get(2)?),
                title: r.get(3)?,
                author: r.get(4)?,
                updated_on: r.get(5)?,
            };
            Ok((rr, p))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (rr, p) in rows {
        // o banco guarda PRs de repositório que já saiu das configurações
        if out.len() < max && repo.is_none_or(|f| rr.matches(f)) && hosting::monitored(conn, &rr)?.is_some() {
            out.push(p);
        }
    }
    Ok(out)
}

/// Trava exclusiva da rodada (e do `serve`, que mexe no mesmo banco). Fica de pé enquanto o
/// `File` viver.
pub(super) fn take_lock() -> Result<Option<File>, String> {
    let path = crate::data_dir_headless().join(super::REVIEW_OPEN_LOCK);
    let f = File::options().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("não abri {}: {e}", path.display()))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("trava {}: {e}", path.display())),
    }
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
    let _lock = match take_lock() {
        Ok(Some(l)) => l,
        Ok(None) => {
            eprintln!("outra rodada do review-open ainda está rodando; saindo sem fazer nada");
            return 0;
        }
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    set_assets_from_exe();
    let cli = match cli_host(false, DEFAULT_SLOTS) {
        Ok(c) => c,
        Err(code) => return code,
    };
    // com a trava na mão, o que está "em andamento" sem dono vivo é de uma rodada que caiu, e
    // esconderia o PR para sempre. Com a janela aberta, pode ser dela
    if !a.dry_run && !super::serve::app_open(&crate::data_dir_headless()) {
        let marked = cli.state.db.lock().map_err(|_| "banco indisponível".to_owned()).and_then(|c| review::mark_interrupted(&c).map_err(|e| e.to_string()));
        if let Err(e) = marked {
            eprintln!("não consegui marcar as execuções interrompidas: {e}");
        }
    }
    install_signals();
    tauri::async_runtime::block_on(main(cli, a))
}

async fn main(cli: std::sync::Arc<review::CliHost>, a: Args) -> i32 {
    let started = Instant::now();
    let _watcher = super::cancel_on_stop(cli.clone());
    if !a.no_sync {
        match commands::sync_all_with(&cli.state.db, secrets_store(&cli), Some(Scope::All)).await {
            Ok(r) => {
                r.report("");
                if r.all_failed() {
                    return 1;
                }
            }
            Err(e) => {
                eprintln!("o sync falhou: {e}");
                return 1;
            }
        }
    }
    let host: Host = Host::Cli(cli.clone());
    if !a.dry_run {
        crate::cleanup::closed_prs(&host).await;
    }
    let max = a.max.unwrap_or(DEFAULT_MAX);
    let todo = match cli.state.db.lock() {
        Ok(conn) => match pending(&conn, a.repo.as_deref(), a.retry_failed, max) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("não consegui listar os PRs pendentes: {e}");
                return 1;
            }
        },
        Err(_) => {
            eprintln!("banco indisponível");
            return 1;
        }
    };
    if todo.is_empty() {
        eprintln!("nenhum PR pendente de review");
        if a.json {
            println!("{}", json!({"reviewed": [], "pending": 0}));
        }
        return 0;
    }
    eprintln!("{} PR(s) para revisar (teto {max}):", todo.len());
    for p in &todo {
        eprintln!("  {} {}", p.label, p.title);
    }
    if a.dry_run {
        if a.json {
            println!("{}", serde_json::to_string_pretty(&json!({"pending": todo})).unwrap_or_default());
        }
        return 0;
    }

    let mut runs: Vec<(Pending, String)> = Vec::new();
    let mut tasks = Vec::new();
    let mut errors = 0usize;
    for p in &todo {
        if STOP.load(Ordering::SeqCst) {
            break;
        }
        let over = cli.state.db.lock().ok().and_then(|c| review::budget::blocked(&c, &p.repo).unwrap_or_else(|e| Some(e.to_string())));
        if let Some(why) = over {
            eprintln!("[{}] {why}", p.label);
            break;
        }
        match review::start_run(host.clone(), p.pr_id) {
            Ok((run_id, task)) => {
                eprintln!("[{}] review {run_id} iniciado", p.label);
                runs.push((p.clone(), run_id));
                tasks.push(task);
            }
            Err(e) => {
                eprintln!("[{}] não iniciou: {e}", p.label);
                errors += 1;
            }
        }
    }
    for t in tasks {
        let _ = t.await;
    }

    let mut report = Vec::new();
    for (p, run_id) in &runs {
        let view = cli.state.db.lock().ok().and_then(|c| commands::run_view(&c, run_id).ok());
        let status = view.as_ref().map(|v| v.status.clone()).unwrap_or_else(|| "desconhecido".into());
        let found = view.as_ref().map(|v| v.findings.iter().filter(|f| publish::is_publishable_bug(f)).count()).unwrap_or(0);
        let mut posted = 0usize;
        if a.post && status == "completed" && !STOP.load(Ordering::SeqCst) {
            match publish::publish(&cli.state.db, secrets_store(&cli), run_id, Opts::auto(a.post_improvements)).await {
                Ok(r) => {
                    posted = r.posted.len();
                    for (seq, why) in &r.failed {
                        eprintln!("[{}] F{seq} não publicado: {why}", p.label);
                    }
                    errors += r.failed.len();
                }
                Err(e) => {
                    eprintln!("[{}] não publicou: {e}", p.label);
                    errors += 1;
                }
            }
        }
        if status != "completed" {
            errors += 1;
        }
        eprintln!("[{}] {status}: {found} achado(s) publicável(is), {posted} publicado(s)", p.label);
        report.push(json!({"pr": p.label, "title": p.title, "run_id": run_id, "status": status, "findings": found, "posted": posted}));
    }
    eprintln!("tempo total: {:.1} min", started.elapsed().as_secs_f64() / 60.0);
    if a.json {
        println!("{}", serde_json::to_string_pretty(&json!({"reviewed": report})).unwrap_or_default());
    } else {
        for r in &report {
            println!("{} {} run={} achados={} publicados={}", r["pr"].as_str().unwrap_or(""), r["status"].as_str().unwrap_or(""), r["run_id"].as_str().unwrap_or(""), r["findings"], r["posted"]);
        }
    }
    if STOP.load(Ordering::SeqCst) {
        130
    } else if errors > 0 {
        1
    } else {
        0
    }
}

fn secrets_store(cli: &review::CliHost) -> &dyn crate::secrets::SecretStore {
    cli.state.secrets.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn le_os_argumentos() {
        let a = parse(&args(&["--max", "3", "--repo", "acme-back", "--post-improvements", "--dry-run"])).unwrap();
        assert_eq!(a.max, Some(3));
        assert_eq!(a.repo.as_deref(), Some("acme-back"));
        assert!(a.post && a.post_improvements && a.dry_run && !a.retry_failed);
        assert!(parse(&args(&["--max", "0"])).is_err());
        assert!(parse(&args(&["--max", "x"])).is_err());
        assert!(parse(&args(&["--x"])).is_err());
    }

    fn seed(conn: &Connection) {
        conn.execute("INSERT INTO repositories (workspace, slug) VALUES ('ws', 'acme-back')", []).unwrap();
        crate::db::set_setting(conn, "bitbucket.workspace", &json!("ws")).unwrap();
        crate::db::set_setting(conn, "bitbucket.repos", &json!(["acme-back"])).unwrap();
        let pr = |id: i64, bb: i64, cat: &str, state: &str, upd: &str| {
            conn.execute(
                "INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch,
                    source_sha, dest_sha, state, created_on, updated_on, category)
                 VALUES (?1, 1, ?2, 't', 'u', '{a}', 'b', 'dev', 'sss111', 'ddd111', ?4, '2026-12-01', ?5, ?3)",
                rusqlite::params![id, bb, cat, state, upd],
            )
            .unwrap();
        };
        pr(1, 10, "review_requested", "OPEN", "2026-12-10"); // sem review: entra
        pr(2, 11, "review_requested", "OPEN", "2026-12-14"); // revisado nos mesmos commits: sai
        pr(3, 12, "authored", "OPEN", "2026-12-15"); // meu: sai
        pr(4, 13, "review_requested", "MERGED", "2026-12-15"); // fechado: sai
        pr(5, 14, "review_requested", "OPEN", "2026-12-12"); // review com commits antigos: entra
        pr(6, 15, "review_requested", "OPEN", "2026-12-13"); // review rodando: sai
        pr(7, 16, "review_requested", "OPEN", "2026-12-11"); // review que falhou nos mesmos commits
        let run = |id: &str, pr: i64, st: &str, src: &str| {
            conn.execute(
                "INSERT INTO review_runs (id, pr_id, source_sha, dest_sha, status, run_dir) VALUES (?1, ?2, ?3, 'ddd111', ?4, '/tmp')",
                rusqlite::params![id, pr, src, st],
            )
            .unwrap();
        };
        run("r2", 2, "completed", "sss111aaaa");
        run("r5", 5, "completed", "sss000old");
        run("r6", 6, "running", "sss111aaaa");
        run("r7", 7, "failed", "sss111aaaa");
    }

    #[test]
    fn escolhe_so_o_que_falta_revisar_do_mais_recente_ao_mais_antigo() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        let ids = |v: Vec<Pending>| v.into_iter().map(|p| p.pr_id).collect::<Vec<_>>();
        assert_eq!(ids(pending(&conn, None, false, 10).unwrap()), vec![5, 1]);
        // falhou nos mesmos commits: só volta com --retry-failed
        assert_eq!(ids(pending(&conn, None, true, 10).unwrap()), vec![5, 7, 1]);
    }

    #[test]
    fn o_teto_corta_a_lista() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        let got = pending(&conn, None, false, 1).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].pr_id, 5, "o mais recente primeiro");
        assert_eq!(got[0].label, "acme-back#14");
    }

    #[test]
    fn filtra_por_repositorio() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        assert!(pending(&conn, Some("outro-repo"), false, 10).unwrap().is_empty());
        assert_eq!(pending(&conn, Some("acme-back"), false, 10).unwrap().len(), 2);
    }

    #[test]
    fn a_trava_impede_duas_rodadas() {
        let dir = std::env::temp_dir().join(format!("review-open-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("l.lock");
        let open = || File::options().create(true).truncate(false).write(true).open(&path).unwrap();
        let (a, b) = (open(), open());
        assert!(a.try_lock().is_ok());
        assert!(matches!(b.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(a);
        assert!(b.try_lock().is_ok(), "a trava volta quando o dono sai");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
