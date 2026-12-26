//! "Revisar" em Para eu revisar (2026-11-26, pedido interno) e em Minhas branches (2026-11-27):
//! revisa o PR (ou a branch local) clicado e os outros
//! repositórios da mesma task, cada um com o próprio review e lendo os outros como contexto
//! (`related`). Assim o achado que o review de um lado deixa para o outro (regra do achado
//! cruzado) não fica sem review.
//!
//! - Os PRs abertos da task nos outros repos monitorados (`related::task_prs`: mesma branch ou
//!   mesma chave de card). Ficam de fora os meus (não faz sentido revisar o próprio PR), os rascunhos, os que
//!   já estão revisando e os que já têm review dos mesmos commits.
//! - Os outros clones da pasta, menos os ocultados e os que têm PR da task: a branch local com o
//!   nome da task (a branch ou a chave do card) vira review de branch local, como em Minhas
//!   branches. Branch só no `origin` não é revisada (entra só como contexto). Pula a que já está
//!   revisando ou já foi revisada no mesmo commit.

use std::path::Path;

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use super::{card_key, git, related, repos_root, Host};
use crate::error::{AppError, AppResult};

#[derive(Debug, Serialize)]
pub struct TaskStart {
    /// Review do PR clicado (o painel abre nele).
    pub run_id: String,
    /// Os outros reviews iniciados (`acme-back#12`, `crawler:PROJ-7`).
    pub started: Vec<String>,
    /// O que ficou de fora, com o motivo.
    pub skipped: Vec<String>,
}

struct Other {
    id: i64,
    repo: crate::hosting::RepoRef,
    slug: String,
    label: String,
    authored: bool,
    external: bool,
    draft: bool,
    running: bool,
    /// Pasta do review concluído nos commits atuais do PR, quando há.
    current: Option<String>,
    branch: String,
    key: Option<String>,
    base: String,
    prs: Vec<related::PeerPr>,
}

pub async fn start(host: Host, pr_id: i64) -> AppResult<TaskStart> {
    let run_id = super::start(host.clone(), pr_id)?;
    let (slug, branch, title): (String, String, String) = {
        let state = host.state();
        let conn = state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()))?;
        conn.query_row(
            "SELECT r.slug, p.source_branch, p.title FROM pull_requests p JOIN repositories r ON r.id = p.repository_id
             WHERE p.id = ?1",
            [pr_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    };
    let key = card_key(&branch, &title);
    let (started, skipped) = others(&host, &slug, &branch, key.as_deref()).await?;
    Ok(TaskStart { run_id, started, skipped })
}

/// "Revisar" em Minhas branches (2026-11-27, pedido interno): a branch local clicada e, como no
/// PR, os outros repositórios da mesma task. A chave do card sai do nome da branch.
pub async fn start_branch(host: Host, slug: String, branch: String) -> AppResult<TaskStart> {
    let run_id = super::start_branch(host.clone(), slug.clone(), branch.clone()).await?;
    let key = card_key(&branch, "");
    let (started, skipped) = others(&host, &slug, &branch, key.as_deref()).await?;
    Ok(TaskStart { run_id, started, skipped })
}

/// Começa os reviews dos outros repositórios da task de `slug`/`branch`: os PRs abertos da task
/// nos outros repos monitorados e as branches locais da task nos outros clones sem PR dela.
///
/// Review "já feito" (2026-11-27, pedido interno) é o dos mesmos commits que também leu os
/// repositórios relacionados nos commits de agora (`changed`). Ex.: o back anda para corrigir
/// algo ligado ao front; o front não mudou, mas o review dele leu o back antigo, então revisa de
/// novo. Assim cada clique revisa a task até todos os reviews terem lido os mesmos commits.
async fn others(host: &Host, slug: &str, branch: &str, key: Option<&str>) -> AppResult<(Vec<String>, Vec<String>)> {
    let state = host.state();
    let (others, root, hidden, with_pr) = {
        let conn = state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()))?;
        let prs = related::task_prs(&conn, slug, branch, key)?;
        let mut others = Vec::new();
        for p in &prs {
            let (authored, running, current, title, external, draft): (bool, bool, Option<String>, String, bool, bool) = conn.query_row(
                "SELECT p.category = 'authored',
                        EXISTS (SELECT 1 FROM review_runs WHERE pr_id = p.id AND status = 'running'),
                        (SELECT run_dir FROM review_runs WHERE pr_id = p.id AND status = 'completed'
                           AND substr(source_sha, 1, length(p.source_sha)) = p.source_sha
                           AND substr(dest_sha, 1, length(p.dest_sha)) = p.dest_sha
                         ORDER BY started_at DESC LIMIT 1),
                        p.title, p.external, p.draft
                 FROM pull_requests p WHERE p.id = ?1",
                [p.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )?;
            let other_key = card_key(&p.source_branch, &title);
            let other_prs = related::task_prs(&conn, &p.slug, &p.source_branch, other_key.as_deref())?;
            others.push(Other {
                id: p.id,
                repo: p.repo.clone(),
                slug: p.slug.clone(),
                label: p.label(),
                authored,
                external,
                draft,
                running,
                current,
                branch: p.source_branch.clone(),
                key: other_key,
                base: p.dest_branch.clone(),
                prs: other_prs,
            });
        }
        let with_pr: Vec<String> = prs.iter().map(|p| p.slug.clone()).collect();
        (others, repos_root(&conn)?, crate::branches::hidden(&conn)?, with_pr)
    };

    let mut started = Vec::new();
    let mut skipped = Vec::new();
    for o in others {
        let label = o.label.clone();
        if o.authored {
            skipped.push(format!("{label}: PR meu"));
            continue;
        }
        if o.external {
            skipped.push(format!("{label}: autor de fora do repositório; revise com um clique nele"));
            continue;
        }
        if o.draft {
            skipped.push(format!("{label}: rascunho; revise com um clique nele"));
            continue;
        }
        if o.running {
            skipped.push(format!("{label}: já está revisando"));
            continue;
        }
        let mut why = String::new();
        if let Some(dir) = &o.current {
            let clone = o.repo.clone_path(&root);
            let l = related::Lookup {
                // os vizinhos do clone: no GitHub ele pode estar em `<pasta>/<owner>/`
                root: clone.parent().unwrap_or(&root),
                slug: &o.slug,
                branch: &o.branch,
                key: o.key.as_deref(),
                base: &o.base,
                hidden: &hidden,
                prs: &o.prs,
                branch_reviews: &[],
                local_first: false,
            };
            let moved = changed(&l, Path::new(dir)).await;
            if moved.is_empty() {
                skipped.push(format!("{label}: já revisado nestes commits"));
                continue;
            }
            why = moved_text(&moved);
        }
        match super::start(host.clone(), o.id) {
            Ok(_) => started.push(format!("{label}{why}")),
            Err(e) => skipped.push(format!("{label}: {e}")),
        }
    }

    // os outros clones da pasta com a branch da task e sem PR dela
    let names = related::task_names(branch, key);
    for clone in related::clones(&root) {
        if clone == slug || hidden.contains(&clone) || with_pr.contains(&clone) {
            continue;
        }
        let repo = root.join(&clone);
        let Some(refname) = related::find_ref(&repo, &names, true).await else { continue };
        let Some(name) = refname.strip_prefix("refs/heads/") else {
            let name = refname.trim_start_matches("refs/remotes/");
            skipped.push(format!("{clone}: {name} só no origin, sem branch local (entra só como contexto)"));
            continue;
        };
        let label = format!("{clone}:{name}");
        let tip = git::run(&repo, &["rev-parse", &format!("{refname}^{{commit}}")]).await.unwrap_or_default();
        let (running, last, prs) = {
            let conn = state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()))?;
            let running = conn
                .query_row(
                    "SELECT 1 FROM review_runs WHERE repo_slug = ?1 AND branch = ?2 AND status = 'running'",
                    params![clone, name],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            let last: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT source_sha, run_dir, COALESCE(base_branch, '') FROM review_runs
                     WHERE repo_slug = ?1 AND branch = ?2 AND status = 'completed'
                     ORDER BY started_at DESC LIMIT 1",
                    params![clone, name],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let prs = related::task_prs(&conn, &clone, name, card_key(name, "").as_deref())?;
            (running, last, prs)
        };
        if running {
            skipped.push(format!("{label}: já está revisando"));
            continue;
        }
        let mut why = String::new();
        if let Some((_, dir, base)) = last.filter(|(sha, ..)| !tip.is_empty() && *sha == tip) {
            let other_key = card_key(name, "");
            let l = related::Lookup {
                root: &root,
                slug: &clone,
                branch: name,
                key: other_key.as_deref(),
                base: &base,
                hidden: &hidden,
                prs: &prs,
                branch_reviews: &[],
                local_first: true,
            };
            let moved = changed(&l, Path::new(&dir)).await;
            if moved.is_empty() {
                skipped.push(format!("{label}: já revisada neste commit"));
                continue;
            }
            why = moved_text(&moved);
        }
        match super::start_branch(host.clone(), clone.clone(), name.to_owned()).await {
            Ok(_) => started.push(format!("{label}{why}")),
            Err(e) => skipped.push(format!("{label}: {e}")),
        }
    }
    Ok((started, skipped))
}

/// Repositórios relacionados que mudaram desde o review da pasta `run_dir`: os que ele leu em
/// outro commit da task e os que ganharam ou perderam a branch da task. Vazio: o review leu o
/// que leria agora. O que está na base não conta (`related::task_commits`).
async fn changed(l: &related::Lookup<'_>, run_dir: &Path) -> Vec<String> {
    let now = related::task_commits(l).await;
    let then = related::read_commits(run_dir);
    let mut out: Vec<String> = now
        .iter()
        .filter(|x| !then.contains(x))
        .chain(then.iter().filter(|x| !now.contains(x)))
        .map(|(s, _)| s.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn moved_text(moved: &[String]) -> String {
    format!(" (mesmos commits, mas {} mudou desde o último review)", moved.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn irmao_em_rascunho_nao_comeca() {
        let dir = std::env::temp_dir().join(format!("prr-rascunho-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conn = crate::db::open_in_memory().unwrap();
        crate::db::set_setting(&conn, "repos.root", &serde_json::json!(dir)).unwrap();
        conn.execute_batch(
            "INSERT INTO repositories (id, workspace, slug) VALUES (1, 'ws', 'acme-back'), (2, 'ws', 'acme-front');
             INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch,
               source_sha, dest_sha, state, created_on, updated_on, category, draft)
             VALUES (2, 2, 30, 't', 'u', '{a}', 'PROJ-7', 'dev', 's', 'd', 'OPEN', 'x', 'x', 'review_requested', 1);",
        )
        .unwrap();
        let host = Host::Cli(super::super::CliHost::with_slots(conn, dir.join("app.db"), 0));
        let (started, skipped) = others(&host, "acme-back", "PROJ-7", Some("PROJ-7")).await.unwrap();
        assert!(started.is_empty(), "{started:?}");
        assert!(skipped.len() == 1 && skipped[0].contains("rascunho"), "{skipped:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
