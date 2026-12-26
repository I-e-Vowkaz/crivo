//! Achados de reviews anteriores que sumiram no review atual: o painel os mantém com o selo "corrigido".
//!
//! Calculado na leitura, sem tabela nova. Um achado antigo conta como corrigido quando o review atual
//! é de outro commit (`source_sha` diferente) e nenhum achado dele tem o mesmo arquivo e o mesmo
//! problema (título parecido ou linha próxima). É uma heurística: se o Sonnet deixar de reencontrar
//! um bug que continua lá, ele aparece como corrigido.

use std::collections::HashSet;

use rusqlite::Connection;

use crate::error::AppResult;

/// Folga de linhas para o mesmo achado ter andado entre dois commits.
const LINE_SLACK: i64 = 5;
/// Quantos achados corrigidos o painel mostra, no máximo.
const MAX_RESOLVED: usize = 50;

/// Achado já gravado, só com o que a comparação usa.
#[derive(Clone)]
struct Key {
    file: String,
    line: Option<i64>,
    words: HashSet<String>,
}

/// Um achado corrigido: a execução de onde veio, o `seq` nela e quando ela começou.
pub struct Resolved {
    pub run_id: String,
    pub seq: i64,
    pub started_at: String,
}

fn words(title: &str) -> HashSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 2)
        .map(str::to_owned)
        .collect()
}

fn same_problem(a: &Key, b: &Key) -> bool {
    if a.file != b.file {
        return false;
    }
    if let (Some(x), Some(y)) = (a.line, b.line) {
        if (x - y).abs() <= LINE_SLACK {
            return true;
        }
    }
    let common = a.words.intersection(&b.words).count();
    let total = a.words.union(&b.words).count();
    total > 0 && common * 2 >= total
}

fn key(file: Option<String>, line: Option<i64>, title: Option<String>) -> Key {
    Key { file: file.unwrap_or_default(), line, words: words(&title.unwrap_or_default()) }
}

/// Achados válidos de execuções anteriores do mesmo alvo (PR ou branch local) que o review `run_id` não repete.
pub fn for_run(conn: &Connection, run_id: &str) -> AppResult<Vec<Resolved>> {
    let (status, pr_id, repo, branch, sha, started): (String, Option<i64>, Option<String>, Option<String>, Option<String>, String) =
        conn.query_row(
            "SELECT status, pr_id, repo_slug, branch, source_sha, started_at FROM review_runs WHERE id = ?1",
            [run_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
    // sem commit gravado não há como saber se o código mudou; execução que falhou não tem achados para comparar
    let Some(sha) = sha.filter(|_| status == "completed") else { return Ok(vec![]) };

    let mut cur_stmt = conn.prepare("SELECT file, line, title FROM findings WHERE run_id = ?1 AND validation = 'ok'")?;
    let current: Vec<Key> = cur_stmt
        .query_map([run_id], |r| Ok(key(r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;

    let mut runs = conn.prepare(
        "SELECT id, started_at FROM review_runs
         WHERE status = 'completed' AND id <> ?1 AND started_at < ?2
           AND source_sha IS NOT NULL AND source_sha <> ?3
           AND ((?4 IS NOT NULL AND pr_id = ?4) OR (?4 IS NULL AND pr_id IS NULL AND repo_slug = ?5 AND branch = ?6))
         ORDER BY started_at DESC",
    )?;
    let previous: Vec<(String, String)> = runs
        .query_map(rusqlite::params![run_id, started, sha, pr_id, repo, branch], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;

    let mut kept: Vec<Key> = vec![];
    let mut out = vec![];
    let mut stmt = conn.prepare(
        "SELECT seq, file, line, title FROM findings
         WHERE run_id = ?1 AND validation = 'ok' AND COALESCE(audit_decision, '') <> 'falso_positivo' ORDER BY seq",
    )?;
    for (prev_id, prev_started) in previous {
        let rows: Vec<(i64, Key)> = stmt
            .query_map([&prev_id], |r| Ok((r.get(0)?, key(r.get(1)?, r.get(2)?, r.get(3)?))))?
            .collect::<Result<_, _>>()?;
        for (seq, k) in rows {
            // o mesmo problema pode estar no review atual (continua) ou já ter vindo de um review mais novo
            if current.iter().chain(kept.iter()).any(|o| same_problem(&k, o)) {
                continue;
            }
            kept.push(k);
            out.push(Resolved { run_id: prev_id.clone(), seq, started_at: prev_started.clone() });
            if out.len() >= MAX_RESOLVED {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn setup() -> Connection {
        let conn = db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO review_runs (id, repo_slug, branch, status, source_sha, started_at, run_dir) VALUES
               ('r1', 'back', 'PROJ-1', 'completed', 'aaa', '2026-12-01T10:00:00Z', '/x'),
               ('r2', 'back', 'PROJ-1', 'completed', 'bbb', '2026-12-02T10:00:00Z', '/x');
             INSERT INTO findings (run_id, seq, file, line, title, validation) VALUES
               ('r1', 1, 'app/A.php', 10, 'Divisão por zero no cálculo', 'ok'),
               ('r1', 2, 'app/B.php', 50, 'Permissão não checada', 'ok'),
               ('r1', 3, 'app/C.php', 7, 'Rejeitado', 'rejected');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn achado_que_sumiu_vira_corrigido() {
        let conn = setup();
        // o review novo repete só o A (linha andou 3)
        conn.execute(
            "INSERT INTO findings (run_id, seq, file, line, title, validation) VALUES ('r2', 1, 'app/A.php', 13, 'Outro título', 'ok')",
            [],
        )
        .unwrap();
        let r = for_run(&conn, "r2").unwrap();
        assert_eq!(r.iter().map(|x| (x.run_id.as_str(), x.seq)).collect::<Vec<_>>(), vec![("r1", 2)]);
    }

    #[test]
    fn mesmo_commit_nao_conta_como_corrigido() {
        let conn = setup();
        conn.execute("UPDATE review_runs SET source_sha = 'aaa' WHERE id = 'r2'", []).unwrap();
        assert!(for_run(&conn, "r2").unwrap().is_empty());
    }

    #[test]
    fn titulo_parecido_em_outra_linha_e_o_mesmo_achado() {
        let conn = setup();
        conn.execute(
            "INSERT INTO findings (run_id, seq, file, line, title, validation) VALUES
               ('r2', 1, 'app/A.php', 90, 'Divisão por zero no cálculo do total', 'ok'),
               ('r2', 2, 'app/B.php', 200, 'Permissão não checada no método', 'ok')",
            [],
        )
        .unwrap();
        assert!(for_run(&conn, "r2").unwrap().is_empty());
    }

    #[test]
    fn review_em_andamento_nao_compara() {
        let conn = setup();
        conn.execute("UPDATE review_runs SET status = 'running' WHERE id = 'r2'", []).unwrap();
        assert!(for_run(&conn, "r2").unwrap().is_empty());
    }
}
