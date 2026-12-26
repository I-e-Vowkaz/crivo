#!/usr/bin/env python3
"""PreToolUse (Read, Grep, Glob): leitura só dentro das raízes permitidas.

Vale para as etapas do review e para o chat que responde comentário do PR pelo webhook: o código e
os comentários do PR não são confiáveis. No review, o Bash passa pelo guard-bash.py.

- CRIVO_PATH_ROOTS: lista JSON de pastas permitidas (o worktree, a pasta da execução e os
  repositórios relacionados). Sem ela, ou inválida, nega tudo.
- CRIVO_PATH_DENY: lista JSON de pastas sempre negadas, além das fixas do HOME (~/.config,
  ~/.claude, ~/.ssh, ~/.aws, ~/.gnupg, ~/.local/share/com.vowkaz.crivo).

- CRIVO_JIRA_KEY: só no chat que responde comentário de fora. O getJiraIssue só lê este card (vazio:
  nenhum).

O caminho é resolvido de verdade (segue link simbólico, desfaz `..`, expande `~`). Uma área negada
só é lida por uma raiz que fica dentro dela (a pasta da execução fica dentro da pasta de dados do
app); uma raiz larga que a contém, como o HOME inteiro, não libera a área.

Protocolo de hook do Claude Code: recebe o evento em JSON no stdin; sair com código 2 nega a
chamada e o stderr volta para o modelo como motivo.
"""
import json, os, sys

TOOLS = {"Read", "Grep", "Glob", "LS", "NotebookRead"}
JIRA_TOOL = "mcp__atlassian__getJiraIssue"
PATH_KEYS = ("file_path", "path", "notebook_path")
GLOB_CHARS = set("*?[{")
HOME_DENY = (".config", ".claude", ".ssh", ".aws", ".gnupg", os.path.join(".local", "share", "com.vowkaz.crivo"))


def deny(msg):
    print(f"Bloqueado pelo PR Review Orchestrator: {msg}.", file=sys.stderr)
    return 2


def real(p, base):
    return os.path.realpath(os.path.join(base, os.path.expanduser(p)))


def inside(path, root):
    try:
        return os.path.commonpath([path, root]) == root
    except ValueError:
        return False


def json_list(name):
    raw = os.environ.get(name)
    if raw is None:
        return None
    try:
        v = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(v, list) or not all(isinstance(x, str) and x for x in v):
        return None
    return v


def denied_areas():
    home = os.path.expanduser("~")
    areas = [os.path.join(home, d) for d in HOME_DENY] if home and home != "~" else []
    areas += json_list("CRIVO_PATH_DENY") or []
    return [os.path.realpath(a) for a in areas]


def reason(path, roots, areas):
    """Motivo de bloqueio de `path` (já resolvido), ou None."""
    holders = [r for r in roots if inside(path, r)]
    if not holders:
        return f"{path} fica fora do worktree do review"
    for area in areas:
        if inside(path, area) and not any(r != area and inside(r, area) for r in holders):
            return f"{path} fica numa pasta protegida ({area})"
    return None


def glob_prefix(pattern):
    """Parte fixa do padrão do Glob (antes do primeiro curinga), ou None se houver `..` depois dele."""
    parts = pattern.split("/")
    fixed = []
    for i, part in enumerate(parts):
        if any(c in GLOB_CHARS for c in part):
            if ".." in parts[i:]:
                return None
            break
        fixed.append(part)
    if pattern.startswith("/"):
        return "/" + "/".join(p for p in fixed if p)
    return "/".join(fixed)


def main():
    try:
        ev = json.load(sys.stdin)
    except ValueError:
        return deny("evento do hook ilegível")
    tool = ev.get("tool_name", "")
    if tool == JIRA_TOOL:
        only = os.environ.get("CRIVO_JIRA_KEY")
        asked = (ev.get("tool_input") or {}).get("issueIdOrKey")
        if only is None or (only and isinstance(asked, str) and asked.strip().upper() == only.upper()):
            return 0
        return deny("só o card deste PR pode ser lido")
    if tool not in TOOLS:
        return 0
    roots = json_list("CRIVO_PATH_ROOTS")
    if not roots:
        return deny("leitura sem as raízes permitidas (CRIVO_PATH_ROOTS)")
    roots = [os.path.realpath(r) for r in roots]
    areas = denied_areas()
    inp = ev.get("tool_input") or {}
    cwd = ev.get("cwd") or os.getcwd()
    base = cwd
    checks = []
    for k in PATH_KEYS:
        v = inp.get(k)
        if isinstance(v, str) and v.strip():
            p = real(v, cwd)
            checks.append(p)
            if k == "path":
                base = p
    if not checks:
        checks.append(os.path.realpath(cwd))  # Grep e Glob sem path: o diretório atual
    if tool == "Glob":
        pattern = inp.get("pattern")
        if isinstance(pattern, str) and pattern.strip():
            prefix = glob_prefix(pattern)
            if prefix is None:
                return deny("padrão do Glob com `..` depois do curinga")
            checks.append(real(prefix or ".", base))
    for p in checks:
        r = reason(p, roots, areas)
        if r:
            return deny(r)
    return 0


if __name__ == "__main__":
    sys.exit(main())
