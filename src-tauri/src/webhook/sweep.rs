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
use crate::review::{self, Host, budget, publish};
use crate::{claude_login, cleanup, commands, db};

/// O que a varredura achou por fazer.
pub enum Found {
    /// PR sem review no commit atual.
    Missing(PrEvent),
    /// Review concluído que não saiu no PR: id e rótulo do PR.
    Unpublished(String, String),
}

pub const EVERY: Duration = Duration::from_secs(15 * 60);
/// Quantas vezes por dia um review que falha é tentado no mesmo commit. Uma pane de horas (rede,
/// provedor) não tira o PR da fila para sempre.
const MAX_FAILURES: i64 = 3;
/// O mesmo para o cancelado: cada parada do `serve` no meio cancela um.
const MAX_CANCELLED: i64 = 10;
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
///
/// `accept` recusa o que não pode começar (id do PR no banco e evento). Vem antes do `max`: um PR sem
/// clone não pode ocupar a vaga dos outros em toda varredura.
fn missing(
    conn: &Connection,
    since: Option<&str>,
    retry_cancelled: bool,
    max: usize,
    mut accept: impl FnMut(i64, &PrEvent) -> AppResult<bool>,
) -> AppResult<Vec<PrEvent>> {
    let mut stmt = conn.prepare(
        "WITH run AS (
           SELECT rr.pr_id, rr.status, rr.started_at, ifnull(rr.error, '') AS error, rr.status = 'running' OR substr(rr.source_sha, 1, length(p.source_sha)) = p.source_sha AS here
           FROM review_runs rr JOIN pull_requests p ON p.id = rr.pr_id)
         SELECT r.provider, r.workspace, r.slug, p.bb_id, p.title, p.source_branch, p.source_sha, p.id
         FROM pull_requests p JOIN repositories r ON r.id = p.repository_id
         WHERE p.state = 'OPEN' AND p.external = 0 AND p.draft = 0 AND p.source_sha != ''
           AND (?1 IS NULL OR substr(p.updated_on, 1, 19) >= ?1)
           AND NOT EXISTS (SELECT 1 FROM run WHERE pr_id = p.id AND here
                             AND (status IN ('running', 'completed') OR (status = 'cancelled' AND NOT ?2)))
           AND (SELECT count(*) FROM run WHERE pr_id = p.id AND here AND status = 'failed'
                  AND started_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 day')
                  AND instr(error, ?4) = 0 AND instr(error, ?5) = 0) < ?3
           AND (SELECT count(*) FROM run WHERE pr_id = p.id AND here AND status = 'cancelled') < ?6
         ORDER BY p.updated_on DESC, p.id DESC",
    )?;
    let rows: Vec<(i64, PrEvent)> = stmt
        .query_map(params![since, retry_cancelled, MAX_FAILURES, review::LIMIT_HELD, review::SIGNED_OUT, MAX_CANCELLED], |r| {
            Ok((r.get(7)?, PrEvent {
                repo: RepoRef::from_row(&r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)?,
                pr: r.get(3)?,
                title: r.get(4)?,
                branch: r.get(5)?,
                source_sha: r.get(6)?,
                draft: false,
                open: true,
                created: false,
            }))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, ev) in rows {
        if out.len() >= max {
            break;
        }
        // o banco guarda PRs de repositório que já saiu das configurações
        if hosting::monitored(conn, &ev.repo)?.is_some() && accept(id, &ev)? {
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
    found: UnboundedSender<Found>,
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
    if cfg.publish {
        match state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into())).and_then(|c| publish::unpublished(&c)) {
            Ok(list) => list.into_iter().for_each(|(id, label)| drop(found.send(Found::Unpublished(id, label)))),
            Err(e) => eprintln!("[varredura] não consegui ler o banco: {e}"),
        }
    }
    if host.active_limit().is_some() {
        return;
    }
    // só o que cabe nas vagas de agora; o resto fica para a próxima. Sem login no Claude Code, um PR
    // só, para descobrir se ele voltou
    let free = state.review_slots.available_permits().min(if claude_login::refused() { 1 } else { usize::MAX });
    let list = state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into())).and_then(|c| {
        db::set_setting(&c, LAST, &json!(now(&c)?))?;
        missing(&c, since.as_deref(), host.is_cli(), free, |id, ev| {
            let why = match review::refusal(&c, id)? {
                Some(why) => Some(format!("{}: {why}", ev.repo.label(ev.pr))),
                None => budget::blocked(&c, &ev.repo)?,
            };
            let ok = why.is_none();
            why.into_iter().for_each(|w| log.once(w));
            Ok(ok)
        })
    });
    match list {
        Ok(list) => {
            for ev in list {
                log.add(format!("{}: sem review no commit atual, recuperado", ev.repo.label(ev.pr)));
                let _ = found.send(Found::Missing(ev));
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
        missing(c, since, retry_cancelled, 10, |_, _| Ok(true)).unwrap().iter().map(|e| e.pr).collect()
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
        assert!(missing(&setup(), None, true, 0, |_, _| Ok(true)).unwrap().is_empty(), "sem vaga");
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
        c.execute("UPDATE review_runs SET error = 'x: ' || ?1 WHERE id = 'r3'", [review::SIGNED_OUT]).unwrap();
        assert_eq!(numbers(&c, None, true), [1], "sem login não é falha do review");
        c.execute("UPDATE review_runs SET error = NULL, started_at = '2020-01-01T00:00:00.000Z'", []).unwrap();
        assert_eq!(numbers(&c, None, true), [1], "no dia seguinte, tenta de novo");
    }

    #[test]
    fn recusado_nao_gasta_a_vaga_do_seguinte() {
        let c = setup();
        c.execute_batch("UPDATE pull_requests SET external = 0, updated_on = '2026-12-11T00:00:00Z' WHERE id = 3").unwrap();
        let got = missing(&c, None, true, 1, |id, _| Ok(id != 3)).unwrap();
        assert_eq!(got.iter().map(|e| e.pr).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn cancelado_sem_fim_para() {
        let c = setup();
        for i in 0..MAX_CANCELLED {
            assert_eq!(numbers(&c, None, true), [1]);
            run(&c, &format!("c{i}"), "cancelled", "abc123");
        }
        assert!(numbers(&c, None, true).is_empty());
    }

    #[test]
    fn publicacao_que_falta_volta_ate_o_limite() {
        let c = setup();
        run(&c, "r1", "completed", "abc123ffff");
        run(&c, "velho", "completed", "000999");
        assert!(publish::unpublished(&c).unwrap().is_empty(), "review pedido com clique não sai sozinho");
        publish::mark_pending(&c, &[1], "2020-01-01").unwrap();
        assert_eq!(publish::unpublished(&c).unwrap(), [("r1".to_owned(), "acme/app#1".to_owned())], "só o do commit atual");
        for _ in 0..5 {
            assert_eq!(publish::unpublished(&c).unwrap().len(), 1);
            publish::note_attempt(&c, "r1", false).unwrap();
        }
        assert!(publish::unpublished(&c).unwrap().is_empty(), "desiste");
        c.execute("UPDATE review_runs SET publish_tries = 0", []).unwrap();
        publish::note_attempt(&c, "r1", true).unwrap();
        assert!(publish::unpublished(&c).unwrap().is_empty(), "já saiu");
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
