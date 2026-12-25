//! O receptor em si, igual no `serve` e dentro do app: recebe os eventos do servidor HTTP e
//! põe cada review e cada resposta em segundo plano.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::task::JoinSet;

use super::event::Event;
use super::review_job::{self, Config};
use super::scheduler::Scheduler;
use super::{comment_job, server, sweep};
use crate::cleanup::PrState;
use crate::commands::AppState;
use crate::hosting::outgoing::Me;
use crate::hosting::{self, Kind, Provider};
use crate::review::Host;

/// Janela de silêncio por task: um push gera vários eventos.
const WINDOW: Duration = Duration::from_secs(15);
/// Quanto a parada espera os reviews e as respostas cancelados saírem.
const STOP_WAIT: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(200);
const LOG_SIZE: usize = 8;

/// Últimos eventos aceitos ou ignorados (hora UTC e texto), para a tela de configuração.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<VecDeque<(i64, String)>>>);

impl Log {
    pub fn add(&self, line: String) {
        eprintln!("serve: {line}");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_front((now as i64, line));
        q.truncate(LOG_SIZE);
    }

    /// Como `add`, sem repetir um aviso que ainda está na lista.
    pub fn once(&self, line: String) {
        let head = line.split(" (").next().unwrap_or(&line).to_owned();
        if !self.lines().iter().any(|(_, l)| l.starts_with(&head)) {
            self.add(line);
        }
    }

    pub fn lines(&self) -> Vec<(i64, String)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

/// Como o receptor parou.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum End {
    /// A pedido (`stop`).
    Stopped,
    /// O servidor HTTP parou sozinho (o canal de eventos fechou).
    ServerDied,
}

/// A sessão de um provedor e quem é o dono do token nele.
pub struct Account {
    provider: Provider,
    /// Só quando o receptor publica: é quem responde aos comentários.
    me: Option<Me>,
}

pub type Accounts = Arc<HashMap<Kind, Account>>;

/// Entra em cada provedor configurado. Um que falha impede a subida: o `serve` no ar sem ele
/// perderia eventos em silêncio. Sem `publish`, o token não precisa poder comentar.
pub async fn accounts(state: &AppState, publish: bool) -> Result<Accounts, (i32, String)> {
    let kinds = {
        let conn = state.db.lock().map_err(|_| (1, "banco indisponível".to_owned()))?;
        Provider::configured(&conn).map_err(|e| (1, e.to_string()))?
    };
    if kinds.is_empty() {
        return Err((2, "nenhum repositório configurado; rode `pr-review-orchestrator configure`".into()));
    }
    let mut out = HashMap::new();
    for kind in kinds {
        let provider = Provider::connect(kind, &state.db, state.secrets.as_ref())
            .await
            .map_err(|e| (2, format!("{}: {e}", kind.name())))?;
        if !publish {
            out.insert(kind, Account { provider, me: None });
            continue;
        }
        let me = provider
            .whoami()
            .await
            .map_err(|e| (1, format!("não consegui saber quem é o usuário do token no {}: {e}", kind.name())))?;
        if let Ok(conn) = state.db.lock() {
            hosting::outgoing::ensure_can_comment(&conn, kind).map_err(|e| (2, format!("{}: {e}", kind.name())))?;
        }
        out.insert(kind, Account { provider, me: Some(me) });
    }
    Ok(Arc::new(out))
}

async fn wait_stop(stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        tokio::time::sleep(TICK).await;
    }
}

/// Atende até `stop` ficar verdadeiro; na parada, cancela o que estiver em andamento.
pub async fn run(
    host: Host,
    listener: TcpListener,
    secret: Vec<u8>,
    accounts: Accounts,
    cfg: Config,
    stop: Arc<AtomicBool>,
    log: Log,
) -> End {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let server = tokio::spawn(server::serve(listener, secret, tx, wait_stop(stop.clone())));
    let sched = Scheduler::new(WINDOW);
    // um sync por vez entre as rodadas
    let sync_lock = Arc::new(tokio::sync::Mutex::new(()));
    let cfg = Arc::new(cfg);
    let mut reviews: JoinSet<()> = JoinSet::new();
    let mut comments: JoinSet<()> = JoinSet::new();
    let mut sweeps: JoinSet<()> = JoinSet::new();
    let (found_tx, mut found) = tokio::sync::mpsc::unbounded_channel();
    let since = sweep::since(&host);
    let mut tick = tokio::time::interval(sweep::EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let end = loop {
        tokio::select! {
            _ = wait_stop(stop.clone()) => break End::Stopped,
            ev = rx.recv() => {
                let Some(ev) = ev else {
                    // na parada pedida o servidor fecha o canal, às vezes antes de este laço ver o `stop`
                    if stop.load(Ordering::SeqCst) {
                        break End::Stopped;
                    }
                    eprintln!("serve: o receptor HTTP parou sozinho; saindo com erro");
                    break End::ServerDied;
                };
                dispatch(&host, &log, &sched, &sync_lock, &cfg, &accounts, ev, &mut reviews, &mut comments);
            }
            _ = tick.tick(), if sweeps.is_empty() => {
                let (host, log, since) = (host.clone(), log.clone(), since.clone());
                sweeps.spawn(sweep::run(host, log, cfg.clone(), sync_lock.clone(), since, found_tx.clone()));
            }
            Some(f) = found.recv() => match f {
                sweep::Found::Missing(e) => {
                    reviews.spawn(review_job::run(host.clone(), log.clone(), sched.clone(), e, cfg.clone(), sync_lock.clone(), true));
                }
                sweep::Found::Unpublished(run_id, label) => {
                    let (host, cfg) = (host.clone(), cfg.clone());
                    reviews.spawn(async move { review_job::publish_run(&host, &cfg, &label, &run_id).await });
                }
            },
            Some(r) = sweeps.join_next(), if !sweeps.is_empty() => log_join("varredura", r),
            Some(r) = reviews.join_next(), if !reviews.is_empty() => log_join("rodada de review", r),
            Some(r) = comments.join_next(), if !comments.is_empty() => log_join("resposta a comentário", r),
        }
    };
    sweeps.abort_all();
    shutdown(&host, &sched, server, reviews, comments).await;
    end
}

/// Uma rodada que terminou em pânico vira linha no log (o `JoinSet` engoliria o erro).
fn log_join(what: &str, r: Result<(), tokio::task::JoinError>) {
    match r {
        Err(e) if e.is_panic() => eprintln!("serve: a {what} terminou em pânico: {e}"),
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch(
    host: &Host,
    log: &Log,
    sched: &Scheduler,
    sync_lock: &Arc<tokio::sync::Mutex<()>>,
    cfg: &Arc<Config>,
    accounts: &Accounts,
    mut ev: Event,
    reviews: &mut JoinSet<()>,
    comments: &mut JoinSet<()>,
) {
    // nunca o texto do comentário: só o tipo, o PR e o id
    let (label, what) = match &ev {
        Event::PrChanged(e) => (e.repo.label(e.pr), format!("PR {}", if e.created { "criado" } else { "atualizado" })),
        Event::PrClosed(e) => {
            let how = if e.state == PrState::Merged { "mesclado" } else { "recusado" };
            (e.repo.label(e.pr), format!("PR {how}"))
        }
        Event::Comment(e) => (e.at.repo.label(e.at.pr), format!("comentário {}", e.at.id)),
    };
    let known = host.state().db.lock().ok().and_then(|c| hosting::monitored(&c, ev.repo()).ok().flatten());
    let Some(repo) = known.filter(|r| accounts.contains_key(&r.kind)) else {
        log.add(format!("{what} em {label}: repositório não monitorado, ignorado"));
        return;
    };
    log.add(format!("{what} em {label}"));
    ev.set_repo(repo);
    match ev {
        Event::PrChanged(e) => {
            let (host, log, sched, cfg, sync_lock) =
                (host.clone(), log.clone(), sched.clone(), cfg.clone(), sync_lock.clone());
            reviews.spawn(review_job::run(host, log, sched, e, cfg, sync_lock, false));
        }
        Event::PrClosed(e) => {
            reviews.spawn(review_job::closed(host.clone(), log.clone(), e));
        }
        Event::Comment(e) => {
            let (host, accounts) = (host.clone(), accounts.clone());
            comments.spawn(async move {
                if let Some(Account { provider, me: Some(me) }) = accounts.get(&e.at.repo.kind) {
                    comment_job::run(host, me, provider, e).await;
                }
            });
        }
    }
}

/// Para de aceitar eventos e cancela o que está em andamento. As respostas a comentário são
/// abortadas na hora (o comentário já fica marcado como respondido antes de o chat começar, então
/// nada é respondido duas vezes); as rodadas de review param sozinhas com o agendador fechado (não
/// começam review novo nem publicam), e uma publicação já começada termina. Espera até `STOP_WAIT`
/// os `claude` saírem e os worktrees serem removidos (o próprio review remove o dele ao terminar).
///
/// Dentro do app, os reviews continuam: podem ser os que a pessoa pediu na tela.
async fn shutdown(
    host: &Host,
    sched: &Scheduler,
    server: tokio::task::JoinHandle<()>,
    mut reviews: JoinSet<()>,
    mut comments: JoinSet<()>,
) {
    sched.close();
    comments.abort_all();
    if !host.is_cli() {
        let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
        return;
    }
    eprintln!("serve: parando; cancelando os reviews e as respostas em andamento…");
    let state = host.state();
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    loop {
        let pending: Vec<String> = {
            let reg = state.reviews.lock().unwrap_or_else(|e| e.into_inner());
            for ctl in reg.values() {
                if !ctl.is_cancelled() {
                    ctl.cancel();
                }
            }
            reg.keys().cloned().collect()
        };
        while let Some(r) = reviews.try_join_next() {
            log_join("rodada de review", r);
        }
        while let Some(r) = comments.try_join_next() {
            log_join("resposta a comentário", r);
        }
        if pending.is_empty() && reviews.is_empty() && comments.is_empty() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            eprintln!(
                "serve: {} execução(ões) e {} rodada(s) não terminaram em {} s; saindo assim mesmo ({})",
                pending.len(),
                reviews.len(),
                STOP_WAIT.as_secs(),
                pending.join(", ")
            );
            reviews.abort_all();
            break;
        }
        tokio::time::sleep(TICK).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}
