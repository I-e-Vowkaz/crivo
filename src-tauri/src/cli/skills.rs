//! `pr-review-orchestrator install-skills`: copia as skills `pr-orchestrator`, `pr-comentarios`
//! e `pr-painel` que vão no pacote (`claude/skills/`) para o `~/.claude/skills/` do usuário, para
//! o Claude Code achá-las pelo nome. Não chama o Claude nem a rede.

use std::path::Path;

use crate::review;

const USAGE: &str = "\
uso: pr-review-orchestrator install-skills [--force]

Copia as skills pr-orchestrator, pr-comentarios e pr-painel para ~/.claude/skills/ (ou
$CLAUDE_CONFIG_DIR/skills/). Uma skill que já existe ali (inclusive link simbólico) é mantida;
--force a troca pela cópia do pacote.

saída: 0 ok, 1 erro ao copiar, 2 erro de uso.";

pub fn run(argv: &[String]) -> i32 {
    let mut force = false;
    for a in argv {
        match a.as_str() {
            "--force" => force = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("opção desconhecida: {other}\n\n{USAGE}");
                return 2;
            }
        }
    }
    super::set_assets_from_exe();
    let src = review::assets().join("skills");
    let dst = review::claude_config_paths().0.join("skills");
    match install(&src, &dst, force) {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn install(src: &Path, dst: &Path, force: bool) -> Result<Vec<String>, String> {
    let rd = std::fs::read_dir(src).map_err(|e| format!("não achei as skills do pacote em {}: {e}", src.display()))?;
    let mut names: Vec<_> = rd
        .filter_map(Result::ok)
        .filter(|e| e.path().join("SKILL.md").is_file())
        .map(|e| e.file_name())
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(format!("nenhuma skill em {}", src.display()));
    }
    let mut out = Vec::new();
    for name in names {
        let (from, to) = (src.join(&name).join("SKILL.md"), dst.join(&name));
        let label = name.to_string_lossy();
        if to.symlink_metadata().is_ok() && !force {
            out.push(format!("{label}: já existe em {}, mantida", to.display()));
            continue;
        }
        if let Ok(md) = to.symlink_metadata() {
            // --force: tira o link ou a pasta antiga. Só o SKILL.md é do pacote; remove a pasta
            // inteira só se for uma pasta (o link simbólico sai sem tocar no alvo).
            let r = if md.is_dir() { std::fs::remove_dir_all(&to) } else { std::fs::remove_file(&to) };
            r.map_err(|e| format!("{label}: não consegui trocar {}: {e}", to.display()))?;
        }
        std::fs::create_dir_all(&to).map_err(|e| format!("{label}: {e}"))?;
        std::fs::copy(&from, to.join("SKILL.md")).map_err(|e| format!("{label}: {e}"))?;
        out.push(format!("{label}: instalada em {}", to.display()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("skills-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copia_mantem_existente_e_force_troca() {
        let root = tmp("a");
        let (src, dst) = (root.join("src"), root.join("dst"));
        for n in ["a", "b"] {
            std::fs::create_dir_all(src.join(n)).unwrap();
            std::fs::write(src.join(n).join("SKILL.md"), format!("novo {n}")).unwrap();
        }
        std::fs::create_dir_all(dst.join("a")).unwrap();
        std::fs::write(dst.join("a").join("SKILL.md"), "meu").unwrap();

        let out = install(&src, &dst, false).unwrap();
        assert!(out[0].contains("mantida") && out[1].contains("instalada"));
        assert_eq!(std::fs::read_to_string(dst.join("a/SKILL.md")).unwrap(), "meu");
        assert_eq!(std::fs::read_to_string(dst.join("b/SKILL.md")).unwrap(), "novo b");

        install(&src, &dst, true).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("a/SKILL.md")).unwrap(), "novo a");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn force_nao_toca_no_alvo_do_link() {
        let root = tmp("b");
        let (src, dst, alvo) = (root.join("src"), root.join("dst"), root.join("alvo"));
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::write(src.join("a/SKILL.md"), "novo").unwrap();
        std::fs::create_dir_all(&alvo).unwrap();
        std::fs::write(alvo.join("SKILL.md"), "original").unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::os::unix::fs::symlink(&alvo, dst.join("a")).unwrap();

        install(&src, &dst, true).unwrap();
        assert_eq!(std::fs::read_to_string(alvo.join("SKILL.md")).unwrap(), "original");
        assert_eq!(std::fs::read_to_string(dst.join("a/SKILL.md")).unwrap(), "novo");
        let _ = std::fs::remove_dir_all(&root);
    }
}
