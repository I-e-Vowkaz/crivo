//! Critérios do card: depois dos achados e da auditoria, um Sonnet (`card-checker`) confere, um
//! critério por vez, se o PR entrega o que o card pede, com a evidência no código. Não cria
//! achado: o que falha já é achado (`kind = "requisito"`), e a tabela só resume a entrega.
//!
//! Fica em `<run_dir>/card-check.json`, sem migration (para não travar o `.rpm` instalado).
//! Falha não derruba o review: o arquivo fica com `status = "failed"` e o motivo.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::claude::{self, Spec, Status};
use super::{agents_json, assets, cache_5m, card_read_hint, git, jira_site, worker_config, writing_style_opts, Ctx, READ_ONLY_TOOLS};
use crate::error::{AppError, AppResult};

pub const FILE: &str = "card-check.json";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const MAX_REFS: usize = 4;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CardCheck {
    /// `completed` ou `failed`.
    pub status: String,
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    /// O que o agente não conferiu, ou o motivo da falha.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Criterion {
    pub criterion: String,
    /// `atendido`, `parcial`, `nao_atendido` ou `nao_verificavel`.
    pub status: String,
    pub evidence: String,
    /// `arquivo:linha` conferidos no commit do PR (os que não existem foram tirados).
    #[serde(default)]
    pub refs: Vec<Ref>,
    /// Achados (`F3`) que mostram a falha do critério.
    #[serde(default)]
    pub findings: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Ref {
    pub file: String,
    pub line: u64,
}

const STATUSES: [&str; 4] = ["atendido", "parcial", "nao_atendido", "nao_verificavel"];

/// Lê o resultado gravado; `None` se a etapa não rodou (review sem card, antigo ou em andamento).
pub fn load(run_dir: &Path) -> Option<CardCheck> {
    serde_json::from_slice(&std::fs::read(run_dir.join(FILE)).ok()?).ok()
}

/// Roda o `card-checker` e grava o `card-check.json`. Devolve o custo.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    ctx: &Ctx,
    wt: &Path,
    src: &str,
    base: &str,
    card_path: &Path,
    card_key: &str,
    findings: &[Value],
    other_dirs: &[&Path],
    other_text: Option<&str>,
) -> AppResult<f64> {
    ctx.check_cancel()?;
    let label = "Sonnet conferindo os critérios do card";
    ctx.stage(label);
    let input = ctx.run_dir.join("card-check-input.json");
    std::fs::write(&input, serde_json::to_vec_pretty(&findings_input(ctx, findings)?)?)?;
    let mut opts: Vec<String> = vec![
        "--agent".into(), "card-checker".into(), "--agents".into(), agents_json(&["card-checker"])?,
        "--model".into(), "sonnet".into(), "--effort".into(), "medium".into(),
        "--json-schema".into(), std::fs::read_to_string(assets().join("schemas/card-check.json"))?,
        "--add-dir".into(), ctx.run_dir.display().to_string(),
        "--allowedTools".into(), format!("{} ToolSearch mcp__atlassian__getJiraIssue", READ_ONLY_TOOLS.replace("Agent ", "")),
        "--disallowedTools".into(), "Edit Write NotebookEdit WebFetch WebSearch Agent mcp__claude-in-chrome__*".into(),
        "--max-turns".into(), "40".into(), "--max-budget-usd".into(), "1.5".into(),
    ];
    for dir in other_dirs {
        opts.extend(["--add-dir".into(), dir.display().to_string()]);
    }
    opts.extend(worker_config(true, true));
    opts.extend(writing_style_opts());
    let site = ctx.with_db(|c| jira_site(c))?;
    let other_line = other_text.map(|t| format!("OTHER_SIDE: {t}\n")).unwrap_or_default();
    let spec = Spec {
        session: claude::Session::Ephemeral,
        name: "card-check-sonnet".into(),
        opts,
        prompt: format!(
            "WORKTREE: {}\nSOURCE_SHA: {src}\nBASE: {base}\nCARD_FILE: {}\nCARD_KEY: {card_key} ({})\nFINDINGS_FILE: {}\n{other_line}\
             Confira cada critério do card contra o código do PR.",
            wt.display(),
            card_path.display(),
            card_read_hint(site.as_deref()),
            input.display()
        ),
        cwd: wt.to_path_buf(),
        log_dir: ctx.run_dir.clone(),
        env_extra: vec![cache_5m()],
        timeout: TIMEOUT,
    };
    let out = ctx.run_claude(spec, label, |l| ctx.log(&l)).await?;
    let cost = out.result.as_ref().and_then(|r| r.get("total_cost_usd")).and_then(Value::as_f64).unwrap_or(0.0);
    let so = out.result.as_ref().and_then(|r| r.get("structured_output")).cloned();
    let check = match (out.status, so) {
        (Status::Completed, Some(so)) => {
            let ids: Vec<String> = findings.iter().filter_map(|f| f["id"].as_str().map(str::to_owned)).collect();
            let mut check = parse(&so, &ids);
            let mut lines = HashMap::new();
            for file in check.criteria.iter().flat_map(|c| c.refs.iter().map(|r| r.file.clone())).collect::<Vec<_>>() {
                if !lines.contains_key(&file) {
                    let count = line_count(wt, src, &file).await;
                    lines.insert(file, count);
                }
            }
            let dropped = check.criteria.iter_mut().map(|c| retain_refs(&mut c.refs, &lines)).sum();
            ctx.log(&summary(&check, dropped));
            check
        }
        (Status::Cancelled, _) => return Err(AppError::Invalid("cancelado".into())),
        (status, _) => {
            ctx.log(&format!("critérios do card: a conferência falhou ({status:?}); o review continua valendo"));
            CardCheck { status: "failed".into(), criteria: vec![], note: Some(format!("a conferência falhou ({status:?}); veja o log")) }
        }
    };
    std::fs::write(ctx.run_dir.join(FILE), serde_json::to_vec_pretty(&check)?)?;
    Ok(cost)
}

/// Os achados que continuam valendo, com a decisão do Opus (gravada no banco pela auditoria).
/// Falso positivo e achado descartado pela validação ficam de fora; melhoria também (não fala do card).
pub(super) fn findings_input(ctx: &Ctx, findings: &[Value]) -> AppResult<Vec<Value>> {
    let decisions: Vec<(i64, Option<String>)> = ctx.with_db(|c| {
        let mut st = c.prepare("SELECT seq, audit_decision FROM findings WHERE run_id = ?1")?;
        let rows = st.query_map([&ctx.run_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    Ok(select_findings(findings, &decisions))
}

fn select_findings(findings: &[Value], decisions: &[(i64, Option<String>)]) -> Vec<Value> {
    findings
        .iter()
        .enumerate()
        .filter(|(_, f)| f["validation"] == "ok" && f["kind"] != "melhoria")
        .filter_map(|(i, f)| {
            let decision = decisions.iter().find(|(seq, _)| *seq == i as i64 + 1).and_then(|(_, d)| d.clone());
            if decision.as_deref() == Some("falso_positivo") {
                return None;
            }
            let mut v = json!({});
            for k in ["id", "kind", "severity", "file", "line", "title", "description"] {
                v[k] = f[k].clone();
            }
            if let Some(d) = decision {
                v["audit_decision"] = json!(d);
            }
            Some(v)
        })
        .collect()
}

/// Saída do agente → `CardCheck`. Critério sem texto sai; situação fora da lista vira
/// `nao_verificavel`; achado citado que não está entre os `ids` sai; no máximo `MAX_REFS` referências.
fn parse(so: &Value, ids: &[String]) -> CardCheck {
    let criteria = so["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let criterion = c["criterion"].as_str().unwrap_or("").trim().to_owned();
            if criterion.is_empty() {
                return None;
            }
            let status = c["status"].as_str().filter(|s| STATUSES.contains(s)).unwrap_or("nao_verificavel").to_owned();
            let refs = parse_refs(&c["refs"]);
            let mut found: Vec<String> = Vec::new();
            for id in c["findings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                if ids.iter().any(|x| x == id) && !found.iter().any(|x| x == id) {
                    found.push(id.to_owned());
                }
            }
            Some(Criterion { criterion, status, evidence: c["evidence"].as_str().unwrap_or("").trim().to_owned(), refs, findings: found })
        })
        .collect();
    let note = so["note"].as_str().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
    CardCheck { status: "completed".into(), criteria, note }
}

/// `arquivo:linha` bem formados, no máximo `MAX_REFS`.
pub(super) fn parse_refs(v: &Value) -> Vec<Ref> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let file = r["file"].as_str()?.trim().trim_start_matches("./").to_owned();
            let line = r["line"].as_u64().filter(|l| *l >= 1)?;
            (!file.is_empty()).then_some(Ref { file, line })
        })
        .take(MAX_REFS)
        .collect()
}

/// Tira as referências cujo arquivo não existe no commit do PR (`None` em `lines`) ou cuja linha
/// passa do fim. Devolve quantas saíram.
pub(super) fn retain_refs(refs: &mut Vec<Ref>, lines: &HashMap<String, Option<u64>>) -> usize {
    let before = refs.len();
    refs.retain(|r| matches!(lines.get(&r.file), Some(Some(n)) if r.line <= *n));
    before - refs.len()
}

fn summary(check: &CardCheck, dropped: usize) -> String {
    let count = |s: &str| check.criteria.iter().filter(|c| c.status == s).count();
    let mut line = format!(
        "critérios do card: {} atendido(s), {} parcial(is), {} não atendido(s), {} não verificável(is)",
        count("atendido"),
        count("parcial"),
        count("nao_atendido"),
        count("nao_verificavel")
    );
    if dropped > 0 {
        line.push_str(&format!("; {dropped} referência(s) arquivo:linha tirada(s) por não existirem no commit do PR"));
    }
    line
}

/// Número de linhas do arquivo no commit do PR; `None` se ele não existe lá.
pub(super) async fn line_count(wt: &Path, src: &str, file: &str) -> Option<u64> {
    match git::raw(wt, &["show", &format!("{src}:{file}")]).await {
        Ok(o) if o.code == 0 => Some(o.stdout.iter().filter(|b| **b == b'\n').count() as u64 + 1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_a_saida_do_agente() {
        let so = json!({"note": " sem rodar ", "criteria": [
            {"criterion": " Clonar sem duplicar ", "status": "atendido", "evidence": "pula espelhos",
             "refs": [{"file": "./app/S.php", "line": 185}, {"file": "", "line": 3}, {"file": "a", "line": 0}],
             "findings": ["F2", "F9", "F2"]},
            {"criterion": "Valor", "status": "talvez", "evidence": "?", "refs": []},
            {"criterion": "  ", "status": "atendido", "evidence": "", "refs": []}
        ]});
        let c = parse(&so, &["F1".into(), "F2".into()]);
        assert_eq!(c.status, "completed");
        assert_eq!(c.note.as_deref(), Some("sem rodar"));
        assert_eq!(c.criteria.len(), 2, "critério sem texto sai");
        assert_eq!(c.criteria[0].criterion, "Clonar sem duplicar");
        assert_eq!(c.criteria[0].refs, vec![Ref { file: "app/S.php".into(), line: 185 }]);
        assert_eq!(c.criteria[0].findings, vec!["F2".to_owned()], "achado que não existe e repetido saem");
        assert_eq!(c.criteria[1].status, "nao_verificavel", "situação fora da lista");
        let many = json!({"criteria": [{"criterion": "x", "status": "parcial", "evidence": "",
            "refs": (1..=9).map(|l| json!({"file": "a", "line": l})).collect::<Vec<_>>()}]});
        assert_eq!(parse(&many, &[]).criteria[0].refs.len(), MAX_REFS);
    }

    #[test]
    fn tira_referencias_que_nao_existem() {
        let mut c = parse(
            &json!({"criteria": [{"criterion": "x", "status": "atendido", "evidence": "", "refs": [
                {"file": "a.php", "line": 10}, {"file": "a.php", "line": 11}, {"file": "nao.php", "line": 1}]}]}),
            &[],
        );
        let lines = HashMap::from([("a.php".to_owned(), Some(10)), ("nao.php".to_owned(), None)]);
        assert_eq!(retain_refs(&mut c.criteria[0].refs, &lines), 2);
        assert_eq!(c.criteria[0].refs, vec![Ref { file: "a.php".into(), line: 10 }]);
        assert!(summary(&c, 2).contains("1 atendido(s)") && summary(&c, 2).contains("2 referência(s)"));
    }

    #[test]
    fn manda_so_os_achados_que_valem() {
        let f = vec![
            json!({"id": "F1", "kind": "bug", "validation": "ok", "title": "a"}),
            json!({"id": "F2", "kind": "requisito", "validation": "ok", "title": "b"}),
            json!({"id": "F3", "kind": "bug", "validation": "rejected", "title": "c"}),
            json!({"id": "F4", "kind": "melhoria", "validation": "ok", "title": "d"}),
        ];
        let out = select_findings(&f, &[(1, Some("falso_positivo".into())), (2, Some("confirmado".into()))]);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0]["id"].as_str(), out[0]["audit_decision"].as_str()), (Some("F2"), Some("confirmado")));
    }

    #[test]
    fn agente_com_saida_estruturada() {
        let v: Value = serde_json::from_str(&agents_json(&["card-checker"]).unwrap()).unwrap();
        let a = &v["card-checker"];
        assert_eq!((a["model"].as_str(), a["effort"].as_str()), (Some("sonnet"), Some("medium")));
        assert!(a["tools"].as_array().unwrap().iter().any(|t| t == "StructuredOutput"), "achado 3 da Fase 0");
        let schema: Value = serde_json::from_str(&std::fs::read_to_string(assets().join("schemas/card-check.json")).unwrap()).unwrap();
        assert_eq!(schema["required"], json!(["criteria"]));
    }

    #[test]
    fn load_le_o_arquivo_gravado() {
        let dir = std::env::temp_dir().join(format!("prr-cardcheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir).is_none());
        let c = CardCheck { status: "failed".into(), criteria: vec![], note: Some("x".into()) };
        std::fs::write(dir.join(FILE), serde_json::to_vec(&c).unwrap()).unwrap();
        assert_eq!(load(&dir), Some(c));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
