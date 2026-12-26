//! Bitbucket Cloud: cliente, escopos do token e validação da conta.

pub mod client;
pub mod comments;
pub mod scopes;
pub mod sync;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::db;
use crate::error::{AppError, AppResult};
use client::Client;
use scopes::ScopeCheck;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct User {
    pub uuid: String,
    pub display_name: String,
    #[serde(default)]
    pub account_id: Option<String>,
}

/// O que a UI mostra da conta conectada. Nunca contém o token.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Account {
    pub user: User,
    pub scopes: Vec<String>,
    pub workspace: String,
    /// Repositórios que o token enxerga no workspace (`size` da listagem).
    pub workspace_repos: Option<u64>,
    pub validated_at: Option<String>,
}

/// Confere o token contra a API: só leitura, com os três escopos que o app usa.
/// Não grava nada: quem chama decide se salva.
pub async fn validate(client: &Client, workspace: &str) -> AppResult<Account> {
    let r = client.get_json::<User>("/user", &[]).await?;
    let header = r.headers.get("x-oauth-scopes").and_then(|v| v.to_str().ok());
    let Some(scopes) = scopes::parse(header) else {
        return Err(AppError::Invalid(
            "o Bitbucket não informou os escopos deste token (header X-Oauth-Scopes), então não dá para \
             garantir que ele não tem permissões demais. Crie um API token com escopos: read:pullrequest, read:repository e read:user (e write:pullrequest, se quiser publicar comentários no PR)"
                .into(),
        ));
    };
    let check = scopes::check(&scopes);
    if !check.ok() {
        return Err(AppError::Invalid(scope_error(&check)));
    }

    let ws: serde_json::Value = client
        .get_json(&format!("/repositories/{workspace}"), &[("pagelen", "1"), ("fields", "size")])
        .await
        .map_err(|e| AppError::Invalid(format!("o token não acessa o workspace {workspace:?}: {e}")))?
        .body;

    Ok(Account {
        user: r.body,
        scopes,
        workspace: workspace.to_owned(),
        workspace_repos: ws.get("size").and_then(|v| v.as_u64()),
        validated_at: None,
    })
}

/// Repositório do workspace, para a tela de configuração escolher os monitorados.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RepoInfo {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub updated_on: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RepoPage {
    #[serde(default)]
    values: Vec<RepoInfo>,
    next: Option<String>,
}

/// Todos os repositórios que o token enxerga no workspace, do mais recente para o mais antigo.
pub async fn list_repos(client: &Client, workspace: &str) -> AppResult<Vec<RepoInfo>> {
    let mut out = Vec::new();
    let mut page: RepoPage = client
        .get_json(
            &format!("/repositories/{workspace}"),
            &[("pagelen", "100"), ("sort", "-updated_on"), ("fields", "next,values.slug,values.name,values.updated_on")],
        )
        .await
        .map_err(|e| AppError::Invalid(format!("não consegui listar os repositórios de {workspace:?}: {e}")))?
        .body;
    loop {
        out.append(&mut page.values);
        let Some(next) = page.next.take() else { break };
        page = client.get_json(&next, &[]).await?.body;
    }
    Ok(out)
}

fn scope_error(c: &ScopeCheck) -> String {
    let mut parts = Vec::new();
    if !c.forbidden.is_empty() {
        parts.push(format!(
            "o token tem permissões além das que o app usa ({}); o app só aceita leitura e write:pullrequest (comentar no PR)",
            c.forbidden.join(", ")
        ));
    }
    if !c.missing.is_empty() {
        parts.push(format!("faltam os escopos {}", c.missing.join(", ")));
    }
    format!("{}. Crie um API token só com read:pullrequest, read:repository e read:user (mais write:pullrequest para comentar no PR)", parts.join("; "))
}

/// Email e workspace salvos nas configurações; erro claro se faltarem.
pub fn account_settings(conn: &Connection) -> AppResult<(String, String)> {
    let get = |k: &str| -> AppResult<String> {
        Ok(db::get_setting(conn, k)?.and_then(|v| v.as_str().map(str::trim).map(str::to_owned)).unwrap_or_default())
    };
    let (email, workspace) = (get("bitbucket.email")?, get("bitbucket.workspace")?);
    if !email.contains('@') {
        return Err(AppError::Invalid("preencha e salve o email da conta Atlassian".into()));
    }
    let ws_ok = !workspace.is_empty()
        && workspace.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ws_ok {
        return Err(AppError::Invalid("preencha e salve o workspace (ex.: acme)".into()));
    }
    Ok((email, workspace))
}

/// Grava o resultado da validação: escopos e data na credencial, conta nas configurações.
pub fn record_validation(conn: &Connection, account: &Account) -> AppResult<Account> {
    let n = conn.execute(
        "UPDATE credentials SET scopes_json = ?1, validated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE kind = 'bitbucket'",
        params![serde_json::to_string(&account.scopes)?],
    )?;
    if n == 0 {
        return Err(AppError::Invalid("nenhum token do Bitbucket salvo".into()));
    }
    let validated_at: Option<String> = conn
        .query_row("SELECT validated_at FROM credentials WHERE kind = 'bitbucket'", [], |r| r.get(0))
        .optional()?
        .flatten();
    let saved = Account { validated_at, ..account.clone() };
    db::set_setting(conn, "bitbucket.account", &serde_json::to_value(&saved)?)?;
    Ok(saved)
}

/// Conta validada, se houver e se ainda bater com o token salvo (sem validação = `None`).
pub fn stored_account(conn: &Connection) -> AppResult<Option<Account>> {
    let validated: Option<Option<String>> = conn
        .query_row("SELECT validated_at FROM credentials WHERE kind = 'bitbucket'", [], |r| r.get(0))
        .optional()?;
    if !matches!(validated, Some(Some(_))) {
        return Ok(None);
    }
    Ok(db::get_setting(conn, "bitbucket.account")?.map(serde_json::from_value).transpose()?)
}

/// Esquece a conta validada (ao trocar ou remover o token).
pub fn forget_account(conn: &Connection) -> AppResult<()> {
    conn.execute("DELETE FROM settings WHERE key = 'bitbucket.account'", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::client::testserver::{Canned, ok, start};
    use super::*;

    use crate::secrets::{self, MemoryStore, SecretKind};
    use serde_json::json;

    #[test]
    fn erro_de_escopo_diz_o_que_sobra_e_o_que_criar() {
        let scopes = ["read:pullrequest", "read:repository", "read:user", "write:repository:bitbucket"];
        let msg = scope_error(&scopes::check(&scopes.map(String::from)));
        assert!(msg.contains("write:repository:bitbucket"), "{msg}");
        assert!(msg.ends_with("(mais write:pullrequest para comentar no PR)"), "{msg}");
    }

    const USER: &str = r#"{"uuid":"{aa-bb}","display_name":"Fulano","account_id":"123"}"#;
    const READ_SCOPES: &str = "read:repository:bitbucket, read:pullrequest:bitbucket, read:user:bitbucket";

    fn user_resp(scopes: Option<&str>) -> Canned {
        Canned {
            status: 200,
            headers: scopes.map(|s| vec![("X-Oauth-Scopes", s.to_owned())]).unwrap_or_default(),
            body: USER.into(),
        }
    }

    fn client(base: &str) -> Client {
        Client::with_base(base, "eu@empresa.com", "tok-secreto-123456").unwrap()
    }

    #[tokio::test]
    async fn token_so_leitura_valida_usuario_e_workspace() {
        let srv = start(vec![user_resp(Some(READ_SCOPES)), ok(r#"{"size":42}"#)]);
        let acc = validate(&client(&srv.base), "acme").await.unwrap();
        assert_eq!(acc.user.uuid, "{aa-bb}");
        assert_eq!(acc.workspace_repos, Some(42));
        let reqs = srv.requests.lock().unwrap();
        assert!(reqs[1].starts_with("GET /2.0/repositories/acme?pagelen=1&fields=size "), "{}", reqs[1]);
    }

    #[tokio::test]
    async fn lista_os_repositorios_do_workspace_com_paginas() {
        let srv = crate::bitbucket::client::testserver::start_with(|base| {
            vec![
                ok(&format!(
                    r#"{{"values":[{{"slug":"acme-back","name":"Acme Back","updated_on":"2026-12-01"}}],"next":"{base}/repositories/acme?page=2"}}"#
                )),
                ok(r#"{"values":[{"slug":"acme-front","name":"Acme Front"}]}"#),
            ]
        });
        let got = list_repos(&client(&srv.base), "acme").await.unwrap();
        assert_eq!(got.iter().map(|r| r.slug.as_str()).collect::<Vec<_>>(), vec!["acme-back", "acme-front"]);
        assert_eq!(got[1].updated_on, None);
        let reqs = srv.requests.lock().unwrap();
        assert!(reqs[0].contains("sort=-updated_on"), "{}", reqs[0]);
        assert!(reqs[1].contains("page=2"), "{}", reqs[1]);
    }

    #[tokio::test]
    async fn token_com_escrita_e_recusado() {
        let srv = start(vec![user_resp(Some(&format!("{READ_SCOPES}, write:repository:bitbucket")))]);
        let err = validate(&client(&srv.base), "acme").await.unwrap_err().to_string();
        assert!(err.contains("além das que o app usa (write:repository:bitbucket)"), "{err}");
    }

    #[tokio::test]
    async fn sem_header_de_escopos_e_recusado() {
        let srv = start(vec![user_resp(None)]);
        let err = validate(&client(&srv.base), "acme").await.unwrap_err().to_string();
        assert!(err.contains("X-Oauth-Scopes"), "{err}");
    }

    #[tokio::test]
    async fn workspace_inacessivel_e_recusado() {
        let srv = start(vec![user_resp(Some(READ_SCOPES)), Canned { status: 404, headers: vec![], body: "{}".into() }]);
        let err = validate(&client(&srv.base), "outro").await.unwrap_err().to_string();
        assert!(err.contains("não acessa o workspace \"outro\""), "{err}");
    }

    #[test]
    fn configuracoes_obrigatorias() {
        let conn = db::open_in_memory().unwrap();
        assert!(account_settings(&conn).unwrap_err().to_string().contains("email"));
        db::set_setting(&conn, "bitbucket.email", &json!("eu@empresa.com")).unwrap();
        assert!(account_settings(&conn).unwrap_err().to_string().contains("workspace"));
        db::set_setting(&conn, "bitbucket.workspace", &json!("start gov")).unwrap();
        assert!(account_settings(&conn).is_err());
        db::set_setting(&conn, "bitbucket.workspace", &json!(" acme ")).unwrap();
        assert_eq!(account_settings(&conn).unwrap(), ("eu@empresa.com".into(), "acme".into()));
    }

    #[test]
    fn registro_da_validacao_e_esquecimento() {
        let conn = db::open_in_memory().unwrap();
        let acc = Account {
            user: serde_json::from_str(USER).unwrap(),
            scopes: vec!["read:user:bitbucket".into()],
            workspace: "acme".into(),
            workspace_repos: Some(3),
            validated_at: None,
        };
        assert!(record_validation(&conn, &acc).is_err(), "sem token salvo não registra");

        secrets::save(&conn, &MemoryStore::default(), SecretKind::Bitbucket, "tok-secreto-123456").unwrap();
        assert_eq!(stored_account(&conn).unwrap(), None, "token salvo mas não validado");
        let saved = record_validation(&conn, &acc).unwrap();
        assert!(saved.validated_at.is_some());
        assert_eq!(stored_account(&conn).unwrap(), Some(saved));

        // salvar outro token zera a validação
        secrets::save(&conn, &MemoryStore::default(), SecretKind::Bitbucket, "outro-token-7890").unwrap();
        assert_eq!(stored_account(&conn).unwrap(), None);
        forget_account(&conn).unwrap();
        assert_eq!(db::get_setting(&conn, "bitbucket.account").unwrap(), None);
    }
}
