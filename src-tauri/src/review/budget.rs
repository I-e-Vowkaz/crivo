//! Teto de gasto do dia para o que começa sozinho (webhook, varredura e `review-open`). O clique
//! da pessoa não é barrado, mas conta. O dia vira à meia-noite do computador.

use rusqlite::{Connection, params};

use crate::db;
use crate::error::AppResult;
use crate::hosting::RepoRef;

pub const DAILY: &str = "budget.daily_usd";
pub const REPO_DAILY: &str = "budget.repo_daily_usd";
/// Sem configuração, o teto geral vale; 0 tira o teto.
const DEFAULT_DAILY: f64 = 50.0;
/// Reserva de um review em andamento: o custo só aparece no fim de cada etapa.
const RESERVE: f64 = 3.0;

const TODAY: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', 'localtime', 'start of day', 'utc')";

fn cap(conn: &Connection, key: &str, default: f64) -> AppResult<Option<f64>> {
    let v = db::get_setting(conn, key)?.and_then(|v| v.as_f64()).filter(|n| n.is_finite() && *n >= 0.0);
    Ok(Some(v.unwrap_or(default)).filter(|n| *n > 0.0))
}

/// Gasto de hoje: reviews (com a reserva dos que rodam) e respostas do chat.
fn spent(conn: &Connection, repo: Option<&RepoRef>) -> AppResult<f64> {
    let (kind, owner, slug) = match repo {
        Some(r) => (Some(r.kind.as_str()), r.owner.as_str(), r.slug.as_str()),
        None => (None, "", ""),
    };
    let sql = format!(
        "WITH run AS (
           SELECT rr.id, rr.started_at, rr.status, ifnull(rr.cost_usd, 0) AS cost FROM review_runs rr
           LEFT JOIN pull_requests p ON p.id = rr.pr_id LEFT JOIN repositories r ON r.id = p.repository_id
           WHERE ?1 IS NULL OR (r.provider = ?1 AND r.workspace = ?2 AND r.slug = ?3))
         SELECT (SELECT ifnull(sum(CASE WHEN status = 'running' THEN max(cost, ?4) ELSE cost END), 0)
                   FROM run WHERE started_at >= {TODAY} OR status = 'running')
              + (SELECT ifnull(sum(c.cost_usd), 0) FROM review_chat c JOIN run ON run.id = c.run_id
                   WHERE c.created_at >= {TODAY})"
    );
    Ok(conn.query_row(&sql, params![kind, owner, slug, RESERVE], |r| r.get(0))?)
}

/// O motivo para não começar outro review agora, ou `None` se cabe no teto.
pub fn blocked(conn: &Connection, repo: &RepoRef) -> AppResult<Option<String>> {
    let over = |what: String, cap: f64, spent: f64| {
        (spent >= cap).then(|| {
            format!("teto diário {what} atingido (US$ {spent:.2} de {cap:.2}); volta amanhã, ou revise com um clique")
        })
    };
    if let Some(c) = cap(conn, DAILY, DEFAULT_DAILY)?
        && let Some(why) = over("geral".into(), c, spent(conn, None)?)
    {
        return Ok(Some(why));
    }
    match cap(conn, REPO_DAILY, 0.0)? {
        Some(c) => Ok(over(format!("de {}/{}", repo.owner, repo.slug), c, spent(conn, Some(repo))?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repo(slug: &str) -> RepoRef {
        RepoRef::new("github", "acme", slug).unwrap()
    }

    fn setup() -> Connection {
        let c = db::open_in_memory().unwrap();
        c.execute_batch(
            "INSERT INTO repositories (id, provider, workspace, slug) VALUES (1, 'github', 'acme', 'a'), (2, 'github', 'acme', 'b');
             INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch,
               source_sha, dest_sha, state, created_on, updated_on, category)
             VALUES (1, 1, 7, 't', 'u', 'x', 'b', 'main', 's', 'd', 'OPEN', 'x', 'x', 'review_requested'),
                    (2, 2, 8, 't', 'u', 'x', 'b', 'main', 's', 'd', 'OPEN', 'x', 'x', 'review_requested');
             INSERT INTO review_runs (id, pr_id, status, run_dir, cost_usd) VALUES ('r1', 1, 'completed', '/x', 6), ('r2', 2, 'failed', '/y', 1);
             INSERT INTO review_runs (id, pr_id, status, run_dir, cost_usd, started_at) VALUES ('r0', 1, 'completed', '/z', 900, '2020-01-01T00:00:00.000Z');
             INSERT INTO review_chat (run_id, role, content, cost_usd) VALUES ('r2', 'assistant', 'x', 0.5);",
        )
        .unwrap();
        c
    }

    #[test]
    fn soma_so_o_dia_e_separa_por_repositorio() {
        let c = setup();
        assert_eq!(spent(&c, None).unwrap(), 7.5);
        assert_eq!(spent(&c, Some(&repo("b"))).unwrap(), 1.5);
    }

    #[test]
    fn teto_geral_e_por_repositorio() {
        let c = setup();
        assert!(blocked(&c, &repo("a")).unwrap().is_none(), "cabe no padrão");
        db::set_setting(&c, REPO_DAILY, &json!(5)).unwrap();
        assert!(blocked(&c, &repo("a")).unwrap().is_some_and(|w| w.contains("acme/a")));
        assert!(blocked(&c, &repo("b")).unwrap().is_none());
        db::set_setting(&c, DAILY, &json!(7)).unwrap();
        assert!(blocked(&c, &repo("b")).unwrap().is_some_and(|w| w.contains("geral")));
        db::set_setting(&c, DAILY, &json!(0)).unwrap();
        assert!(blocked(&c, &repo("b")).unwrap().is_none(), "0 tira o teto");
    }

    #[test]
    fn review_em_andamento_reserva_o_proprio_custo() {
        let c = setup();
        c.execute("INSERT INTO review_runs (id, pr_id, status, run_dir) VALUES ('r3', 2, 'running', '/w')", [])
            .unwrap();
        assert_eq!(spent(&c, None).unwrap(), 7.5 + RESERVE);
    }
}
