//! `pr-review-orchestrator publish <run_id>`: publica no PR os achados de um review que já existe
//! (o `-p --post` faz isso logo depois de revisar). Serve para repetir uma publicação que falhou
//! e para publicar só alguns achados. O que já foi publicado não se repete.

use crate::review::publish::{self, Opts, What};

const USAGE: &str = "\
uso: pr-review-orchestrator publish <run_id> [--seq N]... [--improvements]

Cria no PR os comentários dos achados de um review concluído (no Bitbucket, token com
write:pullrequest). Sem --seq, vão os bugs válidos; --improvements inclui as melhorias.
--seq N (repetível) limita a esses achados, bug ou melhoria.

saída: 0 ok, 1 algum comentário falhou ou erro, 2 erro de uso.";

pub fn run(argv: &[String]) -> i32 {
    let (mut run_id, mut seqs, mut improvements) = (None, Vec::new(), false);
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--improvements" => improvements = true,
            "--seq" => match it.next().and_then(|v| v.trim_start_matches('F').parse::<i64>().ok()) {
                Some(n) => seqs.push(n),
                None => {
                    eprintln!("--seq precisa de um número (ex.: --seq 3)\n\n{USAGE}");
                    return 2;
                }
            },
            other if !other.starts_with('-') && run_id.is_none() => run_id = Some(other.to_owned()),
            other => {
                eprintln!("argumento desconhecido: {other}\n\n{USAGE}");
                return 2;
            }
        }
    }
    let Some(run_id) = run_id else {
        eprintln!("falta o run_id\n\n{USAGE}");
        return 2;
    };
    let cli = match super::cli_host(false, super::DEFAULT_SLOTS) {
        Ok(c) => c,
        Err(code) => return code,
    };
    let what = if improvements { What::All } else { What::Bugs };
    let only = (!seqs.is_empty()).then_some(seqs.as_slice());
    match tauri::async_runtime::block_on(publish::publish(&cli.state.db, cli.state.secrets.as_ref(), &run_id, Opts { only, what, request_changes: false })) {
        Ok(r) => {
            for p in &r.posted {
                println!("F{} publicado ({}), comentário {}", p.seq, if p.inline { "inline" } else { "geral" }, p.url.as_deref().unwrap_or(&p.remote_id));
            }
            for n in &r.already {
                println!("F{n} já estava publicado");
            }
            for (n, why) in &r.failed {
                eprintln!("F{n} não publicado: {why}");
            }
            if r.posted.is_empty() && r.already.is_empty() && r.failed.is_empty() {
                println!("nada para publicar: nenhum achado válido (sem falso positivo do Opus nem rejeitado na validação)");
            }
            if r.failed.is_empty() { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}
