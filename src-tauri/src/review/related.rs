//! Repositórios relacionados da task: worktrees `--detach`, só leitura, de outros repositórios,
//! para o agente conferir o que vem de lá (resposta da API, validação, permissão, dado gravado
//! ou lido) em vez de concluir que não dá para saber. Usado pelo review (Sonnet e Opus), pelo
//! chat do review e pela correção de comentários. Ficam em `<dir>/<slug>`, um por repositório.
//!
//! - **O par** sai do nome do repo: `<x>-front` ↔ `<x>-back`, na mesma pasta dos clones. A mesma
//!   task de lá é o PR aberto com a mesma branch ou a mesma chave de card (`review::card_key`: da
//!   branch, senão do título), para pegar quem não dá à branch o nome do card (2026-11-26). Ref:
//!   a branch desse PR, senão a branch do card, senão a base do PR, senão o `origin/HEAD`.
//! - **Os outros clones da pasta** (2026-11-26), menos os ocultados em Minhas branches: entram
//!   só os que têm a branch da task (a do PR aberto de lá, a mesma branch ou a chave do card),
//!   no `origin` ou local. Sem a branch, ficam de fora (nada de base). Sem rede: vale o que o
//!   clone tem (o Atualizar busca os repos monitorados). Ex.: um crawler mexido no mesmo card.
//! - O review busca a branch do par antes (`fetch`); o chat e a correção não usam a rede.
//! - O checkout do usuário nos outros repos não é tocado (pode estar em outra branch ou sujo).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use super::git;
use crate::error::AppResult;
use crate::hosting::RepoRef;

#[derive(Clone)]
pub struct Related {
    pub slug: String,
    pub dir: PathBuf,
    pub sha: String,
    /// `true` quando é a branch da mesma task (do PR de lá ou com o mesmo nome);
    /// `false` quando o par caiu na base.
    pub same_branch: bool,
    /// Ref usado: `origin/<branch>`, ou `<branch>` quando é a branch local.
    pub reference: String,
    /// PR aberto lá com a mesma task (`acme-back#12`), quando há.
    pub pr: Option<String>,
    /// O repositório tem review próprio desta task: o PR de lá, ou a branch revisada à parte
    /// (o "Revisar" revisa todos os repositórios da task, `review::task`).
    pub own_review: bool,
    /// `true` no par front ↔ back; `false` noutro clone da pasta com a branch da task.
    pub peer: bool,
}

impl Related {
    fn location(&self, branch: &str) -> String {
        let local = if self.reference.starts_with("origin/") { "" } else { "local " };
        if self.same_branch {
            format!("na branch {local}{} do mesmo card", self.reference)
        } else {
            format!(
                "em {} (o clone não tem a branch {branch}: é o código da base, sem as mudanças desta task do outro lado)",
                self.reference
            )
        }
    }

    fn role(&self) -> &'static str {
        if self.peer {
            "o outro lado da task (front ↔ back)"
        } else {
            "outro repositório da pasta com a branch desta task"
        }
    }

    fn short_sha(&self) -> &str {
        &self.sha[..self.sha.len().min(12)]
    }

    /// Linha do prompt que apresenta o projeto ao agente (chat e correção).
    pub fn prompt_line(&self, branch: &str) -> String {
        let pr = self.pr.as_ref().map(|p| format!(" (PR {p})")).unwrap_or_default();
        format!(
            "PROJETO_RELACIONADO: {slug} em {dir}, {where}{pr}, commit {sha}. É {role}, só para leitura: quando a \
resposta depende do que vem de lá (resposta da API, validação, regra de negócio, permissão, dado gravado, lido ou \
filtrado), confira no código dele antes de concluir que não dá para saber, citando `arquivo:linha` com o caminho do \
projeto. O que o PR mudou continua sendo só o do WORKTREE.",
            slug = self.slug,
            dir = self.dir.display(),
            r#where = self.location(branch),
            sha = self.short_sha(),
            role = self.role(),
        )
    }

    fn review_item(&self, branch: &str) -> String {
        let review = match (&self.pr, self.own_review) {
            (Some(p), _) => format!("PR {p}, com review próprio"),
            (None, true) => "branch revisada à parte, com review próprio".into(),
            (None, false) => "sem PR desta task nem review da branch, então sem review próprio".into(),
        };
        format!(
            "- {slug} em {dir}: {role}, {where}, commit {sha}; {review}.",
            slug = self.slug,
            dir = self.dir.display(),
            role = self.role(),
            r#where = self.location(branch),
            sha = self.short_sha(),
        )
    }
}

/// `OTHER_SIDE` do review (vai ao `branch-reviewer` pela skill e ao auditor), com a regra do
/// achado cruzado: cada review registra só o que se corrige no próprio projeto, para o mesmo
/// problema não aparecer em dois reviews; o que é de um repositório sem review próprio fica aqui.
pub fn review_text(list: &[Related], branch: &str) -> String {
    let items: Vec<String> = list.iter().map(|r| r.review_item(branch)).collect();
    format!(
        "Repositórios relacionados da task, cada um num worktree só de leitura. Leia para conferir o contrato com \
eles: entre front e back, endpoint, campos e nomes, enums, validação, permissão, formato da resposta e dos erros; \
com os outros, o dado que um grava e o outro lê (tabela, colunas, formato), fila e endpoint. Todo achado é deste \
projeto, com arquivo e linha no WORKTREE; nunca aponte arquivo de outro repositório. Contrato quebrado: registre \
quando a correção é deste lado, isto é, quando este lado diverge do card. Quando quem diverge é o outro repositório \
e ele tem review próprio, não registre (o review dele registra); quando ele não tem review próprio, registre aqui, \
no ponto deste lado que usa o contrato, dizendo na descrição que a correção é em <repositório>. Quando o card não \
decide, o achado é do front (entre front e back) ou do repositório que consome o dado (o que lê o que o outro grava \
ou envia); se esse for o outro e ele tiver review próprio, não registre aqui. Com repositório que está na base, sem \
mudanças desta task, contrato quebrado é sempre deste lado.\n{}",
        items.join("\n")
    )
}

/// `acme-front` ↔ `acme-back`.
pub fn peer_slug(slug: &str) -> Option<String> {
    if let Some(p) = slug.strip_suffix("-front") {
        Some(format!("{p}-back"))
    } else {
        slug.strip_suffix("-back").map(|p| format!("{p}-front"))
    }
}

/// O PR (`source_branch`, `title`) é da mesma task: mesma branch, sem diferenciar maiúsculas,
/// ou mesma chave de card.
pub fn same_task(source_branch: &str, title: &str, branch: &str, key: Option<&str>) -> bool {
    source_branch.eq_ignore_ascii_case(branch) || key.is_some_and(|k| super::card_key(source_branch, title).as_deref() == Some(k))
}

/// PR aberto do outro lado da task.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerPr {
    pub id: i64,
    pub repo: RepoRef,
    pub slug: String,
    pub bb_id: i64,
    pub source_branch: String,
    pub dest_branch: String,
}

impl PeerPr {
    pub fn label(&self) -> String {
        self.repo.label(self.bb_id)
    }
}

/// PRs abertos da mesma task (`same_task`) nos outros repos monitorados, um por repo, em ordem de
/// repo. A mesma branch vale mais que a mesma chave; entre iguais, o atualizado por último.
pub fn task_prs(conn: &Connection, slug: &str, branch: &str, key: Option<&str>) -> AppResult<Vec<PeerPr>> {
    let mut stmt = conn.prepare(
        "SELECT p.id, r.slug, p.bb_id, p.source_branch, p.dest_branch, p.title, r.provider, r.workspace FROM pull_requests p
         JOIN repositories r ON r.id = p.repository_id
         WHERE p.state = 'OPEN' AND r.slug != ?1 ORDER BY r.slug, p.updated_on DESC",
    )?;
    let rows: Vec<(i64, String, i64, String, String, String, RepoRef)> = stmt
        .query_map([slug], |r| {
            let repo = RepoRef::from_row(&r.get::<_, String>(6)?, r.get(7)?, r.get(1)?)?;
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, repo))
        })?
        .collect::<Result<_, _>>()?;
    let mut slugs: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    slugs.dedup();
    Ok(slugs
        .into_iter()
        .filter_map(|s| {
            let side = || rows.iter().filter(move |r| r.1 == s);
            side()
                .find(|r| r.3.eq_ignore_ascii_case(branch))
                .or_else(|| side().find(|r| same_task(&r.3, &r.5, branch, key)))
        })
        .map(|(id, slug, bb_id, src, dest, _, repo)| PeerPr {
            id: *id,
            repo: repo.clone(),
            slug: slug.clone(),
            bb_id: *bb_id,
            source_branch: src.clone(),
            dest_branch: dest.clone(),
        })
        .collect())
}

/// Ref do outro repo: a primeira das `branches` em `origin` (sem diferenciar maiúsculas), senão
/// a base, senão o `origin/HEAD`. O `bool` diz se é uma das `branches`.
async fn pick(repo: &Path, branches: &[&str], base: &str) -> Option<(String, bool)> {
    let refs = git::run(repo, &["for-each-ref", "--format=%(refname)", "refs/remotes/origin/"]).await.ok()?;
    let find = |name: &str| {
        let want = format!("refs/remotes/origin/{name}");
        refs.lines().map(str::trim).find(|r| r.eq_ignore_ascii_case(&want)).map(str::to_owned)
    };
    if let Some(r) = branches.iter().find_map(|b| find(b)) {
        return Some((r, true));
    }
    if let Some(r) = find(base) {
        return Some((r, false));
    }
    let head = git::run(repo, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).await.ok()?;
    (!head.is_empty()).then_some((head, false))
}

/// Busca as `branches` no `origin` do clone, uma por vez (a que não existe lá não impede as
/// outras). Falha não para nada: o `prepare` usa o que o clone já tem.
pub async fn fetch(repo: &Path, branches: &[&str]) -> Vec<String> {
    let mut failed = Vec::new();
    for b in branches {
        let spec = format!("+refs/heads/{b}:refs/remotes/origin/{b}");
        if git::run(repo, &["fetch", "-q", "origin", &spec]).await.is_err() {
            failed.push((*b).to_owned());
        }
    }
    failed
}

/// Cria (ou move para a ponta atual) o worktree do outro projeto em `dir`. `peer` é o PR do
/// outro lado (`peer_pr`), quando há. `None` quando o repo não tem par, o clone do par não existe
/// ou o git falhou: o agente segue só com o próprio repo.
#[cfg(test)]
pub async fn prepare(root: &Path, slug: &str, peer: Option<&PeerPr>, branch: &str, base: &str, dir: &Path) -> Option<Related> {
    let t = peer_target(root, slug, peer, branch, base).await?;
    let sha = checkout(&t.repo, &t.refname, dir).await?;
    Some(t.related(dir.to_path_buf(), sha, &[]))
}

/// Um repositório relacionado escolhido, antes do worktree.
struct Target<'a> {
    slug: String,
    repo: PathBuf,
    refname: String,
    same_branch: bool,
    peer: bool,
    /// PR aberto da task lá (`task_prs`), quando há.
    pr: Option<&'a PeerPr>,
}

impl Target<'_> {
    fn related(self, dir: PathBuf, sha: String, branch_reviews: &[String]) -> Related {
        let reference = self.refname.trim_start_matches("refs/remotes/").trim_start_matches("refs/heads/").to_owned();
        let on_pr = |p: &&PeerPr| {
            reference.eq_ignore_ascii_case(&p.source_branch) || reference.eq_ignore_ascii_case(&format!("origin/{}", p.source_branch))
        };
        let pr = self.pr.filter(on_pr).map(PeerPr::label);
        let own_review = pr.is_some() || (self.same_branch && branch_reviews.contains(&self.slug));
        Related { slug: self.slug, dir, sha, same_branch: self.same_branch, reference, pr, peer: self.peer, own_review }
    }
}

/// O par front ↔ back (`prepare`): a branch do PR de lá, senão a da task, senão a base.
async fn peer_target<'a>(root: &Path, slug: &str, peer: Option<&'a PeerPr>, branch: &str, base: &str) -> Option<Target<'a>> {
    let peer_slug = peer_slug(slug)?;
    let repo = peer.map_or_else(|| root.join(&peer_slug), |p| p.repo.clone_path(root));
    if !repo.join(".git").exists() {
        return None;
    }
    let branches: Vec<&str> = peer.map(|p| p.source_branch.as_str()).into_iter().chain([branch]).collect();
    let (refname, same_branch) = pick(&repo, &branches, base).await?;
    Some(Target { slug: peer_slug, repo, refname, same_branch, peer: true, pr: peer })
}

/// Worktree `--detach` de `repo` em `dir` no `refname` (cria, ou move o que já existe). Devolve o commit.
async fn checkout(repo: &Path, refname: &str, dir: &Path) -> Option<String> {
    let sha = git::run(repo, &["rev-parse", &format!("{refname}^{{commit}}")]).await.ok()?;
    if dir.join(".git").exists() {
        let head = git::run(dir, &["rev-parse", "HEAD"]).await.unwrap_or_default();
        // só leitura para o agente; o --force só descarta o que nunca deveria estar lá
        if head != sha {
            git::run(dir, &["checkout", "-q", "--force", "--detach", &sha]).await.ok()?;
        }
    } else {
        git::run(repo, &["worktree", "add", "-q", "--detach", &dir.display().to_string(), &sha]).await.ok()?;
    }
    Some(sha)
}

/// Até quantos clones além do par entram (cada um é um worktree e um `--add-dir`).
const MAX_OTHERS: usize = 6;

/// O que a busca dos repositórios relacionados precisa saber da task.
pub struct Lookup<'a> {
    /// Pasta dos clones.
    pub root: &'a Path,
    pub slug: &'a str,
    pub branch: &'a str,
    pub key: Option<&'a str>,
    /// Base do PR (o par cai nela quando não tem a branch).
    pub base: &'a str,
    /// Clones ocultados em Minhas branches: ficam de fora (o par front ↔ back, não).
    pub hidden: &'a [String],
    /// PRs abertos da mesma task nos outros repos (`task_prs`).
    pub prs: &'a [PeerPr],
    /// Repos cuja branch da task tem review próprio, sem PR (`branch_reviews`).
    pub branch_reviews: &'a [String],
    /// Review de branch local: a branch local antes da do `origin`.
    pub local_first: bool,
}

/// Todos os repositórios relacionados, cada um em `<dir>/<slug>`: o par front ↔ back (`prepare`,
/// com a base quando não tem a branch) e os outros clones da pasta que têm a branch da task.
/// Remove o que sobrou de uma busca anterior. Vazio quando não há nenhum: tudo bem, o agente
/// segue só com o próprio repo.
pub async fn gather(l: &Lookup<'_>, dir: &Path) -> Vec<Related> {
    // pasta antiga, de antes de 2026-11-26: o próprio `dir` era o worktree do par
    if dir.join(".git").is_file() {
        remove(dir).await;
    }
    let _ = std::fs::create_dir_all(dir);
    let mut out = Vec::new();
    for t in targets(l).await {
        let wt = dir.join(&t.slug);
        let Some(sha) = checkout(&t.repo, &t.refname, &wt).await else { continue };
        out.push(t.related(wt, sha, l.branch_reviews));
    }
    // o que uma busca anterior (outra pergunta do chat) criou e agora não vale mais
    for wt in worktrees(dir) {
        if !out.iter().any(|r| r.dir == wt) {
            remove(&wt).await;
        }
    }
    if out.is_empty() {
        let _ = std::fs::remove_dir(dir);
    }
    out
}

/// Os repositórios relacionados que `gather` usa, sem criar worktree: o par front ↔ back e os
/// outros clones da pasta, menos os ocultados, que têm a branch da task (até `MAX_OTHERS`).
async fn targets<'a>(l: &Lookup<'a>) -> Vec<Target<'a>> {
    let mut out = Vec::new();
    let peer = peer_slug(l.slug);
    if let Some(p) = &peer {
        let pr = l.prs.iter().find(|x| &x.slug == p);
        if let Some(t) = peer_target(l.root, l.slug, pr, l.branch, l.base).await {
            out.push(t);
        }
    }
    let names = task_names(l.branch, l.key);
    let mut others = 0;
    for slug in clones(l.root) {
        if others >= MAX_OTHERS {
            break;
        }
        if slug == l.slug || peer.as_deref() == Some(slug.as_str()) || l.hidden.contains(&slug) {
            continue;
        }
        let pr = l.prs.iter().find(|x| x.slug == slug);
        let wanted: Vec<&str> = pr
            .map(|p| p.source_branch.as_str())
            .filter(|b| !git::is_protected(b))
            .into_iter()
            .chain(names.iter().copied())
            .collect();
        let repo = pr.map_or_else(|| l.root.join(&slug), |p| p.repo.clone_path(l.root));
        let Some(refname) = find_ref(&repo, &wanted, l.local_first).await else { continue };
        out.push(Target { slug, repo, refname, same_branch: true, peer: false, pr });
        others += 1;
    }
    out
}

/// Commits da task nos repositórios relacionados que um review leria agora (`gather`, sem
/// worktree), em ordem de repo. O repo que caiu na base fica de fora: a base anda sem a task.
pub async fn task_commits(l: &Lookup<'_>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for t in targets(l).await {
        if !t.same_branch {
            continue;
        }
        if let Ok(sha) = git::run(&t.repo, &["rev-parse", &format!("{}^{{commit}}", t.refname)]).await {
            out.push((t.slug, sha));
        }
    }
    out.sort();
    out
}

/// Os mesmos commits que o review da pasta `run_dir` leu, pelo `manifest.json`
/// (`other_side.repos`, só os com `same_card`). Sem manifest ou sem relacionados: vazio.
pub fn read_commits(run_dir: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(run_dir.join("manifest.json")) else { return Vec::new() };
    let Ok(m) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let mut out: Vec<(String, String)> = m["other_side"]["repos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["same_card"].as_bool() == Some(true))
        .filter_map(|r| Some((r["repo_name"].as_str()?.to_owned(), r["sha"].as_str()?.to_owned())))
        .collect();
    out.sort();
    out
}

/// Nomes da branch da task nos outros repos: a própria branch e a chave do card, sem repetir e
/// sem branch protegida.
pub fn task_names<'a>(branch: &'a str, key: Option<&'a str>) -> Vec<&'a str> {
    let mut names: Vec<&str> = Vec::new();
    for n in [Some(branch), key].into_iter().flatten() {
        if !git::is_protected(n) && !names.iter().any(|m| m.eq_ignore_ascii_case(n)) {
            names.push(n);
        }
    }
    names
}

/// Repos com review da branch da task (`names`) rodando ou concluído, sem PR (branch local).
pub fn branch_reviews(conn: &Connection, names: &[&str]) -> AppResult<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT repo_slug, branch FROM review_runs
         WHERE pr_id IS NULL AND repo_slug IS NOT NULL AND status IN ('running', 'completed')",
    )?;
    let rows: Vec<(String, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let mut out: Vec<String> =
        rows.into_iter().filter(|(_, b)| names.iter().any(|n| n.eq_ignore_ascii_case(b))).map(|(s, _)| s).collect();
    out.sort();
    out.dedup();
    Ok(out)
}

/// Clones git da pasta (não os worktrees), em ordem de nome, como em Minhas branches.
pub fn clones(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut out: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().join(".git").is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| !n.starts_with('.'))
        .collect();
    out.sort();
    out
}

/// A primeira das `names` (sem diferenciar maiúsculas) no `origin` ou como branch local; com
/// `local_first`, a local vem antes.
pub async fn find_ref(repo: &Path, names: &[&str], local_first: bool) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let refs = git::run(repo, &["for-each-ref", "--format=%(refname)", "refs/heads/", "refs/remotes/origin/"]).await.ok()?;
    let find = |prefix: &str, name: &str| {
        let want = format!("{prefix}{name}");
        refs.lines().map(str::trim).find(|r| r.eq_ignore_ascii_case(&want)).map(str::to_owned)
    };
    let order = if local_first { ["refs/heads/", "refs/remotes/origin/"] } else { ["refs/remotes/origin/", "refs/heads/"] };
    names.iter().find_map(|n| order.iter().find_map(|p| find(p, n)))
}

/// Os worktrees em `dir`: o próprio `dir` (pasta antiga, um worktree só) ou os de dentro dele.
pub fn worktrees(dir: &Path) -> Vec<PathBuf> {
    if dir.join(".git").is_file() {
        return vec![dir.to_path_buf()];
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.join(".git").is_file()).collect();
    out.sort();
    out
}

/// Repo dono de um worktree, pelo `.git` dele (`gitdir: <repo>/.git/worktrees/<nome>`).
pub fn owner_repo(wt: &Path) -> Option<PathBuf> {
    let gitfile = std::fs::read_to_string(wt.join(".git")).ok()?;
    gitfile.trim().strip_prefix("gitdir: ").and_then(|p| Path::new(p).ancestors().nth(3)).map(Path::to_path_buf)
}

/// Remove os worktrees dos repositórios relacionados em `dir` (ou o próprio `dir`, se for um) e a
/// pasta, se ficar vazia.
pub async fn remove(dir: &Path) {
    let mut repos = HashSet::new();
    for wt in worktrees(dir) {
        if let Some(repo) = owner_repo(&wt) {
            let _ = git::raw(&repo, &["worktree", "remove", "--force", &wt.display().to_string()]).await;
            repos.insert(repo);
        }
    }
    for repo in repos {
        let _ = git::raw(&repo, &["worktree", "prune"]).await;
    }
    let _ = std::fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn g(dir: &Path, args: &[&str]) {
        let o = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    #[test]
    fn par_pelo_sufixo() {
        assert_eq!(peer_slug("acme-front").as_deref(), Some("acme-back"));
        assert_eq!(peer_slug("acme-back").as_deref(), Some("acme-front"));
        assert_eq!(peer_slug("acme-site"), None);
    }

    /// Clone do back com `origin/dev` e `origin/PROJ-7`; o front não precisa existir.
    fn setup(name: &str) -> (PathBuf, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("prr-related-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let origin = tmp.join("origin");
        std::fs::create_dir(&origin).unwrap();
        g(&origin, &["init", "-q", "-b", "dev"]);
        g(&origin, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "base"]);
        g(&origin, &["branch", "PROJ-7"]);
        g(&origin, &["checkout", "-q", "PROJ-7"]);
        std::fs::write(origin.join("api.php"), "<?php // PROJ-7\n").unwrap();
        g(&origin, &["add", "."]);
        g(&origin, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "PROJ-7"]);
        g(&origin, &["checkout", "-q", "dev"]);
        let root = tmp.join("projects");
        std::fs::create_dir(&root).unwrap();
        g(&root, &["clone", "-q", origin.to_str().unwrap(), "x-back"]);
        (tmp, root)
    }

    #[tokio::test]
    async fn worktree_na_branch_do_card_ou_na_base() {
        let (tmp, root) = setup("wt");
        let dir = tmp.join("run").join("related");
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();

        // mesma branch, sem diferenciar maiúsculas
        let r = prepare(&root, "x-front", None, "proj-7", "dev", &dir).await.expect("relacionado");
        assert_eq!((r.slug.as_str(), r.same_branch, r.reference.as_str()), ("x-back", true, "origin/PROJ-7"));
        assert!(dir.join("api.php").exists());
        let line = r.prompt_line("proj-7");
        assert!(line.contains("PROJETO_RELACIONADO: x-back em") && line.contains("na branch origin/PROJ-7 do mesmo card"), "{line}");
        assert_eq!(owner_repo(&dir).as_deref(), Some(root.join("x-back").as_path()));

        // sem a branch: cai na base e move o worktree que já existe
        let r = prepare(&root, "x-front", None, "PROJ-8", "dev", &dir).await.expect("relacionado");
        assert_eq!((r.same_branch, r.reference.as_str()), (false, "origin/dev"));
        assert!(!dir.join("api.php").exists());
        assert!(r.prompt_line("PROJ-8").contains("em origin/dev (o clone não tem a branch PROJ-8"));

        // o checkout do usuário fica onde estava
        let head = Command::new("git").args(["branch", "--show-current"]).current_dir(root.join("x-back")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), "dev");

        // branch do PR do outro lado com outro nome (dev que não usa o nome do card) vale primeiro
        let repo = RepoRef::new("bitbucket", "ws", "x-back").unwrap();
        let peer = PeerPr { id: 3, repo, slug: "x-back".into(), bb_id: 3, source_branch: "feature/login".into(), dest_branch: "dev".into() };
        let r = prepare(&root, "x-front", Some(&peer), "PROJ-7", "dev", &dir).await.expect("relacionado");
        assert_eq!((r.same_branch, r.reference.as_str(), r.pr.as_deref()), (true, "origin/PROJ-7", None), "feature/login não existe: cai na do card");
        g(&root.join("x-back"), &["update-ref", "refs/remotes/origin/feature/login", "refs/remotes/origin/dev"]);
        let mut r = prepare(&root, "x-front", Some(&peer), "PROJ-7", "dev", &dir).await.expect("relacionado");
        assert_eq!((r.same_branch, r.reference.as_str(), r.pr.as_deref()), (true, "origin/feature/login", Some("x-back#3")));
        let text = review_text(std::slice::from_ref(&r), "PROJ-7");
        assert!(text.contains("na branch origin/feature/login do mesmo card") && text.contains("PR x-back#3, com review próprio"), "{text}");
        assert!(text.contains("o achado é do front (entre front e back)") && !text.contains("código da base"), "{text}");
        r.same_branch = false;
        r.pr = None;
        r.own_review = false;
        let text = review_text(std::slice::from_ref(&r), "PROJ-7");
        assert!(text.contains("sem PR desta task nem review da branch, então sem review próprio") && text.contains("é o código da base"), "{text}");
        r.own_review = true;
        assert!(review_text(&[r], "PROJ-7").contains("branch revisada à parte, com review próprio"));

        remove(&dir).await;
        assert!(!dir.exists());

        // sem par ou sem o clone do par
        assert!(prepare(&root, "x-back", None, "PROJ-7", "dev", &dir).await.is_none());
        assert!(prepare(&root, "outro", None, "PROJ-7", "dev", &dir).await.is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// O que um review leria agora contra o que o review anterior leu (`review::task`).
    #[tokio::test]
    async fn commits_da_task_nos_relacionados() {
        let (tmp, root) = setup("commits");
        let lookup = |branch: &'static str| Lookup {
            root: &root,
            slug: "x-front",
            branch,
            key: None,
            base: "dev",
            hidden: &[],
            prs: &[],
            branch_reviews: &[],
            local_first: false,
        };
        let back = root.join("x-back");
        let sha = |r: &str| {
            let o = Command::new("git").args(["rev-parse", r]).current_dir(&back).output().unwrap();
            String::from_utf8_lossy(&o.stdout).trim().to_owned()
        };
        let first = sha("origin/PROJ-7");
        assert_eq!(task_commits(&lookup("PROJ-7")).await, [("x-back".to_owned(), first.clone())]);
        // o par na base não conta: a base anda sem a task
        assert!(task_commits(&lookup("PROJ-8")).await.is_empty());
        // o back anda: o commit lido muda
        g(&back, &["update-ref", "refs/remotes/origin/PROJ-7", "refs/remotes/origin/dev"]);
        assert_eq!(task_commits(&lookup("PROJ-7")).await, [("x-back".to_owned(), sha("origin/dev"))]);

        // o que o review gravou no manifest: só os da branch da task
        let run = tmp.join("run-x");
        std::fs::create_dir_all(&run).unwrap();
        assert!(read_commits(&run).is_empty(), "sem manifest");
        let manifest = serde_json::json!({ "other_side": { "repos": [
            { "repo_name": "x-back", "sha": first, "same_card": true },
            { "repo_name": "x-site", "sha": "abc", "same_card": false },
        ] } });
        std::fs::write(run.join("manifest.json"), manifest.to_string()).unwrap();
        assert_eq!(read_commits(&run), [("x-back".to_owned(), first)]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mesma_task_pela_branch_ou_pela_chave() {
        assert!(same_task("proj-7", "x", "PROJ-7", None));
        assert!(same_task("feature/login", "PROJ-7 tela de login", "PROJ-7", Some("PROJ-7")));
        assert!(!same_task("feature/login", "tela de login", "PROJ-7", Some("PROJ-7")));
        assert!(!same_task("PROJ-70", "x", "PROJ-7", Some("PROJ-7")));
    }

    #[test]
    fn pr_do_outro_lado() {
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO repositories (id, workspace, slug) VALUES (1, 'w', 'x-front'), (2, 'w', 'x-back'), (3, 'w', 'y-back');
             INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch,
               source_sha, dest_sha, state, created_on, updated_on, category) VALUES
             (1, 1, 10, 'PROJ-7 tela', 'u', 'a', 'PROJ-7', 'dev', 's', 'd', 'OPEN', 'c', '2026-11-01', 'review_requested'),
             (2, 2, 20, 'PROJ-7 api nova', 'u', 'a', 'feature/api', 'dev', 's', 'd', 'OPEN', 'c', '2026-11-03', 'review_requested'),
             (3, 2, 21, 'outra', 'u', 'a', 'proj-7', 'master', 's', 'd', 'OPEN', 'c', '2026-11-02', 'review_requested'),
             (4, 2, 22, 'PROJ-7 fechado', 'u', 'a', 'PROJ-7-x', 'dev', 's', 'd', 'MERGED', 'c', '2026-11-04', 'review_requested'),
             (5, 3, 30, 'PROJ-7', 'u', 'a', 'PROJ-7', 'dev', 's', 'd', 'OPEN', 'c', '2026-11-05', 'review_requested');",
        )
        .unwrap();
        let peer = |slug: &str, branch: &str, key: Option<&str>| {
            let side = peer_slug(slug);
            task_prs(&conn, slug, branch, key).unwrap().into_iter().find(|p| Some(&p.slug) == side.as_ref())
        };
        // a mesma branch ganha da mesma chave, mesmo mais antiga
        let p = peer("x-front", "PROJ-7", Some("PROJ-7")).unwrap();
        assert_eq!((p.id, p.label().as_str(), p.dest_branch.as_str()), (3, "x-back#21", "master"));
        // sem a mesma branch: pela chave do título
        let p = peer("x-front", "PROJ-7-tela", Some("PROJ-7")).unwrap();
        assert_eq!((p.id, p.source_branch.as_str()), (2, "feature/api"));
        // do back para o front; sem PR da task
        assert_eq!(peer("x-back", "feature/api", Some("PROJ-7")).map(|p| p.id), Some(1));
        assert_eq!(peer("x-front", "PROJ-9", Some("PROJ-9")), None);
        // todos os repos, um PR por repo, sem o próprio
        let all: Vec<String> = task_prs(&conn, "x-front", "PROJ-7", Some("PROJ-7")).unwrap().iter().map(PeerPr::label).collect();
        assert_eq!(all, ["x-back#21", "y-back#30"]);
    }

    /// Pasta com o front, o back e dois clones sem par (crawler com a branch; site sem; oculto com).
    #[tokio::test]
    async fn todos_os_clones_com_a_branch_da_task() {
        let tmp = std::env::temp_dir().join(format!("prr-related-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("projects");
        std::fs::create_dir_all(&root).unwrap();
        let commit = |dir: &Path, msg: &str| g(dir, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", msg]);
        for slug in ["x-front", "x-back", "crawler", "site", "oculto"] {
            let d = root.join(slug);
            std::fs::create_dir(&d).unwrap();
            g(&d, &["init", "-q", "-b", "dev"]);
            commit(&d, "base");
        }
        // crawler: só a branch local, sem origin; oculto também tem, mas fica de fora
        g(&root.join("crawler"), &["branch", "proj-7"]);
        g(&root.join("oculto"), &["branch", "PROJ-7"]);
        // o back tem origin/dev (o par cai na base); o site tem a branch protegida `dev` só
        g(&root.join("x-back"), &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
        let dir = tmp.join("run").join("related");
        let hidden = vec!["oculto".to_owned()];
        let lookup = Lookup {
            root: &root,
            slug: "x-front",
            branch: "feature/login",
            key: Some("PROJ-7"),
            base: "dev",
            hidden: &hidden,
            prs: &[],
            branch_reviews: &[],
            local_first: false,
        };
        let list = gather(&lookup, &dir).await;
        let got: Vec<(&str, bool, bool, &str)> =
            list.iter().map(|r| (r.slug.as_str(), r.peer, r.same_branch, r.reference.as_str())).collect();
        assert_eq!(got, [("x-back", true, false, "origin/dev"), ("crawler", false, true, "proj-7")]);
        assert_eq!(worktrees(&dir), [dir.join("crawler"), dir.join("x-back")]);
        let text = review_text(&list, "feature/login");
        assert!(text.contains("- crawler em") && text.contains("na branch local proj-7 do mesmo card"), "{text}");
        assert!(text.contains("repositório que consome o dado"), "{text}");

        // a branch é protegida: só a chave vale; sem a branch no crawler, ele sai e o worktree também
        g(&root.join("crawler"), &["branch", "-D", "proj-7"]);
        let lookup = Lookup { branch: "dev", ..lookup };
        let list = gather(&lookup, &dir).await;
        assert_eq!(list.iter().map(|r| r.slug.as_str()).collect::<Vec<_>>(), ["x-back"]);
        assert_eq!(worktrees(&dir), [dir.join("x-back")]);

        // pasta antiga (o próprio `dir` era o worktree do par) é trocada pela nova
        remove(&dir).await;
        assert!(!dir.exists());
        g(&root.join("x-back"), &["worktree", "add", "-q", "--detach", dir.to_str().unwrap(), "HEAD"]);
        assert_eq!(worktrees(&dir), [dir.clone()]);
        let list = gather(&lookup, &dir).await;
        assert_eq!(list.len(), 1);
        assert_eq!(worktrees(&dir), [dir.join("x-back")]);
        remove(&dir).await;
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nomes_e_reviews_de_branch_da_task() {
        assert_eq!(task_names("feature/login", Some("PROJ-7")), ["feature/login", "PROJ-7"]);
        assert_eq!(task_names("proj-7", Some("PROJ-7")), ["proj-7"]);
        assert_eq!(task_names("dev", Some("PROJ-7")), ["PROJ-7"]);
        assert!(task_names("main", None).is_empty());

        let conn = crate::db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO review_runs (id, repo_slug, branch, status, run_dir) VALUES
               ('a', 'crawler', 'proj-7', 'running', 'x'), ('b', 'site', 'PROJ-7', 'failed', 'x'),
               ('c', 'site', 'PROJ-8', 'completed', 'x'), ('d', 'api', 'PROJ-7', 'completed', 'x');",
        )
        .unwrap();
        assert_eq!(branch_reviews(&conn, &["PROJ-7"]).unwrap(), ["api", "crawler"]);
    }
}
