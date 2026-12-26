//! Roadmap do próprio Crivo: as issues do repositório com a etiqueta `roadmap`. Leitura pública,
//! sem o token da pessoa. O pedido entra pelo formulário de issues, no navegador.
use serde::{Deserialize, Serialize};

use crate::error::AppResult;
use crate::github::Api;

const REPO: &str = "I-e-Vowkaz/crivo";

#[derive(Deserialize)]
struct Label {
    name: String,
}

#[derive(Deserialize)]
struct Issue {
    number: i64,
    title: String,
    state: String,
    state_reason: Option<String>,
    closed_at: Option<String>,
    #[serde(default)]
    labels: Vec<Label>,
    pull_request: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Serialize)]
pub struct Item {
    number: i64,
    title: String,
    url: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Roadmap {
    now: Vec<Item>,
    next: Vec<Item>,
    done: Vec<Item>,
}

fn group(mut issues: Vec<Issue>) -> Roadmap {
    // a entrega mais recente primeiro; as abertas não têm data e ficam na ordem da API
    issues.sort_by(|a, b| b.closed_at.cmp(&a.closed_at));
    let mut map = Roadmap::default();
    // a API de issues também devolve pull requests
    for i in issues.into_iter().filter(|i| i.pull_request.is_none()) {
        let list = match (i.state.as_str(), i.state_reason.as_deref()) {
            ("open", _) if i.labels.iter().any(|l| l.name == "agora") => &mut map.now,
            ("open", _) => &mut map.next,
            (_, Some("completed")) => &mut map.done,
            _ => continue,
        };
        list.push(Item { number: i.number, title: i.title, url: format!("https://github.com/{REPO}/issues/{}", i.number) });
    }
    map
}

async fn read(api: &Api) -> AppResult<Roadmap> {
    // shortcut: uma página de 100 issues, paginar quando o roadmap passar disso
    Ok(group(api.get(&format!("/repos/{REPO}/issues?labels=roadmap&state=all&per_page=100")).await?))
}

pub async fn load() -> AppResult<Roadmap> {
    read(&Api::new(String::new())?).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitbucket::client::testserver::{ok, start};

    #[tokio::test]
    async fn etiquetas_e_estado_decidem_o_grupo_e_o_token_nao_vai() {
        let issue = |n: i64, state: &str, reason: Option<&str>, closed: Option<&str>, label: &str| {
            serde_json::json!({"number": n, "title": format!("item {n}"), "state": state, "state_reason": reason,
                "closed_at": closed, "labels": [{"name": "roadmap"}, {"name": label}]})
        };
        let mut pr = issue(6, "open", None, None, "agora");
        pr["pull_request"] = serde_json::json!({"url": "x"});
        let body = serde_json::json!([
            issue(1, "open", None, None, "agora"),
            issue(2, "open", Some("reopened"), None, "pedido"),
            issue(3, "closed", Some("completed"), Some("2026-01-01T00:00:00Z"), "agora"),
            issue(4, "closed", Some("completed"), Some("2026-02-01T00:00:00Z"), "pedido"),
            issue(5, "closed", Some("not_planned"), Some("2026-03-01T00:00:00Z"), "pedido"),
            pr,
        ]);
        let srv = start(vec![ok(&body.to_string())]);
        let map = read(&Api::with_base(&srv.base, String::new()).unwrap()).await.unwrap();
        let numbers = |l: &[Item]| l.iter().map(|i| i.number).collect::<Vec<_>>();
        assert_eq!((numbers(&map.now), numbers(&map.next), numbers(&map.done)), (vec![1], vec![2], vec![4, 3]));
        assert_eq!(map.now[0].url, "https://github.com/I-e-Vowkaz/crivo/issues/1");
        let req = srv.requests.lock().unwrap()[0].to_lowercase();
        assert!(req.contains("labels=roadmap&state=all") && !req.contains("authorization"), "{req}");
    }
}
