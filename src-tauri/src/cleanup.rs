//! Apaga os arquivos dos PRs mesclados ou recusados: worktrees, cópias e logs de cada review e
//! de cada correção. O histórico (achados, custos, conversa) fica no banco.
//!
//! O sync só sabe que o PR saiu da lista (`GONE`), o que também acontece quando a pessoa deixa de
//! ser revisora. Por isso o provedor é consultado antes de apagar.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use crate::error::{AppError, AppResult};
use crate::fix;
use crate::hosting::{Provider, RepoRef};
use crate::review::{self, Host, related};

/// O que as telas e o terminal ainda leem de um review antigo.
const KEEP: [&str; 6] = ["run.log", "card-check.json", "delivery.json", "card.md", "findings.json", "manifest.json"];
/// PRs consultados no provedor por rodada.
const MAX_CHECKS: usize = 50;

/// Situação do PR no provedor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PrState {
    Open,
    Merged,
    Declined,
}

impl PrState {
    /// O `state` do banco; `None` enquanto está aberto.
    pub(crate) fn closed(self) -> Option<&'static str> {
        match self {
            PrState::Open => None,
            PrState::Merged => Some("MERGED"),
            PrState::Declined => Some("DECLINED"),
        }
    }
}

struct Gone {
    id: i64,
    repo: RepoRef,
    number: i64,
    /// Já confirmado como fechado; falta apagar o que estava em uso da outra vez.
    known: bool,
}

fn with_db<T>(host: &Host, f: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
    f(&*host.state().db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()))?)
}

fn data_dir(host: &Host) -> PathBuf {
    host.state().db_path.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Procura os PRs que saíram da lista e apaga os arquivos dos que fecharam. Devolve quantos PRs.
pub async fn closed_prs(host: &Host) -> usize {
    let found = with_db(host, gone).unwrap_or_else(|e| {
        eprintln!("limpeza: {e}");
        Vec::new()
    });
    let mut cleaned = 0;
    for g in found.into_iter().take(MAX_CHECKS) {
        if !g.known {
            let state = match Provider::connect(g.repo.kind, &host.state().db, host.state().secrets.as_ref()).await {
                Ok(p) => p.pr_state(&g.repo, g.number).await,
                Err(e) => Err(e),
            };
            match state {
                Ok(s) => match s.closed() {
                    Some(s) => mark(host, g.id, s),
                    None => continue,
                },
                Err(e) => {
                    eprintln!("limpeza: {}: {e}", g.repo.label(g.number));
                    continue;
                }
            }
        }
        cleaned += usize::from(remove_files(host, g.id).await);
    }
    cleaned
}

/// PR que o webhook avisou que fechou.
pub async fn pr_closed(host: &Host, pr_id: i64, state: PrState) -> bool {
    if let Some(s) = state.closed() {
        mark(host, pr_id, s);
    }
    remove_files(host, pr_id).await
}

fn mark(host: &Host, pr_id: i64, state: &str) {
    let done =
        with_db(host, |c| Ok(c.execute("UPDATE pull_requests SET state = ?1 WHERE id = ?2", params![state, pr_id])?));
    if let Err(e) = done {
        eprintln!("limpeza: {e}");
    }
}

/// PRs fora da lista que ainda têm o que apagar.
fn gone(conn: &Connection) -> AppResult<Vec<Gone>> {
    let rows: Vec<Gone> = conn
        .prepare(
            "SELECT p.id, r.provider, r.workspace, r.slug, p.bb_id, p.state != 'GONE'
             FROM pull_requests p JOIN repositories r ON r.id = p.repository_id
             WHERE p.state IN ('GONE', 'MERGED', 'DECLINED') ORDER BY p.updated_on DESC",
        )?
        .query_map([], |r| {
            let repo = RepoRef::from_row(&r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)?;
            Ok(Gone { id: r.get(0)?, repo, number: r.get(4)?, known: r.get(5)? })
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for g in rows {
        let runs = runs_of(conn, g.id)?.iter().any(|(_, dir)| !leftovers(dir).is_empty());
        if runs || fixes_of(conn, g.id)?.iter().any(|(_, dir)| dir.exists()) {
            out.push(g);
        }
    }
    Ok(out)
}

fn dirs(conn: &Connection, sql: &str, pr_id: i64) -> AppResult<Vec<(String, PathBuf)>> {
    Ok(conn
        .prepare(sql)?
        .query_map([pr_id], |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?))))?
        .collect::<Result<_, _>>()?)
}

fn runs_of(conn: &Connection, pr_id: i64) -> AppResult<Vec<(String, PathBuf)>> {
    dirs(conn, "SELECT id, run_dir FROM review_runs WHERE pr_id = ?1 AND status != 'running'", pr_id)
}

/// Correções sem trabalho da pessoa: sugestão aprovada e ainda sem push fica até ela decidir.
fn fixes_of(conn: &Connection, pr_id: i64) -> AppResult<Vec<(String, PathBuf)>> {
    dirs(
        conn,
        "SELECT id, run_dir FROM fix_sessions s WHERE pr_id = ?1 AND status NOT IN ('analyzing', 'committing', 'committed')
           AND (status IN ('pushed', 'cancelled')
                OR NOT EXISTS (SELECT 1 FROM fix_comments c WHERE c.fix_id = s.id AND c.applied_at IS NOT NULL))",
        pr_id,
    )
}

fn leftovers(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter(|e| !KEEP.iter().any(|k| e.file_name() == *k)).map(|e| e.path()).collect()
}

async fn remove_files(host: &Host, pr_id: i64) -> bool {
    let data = data_dir(host);
    let (runs, fixes) = match with_db(host, |c| Ok((runs_of(c, pr_id)?, fixes_of(c, pr_id)?))) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("limpeza: {e}");
            return false;
        }
    };
    let mut removed = false;
    for (id, dir) in runs {
        if inside(&dir, &data.join("runs")) && !review::busy(host.state(), &id, &dir) {
            removed |= empty(&dir).await;
        }
    }
    for (id, dir) in fixes {
        if inside(&dir, &data.join("fixes")) && dir.exists() && !fix::busy(host, &id) {
            removed |= empty(&dir).await;
            let _ = std::fs::remove_dir_all(&dir);
            let _ = with_db(host, |c| {
                Ok(c.execute(
                    "UPDATE fix_sessions SET status = 'cancelled', stage = 'PR fechado' WHERE id = ?1 AND status IN ('ready', 'failed')",
                    [&id],
                )?)
            });
        }
    }
    removed
}

/// Só apaga pasta de execução do próprio app, nunca o que um caminho estranho no banco apontar.
fn inside(dir: &Path, parent: &Path) -> bool {
    dir.parent() == Some(parent) && !dir.is_symlink()
}

/// Esvazia a pasta, menos o `KEEP`. Worktree sai pelo git, para o clone não guardar referência.
async fn empty(dir: &Path) -> bool {
    let found = leftovers(dir);
    for p in &found {
        if p.is_dir() && !p.is_symlink() {
            related::remove(p).await;
            let _ = std::fs::remove_dir_all(p);
        } else {
            let _ = std::fs::remove_file(p);
        }
    }
    !found.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::CliHost;

    fn base(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("crivo-limpeza-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        assert!(
            std::process::Command::new("git").current_dir(dir).args(who).args(args).output().unwrap().status.success()
        );
    }

    /// PR `state` com um review (worktree de chat, log grande e `run.log`) e uma correção.
    fn setup(name: &str, state: &str) -> (Host, PathBuf, PathBuf) {
        let dir = base(name);
        let repo = dir.join("clone");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let (run, fx) = (dir.join("runs/r1"), dir.join("fixes/f1"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&fx).unwrap();
        git(&repo, &["worktree", "add", "-q", "--detach", &run.join("chat-wt").display().to_string()]);
        for f in ["run.log", "review-sonnet.log"] {
            std::fs::write(run.join(f), "x").unwrap();
        }
        std::fs::write(fx.join("items-1.json"), "[]").unwrap();
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO repositories (id, provider, workspace, slug) VALUES (1, 'github', 'acme', 'app');
             INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch,
               source_sha, dest_sha, state, created_on, updated_on, category)
             VALUES (1, 1, 7, 't', 'u', 'a', 'b', 'main', 's', 'd', '{state}', 'x', 'x', 'review_requested');
             INSERT INTO review_runs (id, pr_id, status, run_dir) VALUES ('r1', 1, 'completed', '{}');
             INSERT INTO fix_sessions (id, kind, pr_id, run_dir, status) VALUES ('f1', 'pr', 1, '{}', 'ready');",
            run.display(),
            fx.display()
        ))
        .unwrap();
        (Host::Cli(CliHost::for_test(conn, dir.join("app.db"))), dir, repo)
    }

    #[tokio::test]
    async fn pr_fechado_perde_os_arquivos_e_guarda_o_log() {
        let (host, dir, repo) = setup("fechado", "OPEN");
        assert!(pr_closed(&host, 1, PrState::Merged).await);
        assert!(dir.join("runs/r1/run.log").exists(), "o painel ainda lê o log");
        assert!(!dir.join("runs/r1/chat-wt").exists() && !dir.join("runs/r1/review-sonnet.log").exists());
        assert!(!dir.join("fixes/f1").exists());
        let wts = std::process::Command::new("git").current_dir(&repo).args(["worktree", "list"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&wts.stdout).lines().count(), 1, "o clone não guarda o worktree");
        let state: String =
            with_db(&host, |c| Ok(c.query_row("SELECT state FROM pull_requests", [], |r| r.get(0))?)).unwrap();
        assert_eq!(state, "MERGED");
        assert!(with_db(&host, gone).unwrap().is_empty(), "nada mais a apagar");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn pr_aberto_e_correcao_aprovada_ficam() {
        let (host, dir, _) = setup("fica", "OPEN");
        assert!(with_db(&host, gone).unwrap().is_empty(), "PR aberto não entra");
        with_db(&host, |c| {
            Ok(c.execute_batch(
                "INSERT INTO fix_comments (fix_id, seq, bb_comment_id, body, status, applied_at) VALUES ('f1', 1, 1, 'x', 'applied', 'x')",
            )?)
        })
        .unwrap();
        pr_closed(&host, 1, PrState::Declined).await;
        assert!(dir.join("fixes/f1").exists(), "sugestão aprovada e sem push não se perde");
        assert!(!dir.join("runs/r1/chat-wt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn so_pasta_do_proprio_app() {
        let runs = Path::new("/dados/runs");
        assert!(inside(Path::new("/dados/runs/r1"), runs));
        for fora in ["/dados/runs", "/home/x", "/dados/runs/r1/wt", "/"] {
            assert!(!inside(Path::new(fora), runs), "{fora}");
        }
    }
}
