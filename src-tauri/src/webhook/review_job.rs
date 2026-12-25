//! Job do webhook para PR criado ou atualizado.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

use super::event::{ClosedEvent, PrEvent};
use super::receiver::Log;
use super::scheduler::Scheduler;
use crate::hosting::{Provider, RepoRef, Scope};
use crate::{cleanup, commands};
use crate::db;
use crate::error::{AppError, AppResult};
use crate::review::publish::{self, Opts};
use crate::review::{self, budget, card_key, related, task, Host};

/// Configuração do receptor que vem de `settings`.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Publica o resultado e responde comentários sozinho. O `serve` sempre; o app, só se marcado.
    pub publish: bool,
    /// PRs que o sync da rodada traz: todos no `serve`; no app, os do `sync.scope` (`None`).
    pub scope: Option<Scope>,
    pub post_improvements: bool,
    pub max_parallel: usize,
}

const DEFAULT_MAX_PARALLEL: usize = 5;
/// Teto do `max_parallel`: valor enorme não chega ao `Semaphore::new`.
pub const MAX_PARALLEL_LIMIT: usize = 32;

impl Config {
    /// `webhook.post_improvements` (padrão `true`; tipo errado cai no padrão) e
    /// `webhook.max_parallel` (padrão 5; fora de 1 a 32, ou de tipo errado, é erro).
    pub fn load(conn: &Connection) -> AppResult<Config> {
        let post_improvements = db::get_setting(conn, "webhook.post_improvements")?
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let max_parallel = match db::get_setting(conn, "webhook.max_parallel")? {
            None => DEFAULT_MAX_PARALLEL,
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=MAX_PARALLEL_LIMIT).contains(n))
                .ok_or_else(|| {
                    AppError::Invalid(format!("webhook.max_parallel inválido nas configurações: {v} (de 1 a {MAX_PARALLEL_LIMIT})"))
                })?,
        };
        Ok(Config { publish: true, scope: Some(Scope::All), post_improvements, max_parallel })
    }
}

/// O evento pede review? Rascunho e PR fora de `OPEN`, nunca. `created` e `updated` só quando o
/// commit de origem difere do último review concluído ou em andamento (o Bitbucket também dispara
/// `updated` por título, descrição e reviewers, e reenvia o `created` num replay). O evento traz o
/// SHA curto e o banco o completo, então basta um ser prefixo do outro.
pub fn should_review(ev: &PrEvent, last_reviewed_sha: Option<&str>) -> bool {
    if ev.draft || !ev.open {
        return false;
    }
    match last_reviewed_sha {
        Some(last) => !same_commit(last, &ev.source_sha),
        None => true,
    }
}

fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim().to_ascii_lowercase(), b.trim().to_ascii_lowercase());
    !a.is_empty() && !b.is_empty() && (a.starts_with(&b) || b.starts_with(&a))
}

/// Chave da task no agendador: a chave do card (da branch, senão do título), senão a branch.
pub fn task_key(ev: &PrEvent) -> String {
    card_key(&ev.branch, &ev.title).unwrap_or_else(|| ev.branch.clone())
}

/// Execução da task que o job espera e publica.
#[derive(Debug, Clone, PartialEq)]
struct TaskRun {
    id: String,
    /// `acme-back#12` ou `crawler:PROJ-7`.
    label: String,
    status: String,
    /// Review de PR (a branch local não tem onde publicar).
    has_pr: bool,
}

/// Id do PR no banco a partir do repositório e do número no provedor.
fn find_pr(conn: &Connection, repo: &RepoRef, bb_id: i64) -> AppResult<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT p.id FROM pull_requests p JOIN repositories r ON r.id = p.repository_id
             WHERE r.provider = ?1 AND r.workspace = ?2 AND r.slug = ?3 AND p.bb_id = ?4 ORDER BY p.updated_on DESC LIMIT 1",
            params![repo.kind.as_str(), repo.owner, repo.slug, bb_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Id do PR aberto (`OPEN`) no banco: depois do sync, PR mesclado ou recusado não é revisado.
fn find_open_pr(conn: &Connection, repo: &RepoRef, bb_id: i64) -> AppResult<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT p.id FROM pull_requests p JOIN repositories r ON r.id = p.repository_id
             WHERE r.provider = ?1 AND r.workspace = ?2 AND r.slug = ?3 AND p.bb_id = ?4 AND p.state = 'OPEN' ORDER BY p.updated_on DESC LIMIT 1",
            params![repo.kind.as_str(), repo.owner, repo.slug, bb_id],
            |r| r.get(0),
        )
        .optional()?)
}

fn external(conn: &Connection, pr_id: i64) -> AppResult<bool> {
    Ok(conn.query_row("SELECT external FROM pull_requests WHERE id = ?1", [pr_id], |r| r.get(0))?)
}

/// PR mesclado ou recusado: no `serve`, cancela o review em andamento; depois apaga os arquivos.
/// No app, o review pode ser o que a pessoa pediu: ele termina, e a varredura limpa depois.
pub async fn closed(host: Host, log: Log, ev: ClosedEvent) {
    let label = ev.repo.label(ev.pr);
    let state = host.state();
    let lock = || state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()));
    let found = lock().and_then(|c| {
        let Some(id) = find_pr(&c, &ev.repo, ev.pr)? else { return Ok(None) };
        Ok(Some((id, running_runs(&c, &[id])?)))
    });
    let (pr_id, running) = match found {
        Ok(Some(v)) => v,
        Ok(None) => return,
        Err(e) => return eprintln!("[{label}] não consegui ler o banco: {e}"),
    };
    // o evento pode ser um reenvio antigo de um PR reaberto: só apaga com a confirmação do provedor
    let now = match Provider::connect(ev.repo.kind, &state.db, state.secrets.as_ref()).await {
        Ok(p) => p.pr_state(&ev.repo, ev.pr).await,
        Err(e) => Err(e),
    };
    let now = match now {
        Ok(s) if s.closed().is_some() => s,
        Ok(_) => return eprintln!("[{label}] o PR está aberto no provedor; nada apagado"),
        Err(e) => return eprintln!("[{label}] não confirmei que o PR fechou, a varredura limpa depois: {e}"),
    };
    if host.is_cli() && !running.is_empty() {
        for id in &running {
            let _ = review::cancel(state, id);
        }
        let deadline = tokio::time::Instant::now() + CANCEL_WAIT;
        while lock().and_then(|c| any_running(&c, &running)).unwrap_or(false) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(CANCEL_POLL).await;
        }
    }
    if cleanup::pr_closed(&host, pr_id, now).await {
        log.add(format!("{label}: PR fechado, arquivos apagados"));
    }
}

/// Depois do sync: motivo para pular a rodada, se o commit do evento não é mais a ponta do PR
/// no banco (evento atrasado ou repetido) ou se já tem review concluído ou rodando.
fn after_sync_skip(conn: &Connection, pr_id: i64, ev_sha: &str) -> AppResult<Option<&'static str>> {
    let tip: Option<String> =
        conn.query_row("SELECT source_sha FROM pull_requests WHERE id = ?1", [pr_id], |r| r.get(0)).optional()?;
    if !tip.is_some_and(|t| same_commit(&t, ev_sha)) {
        return Ok(Some("o commit do evento não é mais a ponta do PR (evento atrasado ou repetido)"));
    }
    let mut stmt = conn.prepare("SELECT ifnull(source_sha, '') FROM review_runs WHERE pr_id = ?1 AND status IN ('completed', 'running')")?;
    let shas: Vec<String> = stmt.query_map([pr_id], |r| r.get(0))?.collect::<Result<_, _>>()?;
    if shas.iter().any(|s| same_commit(s, ev_sha)) {
        return Ok(Some("o commit do evento já foi revisado ou está em revisão"));
    }
    Ok(None)
}

/// Resultado da triagem do evento, antes do agendador.
#[derive(Debug, PartialEq)]
enum Admission {
    /// Entrou: a geração da task depois do `touch`.
    Go(u64),
    /// Ficou de fora (sem `touch`), com o motivo.
    Skip(&'static str),
}

/// Triagem barata, antes do agendador: rascunho, PR fora de `OPEN` e `updated` no commit do
/// último review (concluído ou rodando) ficam de fora sem `touch`. Assim uma edição de título
/// ou de reviewers no meio de uma rodada não sobe a geração nem corta a publicação dela.
fn admit(conn: &Connection, sched: &Scheduler, ev: &PrEvent, key: &str) -> AppResult<Admission> {
    if ev.draft {
        return Ok(Admission::Skip("PR em rascunho"));
    }
    if !ev.open {
        return Ok(Admission::Skip("PR fora de OPEN"));
    }
    let last = match find_pr(conn, &ev.repo, ev.pr)? {
        // já conhecido como de fora: nem mexe na rodada da task em andamento
        Some(id) if external(conn, id)? => return Ok(Admission::Skip("autor de fora do repositório; revise com um clique")),
        Some(id) => last_reviewed_sha(conn, id)?,
        None => None,
    };
    if !should_review(ev, last.as_deref()) {
        return Ok(Admission::Skip("o commit de origem já foi revisado ou está em revisão"));
    }
    Ok(Admission::Go(sched.touch(key)))
}

/// Commit de origem do último review do PR concluído ou em andamento (falho e cancelado não
/// contam).
fn last_reviewed_sha(conn: &Connection, pr_id: i64) -> AppResult<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT source_sha FROM review_runs WHERE pr_id = ?1 AND status IN ('completed', 'running')
             ORDER BY started_at DESC LIMIT 1",
            [pr_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// A rodada mexe neste PR irmão? Rascunho e PR de fora só são revisados por clique, e o review que
/// a pessoa pediu não pode ser cancelado nem publicado por aqui.
fn automatic(conn: &Connection, pr_id: i64) -> AppResult<bool> {
    Ok(conn.query_row("SELECT draft = 0 AND external = 0 FROM pull_requests WHERE id = ?1", [pr_id], |r| r.get(0))?)
}

/// Reviews em andamento dos PRs dados.
fn running_runs(conn: &Connection, pr_ids: &[i64]) -> AppResult<Vec<String>> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare("SELECT id FROM review_runs WHERE pr_id = ?1 AND status = 'running' ORDER BY started_at")?;
    for id in pr_ids {
        let rows: Vec<String> = stmt.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?;
        out.extend(rows);
    }
    Ok(out)
}

/// Alguma das execuções ainda está `running`?
fn any_running(conn: &Connection, ids: &[String]) -> AppResult<bool> {
    let mut stmt = conn.prepare("SELECT 1 FROM review_runs WHERE id = ?1 AND status = 'running'")?;
    for id in ids {
        if stmt.query_row([id], |_| Ok(())).optional()?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Repo e branch de um review de branch local que `task::start` iniciou: o rótulo é
/// `<clone>:<branch>`, às vezes seguido de ` (mesmos commits, mas ...)`. Nome de branch do git
/// não tem `:` nem espaço. Rótulo de PR (`acme-back#12`) não casa.
fn local_started(label: &str) -> Option<(String, String)> {
    let token = label.split_whitespace().next()?;
    let (slug, branch) = token.split_once(':')?;
    (!slug.is_empty() && !branch.is_empty() && !slug.contains('#')).then(|| (slug.to_owned(), branch.to_owned()))
}

/// Execuções da task iniciadas em `since` ou depois: as dos PRs `pr_ids` e as das branches
/// locais `locals` (`(repo, branch)`, sem PR). Em ordem de início.
fn task_runs(conn: &Connection, pr_ids: &[i64], locals: &[(String, String)], since: &str) -> AppResult<Vec<TaskRun>> {
    let mut out: Vec<(String, TaskRun)> = Vec::new();
    let mut by_pr = conn.prepare(
        "SELECT rr.id, r.slug, rr.status, rr.started_at, r.provider, r.workspace, p.bb_id
         FROM review_runs rr JOIN pull_requests p ON p.id = rr.pr_id JOIN repositories r ON r.id = p.repository_id
         WHERE rr.pr_id = ?1 AND rr.started_at >= ?2",
    )?;
    for id in pr_ids {
        let rows: Vec<(String, TaskRun)> = by_pr
            .query_map(params![id, since], |r| {
                let repo = RepoRef::from_row(&r.get::<_, String>(4)?, r.get(5)?, r.get(1)?)?;
                Ok((r.get(3)?, TaskRun { id: r.get(0)?, label: repo.label(r.get(6)?), status: r.get(2)?, has_pr: true }))
            })?
            .collect::<Result<_, _>>()?;
        out.extend(rows);
    }
    let mut by_branch = conn.prepare(
        "SELECT id, repo_slug || ':' || branch, status, started_at FROM review_runs
         WHERE pr_id IS NULL AND repo_slug = ?1 AND branch = ?2 AND started_at >= ?3",
    )?;
    for (slug, branch) in locals {
        let rows: Vec<(String, TaskRun)> = by_branch
            .query_map(params![slug, branch, since], |r| {
                Ok((r.get(3)?, TaskRun { id: r.get(0)?, label: r.get(1)?, status: r.get(2)?, has_pr: false }))
            })?
            .collect::<Result<_, _>>()?;
        out.extend(rows);
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
    out.dedup_by(|a, b| a.1.id == b.1.id);
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

/// Agora, no formato do `started_at` do banco.
fn db_now(conn: &Connection) -> AppResult<String> {
    Ok(conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| r.get(0))?)
}

/// Intervalo entre as consultas enquanto espera.
const POLL: Duration = Duration::from_secs(5);
/// Quanto espera os reviews cancelados saírem de `running`.
const CANCEL_WAIT: Duration = Duration::from_secs(30);
/// Intervalo entre as consultas enquanto espera o cancelamento.
const CANCEL_POLL: Duration = Duration::from_millis(500);

/// Rodada do webhook para um PR criado ou atualizado: faz a triagem (`admit`, antes de tocar o
/// agendador, como manda o desenho da spec), espera a janela de silêncio da task, atualiza os PRs
/// (um sync por vez no `serve`, `sync_lock`), confere de novo o commit do evento contra o banco,
/// cancela os reviews em andamento da task, revisa a task inteira (`review::task::start`) e, se
/// nenhum evento novo da task chegou nesse meio-tempo, publica no PR o resultado de cada review
/// concluído. Cada etapa escreve uma linha no stderr.
///
/// O sync vem antes do cancelamento: um evento atrasado ou repetido que passou da triagem para
/// na conferência depois do sync, sem cancelar o review do commit atual.
///
/// `synced`: a varredura acabou de atualizar a lista, e a rodada não repete o sync.
pub async fn run(
    host: Host,
    log: Log,
    sched: Scheduler,
    ev: PrEvent,
    cfg: Arc<Config>,
    sync_lock: Arc<tokio::sync::Mutex<()>>,
    synced: bool,
) {
    let label = ev.repo.label(ev.pr);
    let key = task_key(&ev);
    let state = host.state();
    let lock = || state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()));
    let admitted = lock().and_then(|c| admit(&c, &sched, &ev, &key));
    let generation = match admitted {
        Ok(Admission::Go(g)) => g,
        Ok(Admission::Skip(why)) => {
            eprintln!("[{label}] sem review: {why}");
            return;
        }
        Err(e) => {
            eprintln!("[{label}] não consegui ler o banco: {e}");
            return;
        }
    };
    if !sched.settled(&key, generation).await {
        eprintln!("[{label}] outro evento da task {key} chegou na janela; este fica para ele");
        return;
    }
    let card = card_key(&ev.branch, &ev.title);

    // um sync por vez: duas rodadas com `git fetch --prune` no mesmo clone brigam pela trava das refs
    if !synced {
        let _one = sync_lock.lock().await;
        match commands::sync_all_with(&state.db, state.secrets.as_ref(), cfg.scope).await {
            Ok(r) => {
                r.report(&format!("[{label}] "));
                if r.all_failed() {
                    return;
                }
            }
            Err(e) => {
                eprintln!("[{label}] o sync falhou: {e}");
                return;
            }
        }
    }
    // PRs da task (só abertos), conferência do commit e reviews em andamento
    let checked = (|| -> AppResult<Result<(Vec<i64>, Vec<String>), &'static str>> {
        let conn = lock()?;
        let Some(pr_id) = find_open_pr(&conn, &ev.repo, ev.pr)? else {
            return Ok(Err(
                "o PR não está na lista depois do sync (fechado, mesclado ou, com a lista só da sua conta, de outra pessoa)"
            ));
        };
        if external(&conn, pr_id)? {
            log.add(format!("{label}: autor de fora do repositório; revise com um clique"));
            return Ok(Err("PR de quem não é membro"));
        }
        if let Some(why) = after_sync_skip(&conn, pr_id, &ev.source_sha)? {
            return Ok(Err(why));
        }
        let mut ids = vec![pr_id];
        for p in related::task_prs(&conn, &ev.repo.slug, &ev.branch, card.as_deref())? {
            if automatic(&conn, p.id)? {
                ids.push(p.id);
            }
        }
        let running = running_runs(&conn, &ids)?;
        Ok(Ok((ids, running)))
    })();
    let (pr_ids, running) = match checked {
        Ok(Ok(v)) => v,
        Ok(Err(why)) => {
            eprintln!("[{label}] sem review depois do sync: {why}");
            return;
        }
        Err(e) => {
            eprintln!("[{label}] não consegui ler o banco: {e}");
            return;
        }
    };

    if !sched.is_current(&key, generation) {
        eprintln!("[{label}] evento novo da task {key}; esta rodada para antes de cancelar");
        return;
    }
    if !running.is_empty() {
        eprintln!("[{label}] cancelando {} review(s) em andamento da task: {}", running.len(), running.join(", "));
        for id in &running {
            if let Err(e) = review::cancel(state, id) {
                eprintln!("[{label}] não cancelou {id}: {e}");
            }
        }
        let deadline = tokio::time::Instant::now() + CANCEL_WAIT;
        loop {
            match lock().and_then(|c| any_running(&c, &running)) {
                Ok(false) => break,
                Ok(true) if tokio::time::Instant::now() < deadline => tokio::time::sleep(CANCEL_POLL).await,
                Ok(true) => {
                    eprintln!("[{label}] os reviews cancelados não saíram de 'running' em {} s; desisto", CANCEL_WAIT.as_secs());
                    return;
                }
                Err(e) => {
                    eprintln!("[{label}] não consegui ler o banco: {e}");
                    return;
                }
            }
        }
    }

    // conferir o teto e começar é um passo só: rodadas juntas não passam do teto
    let start_lock = sync_lock.lock().await;
    match lock().and_then(|c| budget::blocked(&c, &ev.repo)) {
        Ok(None) => {}
        Ok(Some(why)) => {
            eprintln!("[{label}] sem review: {why}");
            log.once(why);
            return;
        }
        Err(e) => {
            eprintln!("[{label}] não consegui ler o banco: {e}");
            return;
        }
    }
    // o que começar daqui em diante é desta rodada
    let since = match lock().and_then(|c| db_now(&c)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[{label}] não consegui ler o banco: {e}");
            return;
        }
    };
    if !sched.is_current(&key, generation) {
        eprintln!("[{label}] evento novo da task {key}; esta rodada para antes do review");
        return;
    }
    let started = task::start(host.clone(), pr_ids[0]).await;
    if cfg.publish
        && let Err(e) = lock().and_then(|c| publish::mark_pending(&c, &pr_ids, &since))
    {
        eprintln!("[{label}] não marquei a publicação, que se perde se o receptor reiniciar: {e}");
    }
    let started = match started {
        Ok(t) => t,
        Err(e) => {
            // `task::start` pode ter começado o review deste PR e falhado nos outros repos: esse
            // review roda até o fim, e a varredura publica
            eprintln!("[{label}] a rodada da task {key} parou com erro: {e}");
            return;
        }
    };
    drop(start_lock);
    eprintln!("[{label}] review {} iniciado", started.run_id);
    for s in &started.started {
        eprintln!("[{label}] também revisando {s}");
    }
    for s in &started.skipped {
        eprintln!("[{label}] fora desta rodada: {s}");
    }
    let locals: Vec<(String, String)> = started.started.iter().filter_map(|s| local_started(s)).collect();

    // espera todos os reviews da task terminarem
    let runs = loop {
        if !sched.is_current(&key, generation) {
            eprintln!("[{label}] evento novo da task {key}; esta rodada não publica");
            return;
        }
        match lock().and_then(|c| task_runs(&c, &pr_ids, &locals, &since)) {
            Ok(runs) if runs.iter().any(|r| r.status == "running") => tokio::time::sleep(POLL).await,
            Ok(runs) => break runs,
            Err(e) => {
                eprintln!("[{label}] não consegui ler o banco: {e}");
                return;
            }
        }
    };

    for r in &runs {
        if r.status != "completed" {
            eprintln!("[{label}] {} ({}) terminou como {}; nada publicado", r.label, r.id, r.status);
            continue;
        }
        if !r.has_pr {
            eprintln!("[{label}] {} ({}) concluído; branch local, sem PR para publicar", r.label, r.id);
            continue;
        }
        if !sched.is_current(&key, generation) {
            eprintln!("[{label}] evento novo da task {key}; esta rodada para de publicar");
            return;
        }
        if !cfg.publish {
            eprintln!("[{label}] {} ({}) concluído; publique pela tela do app", r.label, r.id);
            continue;
        }
        publish_run(&host, &cfg, &r.label, &r.id).await;
    }
    eprintln!("[{label}] rodada da task {key} concluída");
}

/// Só repete o que o provedor recusou de forma clara (HTTP 4xx). Numa queda de rede ou 5xx o
/// comentário pode ter sido gravado, e repetir o duplicaria.
fn may_retry(failed: &[(i64, String)]) -> bool {
    !failed.is_empty() && failed.iter().all(|(_, why)| why.contains("HTTP 4"))
}

/// Publica no PR um review concluído e guarda como foi. Uma publicação por vez, como a do botão: duas
/// juntas leriam a mesma lista de já publicados e repetiriam os comentários.
pub async fn publish_run(host: &Host, cfg: &Config, label: &str, run_id: &str) {
    let state = host.state();
    let _one = state.publish_lock.lock().await;
    let sent = publish::publish(&state.db, state.secrets.as_ref(), run_id, Opts::auto(cfg.post_improvements)).await;
    match &sent {
        Ok(p) => {
            for (seq, why) in &p.failed {
                eprintln!("[{label}] F{seq} não publicado: {why}");
            }
            let (posted, already, failed) = (p.posted.len(), p.already.len(), p.failed.len());
            eprintln!("[{label}] {run_id}: {posted} publicado(s), {already} já estava(m) publicado(s), {failed} falha(s)");
        }
        Err(e) => eprintln!("[{label}] {run_id} não publicou: {e}; a varredura tenta de novo"),
    }
    let noted = state
        .db
        .lock()
        .map_err(|_| AppError::Invalid("banco indisponível".into()))
        .and_then(|c| publish::note_attempt(&c, run_id, sent.as_ref().is_ok_and(|p| !may_retry(&p.failed))));
    if let Err(e) = noted {
        eprintln!("[{label}] não guardei o resultado da publicação de {run_id}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bb(slug: &str) -> RepoRef {
        RepoRef::new("bitbucket", "ws", slug).unwrap()
    }

    fn ev(created: bool) -> PrEvent {
        PrEvent {
            repo: bb("acme-back"),
            pr: 12,
            title: "Ajuste no cadastro".into(),
            branch: "PROJ-7-cadastro".into(),
            source_sha: "abc123def456".into(),
            draft: false,
            open: true,
            created,
        }
    }

    #[test]
    fn so_repete_recusa_clara() {
        let f = |why: &str| (1, why.to_owned());
        assert!(!may_retry(&[]));
        assert!(may_retry(&[f("Bitbucket: HTTP 429 em /x")]));
        assert!(!may_retry(&[f("HTTP 403"), f("HTTP 502")]), "a 502 pode ter gravado");
    }

    #[test]
    fn rascunho_nao_revisa() {
        let e = PrEvent { draft: true, ..ev(true) };
        assert!(!should_review(&e, None));
        let e = PrEvent { draft: true, ..ev(false) };
        assert!(!should_review(&e, Some("000000")));
    }

    #[test]
    fn pr_fechado_nao_revisa() {
        let e = PrEvent { open: false, ..ev(true) };
        assert!(!should_review(&e, None));
        let e = PrEvent { open: false, ..ev(false) };
        assert!(!should_review(&e, Some("000000")));
    }

    #[test]
    fn updated_com_mesmo_commit_nao_revisa() {
        // o banco guarda o SHA completo; o evento traz o curto
        assert!(!should_review(&ev(false), Some("abc123def456789012345678901234567890abcd")));
        assert!(!should_review(&ev(false), Some("abc123def456")));
        // e o contrário também casa
        let e = PrEvent { source_sha: "abc123def456789012345678901234567890abcd".into(), ..ev(false) };
        assert!(!should_review(&e, Some("abc123def456")));
    }

    #[test]
    fn updated_com_commit_novo_revisa() {
        assert!(should_review(&ev(false), Some("fff999")));
        assert!(should_review(&ev(false), None), "sem review concluído, revisa");
        assert!(should_review(&ev(false), Some("")), "SHA vazio no banco não conta como o mesmo commit");
    }

    #[test]
    fn created_no_commit_ja_revisado_nao_revisa() {
        assert!(should_review(&ev(true), None));
        assert!(should_review(&ev(true), Some("fff999")));
        // reenvio do created (replay) com o review do commit já feito ou rodando
        assert!(!should_review(&ev(true), Some("abc123def456")));
    }

    #[test]
    fn chave_da_task_usa_o_card_e_cai_na_branch() {
        assert_eq!(task_key(&ev(true)), "PROJ-7");
        let e = PrEvent { branch: "ajuste-cadastro".into(), title: "PROJ-9 cadastro".into(), ..ev(true) };
        assert_eq!(task_key(&e), "PROJ-9", "sem chave na branch, vale a do título");
        let e = PrEvent { branch: "ajuste-cadastro".into(), title: "cadastro".into(), ..ev(true) };
        assert_eq!(task_key(&e), "ajuste-cadastro");
    }

    #[test]
    fn config_padrao_e_overrides() {
        let conn = crate::db::open_in_memory().unwrap();
        assert_eq!(Config::load(&conn).unwrap(), Config { publish: true, scope: Some(Scope::All), post_improvements: true, max_parallel: 5 });
        crate::db::set_setting(&conn, "webhook.post_improvements", &json!(false)).unwrap();
        crate::db::set_setting(&conn, "webhook.max_parallel", &json!(2)).unwrap();
        assert_eq!(Config::load(&conn).unwrap(), Config { publish: true, scope: Some(Scope::All), post_improvements: false, max_parallel: 2 });
        // post_improvements de tipo errado cai no padrão
        crate::db::set_setting(&conn, "webhook.post_improvements", &json!("sim")).unwrap();
        assert_eq!(Config::load(&conn).unwrap(), Config { publish: true, scope: Some(Scope::All), post_improvements: true, max_parallel: 2 });
        crate::db::set_setting(&conn, "webhook.max_parallel", &json!(32)).unwrap();
        assert_eq!(Config::load(&conn).unwrap().max_parallel, 32);
        // teto fora de 1..=32 ou de tipo errado é erro, não o padrão (um valor enorme chegaria ao semáforo)
        for bad in [json!(0), json!(33), json!(1_000_000_000_000u64), json!("5"), json!(-1)] {
            crate::db::set_setting(&conn, "webhook.max_parallel", &bad).unwrap();
            let e = Config::load(&conn).unwrap_err().to_string();
            assert!(e.contains("webhook.max_parallel"), "{bad}: {e}");
        }
    }

    #[test]
    fn irmao_em_rascunho_ou_de_fora_fica_com_a_pessoa() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        assert!(automatic(&conn, 2).unwrap());
        conn.execute("UPDATE pull_requests SET draft = 1 WHERE id = 2", []).unwrap();
        assert!(!automatic(&conn, 2).unwrap());
        conn.execute("UPDATE pull_requests SET draft = 0, external = 1 WHERE id = 2", []).unwrap();
        assert!(!automatic(&conn, 2).unwrap());
    }

    /// O servidor roda o job com `tokio::spawn`: o futuro precisa ser `Send`. Só compila.
    #[allow(dead_code)]
    fn o_job_e_send(host: Host, sched: Scheduler, ev: PrEvent, cfg: Arc<Config>, sync: Arc<tokio::sync::Mutex<()>>) {
        fn is_send<T: Send>(_: &T) {}
        is_send(&run(host, Log::default(), sched, ev, cfg, sync, false));
    }

    fn seed(conn: &Connection) {
        conn.execute("INSERT INTO repositories (id, workspace, slug) VALUES (1, 'ws', 'acme-back'), (2, 'ws', 'acme-front')", [])
            .unwrap();
        let pr = |id: i64, repo: i64, bb: i64| {
            conn.execute(
                "INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, source_branch, dest_branch,
                    source_sha, dest_sha, state, created_on, updated_on, category)
                 VALUES (?1, ?2, ?3, 't', 'u', '{a}', 'PROJ-7', 'dev', 'sss', 'ddd', 'OPEN', '2026-12-01', '2026-12-01', 'review_requested')",
                rusqlite::params![id, repo, bb],
            )
            .unwrap();
        };
        pr(1, 1, 12);
        pr(2, 2, 30);
        pr(3, 1, 13);
        let run = |id: &str, pr: Option<i64>, slug: Option<&str>, branch: Option<&str>, st: &str, src: &str, at: &str| {
            conn.execute(
                "INSERT INTO review_runs (id, pr_id, repo_slug, branch, source_sha, status, run_dir, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, '/tmp', ?7)",
                rusqlite::params![id, pr, slug, branch, src, st, at],
            )
            .unwrap();
        };
        run("old-done", Some(1), None, None, "completed", "aaa111", "2026-12-15T10:00:00.000Z");
        run("old-fail", Some(1), None, None, "failed", "bbb222", "2026-12-15T10:05:00.000Z");
        run("old-run", Some(2), None, None, "running", "ccc333", "2026-12-15T10:06:00.000Z");
        run("other-pr", Some(3), None, None, "running", "ddd444", "2026-12-15T11:00:00.000Z");
        run("new-back", Some(1), None, None, "completed", "eee555", "2026-12-15T11:00:00.000Z");
        run("new-front", Some(2), None, None, "running", "fff666", "2026-12-15T11:00:01.000Z");
        run("new-local", None, Some("crawler"), Some("PROJ-7"), "completed", "ggg777", "2026-12-15T11:00:02.000Z");
        run("old-local", None, Some("crawler"), Some("PROJ-7"), "completed", "hhh888", "2026-12-15T09:00:00.000Z");
        run("other-local", None, Some("crawler"), Some("PROJ-8"), "running", "iii999", "2026-12-15T11:00:03.000Z");
    }

    #[test]
    fn depois_do_sync_pula_evento_atrasado_ou_ja_revisado() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        // a ponta do PR no banco é sss: evento de outro commit chegou atrasado (ou repetido)
        assert!(after_sync_skip(&conn, 1, "zzz999").unwrap().is_some());
        // ponta igual ao evento e sem review dela: segue
        assert_eq!(after_sync_skip(&conn, 1, "sss").unwrap(), None);
        // ponta igual ao evento, mas o commit já tem review concluído (ou rodando)
        conn.execute("UPDATE pull_requests SET source_sha = 'eee555aaaa' WHERE id = 1", []).unwrap();
        assert!(after_sync_skip(&conn, 1, "eee555").unwrap().is_some());
        conn.execute("UPDATE pull_requests SET source_sha = 'fff666' WHERE id = 2", []).unwrap();
        assert!(after_sync_skip(&conn, 2, "fff666").unwrap().is_some(), "review rodando no commit");
        // falho ou cancelado no commit não conta
        conn.execute("UPDATE pull_requests SET source_sha = 'bbb222' WHERE id = 1", []).unwrap();
        assert_eq!(after_sync_skip(&conn, 1, "bbb222").unwrap(), None);
    }

    #[test]
    fn pr_fechado_nao_e_achado_depois_do_sync() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        conn.execute("UPDATE pull_requests SET state = 'MERGED' WHERE id = 1", []).unwrap();
        assert_eq!(find_open_pr(&conn, &bb("acme-back"), 12).unwrap(), None);
        assert_eq!(find_open_pr(&conn, &bb("acme-front"), 30).unwrap(), Some(2));
        assert_eq!(find_pr(&conn, &bb("acme-back"), 12).unwrap(), Some(1), "a triagem ainda acha o PR");
    }

    #[test]
    fn acha_o_pr_pelo_repo_e_numero() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        assert_eq!(find_pr(&conn, &bb("acme-back"), 12).unwrap(), Some(1));
        assert_eq!(find_pr(&conn, &bb("acme-front"), 30).unwrap(), Some(2));
        assert_eq!(find_pr(&conn, &bb("acme-front"), 12).unwrap(), None);
        assert_eq!(find_pr(&conn, &bb("outro"), 12).unwrap(), None);
    }

    #[test]
    fn ultimo_commit_revisado_conta_review_concluido_ou_rodando() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        assert_eq!(last_reviewed_sha(&conn, 1).unwrap().as_deref(), Some("eee555"));
        assert_eq!(last_reviewed_sha(&conn, 2).unwrap().as_deref(), Some("fff666"), "o rodando mais recente conta");
        // cancelado ou falho mais novo não conta
        conn.execute(
            "INSERT INTO review_runs (id, pr_id, source_sha, status, run_dir, started_at)
             VALUES ('late-cancel', 3, 'zzz000', 'cancelled', '/tmp', '2026-12-15T12:00:00.000Z'),
                    ('late-fail', 3, 'yyy000', 'failed', '/tmp', '2026-12-15T12:01:00.000Z')",
            [],
        )
        .unwrap();
        assert_eq!(last_reviewed_sha(&conn, 3).unwrap().as_deref(), Some("ddd444"));
        assert_eq!(last_reviewed_sha(&conn, 99).unwrap(), None);
    }

    fn front_ev(sha: &str) -> PrEvent {
        PrEvent {
            repo: bb("acme-front"),
            pr: 30,
            title: "t".into(),
            branch: "PROJ-7".into(),
            source_sha: sha.into(),
            draft: false,
            open: true,
            created: false,
        }
    }

    #[test]
    fn updated_com_o_commit_de_um_review_rodando_nao_toca_o_agendador() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        let sched = Scheduler::new(Duration::from_secs(15));
        // `new-front` roda em fff666: edição de título ou reviewers durante a rodada
        let got = admit(&conn, &sched, &front_ev("fff666"), "PROJ-7").unwrap();
        assert!(matches!(got, Admission::Skip(_)), "{got:?}");
        assert_eq!(sched.touch("PROJ-7"), 1, "a geração não subiu");
    }

    #[test]
    fn rascunho_e_fechado_nao_tocam_o_agendador() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        let sched = Scheduler::new(Duration::from_secs(15));
        let draft = PrEvent { draft: true, ..front_ev("novo999") };
        let closed = PrEvent { open: false, ..front_ev("novo999") };
        assert!(matches!(admit(&conn, &sched, &draft, "PROJ-7").unwrap(), Admission::Skip(_)));
        assert!(matches!(admit(&conn, &sched, &closed, "PROJ-7").unwrap(), Admission::Skip(_)));
        assert_eq!(sched.touch("PROJ-7"), 1);
    }

    #[test]
    fn commit_novo_entra_e_sobe_a_geracao() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        let sched = Scheduler::new(Duration::from_secs(15));
        assert_eq!(admit(&conn, &sched, &front_ev("novo999"), "PROJ-7").unwrap(), Admission::Go(1));
        // PR que ainda não está no banco (criado agora): entra
        let fresh = PrEvent { pr: 31, created: true, ..front_ev("abc") };
        assert_eq!(admit(&conn, &sched, &fresh, "PROJ-7").unwrap(), Admission::Go(2));
    }

    #[test]
    fn reviews_em_andamento_dos_prs_da_task() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        let mut got = running_runs(&conn, &[1, 2]).unwrap();
        got.sort();
        assert_eq!(got, vec!["new-front", "old-run"]);
        assert!(running_runs(&conn, &[]).unwrap().is_empty());
        assert!(any_running(&conn, &["old-done".into(), "old-run".into()]).unwrap());
        assert!(!any_running(&conn, &["old-done".into(), "new-back".into()]).unwrap());
        assert!(!any_running(&conn, &[]).unwrap());
    }

    #[test]
    fn rotulo_de_branch_local_iniciada() {
        assert_eq!(local_started("crawler:PROJ-7"), Some(("crawler".into(), "PROJ-7".into())));
        assert_eq!(
            local_started("crawler:PROJ-7 (mesmos commits, mas acme-back mudou desde o último review)"),
            Some(("crawler".into(), "PROJ-7".into()))
        );
        assert_eq!(local_started("acme-front#30"), None);
        assert_eq!(local_started("acme-front#30 (mesmos commits, mas a:b mudou)"), None);
        assert_eq!(local_started(":x"), None);
        assert_eq!(local_started("x:"), None);
    }

    #[test]
    fn runs_da_task_iniciados_depois_do_comeco_do_job() {
        let conn = crate::db::open_in_memory().unwrap();
        seed(&conn);
        let locals = vec![("crawler".to_owned(), "PROJ-7".to_owned())];
        let got = task_runs(&conn, &[1, 2], &locals, "2026-12-15T11:00:00.000Z").unwrap();
        let ids: Vec<&str> = got.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["new-back", "new-front", "new-local"]);
        assert_eq!(got[0].label, "acme-back#12");
        assert_eq!(got[0].status, "completed");
        assert!(got[0].has_pr);
        assert_eq!(got[2].label, "crawler:PROJ-7");
        assert!(!got[2].has_pr);
        assert!(task_runs(&conn, &[], &[], "2026-12-15T00:00:00.000Z").unwrap().is_empty());
    }
}
