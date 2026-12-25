//! Última checagem do texto que o app publica sozinho no PR (resposta a comentário pelo
//! webhook e achados do review publicados no PR).
//!
//! O texto vem de um agente que leu código e, no webhook, uma pergunta escrita por qualquer um
//! que comente no PR. Os segredos que o app conhece (tokens dos provedores e do Jira, segredo
//! do webhook) viram `***`; texto com cara de credencial que o app não
//! conhece (chave privada, token da Atlassian, da Anthropic, do GitHub, chave da AWS) não sai.

use crate::error::{AppError, AppResult};
use crate::secrets::{Redactor, SecretKind, SecretStore};

/// Segredos do cofre que não podem sair num comentário. Os que faltam no cofre ficam de fora, e
/// numa máquina sem cofre só existem os que vêm do ambiente. Cofre que existe e falha é erro.
pub fn outgoing_secrets(store: &dyn SecretStore) -> AppResult<Vec<String>> {
    let accounts = [
        SecretKind::Bitbucket.account(),
        SecretKind::Github.account(),
        SecretKind::Jira.account(),
        crate::webhook::SECRET_ACCOUNT.to_owned(),
    ];
    let mut out = Vec::new();
    for a in accounts {
        let value = match store.get(&a) {
            Err(AppError::Secret(_)) if !store.available() => None,
            other => other?,
        };
        if let Some(v) = value {
            let v = v.trim().to_owned();
            if !v.is_empty() {
                out.push(v);
            }
        }
    }
    Ok(out)
}

/// `prefix` seguido de pelo menos `min` caracteres aceitos por `ok`.
fn run_after(text: &str, prefix: &str, ok: impl Fn(char) -> bool, min: usize) -> bool {
    text.match_indices(prefix).any(|(i, _)| text[i + prefix.len()..].chars().take_while(|c| ok(*c)).count() >= min)
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Motivo de recusa, se o texto tiver cara de credencial.
fn looks_secret(text: &str) -> Option<&'static str> {
    let private_key = text.match_indices("-----BEGIN ").any(|(i, _)| {
        let rest = &text[i..];
        rest.lines().next().unwrap_or("").contains("PRIVATE KEY-----")
    });
    if private_key {
        return Some("chave privada (-----BEGIN ... PRIVATE KEY-----)");
    }
    if run_after(text, "ATATT", token_char, 20) {
        return Some("token da Atlassian (ATATT...)");
    }
    if run_after(text, "sk-ant-", token_char, 10) {
        return Some("chave da Anthropic (sk-ant-...)");
    }
    if ["ghp_", "gho_", "ghs_", "ghu_", "github_pat_"].iter().any(|p| run_after(text, p, |c| c.is_ascii_alphanumeric(), 20)) {
        return Some("token do GitHub (ghp_..., gho_..., github_pat_...)");
    }
    if run_after(text, "AKIA", |c| c.is_ascii_digit() || c.is_ascii_uppercase(), 16) {
        return Some("chave da AWS (AKIA...)");
    }
    None
}

/// Texto pronto para publicar: os `secrets` conhecidos viram `***` (valores com menos de 8
/// caracteres ficam, como no `Redactor`). `Err` com o motivo, e nada deve ser publicado, se o
/// texto ainda tiver cara de credencial. O motivo nunca traz o trecho encontrado.
pub fn redact_outgoing(text: &str, secrets: &[&str]) -> Result<String, String> {
    let out = Redactor::new(secrets.iter().map(|s| s.to_string())).redact(text);
    match looks_secret(&out) {
        Some(why) => Err(format!("o texto parece conter uma credencial: {why}")),
        None => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemoryStore;

    #[test]
    fn troca_os_segredos_conhecidos() {
        let got = redact_outgoing("token tok-secreto-123456 e segredo-do-webhook-1; abc", &["tok-secreto-123456", "segredo-do-webhook-1", "abc"]);
        assert_eq!(got.unwrap(), "token *** e ***; abc");
    }

    #[test]
    fn texto_comum_passa_igual() {
        let t = "**HIGH** · Bug · `app/Foo.php:42`\n\nA chave `AKIA` sozinha e `sk-ant-` curto não são segredo; ATATT curto também não.";
        assert_eq!(redact_outgoing(t, &[]).unwrap(), t);
    }

    #[test]
    fn recusa_chave_privada() {
        let t = "olha:\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----";
        assert!(redact_outgoing(t, &[]).unwrap_err().contains("chave privada"));
        let rsa = "-----BEGIN RSA PRIVATE KEY-----\nMIIE";
        assert!(redact_outgoing(rsa, &[]).is_err());
        // certificado público não é segredo
        assert!(redact_outgoing("-----BEGIN CERTIFICATE-----\nMIIB", &[]).is_ok());
    }

    #[test]
    fn recusa_token_da_atlassian() {
        let e = redact_outgoing("o token é ATATT3xFfGF0abcdefghijklmnopqrstuvwxyz_-123", &[]).unwrap_err();
        assert!(e.contains("Atlassian"), "{e}");
        assert!(!e.contains("ATATT3x"), "o motivo não repete o segredo: {e}");
        assert!(redact_outgoing("ATATT1234567890123456789", &[]).is_ok(), "19 caracteres depois do prefixo");
    }

    #[test]
    fn recusa_chave_da_anthropic() {
        assert!(redact_outgoing("ANTHROPIC_API_KEY=sk-ant-api03-AbCdEfGhIj", &[]).unwrap_err().contains("Anthropic"));
        assert!(redact_outgoing("sk-ant-abc", &[]).is_ok());
    }

    #[test]
    fn recusa_token_do_github() {
        assert!(redact_outgoing("ghp_0123456789abcdefghijABCD", &[]).unwrap_err().contains("GitHub"));
        assert!(redact_outgoing("gho_0123456789abcdefghijABCD", &[]).is_err());
        assert!(redact_outgoing("ghp_curto", &[]).is_ok());
    }

    #[test]
    fn recusa_chave_da_aws() {
        assert!(redact_outgoing("aws_access_key_id = AKIAIOSFODNN7EXAMPLE", &[]).unwrap_err().contains("AWS"));
        assert!(redact_outgoing("AKIAIOSFODNN7exampl", &[]).is_ok(), "minúscula não casa");
    }

    #[test]
    fn segredo_conhecido_trocado_nao_e_recusado() {
        // o token do Bitbucket do app é um ATATT: conhecido, ele vira *** e o texto sai
        let tok = "ATATT3xFfGF0abcdefghijklmnopqrstuvwxyz";
        assert_eq!(redact_outgoing(&format!("vazou {tok}!"), &[tok]).unwrap(), "vazou ***!");
    }

    #[test]
    fn junta_os_segredos_do_cofre() {
        let store = MemoryStore::default();
        store.set("bitbucket-token", "tok-do-bitbucket-1").unwrap();
        store.set(crate::webhook::SECRET_ACCOUNT, "segredo-do-webhook").unwrap();
        store.set("github-token", "tok-do-github-1").unwrap();
        let mut got = outgoing_secrets(&store).unwrap();
        got.sort();
        assert_eq!(got, vec!["segredo-do-webhook", "tok-do-bitbucket-1", "tok-do-github-1"]);
    }

    /// Cofre que sempre falha: ausente na máquina, ou presente e trancado.
    struct Broken {
        available: bool,
    }

    impl SecretStore for Broken {
        fn set(&self, _: &str, _: &str) -> AppResult<()> {
            Ok(())
        }
        fn get(&self, _: &str) -> AppResult<Option<String>> {
            Err(AppError::Secret("sem acesso".into()))
        }
        fn delete(&self, _: &str) -> AppResult<()> {
            Ok(())
        }
        fn available(&self) -> bool {
            self.available
        }
    }

    #[test]
    fn servidor_sem_cofre_publica_com_os_segredos_do_ambiente() {
        let store = |available| {
            let env = |k: &str| (k == "CRIVO_SECRET_GITHUB_TOKEN").then(|| "token-do-ambiente".to_owned());
            crate::secrets::EnvFileStore::with_inner(Box::new(Broken { available }), Box::new(env))
        };
        assert_eq!(outgoing_secrets(&store(false)).unwrap(), ["token-do-ambiente"]);
        assert!(outgoing_secrets(&store(true)).is_err(), "cofre trancado: não publica sem saber o que esconder");
    }
}
