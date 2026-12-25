//! Segredos (tokens do Bitbucket e do Jira) no cofre do sistema via `keyring`:
//! Secret Service no Linux, Keychain no macOS, Credential Manager no Windows.
//!
//! Regras:
//! - o segredo nunca vai para o SQLite: lá fica só a referência (`credentials`);
//! - nenhum comando devolve o segredo para a UI, só se ele está salvo;
//! - todo texto que pode conter um segredo passa pelo `Redactor` antes de ir para log ou UI.

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

pub const SERVICE: &str = "pr-review-orchestrator";
const MAX_LEN: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretKind {
    Bitbucket,
    Jira,
    Github,
}

impl SecretKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SecretKind::Bitbucket => "bitbucket",
            SecretKind::Jira => "jira",
            SecretKind::Github => "github",
        }
    }
    /// Conta no keyring. Fixa por tipo: há um token de cada.
    pub fn account(self) -> String {
        format!("{}-token", self.as_str())
    }
}

/// Cofre por conta (`bitbucket-token`, `webhook-secret`...).
pub trait SecretStore: Send + Sync {
    fn set(&self, account: &str, value: &str) -> AppResult<()>;
    fn get(&self, account: &str) -> AppResult<Option<String>>;
    /// Apagar o que não existe não é erro.
    fn delete(&self, account: &str) -> AppResult<()>;
    /// Há um cofre nesta máquina? Um servidor sem Secret Service não tem.
    fn available(&self) -> bool {
        true
    }
}

/// Cofre real do sistema.
pub struct KeyringStore;

impl KeyringStore {
    fn entry(account: &str) -> AppResult<keyring::Entry> {
        keyring::Entry::new(SERVICE, account).map_err(|e| AppError::Secret(e.to_string()))
    }

    /// `Ok(())` se o cofre do sistema está acessível.
    pub fn status() -> Result<(), String> {
        keyring::Entry::store_status().as_ref().map(|_| ()).map_err(|e| e.to_string())
    }
}

impl SecretStore for KeyringStore {
    fn set(&self, account: &str, value: &str) -> AppResult<()> {
        Self::entry(account)?.set_password(value).map_err(|e| AppError::Secret(e.to_string()))
    }
    fn get(&self, account: &str) -> AppResult<Option<String>> {
        match Self::entry(account)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(AppError::Secret(e.to_string())),
        }
    }
    fn delete(&self, account: &str) -> AppResult<()> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(AppError::Secret(e.to_string())),
        }
    }
    fn available(&self) -> bool {
        Self::status().is_ok()
    }
}

type EnvLookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Cofre do modo terminal (`serve`, `-p`, `review-open`...): antes do keyring, lê o segredo de
/// uma credencial do systemd, de um arquivo ou de uma variável de ambiente, para rodar numa
/// máquina sem sessão e sem Secret Service. Ordem de `get`:
/// 1. `$CREDENTIALS_DIRECTORY/<conta>` (`LoadCredential=` do systemd; sem checagem de modo);
/// 2. arquivo indicado por `CRIVO_SECRET_<CONTA>_FILE` (regular, sem leitura para grupo/outros);
/// 3. variável `CRIVO_SECRET_<CONTA>`;
/// 4. keyring.
/// Valor vazio conta como ausente. `set` e `delete` só mexem no keyring.
pub struct EnvFileStore {
    inner: Box<dyn SecretStore>,
    env: EnvLookup,
}

impl EnvFileStore {
    pub fn new() -> Self {
        Self::with_inner(Box::new(KeyringStore), Box::new(|k| std::env::var(k).ok()))
    }

    /// Para testes: cofre e leitura do ambiente injetados.
    pub fn with_inner(inner: Box<dyn SecretStore>, env: EnvLookup) -> Self {
        Self { inner, env }
    }

    /// Valor de uma fonte: vazio vira `None`; inválido é erro que nomeia a origem, nunca o valor.
    fn clean(raw: &str, origin: &str) -> AppResult<Option<String>> {
        if raw.trim().is_empty() {
            return Ok(None);
        }
        normalize_secret(raw)
            .map(Some)
            .map_err(|e| AppError::Invalid(format!("segredo inválido em {origin}: {e}")))
    }

    fn read_file(path: &std::path::Path, check_mode: bool, origin: &str) -> AppResult<Option<String>> {
        let shown = path.display();
        let meta = std::fs::metadata(path)
            .map_err(|e| AppError::Invalid(format!("não consegui ler {shown} ({origin}): {e}")))?;
        if !meta.is_file() {
            return Err(AppError::Invalid(format!("{shown} ({origin}) não é um arquivo comum")));
        }
        #[cfg(unix)]
        if check_mode {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(AppError::Invalid(format!(
                    "{shown} ({origin}) pode ser lido por outros usuários; restrinja com: chmod 600 {shown}"
                )));
            }
        }
        #[cfg(not(unix))]
        let _ = check_mode;
        let raw = std::fs::read_to_string(path)
            .map_err(|e| AppError::Invalid(format!("não consegui ler {shown} ({origin}): {e}")))?;
        Self::clean(&raw, &format!("{shown} ({origin})"))
    }

    /// Fontes 1 a 3. `Ok(None)`: nenhuma tem valor.
    fn from_env_or_files(&self, account: &str) -> AppResult<Option<String>> {
        if let Some(dir) = (self.env)("CREDENTIALS_DIRECTORY").filter(|d| !d.is_empty()) {
            let valid = !account.is_empty() && !account.contains('/') && account != "." && account != "..";
            let path = std::path::Path::new(&dir).join(account);
            if valid && path.exists() {
                if let Some(v) = Self::read_file(&path, false, "credencial do systemd")? {
                    return Ok(Some(v));
                }
            }
        }
        let base = env_var_name(account);
        let file_var = format!("{base}_FILE");
        if let Some(path) = (self.env)(&file_var).filter(|p| !p.is_empty()) {
            if let Some(v) = Self::read_file(std::path::Path::new(&path), true, &file_var)? {
                return Ok(Some(v));
            }
        }
        if let Some(raw) = (self.env)(&base) {
            if let Some(v) = Self::clean(&raw, &format!("a variável {base}"))? {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }
}

impl Default for EnvFileStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretStore for EnvFileStore {
    fn set(&self, account: &str, value: &str) -> AppResult<()> {
        self.inner.set(account, value)
    }
    fn get(&self, account: &str) -> AppResult<Option<String>> {
        if let Some(v) = self.from_env_or_files(account)? {
            return Ok(Some(v));
        }
        self.inner.get(account).map_err(|e| match e {
            AppError::Secret(m) => AppError::Secret(format!(
                "{m}. Sem cofre do sistema, informe o segredo por CRIVO_SECRET_{n}_FILE (caminho de um arquivo \
                 com modo 600), por CRIVO_SECRET_{n} ou por uma credencial do systemd chamada {account:?} (LoadCredential=)",
                n = account_suffix(account)
            )),
            other => other,
        })
    }
    fn delete(&self, account: &str) -> AppResult<()> {
        self.inner.delete(account)
    }
    fn available(&self) -> bool {
        self.inner.available()
    }
}

fn account_suffix(account: &str) -> String {
    account.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect()
}

/// Nome da variável: `bitbucket-token` vira `CRIVO_SECRET_BITBUCKET_TOKEN`.
pub fn env_var_name(account: &str) -> String {
    format!("CRIVO_SECRET_{}", account_suffix(account))
}

/// Cofre em memória, para testes.
#[cfg(test)]
#[derive(Default)]
pub struct MemoryStore(std::sync::Mutex<std::collections::HashMap<String, String>>);

#[cfg(test)]
impl SecretStore for MemoryStore {
    fn set(&self, account: &str, value: &str) -> AppResult<()> {
        self.0.lock().unwrap().insert(account.to_owned(), value.to_owned());
        Ok(())
    }
    fn get(&self, account: &str) -> AppResult<Option<String>> {
        Ok(self.0.lock().unwrap().get(account).cloned())
    }
    fn delete(&self, account: &str) -> AppResult<()> {
        self.0.lock().unwrap().remove(account);
        Ok(())
    }
}

/// Valida e normaliza um token colado na UI: tira espaços das pontas; recusa vazio,
/// espaço interno, quebra de linha e tamanho absurdo.
pub fn normalize_secret(raw: &str) -> AppResult<String> {
    let v = raw.trim();
    if v.is_empty() {
        return Err(AppError::Invalid("o token está vazio".into()));
    }
    if v.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AppError::Invalid("o token tem espaço ou quebra de linha no meio; cole de novo".into()));
    }
    if v.len() > MAX_LEN {
        return Err(AppError::Invalid(format!("o token passa de {MAX_LEN} caracteres")));
    }
    Ok(v.to_owned())
}

/// Salva o segredo no cofre e registra a referência no SQLite. A validação contra a API
/// (usuário, escopos) é feita por quem chama, antes ou depois, e grava `validated_at`.
pub fn save(conn: &Connection, store: &dyn SecretStore, kind: SecretKind, raw: &str) -> AppResult<()> {
    let value = normalize_secret(raw)?;
    store.set(&kind.account(), &value)?;
    register(conn, kind)
}

/// Só a referência no SQLite: o segredo já está no cofre ou vem do ambiente.
pub fn register(conn: &Connection, kind: SecretKind) -> AppResult<()> {
    conn.execute(
        "INSERT INTO credentials (kind, keyring_service, keyring_account) VALUES (?1, ?2, ?3)
         ON CONFLICT (kind) DO UPDATE SET keyring_service = excluded.keyring_service,
           keyring_account = excluded.keyring_account, scopes_json = NULL, validated_at = NULL,
           created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        params![kind.as_str(), SERVICE, kind.account()],
    )?;
    Ok(())
}

pub fn remove(conn: &Connection, store: &dyn SecretStore, kind: SecretKind) -> AppResult<()> {
    store.delete(&kind.account())?;
    conn.execute("DELETE FROM credentials WHERE kind = ?1", [kind.as_str()])?;
    Ok(())
}

pub fn is_saved(store: &dyn SecretStore, kind: SecretKind) -> AppResult<bool> {
    Ok(store.get(&kind.account())?.is_some())
}

/// Mascara segredos conhecidos em qualquer texto (mensagens de erro, logs).
#[derive(Default)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    /// Ignora valores curtos demais: mascarar "a" estragaria qualquer texto.
    pub fn new<I: IntoIterator<Item = S>, S: Into<String>>(secrets: I) -> Self {
        let mut secrets: Vec<String> = secrets.into_iter().map(Into::into).filter(|s| s.len() >= 8).collect();
        // os mais longos primeiro, para um segredo que contém outro ser mascarado inteiro
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        Self { secrets }
    }

    pub fn redact(&self, text: &str) -> String {
        self.secrets.iter().fold(text.to_owned(), |acc, s| acc.replace(s.as_str(), "***"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn salva_no_cofre_e_so_a_referencia_no_banco() {
        let conn = db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        save(&conn, &store, SecretKind::Bitbucket, "  ATATT3xFfGF0-segredo-de-teste  ").unwrap();

        assert_eq!(store.get("bitbucket-token").unwrap().as_deref(), Some("ATATT3xFfGF0-segredo-de-teste"));
        let (svc, acc): (String, String) = conn
            .query_row("SELECT keyring_service, keyring_account FROM credentials WHERE kind = 'bitbucket'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((svc.as_str(), acc.as_str()), (SERVICE, "bitbucket-token"));

        // o segredo não aparece em nenhuma tabela
        let dump: String = conn
            .query_row(
                "SELECT group_concat(kind || keyring_service || keyring_account || ifnull(scopes_json,''), '|')
                 FROM credentials",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!dump.contains("segredo"));
    }

    #[test]
    fn remover_apaga_cofre_e_referencia_e_e_idempotente() {
        let conn = db::open_in_memory().unwrap();
        let store = MemoryStore::default();
        save(&conn, &store, SecretKind::Jira, "token-do-jira-123").unwrap();
        remove(&conn, &store, SecretKind::Jira).unwrap();
        remove(&conn, &store, SecretKind::Jira).unwrap();
        assert!(!is_saved(&store, SecretKind::Jira).unwrap());
        let n: i64 = conn.query_row("SELECT count(*) FROM credentials", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn recusa_token_vazio_ou_com_espaco_interno() {
        for bad in ["", "   ", "abc def", "abc\ndef", "abc\tdef"] {
            assert!(normalize_secret(bad).is_err(), "deveria recusar {bad:?}");
        }
        assert!(normalize_secret(&"x".repeat(MAX_LEN + 1)).is_err());
        assert_eq!(normalize_secret("\n abc123 \n").unwrap(), "abc123");
    }

    #[test]
    fn redactor_mascara_segredos_e_ignora_curtos() {
        let r = Redactor::new(["segredo-longo-1", "abc", "segredo-longo-1-ainda-maior"]);
        assert_eq!(
            r.redact("x segredo-longo-1-ainda-maior y segredo-longo-1 z abc"),
            "x *** y *** z abc"
        );
    }

    /// Usa o cofre real do sistema. Rodar à mão: `cargo test -- --ignored keyring_real`.
    #[test]
    #[ignore]
    fn keyring_real_ida_e_volta() {
        KeyringStore::status().expect("cofre do sistema indisponível");
        let store = KeyringStore;
        let kind = "jira-token";
        let before = store.get(kind).unwrap();
        assert!(before.is_none(), "já existe um token do Jira salvo; o teste não sobrescreve");
        store.set(kind, "teste-keyring-real-123").unwrap();
        assert_eq!(store.get(kind).unwrap().as_deref(), Some("teste-keyring-real-123"));
        store.delete(kind).unwrap();
        assert_eq!(store.get(kind).unwrap(), None);
    }

    // ---- EnvFileStore ----

    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// Cofre que sempre falha, como o Secret Service ausente.
    struct BrokenStore;
    impl SecretStore for BrokenStore {
        fn set(&self, _: &str, _: &str) -> AppResult<()> {
            Err(AppError::Secret("sem Secret Service".into()))
        }
        fn get(&self, _: &str) -> AppResult<Option<String>> {
            Err(AppError::Secret("sem Secret Service".into()))
        }
        fn delete(&self, _: &str) -> AppResult<()> {
            Err(AppError::Secret("sem Secret Service".into()))
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crivo-secrets-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(dir: &Path, name: &str, content: &str, mode: u32) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    fn store(inner: Box<dyn SecretStore>, vars: &[(&str, &str)]) -> EnvFileStore {
        let m: HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        EnvFileStore::with_inner(inner, Box::new(move |k| m.get(k).cloned()))
    }

    fn memory(account: &str, v: &str) -> Box<dyn SecretStore> {
        let m = MemoryStore::default();
        m.set(account, v).unwrap();
        Box::new(m)
    }

    #[test]
    fn nome_da_variavel_vem_da_conta() {
        assert_eq!(env_var_name("bitbucket-token"), "CRIVO_SECRET_BITBUCKET_TOKEN");
        assert_eq!(env_var_name("webhook-secret"), "CRIVO_SECRET_WEBHOOK_SECRET");
        assert_eq!(env_var_name("test-app.1-password"), "CRIVO_SECRET_TEST_APP_1_PASSWORD");
    }

    #[test]
    fn ordem_credencial_do_systemd_arquivo_variavel_cofre() {
        let d = tmp("ordem");
        let cred = tmp("ordem-cred");
        write(&cred, "webhook-secret", "do-systemd\n", 0o644);
        let f = write(&d, "s", "do-arquivo\n", 0o600);
        let vars = [
            ("CREDENTIALS_DIRECTORY", cred.to_str().unwrap()),
            ("CRIVO_SECRET_WEBHOOK_SECRET_FILE", f.to_str().unwrap()),
            ("CRIVO_SECRET_WEBHOOK_SECRET", "da-variavel"),
        ];
        let s = store(memory("webhook-secret", "do-cofre"), &vars);
        assert_eq!(s.get("webhook-secret").unwrap().as_deref(), Some("do-systemd"));

        // sem a credencial do systemd: o arquivo
        let s = store(memory("webhook-secret", "do-cofre"), &vars[1..]);
        assert_eq!(s.get("webhook-secret").unwrap().as_deref(), Some("do-arquivo"));
        // sem o arquivo: a variável
        let s = store(memory("webhook-secret", "do-cofre"), &vars[2..]);
        assert_eq!(s.get("webhook-secret").unwrap().as_deref(), Some("da-variavel"));
        // sem nada: o cofre
        let s = store(memory("webhook-secret", "do-cofre"), &[]);
        assert_eq!(s.get("webhook-secret").unwrap().as_deref(), Some("do-cofre"));
        // diretório de credenciais sem o arquivo desta conta: segue a cadeia
        let s = store(memory("bitbucket-token", "do-cofre"), &[("CREDENTIALS_DIRECTORY", cred.to_str().unwrap())]);
        assert_eq!(s.get("bitbucket-token").unwrap().as_deref(), Some("do-cofre"));
    }

    #[test]
    fn aparar_e_vazio_cai_para_o_proximo() {
        let d = tmp("vazio");
        let f = write(&d, "s", " \n", 0o600);
        let s = store(
            Box::new(MemoryStore::default()),
            &[("CRIVO_SECRET_BITBUCKET_TOKEN_FILE", f.to_str().unwrap()), ("CRIVO_SECRET_BITBUCKET_TOKEN", "  tok-123 \n")],
        );
        assert_eq!(s.get("bitbucket-token").unwrap().as_deref(), Some("tok-123"));
        let s = store(Box::new(MemoryStore::default()), &[("CRIVO_SECRET_BITBUCKET_TOKEN", "")]);
        assert_eq!(s.get("bitbucket-token").unwrap(), None);
    }

    #[test]
    fn arquivo_legivel_por_grupo_ou_outros_e_recusado() {
        let d = tmp("modo");
        let f = write(&d, "s", "segredo-xyz", 0o644);
        let s = store(Box::new(MemoryStore::default()), &[("CRIVO_SECRET_WEBHOOK_SECRET_FILE", f.to_str().unwrap())]);
        let e = s.get("webhook-secret").unwrap_err().to_string();
        assert!(e.contains(f.to_str().unwrap()) && e.contains("chmod 600"), "{e}");
        assert!(!e.contains("segredo-xyz"));
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(s.get("webhook-secret").unwrap().as_deref(), Some("segredo-xyz"));
    }

    #[test]
    fn caminho_ilegivel_ou_nao_regular_e_erro() {
        let d = tmp("ilegivel");
        let s = store(
            Box::new(MemoryStore::default()),
            &[("CRIVO_SECRET_WEBHOOK_SECRET_FILE", d.join("nao-existe").to_str().unwrap())],
        );
        let e = s.get("webhook-secret").unwrap_err().to_string();
        assert!(e.contains("CRIVO_SECRET_WEBHOOK_SECRET_FILE") && e.contains("nao-existe"), "{e}");
        // diretório não é arquivo regular
        let s = store(Box::new(MemoryStore::default()), &[("CRIVO_SECRET_WEBHOOK_SECRET_FILE", d.to_str().unwrap())]);
        assert!(s.get("webhook-secret").is_err());
    }

    #[test]
    fn valor_com_espaco_no_meio_e_erro_sem_mostrar_o_valor() {
        let s = store(Box::new(MemoryStore::default()), &[("CRIVO_SECRET_BITBUCKET_TOKEN", "parte1 parte2")]);
        let e = s.get("bitbucket-token").unwrap_err().to_string();
        assert!(e.contains("CRIVO_SECRET_BITBUCKET_TOKEN"));
        assert!(!e.contains("parte1") && !e.contains("parte2"), "{e}");
    }

    #[test]
    fn falha_do_cofre_e_tolerada_se_achou_antes() {
        let s = store(Box::new(BrokenStore), &[("CRIVO_SECRET_WEBHOOK_SECRET", "da-variavel")]);
        assert_eq!(s.get("webhook-secret").unwrap().as_deref(), Some("da-variavel"));
    }

    #[test]
    fn nada_achado_e_cofre_com_erro_devolve_o_erro_com_as_opcoes() {
        let s = store(Box::new(BrokenStore), &[]);
        let e = s.get("webhook-secret").unwrap_err().to_string();
        assert!(e.contains("sem Secret Service"), "{e}");
        assert!(e.contains("CRIVO_SECRET_WEBHOOK_SECRET") && e.contains("_FILE") && e.contains("systemd"), "{e}");
    }

    #[test]
    fn set_e_delete_vao_so_para_o_cofre() {
        let s = store(Box::new(BrokenStore), &[("CRIVO_SECRET_WEBHOOK_SECRET", "x")]);
        assert!(s.set("webhook-secret", "y").is_err());
        assert!(s.delete("webhook-secret").is_err());
    }
}
