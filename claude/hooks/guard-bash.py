#!/usr/bin/env python3
"""PreToolUse (Bash) do review: só comandos de leitura, só dentro das raízes permitidas.

O código, o título e os comentários do PR não são confiáveis: um texto neles pode tentar convencer
o agente a rodar algo ou a ler um segredo. Aqui passa uma lista fechada de comandos, sem as opções
que executam ou gravam (`find -exec`, `git --output`, `sed e/w`, `rg --pre`), e nenhum caminho que
exista fora de CRIVO_PATH_ROOTS (mesmas regras do guard-paths.py).

Protocolo de hook do Claude Code: evento em JSON no stdin; código 2 nega e o stderr é o motivo.
"""
import fnmatch, glob, importlib.util, itertools, json, os, re, sys

READERS = {"basename", "cat", "cd", "cut", "dirname", "echo", "false", "find", "git", "grep", "head", "ls",
           "nl", "printf", "pwd", "rg", "sed", "sort", "stat", "tail", "test", "tr", "true", "uniq", "wc"}
GIT_READS = {"blame", "cat-file", "describe", "diff", "for-each-ref", "grep", "log", "ls-files", "ls-tree",
             "merge-base", "merge-tree", "name-rev", "rev-list", "rev-parse", "shortlog", "show", "status"}
DENIED_OPTS = {
    "find": re.compile(r"-(exec|execdir|ok|okdir|delete|fprint.*|fls|files0-from|L|follow)$"),
    "git": re.compile(r"--(ou|ext|textc|op|no-i)|--con(t(e(nt?s?)?)?)?(=|$)|-O"),
    "rg": re.compile(r"--(pre|hostname-bin|follow)|-[a-zA-Z]*L"),
    "grep": re.compile(r"--der|-[a-zA-Z]*R"),
    "sort": re.compile(r"--(o|co|fil)|-[a-zA-Z]*[oT]"),
    "wc": re.compile(r"--f"),
    "printf": re.compile(r"-v"),  # grava variável (PATH) e avalia o índice de um vetor
    "test": re.compile(r"-[vR]$"),  # idem
}
GIT_GREP_DENIED = re.compile(r"-[a-zA-Z]*[Of]")  # -O abre um programa, mesmo junto de outras opções
ADDR = r"(?:\d+|\$|\+\d+|/(?:\\.|[^/\\])*/)"
SED_STEP = re.compile(rf"\s*(?:{ADDR}(?:\s*,\s*{ADDR})?)?\s*!?\s*[pdq=]?\s*")
SAFE_FILES = {"/dev/null"}
MAX_MATCHES = 2000

OPERATOR = re.compile(r"&>>|<<<|<<-|&>|>>|>\||>&|<&|<>|<<|;;|&&|\|\||\|&|[;&|()<>]")
WRITES = {">", ">>", ">|", "&>", "&>>", "<>", ">&"}
EXPANSION = re.compile(r"\$[\w@*#?!$({\[-]")
PLAIN_BRACES = re.compile(r"\{[\w-]*\}")  # `@{0}` e `{}`: o bash não expande
PLAIN_CLASS = re.compile(r"\[!?\w+\]|\[0-9\]")  # o que o glob do Python lê igual ao bash


class Denied(Exception):
    pass


class Word:
    """Uma palavra do shell: `lit` é o texto sem aspas; `pat`, o mesmo com os curingas citados escapados."""

    def __init__(self):
        self.lit = self.pat = ""

    def add(self, text, quoted):
        self.lit += text
        self.pat += re.sub(r"[*?\[]", r"[\g<0>]", text) if quoted else text


def load_paths():
    here = os.path.dirname(os.path.realpath(__file__))
    spec = importlib.util.spec_from_file_location("guard_paths", os.path.join(here, "guard-paths.py"))
    mod = importlib.util.module_from_spec(spec)
    sys.dont_write_bytecode = True
    spec.loader.exec_module(mod)
    return mod


def lex(cmd):
    """Palavras (`Word`) e operadores (`str`), pelas regras do bash.

    O que o shell trocaria por outro texto (variável, comando, chaves, comentário) é recusado: o
    hook precisa ver exatamente o que vai rodar.
    """
    toks, word, i = [], None, 0

    def expansion(at):
        if cmd[at] == "`" or EXPANSION.match(cmd, at):
            raise Denied("substituição de comando ou de variável é proibida no review; escreva o valor direto "
                         "(ou use aspas simples no padrão)")

    while i < len(cmd):
        c = cmd[i]
        if c in " \t\n":
            if word:
                toks.append(word)
            word = None
            if c == "\n":
                toks.append(";")
            i += 1
            continue
        op = OPERATOR.match(cmd, i)
        if op:
            op = op.group()
            if cmd[i:i + 2] in ("<(", ">("):
                raise Denied("substituição de processo é proibida no review")
            if op.startswith("<<") and op != "<<<":
                raise Denied("heredoc é proibido no review")
            if word and op == "(":
                raise Denied("parêntese colado numa palavra é proibido no review; use aspas")
            if word and not (op[0] in "<>" and word.lit.isdigit()):  # `2>`: o número é do redirecionamento
                toks.append(word)
            word = None
            toks.append(op)
            i += len(op)
            continue
        if c == "#" and word is None:
            raise Denied("comentário no comando é proibido no review")
        if cmd.startswith("\\\n", i):
            i += 2
            continue
        start, word = word is None, word or Word()
        if c == "\\":
            if i + 1 == len(cmd):
                raise Denied("comando termina em barra invertida")
            word.add(cmd[i + 1], True)
            i += 2
        elif c == "'":
            end = cmd.find("'", i + 1)
            if end < 0:
                raise Denied("comando com aspas desbalanceadas")
            word.add(cmd[i + 1:end], True)
            i = end + 1
        elif c == '"':
            i += 1
            while cmd[i:i + 1] != '"':
                if i >= len(cmd):
                    raise Denied("comando com aspas desbalanceadas")
                if cmd[i] == "\\" and cmd[i + 1:i + 2] and cmd[i + 1] in '"\\$`\n':
                    word.add("" if cmd[i + 1] == "\n" else cmd[i + 1], True)
                    i += 2
                    continue
                expansion(i)
                word.add(cmd[i], True)
                i += 1
            i += 1
        elif c == "~" and start:
            if cmd[i + 1:i + 2] not in ("", "/", " ", "\t", "\n", ";", "&", "|", ")", "<", ">"):
                raise Denied("`~nome` é proibido no review; escreva o caminho")
            word.add(os.path.expanduser("~"), True)
            i += 1
        else:
            expansion(i)
            if cmd[i:i + 2] in ("$'", '$"'):
                raise Denied("aspas com `$` são proibidas no review")
            m = {"{": PLAIN_BRACES, "[": PLAIN_CLASS}.get(c)
            m = m and m.match(cmd, i)
            if c in "{[" and not m:
                raise Denied(f"`{c}` fora de aspas é proibido no review; use aspas ou escreva cada caminho")
            text = m.group() if m else c
            word.add(text, False)
            i += len(text)
    if word:
        toks.append(word)
    return toks


def split(toks):
    """Comandos simples, cada um com o operador de antes, o de depois e a profundidade de parênteses."""
    segs, seg, before, depth, i = [], [], None, 0, 0
    while i < len(toks):
        t = toks[i]
        if isinstance(t, Word):
            seg.append(t)
        elif t[0] in "<>" or t.startswith("&>"):
            target = toks[i + 1] if i + 1 < len(toks) else None
            if not isinstance(target, Word):
                raise Denied("redirecionamento sem arquivo")
            copies_fd = t in (">&", "<&") and re.fullmatch(r"\d+|-", target.lit)
            if t in WRITES and not copies_fd and target.lit not in SAFE_FILES:
                raise Denied("gravar em arquivo é proibido no review")
            if t in ("<", "<<<") or (t == "<&" and not copies_fd):
                seg.append(target)
            i += 1
        else:
            if seg:
                segs.append((seg, before, t, depth))
            seg, before = [], t
            depth += {"(": 1, ")": -1}.get(t, 0)
        i += 1
    if seg:
        segs.append((seg, before, None, depth))
    return segs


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


def seg_reason(cmd, args):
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
        if args[0] == "grep" and any(GIT_GREP_DENIED.match(a) for a in args[1:]):
            return "git grep com -O ou -f é proibido no review"
    if cmd == "sed":
        return sed_reason(args)
    if cmd == "uniq" and any(not a.startswith("-") for a in args):
        return "uniq com arquivo é proibido no review"
    bad = DENIED_OPTS.get(cmd)
    for a in args:
        if bad and bad.match(a):
            return f"{cmd} {a} é proibido no review"
    return None


def pieces(tok):
    """O argumento inteiro e o caminho que ele pode levar junto (`--file=x`, `-f/x`, `-f../x`, `-nfx`)."""
    # não dá para saber em que letra as opções juntas acabam: confere o que sobra depois de cada uma
    short = re.match(r"-\w+", tok)
    stuck = [tok[i:] for i in range(2, short.end() + 1)] if short else []
    return {tok, *tok.split("="), *stuck} - {""}


def word_reason(word, cwds, roots, areas, paths):
    if word.lit in SAFE_FILES:
        return None
    for cwd in cwds:
        found = set()
        for p in pieces(word.lit):
            for full in {os.path.join(cwd, p), os.path.join(cwd, os.path.expanduser(p))}:
                if ".." in p.split("/") or os.path.lexists(full):
                    found.add(full)
        for p in pieces(word.pat):
            if not glob.has_magic(p):
                continue
            # antes do bash 5.2, `.*` também casa com `..`
            if any(glob.has_magic(c) and fnmatch.fnmatchcase("..", c) and c.startswith(".") for c in p.split("/")):
                return "curinga que casa com `..` é proibido no review"
            matches = list(itertools.islice(glob.iglob(os.path.join(glob.escape(cwd), p)), MAX_MATCHES + 1))
            if len(matches) > MAX_MATCHES:
                return "curinga com arquivos demais; use uma pasta mais específica"
            found.update(matches)
        for f in found:
            r = paths.reason(os.path.realpath(f), roots, areas)
            if r:
                return r
    return None


def path_reason(seg, cwds, roots, areas, paths):
    args = seg[1:]
    if seg[0].lit == "git":  # depois de `-C pasta`, os caminhos são relativos a ela
        while args and args[0].lit.startswith("-"):
            if args[0].lit == "-C" and len(args) > 1:
                r = word_reason(args[1], cwds, roots, areas, paths)
                if r:
                    return r
                cwds = {os.path.join(c, args[1].lit) for c in cwds}
                args = args[1:]
            args = args[1:]
    for w in args:
        r = word_reason(w, cwds, roots, areas, paths)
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
    # pastas em que o comando pode estar: um `cd` que talvez não rode deixa as duas possíveis
    cwds = {ev.get("cwd") or os.getcwd()}
    try:
        segs = split(lex(cmd))
    except Denied as e:
        return paths.deny(str(e))
    for seg, before, after, depth in segs:
        lits = [w.lit for w in seg]
        r = seg_reason(lits[0], lits[1:]) or path_reason(seg, cwds, roots, areas, paths)
        if r:
            return paths.deny(r)
        if lits[0] == "cd":
            if len(seg) != 2 or lits[1].startswith("-") or glob.has_magic(seg[1].pat):
                return paths.deny("use cd com uma pasta do worktree")
            # o cd do bash desfaz o `..` no texto, sem seguir o link simbólico
            moved = {os.path.normpath(os.path.join(c, lits[1])) for c in cwds}
            sure = (depth == 0 and before in (None, ";") and after in (None, ";", "&&")
                    and all(os.path.isdir(d) and os.access(d, os.X_OK) for d in moved))
            cwds = moved if sure else cwds | moved
            if len(cwds) > 16:
                return paths.deny("cd demais num comando só")
    return 0


if __name__ == "__main__":
    # hook que quebra sai com 1, e o Claude Code deixaria o comando rodar
    try:
        code = main()
    except Exception as e:  # noqa: BLE001
        print(f"Bloqueado pelo PR Review Orchestrator: não consegui conferir o comando ({type(e).__name__}).", file=sys.stderr)
        code = 2
    sys.exit(code)
