//! Login do Claude Code pelo app: roda `claude auth login`, mostra o link oficial e repassa o
//! código. Quem abre o navegador, cria o link e guarda a credencial é o Claude Code; o app
//! nunca vê o token.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tauri::Emitter;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::error::{AppError, AppResult};
use crate::review::claude::{claude_bin, clean_env};

const LINK_WAIT: Duration = Duration::from_secs(20);
const CODE_WAIT: Duration = Duration::from_secs(60);
const GIVE_UP: Duration = Duration::from_secs(15 * 60);
const KILL_WAIT: Duration = Duration::from_secs(3);
const STATUS_WAIT: Duration = Duration::from_secs(15);

const NO_CLAUDE: &str = "Não achei o Claude Code. Instale em https://claude.com/claude-code e tente de novo.";
const NO_LINK: &str =
    "O Claude Code não mandou o link de login. Atualize-o, ou rode `claude` no terminal e entre com /login.";

// ---------------- Login recusado durante uma execução ----------------

static REFUSED: AtomicBool = AtomicBool::new(false);
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// A janela que recebe o aviso; sem ela (terminal e `serve`), o aviso não sai.
pub fn set_app(app: tauri::AppHandle) {
    let _ = APP.set(app);
}

/// Mensagem do Claude Code quando falta login ou ele venceu. Só para execuções que falharam.
pub fn says_signed_out(text: &str) -> bool {
    let low = text.to_lowercase();
    ["please run /login", "not logged in", "oauth token has expired", "failed to authenticate", "invalid api key"].iter().any(|k| low.contains(k))
}

/// A última execução foi recusada por falta de login?
pub fn refused() -> bool {
    REFUSED.load(Ordering::SeqCst)
}

/// O resultado de uma execução do Claude: o `auth status` pode dizer que há login quando a
/// credencial guardada já não vale, e só a execução descobre.
pub fn note_run(refused: bool) {
    if REFUSED.swap(refused, Ordering::SeqCst) != refused
        && let Some(app) = APP.get()
    {
        let _ = app.emit("claude-login", ());
    }
}

// ---------------- Conta ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Login {
    Ready,
    SignedOut,
    Missing,
    /// O `auth status` não respondeu o esperado (versão antiga, por exemplo).
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Account {
    email: String,
    plan: String,
}

fn command(bin: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin);
    // o mesmo ambiente das execuções: a conta conferida é a que elas usam
    cmd.args(args).env_clear().envs(clean_env(&[])).stderr(Stdio::null());
    if let Some(home) = std::env::var_os("HOME") {
        cmd.current_dir(home);
    }
    cmd
}

async fn login_status(bin: &Path) -> (Login, Option<Account>) {
    let run = command(bin, &["auth", "status"]).stdin(Stdio::null()).kill_on_drop(true).output();
    let Ok(Ok(out)) = tokio::time::timeout(STATUS_WAIT, run).await else { return (Login::Unknown, None) };
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else { return (Login::Unknown, None) };
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    match v["loggedIn"].as_bool() {
        Some(true) => (Login::Ready, Some(Account { email: text("email"), plan: text("subscriptionType") })),
        Some(false) => (Login::SignedOut, None),
        None => (Login::Unknown, None),
    }
}

async fn log_out(bin: &Path) -> AppResult<()> {
    let run = command(bin, &["auth", "logout"]).stdin(Stdio::null()).kill_on_drop(true).output();
    let _ = tokio::time::timeout(STATUS_WAIT, run).await;
    if login_status(bin).await.0 != Login::SignedOut {
        return Err(AppError::Invalid("Não consegui sair da conta. Rode `claude auth logout` no terminal.".into()));
    }
    Ok(())
}

// ---------------- Entrada ----------------

/// A página de login no que o `claude auth login` imprimiu, quando o link já chegou inteiro.
fn sign_in_link(printed: &str) -> Option<String> {
    let rest = &printed[printed.find("https://")?..];
    // o link vem dentro de um hyperlink do terminal: um caractere de controle também o encerra
    let url = &rest[..rest.find(|c: char| c.is_whitespace() || c.is_control())?];
    let parsed = tauri::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    ["claude.ai", "claude.com", "anthropic.com"]
        .iter()
        .any(|h| host == *h || host.strip_suffix(h).is_some_and(|sub| sub.ends_with('.')))
        .then(|| url.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    #[default]
    None,
    Waiting,
    Done,
    Failed,
}

struct Attempt {
    pid: i32,
    stdin: tokio::sync::Mutex<ChildStdin>,
    /// `None` até o link chegar.
    link: watch::Receiver<Option<String>>,
    /// Se o Claude Code entrou; `None` até o processo sair.
    closed: watch::Receiver<Option<bool>>,
    stop: Notify,
    /// Mandado parar, mas ainda não saiu.
    ending: AtomicBool,
    cancelled: AtomicBool,
}

impl Attempt {
    fn kill(&self) {
        self.ending.store(true, Ordering::SeqCst);
        self.stop.notify_one();
    }

    async fn wait_closed(&self) -> bool {
        self.closed.clone().wait_for(Option::is_some).await.ok().and_then(|v| *v).unwrap_or(false)
    }
}

#[derive(Default)]
struct Inner {
    attempt: Option<Arc<Attempt>>,
    ended: Phase,
}

/// O login em andamento. Só o processo que criou o link aceita o código dele, por isso há um só.
#[derive(Default)]
pub struct SignIn(Arc<Mutex<Inner>>);

impl SignIn {
    fn attempt(&self) -> Option<Arc<Attempt>> {
        self.0.lock().unwrap().attempt.clone()
    }

    fn state(&self) -> (Phase, Option<String>) {
        let inner = self.0.lock().unwrap();
        match &inner.attempt {
            Some(a) => (Phase::Waiting, a.link.borrow().clone()),
            None => (inner.ended, None),
        }
    }

    /// Começa o login, ou devolve o link do que já está em andamento.
    async fn start(&self, bin: &Path) -> AppResult<String> {
        let a = loop {
            let ending = {
                let mut inner = self.0.lock().unwrap();
                match &inner.attempt {
                    Some(a) if a.ending.load(Ordering::SeqCst) => a.clone(),
                    Some(a) => break a.clone(),
                    None => {
                        let a = self.open(bin)?;
                        inner.attempt = Some(a.clone());
                        break a;
                    }
                }
            };
            ending.wait_closed().await;
        };
        // o remetente some quando o processo sai: sem link até ali, não vem mais
        let mut link = a.link.clone();
        match link.wait_for(Option::is_some).await {
            Ok(url) => Ok(url.clone().unwrap_or_default()),
            Err(_) if a.cancelled.load(Ordering::SeqCst) => Ok(String::new()),
            Err(_) => Err(AppError::Invalid(NO_LINK.into())),
        }
    }

    async fn code(&self, code: &str) -> AppResult<()> {
        let code = code.trim();
        if code.is_empty() || code.len() > 2000 || code.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err(AppError::Invalid("Isso não é um código de login. Copie de novo na página do Claude.".into()));
        }
        let a = self.attempt().ok_or_else(|| AppError::Invalid("Esse login já encerrou. Comece de novo.".into()))?;
        // se o processo acabou de sair, a escrita falha e a saída dele diz o resultado
        let _ = a.stdin.lock().await.write_all(format!("{code}\n").as_bytes()).await;
        let ok = match tokio::time::timeout(CODE_WAIT, a.wait_closed()).await {
            Ok(ok) => ok,
            Err(_) => {
                a.kill();
                a.wait_closed().await
            }
        };
        if !ok && !a.cancelled.load(Ordering::SeqCst) {
            return Err(AppError::Invalid("Esse código não funcionou. Entre de novo para receber outro.".into()));
        }
        Ok(())
    }

    async fn cancel(&self) {
        let Some(a) = self.attempt() else { return };
        a.cancelled.store(true, Ordering::SeqCst);
        a.kill();
        a.wait_closed().await;
    }

    /// Ao fechar o app: não deixa o `claude auth login` esperando sozinho.
    pub fn shutdown(&self) {
        if let Some(a) = self.attempt()
            && a.pid > 0
        {
            unsafe { libc::kill(a.pid, libc::SIGTERM) };
        }
    }

    fn open(&self, bin: &Path) -> AppResult<Arc<Attempt>> {
        let mut child = command(bin, &["auth", "login"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| AppError::Invalid(format!("não consegui iniciar o claude: {e}")))?;
        let (link_tx, link) = watch::channel(None);
        let (closed_tx, closed) = watch::channel(None);
        let a = Arc::new(Attempt {
            pid: child.id().map_or(0, |p| p as i32),
            stdin: tokio::sync::Mutex::new(child.stdin.take().expect("stdin piped")),
            link,
            closed,
            stop: Notify::new(),
            ending: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        });
        let (inner, me) = (self.0.clone(), a.clone());
        tokio::spawn(async move {
            let ok = supervise(child, &me, link_tx).await;
            {
                let mut inner = inner.lock().unwrap();
                inner.attempt = None;
                inner.ended = match ok {
                    true => Phase::Done,
                    false if me.cancelled.load(Ordering::SeqCst) => Phase::None,
                    false => Phase::Failed,
                };
            }
            if ok {
                REFUSED.store(false, Ordering::SeqCst);
            }
            let _ = closed_tx.send(Some(ok));
        });
        Ok(a)
    }
}

/// Lê o link e espera o processo sair. Só ele manda sinais, e só ao `claude`: o grupo pode ter
/// o navegador que o login abriu.
async fn supervise(mut child: Child, a: &Attempt, link: watch::Sender<Option<String>>) -> bool {
    let mut stdout = child.stdout.take().expect("stdout piped");
    let started = Instant::now();
    let mut deadline = started + LINK_WAIT;
    let (mut printed, mut buf) = (Vec::new(), [0u8; 4096]);
    let (mut open, mut stopping) = (true, false);
    let ok = loop {
        let stop = tokio::select! {
            // pela saída do processo, e não do stdout, que o navegador pode segurar
            status = child.wait() => break status.is_ok_and(|s| s.success()),
            n = stdout.read(&mut buf), if open => {
                let n = n.unwrap_or(0);
                open = n > 0;
                if link.borrow().is_none() && printed.len() < 64 * 1024 {
                    printed.extend_from_slice(&buf[..n]);
                    if let Some(url) = sign_in_link(&String::from_utf8_lossy(&printed)) {
                        let _ = link.send(Some(url));
                        if !stopping {
                            deadline = started + GIVE_UP;
                        }
                    }
                }
                false
            }
            _ = a.stop.notified(), if !stopping => true,
            _ = tokio::time::sleep_until(deadline) => {
                if stopping {
                    let _ = child.start_kill();
                    deadline = Instant::now() + KILL_WAIT;
                }
                !stopping
            }
        };
        if stop {
            stopping = true;
            a.ending.store(true, Ordering::SeqCst);
            deadline = Instant::now() + KILL_WAIT;
            if let Some(pid) = child.id() {
                unsafe { libc::kill(pid as i32, libc::SIGTERM) };
            }
        }
    };
    if open {
        // o navegador pode ter herdado o stdout; fechado, ele levaria um SIGPIPE
        tokio::spawn(async move { tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await });
    }
    ok
}

// ---------------- Comandos ----------------

#[derive(Serialize)]
pub struct LoginView {
    status: Login,
    sign_in: Phase,
    url: Option<String>,
    account: Option<Account>,
    /// Uma execução foi recusada por falta de login, mesmo que o `auth status` diga que há.
    refused: bool,
    /// A variável de credencial com que o app foi aberto: ela vale mais que o login desta tela.
    from_env: Option<&'static str>,
}

fn from_env() -> Option<&'static str> {
    ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"]
        .into_iter()
        .find(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

fn bin() -> AppResult<PathBuf> {
    claude_bin().map_err(|_| AppError::Invalid(NO_CLAUDE.into()))
}

fn refuse_env_credential() -> AppResult<()> {
    if let Some(name) = from_env() {
        return Err(AppError::Invalid(format!(
            "O Crivo foi aberto com {name}, que vale mais que o login. Troque o valor, ou abra o app sem a variável."
        )));
    }
    Ok(())
}

/// `again`: a pessoa pediu para conferir de novo; esquece a recusa anterior.
#[tauri::command]
pub async fn claude_login_get(sign_in: tauri::State<'_, SignIn>, again: bool) -> AppResult<LoginView> {
    if again {
        REFUSED.store(false, Ordering::SeqCst);
    }
    let (status, account) = match claude_bin() {
        Err(_) => (Login::Missing, None),
        Ok(_) if sign_in.state().0 == Phase::Waiting => (Login::SignedOut, None),
        Ok(bin) => {
            let found = login_status(&bin).await;
            // sem login, o status já basta; quem entrar depois pelo terminal não herda a recusa
            if found.0 == Login::SignedOut {
                REFUSED.store(false, Ordering::SeqCst);
            }
            found
        }
    };
    let (phase, url) = sign_in.state();
    Ok(LoginView { status, sign_in: phase, url, account, refused: REFUSED.load(Ordering::SeqCst), from_env: from_env() })
}

#[tauri::command]
pub async fn claude_login_start(sign_in: tauri::State<'_, SignIn>) -> AppResult<()> {
    refuse_env_credential()?;
    sign_in.start(&bin()?).await.map(drop)
}

#[tauri::command]
pub async fn claude_login_code(sign_in: tauri::State<'_, SignIn>, code: String) -> AppResult<()> {
    sign_in.code(&code).await
}

#[tauri::command]
pub async fn claude_login_cancel(sign_in: tauri::State<'_, SignIn>) -> AppResult<()> {
    sign_in.cancel().await;
    Ok(())
}

#[tauri::command]
pub async fn claude_logout(sign_in: tauri::State<'_, SignIn>) -> AppResult<()> {
    refuse_env_credential()?;
    sign_in.cancel().await;
    log_out(&bin()?).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://claude.ai/oauth/authorize?code=true&state=fake";

    /// `claude` falso: `signed-in` existe quando há login; `browser` é o login concluído no
    /// navegador; `stuck` faz o logout não funcionar.
    fn fake(name: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("prr-login-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("claude");
        let script = r#"#!/bin/bash
d='DIR'
case "$2" in
status)
  if [ -e "$d/signed-in" ]; then echo '{"loggedIn":true,"email":"ana@example.com","subscriptionType":"max"}'
  else echo '{"loggedIn":false}'; exit 1; fi ;;
logout) [ -e "$d/stuck" ] || rm -f "$d/signed-in" ;;
login)
  echo x >> "$d/logins"
  printf 'If the browser did not open, visit:\n\033]8;;https://claude.ai/oauth/auth'
  sleep 0.05
  printf 'orize?code=true&state=fake\007LINK\033]8;;\007\nPaste code here > '
  while :; do
    [ -e "$d/browser" ] && { touch "$d/signed-in"; exit 0; }
    if read -r -t 0.05 l; then
      case "$l" in
      good*) touch "$d/signed-in"; exit 0 ;;
      slow*) ;;
      *) exit 1 ;;
      esac
    fi
  done ;;
esac
"#;
        std::fs::write(&bin, script.replace("DIR", &dir.display().to_string())).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, bin)
    }

    #[tokio::test]
    async fn entra_com_o_codigo() {
        let (_d, bin) = fake("codigo");
        let s = SignIn::default();
        assert_eq!(login_status(&bin).await, (Login::SignedOut, None));
        assert_eq!(s.start(&bin).await.unwrap(), LINK);
        assert_eq!(s.state(), (Phase::Waiting, Some(LINK.into())));
        s.code(" good#code\n").await.unwrap();
        assert_eq!(s.state(), (Phase::Done, None));
        let account = Account { email: "ana@example.com".into(), plan: "max".into() };
        assert_eq!(login_status(&bin).await, (Login::Ready, Some(account)));
    }

    #[tokio::test]
    async fn percebe_o_login_concluido_no_navegador() {
        let (d, bin) = fake("navegador");
        let s = SignIn::default();
        s.start(&bin).await.unwrap();
        let a = s.attempt().unwrap();
        std::fs::write(d.join("browser"), "").unwrap();
        assert!(a.wait_closed().await);
        assert_eq!(s.state().0, Phase::Done);
    }

    #[tokio::test]
    async fn codigo_errado_encerra_e_da_para_recomecar() {
        let (_d, bin) = fake("errado");
        let s = SignIn::default();
        s.start(&bin).await.unwrap();
        assert!(s.code("bad#code").await.unwrap_err().to_string().contains("não funcionou"));
        assert_eq!(s.state().0, Phase::Failed);
        assert!(s.code("good#code").await.unwrap_err().to_string().contains("já encerrou"));
        s.start(&bin).await.unwrap();
        s.code("good#code").await.unwrap();
    }

    #[tokio::test]
    async fn dois_pedidos_usam_o_mesmo_login() {
        let (d, bin) = fake("dois");
        let s = SignIn::default();
        let (a, b) = tokio::join!(s.start(&bin), s.start(&bin));
        assert_eq!((a.unwrap().as_str(), b.unwrap().as_str()), (LINK, LINK));
        assert_eq!(std::fs::read_to_string(d.join("logins")).unwrap().lines().count(), 1);
        s.cancel().await;
        assert_eq!(s.state(), (Phase::None, None));
    }

    #[tokio::test]
    async fn cancelar_nao_vira_codigo_errado() {
        let (_d, bin) = fake("cancelar");
        let s = SignIn::default();
        s.start(&bin).await.unwrap();
        let (sent, _) = tokio::join!(s.code("slow#code"), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            s.cancel().await;
        });
        sent.unwrap();
        assert_eq!(s.state().0, Phase::None);
    }

    #[tokio::test]
    async fn cancelar_antes_do_link_nao_culpa_o_claude_code() {
        // nunca manda o link
        let (d, bin) = fake("sem-link");
        std::fs::write(&bin, "#!/bin/bash\nwhile :; do sleep 0.05; done\n").unwrap();
        let s = SignIn::default();
        let (started, _) = tokio::join!(s.start(&bin), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            s.cancel().await;
        });
        started.unwrap();
        assert_eq!(s.state().0, Phase::None);
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn recomeca_enquanto_o_cancelado_ainda_fecha() {
        let (d, bin) = fake("recomeca");
        let s = SignIn::default();
        s.start(&bin).await.unwrap();
        let (_, again) = tokio::join!(s.cancel(), s.start(&bin));
        assert_eq!(again.unwrap(), LINK);
        assert_eq!(s.state().0, Phase::Waiting);
        assert_eq!(std::fs::read_to_string(d.join("logins")).unwrap().lines().count(), 2);
        s.cancel().await;
    }

    #[tokio::test]
    async fn recusa_o_que_nao_pode_ser_codigo() {
        let (_d, bin) = fake("recusa");
        let s = SignIn::default();
        s.start(&bin).await.unwrap();
        for c in ["good#code\nmais", "duas palavras", ""] {
            assert!(s.code(c).await.unwrap_err().to_string().contains("não é um código"));
        }
        assert_eq!(s.state().0, Phase::Waiting);
        s.cancel().await;
    }

    #[tokio::test]
    async fn sai_da_conta_e_avisa_quando_nao_consegue() {
        let (d, bin) = fake("sair");
        std::fs::write(d.join("signed-in"), "").unwrap();
        std::fs::write(d.join("stuck"), "").unwrap();
        assert!(log_out(&bin).await.is_err());
        std::fs::remove_file(d.join("stuck")).unwrap();
        log_out(&bin).await.unwrap();
        assert_eq!(login_status(&bin).await.0, Login::SignedOut);
    }

    #[tokio::test]
    async fn sem_link_vira_erro_e_status_estranho_nao_vira_sem_login() {
        // imprime texto que não é JSON e sai, como uma versão sem o comando `auth`
        let echo = Path::new("/bin/echo");
        assert!(SignIn::default().start(echo).await.unwrap_err().to_string().contains("não mandou o link"));
        assert_eq!(login_status(echo).await.0, Login::Unknown);
    }

    #[test]
    fn so_aceita_link_inteiro_da_anthropic() {
        assert_eq!(sign_in_link("visit: https://claude.ai/oauth/auth"), None);
        let ok = "https://claude.com/cai/oauth/authorize?a=1";
        assert_eq!(sign_in_link(&format!("visit: {ok}\n")).as_deref(), Some(ok));
        assert!(sign_in_link("https://platform.claude.com/oauth\n").is_some());
        for bad in ["https://claude.ai.evil.com/oauth\n", "https://evilclaude.ai/oauth\n", "http://claude.ai/oauth\n"] {
            assert_eq!(sign_in_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn reconhece_execucao_sem_login() {
        assert!(says_signed_out("Not logged in · Please run /login"));
        assert!(says_signed_out("Failed to authenticate. API Error: 401"));
        assert!(!says_signed_out("Claude AI usage limit reached|1763485200"));
    }
}
