//! GitHub.com: credenciais locais e cliente HTTP. Tokens nunca são enviados à UI.
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use reqwest::{Client, Method};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::hosting::Scope;
use crate::error::{AppError, AppResult};
use crate::secrets::{SecretKind, SecretStore};
use rusqlite::{Connection, params};

const API: &str = "https://api.github.com";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct User {
    pub login: String,
    pub id: i64,
}

#[derive(Debug, Deserialize)]
pub struct Repo {
    pub full_name: String,
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Deserialize)]
pub struct Branch {
    pub r#ref: String,
    pub sha: String,
    pub repo: Option<Repo>,
}

#[derive(Debug, Deserialize)]
pub struct Pull {
    pub number: i64,
    pub title: String,
    pub body: Option<String>,
    pub html_url: String,
    pub created_at: String,
    pub updated_at: String,
    pub user: User,
    pub head: Branch,
    pub base: Branch,
    #[serde(default)]
    pub requested_reviewers: Vec<User>,
    #[serde(default)]
    pub review_comments: i64,
    #[serde(default)]
    pub draft: bool,
    /// Vínculo do autor com o repositório (`MEMBER`, `NONE`...).
    #[serde(default)]
    pub author_association: Option<String>,
}

/// Quem tem vínculo com o repositório.
pub fn is_member(association: Option<&str>) -> bool {
    matches!(association, Some("OWNER" | "MEMBER" | "COLLABORATOR"))
}

impl Pull {
    /// De fora: fork de repositório público, aberto por quem não é membro. Branch do próprio
    /// repositório só existe para quem pode gravar nele.
    fn external(&self) -> bool {
        let Some(base) = &self.base.repo else { return true };
        let same = self.head.repo.as_ref().is_some_and(|h| h.full_name.eq_ignore_ascii_case(&base.full_name));
        !(same || base.private || is_member(self.author_association.as_deref()))
    }
}

/// Só no build de desenvolvimento, `CRIVO_GITHUB_API` troca o endereço (`scripts/webhook-demo.sh`).
fn api_base() -> String {
    let fake = if cfg!(debug_assertions) { std::env::var("CRIVO_GITHUB_API").ok() } else { None };
    fake.unwrap_or_else(|| API.into())
}

pub struct Api {
    http: Client,
    base: String,
    token: String,
    requests: AtomicU32,
}

/// Tentativas de uma leitura, e quanto o app aceita esperar entre elas.
const GET_TRIES: u32 = 3;
const MAX_WAIT: Duration = Duration::from_secs(60);

impl Api {
    pub fn new(token: String) -> AppResult<Self> {
        Self::with_base(&api_base(), token)
    }

    /// Como `new`, com outro endereço da API (testes).
    pub fn with_base(base: &str, token: String) -> AppResult<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("crivo/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
            requests: AtomicU32::new(0),
        })
    }

    pub fn requests(&self) -> u32 {
        self.requests.load(Ordering::Relaxed)
    }

    pub async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> AppResult<T> {
        if !path.starts_with('/') || path.starts_with("//") || path.contains("..") {
            return Err(AppError::Invalid("caminho inválido para API GitHub".into()));
        }
        // só leitura repete: um POST pode ter sido gravado antes de a resposta se perder
        let tries = if method == Method::GET { GET_TRIES } else { 1 };
        for n in 1.. {
            match self.once(method.clone(), path, body).await {
                Err((_, Some(wait))) if n < tries => {
                    let backoff = Duration::from_millis(500 * 4u64.pow(n - 1));
                    tokio::time::sleep(backoff.max(wait)).await;
                }
                r => return r.map_err(|(e, _)| e),
            }
        }
        unreachable!("o laço só sai pelo return")
    }

    /// Uma tentativa. O erro que pode passar sozinho vem com quanto o servidor pediu para esperar.
    async fn once<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, (AppError, Option<Duration>)> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        // sem token, é a leitura pública do roadmap
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        if let Some(body) = body {
            req = req.json(body);
        }
        self.requests.fetch_add(1, Ordering::Relaxed);
        let res = req
            .send()
            .await
            .map_err(|e| (AppError::Invalid(format!("GitHub: {e}")), Some(Duration::ZERO)))?;
        let status = res.status();
        if !status.is_success() {
            let wait = res.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).map(Duration::from_secs);
            // o limite de taxa também vem como 403, sempre com `retry-after`
            let again = (status.is_server_error() || status.as_u16() == 429 || (status.as_u16() == 403 && wait.is_some()))
                && wait.is_none_or(|w| w <= MAX_WAIT);
            let e = AppError::Invalid(format!("GitHub HTTP {status} em {path}"));
            return Err((e, again.then(|| wait.unwrap_or_default())));
        }
        res.json()
            .await
            .map_err(|e| (AppError::Invalid(format!("resposta GitHub inválida: {e}")), None))
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> AppResult<T> {
        self.request(Method::GET, path, None).await
    }

    /// Números dos PRs abertos do repositório que eu já revisei. Depois do review, o GitHub tira
    /// o revisor de `requested_reviewers`, e só a busca diz que o PR ainda é meu para acompanhar.
    pub async fn reviewed_by_me(&self, owner: &str, repo: &str) -> AppResult<std::collections::HashSet<i64>> {
        let mut out = std::collections::HashSet::new();
        // a busca devolve no máximo 1000 resultados
        for page in 1..=10 {
            let path = format!(
                "/search/issues?q=is%3Apr+is%3Aopen+repo%3A{owner}%2F{repo}+reviewed-by%3A%40me&per_page=100&page={page}"
            );
            let res: Value = self.get(&path).await?;
            if res.get("incomplete_results").and_then(Value::as_bool) == Some(true) {
                return Err(AppError::Invalid("a busca do GitHub veio incompleta".into()));
            }
            let items = res.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            out.extend(items.iter().filter_map(|i| i.get("number").and_then(Value::as_i64)));
            if items.len() < 100 {
                break;
            }
        }
        Ok(out)
    }

    /// Todos os reviews do PR, do mais antigo para o mais novo: a situação atual está no fim.
    pub async fn reviews(&self, owner: &str, repo: &str, number: i64) -> AppResult<Vec<Value>> {
        let mut out = Vec::new();
        for page in 1..=100 {
            let path = format!("/repos/{owner}/{repo}/pulls/{number}/reviews?per_page=100&page={page}");
            let batch: Vec<Value> = self.get(&path).await?;
            let last = batch.len() < 100;
            out.extend(batch);
            if last {
                break;
            }
        }
        Ok(out)
    }

    pub async fn pulls(&self, owner: &str, repo: &str) -> AppResult<Vec<Pull>> {
        let mut out = Vec::new();
        for page in 1..=100 {
            let path = format!("/repos/{owner}/{repo}/pulls?state=open&per_page=100&page={page}");
            let mut batch: Vec<Pull> = self.get(&path).await?;
            let last = batch.len() < 100;
            out.append(&mut batch);
            if last {
                return Ok(out);
            }
        }
        Err(AppError::Invalid(format!(
            "GitHub {owner}/{repo}: mais de 10000 PRs; limite de paginação"
        )))
    }
}

pub async fn token(mode: &str, store: &dyn SecretStore) -> AppResult<String> {
    if mode == "token" {
        return store
            .get(&SecretKind::Github.account())?
            .ok_or_else(|| AppError::Invalid("salve um token GitHub nas Configurações".into()));
    }
    if mode != "gh" {
        return Err(AppError::Invalid(
            "modo de autenticação GitHub inválido".into(),
        ));
    }
    let out = tokio::process::Command::new("gh")
        .args(["auth", "token", "--hostname", "github.com"])
        .output()
        .await
        .map_err(|e| AppError::Invalid(format!("gh auth token: {e}")))?;
    if !out.status.success() {
        return Err(AppError::Invalid(
            "execute gh auth login para conectar ao GitHub".into(),
        ));
    }
    crate::secrets::normalize_secret(&String::from_utf8_lossy(&out.stdout))
}

pub fn configured_repos(raw: Option<Value>) -> AppResult<Vec<(String, String)>> {
    let Some(Value::Array(items)) = raw else {
        return Ok(Vec::new());
    };
    let mut repos = Vec::new();
    for item in items {
        let Some(name) = item.as_str() else {
            return Err(AppError::Invalid(
                "repositório GitHub deve ser owner/repo".into(),
            ));
        };
        let Some((owner, repo)) = name.split_once('/') else {
            return Err(AppError::Invalid(format!(
                "repositório GitHub inválido: {name}"
            )));
        };
        let valid = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        };
        if !valid(owner) || !valid(repo) || repo.starts_with('.') {
            return Err(AppError::Invalid(format!(
                "repositório GitHub inválido: {name}"
            )));
        }
        repos.push((owner.to_owned(), repo.to_owned()));
    }
    Ok(repos)
}


pub fn issue_refs(
    text: &str,
    default_owner: &str,
    default_repo: &str,
) -> Vec<(String, String, u64)> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let word =
            word.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | '.' | ';'));
        let Some((prefix, number)) = word.rsplit_once('#') else {
            continue;
        };
        let Ok(number) = number.parse::<u64>() else {
            continue;
        };
        if number == 0 {
            continue;
        }
        let pair = if prefix.is_empty() {
            Some((default_owner, default_repo))
        } else {
            prefix.split_once('/')
        };
        let Some((owner, repo)) = pair else {
            continue;
        };
        let valid = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        };
        if !valid(owner) || !valid(repo) {
            continue;
        }
        let item = (owner.to_owned(), repo.to_owned(), number);
        if !out.contains(&item) {
            out.push(item);
        }
        if out.len() == 3 {
            break;
        }
    }
    out
}

pub async fn sync_repo(
    db: &std::sync::Mutex<Connection>,
    api: &Api,
    me: &User,
    owner: &str,
    repo: &str,
    all: Vec<Pull>,
    scope: Scope,
) -> AppResult<usize> {
    // só os PRs que me dizem respeito têm os reviews lidos (uma chamada por PR). Se a busca
    // falhar (limite de taxa da busca), lê os reviews de todos e decide por eles, como antes.
    // Com `Scope::All` entram todos, e a busca não é feita.
    let every = scope == Scope::All;
    let reviewed = if every { None } else { api.reviewed_by_me(owner, repo).await.ok() };
    let mut relevant = Vec::new();
    for pr in all {
        let mine = pr.user.id == me.id;
        let requested = pr.requested_reviewers.iter().any(|u| u.id == me.id);
        if reviewed.as_ref().is_some_and(|set| !mine && !requested && !set.contains(&pr.number)) {
            continue;
        }
        let reviews = api.reviews(owner, repo, pr.number).await?;
        let by_me = reviews.iter().any(|r| r.pointer("/user/id").and_then(Value::as_i64) == Some(me.id));
        if !every && reviewed.is_none() && !mine && !requested && !by_me {
            continue;
        }
        let mut reviewers: std::collections::BTreeMap<String, Value> =
            std::collections::BTreeMap::new();
        for r in reviews {
            let Some(login) = r.pointer("/user/login").and_then(Value::as_str) else {
                continue;
            };
            let state = r.get("state").and_then(Value::as_str).unwrap_or("");
            if !matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
                continue;
            }
            reviewers.insert(login.to_owned(), serde_json::json!({"name": login, "uuid": login, "approved": state == "APPROVED", "state": if state == "APPROVED" { Some("approved") } else if state == "CHANGES_REQUESTED" { Some("changes_requested") } else { None }}));
        }
        for u in &pr.requested_reviewers {
            reviewers.entry(u.login.clone()).or_insert_with(|| serde_json::json!({"name": u.login, "uuid": u.login, "approved": false, "state": null}));
        }
        relevant.push((
            pr,
            mine,
            requested,
            reviewers.into_values().collect::<Vec<_>>(),
        ));
    }
    let mut conn = db
        .lock()
        .map_err(|_| AppError::Invalid("banco indisponível".into()))?;
    let tx = conn.transaction()?;
    tx.execute("INSERT INTO repositories (provider, workspace, slug) VALUES ('github', ?1, ?2) ON CONFLICT(provider, workspace, slug) DO NOTHING", params![owner, repo])?;
    let repo_id: i64 = tx.query_row(
        "SELECT id FROM repositories WHERE provider = 'github' AND workspace = ?1 AND slug = ?2",
        params![owner, repo],
        |r| r.get(0),
    )?;
    let count = relevant.len();
    let mut seen = Vec::new();
    for (pr, mine, requested, reviewers) in relevant {
        let category = if mine && requested {
            "both"
        } else if mine {
            "authored"
        } else {
            "review_requested"
        };
        let changes = reviewers
            .iter()
            .any(|r| r.get("state").and_then(Value::as_str) == Some("changes_requested"));
        let prev: Option<String> = tx
            .query_row(
                "SELECT source_sha FROM pull_requests WHERE repository_id = ?1 AND bb_id = ?2",
                params![repo_id, pr.number],
                |r| r.get(0),
            )
            .ok();
        tx.execute("INSERT INTO pull_requests (repository_id, bb_id, title, description, url, author_uuid, author_name, reviewers_json, source_branch, dest_branch, source_sha, dest_sha, source_repo, state, created_on, updated_on, category, changes_requested, last_synced_sha, changed_since_sync, comment_count, external, draft)
          VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'OPEN',?14,?15,?16,?17,?11,?18,?19,?20,?21)
          ON CONFLICT(repository_id, bb_id) DO UPDATE SET title=excluded.title, description=excluded.description, url=excluded.url, author_uuid=excluded.author_uuid, author_name=excluded.author_name, reviewers_json=excluded.reviewers_json, source_branch=excluded.source_branch, dest_branch=excluded.dest_branch, source_sha=excluded.source_sha, dest_sha=excluded.dest_sha, source_repo=excluded.source_repo, state='OPEN', updated_on=excluded.updated_on, category=excluded.category, changes_requested=excluded.changes_requested, changed_since_sync=excluded.changed_since_sync, comment_count=excluded.comment_count, external=excluded.external, draft=excluded.draft",
          params![repo_id, pr.number, pr.title, pr.body, pr.html_url, pr.user.login, pr.user.login, serde_json::to_string(&reviewers)?, pr.head.r#ref, pr.base.r#ref, pr.head.sha, pr.base.sha, pr.head.repo.as_ref().map(|r| &r.full_name), pr.created_at, pr.updated_at, category, changes, prev.is_some_and(|old| old != pr.head.sha), pr.review_comments, !mine && pr.external(), pr.draft])?;
        seen.push(pr.number);
    }
    let mut stmt =
        tx.prepare("SELECT bb_id FROM pull_requests WHERE repository_id = ?1 AND state = 'OPEN'")?;
    let old: Vec<i64> = stmt
        .query_map([repo_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    drop(stmt);
    for number in old.into_iter().filter(|id| !seen.contains(id)) {
        tx.execute(
            "UPDATE pull_requests SET state = 'GONE' WHERE repository_id = ?1 AND bb_id = ?2",
            params![repo_id, number],
        )?;
    }
    tx.commit()?;
    Ok(count)
}

pub async fn open_threads(
    api: &Api,
    owner: &str,
    repo: &str,
    number: i64,
    me: &str,
) -> AppResult<Vec<crate::hosting::Thread>> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let query = r#"query($owner:String!,$repo:String!,$number:Int!,$cursor:String){repository(owner:$owner,name:$repo){pullRequest(number:$number){reviewThreads(first:100,after:$cursor){nodes{isResolved comments(first:100){nodes{databaseId body author{login} createdAt url path line originalLine}}}pageInfo{hasNextPage endCursor}}}}}"#;
        let response: Value = api.request(Method::POST, "/graphql", Some(&serde_json::json!({"query": query, "variables": {"owner": owner, "repo": repo, "number": number, "cursor": cursor}}))).await?;
        if response.get("errors").is_some() {
            return Err(AppError::Invalid(
                "GitHub GraphQL recusou a leitura das threads".into(),
            ));
        }
        let threads = response
            .pointer("/data/repository/pullRequest/reviewThreads")
            .ok_or_else(|| AppError::Invalid("GitHub não devolveu as threads da PR".into()))?;
        if let Some(nodes) = threads.get("nodes").and_then(Value::as_array) {
            for thread in nodes {
                if thread.get("isResolved").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let Some(comments) = thread.pointer("/comments/nodes").and_then(Value::as_array)
                else {
                    continue;
                };
                let Some(first) = comments.first() else {
                    continue;
                };
                if first.pointer("/author/login").and_then(Value::as_str) == Some(me) {
                    continue;
                }
                let Some(id) = first.get("databaseId").and_then(Value::as_i64) else {
                    continue;
                };
                out.push(crate::hosting::Thread {
                    id,
                    author: first
                        .pointer("/author/login")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                        .to_owned(),
                    body: first
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    path: first.get("path").and_then(Value::as_str).map(str::to_owned),
                    line: first
                        .get("line")
                        .and_then(Value::as_i64)
                        .or_else(|| first.get("originalLine").and_then(Value::as_i64)),
                    outdated: first.get("line").is_none_or(Value::is_null),
                    url: first.get("url").and_then(Value::as_str).map(str::to_owned),
                    created_on: first
                        .get("createdAt")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    replies: comments
                        .iter()
                        .skip(1)
                        .map(|c| crate::hosting::Reply {
                            author: c
                                .pointer("/author/login")
                                .and_then(Value::as_str)
                                .unwrap_or("?")
                                .to_owned(),
                            body: c
                                .get("body")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            created_on: c
                                .get("createdAt")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        })
                        .collect(),
                });
            }
        }
        if threads
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            != Some(true)
        {
            break;
        }
        cursor = threads
            .pointer("/pageInfo/endCursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    for page in 1..=100 {
        let comments: Vec<Value> = api
            .get(&format!(
                "/repos/{owner}/{repo}/issues/{number}/comments?per_page=100&page={page}"
            ))
            .await?;
        let last = comments.len() < 100;
        for c in comments {
            if c.pointer("/user/login").and_then(Value::as_str) == Some(me) {
                continue;
            }
            let Some(id) = c.get("id").and_then(Value::as_i64) else {
                continue;
            };
            out.push(crate::hosting::Thread {
                id: -id,
                author: c
                    .pointer("/user/login")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_owned(),
                body: c
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                path: None,
                line: None,
                outdated: false,
                url: c.get("html_url").and_then(Value::as_str).map(str::to_owned),
                created_on: c
                    .get("created_at")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                replies: Vec::new(),
            });
        }
        if last {
            break;
        }
    }
    out.extend(review_bodies(&api.reviews(owner, repo, number).await?, me));
    Ok(out)
}

/// O texto geral dos reviews dos outros (o "pediu mudanças porque…"). O id é de outra sequência:
/// fica abaixo dos comentários da conversa, que são negativos.
fn review_bodies(reviews: &[Value], me: &str) -> Vec<crate::hosting::Thread> {
    let text = |r: &Value, p: &str| r.pointer(p).and_then(Value::as_str).unwrap_or("").to_owned();
    reviews
        .iter()
        .filter(|r| !matches!(text(r, "/state").as_str(), "PENDING" | "DISMISSED"))
        .filter(|r| !text(r, "/body").trim().is_empty() && text(r, "/user/login") != me)
        .filter_map(|r| {
            Some(crate::hosting::Thread {
                id: -(1 << 52) - r.get("id")?.as_i64()?,
                author: r.pointer("/user/login").and_then(Value::as_str).unwrap_or("?").to_owned(),
                body: text(r, "/body"),
                path: None,
                line: None,
                outdated: false,
                url: r.get("html_url").and_then(Value::as_str).map(str::to_owned),
                created_on: r.get("submitted_at").and_then(Value::as_str).map(str::to_owned),
                replies: Vec::new(),
            })
        })
        .collect()
}

const PUSH_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub async fn push(repo_dir: &Path, full_name: &str, branch: &str, token: &str) -> AppResult<()> {
    let parts: Vec<&str> = full_name.split('/').collect();
    let valid = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    };
    if parts.len() != 2
        || !parts.iter().all(|s| valid(s))
        || crate::review::git::run(repo_dir, &["check-ref-format", &format!("refs/heads/{branch}")]).await.is_err()
    {
        return Err(AppError::Invalid(
            "destino GitHub inválido para push".into(),
        ));
    }
    let helper = std::env::temp_dir().join(format!("crivo-askpass-{}", uuid::Uuid::new_v4()));
    std::fs::write(
        &helper,
        "#!/bin/sh\ncase \"$1\" in *Username*) printf 'x-access-token';; *) printf '%s' \"$CRIVO_GH_TOKEN\";; esac\n",
    )?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700))?;
    let mut cmd = tokio::process::Command::new("git");
    cmd.args([
            "-c",
            "credential.helper=",
            "push",
            &format!("https://github.com/{full_name}.git"),
            &format!("HEAD:refs/heads/{branch}"),
        ])
        .current_dir(repo_dir)
        .env("GIT_ASKPASS", &helper)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("CRIVO_GH_TOKEN", token);
    let result = crate::review::git::output_within(&mut cmd, "push", PUSH_TIMEOUT).await;
    let _ = std::fs::remove_file(&helper);
    let out = result?;
    if !out.status.success() {
        return Err(AppError::Invalid(format!(
            "push GitHub recusado: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repos_exigem_owner_e_nome() {
        let repos = configured_repos(Some(serde_json::json!(["acme/front", "ana/back"]))).unwrap();
        assert_eq!(
            repos,
            vec![
                ("acme".into(), "front".into()),
                ("ana".into(), "back".into())
            ]
        );
        for bad in ["../front", "front", "acme/front/extra"] {
            assert!(
                configured_repos(Some(serde_json::json!([bad]))).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn texto_geral_do_review_entra_nos_comentarios() {
        let r = |id: i64, state: &str, login: &str, body: &str| serde_json::json!({"id": id, "state": state, "user": {"login": login}, "body": body});
        let all = [
            r(1, "CHANGES_REQUESTED", "ana", "falta teste"),
            r(2, "COMMENTED", "ana", " "),
            r(3, "COMMENTED", "eu", "meu"),
            r(4, "DISMISSED", "ana", "velho"),
        ];
        let got = review_bodies(&all, "eu");
        assert_eq!(got.iter().map(|t| t.body.as_str()).collect::<Vec<_>>(), ["falta teste"]);
        assert!(got[0].id < -(1 << 52));
    }

    #[test]
    fn referencia_de_issue_explicita() {
        let refs = issue_refs(
            "corrige #12 e acme/docs#34, sem usar #12 de novo",
            "ana",
            "front",
        );
        assert_eq!(
            refs,
            vec![
                ("ana".into(), "front".into(), 12),
                ("acme".into(), "docs".into(), 34)
            ]
        );
    }
}

#[cfg(test)]
mod sync_tests {
    use super::*;
    use crate::bitbucket::client::testserver::{ok, start};

    fn pull(number: i64, author: &str, requested: &[&str]) -> Pull {
        let req: Vec<Value> = requested.iter().map(|l| serde_json::json!({"login": l, "id": if *l == "eu" { 7 } else { 100 }})).collect();
        serde_json::from_value(serde_json::json!({
            "number": number, "title": format!("PROJ-{number}"), "body": null, "html_url": format!("https://gh/{number}"),
            "created_at": "2026-11-01T00:00:00Z", "updated_at": "2026-11-02T00:00:00Z",
            "user": {"login": author, "id": if author == "eu" { 7 } else { 8 }},
            "head": {"ref": format!("PROJ-{number}"), "sha": format!("s{number}"), "repo": {"full_name": "acme/app"}},
            "base": {"ref": "main", "sha": "b"},
            "requested_reviewers": req
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn sem_a_busca_le_os_reviews_de_todos() {
        use crate::bitbucket::client::testserver::Canned;
        // a busca falha (limite de taxa): o sync lê os reviews de todos, como antes da busca
        let srv = start(vec![
            Canned { status: 403, headers: vec![], body: r#"{"message":"rate limit"}"#.into() },
            ok("[]"),
            ok(r#"[{"user":{"login":"eu","id":7},"state":"APPROVED"}]"#),
            ok("[]"),
        ]);
        let api = Api::with_base(&srv.base, "tok".into()).unwrap();
        let me = User { login: "eu".into(), id: 7 };
        let db = std::sync::Mutex::new(crate::db::open_in_memory().unwrap());
        let pulls = vec![pull(1, "eu", &[]), pull(2, "outro", &[]), pull(3, "outro", &[])];
        assert_eq!(sync_repo(&db, &api, &me, "acme", "app", pulls, Scope::Mine).await.unwrap(), 2);
        assert_eq!(api.requests(), 4);
    }

    #[tokio::test]
    async fn so_le_os_reviews_dos_prs_relevantes() {
        // 1 meu, 2 com review pedido a mim, 3 que eu já revisei (só a busca sabe), 4 a 6 sem relação
        let srv = start(vec![
            ok(r#"{"items":[{"number":3}]}"#),
            ok("[]"),
            ok("[]"),
            ok(r#"[{"user":{"login":"eu","id":7},"state":"APPROVED"}]"#),
        ]);
        let api = Api::with_base(&srv.base, "tok".into()).unwrap();
        let me = User { login: "eu".into(), id: 7 };
        let pulls = vec![
            pull(1, "eu", &[]),
            pull(2, "outro", &["eu"]),
            pull(3, "outro", &[]),
            pull(4, "outro", &[]),
            pull(5, "outro", &["fulano"]),
            pull(6, "outro", &[]),
        ];
        let db = std::sync::Mutex::new(crate::db::open_in_memory().unwrap());
        assert_eq!(sync_repo(&db, &api, &me, "acme", "app", pulls, Scope::Mine).await.unwrap(), 3);
        assert_eq!(api.requests(), 4);
        let reqs = srv.requests.lock().unwrap();
        assert!(reqs[0].contains("/search/issues?q=is%3Apr+is%3Aopen+repo%3Aacme%2Fapp+reviewed-by%3A%40me"), "{}", reqs[0]);
        let conn = db.lock().unwrap();
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT bb_id, category FROM pull_requests ORDER BY bb_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec![(1, "authored".into()), (2, "review_requested".into()), (3, "review_requested".into())]);
        let reviewers: String = conn.query_row("SELECT reviewers_json FROM pull_requests WHERE bb_id = 3", [], |r| r.get(0)).unwrap();
        assert!(reviewers.contains(r#""approved":true"#), "{reviewers}");
    }

    #[test]
    fn autor_de_fora_so_em_fork_publico_sem_vinculo() {
        let external = |head: Value, private: bool, association: &str| {
            let pr: Pull = serde_json::from_value(serde_json::json!({
                "number": 1, "title": "t", "body": null, "html_url": "u", "created_at": "x", "updated_at": "x",
                "user": {"login": "a", "id": 2}, "author_association": association,
                "head": {"ref": "b", "sha": "s", "repo": head},
                "base": {"ref": "main", "sha": "d", "repo": {"full_name": "acme/app", "private": private}}
            }))
            .unwrap();
            pr.external()
        };
        let (same, fork) = (serde_json::json!({"full_name": "Acme/App"}), serde_json::json!({"full_name": "a/app"}));
        assert!(external(fork.clone(), false, "NONE") && external(fork.clone(), false, "CONTRIBUTOR"));
        assert!(external(Value::Null, false, "NONE"), "fork apagado");
        assert!(!external(same, false, "NONE"), "branch do próprio repositório");
        assert!(!external(fork.clone(), true, "NONE"), "repositório privado");
        assert!(!external(fork, false, "MEMBER"));
    }
}
