//! Envio do pedido de mudanças (RC) que o agente `rc-validator` montou no fim do review.
//!
//! Só no GitHub (`Provider::publish`): um review com um comentário por linha e o resumo do agente no corpo. Com algum item
//! bloqueante o evento é `REQUEST_CHANGES`; só com sugestões, `COMMENT`. O revisor pode tirar itens
//! antes de enviar (`skip`). Nada sai sem o clique do revisor.
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use tauri::State;

use crate::commands::AppState;
use crate::error::{AppError, AppResult};
use crate::hosting::{Provider, RepoRef};

#[derive(Serialize)]
pub struct RcSent {
    pub url: Option<String>,
    /// `REQUEST_CHANGES` ou `COMMENT`.
    pub event: String,
    pub comments: usize,
}

#[derive(Debug)]
struct Plan {
    repo: RepoRef,
    number: i64,
    sha: String,
    event: &'static str,
    body: String,
    inline: Vec<Value>,
    seqs: Vec<i64>,
    marker: String,
}

/// Item do RC como o agente deixou no banco.
struct Item {
    seq: i64,
    decision: String,
    body: String,
    file: Option<String>,
    line: Option<i64>,
    in_diff: bool,
    title: String,
}

/// Texto de um item do RC, com o rótulo que diz se ele trava o merge.
fn item_text(decision: &str, body: &str) -> String {
    let label = if decision == "bloqueante" { "**Bloqueante.**" } else { "**Sugestão** (não bloqueia o merge)." };
    format!("{label} {body}")
}

/// Monta o review a partir do que o agente decidiu. Erro quando não há o que enviar.
fn plan(conn: &Connection, run_id: &str, skip: &[i64]) -> AppResult<Plan> {
    let (repo, number, sha) = crate::review::publish::target(conn, run_id)?;
    if !repo.kind.can_request_changes() {
        return Err(AppError::Invalid(format!("o Crivo não pede mudanças no {}, só comenta", repo.kind.name())));
    }
    let (rc_status, summary): (Option<String>, Option<String>) =
        conn.query_row("SELECT rc_status, rc_summary FROM review_runs WHERE id = ?1", [run_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if rc_status.as_deref() != Some("completed") {
        return Err(AppError::Invalid("este review não tem pedido de mudanças montado".into()));
    }
    let mut stmt = conn.prepare(
        "SELECT seq, rc_decision, rc_body, file, line, ifnull(in_diff, 0), ifnull(title, '')
         FROM findings
         WHERE run_id = ?1 AND rc_decision IN ('bloqueante', 'sugestao') AND ifnull(rc_body, '') != ''
         ORDER BY CASE rc_decision WHEN 'bloqueante' THEN 0 ELSE 1 END, seq",
    )?;
    let items: Vec<Item> = stmt
        .query_map([run_id], |r| {
            Ok(Item { seq: r.get(0)?, decision: r.get(1)?, body: r.get(2)?, file: r.get(3)?, line: r.get(4)?, in_diff: r.get(5)?, title: r.get(6)? })
        })?
        .collect::<Result<_, _>>()?;
    let items: Vec<Item> = items.into_iter().filter(|i| !skip.contains(&i.seq)).collect();
    if items.is_empty() {
        return Err(AppError::Invalid("nenhum item selecionado para o pedido de mudanças".into()));
    }
    let mut inline = Vec::new();
    let mut outside = Vec::new();
    for i in &items {
        match (&i.file, i.line) {
            // comentário de linha só no lado novo do diff; o GitHub recusa linha fora dele
            (Some(file), Some(line)) if i.in_diff && line > 0 => {
                inline.push(json!({"path": file, "line": line, "side": "RIGHT", "body": item_text(&i.decision, &i.body)}))
            }
            (file, line) => {
                let place = file.as_ref().map(|f| format!("`{f}:{}` ", line.unwrap_or(0))).unwrap_or_default();
                outside.push(format!("- {place}{}\n\n  {}", i.title, item_text(&i.decision, &i.body).replace('\n', "\n  ")));
            }
        }
    }
    let seqs: Vec<i64> = items.iter().map(|i| i.seq).collect();
    let blocking = items.iter().any(|i| i.decision == "bloqueante");
    let marker = format!("<!-- crivo-rc:{run_id}:{} -->", seqs.iter().map(i64::to_string).collect::<Vec<_>>().join(","));
    let body = [
        summary.unwrap_or_default().trim().to_owned(),
        if outside.is_empty() { String::new() } else { format!("Fora das linhas do diff:\n\n{}", outside.join("\n")) },
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    Ok(Plan { repo, number, sha, event: if blocking { "REQUEST_CHANGES" } else { "COMMENT" }, body, inline, seqs, marker })
}

/// A mesma limpeza dos achados publicados. O marcador, um comentário HTML, entra depois dela.
fn redact(plan: &mut Plan, secrets: &[String]) {
    let clean = |t: &str| crate::review::publish::outgoing_text(t, secrets);
    plan.body = [clean(&plan.body), plan.marker.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n");
    for c in &mut plan.inline {
        c["body"] = json!(clean(c["body"].as_str().unwrap_or("")));
    }
}

/// Os comentários de linha no corpo: a saída quando o GitHub recusa uma das linhas.
fn all_in_body(plan: &Plan) -> String {
    let items: Vec<String> = plan
        .inline
        .iter()
        .map(|c| format!("- `{}:{}` {}", c["path"].as_str().unwrap_or(""), c["line"], c["body"].as_str().unwrap_or("").replace('\n', "\n  ")))
        .collect();
    format!("{}\n\n{}", items.join("\n"), plan.body)
}

#[tauri::command]
pub async fn send_request_changes(state: State<'_, AppState>, run_id: String, skip: Vec<i64>) -> AppResult<RcSent> {
    let _lock = state.publish_lock.lock().await;
    let (plan, sent) = {
        let conn = state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()))?;
        let sent: Option<String> = conn
            .query_row("SELECT rc_sent_url FROM review_runs WHERE id = ?1", [&run_id], |r| r.get(0))
            .optional()?
            .flatten();
        (plan(&conn, &run_id, &skip)?, sent)
    };
    if let Some(url) = sent {
        return Err(AppError::Invalid(format!("o pedido de mudanças deste review já foi enviado: {url}")));
    }
    // confere PR aberta e no commit revisado, e reaproveita um envio anterior com o mesmo marcador
    let provider = Provider::connect(plan.repo.kind, &state.db, state.secrets.as_ref()).await?;
    let mut plan = plan;
    let mut secrets = crate::review::outgoing::outgoing_secrets(state.secrets.as_ref())?;
    secrets.extend(provider.token().map(str::to_owned));
    redact(&mut plan, &secrets);
    let blocking = plan.event == "REQUEST_CHANGES";
    let sent = provider.publish(&plan.repo, plan.number, &plan.sha, &plan.body, &plan.marker, &plan.inline, blocking).await;
    let (remote, url) = match sent {
        // uma linha que o GitHub não aceita derruba o pedido inteiro, sem gravar nada
        Err(e) if !plan.inline.is_empty() && e.to_string().contains("HTTP 422") => {
            provider.publish(&plan.repo, plan.number, &plan.sha, &all_in_body(&plan), &plan.marker, &[], blocking).await?
        }
        other => other?,
    };
    let conn = state.db.lock().map_err(|_| AppError::Invalid("banco indisponível".into()))?;
    for seq in &plan.seqs {
        conn.execute(
            "INSERT OR IGNORE INTO published_findings (run_id, finding_seq, remote_id, remote_url) VALUES (?1,?2,?3,?4)",
            params![run_id, seq, remote, url],
        )?;
    }
    conn.execute("UPDATE review_runs SET rc_sent_url = ?1 WHERE id = ?2", params![url.as_deref().unwrap_or(&remote), run_id])?;
    Ok(RcSent { url, event: plan.event.to_owned(), comments: plan.seqs.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(provider: &str, rc_status: &str) -> Connection {
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute("INSERT INTO repositories (id, provider, workspace, slug) VALUES (1, ?1, 'acme', 'app')", [provider]).unwrap();
        conn.execute_batch(
            "INSERT INTO pull_requests (id, repository_id, bb_id, title, url, author_uuid, reviewers_json, participants_json,
               source_branch, dest_branch, source_sha, dest_sha, state, created_on, updated_on, category)
             VALUES (1, 1, 7, 't', 'u', 'a', '[]', '[]', 'PROJ-1', 'main', 'abc', 'd', 'OPEN', 'x', 'x', 'review_requested');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO review_runs (id, pr_id, source_sha, status, run_dir, rc_status, rc_summary)
             VALUES ('r1', 1, 'abc', 'completed', '/r', ?1, 'Falta tratar o tenant.')",
            [rc_status],
        )
        .unwrap();
        let f = |seq: i64, decision: &str, file: &str, line: i64, in_diff: bool, body: &str| {
            conn.execute(
                "INSERT INTO findings (run_id, seq, kind, file, line, in_diff, title, validation, rc_decision, rc_body)
                 VALUES ('r1', ?1, 'bug', ?2, ?3, ?4, ?5, 'ok', ?6, nullif(?7, ''))",
                params![seq, file, line, in_diff, format!("achado {seq}"), decision, body],
            )
            .unwrap();
        };
        f(1, "sugestao", "a.php", 10, true, "renomeie");
        f(2, "bloqueante", "b.php", 20, true, "filtra pelo tenant");
        f(3, "fora", "c.php", 30, true, "");
        f(4, "bloqueante", "d.php", 40, false, "quebra o job\nem produção");
        conn
    }

    #[test]
    fn bloqueante_vira_request_changes_e_fora_nao_sai() {
        let p = plan(&seed("github", "completed"), "r1", &[]).unwrap();
        assert_eq!(p.event, "REQUEST_CHANGES");
        assert_eq!(p.seqs, vec![2, 4, 1], "bloqueantes primeiro, sem o item fora");
        assert_eq!((p.repo.label(p.number), p.sha.as_str()), ("acme/app#7".to_owned(), "abc"));
        let paths: Vec<&str> = p.inline.iter().map(|c| c["path"].as_str().unwrap()).collect();
        assert_eq!(paths, vec!["b.php", "a.php"], "fora do diff não vira comentário de linha");
        assert_eq!(p.inline[0]["body"], "**Bloqueante.** filtra pelo tenant");
        assert!(p.inline[1]["body"].as_str().unwrap().starts_with("**Sugestão**"));
        assert!(p.body.starts_with("Falta tratar o tenant."));
        assert!(p.body.contains("- `d.php:40` achado 4\n\n  **Bloqueante.** quebra o job\n  em produção"), "{}", p.body);
        assert_eq!(p.marker, "<!-- crivo-rc:r1:2,4,1 -->");
    }

    #[test]
    fn segredo_nao_sai_no_pedido() {
        let mut p = plan(&seed("github", "completed"), "r1", &[]).unwrap();
        p.inline[0]["body"] = json!("vazou tok-secreto-123456");
        redact(&mut p, &["tok-secreto-123456".into()]);
        assert_eq!(p.inline[0]["body"], "vazou ***");
        assert!(p.body.ends_with("\n\n<!-- crivo-rc:r1:2,4,1 -->"), "o marcador sai inteiro: {}", p.body);
        p.body = "AKIAIOSFODNN7EXAMPLE @ana <!-- x".into();
        redact(&mut p, &[]);
        assert!(p.body.starts_with("AKIA*** @\u{200b}ana &lt;!-- x\n\n<!-- crivo-rc:"), "{}", p.body);
    }

    #[test]
    fn linha_recusada_vai_para_o_corpo() {
        let mut p = plan(&seed("github", "completed"), "r1", &[]).unwrap();
        redact(&mut p, &[]);
        let body = all_in_body(&p);
        assert!(body.contains("- `b.php:") && body.contains("filtra pelo tenant") && body.contains("Falta tratar o tenant."), "{body}");
        assert!(body.ends_with(&p.marker));
    }

    #[test]
    fn so_sugestoes_vira_comentario() {
        let p = plan(&seed("github", "completed"), "r1", &[2, 4]).unwrap();
        assert_eq!(p.event, "COMMENT");
        assert_eq!(p.seqs, vec![1]);
    }

    #[test]
    fn sem_itens_nao_envia() {
        let e = plan(&seed("github", "completed"), "r1", &[1, 2, 4]).unwrap_err();
        assert_eq!(e.to_string(), "nenhum item selecionado para o pedido de mudanças");
    }

    #[test]
    fn so_github_e_so_com_rc_montado() {
        assert_eq!(plan(&seed("bitbucket", "completed"), "r1", &[]).unwrap_err().to_string(), "o Crivo não pede mudanças no Bitbucket, só comenta");
        assert_eq!(plan(&seed("github", "failed"), "r1", &[]).unwrap_err().to_string(), "este review não tem pedido de mudanças montado");
    }
}
