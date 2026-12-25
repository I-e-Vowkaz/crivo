#!/usr/bin/env python3
"""PreToolUse (Bash) do review: só comandos de leitura, só dentro das raízes permitidas.

O código, o título e os comentários do PR não são confiáveis: um texto neles pode tentar convencer
o agente a rodar algo ou a ler um segredo. Aqui passa uma lista fechada de comandos, sem as opções
que executam ou gravam (`find -exec`, `git --output`, `sed e/w`, `rg --pre`), e nenhum caminho que
exista fora de CRIVO_PATH_ROOTS (mesmas regras do guard-paths.py).

Protocolo de hook do Claude Code: evento em JSON no stdin; código 2 nega e o stderr é o motivo.
"""
import glob, importlib.util, json, os, re, shlex, sys

READERS = {"basename", "cat", "cd", "cut", "dirname", "echo", "false", "find", "git", "grep", "head", "ls",
           "nl", "printf", "pwd", "rg", "sed", "sort", "stat", "tail", "test", "tr", "true", "uniq", "wc"}
GIT_READS = {"blame", "cat-file", "describe", "diff", "for-each-ref", "grep", "log", "ls-files", "ls-tree",
             "merge-base", "merge-tree", "name-rev", "rev-list", "rev-parse", "shortlog", "show", "status"}
DENIED_OPTS = {
    "find": re.compile(r"-(exec|execdir|ok|okdir|delete|fprint.*|fls|files0-from|L|follow)$"),
    "git": re.compile(r"--(ou|ext|textc|open|no-index)|-O"),
    "rg": re.compile(r"--(pre|hostname-bin|follow)|-[a-zA-Z]*L"),
    "grep": re.compile(r"--dereference-recursive$|-[a-zA-Z]*R"),
    "sort": re.compile(r"--(o|comp|files0)|-[a-zA-Z]*[oT]"),
}
ADDR = r"(?:\d+|\$|\+\d+|/(?:\\.|[^/\\])*/)"
SED_STEP = re.compile(rf"\s*(?:{ADDR}(?:\s*,\s*{ADDR})?)?\s*!?\s*[pdq=]?\s*")
SAFE_FILES = {"/dev/null"}


def load_paths():
    here = os.path.dirname(os.path.realpath(__file__))
    spec = importlib.util.spec_from_file_location("guard_paths", os.path.join(here, "guard-paths.py"))
    mod = importlib.util.module_from_spec(spec)
    sys.dont_write_bytecode = True
    spec.loader.exec_module(mod)
    return mod


def expands(cmd):
    """Há `$(…)`, crase, `$'…'`, `${…}` ou `<(…)` que o shell expandiria?"""
    single = double = skip = False
    for i, c in enumerate(cmd):
        if skip:
            skip = False
        elif single:
            single = c != "'"
        elif c == "\\":
            skip = True
        elif c == '"':
            double = not double
        elif c == "'" and not double:
            single = True
        elif c == "`" or cmd[i:i + 2] in ("$(", "${") or (not double and cmd[i:i + 2] in ("$'", '$"', "<(", ">(")):
            return True
    return False


def split(cmd):
    """Comandos simples (listas de tokens) e se há redirecionamento de saída para arquivo."""
    lex = shlex.shlex(cmd.replace("\\\n", " ").replace("\n", " ; "), posix=True, punctuation_chars=";&|()<>")
    lex.whitespace_split = True
    lex.commenters = ""
    toks, segs, seg, writes = list(lex), [], [], False
    i = 0
    while i < len(toks):
        t = toks[i]
        if t and set(t) <= set(";&|()"):
            segs.append(seg)
            seg = []
        elif t and set(t) <= set("<>&|"):
            target = toks[i + 1] if i + 1 < len(toks) else ""
            if ">" in t and not (target in SAFE_FILES or (t.endswith("&") and target.isdigit())):
                writes = True
            if seg and seg[-1].isdigit():
                seg.pop()
            seg.extend([target] if "<" in t else [])
            i += 1
        else:
            seg.append(t)
        i += 1
    return [s for s in segs + [seg] if s], writes


def braces(tok, limit=64):
    m = re.search(r"\{([^{}]*,[^{}]*)\}", tok)
    if not m or limit <= 0:
        return [tok]
    out = []
    for part in m.group(1).split(","):
        out += braces(tok[:m.start()] + part + tok[m.end():], limit // 2)
    return out


def sed_reason(args):
    script, rest = None, []
    it = iter(args)
    for a in it:
        if a in ("-e", "--expression"):
            script = (script + ";" if script else "") + next(it, "")
        elif re.fullmatch(r"-[nErs]+|--quiet|--silent|--regexp-extended", a):
            continue
        elif a.startswith("-") and a != "-":
            return f"sed com {a} é proibido no review (use sed -n '10,20p' arquivo)"
        else:
            rest.append(a)
    if script is None:
        script = rest[0] if rest else ""
    if all(SED_STEP.fullmatch(s) for s in script.split(";")):
        return None
    return "sed só imprime linhas no review (ex.: sed -n '10,20p' arquivo)"


def seg_reason(seg):
    cmd, args = seg[0], seg[1:]
    if cmd not in READERS:
        return f"{cmd} não está na lista de comandos de leitura do review"
    if cmd == "git":
        while args and args[0].startswith("-"):
            if args[0] == "-C":
                args = args[2:]
            elif args[0] in ("--no-pager", "-P"):
                args = args[1:]
            else:
                return f"git {args[0]} é proibido no review"
        if not args or args[0] not in GIT_READS:
            return f"git {args[0] if args else ''} não está na lista de leitura do review"
    if cmd == "sed":
        return sed_reason(args)
    if cmd == "uniq" and any(not a.startswith("-") for a in args):
        return "uniq com arquivo é proibido no review"
    bad = DENIED_OPTS.get(cmd)
    for a in args:
        if bad and bad.match(a):
            return f"{cmd} {a} é proibido no review"
    return None


def path_reason(seg, cwd, roots, areas, paths):
    for tok in seg[1:]:
        for t in braces(tok):
            pieces = {t, *t.split("="), *re.findall(r"^-\w+?([/~].*)", t)}
            for p in pieces:
                p = os.path.expandvars(p)
                if not p or p in SAFE_FILES:
                    continue
                full = os.path.join(cwd, os.path.expanduser(p))
                found = glob.glob(full) if glob.has_magic(full) else [full]
                escapes = ".." in p.split("/")
                for f in found[:2000]:
                    if escapes or os.path.lexists(f):
                        r = paths.reason(os.path.realpath(f), roots, areas)
                        if r:
                            return r
    return None


def main():
    paths = load_paths()
    try:
        ev = json.load(sys.stdin)
    except ValueError:
        return paths.deny("evento do hook ilegível")
    if ev.get("tool_name") != "Bash":
        return 0
    roots = paths.json_list("CRIVO_PATH_ROOTS")
    if not roots:
        return paths.deny("comando sem as raízes permitidas (CRIVO_PATH_ROOTS)")
    roots, areas = [os.path.realpath(r) for r in roots], paths.denied_areas()
    cmd = (ev.get("tool_input") or {}).get("command") or ""
    cwd = ev.get("cwd") or os.getcwd()
    if expands(cmd):
        return paths.deny("substituição de comando ou de variável é proibida no review; escreva o valor direto")
    try:
        segs, writes = split(cmd)
    except ValueError:
        return paths.deny("comando com aspas desbalanceadas")
    if writes:
        return paths.deny("gravar em arquivo é proibido no review")
    for seg in segs:
        r = seg_reason(seg) or path_reason(seg, cwd, roots, areas, paths)
        if r:
            return paths.deny(r)
        if seg[0] == "cd":
            if len(seg) != 2 or seg[1].startswith("-"):
                return paths.deny("use cd com uma pasta do worktree")
            cwd = os.path.join(cwd, os.path.expanduser(seg[1]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
