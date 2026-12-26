mod bitbucket;
mod branches;
mod claude_login;
mod cli;
mod cleanup;
mod commands;
mod datadir;
mod db;
mod diff;
mod error;
mod fix;
mod github;
mod hosting;
mod proc;
mod rc;
mod review;
mod roadmap;
mod secrets;
mod triggers;
mod webhook;

use std::sync::Mutex;

use tauri::Manager;

use commands::AppState;

/// PID do app aberto, na pasta de dados: o `comments` do terminal não mexe na correção que o
/// app está processando.
pub(crate) const APP_PID_FILE: &str = "app.pid";

/// Pasta de dados do app (`$XDG_DATA_HOME/<identifier>`), igual na janela e no terminal.
pub(crate) fn data_dir_headless() -> std::path::PathBuf {
    datadir::data_dir()
}

/// As limpezas da abertura do app (execuções e correções "interrompidas", worktrees de chat) só
/// rodam se ninguém segura o `review-open.lock`: com o `serve` ou um `review-open` no ar, elas
/// apagariam o que eles estão fazendo. Só testa a trava e a solta na hora.
pub(crate) fn startup_cleanup_allowed(dir: &std::path::Path) -> bool {
    let Ok(f) = std::fs::File::options().create(true).truncate(false).write(true).open(dir.join(cli::REVIEW_OPEN_LOCK)) else {
        return true; // sem a pasta (primeira abertura), ninguém está rodando
    };
    !matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

/// `pr-review-orchestrator --sync`: atualiza os PRs sem abrir janela (timer do systemd).
fn run_sync_headless() -> i32 {
    let db_path = data_dir_headless().join("app.db");
    if !db_path.exists() {
        eprintln!("banco não encontrado em {}; abra o app ou rode `pr-review-orchestrator configure`", db_path.display());
        return 2;
    }
    let conn = match db::open(&db_path) {
        Ok(c) => Mutex::new(c),
        Err(e) => {
            eprintln!("erro ao abrir o banco: {e}");
            return 2;
        }
    };
    match tauri::async_runtime::block_on(commands::sync_all(&conn, &secrets::EnvFileStore::new())) {
        Ok(r) => {
            for repo in &r.repos {
                match &repo.error {
                    None => println!("{}: {} PR(s) abertos", repo.slug, repo.open),
                    Some(e) => println!("{}: ERRO {e}", repo.slug),
                }
                match &repo.fetch_error {
                    None => println!("{}: git fetch ok", repo.slug),
                    Some(e) => println!("{}: AVISO git fetch: {e}", repo.slug),
                }
            }
            println!("como {}, {} chamadas", r.user, r.requests);
            if r.repos.iter().any(|x| x.error.is_some()) { 1 } else { 0 }
        }
        Err(e) => {
            eprintln!("sync falhou: {e}");
            1
        }
    }
}

/// A trava da janela, ou `None` se outra já está aberta (que é chamada para a frente). O sistema
/// solta a trava quando o processo morre.
fn only_instance(dir: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    std::fs::create_dir_all(dir)?;
    let f = std::fs::File::options().create(true).truncate(false).write(true).open(dir.join("app.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => {
            let _ = std::os::unix::net::UnixStream::connect(dir.join(APP_SOCKET));
            eprintln!("o app já está aberto");
            Ok(None)
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Cada conexão neste socket é alguém que abriu o app de novo: a janela que existe vem para a frente.
/// (Sinal não serve: o WebKit usa o SIGUSR1 e cai se ele vem de fora.)
const APP_SOCKET: &str = "app.sock";

fn show_when_called(app: tauri::AppHandle, dir: &std::path::Path) -> std::io::Result<()> {
    let path = dir.join(APP_SOCKET);
    // só o dono da trava chega aqui: um socket que já existe é de um processo que morreu
    let _ = std::fs::remove_file(&path);
    let listener = tauri::async_runtime::block_on(async { tokio::net::UnixListener::bind(&path) })?;
    tauri::async_runtime::spawn(async move {
        while listener.accept().await.is_ok() {
            for w in app.webview_windows().values() {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }
    });
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // `-p <branch>`: review pelo terminal, como o `claude -p` (vem antes do `--sync`, que lá
    // é opção do review)
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `comments <branch>`: a tela "Meus PRs" pelo terminal
    if args.first().map(String::as_str) == Some("comments") {
        std::process::exit(cli::comments::run(&args[1..]));
    }
    // `prs`: o painel do dia
    if args.first().map(String::as_str) == Some("prs") {
        std::process::exit(cli::prs::run(&args[1..]));
    }
    // `review-open`: a rodada do agente autônomo (revisa os PRs abertos que faltam)
    if args.first().map(String::as_str) == Some("review-open") {
        std::process::exit(cli::open::run(&args[1..]));
    }
    // `serve`: recebe os webhooks (review da task e resposta a comentário)
    if args.first().map(String::as_str) == Some("serve") {
        std::process::exit(cli::serve::run(&args[1..]));
    }
    // `publish <run_id>`: publica no PR os achados de um review já feito
    if args.first().map(String::as_str) == Some("publish") {
        std::process::exit(cli::publish::run(&args[1..]));
    }
    // `install-skills`: copia as skills do pacote para o ~/.claude/skills
    if args.first().map(String::as_str) == Some("install-skills") {
        std::process::exit(cli::skills::run(&args[1..]));
    }
    // `configure`: as Configurações pelo terminal (servidor sem janela)
    if args.first().map(String::as_str) == Some("configure") {
        std::process::exit(cli::configure::run(&args[1..]));
    }
    if args.iter().any(|a| matches!(a.as_str(), "-p" | "--print" | "-h" | "--help")) {
        std::process::exit(cli::run(&args));
    }
    if args.iter().any(|a| a == "--sync") {
        std::process::exit(run_sync_headless());
    }
    // uma janela por pasta de dados: a segunda marcaria como interrompidos os reviews da primeira
    let _instance = match only_instance(&data_dir_headless()) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => return,
        Err(e) => {
            eprintln!("aviso: sem a trava de janela única: {e}");
            None
        }
    };
    let has_lock = _instance.is_some();
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(
            // a janela só mostra o próprio app: um link do texto de um PR não pode tomar o lugar dele
            tauri::plugin::Builder::<_, ()>::new("only-app")
                .on_navigation(|_, url| {
                    url.scheme() == "tauri"
                        || url.host_str() == Some("tauri.localhost")
                        || (cfg!(debug_assertions) && url.host_str() == Some("localhost"))
                })
                .build(),
        )
        .setup(move |app| {
            // ~/.local/share/<identifier>/ no Linux. Só o usuário lê: o banco tem metadados de PRs.
            let dir = data_dir_headless();
            std::fs::create_dir_all(&dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            }
            if has_lock && let Err(e) = show_when_called(app.handle().clone(), &dir) {
                eprintln!("aviso: abrir o app de novo não vai trazer a janela para a frente: {e}");
            }
            std::fs::write(dir.join(APP_PID_FILE), std::process::id().to_string())?;
            let db_path = dir.join("app.db");
            // agentes, schemas e hooks: ao lado do binário (install.sh, `~/.local`), nos recursos
            // do pacote instalado ou, em dev, no checkout
            cli::set_assets_from_exe();
            if let Ok(res) = app.path().resource_dir() {
                review::set_assets_root(res.join("claude"));
            }
            let conn = db::open(&db_path)?;
            if startup_cleanup_allowed(&dir) {
                review::mark_interrupted(&conn)?;
                fix::mark_interrupted(&conn)?;
                // worktrees do chat de sessões anteriores
                let (runs_dir, root) = (dir.join("runs"), review::repos_root(&conn)?);
                let stale = review::chat::stale_worktrees(&runs_dir);
                tauri::async_runtime::spawn(review::chat::cleanup_worktrees(stale, root));
            } else {
                eprintln!(
                    "aviso: o serve ou um review-open está rodando (review-open.lock); a abertura não marca execuções \
                     como interrompidas nem remove worktrees de chat. Não rode o app junto com eles: os dois mexem no mesmo banco"
                );
            }
            // gatilhos que um app anterior deixou rodando: a lista é lida aqui, antes de o
            // gerenciador aceitar comandos, e só ela é limpa (bloqueante: numa thread); até o
            // fim da limpeza de cada um, o gatilho fica "parando" e Rodar é recusado
            let tdir = dir.join("triggers");
            std::fs::create_dir_all(&tdir)?;
            let own_pid = std::process::id();
            let orphans = triggers::manager::scan_orphans(&tdir, own_pid);
            let trigger_mgr =
                std::sync::Arc::new(triggers::manager::Manager::new(tdir, triggers::manager::Deadlines::default()));
            if !orphans.is_empty() {
                let ids: Vec<String> = orphans.iter().map(|o| o.id.clone()).collect();
                trigger_mgr.begin_cleanup(&ids);
                let (mgr, emit) = (std::sync::Arc::clone(&trigger_mgr), commands::trigger_emit(app.handle().clone()));
                std::thread::spawn(move || {
                    mgr.cleanup_orphans(orphans, own_pid, triggers::manager::is_app_process, Some(emit))
                });
            }
            app.manage(AppState {
                triggers: trigger_mgr,
                db: Mutex::new(conn),
                // cofre, ou variável e arquivo como nos comandos do terminal
                secrets: Box::new(secrets::EnvFileStore::new()),
                db_path,
                reviews: Default::default(),
                review_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(5)),
                review_slots_max: 5,
                publish_lock: tokio::sync::Mutex::new(()),
                claude_limit: Mutex::new(None),
            });
            app.manage(claude_login::SignIn::default());
            claude_login::set_app(app.handle().clone());
            app.manage(webhook::control::Control::default());
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move { webhook::control::restart(&handle).await });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            webhook::control::webhook_get,
            webhook::control::webhook_save,
            webhook::control::webhook_save_secret,
            commands::secret_status,
            commands::secret_save,
            commands::secret_delete,
            commands::setting_get,
            commands::setting_set,
            commands::bitbucket_save_token,
            commands::bitbucket_validate,
            commands::bitbucket_list_repos,
            commands::bitbucket_account,
            commands::github_save_token,
            commands::github_use_gh,
            commands::github_login,
            commands::sync_prs,
            commands::review_publish,
            commands::review_published,
            commands::review_comment_text,
            commands::list_prs,
            commands::review_start,
            commands::review_start_task,
            commands::review_cancel,
            commands::review_get,
            rc::send_request_changes,
            commands::checkout_pr,
            commands::chat_ask,
            commands::chat_get,
            commands::chat_cancel,
            commands::diff_files,
            commands::diff_file,
            commands::claude_limit_get,
            commands::claude_limit_clear,
            claude_login::claude_login_get,
            claude_login::claude_login_start,
            claude_login::claude_login_code,
            claude_login::claude_login_cancel,
            claude_login::claude_logout,
            commands::fix_get,
            commands::fix_get_branch,
            commands::fix_start,
            commands::fix_add_findings,
            commands::fix_refresh,
            commands::fix_analyze,
            commands::fix_cancel,
            commands::fix_discard,
            commands::fix_ask,
            commands::fix_approve,
            commands::fix_commit,
            commands::fix_push,
            commands::local_branches,
            commands::review_start_branch,
            commands::review_start_branch_task,
            commands::usage_get,
            commands::roadmap_get,
            commands::triggers_list,
            commands::trigger_save,
            commands::trigger_delete,
            commands::trigger_start,
            commands::trigger_stop,
            commands::trigger_restart,
            commands::trigger_log,
            commands::trigger_scripts,
            commands::node_runtimes,
            commands::trigger_preview,
        ])
        .build(tauri::generate_context!())
        .expect("erro ao iniciar o app")
        .run(|app, ev| {
            if let tauri::RunEvent::Exit = ev {
                // para os gatilhos em execução antes de largar o pid do app
                app.state::<AppState>().triggers.shutdown_all();
                app.state::<claude_login::SignIn>().shutdown();
                let _ = std::fs::remove_file(data_dir_headless().join(APP_PID_FILE));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limpeza_da_abertura_so_sem_serve_nem_review_open() {
        let dir = std::env::temp_dir().join(format!("prr-abertura-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(startup_cleanup_allowed(&dir), "sem trava");
        assert!(startup_cleanup_allowed(&dir), "a checagem não fica com a trava");
        // outro processo (aqui, outro descritor) segura a trava, como o serve
        let held = std::fs::File::options().create(true).truncate(false).write(true).open(dir.join(cli::REVIEW_OPEN_LOCK)).unwrap();
        held.try_lock().unwrap();
        assert!(!startup_cleanup_allowed(&dir));
        drop(held);
        assert!(startup_cleanup_allowed(&dir));
        // pasta que ainda não existe (primeira abertura): libera
        assert!(startup_cleanup_allowed(&dir.join("nao-existe")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
