//! Relato da entrega: no fim do review, um Sonnet (`delivery-reporter`) descreve o que o PR fez e
//! compara com o que o card pediu. Sem card, compara com as issues e a descrição do PR.
//!
//! Fica em `<run_dir>/delivery.json`. Falha não derruba o review: o arquivo guarda o motivo. A
//! tabela de achados com o risco não vem do agente: sai da severidade que a auditoria deixou.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::card_check::{self, Ref, findings_input, line_count, retain_refs};
use super::claude::{self, Spec, Status};
use super::{
    Ctx, READ_ONLY_TOOLS, agents_json, assets, cache_5m, card_read_hint, jira_site, publish, worker_config,
    writing_style_opts,
};
use crate::commands::FindingView;
use crate::error::{AppError, AppResult};

pub const FILE: &str = "delivery.json";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const STATUSES: [&str; 5] = ["entregue", "parcial", "diferente", "faltando", "nao_verificavel"];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Delivery {
    /// `completed` ou `failed`.
    pub status: String,
    /// Chave do card comparado; nulo quando a fonte foi a descrição do PR.
    #[serde(default)]
    pub card_key: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub changes: Vec<Change>,
    #[serde(default)]
    pub comparison: Vec<Item>,
    /// O que o PR mudou sem ninguém pedir.
    #[serde(default)]
    pub extras: Vec<String>,
    /// O que não foi conferido, ou o motivo da falha.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Change {
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub refs: Vec<Ref>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Item {
    pub requested: String,
    pub delivered: String,
    /// `entregue`, `parcial`, `diferente`, `faltando` ou `nao_verificavel`.
    pub status: String,
    #[serde(default)]
    pub refs: Vec<Ref>,
}

/// Linha da tabela de achados.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Risk {
    pub seq: i64,
    pub title: String,
    /// `critico`, `alto`, `medio` ou `baixo`.
    pub risk: &'static str,
}

/// Achados que continuam valendo, do maior risco para o menor.
pub fn risks(findings: &[FindingView]) -> Vec<Risk> {
    let mut out: Vec<(u8, Risk)> = findings
        .iter()
        .filter(|f| {
            f.kind.as_deref() != Some("melhoria")
                && f.validation == "ok"
                && f.audit_decision.as_deref() != Some("falso_positivo")
        })
        .map(|f| {
            let (rank, risk) = match publish::effective_severity(f).as_str() {
                "CRITICAL" => (0, "critico"),
                "HIGH" => (1, "alto"),
                "MEDIUM" => (2, "medio"),
                _ => (3, "baixo"),
            };
            (rank, Risk { seq: f.seq, title: f.title.clone().unwrap_or_default().trim().to_owned(), risk })
        })
        .collect();
    out.sort_by_key(|(rank, r)| (*rank, r.seq));
    out.into_iter().map(|(_, r)| r).collect()
}

pub fn load(run_dir: &Path) -> Option<Delivery> {
    serde_json::from_slice(&std::fs::read(run_dir.join(FILE)).ok()?).ok()
}

/// Roda o `delivery-reporter` e grava o `delivery.json`. Devolve o custo.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    ctx: &Ctx,
    wt: &Path,
    src: &str,
    base: &str,
    card_path: &Path,
    card_key: Option<&str>,
    findings: &[Value],
    other_dirs: &[&Path],
    other_text: Option<&str>,
) -> AppResult<f64> {
    ctx.check_cancel()?;
    let label = "Sonnet relatando a entrega do PR";
    ctx.stage(label);
    let input = ctx.run_dir.join("delivery-input.json");
    std::fs::write(&input, serde_json::to_vec_pretty(&findings_input(ctx, findings)?)?)?;
    let mut allowed = READ_ONLY_TOOLS.replace("Agent ", "");
    if card_key.is_some() {
        allowed.push_str(" ToolSearch mcp__atlassian__getJiraIssue");
    }
    let mut opts: Vec<String> = vec![
        "--agent".into(),
        "delivery-reporter".into(),
        "--agents".into(),
        agents_json(&["delivery-reporter"])?,
        "--model".into(),
        "sonnet".into(),
        "--effort".into(),
        "medium".into(),
        "--json-schema".into(),
        std::fs::read_to_string(assets().join("schemas/delivery-report.json"))?,
        "--add-dir".into(),
        ctx.run_dir.display().to_string(),
        "--allowedTools".into(),
        allowed,
        "--disallowedTools".into(),
        "Edit Write NotebookEdit WebFetch WebSearch Agent mcp__claude-in-chrome__*".into(),
        "--max-turns".into(),
        "40".into(),
        "--max-budget-usd".into(),
        "1.5".into(),
    ];
    for dir in other_dirs {
        opts.extend(["--add-dir".into(), dir.display().to_string()]);
    }
    opts.extend(worker_config(card_key.is_some(), true));
    opts.extend(writing_style_opts());
    let mut lines = vec![
        format!("WORKTREE: {}\nSOURCE_SHA: {src}\nBASE: {base}\nCARD_FILE: {}", wt.display(), card_path.display()),
        format!("FINDINGS_FILE: {}", input.display()),
    ];
    if let Some(k) = card_key {
        let site = ctx.with_db(|c| jira_site(c))?;
        lines.push(format!("CARD_KEY: {k} ({})", card_read_hint(site.as_deref())));
    }
    if card_check::load(&ctx.run_dir).is_some_and(|c| c.status == "completed" && !c.criteria.is_empty()) {
        lines.push(format!("CRITERIA_FILE: {}", ctx.run_dir.join(card_check::FILE).display()));
    }
    lines.extend(other_text.map(|t| format!("OTHER_SIDE: {t}")));
    lines.push("Relate o que este PR fez e compare com o que foi pedido.".into());
    let spec = Spec {
        session: claude::Session::Ephemeral,
        name: "delivery-sonnet".into(),
        opts,
        prompt: lines.join("\n"),
        cwd: wt.to_path_buf(),
        log_dir: ctx.run_dir.clone(),
        env_extra: vec![cache_5m()],
        timeout: TIMEOUT,
    };
    let out = ctx.run_claude(spec, label, |l| ctx.log(&l)).await?;
    let cost = out.result.as_ref().and_then(|r| r.get("total_cost_usd")).and_then(Value::as_f64).unwrap_or(0.0);
    let so = out.result.as_ref().and_then(|r| r.get("structured_output")).cloned();
    let mut report = match (out.status, so.as_ref().and_then(parse)) {
        (Status::Completed, Some(mut report)) => {
            let mut count = HashMap::new();
            for file in all_refs(&mut report).flat_map(|l| l.iter().map(|r| r.file.clone())).collect::<Vec<_>>() {
                if !count.contains_key(&file) {
                    let n = line_count(wt, src, &file).await;
                    count.insert(file, n);
                }
            }
            all_refs(&mut report).for_each(|l| {
                retain_refs(l, &count);
            });
            let done = report.comparison.iter().filter(|i| i.status == "entregue").count();
            ctx.log(&format!("entrega: {done} de {} pedido(s) entregue(s)", report.comparison.len()));
            report
        }
        (Status::Cancelled, _) => return Err(AppError::Invalid("cancelado".into())),
        (status, _) => {
            ctx.log(&format!("entrega: o relato falhou ({status:?}); o review continua valendo"));
            Delivery {
                status: "failed".into(),
                note: Some(format!("o relato falhou ({status:?}); veja o log")),
                ..Default::default()
            }
        }
    };
    report.card_key = card_key.map(str::to_owned);
    std::fs::write(ctx.run_dir.join(FILE), serde_json::to_vec_pretty(&report)?)?;
    Ok(cost)
}

fn all_refs(d: &mut Delivery) -> impl Iterator<Item = &mut Vec<Ref>> {
    d.changes.iter_mut().map(|c| &mut c.refs).chain(d.comparison.iter_mut().map(|i| &mut i.refs))
}

/// Saída do agente → `Delivery`. Item sem texto sai; situação fora da lista vira `nao_verificavel`.
/// `None` se não é um relato (sem resumo e sem mudanças).
fn parse(so: &Value) -> Option<Delivery> {
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_owned();
    let list = |k: &str| so[k].as_array().cloned().unwrap_or_default();
    let changes: Vec<Change> = list("changes")
        .iter()
        .map(|c| Change {
            title: text(&c["title"]),
            detail: text(&c["detail"]),
            refs: card_check::parse_refs(&c["refs"]),
        })
        .filter(|c| !c.title.is_empty())
        .collect();
    let comparison = list("comparison")
        .iter()
        .map(|c| Item {
            requested: text(&c["requested"]),
            delivered: text(&c["delivered"]),
            status: c["status"].as_str().filter(|s| STATUSES.contains(s)).unwrap_or("nao_verificavel").to_owned(),
            refs: card_check::parse_refs(&c["refs"]),
        })
        .filter(|i| !i.requested.is_empty())
        .collect();
    let summary = text(&so["summary"]);
    if summary.is_empty() && changes.is_empty() {
        return None;
    }
    Some(Delivery {
        status: "completed".into(),
        card_key: None,
        summary,
        changes,
        comparison,
        extras: list("extras").iter().map(&text).filter(|t| !t.is_empty()).collect(),
        note: Some(text(&so["note"])).filter(|n| !n.is_empty()),
    })
}

/// O relato e a tabela de achados em Markdown (terminal e botão Copiar). `None` se a etapa não rodou.
pub fn markdown(delivery: Option<&Delivery>, risks: &[Risk]) -> Option<String> {
    let d = delivery?;
    let source = d.card_key.as_deref().unwrap_or("a descrição do PR");
    let mut out = vec!["## O que o PR entrega".to_owned()];
    if d.status == "failed" {
        out.push(format!("O relato falhou: {}", d.note.as_deref().unwrap_or("veja o log")));
    } else {
        out.push(d.summary.clone());
        let changes: Vec<String> =
            d.changes.iter().map(|c| format!("- **{}**: {}{}", c.title, c.detail, refs_text(&c.refs))).collect();
        if !changes.is_empty() {
            out.push(format!("**O que foi feito**\n\n{}", changes.join("\n")));
        }
        if !d.comparison.is_empty() {
            let rows = d.comparison.iter().map(|i| {
                let done = format!("{}{}", i.delivered, refs_text(&i.refs));
                format!("| {} | {} | {} |", cell(&i.requested), cell(&done), status_text(&i.status))
            });
            out.push(table(&format!("Pedido ({source})"), "O que o PR fez", "Situação", rows));
        }
        if !d.extras.is_empty() {
            let items: Vec<String> = d.extras.iter().map(|e| format!("- {e}")).collect();
            out.push(format!("**Fora do pedido**\n\n{}", items.join("\n")));
        }
        out.extend(d.note.as_ref().map(|n| format!("Não conferido: {n}")));
    }
    if risks.is_empty() {
        out.push("Nenhum achado.".into());
    } else {
        out.push(table(
            "Achado",
            "Título",
            "Risco",
            risks.iter().map(|r| format!("| F{} | {} | {} |", r.seq, cell(&r.title), risk_text(r.risk))),
        ));
    }
    Some(out.join("\n\n"))
}

fn table(a: &str, b: &str, c: &str, rows: impl Iterator<Item = String>) -> String {
    std::iter::once(format!("| {a} | {b} | {c} |\n|---|---|---|")).chain(rows).collect::<Vec<_>>().join("\n")
}

fn cell(t: &str) -> String {
    t.replace('|', "\\|").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn refs_text(refs: &[Ref]) -> String {
    let list: Vec<String> = refs.iter().map(|r| format!("`{}:{}`", r.file, r.line)).collect();
    if list.is_empty() { String::new() } else { format!(" ({})", list.join(", ")) }
}

fn status_text(s: &str) -> &'static str {
    match s {
        "entregue" => "entregue",
        "parcial" => "**parcial**",
        "diferente" => "**diferente do pedido**",
        "faltando" => "**faltando**",
        _ => "não verificável",
    }
}

fn risk_text(r: &str) -> &'static str {
    match r {
        "critico" => "**crítico**",
        "alto" => "**alto**",
        "medio" => "médio",
        _ => "baixo",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({
            "summary": " Clona o orçamento. ",
            "changes": [{"title": "Clone", "detail": "Copia os itens.", "refs": [{"file": "./a.php", "line": 3}]}, {"title": " "}],
            "comparison": [
                {"requested": "Clonar | itens", "delivered": "Copia todos.", "status": "entregue", "refs": []},
                {"requested": "Avisar", "delivered": "Nada.", "status": "talvez", "refs": []}
            ],
            "extras": ["Troca o ícone.", " "], "note": ""
        })
    }

    #[test]
    fn le_a_saida_do_agente() {
        let d = parse(&sample()).unwrap();
        assert_eq!((d.summary.as_str(), d.changes.len(), d.extras.len()), ("Clona o orçamento.", 1, 1));
        assert_eq!(d.changes[0].refs, [Ref { file: "a.php".into(), line: 3 }]);
        assert_eq!(d.comparison[1].status, "nao_verificavel", "situação fora da lista");
        assert!(d.note.is_none());
        assert!(parse(&json!({"findings": []})).is_none(), "não é um relato");
    }

    #[test]
    fn relato_em_markdown_com_a_tabela_de_achados() {
        let mut d = parse(&sample()).unwrap();
        d.card_key = Some("PROJ-1".into());
        let risks = [Risk { seq: 2, title: "Perde | item".into(), risk: "alto" }];
        let md = markdown(Some(&d), &risks).unwrap();
        for want in [
            "| Pedido (PROJ-1) |",
            "| Clonar \\| itens | Copia todos. | entregue |",
            "- **Clone**: Copia os itens. (`a.php:3`)",
            "- Troca o ícone.",
            "| Achado | Título | Risco |",
            "| F2 | Perde \\| item | **alto** |",
        ] {
            assert!(md.contains(want), "{want}\n{md}");
        }
        assert!(markdown(None, &risks).is_none());
        let failed = Delivery { status: "failed".into(), note: Some("tempo".into()), ..Default::default() };
        assert!(markdown(Some(&failed), &risks).unwrap().contains("O relato falhou: tempo"));
    }

    #[test]
    fn risco_vem_da_severidade_auditada() {
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO review_runs (id, repo_slug, branch, status, run_dir) VALUES ('r1', 'a', 'b', 'completed', '/x');
             INSERT INTO findings (run_id, seq, kind, severity, title, validation, audit_decision, audit_new_severity) VALUES
               ('r1', 1, 'bug', 'low', 'baixo', 'ok', NULL, NULL),
               ('r1', 2, 'bug', 'high', 'virou médio', 'ok', 'severidade_ajustada', 'medium'),
               ('r1', 3, 'requisito', 'critical', 'crítico', 'ok', 'confirmado', NULL),
               ('r1', 4, 'bug', 'high', 'falso', 'ok', 'falso_positivo', NULL),
               ('r1', 5, 'melhoria', NULL, 'melhoria', 'ok', NULL, NULL),
               ('r1', 6, 'bug', 'high', 'rejeitado', 'rejected', NULL, NULL);",
        )
        .unwrap();
        let run = crate::commands::run_view(&conn, "r1").unwrap();
        let got: Vec<(i64, &str)> = run.risks.iter().map(|r| (r.seq, r.risk)).collect();
        assert_eq!(got, [(3, "critico"), (2, "medio"), (1, "baixo")]);
    }

    #[test]
    fn agente_e_schema_combinam() {
        let v: Value = serde_json::from_str(&agents_json(&["delivery-reporter"]).unwrap()).unwrap();
        assert!(v["delivery-reporter"]["tools"].as_array().unwrap().iter().any(|t| t == "StructuredOutput"));
        let schema: Value =
            serde_json::from_str(&std::fs::read_to_string(assets().join("schemas/delivery-report.json")).unwrap())
                .unwrap();
        assert_eq!(schema.pointer("/properties/comparison/items/properties/status/enum").unwrap(), &json!(STATUSES));
    }
}
