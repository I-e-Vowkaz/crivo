//! Varredura: o que o webhook não trouxe. Ao subir e de tempos em tempos, atualiza a lista, apaga
//! os arquivos dos PRs fechados e manda para o review os PRs que ficaram sem ele: evento perdido
//! com o receptor fora do ar, review que falhou ou que o teto do dia segurou.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, params};
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use super::event::PrEvent;
use super::receiver::Log;
use super::review_job::Config;
use crate::error::{AppError, AppResult};
use crate::hosting::{self, RepoRef};
use crate::review::{Host, budget};
use crate::{cleanup, commands, db};

pub const EVERY: Duration = Duration::from_secs(15 * 60);
/// Quantas vezes um review que falha é tentado no mesmo commit.
const MAX_FAILURES: i64 = 3;
/// Hora (UTC) da última varredura.
const LAST: &str = "webhook.last_sweep";

/// Desde quando o receptor recupera PRs. No `serve`, todos (`None`). No app, só os que mudaram
/// depois da última vez que ele esteve no ar: ligar o webhook não revisa a lista inteira.
pub fn since(host: &Host) -> Option<String> {
    if host.is_cli() {
        return None;
    }
    let conn = host.state().db.lock().ok()?;
    let saved = db::get_setting(&conn, LAST).ok().flatten().and_then(|v| v.as_str().map(str::to_owned));
    saved.or_else(|| now(&conn).ok())
}

fn now(conn: &Connection) -> AppResult<String> {
    Ok(conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%S', 'now')", [], |r| r.get(0))?)
}

/// PRs abertos, de quem pode disparar review, sem review no commit atual. `retry_cancelled`: no
/// `serve`, cancelado quer dizer que ele parou no meio; no app, foi a pessoa que cancelou.
fn missing(conn: &Connection, since: Option<&str>, retry_cancelled: bool, max: usize) -> AppResult<Vec<PrEvent>> {
    let mut stmt = conn.prepare(
        "WITH run AS (
           SELECT rr.pr_id, rr.status, rr.status = 'running' OR substr(rr.source_sha, 1, length(p.source_sha)) = p.source_sha AS here
           FROM review_runs rr JOIN pull_requests p ON p.id = rr.pr_id)
         SELECT r.provider, r.workspace, r.slug, p.bb_id, p.title, p.source_branch, p.source_sha
         FROM pull_requests p JOIN repositories r ON r.id = p.repository_id
         WHERE p.state = 'OPEN' AND p.external = 0 AND p.draft = 0 AND p.source_sha != ''
           AND (?1 IS NULL OR substr(p.updated_on, 1, 19) >= ?1)
           AND NOT EXISTS (SELECT 1 FROM run WHERE pr_id = p.id AND here
                             AND (status IN ('running', 'completed') OR (status = 'cancelled' AND NOT ?2)))
           AND (SELECT count(*) FROM run WHERE pr_id = p.id AND here AND status = 'failed') < ?3
         ORDER BY p.updated_on DESC, p.id DESC",
    )?;
    let rows: Vec<PrEvent> = stmt
        .query_map(params![since, retry_cancelled, MAX_FAILURES], |r| {
            Ok(PrEvent {
                repo: RepoRef::from_row(&r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)?,
                pr: r.get(3)?,
                title: r.get(4)?,
                branch: r.get(5)?,
                source_sha: r.get(6)?,
                draft: false,
                open: true,
                created: false,
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for ev in rows {
        // o banco guarda PRs de repositório que já saiu das configurações
        if out.len() < max && hosting::monitored(conn, &ev.repo)?.is_some() {
            out.push(ev);
        }
    }
    Ok(out)
}

/// Uma varredura. Os PRs sem review vão para `found`; quem recebe começa as rodadas.
pub async fn run(
    host: Host,
    log: Log,
    cfg: Arc<Config>,
    sync_lock: Arc<tokio::sync::Mutex<()>>,
    since: Option<String>,
    found: UnboundedSender<PrEvent>,
) {
    let state = host.state();
    let synced = {
        let _one = sync_lock.lock().await;
        commands::sync_all_with(&state.db, state.secrets.as_ref(), cfg.scope).await
    };
    match synced {
        Ok(r) if !r.all_failed() => {}
        Ok(r) => return r.report("[varredura] "),
        Err(e) => return eprintln!("[varredura] o sync falhou: {e}"),
    }
    let cleaned = cleanup::closed_prs(&host).await;
    if cleaned > 0 {
        log.add(format!("arquivos de {cleaned} PR(s) fechado(s) apagados"));
    }
    if host.active_limit().is_some() {
        return;
    }
    // só o que cabe nas vagas de agora; o resto fica para a próxima
    let free = state.review_slots.available_permits();
    let list = state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into())).and_then(|c| {
        db::set_setting(&c, LAST, &json!(now(&c)?))?;
        let mut list = Vec::new();
        for ev in missing(&c, since.as_deref(), host.is_cli(), free)? {
            match budget::blocked(&c, &ev.repo)? {
                Some(why) => log.once(why),
                None => list.push(ev),
            }
        }
        Ok(list)
    });
    match list {
        Ok(list) => {
            for ev in list {
                log.add(format!("{}: sem review no commit atual, recuperado", ev.repo.label(ev.pr)));
                let _ = found.send(ev);
            }
        }
        Err(e) => eprintln!("[varredura] não consegui ler o banco: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Connection {
        let c = db::open_in_memory().unwrap();
        db::set_setting(&c, "github.repos", &json!(["acme/app"])).unwrap();
        c.execute_batch(
            "INSERT INTO repositories (id, provider, workspace, slug) VALUES (1, 'github', 'acme', 'app'), (2, 'github', 'acme', 'saiu');",
        )
        .unwrap();
        for (id, repo, state, external, draft) in [
            (1, 1, "OPEN", 0, 0),
            (2, 1, "GONE", 0, 0),
            (3, 1, "OPEN", 1, 0),
            (4, 1, "OPEN", 0, 1),
            (5, 2, "OPEN", 0, 0),
        ] {
            c.execute(
                "INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch, source_sha,
                   dest_sha, state, created_on, updated_on, category, external, draft)
                 VALUES (?1, ?2, ?1, 't', 'u', 'a', 'b', 'main', 'abc123', 'd', ?3, 'x', '2026-12-10T10:00:00Z', 'review_requested', ?4, ?5)",
                params![id, repo, state, external, draft],
            )
            .unwrap();
        }
        c
    }

    fn numbers(c: &Connection, since: Option<&str>, retry_cancelled: bool) -> Vec<i64> {
        missing(c, since, retry_cancelled, 10).unwrap().iter().map(|e| e.pr).collect()
    }

    fn run(c: &Connection, id: &str, status: &str, sha: &str) {
        c.execute(
            "INSERT INTO review_runs (id, pr_id, status, source_sha, run_dir) VALUES (?1, 1, ?2, ?3, '/x')",
            params![id, status, sha],
        )
        .unwrap();
    }

    #[test]
    fn so_pr_aberto_de_membro_pronto_e_monitorado() {
        assert_eq!(numbers(&setup(), None, true), [1]);
        assert!(missing(&setup(), None, true, 0).unwrap().is_empty(), "sem vaga");
    }

    #[test]
    fn review_no_commit_atual_dispensa() {
        for status in ["completed", "running"] {
            let c = setup();
            run(&c, "r1", status, "abc123ffff");
            assert!(numbers(&c, None, true).is_empty(), "{status}");
        }
        let c = setup();
        run(&c, "r1", "completed", "000999");
        assert_eq!(numbers(&c, None, true), [1], "o commit é outro");
    }

    #[test]
    fn falha_volta_ate_o_limite() {
        let c = setup();
        run(&c, "r1", "failed", "abc123");
        run(&c, "r2", "failed", "abc123");
        assert_eq!(numbers(&c, None, true), [1]);
        run(&c, "r3", "failed", "abc123");
        assert!(numbers(&c, None, true).is_empty());
    }

    #[test]
    fn cancelado_pela_pessoa_nao_volta() {
        let c = setup();
        run(&c, "r1", "cancelled", "abc123");
        assert_eq!(numbers(&c, None, true), [1], "no serve, foi a parada dele");
        assert!(numbers(&c, None, false).is_empty());
    }

    #[test]
    fn no_app_so_o_que_mudou_depois() {
        let c = setup();
        assert_eq!(numbers(&c, Some("2026-12-10T09:59:59"), false), [1]);
        assert!(numbers(&c, Some("2026-12-10T10:00:01"), false).is_empty());
    }
}
