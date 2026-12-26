//! Publica os achados de um review no PR, no Bitbucket e no GitHub.
//!
//! No modo usuário só acontece quando a pessoa pede (o botão do painel, `-p --post` ou `publish`);
//! no modo servidor (`serve`, `review-open --post`), sozinha depois do review. O texto vai em
//! Markdown, sem HTML; a chave do card no rodapé vira link do Jira onde há a integração.
//!
//! Com `arquivo:linha` no diff, sai preso à linha; senão, como comentário geral com o
//! `arquivo:linha` no texto. O que já foi publicado fica em `published_findings` e não se repete.
//!
//! Antes de sair, cada texto passa pelo `mask_outgoing` e pelo `plain_markdown`: segredo do cofre vira `***` e texto
//! com cara de credencial não é publicado (o achado fica em `failed`).

use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::commands::FindingView;
use crate::error::{AppError, AppResult};
use crate::hosting::outgoing::{OutComment, Posted, ensure_can_comment};
use crate::hosting::{Provider, RepoRef};
use crate::secrets::SecretStore;

/// Linguagem do bloco de código pela extensão (o provedor usa para colorir).
fn lang(file: &str) -> &'static str {
    match file.rsplit('.').next().unwrap_or("") {
        "php" => "php",
        "vue" => "html",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        "rs" => "rust",
        "go" => "go",
        "java" => "java",
        "rb" => "ruby",
        "sql" => "sql",
        "json" => "json",
        "yml" | "yaml" => "yaml",
        "css" | "scss" => "css",
        "html" | "blade" => "html",
        "sh" | "bash" => "bash",
        _ => "",
    }
}

/// Peça neutra do comentário. Cada `Dialect` sabe desenhá-la; assim um destino novo (comentário no
/// card do Jira, Slack) só acrescenta um `render`, sem mexer no que o achado diz.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// Linha de cabeçalho: rótulo forte, nota opcional e o `arquivo:linha`.
    Head { label: String, note: String, loc: String },
    Title(String),
    Para(String),
    /// "Rótulo: texto" na mesma linha.
    Labeled(String, String),
    Steps { label: String, items: Vec<String> },
    Code { label: String, file: String, code: String },
    Note(String),
    Footer(String),
}

/// Formato do texto de saída.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Markdown do PR (Bitbucket e GitHub).
    Markdown,
    /// Wiki markup do Jira (`{code}`, `*negrito*`), para comentar no card. Ainda sem uso.
    #[allow(dead_code)]
    JiraWiki,
}

impl Dialect {
    fn render(self, blocks: &[Block]) -> String {
        let parts: Vec<String> = blocks.iter().map(|b| self.block(b)).filter(|p| !p.trim().is_empty()).collect();
        parts.join("\n\n")
    }

    fn block(self, b: &Block) -> String {
        let md = self == Dialect::Markdown;
        let (strong, em) = if md { ("**", "*") } else { ("*", "_") };
        match b {
            Block::Head { label, note, loc } => {
                let loc = if loc.is_empty() { String::new() } else if md { format!(" · `{loc}`") } else { format!(" · {{{{{loc}}}}}") };
                format!("{strong}{label}{strong}{note}{loc}")
            }
            Block::Title(t) => format!("{strong}{t}{strong}"),
            Block::Para(t) => t.clone(),
            Block::Labeled(l, t) => format!("{strong}{l}:{strong} {t}"),
            Block::Steps { label, items } => {
                let mark = if md { "" } else { "# " };
                let lines: Vec<String> =
                    items.iter().enumerate().map(|(i, t)| if md { format!("{}. {t}", i + 1) } else { format!("{mark}{t}") }).collect();
                format!("{strong}{label}{strong}\n\n{}", lines.join("\n"))
            }
            Block::Code { label, file, code } => {
                let code = code.trim_matches('\n');
                let body = if md {
                    // 4 crases se o trecho já traz um bloco
                    let ticks = if code.contains("```") { "````" } else { "```" };
                    format!("{ticks}{}\n{code}\n{ticks}", lang(file))
                } else {
                    let l = lang(file);
                    let open = if l.is_empty() { "{code}".to_owned() } else { format!("{{code:{l}}}") };
                    format!("{open}\n{code}\n{{code}}")
                };
                format!("{strong}{label}{strong}\n\n{body}")
            }
            Block::Note(t) => format!("{em}{t}{em}"),
            Block::Footer(t) => format!("{}{em}{t}{em}", if md { "---\n" } else { "----\n" }),
        }
    }
}

fn s(v: &Option<String>) -> &str {
    v.as_deref().map(str::trim).unwrap_or("")
}

/// Severidade que vale: a do Opus, se ele ajustou.
pub fn effective_severity(f: &FindingView) -> String {
    match (s(&f.audit_decision), &f.audit_new_severity) {
        ("severidade_ajustada", Some(n)) if !n.trim().is_empty() => n.trim().to_uppercase(),
        _ => s(&f.severity).to_uppercase(),
    }
}

/// Tipo do achado que não é melhoria: `bug`, `requisito` (diverge do card), `regressao`...
fn kind_label(k: &str) -> String {
    match k {
        "" | "bug" => "Bug".into(),
        "requisito" => "Requisito".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

fn category_label(c: &str) -> &'static str {
    match c {
        "desempenho" => "Desempenho",
        "teste" => "Teste",
        _ => "Melhoria técnica",
    }
}

/// O que o achado diz, sem formato. `card_key` vai no rodapé.
pub fn blocks(f: &FindingView, card_key: Option<&str>) -> Vec<Block> {
    let file = s(&f.file).to_owned();
    let loc = if file.is_empty() { String::new() } else { format!("{file}:{}", f.line.unwrap_or(0)) };
    let code = |label: &str, c: &str| Block::Code { label: label.into(), file: file.clone(), code: c.into() };
    let mut out = Vec::new();

    if f.kind.as_deref() == Some("melhoria") {
        let note = f.score.map(|n| format!(" · nota {n}/10")).unwrap_or_default();
        out.push(Block::Head { label: category_label(s(&f.category)).into(), note, loc });
        out.push(Block::Title(s(&f.title).into()));
        out.push(Block::Para(s(&f.description).into()));
        if !s(&f.evidence).is_empty() {
            out.push(Block::Labeled("Por quê".into(), s(&f.evidence).into()));
        }
        if !s(&f.existing_code).is_empty() {
            out.push(code("Atual", s(&f.existing_code)));
        }
        match (s(&f.improved_code).is_empty(), s(&f.category)) {
            (false, "desempenho") => out.push(code("Mais eficiente", s(&f.improved_code))),
            (false, "teste") => out.push(code("Corrigido", s(&f.improved_code))),
            (false, _) => out.push(code("Mais simples", s(&f.improved_code))),
            (true, "desempenho" | "teste") => {}
            (true, _) => out.push(Block::Labeled("Mais simples".into(), "remover essas linhas.".into())),
        }
    } else {
        out.push(Block::Head { label: effective_severity(f), note: format!(" · {}", kind_label(s(&f.kind))), loc });
        out.push(Block::Title(s(&f.title).into()));
        out.push(Block::Para(s(&f.description).into()));
        if !f.steps.is_empty() {
            out.push(Block::Steps { label: "Como reproduzir".into(), items: f.steps.iter().map(|t| t.trim().to_owned()).collect() });
        }
        if !s(&f.impact).is_empty() {
            out.push(Block::Labeled("Impacto".into(), s(&f.impact).into()));
        }
        if !s(&f.pattern_ref).is_empty() {
            out.push(Block::Labeled("Padrão do projeto".into(), s(&f.pattern_ref).into()));
        }
        if f.confidence.as_deref() == Some("plausible") {
            out.push(Block::Note("Plausível: depende de dados que a revisão não viu.".into()));
        }
        if f.in_diff == Some(false) {
            out.push(Block::Note("O ponto fica fora do diff do PR (quebra induzida pela mudança).".into()));
        }
    }

    let card = card_key.filter(|k| !k.trim().is_empty()).map(|k| format!(" · {}", k.trim())).unwrap_or_default();
    out.push(Block::Footer(format!("Revisão automática · F{}{card}", f.seq)));
    out
}

/// Texto do comentário do PR (Markdown, sem HTML).
pub fn comment_markdown(f: &FindingView, card_key: Option<&str>) -> String {
    Dialect::Markdown.render(&blocks(f, card_key))
}

/// Texto do comentário pronto para sair: segredo conhecido e trecho com cara de credencial viram
/// `***`, e nada que o agente escreveu notifica alguém ou aciona um bot.
pub fn outgoing_body(f: &FindingView, card_key: Option<&str>, secrets: &[String]) -> String {
    outgoing_text(&comment_markdown(f, card_key), secrets)
}

/// O mesmo, para um texto solto.
pub fn outgoing_text(text: &str, secrets: &[String]) -> String {
    let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
    super::outgoing::plain_markdown(&super::outgoing::mask_outgoing(text, &refs))
}

/// Bug que vale publicar: passou na validação e o Opus não o derrubou.
pub fn is_publishable_bug(f: &FindingView) -> bool {
    f.kind.as_deref() != Some("melhoria")
        && f.validation == "ok"
        && !matches!(s(&f.audit_decision), "falso_positivo" | "evidencia_insuficiente")
}

pub fn is_publishable_improvement(f: &FindingView) -> bool {
    f.kind.as_deref() == Some("melhoria") && f.validation == "ok"
}

#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct PublishResult {
    pub posted: Vec<Posted>,
    /// Já publicados antes (não repetidos).
    pub already: Vec<i64>,
    /// `seq` e o motivo.
    pub failed: Vec<(i64, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// Só os bugs.
    Bugs,
    /// Bugs e melhorias.
    All,
}

/// O que publicar e como.
#[derive(Debug, Clone, Copy)]
pub struct Opts<'a> {
    /// Só estes `seq`; sem ele, vale `what`.
    pub only: Option<&'a [i64]>,
    pub what: What,
    /// Pedir mudanças em vez de comentar (só GitHub, e só por pedido de uma pessoa).
    pub request_changes: bool,
}

impl Opts<'_> {
    /// Publicação sozinha (terminal, `review-open` e `serve`): nunca pede mudanças.
    pub fn auto(improvements: bool) -> Self {
        Opts { only: None, what: if improvements { What::All } else { What::Bugs }, request_changes: false }
    }
}

/// `seq → link` dos já publicados.
pub fn published(conn: &Connection, run_id: &str) -> AppResult<std::collections::BTreeMap<i64, Option<String>>> {
    let mut stmt = conn.prepare("SELECT finding_seq, remote_url FROM published_findings WHERE run_id = ?1")?;
    Ok(stmt.query_map([run_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?)
}

fn record(conn: &Connection, run_id: &str, p: &Posted) -> AppResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO published_findings (run_id, finding_seq, remote_id, remote_url) VALUES (?1, ?2, ?3, ?4)",
        params![run_id, p.seq, p.remote_id, p.url],
    )?;
    Ok(())
}

/// O PR de um review concluído: repositório, número e commit revisado.
pub fn target(conn: &Connection, run_id: &str) -> AppResult<(RepoRef, i64, String)> {
    conn.query_row(
        "SELECT r.provider, r.workspace, r.slug, p.bb_id, ifnull(rr.source_sha, '')
         FROM review_runs rr JOIN pull_requests p ON p.id = rr.pr_id JOIN repositories r ON r.id = p.repository_id
         WHERE rr.id = ?1 AND rr.status = 'completed'",
        [run_id],
        |r| Ok((RepoRef::from_row(&r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)?, r.get(3)?, r.get(4)?)),
    )
    .optional()?
    .ok_or_else(|| AppError::Invalid("review concluído de PR não encontrado (review de branch local não tem onde publicar)".into()))
}

/// Marca o que começou nesta rodada para sair no PR sozinho: se ela for cortada no meio (serve
/// reiniciado, evento novo de outro PR da task), a varredura publica.
pub fn mark_pending(conn: &Connection, pr_ids: &[i64], since: &str) -> AppResult<()> {
    for id in pr_ids {
        conn.execute(
            "UPDATE review_runs SET publish_state = 'pending' WHERE pr_id = ?1 AND started_at >= ?2 AND publish_state IS NULL",
            params![id, since],
        )?;
    }
    Ok(())
}

/// Quantas vezes a publicação de um review é tentada.
const MAX_TRIES: i64 = 5;

/// Guarda como foi a tentativa: a que falhou volta na próxima varredura.
pub fn note_attempt(conn: &Connection, run_id: &str, ok: bool) -> AppResult<()> {
    let sql = if ok {
        "UPDATE review_runs SET publish_state = 'done' WHERE id = ?1"
    } else {
        "UPDATE review_runs SET publish_tries = publish_tries + 1 WHERE id = ?1"
    };
    conn.execute(sql, [run_id])?;
    Ok(())
}

/// Reviews concluídos que faltam sair no PR, só enquanto o commit revisado é a ponta dele.
pub fn unpublished(conn: &Connection) -> AppResult<Vec<(String, String)>> {
    let rows: Vec<(String, RepoRef, i64)> = conn
        .prepare(
            "SELECT rr.id, r.provider, r.workspace, r.slug, p.bb_id
             FROM review_runs rr JOIN pull_requests p ON p.id = rr.pr_id JOIN repositories r ON r.id = p.repository_id
             WHERE rr.status = 'completed' AND rr.publish_state = 'pending' AND rr.publish_tries < ?1
               AND p.state = 'OPEN' AND p.source_sha != '' AND substr(rr.source_sha, 1, length(p.source_sha)) = p.source_sha
             ORDER BY rr.started_at",
        )?
        .query_map([MAX_TRIES], |r| Ok((r.get(0)?, RepoRef::from_row(&r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, repo, number) in rows {
        if crate::hosting::monitored(conn, &repo)?.is_some() {
            out.push((id, repo.label(number)));
        }
    }
    Ok(out)
}

/// Publica os achados do review no PR dele. O caminho é um só para o botão, o terminal e o
/// webhook, nos dois provedores.
pub async fn publish(db: &Mutex<Connection>, store: &dyn SecretStore, run_id: &str, opts: Opts<'_>) -> AppResult<PublishResult> {
    let lock = || db.lock().map_err(|_| AppError::Invalid("conexão com o banco indisponível".into()));
    let (view, (repo, number, sha), done) = {
        let conn = lock()?;
        let t = target(&conn, run_id)?;
        ensure_can_comment(&conn, t.0.kind)?;
        (crate::commands::run_view(&conn, run_id)?, t, published(&conn, run_id)?)
    };
    let provider = Provider::connect(repo.kind, db, store).await?;
    let mut secrets = super::outgoing::outgoing_secrets(store)?;
    secrets.extend(provider.token().map(str::to_owned));
    publish_with(db, &provider, run_id, &view.findings, view.card_key.as_deref(), &repo, number, &sha, &done, &secrets, opts).await
}

#[allow(clippy::too_many_arguments)]
async fn publish_with(
    db: &Mutex<Connection>,
    provider: &Provider,
    run_id: &str,
    findings: &[FindingView],
    card_key: Option<&str>,
    repo: &RepoRef,
    number: i64,
    sha: &str,
    done: &std::collections::BTreeMap<i64, Option<String>>,
    secrets: &[String],
    opts: Opts<'_>,
) -> AppResult<PublishResult> {
    let mut out = PublishResult::default();
    let mut items = Vec::new();
    for f in findings {
        let wanted = match opts.only {
            Some(list) => list.contains(&f.seq),
            None => is_publishable_bug(f) || (opts.what == What::All && is_publishable_improvement(f)),
        };
        if !wanted {
            continue;
        }
        if !(is_publishable_bug(f) || is_publishable_improvement(f)) {
            out.failed.push((f.seq, "achado rejeitado na validação ou descartado pelo Opus".into()));
            continue;
        }
        if done.contains_key(&f.seq) {
            out.already.push(f.seq);
            continue;
        }
        let anchor = (f.in_diff != Some(false)).then(|| f.file.clone().zip(f.line)).flatten();
        items.push(OutComment { seq: f.seq, body: outgoing_body(f, card_key, secrets), anchor });
    }
    if items.is_empty() {
        return Ok(out);
    }
    let save = |p: &Posted| {
        let conn = db.lock().map_err(|_| AppError::Invalid("conexão com o banco indisponível".into()))?;
        record(&conn, run_id, p)
    };
    for (seq, r) in provider.post_findings(repo, number, sha, run_id, &items, opts.request_changes, save).await? {
        match r {
            Ok(p) => out.posted.push(p),
            Err(why) => out.failed.push((seq, why)),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bug() -> FindingView {
        FindingView {
            seq: 3,
            project: Some("acme-back".into()),
            kind: Some("bug".into()),
            severity: Some("high".into()),
            severity_reason: None,
            impact: Some("Perde o pedido.".into()),
            file: Some("app/Foo.php".into()),
            line: Some(42),
            title: Some("Falta transação".into()),
            description: Some("O save roda fora da transação.".into()),
            steps: vec!["Abrir o pedido".into(), "Salvar".into()],
            pattern_ref: None,
            confidence: Some("confirmed".into()),
            markdown: None,
            validation: "ok".into(),
            reject_reason: None,
            in_diff: Some(true),
            audit_decision: None,
            audit_new_severity: None,
            audit_rationale: None,
            category: None,
            evidence: None,
            suggestion: None,
            end_line: None,
            existing_code: None,
            improved_code: None,
            score: None,
            score_why: None,
            importance: None,
            rc_decision: None,
            rc_duplicate_of: None,
            rc_body: None,
            rc_reason: None,
        }
    }

    #[test]
    fn bug_vira_markdown() {
        let md = comment_markdown(&bug(), Some("PROJ-9"));
        assert!(md.starts_with("**HIGH** · Bug · `app/Foo.php:42`\n\n**Falta transação**"), "{md}");
        assert!(md.contains("**Como reproduzir**\n\n1. Abrir o pedido\n2. Salvar"), "{md}");
        assert!(md.contains("**Impacto:** Perde o pedido."), "{md}");
        assert!(md.ends_with("---\n*Revisão automática · F3 · PROJ-9*"), "{md}");
        assert!(!md.contains('<'), "sem HTML");
    }

    #[test]
    fn achado_publicado_sem_segredo() {
        let mut f = bug();
        f.description = Some("O .env tem BITBUCKET_TOKEN=tok-secreto-123456.".into());
        let body = outgoing_body(&f, None, &["tok-secreto-123456".to_owned()]);
        assert!(body.contains("BITBUCKET_TOKEN=***.") && !body.contains("tok-secreto"), "{body}");
        f.description = Some("chave: AKIAIOSFODNN7EXAMPLE".into());
        let body = outgoing_body(&f, None, &[]);
        assert!(body.contains("chave: AKIA***") && body.contains("Falta transação"), "o achado sai, sem a chave: {body}");
    }

    #[test]
    fn requisito_nao_e_rotulado_como_bug() {
        let mut f = bug();
        f.kind = Some("requisito".into());
        let md = comment_markdown(&f, None);
        assert!(md.starts_with("**HIGH** · Requisito · `app/Foo.php:42`"), "{md}");
    }

    #[test]
    fn severidade_ajustada_pelo_opus_vale() {
        let mut f = bug();
        f.audit_decision = Some("severidade_ajustada".into());
        f.audit_new_severity = Some("medium".into());
        assert_eq!(effective_severity(&f), "MEDIUM");
    }

    #[test]
    fn falso_positivo_e_rejeitado_nao_sao_publicados() {
        let mut f = bug();
        assert!(is_publishable_bug(&f));
        f.audit_decision = Some("falso_positivo".into());
        assert!(!is_publishable_bug(&f));
        let mut g = bug();
        g.validation = "rejected".into();
        assert!(!is_publishable_bug(&g));
    }

    #[test]
    fn melhoria_traz_codigo_com_linguagem() {
        let mut f = bug();
        f.kind = Some("melhoria".into());
        f.category = Some("desempenho".into());
        f.score = Some(6);
        f.existing_code = Some("foreach ($a as $x) { q($x); }".into());
        f.improved_code = Some("q($a);".into());
        f.evidence = Some("Consulta repetida no laço.".into());
        let md = comment_markdown(&f, None);
        assert!(md.starts_with("**Desempenho** · nota 6/10 · `app/Foo.php:42`"), "{md}");
        assert!(md.contains("**Atual**\n\n```php\nforeach"), "{md}");
        assert!(md.contains("**Mais eficiente**\n\n```php\nq($a);\n```"), "{md}");
        assert!(md.ends_with("*Revisão automática · F3*"), "{md}");
    }

    #[test]
    fn trecho_com_bloco_usa_quatro_crases() {
        let b = Block::Code { label: "Atual".into(), file: "a.md".into(), code: "```x```".into() };
        assert!(Dialect::Markdown.render(&[b]).contains("\n````"));
    }

    #[test]
    fn mesmo_achado_em_wiki_markup_do_jira() {
        let md = Dialect::JiraWiki.render(&blocks(&bug(), Some("PROJ-9")));
        assert!(md.starts_with("*HIGH* · Bug · {{app/Foo.php:42}}\n\n*Falta transação*"), "{md}");
        assert!(md.contains("*Como reproduzir*\n\n# Abrir o pedido\n# Salvar"), "{md}");
        assert!(md.contains("*Impacto:* Perde o pedido."), "{md}");
        assert!(md.ends_with("----\n_Revisão automática · F3 · PROJ-9_"), "{md}");
        let mut f = bug();
        f.kind = Some("melhoria".into());
        f.existing_code = Some("a();".into());
        assert!(Dialect::JiraWiki.render(&blocks(&f, None)).contains("{code:php}\na();\n{code}"));
    }

    fn seed(provider: &str) -> Mutex<Connection> {
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute("INSERT INTO repositories (id, provider, workspace, slug) VALUES (1, ?1, 'acme', 'app')", [provider]).unwrap();
        conn.execute_batch(
            "INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, reviewers_json, participants_json,
               source_branch, dest_branch, source_sha, dest_sha, state, created_on, updated_on, category)
             VALUES (1, 1, 7, 't', 'u', 'a', '[]', '[]', 'PROJ-1', 'main', 'abc', 'd', 'OPEN', 'x', 'x', 'review_requested');
             INSERT INTO review_runs (id, pr_id, source_sha, status, run_dir) VALUES ('r1', 1, 'abc', 'completed', '/r');
             INSERT INTO review_runs (id, repo_slug, branch, source_sha, status, run_dir) VALUES ('rl', 'app', 'x', 'abc', 'completed', '/r');",
        )
        .unwrap();
        Mutex::new(conn)
    }

    #[test]
    fn alvo_da_publicacao_nos_dois_provedores() {
        for (p, label) in [("bitbucket", "app#7"), ("github", "acme/app#7")] {
            let db = seed(p);
            let conn = db.lock().unwrap();
            let (rr, n, sha) = target(&conn, "r1").unwrap();
            assert_eq!((rr.label(n).as_str(), sha.as_str()), (label, "abc"));
            assert!(target(&conn, "rl").unwrap_err().to_string().contains("branch local"));
        }
    }

    #[tokio::test]
    async fn publica_registra_e_nao_repete() {
        use crate::bitbucket::client::{Client, testserver::{ok, start}};
        use crate::hosting::BitbucketSession;
        let srv = start(vec![ok(r#"{"id": 77}"#)]);
        let client = Client::with_base(&srv.base, "eu@empresa.com", "tok-secreto-123456").unwrap();
        let provider = Provider::Bitbucket(BitbucketSession { client, workspace: "acme".into() });
        let db = seed("bitbucket");
        let mut rejected = bug();
        rejected.seq = 4;
        rejected.validation = "rejected".into();
        let mut better = bug();
        better.seq = 5;
        better.kind = Some("melhoria".into());
        let findings = [bug(), rejected, better];
        let repo = RepoRef::new("bitbucket", "acme", "app").unwrap();
        for round in 0..2 {
            let done = published(&db.lock().unwrap(), "r1").unwrap();
            let r = publish_with(&db, &provider, "r1", &findings, None, &repo, 7, "abc", &done, &[], Opts::auto(false)).await.unwrap();
            if round == 0 {
                assert_eq!(r.posted.iter().map(|p| p.seq).collect::<Vec<_>>(), vec![3], "nem o rejeitado nem a melhoria");
            } else {
                assert_eq!((r.posted.len(), r.already), (0, vec![3]));
            }
        }
        assert_eq!(srv.requests.lock().unwrap().len(), 1);
    }
}
