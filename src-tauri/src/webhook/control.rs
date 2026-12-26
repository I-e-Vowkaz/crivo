//! O receptor de webhooks dentro do app: configuração, segredo e liga/desliga pela tela.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Manager, State};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use super::SECRET_ACCOUNT;
use super::receiver::{self, Log};
use super::review_job::Config;
use crate::commands::AppState;
use crate::db;
use crate::error::{AppError, AppResult};
use crate::review::Host;
use crate::secrets;

/// Segredo curto cai por força bruta: a porta fica na internet.
pub const MIN_SECRET: usize = 16;

/// O que a tela edita. Fora do app, o `serve` lê a mesma porta e o mesmo endereço.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub enabled: bool,
    pub port: u16,
    pub bind: IpAddr,
    /// Publicar o resultado sem esperar a confirmação de quem usa o app.
    pub publish: bool,
}

impl Settings {
    fn load(conn: &Connection) -> AppResult<Settings> {
        let get = |k: &str| db::get_setting(conn, k);
        let flag = |k: &str| Ok::<_, AppError>(get(k)?.and_then(|v| v.as_bool()).unwrap_or(false));
        let port = get("webhook.port")?.and_then(|v| v.as_u64()).and_then(|n| u16::try_from(n).ok());
        let bind = get("webhook.bind")?.and_then(|v| v.as_str().and_then(|s| s.trim().parse().ok()));
        Ok(Settings {
            enabled: flag("webhook.enabled")?,
            port: port.unwrap_or(8377),
            bind: bind.unwrap_or(IpAddr::from([127, 0, 0, 1])),
            publish: flag("webhook.auto_publish")?,
        })
    }

    fn save(&self, conn: &Connection) -> AppResult<()> {
        if self.port == 0 {
            return Err(AppError::Invalid("a porta precisa ser de 1 a 65535".into()));
        }
        db::set_setting(conn, "webhook.enabled", &json!(self.enabled))?;
        db::set_setting(conn, "webhook.port", &json!(self.port))?;
        db::set_setting(conn, "webhook.bind", &json!(self.bind.to_string()))?;
        db::set_setting(conn, "webhook.auto_publish", &json!(self.publish))
    }
}

struct Running {
    stop: Arc<AtomicBool>,
    task: tauri::async_runtime::JoinHandle<()>,
    addr: SocketAddr,
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
    error: Option<String>,
}

/// Estado do receptor do app (gerenciado pelo Tauri).
#[derive(Default)]
pub struct Control {
    inner: Mutex<Inner>,
    log: Log,
}

#[derive(Serialize)]
pub struct View {
    #[serde(flatten)]
    settings: Settings,
    secret_saved: bool,
    /// Endereço em que está ouvindo; nulo quando parado.
    address: Option<String>,
    error: Option<String>,
    /// Últimos eventos: hora (epoch) e texto.
    log: Vec<(i64, String)>,
}

fn conn(state: &AppState) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
    state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()))
}

fn secret(state: &AppState) -> AppResult<Option<String>> {
    Ok(state.secrets.get(SECRET_ACCOUNT)?.filter(|s| !s.trim().is_empty()))
}

/// Para o receptor que estiver no ar e sobe de novo com a configuração salva.
pub async fn restart(app: &AppHandle) {
    let ctl = app.state::<Control>();
    let mut inner = ctl.inner.lock().await;
    if let Some(r) = inner.running.take() {
        r.stop.store(true, Ordering::SeqCst);
        let _ = r.task.await;
    }
    inner.error = None;
    match start(app, ctl.log.clone()).await {
        Ok(r) => inner.running = r,
        Err(e) => {
            eprintln!("webhook: {e}");
            inner.error = Some(e.to_string());
        }
    }
}

async fn start(app: &AppHandle, log: Log) -> AppResult<Option<Running>> {
    let state = app.state::<AppState>();
    let (settings, mut cfg) = {
        let c = conn(&state)?;
        (Settings::load(&c)?, Config::load(&c)?)
    };
    if !settings.enabled {
        return Ok(None);
    }
    if !crate::startup_cleanup_allowed(&crate::data_dir_headless()) {
        return Err(AppError::Invalid("o serve ou um review-open já está rodando com este banco".into()));
    }
    let secret = secret(&state)?.ok_or_else(|| AppError::Invalid("salve o segredo do webhook".into()))?;
    (cfg.publish, cfg.scope) = (settings.publish, None);
    let accounts = receiver::accounts(&state, cfg.publish).await.map_err(|(_, e)| AppError::Invalid(e))?;
    let addr = SocketAddr::new(settings.bind, settings.port);
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| AppError::Invalid(format!("não consegui ouvir em {addr}: {e}")))?;
    let stop = Arc::new(AtomicBool::new(false));
    let (host, flag, key) = (Host::App(app.clone()), stop.clone(), secret.trim().as_bytes().to_vec());
    let task = tauri::async_runtime::spawn(async move {
        receiver::run(host, listener, key, accounts, cfg, flag, log).await;
    });
    eprintln!("webhook: ouvindo em http://{addr}/webhook");
    Ok(Some(Running { stop, task, addr }))
}

#[tauri::command]
pub async fn webhook_get(app: AppHandle, ctl: State<'_, Control>) -> AppResult<View> {
    let state = app.state::<AppState>();
    let (settings, saved) = {
        let c = conn(&state)?;
        (Settings::load(&c)?, secret(&state)?.is_some())
    };
    let inner = ctl.inner.lock().await;
    let alive = inner.running.as_ref().filter(|r| !r.task.inner().is_finished());
    Ok(View {
        settings,
        secret_saved: saved,
        address: alive.map(|r| format!("http://{}/webhook", r.addr)),
        error: inner.error.clone(),
        log: ctl.log.lines(),
    })
}

#[tauri::command]
pub async fn webhook_save(app: AppHandle, settings: Settings) -> AppResult<()> {
    settings.save(&*conn(&app.state::<AppState>())?)?;
    restart(&app).await;
    Ok(())
}

/// Grava o segredo no cofre. Ele não volta para a tela.
#[tauri::command]
pub async fn webhook_save_secret(app: AppHandle, value: String) -> AppResult<()> {
    let value = check_secret(&value)?;
    app.state::<AppState>().secrets.set(SECRET_ACCOUNT, &value)?;
    restart(&app).await;
    Ok(())
}

fn check_secret(raw: &str) -> AppResult<String> {
    let value = secrets::normalize_secret(raw)?;
    if value.len() < MIN_SECRET {
        return Err(AppError::Invalid(format!("o segredo precisa de pelo menos {MIN_SECRET} caracteres")));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desligado_local_e_sem_publicar_por_padrao() {
        let c = db::open_in_memory().unwrap();
        let s = Settings::load(&c).unwrap();
        assert!(!s.enabled && !s.publish);
        assert!(s.bind.is_loopback());
    }

    #[test]
    fn salva_e_le_de_volta() {
        let c = db::open_in_memory().unwrap();
        let s = Settings { enabled: true, port: 9000, bind: "0.0.0.0".parse().unwrap(), publish: true };
        s.save(&c).unwrap();
        assert_eq!(Settings::load(&c).unwrap(), s);
        assert!(Settings { port: 0, ..s }.save(&c).is_err());
    }

    #[test]
    fn segredo_curto_e_recusado() {
        assert!(check_secret("curto").is_err());
        assert_eq!(check_secret(" 0123456789abcdef ").unwrap(), "0123456789abcdef");
    }
}
