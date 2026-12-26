//! Comandos chamados pela UI (`invoke`). Nenhum devolve segredo.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use tauri::{Emitter, State};

use crate::bitbucket::{self, Account, client::Client};
use crate::db;
use crate::github;
use crate::hosting;
use crate::review;
use crate::error::{AppError, AppResult};
use crate::secrets::{self, KeyringStore, SecretKind, SecretStore};

pub struct AppState {
    /// Gatilhos (processos de longa duração das configurações de execução).
    pub triggers: std::sync::Arc<crate::triggers::manager::Manager>,
    pub db: Mutex<Connection>,
    pub secrets: Box<dyn SecretStore>,
    pub db_path: PathBuf,
    pub reviews: review::Registry,
    /// No máximo `review_slots_max` reviews ao mesmo tempo (5 no app); os demais esperam na fila.
    pub review_slots: std::sync::Arc<tokio::sync::Semaphore>,
    /// Tamanho de `review_slots` (o semáforo não diz), para o texto da fila.
    pub review_slots_max: usize,
    pub publish_lock: tokio::sync::Mutex<()>,
    /// Limite de uso do Claude atingido: reviews pausam e o chat recusa até liberar.
    pub claude_limit: Mutex<Option<review::LimitState>>,
}

impl AppState {
    fn conn(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| AppError::Invalid("conexão com o banco indisponível".into()))
    }
}

#[derive(Serialize)]
pub struct AppInfo {
    version: &'static str,
    db_path: String,
    schema_version: u32,
    schema_latest: u32,
    /// `None` = cofre do sistema acessível; `Some(motivo)` caso contrário.
    keyring_error: Option<String>,
}

#[derive(Serialize)]
pub struct SecretStatus {
    kind: SecretKind,
    saved: bool,
}

#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppResult<AppInfo> {
    let conn = state.conn()?;
    Ok(AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        db_path: state.db_path.display().to_string(),
        schema_version: db::schema_version(&conn)?,
        schema_latest: db::latest_version(),
        keyring_error: KeyringStore::status().err(),
    })
}

#[tauri::command]
pub fn secret_status(state: State<'_, AppState>, kind: SecretKind) -> AppResult<SecretStatus> {
    Ok(SecretStatus { kind, saved: secrets::is_saved(state.secrets.as_ref(), kind)? })
}

#[tauri::command]
pub fn secret_save(state: State<'_, AppState>, kind: SecretKind, value: String) -> AppResult<SecretStatus> {
    if kind == SecretKind::Bitbucket || kind == SecretKind::Github {
        return Err(AppError::Invalid("use o comando de validação do provedor para salvar o token".into()));
    }
    secrets::save(&*state.conn()?, state.secrets.as_ref(), kind, &value)?;
    secret_status(state, kind)
}

#[tauri::command]
pub fn secret_delete(state: State<'_, AppState>, kind: SecretKind) -> AppResult<SecretStatus> {
    {
        let conn = state.conn()?;
        secrets::remove(&conn, state.secrets.as_ref(), kind)?;
        if kind == SecretKind::Bitbucket {
            bitbucket::forget_account(&conn)?;
        } else if kind == SecretKind::Github {
            db::set_setting(&conn, "github.auth_mode", &serde_json::json!("gh"))?;
        }
    }
    secret_status(state, kind)
}

/// Valida o token novo contra a API e só então o salva no cofre.
/// Usa o email e o workspace já salvos nas configurações.
#[tauri::command]
pub async fn bitbucket_save_token(state: State<'_, AppState>, value: String) -> AppResult<Account> {
    let token = secrets::normalize_secret(&value)?;
    let (email, workspace) = bitbucket::account_settings(&*state.conn()?)?;
    let account = bitbucket::validate(&Client::new(&email, &token)?, &workspace).await?;
    let conn = state.conn()?;
    secrets::save(&conn, state.secrets.as_ref(), SecretKind::Bitbucket, &token)?;
    bitbucket::record_validation(&conn, &account)
}

/// Repositórios do workspace, para marcar os monitorados na tela de configuração.
/// Usa o email e o workspace salvos e o token do cofre; só leitura.
#[tauri::command]
pub async fn bitbucket_list_repos(state: State<'_, AppState>) -> AppResult<Vec<bitbucket::RepoInfo>> {
    let (email, workspace) = bitbucket::account_settings(&*state.conn()?)?;
    let token = state
        .secrets
        .get(&SecretKind::Bitbucket.account())?
        .ok_or_else(|| AppError::Invalid("salve o token do Bitbucket primeiro".into()))?;
    bitbucket::list_repos(&Client::new(&email, &token)?, &workspace).await
}

/// Revalida o token já salvo (ex.: depois de trocar o email ou o workspace).
#[tauri::command]
pub async fn bitbucket_validate(state: State<'_, AppState>) -> AppResult<Account> {
    let (email, workspace) = bitbucket::account_settings(&*state.conn()?)?;
    let token = state
        .secrets
        .get(&SecretKind::Bitbucket.account())?
        .ok_or_else(|| AppError::Invalid("nenhum token do Bitbucket salvo".into()))?;
    let result = bitbucket::validate(&Client::new(&email, &token)?, &workspace).await;
    let conn = state.conn()?;
    match result {
        Ok(account) => bitbucket::record_validation(&conn, &account),
        Err(e) => {
            // a validação anterior não vale mais
            conn.execute("UPDATE credentials SET validated_at = NULL WHERE kind = 'bitbucket'", [])?;
            bitbucket::forget_account(&conn)?;
            Err(e)
        }
    }
}

#[tauri::command]
pub fn bitbucket_account(state: State<'_, AppState>) -> AppResult<Option<Account>> {
    bitbucket::stored_account(&*state.conn()?)
}

#[derive(Serialize)]
pub struct GithubAccount { login: String, mode: String }

#[tauri::command]
pub async fn github_save_token(state: State<'_, AppState>, value: String) -> AppResult<GithubAccount> {
    let token = secrets::normalize_secret(&value)?;
    let api = github::Api::new(token.clone())?;
    let user: github::User = api.get("/user").await?;
    let conn = state.conn()?;
    secrets::save(&conn, state.secrets.as_ref(), SecretKind::Github, &token)?;
    db::set_setting(&conn, "github.auth_mode", &serde_json::json!("token"))?;
    Ok(GithubAccount { login: user.login, mode: "token".into() })
}

#[tauri::command]
pub async fn github_use_gh(state: State<'_, AppState>) -> AppResult<GithubAccount> {
    let token = github::token("gh", state.secrets.as_ref()).await?;
    let user: github::User = github::Api::new(token)?.get("/user").await?;
    let conn = state.conn()?;
    db::set_setting(&conn, "github.auth_mode", &serde_json::json!("gh"))?;
    Ok(GithubAccount { login: user.login, mode: "gh".into() })
}

#[tauri::command]
pub fn github_login() -> AppResult<()> {
    // o `x-terminal-emulator` só existe no Debian e no Ubuntu
    let terminals = [
        ("x-terminal-emulator", "-e"),
        ("ptyxis", "--"),
        ("gnome-terminal", "--"),
        ("kgx", "--"),
        ("konsole", "-e"),
        ("xfce4-terminal", "-x"),
        ("kitty", "--"),
        ("alacritty", "-e"),
        ("foot", "--"),
        ("xterm", "-e"),
    ];
    for (term, exec) in terminals {
        let opened = std::process::Command::new(term)
            .args([exec, "gh", "auth", "login", "--hostname", "github.com", "--web", "--git-protocol", "https"])
            .spawn();
        if let Ok(mut child) = opened {
            // espera o terminal fechar, para ele não virar zumbi
            std::thread::spawn(move || child.wait());
            return Ok(());
        }
    }
    Err(AppError::Invalid(
        "não achei um terminal para abrir; rode você mesmo: gh auth login --hostname github.com --web --git-protocol https".into(),
    ))
}

#[tauri::command]
pub fn setting_get(state: State<'_, AppState>, key: String) -> AppResult<Option<Value>> {
    db::get_setting(&*state.conn()?, &key)
}

#[tauri::command]
pub fn setting_set(state: State<'_, AppState>, key: String, value: Value) -> AppResult<()> {
    db::set_setting(&*state.conn()?, &key, &value)
}

// ---------------- PRs ----------------

/// Busca nos provedores os PRs abertos dos repositórios monitorados, conforme o `sync.scope`.
#[tauri::command]
pub async fn sync_prs(app: tauri::AppHandle, state: State<'_, AppState>) -> AppResult<hosting::SyncResult> {
    let result = sync_all(&state.db, state.secrets.as_ref()).await?;
    tauri::async_runtime::spawn(async move { crate::cleanup::closed_prs(&review::Host::App(app)).await });
    Ok(result)
}

/// Publica os achados do review no PR (só quando o usuário pede). `seqs` limita a esses achados;
/// sem ele vão os bugs válidos (e as melhorias, se `improvements`). `request_changes` pede
/// mudanças no lugar de só comentar, onde o provedor aceita (GitHub).
#[tauri::command]
pub async fn review_publish(
    state: State<'_, AppState>,
    run_id: String,
    seqs: Option<Vec<i64>>,
    improvements: Option<bool>,
    request_changes: Option<bool>,
) -> AppResult<review::publish::PublishResult> {
    let _lock = state.publish_lock.lock().await;
    let opts = review::publish::Opts {
        only: seqs.as_deref(),
        what: if improvements.unwrap_or(false) { review::publish::What::All } else { review::publish::What::Bugs },
        request_changes: request_changes.unwrap_or(false),
    };
    review::publish::publish(&state.db, state.secrets.as_ref(), &run_id, opts).await
}

/// O texto de cada achado no formato que vai para o PR (Markdown), para o "Copiar".
#[tauri::command]
pub fn review_comment_text(state: State<'_, AppState>, run_id: String, seqs: Vec<i64>) -> AppResult<Vec<String>> {
    let view = run_view(&*state.conn()?, &run_id)?;
    Ok(seqs
        .iter()
        .filter_map(|n| view.findings.iter().find(|f| f.seq == *n))
        .map(|f| review::publish::comment_markdown(f, view.card_key.as_deref()))
        .collect())
}

/// `seq → link` dos achados já publicados no PR (o link pode faltar).
#[tauri::command]
pub fn review_published(state: State<'_, AppState>, run_id: String) -> AppResult<std::collections::BTreeMap<i64, Option<String>>> {
    review::publish::published(&*state.conn()?, &run_id)
}

fn lock(db: &Mutex<Connection>) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
    db.lock().map_err(|_| AppError::Invalid("conexão com o banco indisponível".into()))
}

/// O sync em si: usado pela tela e pelo modo sem janela (`--sync`, timer das 10h). Cada provedor
/// configurado vem da factory; a falha de um vira uma linha de erro e não impede o outro.
pub async fn sync_all(db: &Mutex<Connection>, store: &dyn SecretStore) -> AppResult<hosting::SyncResult> {
    sync_all_with(db, store, None).await
}

/// `scope` força o escopo do sync; sem ele vale a configuração `sync.scope`.
pub async fn sync_all_with(
    db: &Mutex<Connection>,
    store: &dyn SecretStore,
    scope: Option<hosting::Scope>,
) -> AppResult<hosting::SyncResult> {
    let scope = match scope {
        Some(s) => s,
        None => hosting::Scope::from_setting(db::get_setting(&*lock(db)?, "sync.scope")?.as_ref()),
    };
    let kinds = hosting::Provider::configured(&*lock(db)?)?;
    if kinds.is_empty() {
        return Err(AppError::Invalid("configure ao menos um repositório Bitbucket ou GitHub".into()));
    }
    let mut result = hosting::SyncResult { user: String::new(), repos: Vec::new(), requests: 0 };
    for kind in kinds {
        let provider = match hosting::Provider::connect(kind, db, store).await {
            Ok(p) => p,
            Err(e) => {
                result.repos.push(hosting::RepoSync { slug: kind.name().into(), open: 0, error: Some(e.to_string()), fetch_error: None });
                continue;
            }
        };
        match provider.sync(db, scope).await {
            Ok((user, repos)) => {
                if result.user.is_empty() {
                    result.user = user;
                }
                result.repos.extend(repos);
            }
            Err(e) => result.repos.push(hosting::RepoSync { slug: kind.name().into(), open: 0, error: Some(e.to_string()), fetch_error: None }),
        }
        result.requests += provider.requests();
    }
    Ok(result)
}

#[derive(Serialize)]
pub struct LastRun {
    id: String,
    status: String,
    stage: Option<String>,
    started_at: String,
    findings: i64,
    high: i64,
    /// Melhorias técnicas válidas (não entram em `findings`).
    improvements: i64,
    warning: Option<String>,
    /// O PR tem commits mais novos que o commit revisado.
    outdated: bool,
}

#[derive(Serialize)]
pub struct PrView {
    id: i64,
    repo: String,
    provider: String,
    owner: String,
    bb_id: i64,
    title: String,
    url: String,
    author: Option<String>,
    category: String,
    changes_requested: bool,
    changed_since_sync: bool,
    /// Eu já aprovei este PR (participante com approved = true).
    approved_by_me: bool,
    /// Commit do último review **concluído** (curto) e se o PR recebeu commits depois dele.
    /// Fica marcado até um review novo cobrir o commit mais recente.
    reviewed_sha: Option<String>,
    needs_rereview: bool,
    /// Início do último review concluído nos mesmos commits de origem e destino que a lista
    /// conhece: revisar de novo repetiria o mesmo trabalho (a UI pede confirmação).
    same_commits_reviewed_at: Option<String>,
    reviewers: Vec<bitbucket::sync::Reviewer>,
    source_branch: String,
    dest_branch: String,
    updated_on: String,
    last_run: Option<LastRun>,
    /// Comentários no PR (listagem do Bitbucket; inclui os meus).
    comment_count: Option<i64>,
    /// Última análise dos comentários (só nos meus PRs).
    fix: Option<crate::fix::FixSummary>,
    /// PR aberto do outro lado da mesma task (front ↔ back, pela branch ou pela chave do card).
    peer: Option<PeerView>,
}

#[derive(Serialize, Clone)]
pub struct PeerView {
    id: i64,
    repo: String,
    bb_id: i64,
    url: String,
    /// Também está em "Para eu revisar" (não é meu).
    review_requested: bool,
}

/// O par de cada PR na própria lista: o PR aberto do outro repo (`<x>-front` ↔ `<x>-back`) com a
/// mesma branch ou, senão, com a mesma chave de card; entre iguais, o atualizado por último
/// (a lista vem nessa ordem). Mesma regra do `review::related::peer_pr`.
fn pair_peers(prs: &mut [PrView]) {
    use crate::review::related;
    let peers: Vec<Option<PeerView>> = prs
        .iter()
        .map(|p| {
            let slug = related::peer_slug(&p.repo)?;
            let key = review::card_key(&p.source_branch, &p.title);
            let side = || prs.iter().filter(|q| q.repo == slug);
            let q = side()
                .find(|q| q.source_branch.eq_ignore_ascii_case(&p.source_branch))
                .or_else(|| side().find(|q| related::same_task(&q.source_branch, &q.title, &p.source_branch, key.as_deref())))?;
            Some(PeerView {
                id: q.id,
                repo: q.repo.clone(),
                bb_id: q.bb_id,
                url: q.url.clone(),
                review_requested: q.category == "review_requested",
            })
        })
        .collect();
    for (p, peer) in prs.iter_mut().zip(peers) {
        p.peer = peer;
    }
}

#[derive(Serialize)]
pub struct PrList {
    prs: Vec<PrView>,
    last_sync: Option<String>,
}

#[tauri::command]
pub fn list_prs(state: State<'_, AppState>) -> AppResult<PrList> {
    pr_list(&*state.conn()?)
}

/// As listas do app ("Para eu revisar" e "Meus PRs"), também usadas pelo `prs` do terminal.
pub fn pr_list(conn: &Connection) -> AppResult<PrList> {
    let ids = [hosting::Kind::Bitbucket, hosting::Kind::Github]
        .into_iter()
        .map(|k| Ok((k, hosting::me(conn, k)?)))
        .collect::<AppResult<std::collections::HashMap<_, _>>>()?;
    let mut stmt = conn.prepare(
        "SELECT p.id, r.slug, p.bb_id, p.title, p.url, p.author_name, p.category, p.changes_requested,
                p.changed_since_sync, p.reviewers_json, p.source_branch, p.dest_branch, p.updated_on,
                rr.id, rr.status, rr.stage, rr.started_at,
                (SELECT count(*) FROM findings f WHERE f.run_id = rr.id AND f.validation = 'ok'
                   AND ifnull(f.kind, '') != 'melhoria'
                   AND ifnull(f.audit_decision, '') != 'falso_positivo'),
                (SELECT count(*) FROM findings f WHERE f.run_id = rr.id AND f.validation = 'ok'
                   AND ifnull(f.audit_decision, '') != 'falso_positivo'
                   AND coalesce(f.audit_new_severity, f.severity) IN ('high', 'critical')),
                rr.warning,
                rr.source_sha IS NOT NULL AND substr(rr.source_sha, 1, length(p.source_sha)) != p.source_sha,
                (SELECT source_sha FROM review_runs WHERE pr_id = p.id AND status = 'completed'
                   ORDER BY started_at DESC LIMIT 1),
                p.source_sha,
                (SELECT started_at FROM review_runs WHERE pr_id = p.id AND status = 'completed'
                   AND substr(source_sha, 1, length(p.source_sha)) = p.source_sha
                   AND substr(dest_sha, 1, length(p.dest_sha)) = p.dest_sha
                   ORDER BY started_at DESC LIMIT 1),
                (SELECT count(*) FROM findings f WHERE f.run_id = rr.id AND f.validation = 'ok' AND f.kind = 'melhoria'),
                p.comment_count, r.provider, r.workspace
         FROM pull_requests p
         JOIN repositories r ON r.id = p.repository_id
         LEFT JOIN review_runs rr ON rr.id = (SELECT id FROM review_runs WHERE pr_id = p.id ORDER BY started_at DESC LIMIT 1)
         WHERE p.state = 'OPEN'
         ORDER BY p.updated_on DESC",
    )?;
    let mut fixes = crate::fix::summaries(conn)?;
    let mut prs = stmt
        .query_map([], |r| {
            let reviewers: Vec<bitbucket::sync::Reviewer> =
                serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default();
            let rr = hosting::RepoRef::from_row(&r.get::<_, String>(26)?, r.get(27)?, r.get(1)?)?;
            let approved_by_me = ids[&rr.kind].as_ref().is_some_and(|m| reviewers.iter().any(|x| x.approved && x.uuid.as_ref() == Some(m)));
            let run_id: Option<String> = r.get(13)?;
            let reviewed: Option<String> = r.get(21)?;
            let current: String = r.get(22)?;
            let needs_rereview = reviewed.as_ref().is_some_and(|s| !current.is_empty() && !s.starts_with(&current));
            Ok(PrView {
                id: r.get(0)?,
                repo: r.get(1)?,
                provider: rr.kind.as_str().to_owned(),
                owner: rr.owner,
                bb_id: r.get(2)?,
                title: r.get(3)?,
                url: r.get(4)?,
                author: r.get(5)?,
                category: r.get(6)?,
                changes_requested: r.get(7)?,
                changed_since_sync: r.get(8)?,
                approved_by_me,
                reviewed_sha: reviewed.map(|s| s.chars().take(12).collect()),
                needs_rereview,
                same_commits_reviewed_at: r.get(23)?,
                reviewers,
                source_branch: r.get(10)?,
                dest_branch: r.get(11)?,
                updated_on: r.get(12)?,
                last_run: match run_id {
                    Some(id) => Some(LastRun {
                        id,
                        status: r.get(14)?,
                        stage: r.get(15)?,
                        started_at: r.get(16)?,
                        findings: r.get(17)?,
                        high: r.get(18)?,
                        improvements: r.get(24)?,
                        warning: r.get(19)?,
                        outdated: r.get(20)?,
                    }),
                    None => None,
                },
                comment_count: r.get(25)?,
                fix: None,
                peer: None,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for pr in &mut prs {
        pr.fix = fixes.remove(&format!("pr:{}", pr.id));
    }
    pair_peers(&mut prs);
    let last_sync: Option<String> = conn
        .query_row("SELECT max(finished_at) FROM sync_runs WHERE status IN ('completed', 'failed')", [], |r| r.get(0))?;
    Ok(PrList { prs, last_sync })
}

/// Custo dos reviews e de cada agente (aba Uso).
#[tauri::command]
pub fn usage_get(state: State<'_, AppState>) -> AppResult<review::usage::Usage> {
    review::usage::usage(&*state.conn()?)
}

/// O que já saiu e o que vem no Crivo (aba Roadmap).
#[tauri::command]
pub async fn roadmap_get() -> AppResult<crate::roadmap::Roadmap> {
    crate::roadmap::load().await
}

// ---------------- Review ----------------

#[tauri::command]
pub fn review_start(app: tauri::AppHandle, pr_id: i64) -> AppResult<String> {
    review::start(review::Host::App(app), pr_id)
}

/// "Revisar" em Para eu revisar: o PR e os outros repositórios da mesma task (`review::task`).
#[tauri::command]
pub async fn review_start_task(app: tauri::AppHandle, pr_id: i64) -> AppResult<review::task::TaskStart> {
    review::task::start(review::Host::App(app), pr_id).await
}

#[tauri::command]
pub fn review_cancel(state: State<'_, AppState>, run_id: String) -> AppResult<()> {
    review::cancel(&state, &run_id)
}

#[derive(Serialize)]
pub struct FindingView {
    pub(crate) seq: i64,
    pub(crate) project: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) severity: Option<String>,
    pub(crate) severity_reason: Option<String>,
    pub(crate) impact: Option<String>,
    pub(crate) file: Option<String>,
    pub(crate) line: Option<i64>,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) steps: Vec<String>,
    pub(crate) pattern_ref: Option<String>,
    pub(crate) confidence: Option<String>,
    pub(crate) markdown: Option<String>,
    pub(crate) validation: String,
    pub(crate) reject_reason: Option<String>,
    pub(crate) in_diff: Option<bool>,
    pub(crate) audit_decision: Option<String>,
    pub(crate) audit_new_severity: Option<String>,
    pub(crate) audit_rationale: Option<String>,
    /// Só em melhoria (`kind = "melhoria"`): categoria, o que garante a equivalência e a forma simples.
    pub(crate) category: Option<String>,
    pub(crate) evidence: Option<String>,
    /// Forma livre das melhorias gravadas antes da migration 0008.
    pub(crate) suggestion: Option<String>,
    /// Melhoria no formato do Qodo: trecho literal (`line..=end_line`), substituição completa e
    /// nota do juiz (0 a 10) com a importância derivada dela.
    pub(crate) end_line: Option<i64>,
    pub(crate) existing_code: Option<String>,
    pub(crate) improved_code: Option<String>,
    pub(crate) score: Option<i64>,
    pub(crate) score_why: Option<String>,
    pub(crate) importance: Option<String>,
    /// Pedido de mudanças (`rc-validator`): bloqueante, sugestao ou fora; o principal, quando
    /// este repete outro; o comentário pronto e o porquê (só para o revisor).
    pub(crate) rc_decision: Option<String>,
    pub(crate) rc_duplicate_of: Option<i64>,
    pub(crate) rc_body: Option<String>,
    pub(crate) rc_reason: Option<String>,
}

/// Achado de um review anterior que sumiu neste (selo "corrigido").
#[derive(Serialize)]
pub struct ResolvedFinding {
    #[serde(flatten)]
    finding: FindingView,
    from_run_id: String,
    from_started_at: String,
}

#[derive(Serialize)]
pub struct RunView {
    pub(crate) id: String,
    /// Nulo no review de branch local (`repo_slug` + `branch`).
    pub(crate) pr_id: Option<i64>,
    pub(crate) repo_slug: Option<String>,
    pub(crate) branch: Option<String>,
    pub(crate) status: String,
    pub(crate) stage: Option<String>,
    pub(crate) audit_status: Option<String>,
    /// Análise de complexidade (Haiku): running, completed, failed ou cancelled.
    pub(crate) quality_status: Option<String>,
    pub(crate) card_key: Option<String>,
    pub(crate) started_at: String,
    pub(crate) finished_at: Option<String>,
    pub(crate) cost_usd: Option<f64>,
    pub(crate) error: Option<String>,
    pub(crate) warning: Option<String>,
    /// PR que precisa de checkout para o teste no navegador rodar, e o rótulo `repo#id`.
    /// Pedido de mudanças: running, completed, failed, cancelled, not_needed ou nulo (não se aplica).
    pub(crate) rc_status: Option<String>,
    pub(crate) rc_summary: Option<String>,
    /// Link do review enviado ao GitHub.
    pub(crate) rc_sent_url: Option<String>,
    pub(crate) run_dir: String,
    pub(crate) findings: Vec<FindingView>,
    /// Achados de reviews anteriores que este não repete, com o código em outro commit.
    pub(crate) resolved: Vec<ResolvedFinding>,
    pub(crate) log: Vec<String>,
    /// Etapas com hora de início e fim (vazio nas execuções anteriores à migration 0012).
    pub(crate) steps: Vec<review::usage::StepView>,
    /// Chamadas ao Claude, com modelo, custo e duração.
    pub(crate) calls: Vec<review::usage::CallView>,
    /// Critérios do card com a evidência (`card-check.json`); nulo se a etapa não rodou.
    pub(crate) card_check: Option<review::card_check::CardCheck>,
    /// O que o PR fez contra o que foi pedido (`delivery.json`); nulo se a etapa não rodou.
    pub(crate) delivery: Option<review::delivery::Delivery>,
    /// Achados que valem, do maior risco para o menor.
    pub(crate) risks: Vec<review::delivery::Risk>,
    /// O relato e a tabela de achados em Markdown, para copiar.
    pub(crate) delivery_text: Option<String>,
}

#[tauri::command]
pub fn review_get(state: State<'_, AppState>, run_id: String) -> AppResult<RunView> {
    run_view(&*state.conn()?, &run_id)
}

/// Achados de uma execução (ou só o `seq` pedido), na ordem em que foram gravados.
fn findings_of(conn: &Connection, run_id: &str, seq: Option<i64>) -> AppResult<Vec<FindingView>> {
    let mut stmt = conn.prepare(
        "SELECT seq, project, kind, severity, severity_reason, impact, file, line, title, description, steps_json,
                pattern_ref, confidence, markdown, validation, reject_reason, in_diff, audit_decision,
                audit_new_severity, audit_rationale, category, evidence, suggestion,
                end_line, existing_code, improved_code, score, score_why, importance,
                rc_decision, rc_duplicate_of, rc_body, rc_reason
         FROM findings WHERE run_id = ?1 AND (?2 IS NULL OR seq = ?2) ORDER BY seq",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![run_id, seq], |r| {
            let steps: String = r.get(10)?;
            Ok(FindingView {
                seq: r.get(0)?,
                project: r.get(1)?,
                kind: r.get(2)?,
                severity: r.get(3)?,
                severity_reason: r.get(4)?,
                impact: r.get(5)?,
                file: r.get(6)?,
                line: r.get(7)?,
                title: r.get(8)?,
                description: r.get(9)?,
                steps: serde_json::from_str(&steps).unwrap_or_default(),
                pattern_ref: r.get(11)?,
                confidence: r.get(12)?,
                markdown: r.get(13)?,
                validation: r.get(14)?,
                reject_reason: r.get(15)?,
                in_diff: r.get(16)?,
                audit_decision: r.get(17)?,
                audit_new_severity: r.get(18)?,
                audit_rationale: r.get(19)?,
                category: r.get(20)?,
                evidence: r.get(21)?,
                suggestion: r.get(22)?,
                end_line: r.get(23)?,
                existing_code: r.get(24)?,
                improved_code: r.get(25)?,
                score: r.get(26)?,
                score_why: r.get(27)?,
                importance: r.get(28)?,
                rc_decision: r.get(29)?,
                rc_duplicate_of: r.get(30)?,
                rc_body: r.get(31)?,
                rc_reason: r.get(32)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Execução com os achados e o fim do log (painel e modo terminal).
pub fn run_view(conn: &Connection, run_id: &str) -> AppResult<RunView> {
    let mut run = conn.query_row(
        "SELECT rr.id, rr.pr_id, rr.status, rr.stage, rr.audit_status, rr.card_key, rr.started_at, rr.finished_at,
                rr.cost_usd, rr.error, rr.run_dir, rr.warning, rr.quality_status, rr.repo_slug, rr.branch,
                rr.rc_status, rr.rc_summary, rr.rc_sent_url
         FROM review_runs rr
         WHERE rr.id = ?1",
        [run_id],
        |r| {
            Ok(RunView {
                id: r.get(0)?,
                pr_id: r.get(1)?,
                status: r.get(2)?,
                stage: r.get(3)?,
                audit_status: r.get(4)?,
                card_key: r.get(5)?,
                started_at: r.get(6)?,
                finished_at: r.get(7)?,
                cost_usd: r.get(8)?,
                error: r.get(9)?,
                run_dir: r.get(10)?,
                warning: r.get(11)?,
                quality_status: r.get(12)?,
                repo_slug: r.get(13)?,
                branch: r.get(14)?,
                rc_status: r.get(15)?,
                rc_summary: r.get(16)?,
                rc_sent_url: r.get(17)?,
                findings: vec![],
                resolved: vec![],
                log: vec![],
                steps: vec![],
                calls: vec![],
                card_check: None,
                delivery: None,
                risks: vec![],
                delivery_text: None,
            })
        },
    )?;
    run.card_check = review::card_check::load(Path::new(&run.run_dir));
    run.findings = findings_of(conn, run_id, None)?;
    run.delivery = review::delivery::load(Path::new(&run.run_dir));
    run.risks = review::delivery::risks(&run.findings);
    run.delivery_text = review::delivery::markdown(run.delivery.as_ref(), &run.risks);
    run.resolved = review::resolved::for_run(conn, run_id)?
        .into_iter()
        .filter_map(|x| {
            let finding = findings_of(conn, &x.run_id, Some(x.seq)).ok()?.into_iter().next()?;
            Some(ResolvedFinding { finding, from_run_id: x.run_id, from_started_at: x.started_at })
        })
        .collect();
    let log = std::fs::read_to_string(std::path::Path::new(&run.run_dir).join("run.log")).unwrap_or_default();
    run.log = log.lines().rev().take(400).map(str::to_owned).collect::<Vec<_>>().into_iter().rev().collect();
    // execução antiga: as chamadas vêm dos *.result.json na primeira leitura
    if run.status != "running" {
        review::usage::backfill_run(conn, run_id)?;
    }
    run.steps = review::usage::steps(conn, run_id)?;
    run.calls = review::usage::calls(conn, run_id)?;
    Ok(run)
}

// ---------------- Checkout ----------------

#[derive(Serialize)]
pub struct CheckoutResult {
    repo: String,
    branch: String,
    head: String,
    /// O checkout ficou exatamente no commit do PR conhecido pelo app?
    at_pr_commit: bool,
}

/// Pedido explícito do usuário: deixa o clone local na branch do PR, com o que o último
/// sync trouxe (sem rede): checkout → merge --ff-only origin/<branch>.
/// Recusa se houver alteração não commitada ou se a branch local divergiu.
#[tauri::command]
pub async fn checkout_pr(state: State<'_, AppState>, pr_id: i64) -> AppResult<CheckoutResult> {
    let (rr, branch, sha, number, root) = {
        let conn = state.conn()?;
        let (rr, branch, sha, number): (hosting::RepoRef, String, String, i64) = conn.query_row(
            "SELECT r.provider, r.workspace, r.slug, p.source_branch, p.source_sha, p.bb_id FROM pull_requests p
             JOIN repositories r ON r.id = p.repository_id WHERE p.id = ?1",
            [pr_id],
            |r| Ok((hosting::RepoRef::from_row(&r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        (rr, branch, sha, number, review::repos_root(&conn)?)
    };
    let repo = rr.clone_dir(&root)?;
    let (branch, head) = rr.checkout(&repo, number, &branch).await?;
    Ok(CheckoutResult { at_pr_commit: head.starts_with(&sha) || sha.starts_with(&head), repo: rr.slug, branch, head })
}

// ---------------- Chat sobre o review ----------------

#[tauri::command]
pub fn chat_ask(app: tauri::AppHandle, run_id: String, question: String) -> AppResult<()> {
    review::chat::ask(app, run_id, question)
}

#[derive(Serialize)]
pub struct ChatView {
    messages: Vec<review::chat::ChatMessage>,
    /// Há uma pergunta sendo respondida agora.
    busy: bool,
}

#[tauri::command]
pub fn chat_get(state: State<'_, AppState>, run_id: String) -> AppResult<ChatView> {
    let busy = state.reviews.lock().unwrap().contains_key(&format!("chat:{run_id}"));
    Ok(ChatView { messages: review::chat::messages(&*state.conn()?, &run_id)?, busy })
}

#[tauri::command]
pub fn chat_cancel(state: State<'_, AppState>, run_id: String) -> AppResult<()> {
    review::chat::cancel(&state, &run_id)
}

// ---------------- Diff do PR (aba "Diff" do painel) ----------------

/// Arquivos alterados na visão pedida (commit revisado ou ponta atual), sem rede.
#[tauri::command]
pub async fn diff_files(state: State<'_, AppState>, run_id: String, view: crate::diff::View) -> AppResult<crate::diff::DiffSummary> {
    let t = crate::diff::target(&*state.conn()?, &run_id, view)?;
    crate::diff::summary(&t).await
}

/// Diff de um arquivo da visão, cortado em 1 MB, nos commits do resumo que a tela mostra
/// (`base_sha`/`head_sha` do `diff_files`). `old_path` só em renomeação.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn diff_file(
    state: State<'_, AppState>,
    run_id: String,
    view: crate::diff::View,
    base_sha: String,
    head_sha: String,
    path: String,
    old_path: Option<String>,
) -> AppResult<crate::diff::FileDiff> {
    let t = crate::diff::pin(crate::diff::target(&*state.conn()?, &run_id, view)?, &base_sha, &head_sha)?;
    crate::diff::one_file(&t, &path, old_path.as_deref()).await
}

// ---------------- Limite de uso do Claude ----------------

#[tauri::command]
pub fn claude_limit_get(app: tauri::AppHandle) -> Option<review::LimitState> {
    review::active_limit(&app)
}

/// "Tentar agora": libera a pausa; se o limite continuar, a próxima execução marca de novo.
#[tauri::command]
pub fn claude_limit_clear(app: tauri::AppHandle) {
    review::clear_limit(&app)
}

// ---------------- Correção automática (Meus PRs e Minhas branches) ----------------

fn fix_view(state: &AppState, id: Option<String>) -> AppResult<Option<crate::fix::FixView>> {
    let Some(id) = id else { return Ok(None) };
    let busy = state.reviews.lock().unwrap().contains_key(&format!("fix:{id}"));
    Ok(Some(crate::fix::view(&*state.conn()?, &id, busy)?))
}

/// Última correção dos comentários do PR (null se nunca rodou).
#[tauri::command]
pub fn fix_get(state: State<'_, AppState>, pr_id: i64) -> AppResult<Option<crate::fix::FixView>> {
    let id = crate::fix::latest_pr_id(&*state.conn()?, pr_id)?;
    fix_view(&state, id)
}

/// Última correção da branch local (null se nunca rodou).
#[tauri::command]
pub fn fix_get_branch(state: State<'_, AppState>, repo_slug: String, branch: String) -> AppResult<Option<crate::fix::FixView>> {
    let id = crate::fix::latest_branch_id(&*state.conn()?, &repo_slug, &branch)?;
    fix_view(&state, id)
}

#[tauri::command]
pub fn fix_start(app: tauri::AppHandle, pr_id: i64, force: bool) -> AppResult<String> {
    crate::fix::start(review::Host::App(app), pr_id, force).map(|(id, _)| id)
}

/// "Buscar novos comentários" numa correção de PR.
#[tauri::command]
pub fn fix_refresh(app: tauri::AppHandle, fix_id: String) -> AppResult<()> {
    crate::fix::refresh(review::Host::App(app), fix_id).map(|_| ())
}

/// "Analisar" um ou mais comentários (Meus PRs).
#[tauri::command]
pub fn fix_analyze(app: tauri::AppHandle, comment_ids: Vec<i64>) -> AppResult<()> {
    crate::fix::analyze(review::Host::App(app), comment_ids).map(|_| ())
}

/// "Corrigir" em achados de um review de branch local.
#[tauri::command]
pub async fn fix_add_findings(app: tauri::AppHandle, run_id: String, seqs: Vec<i64>) -> AppResult<String> {
    crate::fix::add_findings(review::Host::App(app), run_id, seqs).await
}

#[tauri::command]
pub fn fix_cancel(state: State<'_, AppState>, fix_id: String) -> AppResult<()> {
    crate::fix::cancel(&state, &fix_id)
}

#[tauri::command]
pub async fn fix_discard(app: tauri::AppHandle, fix_id: String) -> AppResult<()> {
    crate::fix::discard(review::Host::App(app), fix_id).await
}

#[tauri::command]
pub fn fix_ask(app: tauri::AppHandle, comment_id: i64, text: String) -> AppResult<()> {
    crate::fix::ask(review::Host::App(app), comment_id, text).map(|_| ())
}

/// Grava a sugestão aprovada no worktree da correção; devolve os arquivos alterados.
#[tauri::command]
pub fn fix_approve(app: tauri::AppHandle, comment_id: i64) -> AppResult<Vec<String>> {
    crate::fix::approve(&review::Host::App(app), comment_id)
}

/// Commit pelo committer; no PR, já faz o push; na branch local, avança a branch.
#[tauri::command]
pub fn fix_commit(app: tauri::AppHandle, fix_id: String) -> AppResult<()> {
    crate::fix::commit(review::Host::App(app), fix_id).map(|_| ())
}

/// Push da branch local depois do commit.
#[tauri::command]
pub async fn fix_push(app: tauri::AppHandle, fix_id: String) -> AppResult<()> {
    crate::fix::push_branch(review::Host::App(app), fix_id).await
}

// ---------------- Minhas branches ----------------

#[derive(Serialize)]
pub struct BranchView {
    #[serde(flatten)]
    branch: crate::branches::LocalBranch,
    last_run: Option<LastRun>,
    fix: Option<crate::fix::FixSummary>,
}

#[derive(Serialize)]
pub struct ProjectView {
    slug: String,
    kind: &'static str,
    base: Option<String>,
    last_commit: Option<String>,
    error: Option<String>,
    branches: Vec<BranchView>,
}

/// Repositórios da pasta configurada e as branches locais, com o último review e a última
/// correção de cada uma. Sem rede.
#[tauri::command]
pub async fn local_branches(state: State<'_, AppState>) -> AppResult<Vec<ProjectView>> {
    let (root, hidden) = {
        let conn = state.conn()?;
        (review::repos_root(&conn)?, crate::branches::hidden(&conn)?)
    };
    let projects = crate::branches::list(&root, &hidden).await?;
    let conn = state.conn()?;
    let mut fixes = crate::fix::summaries(&conn)?;
    let mut stmt = conn.prepare(
        "SELECT rr.repo_slug, rr.branch, rr.id, rr.status, rr.stage, rr.started_at,
                (SELECT count(*) FROM findings f WHERE f.run_id = rr.id AND f.validation = 'ok'
                   AND ifnull(f.kind, '') != 'melhoria' AND ifnull(f.audit_decision, '') != 'falso_positivo'),
                (SELECT count(*) FROM findings f WHERE f.run_id = rr.id AND f.validation = 'ok'
                   AND ifnull(f.audit_decision, '') != 'falso_positivo'
                   AND coalesce(f.audit_new_severity, f.severity) IN ('high', 'critical')),
                (SELECT count(*) FROM findings f WHERE f.run_id = rr.id AND f.validation = 'ok' AND f.kind = 'melhoria'),
                rr.warning, ifnull(rr.source_sha, '')
         FROM review_runs rr
         WHERE rr.repo_slug IS NOT NULL
           AND rr.id = (SELECT x.id FROM review_runs x WHERE x.repo_slug = rr.repo_slug AND x.branch = rr.branch
                        ORDER BY x.started_at DESC LIMIT 1)",
    )?;
    let mut runs: std::collections::HashMap<(String, String), (LastRun, String)> = stmt
        .query_map([], |r| {
            Ok((
                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                (
                    LastRun {
                        id: r.get(2)?,
                        status: r.get(3)?,
                        stage: r.get(4)?,
                        started_at: r.get(5)?,
                        findings: r.get(6)?,
                        high: r.get(7)?,
                        improvements: r.get(8)?,
                        warning: r.get(9)?,
                        outdated: false,
                    },
                    r.get::<_, String>(10)?,
                ),
            ))
        })?
        .collect::<Result<_, _>>()?;
    Ok(projects
        .into_iter()
        .map(|p| ProjectView {
            branches: p
                .branches
                .into_iter()
                .map(|b| {
                    let last_run = runs.remove(&(p.slug.clone(), b.name.clone())).map(|(mut run, sha)| {
                        // a branch tem commits depois do commit revisado
                        run.outdated = !sha.is_empty() && sha != b.sha;
                        run
                    });
                    let fix = fixes.remove(&format!("branch:{}:{}", p.slug, b.name));
                    BranchView { branch: b, last_run, fix }
                })
                .collect(),
            slug: p.slug,
            kind: p.kind,
            base: p.base,
            last_commit: p.last_commit,
            error: p.error,
        })
        .collect())
}

/// Review de uma branch local (sem PR), comparada com a base da origin.
#[tauri::command]
pub async fn review_start_branch(app: tauri::AppHandle, repo_slug: String, branch: String) -> AppResult<String> {
    review::start_branch(review::Host::App(app), repo_slug, branch).await
}

/// "Revisar" em Minhas branches: a branch e os outros repositórios da mesma task (`review::task`).
#[tauri::command]
pub async fn review_start_branch_task(
    app: tauri::AppHandle,
    repo_slug: String,
    branch: String,
) -> AppResult<review::task::TaskStart> {
    review::task::start_branch(review::Host::App(app), repo_slug, branch).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lista_traz_o_pr_do_outro_lado() {
        let conn = db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO repositories (id, workspace, slug) VALUES (1, 'w', 'acme-front'), (2, 'w', 'acme-back');
             INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch,
               source_sha, dest_sha, state, created_on, updated_on, category) VALUES
             (1, 1, 10, 'PROJ-7 tela', 'uf', 'a', 'feature/login', 'dev', 's', 'd', 'OPEN', 'c', '2026-11-03', 'review_requested'),
             (2, 2, 20, 'api', 'ub', 'a', 'PROJ-7', 'dev', 's', 'd', 'OPEN', 'c', '2026-11-02', 'authored'),
             (3, 2, 21, 'outra', 'ub2', 'a', 'PROJ-9', 'dev', 's', 'd', 'OPEN', 'c', '2026-11-01', 'review_requested');",
        )
        .unwrap();
        let list = pr_list(&conn).unwrap();
        let peer = |id: i64| list.prs.iter().find(|p| p.id == id).unwrap().peer.as_ref().map(|q| (q.id, q.review_requested));
        // o front sem o nome do card na branch acha o back pela chave do título, e vice-versa
        assert_eq!(peer(1), Some((2, false)));
        assert_eq!(peer(2), Some((1, true)));
        assert_eq!(peer(3), None);
    }

    #[test]
    fn run_view_traz_etapas_e_chamadas() {
        let conn = db::open_in_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("prr-runview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("review-sonnet.result.json"), r#"{"total_cost_usd": 0.3, "is_error": false}"#).unwrap();
        conn.execute(
            "INSERT INTO review_runs (id, repo_slug, branch, status, run_dir) VALUES ('antigo', 'back', 'PROJ-1', 'completed', ?1),
                                                                                  ('novo', 'back', 'PROJ-2', 'running', ?1)",
            [dir.display().to_string()],
        )
        .unwrap();
        // execução antiga: as chamadas vêm dos arquivos na primeira leitura
        let v = run_view(&conn, "antigo").unwrap();
        assert_eq!((v.calls.len(), v.calls[0].imported, v.steps.len()), (1, true, 0));
        // em andamento: não importa nada (as chamadas chegam pelo review)
        review::usage::step_start(&conn, "novo", "Sonnet revisando").unwrap();
        let v = run_view(&conn, "novo").unwrap();
        assert_eq!((v.calls.len(), v.steps.len()), (0, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------- Gatilhos ----------------

use crate::triggers::{self, manager::{Emit, TriggerEvent, TriggerState}, runtime::NodeRuntime, Trigger};

#[derive(Serialize)]
pub struct TriggerView {
    pub trigger: Trigger,
    pub state: TriggerState,
    /// Comando que vai rodar, para mostrar na tela.
    pub preview: String,
    /// Motivo de o gatilho não poder rodar (validação), se houver.
    pub error: Option<String>,
}

fn trigger_view(t: Trigger, all: &[Trigger], mgr: &triggers::manager::Manager) -> TriggerView {
    TriggerView {
        state: mgr.state(&t.id),
        preview: triggers::build::launch(&t).display,
        error: triggers::validate(&t, all).err().map(|e| e.to_string()),
        trigger: t,
    }
}

/// Emite os eventos para a UI. Roda com a trava do gerenciador presa: só `app.emit`.
pub(crate) fn trigger_emit(app: tauri::AppHandle) -> Emit {
    std::sync::Arc::new(move |ev| match ev {
        TriggerEvent::Status { id, state } => {
            let _ = app.emit("trigger-status", serde_json::json!({ "id": id, "state": state }));
        }
        TriggerEvent::Log { id, lines } => {
            let _ = app.emit("trigger-log", serde_json::json!({ "id": id, "lines": lines }));
        }
    })
}

/// Carrega o gatilho e confere que ele pode rodar.
fn trigger_checked(state: &AppState, id: &str) -> AppResult<Trigger> {
    let all = triggers::load(&*state.conn()?)?;
    let t = all
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .ok_or_else(|| AppError::Invalid("gatilho não encontrado".into()))?;
    triggers::validate(&t, &all)?;
    Ok(t)
}

#[tauri::command]
pub fn triggers_list(state: State<'_, AppState>) -> AppResult<Vec<TriggerView>> {
    let all = triggers::load(&*state.conn()?)?;
    Ok(all.iter().cloned().map(|t| trigger_view(t, &all, &state.triggers)).collect())
}

#[tauri::command]
pub fn trigger_save(state: State<'_, AppState>, trigger: Trigger) -> AppResult<Trigger> {
    triggers::save(&*state.conn()?, trigger)
}

#[tauri::command]
pub fn trigger_delete(state: State<'_, AppState>, id: String) -> AppResult<()> {
    if matches!(state.triggers.state(&id), TriggerState::Running { .. } | TriggerState::Stopping) {
        return Err(AppError::Invalid("pare o gatilho antes de apagar".into()));
    }
    state.triggers.forget(&id)?;
    triggers::delete(&*state.conn()?, &id)
}

#[tauri::command]
pub async fn trigger_start(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> AppResult<()> {
    let t = trigger_checked(&state, &id)?;
    state.triggers.start(&t, trigger_emit(app)).await
}

#[tauri::command]
pub async fn trigger_stop(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> AppResult<()> {
    state.triggers.stop(&id, trigger_emit(app)).await
}

#[tauri::command]
pub async fn trigger_restart(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> AppResult<()> {
    let t = trigger_checked(&state, &id)?;
    state.triggers.restart(&t, trigger_emit(app)).await
}

#[tauri::command]
pub fn trigger_log(state: State<'_, AppState>, id: String) -> AppResult<Vec<String>> {
    state.triggers.tail(&id, 2000)
}

#[tauri::command]
pub fn trigger_scripts(package_json: String) -> AppResult<Vec<String>> {
    triggers::runtime::package_scripts(std::path::Path::new(&triggers::expand_tilde(package_json.trim())))
}

/// Node do sistema primeiro, depois os dos gerenciadores (nvm, fnm, volta).
#[tauri::command]
pub async fn node_runtimes() -> AppResult<Vec<NodeRuntime>> {
    let mut out: Vec<NodeRuntime> = triggers::runtime::system_node().await.into_iter().collect();
    if let Some(home) = std::env::var_os("HOME") {
        out.extend(triggers::runtime::detect_managed(std::path::Path::new(&home)));
    }
    Ok(out)
}

#[tauri::command]
pub fn trigger_preview(trigger: Trigger) -> String {
    triggers::build::launch(&trigger).display
}
