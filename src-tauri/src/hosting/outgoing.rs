//! O que o Crivo escreve num PR: os achados de um review e a resposta a um comentário.
//!
//! Bitbucket: um comentário por achado (inline quando a linha está no diff). GitHub: um review só,
//! com um comentário por linha e o que ficou fora do diff no corpo.

use std::collections::BTreeSet;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use super::{Kind, Provider, RepoRef};
use crate::bitbucket::{client::Client, scopes};
use crate::error::{AppError, AppResult};

/// Achado pronto para sair: o texto e onde ele se prende no diff.
#[derive(Debug, Clone, PartialEq)]
pub struct OutComment {
    pub seq: i64,
    pub body: String,
    /// `(arquivo, linha)` do lado novo do diff; sem ele, comentário geral.
    pub anchor: Option<(String, i64)>,
}

/// Achado publicado.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Posted {
    pub seq: i64,
    pub remote_id: String,
    pub url: Option<String>,
    pub inline: bool,
}

/// O usuário do token: os ids que o identificam nos eventos e nas menções.
#[derive(Debug, Clone, PartialEq)]
pub struct Me {
    /// Bitbucket: uuid (sem chaves) e account id. GitHub: login. Em minúsculas.
    pub ids: Vec<String>,
}

/// Id para comparar: sem espaços nem chaves (o Bitbucket manda `{uuid}`), em minúsculas.
pub fn bare_id(id: &str) -> String {
    id.trim().trim_matches(|c| c == '{' || c == '}').to_ascii_lowercase()
}

/// Caractere que continua um id (uuid, account id `557058:...` ou login).
fn id_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | ':')
}

impl Me {
    pub fn new<'a>(ids: impl IntoIterator<Item = &'a str>) -> Me {
        Me { ids: ids.into_iter().map(bare_id).filter(|s| !s.is_empty()).collect() }
    }

    /// Algum dos `ids` é meu?
    pub fn is(&self, ids: &[String]) -> bool {
        ids.iter().any(|i| self.ids.contains(&bare_id(i)))
    }

    /// O texto me cita pelo id inteiro (não como pedaço de um id mais longo). No GitHub a citação
    /// é `@login`: o login solto pode ser uma palavra comum.
    pub fn mentioned_in(&self, kind: Kind, text: &str) -> bool {
        let text = text.to_ascii_lowercase();
        self.ids.iter().any(|id| {
            let id = match kind {
                Kind::Bitbucket => id.clone(),
                Kind::Github => format!("@{id}"),
            };
            text.match_indices(&id).any(|(i, _)| {
                let before = text[..i].chars().next_back();
                let after = text[i + id.len()..].chars().next();
                !before.is_some_and(id_char) && !after.is_some_and(id_char)
            })
        })
    }
}

/// Comentário a que o agente responde.
#[derive(Debug, Clone, PartialEq)]
pub struct CommentRef {
    pub repo: RepoRef,
    pub pr: i64,
    pub id: i64,
    /// Bitbucket: o comentário respondido. GitHub: o primeiro da thread do diff.
    pub parent: Option<i64>,
    /// GitHub: comentário preso ao diff (tem thread própria); o da conversa do PR, não.
    pub on_diff: bool,
    /// Nome para citar na resposta quando não há thread (GitHub).
    pub author: Option<String>,
}

impl CommentRef {
    /// Chave para não responder duas vezes. No GitHub os ids da conversa e do diff são de
    /// sequências diferentes: os da conversa ficam negativos, como em `github::open_threads`.
    pub fn key(&self) -> i64 {
        if self.repo.kind == Kind::Github && !self.on_diff { -self.id } else { self.id }
    }
}

/// O token salvo pode comentar no PR? No Bitbucket, pelos escopos da última validação; no GitHub
/// quem diz é a API.
pub fn ensure_can_comment(conn: &Connection, kind: Kind) -> AppResult<()> {
    if kind != Kind::Bitbucket {
        return Ok(());
    }
    let scopes_json: Option<String> =
        conn.query_row("SELECT scopes_json FROM credentials WHERE kind = 'bitbucket'", [], |r| r.get(0)).unwrap_or(None);
    let granted: Vec<String> = scopes_json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    if scopes::can_comment(&granted) {
        return Ok(());
    }
    Err(AppError::Invalid(
        "o token salvo não tem o escopo write:pullrequest: crie um API token com ele, salve nas Configurações \
         (ou rode `pr-review-orchestrator configure`) e valide"
            .into(),
    ))
}

fn comment_id(v: &Value) -> AppResult<i64> {
    v.get("id").and_then(Value::as_i64).ok_or_else(|| AppError::Invalid("o provedor não devolveu o id do comentário".into()))
}

/// Cria o comentário no PR do Bitbucket. Inline com `to = line`; se a âncora for recusada (HTTP
/// 400: o PR andou), repete como comentário geral.
async fn bitbucket_comment(client: &Client, repo: &RepoRef, pr: i64, c: &OutComment) -> AppResult<Posted> {
    let path = format!("/repositories/{}/{}/pullrequests/{pr}/comments", repo.owner, repo.slug);
    let posted = |v: &Value, inline| -> AppResult<Posted> {
        Ok(Posted {
            seq: c.seq,
            remote_id: comment_id(v)?.to_string(),
            url: v.pointer("/links/html/href").and_then(Value::as_str).map(str::to_owned),
            inline,
        })
    };
    if let Some((file, line)) = c.anchor.as_ref().filter(|(_, l)| *l > 0) {
        let payload = json!({"content": {"raw": c.body}, "inline": {"path": file, "to": line}});
        match client.post_json::<Value>(&path, &payload).await {
            Ok(r) => return posted(&r.body, true),
            Err(e) if e.to_string().contains("HTTP 400") => {}
            Err(e) => return Err(e),
        }
    }
    let r = client.post_json::<Value>(&path, &json!({"content": {"raw": c.body}})).await?;
    posted(&r.body, false)
}

/// Corpo e comentários de linha de um review do GitHub. `all_in_body`: nada preso à linha.
fn github_review(intro: &str, marker: &str, items: &[OutComment], all_in_body: bool) -> (String, Vec<Value>, BTreeSet<i64>) {
    let mut inline = Vec::new();
    let mut seqs = BTreeSet::new();
    let mut parts = vec![intro.to_owned()];
    for c in items {
        match &c.anchor {
            Some((file, line)) if *line > 0 && !all_in_body => {
                inline.push(json!({"path": file, "line": line, "side": "RIGHT", "body": c.body}));
                seqs.insert(c.seq);
            }
            _ => parts.push(c.body.clone()),
        }
    }
    parts.push(marker.to_owned());
    (parts.join("\n\n"), inline, seqs)
}

impl Provider {
    /// Publica os achados no PR. Cada item sai com o próprio resultado: um que falha não impede
    /// os outros (no GitHub vão todos num review só, então falham ou saem juntos).
    /// `on_posted` grava cada item assim que ele sai, para uma falha no meio não repetir o resto.
    pub async fn post_findings(
        &self,
        repo: &RepoRef,
        number: i64,
        sha: &str,
        run_id: &str,
        items: &[OutComment],
        request_changes: bool,
        mut on_posted: impl FnMut(&Posted) -> AppResult<()>,
    ) -> AppResult<Vec<(i64, Result<Posted, String>)>> {
        if request_changes && !repo.kind.can_request_changes() {
            return Err(AppError::Invalid(format!("o Crivo não pede mudanças no {}, só comenta", repo.kind.name())));
        }
        let mut out = Vec::new();
        match self {
            Provider::Bitbucket(s) => {
                for c in items {
                    let r = match bitbucket_comment(&s.client, repo, number, c).await {
                        Ok(p) => {
                            on_posted(&p)?;
                            Ok(p)
                        }
                        Err(e) => Err(e.to_string()),
                    };
                    out.push((c.seq, r));
                }
            }
            Provider::Github(_) => {
                let list = items.iter().map(|c| c.seq.to_string()).collect::<Vec<_>>().join(",");
                let marker = format!("<!-- crivo:{run_id}:{list} -->");
                let intro = format!("Review do Crivo (execução {run_id}).");
                let (body, inline, mut on_line) = github_review(&intro, &marker, items, false);
                let (remote, url) = match self.publish(repo, number, sha, &body, &marker, &inline, request_changes).await {
                    // linha que o GitHub não aceita no diff derruba o review inteiro, sem gravar
                    // nada: vai tudo no corpo
                    Err(e) if !inline.is_empty() && e.to_string().contains("HTTP 422") => {
                        let (body, inline, none) = github_review(&intro, &marker, items, true);
                        on_line = none;
                        self.publish(repo, number, sha, &body, &marker, &inline, request_changes).await?
                    }
                    other => other?,
                };
                for c in items {
                    let p = Posted { seq: c.seq, remote_id: remote.clone(), url: url.clone(), inline: on_line.contains(&c.seq) };
                    on_posted(&p)?;
                    out.push((c.seq, Ok(p)));
                }
            }
        }
        Ok(out)
    }

    /// Quem é o dono do token (o agente).
    pub async fn whoami(&self) -> AppResult<Me> {
        let me = match self {
            Provider::Bitbucket(s) => {
                let v = s.client.get_json::<Value>("/user", &[("fields", "uuid,account_id")]).await?.body;
                let get = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
                if bare_id(&get("uuid")).is_empty() {
                    return Err(AppError::Invalid("o Bitbucket não devolveu o uuid do usuário do token".into()));
                }
                Me::new([get("uuid").as_str(), get("account_id").as_str()])
            }
            Provider::Github(s) => {
                let u: crate::github::User = s.api.get("/user").await?;
                Me::new([u.login.as_str()])
            }
        };
        if me.ids.is_empty() {
            return Err(AppError::Invalid("o provedor não disse quem é o usuário do token".into()));
        }
        Ok(me)
    }

    /// O agente pode responder a quem comenta neste repositório? O GitHub diz no evento se a pessoa
    /// é membro (`github_can_ask`); o Bitbucket não diz, e os escopos do token não deixam perguntar.
    /// Lá, só em repositório privado, onde quem comenta já tem acesso.
    pub async fn answers_in(&self, repo: &RepoRef) -> bool {
        match self {
            Provider::Bitbucket(s) => s.is_private(&repo.slug).await,
            Provider::Github(_) => true,
        }
    }

    /// O comentário a que `c` responde é meu? Sem `parent`, não.
    pub async fn parent_is_mine(&self, c: &CommentRef, me: &Me) -> AppResult<bool> {
        let Some(parent) = c.parent else { return Ok(false) };
        let (owner, slug, pr) = (&c.repo.owner, &c.repo.slug, c.pr);
        let author = match self {
            Provider::Bitbucket(s) => {
                let path = format!("/repositories/{owner}/{slug}/pullrequests/{pr}/comments/{parent}");
                let v = s.client.get_json::<Value>(&path, &[("fields", "user.uuid")]).await?.body;
                v.pointer("/user/uuid").and_then(Value::as_str).map(str::to_owned)
            }
            Provider::Github(s) => {
                let v: Value = s.api.get(&format!("/repos/{owner}/{slug}/pulls/comments/{parent}")).await?;
                v.pointer("/user/login").and_then(Value::as_str).map(str::to_owned)
            }
        };
        Ok(author.is_some_and(|a| me.is(&[a])))
    }

    /// Responde ao comentário, uma tentativa só: o provedor pode ter gravado antes de a resposta
    /// se perder.
    pub async fn reply(&self, c: &CommentRef, text: &str) -> AppResult<()> {
        let (owner, slug, pr) = (&c.repo.owner, &c.repo.slug, c.pr);
        match self {
            Provider::Bitbucket(s) => {
                let body = json!({"content": {"raw": text}, "parent": {"id": c.id}});
                s.client.post_json::<Value>(&format!("/repositories/{owner}/{slug}/pullrequests/{pr}/comments"), &body).await?;
            }
            Provider::Github(s) => {
                let (path, text) = if c.on_diff {
                    // a API só responde ao primeiro comentário da thread
                    let root = c.parent.unwrap_or(c.id);
                    (format!("/repos/{owner}/{slug}/pulls/{pr}/comments/{root}/replies"), text.to_owned())
                } else {
                    let to = c.author.as_deref().map(|a| format!("@{a} ")).unwrap_or_default();
                    (format!("/repos/{owner}/{slug}/issues/{pr}/comments"), format!("{to}{text}"))
                };
                s.api.request::<Value>(reqwest::Method::POST, &path, Some(&json!({"body": text}))).await?;
            }
        }
        Ok(())
    }

    /// O token em uso, para mascarar no que sai. O do `gh` não fica no cofre.
    pub fn token(&self) -> Option<&str> {
        match self {
            Provider::Bitbucket(_) => None,
            Provider::Github(s) => Some(&s.token),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitbucket::client::testserver::{Canned, Server, ok, start};
    use crate::github::Api;
    use crate::hosting::provider::{BitbucketSession, GithubSession};

    fn bb(srv: &Server) -> Provider {
        let client = Client::with_base(&srv.base, "eu@empresa.com", "tok-secreto-123456").unwrap();
        Provider::Bitbucket(BitbucketSession { client, workspace: "acme".into() })
    }

    fn gh(srv: &Server) -> Provider {
        Provider::Github(GithubSession { api: Api::with_base(&srv.base, "tok-gh".into()).unwrap(), token: "tok-gh".into() })
    }

    fn repo(p: &str) -> RepoRef {
        RepoRef::new(p, "acme", "app").unwrap()
    }

    fn item(seq: i64, anchor: Option<(&str, i64)>) -> OutComment {
        OutComment { seq, body: format!("corpo {seq}"), anchor: anchor.map(|(f, l)| (f.to_owned(), l)) }
    }

    fn status(status: u16) -> Canned {
        Canned { status, headers: vec![], body: r#"{"error":"x"}"#.into() }
    }

    #[tokio::test]
    async fn bitbucket_comenta_inline_e_cai_para_o_geral() {
        let srv = start(vec![ok(r#"{"id":77,"links":{"html":{"href":"https://bb/77"}}}"#), status(400), ok(r#"{"id":78}"#)]);
        let mut saved = Vec::new();
        let items = [item(1, Some(("a.php", 4))), item(2, Some(("b.php", 9)))];
        let out = bb(&srv)
            .post_findings(&repo("bitbucket"), 12, "sha", "r1", &items, false, |p| {
                saved.push((p.seq, p.inline));
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(saved, vec![(1, true), (2, false)]);
        assert_eq!(out[0].1.as_ref().unwrap().url.as_deref(), Some("https://bb/77"));
        let reqs = srv.requests.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].starts_with("POST /2.0/repositories/acme/app/pullrequests/12/comments "), "{}", reqs[0]);
    }

    #[tokio::test]
    async fn bitbucket_falha_de_um_nao_impede_o_outro_nem_repete() {
        let srv = start(vec![status(403), ok(r#"{"id":5}"#)]);
        let out = bb(&srv).post_findings(&repo("bitbucket"), 1, "s", "r1", &[item(1, None), item(2, None)], false, |_| Ok(())).await.unwrap();
        assert!(out[0].1.as_ref().unwrap_err().contains("write:pullrequest"));
        assert!(out[1].1.is_ok());
        assert_eq!(srv.requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn bitbucket_nao_pede_mudancas() {
        let srv = start(vec![]);
        let err = bb(&srv).post_findings(&repo("bitbucket"), 1, "s", "r1", &[item(1, None)], true, |_| Ok(())).await.unwrap_err();
        assert!(err.to_string().contains("só comenta"), "{err}");
        assert!(srv.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn github_publica_um_review_e_poe_no_corpo_quando_a_linha_e_recusada() {
        let pr = r#"{"state":"open","head":{"sha":"abc"}}"#;
        let user = r#"{"login":"bot","id":1}"#;
        let srv = start(vec![
            ok(pr), ok(user), ok("[]"), status(422),
            ok(pr), ok(user), ok("[]"), ok(r#"{"id":9,"html_url":"https://gh/9"}"#),
        ]);
        let items = [item(1, Some(("a.php", 4))), item(2, None)];
        let out = gh(&srv).post_findings(&repo("github"), 7, "abc", "r1", &items, false, |_| Ok(())).await.unwrap();
        assert!(out.iter().all(|(_, r)| r.as_ref().is_ok_and(|p| !p.inline && p.remote_id == "9")));
        let reqs = srv.requests.lock().unwrap();
        assert!(reqs[3].contains(r#""line":4"#) && reqs[3].contains(r#""event":"COMMENT""#), "{}", reqs[3]);
        assert!(reqs[7].contains("corpo 1") && !reqs[7].contains(r#""line":4"#), "{}", reqs[7]);
    }

    #[tokio::test]
    async fn github_responde_na_thread_do_diff_e_na_conversa() {
        let srv = start(vec![ok(r#"{"id":1}"#), ok(r#"{"id":2}"#)]);
        let mut c = CommentRef { repo: repo("github"), pr: 7, id: 50, parent: Some(40), on_diff: true, author: Some("ana".into()) };
        gh(&srv).reply(&c, "oi").await.unwrap();
        assert_eq!(c.key(), 50);
        c.on_diff = false;
        gh(&srv).reply(&c, "oi").await.unwrap();
        assert_eq!(c.key(), -50);
        let reqs = srv.requests.lock().unwrap();
        assert!(reqs[0].contains("/repos/acme/app/pulls/7/comments/40/replies "), "{}", reqs[0]);
        assert!(reqs[1].contains("/repos/acme/app/issues/7/comments ") && reqs[1].contains("@ana oi"), "{}", reqs[1]);
    }

    #[test]
    fn mencao_so_com_o_id_inteiro() {
        let me = Me::new(["{AAAA-1}", "557058:abc"]);
        assert!(me.mentioned_in(Kind::Bitbucket, "oi @{aaaa-1} veja"));
        assert!(me.mentioned_in(Kind::Bitbucket, "@{557058:ABC}"));
        assert!(!me.mentioned_in(Kind::Bitbucket, "aaaa-12"));
        let bot = Me::new(["review"]);
        assert!(bot.mentioned_in(Kind::Github, "Oi, @Review!"));
        assert!(!bot.mentioned_in(Kind::Github, "este review ficou bom"));
        assert!(!bot.mentioned_in(Kind::Github, "@review-bot"));
        assert!(me.is(&["{aaaa-1}".into()]) && !me.is(&["".into()]));
    }

    #[test]
    fn escopo_do_bitbucket_decide_se_comenta() {
        let conn = crate::db::open_in_memory().unwrap();
        assert!(ensure_can_comment(&conn, Kind::Bitbucket).unwrap_err().to_string().contains("write:pullrequest"));
        assert!(ensure_can_comment(&conn, Kind::Github).is_ok());
        conn.execute(
            "INSERT INTO credentials (kind, keyring_service, keyring_account, scopes_json) VALUES ('bitbucket','s','a',?1)",
            [r#"["write:pullrequest:bitbucket"]"#],
        )
        .unwrap();
        assert!(ensure_can_comment(&conn, Kind::Bitbucket).is_ok());
    }
}
