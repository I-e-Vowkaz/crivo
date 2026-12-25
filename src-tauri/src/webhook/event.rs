//! Leitura dos eventos de PR e de comentário do Bitbucket Cloud e do GitHub.
//!
//! Cada provedor vira o mesmo `Event`; daqui em diante o `serve` não sabe de qual veio. Evento
//! novo: uma variante aqui e o tratamento dela no `serve::dispatch`.

use serde_json::Value;

use crate::cleanup::PrState;
use crate::hosting::outgoing::CommentRef;
use crate::hosting::{Kind, RepoRef};

#[derive(Debug, Clone, PartialEq)]
pub struct PrEvent {
    pub repo: RepoRef,
    pub pr: i64,
    pub title: String,
    pub branch: String,
    pub source_sha: String,
    pub draft: bool,
    pub open: bool,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommentEvent {
    pub at: CommentRef,
    /// Ids de quem comentou (Bitbucket: uuid e account id; GitHub: login).
    pub author_ids: Vec<String>,
    pub text: String,
}

/// PR mesclado ou recusado.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedEvent {
    pub repo: RepoRef,
    pub pr: i64,
    pub state: PrState,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    PrChanged(PrEvent),
    PrClosed(ClosedEvent),
    Comment(CommentEvent),
}

impl Event {
    pub fn repo(&self) -> &RepoRef {
        match self {
            Event::PrChanged(e) => &e.repo,
            Event::PrClosed(e) => &e.repo,
            Event::Comment(e) => &e.at.repo,
        }
    }

    pub fn set_repo(&mut self, repo: RepoRef) {
        match self {
            Event::PrChanged(e) => e.repo = repo,
            Event::PrClosed(e) => e.repo = repo,
            Event::Comment(e) => e.at.repo = repo,
        }
    }
}

fn str_at<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    v.pointer(path)?.as_str()
}

fn int_at(v: &Value, path: &str) -> Option<i64> {
    v.pointer(path)?.as_i64()
}

fn need_str(v: &Value, path: &str) -> Result<String, String> {
    str_at(v, path).map(str::to_owned).ok_or_else(|| format!("campo ausente: {path}"))
}

fn need_int(v: &Value, path: &str) -> Result<i64, String> {
    int_at(v, path).ok_or_else(|| format!("campo ausente: {path}"))
}

/// Lê o corpo de um webhook. `Ok(None)` para evento que não interessa; `Err` para JSON inválido
/// ou campo obrigatório ausente. Quem chama confere se o repositório é monitorado.
pub fn parse(kind: Kind, event_key: &str, body: &[u8]) -> Result<Option<Event>, String> {
    let wanted = match kind {
        Kind::Bitbucket => matches!(
            event_key,
            "pullrequest:created" | "pullrequest:updated" | "pullrequest:comment_created" | "pullrequest:fulfilled" | "pullrequest:rejected"
        ),
        Kind::Github => matches!(event_key, "pull_request" | "issue_comment" | "pull_request_review_comment"),
    };
    if !wanted {
        return Ok(None);
    }
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("JSON inválido: {e}"))?;
    let full_name = need_str(&v, "/repository/full_name")?;
    let (owner, slug) = full_name.split_once('/').ok_or("repository.full_name sem dono")?;
    let repo = RepoRef::new(kind.as_str(), owner, slug).map_err(|e| e.to_string())?;
    match kind {
        Kind::Bitbucket => bitbucket(event_key, &v, repo),
        Kind::Github => github(event_key, &v, repo),
    }
}

fn bitbucket(event_key: &str, v: &Value, repo: RepoRef) -> Result<Option<Event>, String> {
    let pr = need_int(v, "/pullrequest/id")?;
    if let "pullrequest:fulfilled" | "pullrequest:rejected" = event_key {
        let state = if event_key == "pullrequest:fulfilled" { PrState::Merged } else { PrState::Declined };
        return Ok(Some(Event::PrClosed(ClosedEvent { repo, pr, state })));
    }
    if event_key == "pullrequest:comment_created" {
        // app e bot da equipe não são `user`: dois bots responderiam um ao outro sem fim
        if str_at(v, "/comment/user/type").is_some_and(|t| t != "user") {
            return Ok(None);
        }
        let ids = [Some(need_str(v, "/comment/user/uuid")?), str_at(v, "/comment/user/account_id").map(str::to_owned)];
        return Ok(Some(Event::Comment(CommentEvent {
            at: CommentRef {
                repo,
                pr,
                id: need_int(v, "/comment/id")?,
                parent: int_at(v, "/comment/parent/id"),
                on_diff: v.pointer("/comment/inline").is_some_and(|i| !i.is_null()),
                author: None,
            },
            author_ids: ids.into_iter().flatten().collect(),
            text: str_at(v, "/comment/content/raw").unwrap_or("").to_owned(),
        })));
    }
    Ok(Some(Event::PrChanged(PrEvent {
        repo,
        pr,
        title: str_at(v, "/pullrequest/title").unwrap_or("").to_owned(),
        branch: need_str(v, "/pullrequest/source/branch/name")?,
        source_sha: need_str(v, "/pullrequest/source/commit/hash")?,
        draft: v["pullrequest"]["draft"].as_bool().unwrap_or(false),
        open: str_at(v, "/pullrequest/state") == Some("OPEN"),
        created: event_key == "pullrequest:created",
    })))
}

/// Quem comenta num repositório público pode ser qualquer pessoa; só quem tem vínculo com ele
/// gasta uma resposta do Claude. Bot também não: dois bots responderiam um ao outro sem fim.
fn github_can_ask(v: &Value) -> bool {
    crate::github::is_member(str_at(v, "/comment/author_association"))
        && str_at(v, "/comment/user/type") != Some("Bot")
}

fn github(event_key: &str, v: &Value, repo: RepoRef) -> Result<Option<Event>, String> {
    let action = str_at(v, "/action").unwrap_or("");
    if event_key == "pull_request" {
        if action == "closed" {
            let state = if v["pull_request"]["merged"] == true { PrState::Merged } else { PrState::Declined };
            return Ok(Some(Event::PrClosed(ClosedEvent { repo, pr: need_int(v, "/pull_request/number")?, state })));
        }
        // `edited`, `labeled`, `review_requested`...: o código não mudou
        if !matches!(action, "opened" | "reopened" | "ready_for_review" | "synchronize") {
            return Ok(None);
        }
        return Ok(Some(Event::PrChanged(PrEvent {
            repo,
            pr: need_int(v, "/pull_request/number")?,
            title: str_at(v, "/pull_request/title").unwrap_or("").to_owned(),
            branch: need_str(v, "/pull_request/head/ref")?,
            source_sha: need_str(v, "/pull_request/head/sha")?,
            draft: v["pull_request"]["draft"].as_bool().unwrap_or(false),
            open: str_at(v, "/pull_request/state") == Some("open"),
            created: action != "synchronize",
        })));
    }
    if action != "created" || !github_can_ask(v) {
        return Ok(None);
    }
    let on_diff = event_key == "pull_request_review_comment";
    let pr = if on_diff {
        need_int(v, "/pull_request/number")?
    } else if v.pointer("/issue/pull_request").is_some() {
        need_int(v, "/issue/number")?
    } else {
        return Ok(None); // comentário em issue, não em PR
    };
    let login = need_str(v, "/comment/user/login")?;
    Ok(Some(Event::Comment(CommentEvent {
        at: CommentRef {
            repo,
            pr,
            id: need_int(v, "/comment/id")?,
            parent: int_at(v, "/comment/in_reply_to_id"),
            on_diff,
            author: Some(login.clone()),
        },
        author_ids: vec![login],
        text: str_at(v, "/comment/body").unwrap_or("").to_owned(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bb(key: &str, body: Value) -> Result<Option<Event>, String> {
        parse(Kind::Bitbucket, key, body.to_string().as_bytes())
    }

    fn gh(key: &str, body: Value) -> Result<Option<Event>, String> {
        parse(Kind::Github, key, body.to_string().as_bytes())
    }

    fn pr(e: Result<Option<Event>, String>) -> PrEvent {
        match e.unwrap() {
            Some(Event::PrChanged(p)) => p,
            o => panic!("esperava PrChanged, veio {o:?}"),
        }
    }

    fn comment(e: Result<Option<Event>, String>) -> CommentEvent {
        match e.unwrap() {
            Some(Event::Comment(c)) => c,
            o => panic!("esperava Comment, veio {o:?}"),
        }
    }

    fn bb_pr(state: &str, draft: Option<bool>) -> Value {
        let mut v = json!({
            "pullrequest": {"id": 12, "title": "PROJ-1 algo", "state": state,
                "source": {"branch": {"name": "PROJ-1"}, "commit": {"hash": "abc123"}}},
            "repository": {"name": "Acme Back", "full_name": "acme/acme-back"}
        });
        if let Some(d) = draft {
            v["pullrequest"]["draft"] = json!(d);
        }
        v
    }

    #[test]
    fn pr_mesclado_ou_recusado() {
        let state = |e: Result<Option<Event>, String>| match e.unwrap() {
            Some(Event::PrClosed(c)) => (c.pr, c.state),
            o => panic!("esperava PrClosed, veio {o:?}"),
        };
        assert_eq!(state(bb("pullrequest:fulfilled", bb_pr("MERGED", None))), (12, PrState::Merged));
        assert_eq!(state(bb("pullrequest:rejected", bb_pr("DECLINED", None))), (12, PrState::Declined));
        let gh_pr = |merged: bool| {
            json!({"action": "closed", "repository": {"full_name": "acme/app"}, "pull_request": {"number": 5, "merged": merged}})
        };
        assert_eq!(state(gh("pull_request", gh_pr(true))), (5, PrState::Merged));
        assert_eq!(state(gh("pull_request", gh_pr(false))), (5, PrState::Declined));
    }

    #[test]
    fn bitbucket_pr_criado_e_atualizado() {
        let p = pr(bb("pullrequest:created", bb_pr("OPEN", None)));
        assert_eq!(p.repo, RepoRef::new("bitbucket", "acme", "acme-back").unwrap(), "o slug, não o nome de exibição");
        assert_eq!((p.pr, p.title.as_str(), p.branch.as_str(), p.source_sha.as_str()), (12, "PROJ-1 algo", "PROJ-1", "abc123"));
        assert!(p.created && p.open && !p.draft);
        let p = pr(bb("pullrequest:updated", bb_pr("MERGED", Some(true))));
        assert!(!p.created && !p.open && p.draft);
    }

    #[test]
    fn bitbucket_comentario() {
        let mut b = json!({"pullrequest": {"id": 12}, "repository": {"full_name": "acme/acme-back"},
            "comment": {"id": 77, "parent": {"id": 5}, "user": {"uuid": "{u-1}", "account_id": "acc-9"}, "content": {"raw": "oi @bot"}}});
        let c = comment(bb("pullrequest:comment_created", b.clone()));
        assert_eq!((c.at.pr, c.at.id, c.at.parent, c.text.as_str()), (12, 77, Some(5), "oi @bot"));
        assert_eq!(c.author_ids, vec!["{u-1}", "acc-9"]);
        b["comment"]["user"]["type"] = json!("AppUser");
        assert_eq!(bb("pullrequest:comment_created", b.clone()).unwrap(), None, "bot");
        b["comment"] = json!({"id": 78, "user": {"uuid": "{u-1}"}});
        let c = comment(bb("pullrequest:comment_created", b));
        assert_eq!((c.at.parent, c.author_ids.len()), (None, 1));
    }

    fn gh_pr(action: &str) -> Value {
        json!({"action": action, "repository": {"full_name": "acme/app"},
            "pull_request": {"number": 7, "title": "t", "state": "open", "draft": false, "head": {"ref": "PROJ-1", "sha": "abc"}}})
    }

    #[test]
    fn github_pr() {
        let p = pr(gh("pull_request", gh_pr("opened")));
        assert_eq!(p.repo.label(p.pr), "acme/app#7");
        assert!(p.created && p.open && !p.draft);
        assert!(!pr(gh("pull_request", gh_pr("synchronize"))).created);
        assert!(pr(gh("pull_request", gh_pr("ready_for_review"))).open);
        for a in ["edited", "labeled", "review_requested"] {
            assert_eq!(gh("pull_request", gh_pr(a)).unwrap(), None, "{a}");
        }
    }

    fn gh_comment(assoc: &str, kind: &str) -> Value {
        json!({"action": "created", "repository": {"full_name": "acme/app"},
            "issue": {"number": 7, "pull_request": {}}, "pull_request": {"number": 7},
            "comment": {"id": 50, "in_reply_to_id": 40, "body": "@bot oi", "author_association": assoc,
                "user": {"login": "ana", "type": kind}}})
    }

    #[test]
    fn github_comentario_no_diff_e_na_conversa() {
        let c = comment(gh("pull_request_review_comment", gh_comment("MEMBER", "User")));
        assert_eq!((c.at.pr, c.at.id, c.at.parent, c.at.on_diff), (7, 50, Some(40), true));
        assert_eq!((c.author_ids, c.at.author.as_deref()), (vec!["ana".to_owned()], Some("ana")));
        let mut b = gh_comment("OWNER", "User");
        b["comment"]["in_reply_to_id"] = Value::Null;
        let c = comment(gh("issue_comment", b.clone()));
        assert!(!c.at.on_diff && c.at.parent.is_none());
        b["issue"] = json!({"number": 7});
        assert_eq!(gh("issue_comment", b).unwrap(), None, "issue comum");
    }

    #[test]
    fn github_so_responde_a_quem_tem_vinculo_e_nao_e_bot() {
        for (assoc, kind) in [("NONE", "User"), ("CONTRIBUTOR", "User"), ("FIRST_TIMER", "User"), ("MEMBER", "Bot")] {
            assert_eq!(gh("issue_comment", gh_comment(assoc, kind)).unwrap(), None, "{assoc} {kind}");
        }
        let mut b = gh_comment("MEMBER", "User");
        b["action"] = json!("edited");
        assert_eq!(gh("issue_comment", b).unwrap(), None);
    }

    #[test]
    fn evento_de_outro_tipo_vira_none_e_corpo_ruim_e_erro() {
        assert_eq!(parse(Kind::Bitbucket, "repo:push", b"{}").unwrap(), None);
        assert_eq!(parse(Kind::Github, "ping", b"{}").unwrap(), None);
        assert_eq!(parse(Kind::Github, "pullrequest:created", b"{}").unwrap(), None);
        assert!(parse(Kind::Bitbucket, "pullrequest:created", b"{nao").is_err());
        let mut b = bb_pr("OPEN", None);
        b["repository"]["full_name"] = json!("acme/../x");
        assert!(bb("pullrequest:created", b).is_err(), "nome que sairia da pasta");
    }
}
