//! Escopos do API token, lidos do header `X-Oauth-Scopes` (achado 14 da Fase 0).
//! O app exige os três escopos de leitura que usa e aceita, além deles, só `write:pullrequest`
//! (comentar no PR, desde 2026-12-15). Qualquer outro escopo de escrita, admin ou delete é recusado.

use serde::Serialize;

pub const REQUIRED: [&str; 3] = ["read:pullrequest", "read:repository", "read:user"];

/// Único escopo que não é de leitura e que o app aceita: criar comentário no PR.
pub const COMMENT: &str = "write:pullrequest";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeCheck {
    /// Como vieram do Bitbucket, ex.: `read:pullrequest:bitbucket`.
    pub scopes: Vec<String>,
    /// Dos obrigatórios, os que faltam.
    pub missing: Vec<String>,
    /// Qualquer escopo que não seja de leitura nem o de comentar (`write:repository`, `admin:`, `delete:`...).
    pub forbidden: Vec<String>,
}

impl ScopeCheck {
    pub fn ok(&self) -> bool {
        self.missing.is_empty() && self.forbidden.is_empty()
    }
}

/// `None` se o header não veio: aí não dá para provar que o token é só leitura.
pub fn parse(header: Option<&str>) -> Option<Vec<String>> {
    let h = header?;
    let mut v: Vec<String> = h
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    v.sort();
    v.dedup();
    Some(v)
}

/// `read:pullrequest:bitbucket` → `read:pullrequest`. O sufixo é o produto Atlassian.
fn base(scope: &str) -> &str {
    scope.strip_suffix(":bitbucket").unwrap_or(scope)
}

pub fn check(scopes: &[String]) -> ScopeCheck {
    let bases: Vec<&str> = scopes.iter().map(|s| base(s)).collect();
    ScopeCheck {
        scopes: scopes.to_vec(),
        missing: REQUIRED.iter().filter(|r| !bases.contains(r)).map(|r| (*r).to_owned()).collect(),
        forbidden: scopes.iter().filter(|s| !s.starts_with("read:") && base(s) != COMMENT).cloned().collect(),
    }
}

/// O token pode criar comentário no PR (`write:pullrequest`).
pub fn can_comment(scopes: &[String]) -> bool {
    scopes.iter().any(|s| base(s) == COMMENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_real_da_fase0_e_aceito() {
        let s = parse(Some("read:repository:bitbucket, read:pullrequest:bitbucket, read:user:bitbucket")).unwrap();
        let c = check(&s);
        assert!(c.ok(), "{c:?}");
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn sem_header_nao_da_para_provar_leitura() {
        assert_eq!(parse(None), None);
    }

    #[test]
    fn escopo_de_escrita_no_repositorio_e_recusado() {
        let s = parse(Some(
            "read:repository:bitbucket, read:pullrequest:bitbucket, read:user:bitbucket, write:repository:bitbucket",
        ))
        .unwrap();
        let c = check(&s);
        assert!(!c.ok());
        assert_eq!(c.forbidden, vec!["write:repository:bitbucket"]);
        assert!(c.missing.is_empty());
    }

    #[test]
    fn comentar_no_pr_e_aceito() {
        let s = parse(Some(
            "read:repository:bitbucket, read:pullrequest:bitbucket, read:user:bitbucket, write:pullrequest:bitbucket",
        ))
        .unwrap();
        assert!(check(&s).ok());
        assert!(can_comment(&s));
        assert!(!can_comment(&parse(Some("read:pullrequest:bitbucket")).unwrap()));
    }

    #[test]
    fn admin_e_delete_tambem_sao_recusados() {
        let c = check(&parse(Some("admin:repository:bitbucket delete:repository:bitbucket")).unwrap());
        assert_eq!(c.forbidden.len(), 2);
        assert_eq!(c.missing.len(), 3);
    }

    #[test]
    fn falta_escopo_obrigatorio() {
        let c = check(&parse(Some("read:pullrequest:bitbucket")).unwrap());
        assert_eq!(c.missing, vec!["read:repository", "read:user"]);
        assert!(c.forbidden.is_empty());
    }

    #[test]
    fn aceita_escopo_sem_sufixo() {
        assert!(check(&parse(Some("read:pullrequest,read:repository,read:user")).unwrap()).ok());
    }
}
