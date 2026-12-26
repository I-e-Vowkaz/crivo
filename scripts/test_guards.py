"""Testes determinísticos dos hooks de proteção (python3 -I scripts/test_guards.py)."""
import json, os, shutil, subprocess, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__))
HOOKS = os.path.join(HERE, "..", "claude", "hooks")

def run(hook, tool, inp, env=None, cwd=None, drop=()):
    ev = {"tool_name": tool, "tool_input": inp}
    if cwd:
        ev["cwd"] = cwd
    full = {k: v for k, v in {**os.environ, **(env or {})}.items() if k not in drop}
    p = subprocess.run([sys.executable, "-I", os.path.join(HOOKS, hook)],
                       input=json.dumps(ev), capture_output=True, text=True, env=full, cwd=cwd)
    return p.returncode

GIT = [  # (comando, bloqueia?)
    ("git diff origin/dev...HEAD", False),
    ("git -C '/tmp/a b' log --oneline dev..HEAD", False),
    ("git show main:app/x.php", False),
    ("git blame dev -- app/x.php", False),
    ("git merge-tree --write-tree --name-only origin/dev HEAD", False),
    ("grep -rn commit app/", False),
    ("git commit -m x", True),
    ("git -C /tmp/wt commit --amend --no-edit", True),
    ("cd /tmp/wt && git add . && git commit -qm wip", True),
    ("git push origin HEAD", True),
    ("bash -c 'git commit -m x'", True),
    ("git checkout main", True),
    ("git switch -c x origin/dev", True),
    ("git reset --hard origin/homol", True),
    ("git branch -f master HEAD", True),
    ("git checkout feature/PROJ-1", False),
    ("git merge dev", True),
    ("/usr/bin/git -c user.name=x commit -m y", True),
]
fails = 0
for cmd, block in GIT:
    got = run("guard-git.py", "Bash", {"command": cmd}) == 2
    ok = got == block; fails += not ok
    print(("ok  " if ok else "FAIL"), "git    ", "bloqueia" if block else "permite ", cmd)
# guard-paths.py (chat do webhook, texto não confiável): Read/Grep/Glob só dentro das raízes.
# Pasta falsa: HOME com .ssh e .config, a pasta de dados do app dentro dele e o worktree do chat
# dentro da execução; um arquivo fora de tudo e um link simbólico do worktree para ele.
base = os.path.realpath(tempfile.mkdtemp(prefix="guard-paths-"))
home = os.path.join(base, "home")
data = os.path.join(home, ".local", "share", "com.vowkaz.crivo")
run_dir = os.path.join(data, "runs", "r1")
wt = os.path.join(run_dir, "chat-wt")
outside = os.path.join(base, "outside", "segredo.txt")
for d in (os.path.join(wt, "app"), os.path.join(run_dir, "chat-logs"), os.path.join(home, ".ssh"),
          os.path.join(home, ".config", "crivo"), os.path.dirname(outside)):
    os.makedirs(d, exist_ok=True)
for f in (os.path.join(wt, "app", "x.php"), os.path.join(run_dir, "card.md"), os.path.join(home, ".ssh", "id_rsa"),
          os.path.join(home, ".config", "crivo", ".env"), os.path.join(data, "app.db"), outside,
          os.path.join(run_dir, "chat-logs", "chat.log")):
    open(f, "w").close()
os.symlink(outside, os.path.join(wt, "link"))
os.symlink(os.path.join(home, ".ssh"), os.path.join(wt, "chaves"))
os.symlink(outside, os.path.join(wt, "app", "interno"))
os.symlink(outside, os.path.join(wt, "a[x]b"))
ENV = {"HOME": home, "CRIVO_PATH_ROOTS": json.dumps([wt, run_dir]), "CRIVO_PATH_DENY": json.dumps([data])}
# raiz larga demais (o HOME inteiro): os dotfiles continuam negados
ENV_HOME = {**ENV, "CRIVO_PATH_ROOTS": json.dumps([home])}
# como o app passa: da pasta da execução, só o card (arquivo como raiz)
ENV_FILES = {**ENV, "CRIVO_PATH_ROOTS": json.dumps([wt, os.path.join(run_dir, "card.md")])}
PATHS = [  # (ferramenta, entrada, env, bloqueia?, descrição)
    ("Read", {"file_path": os.path.join(wt, "app", "x.php")}, ENV, False, "dentro do worktree"),
    ("Read", {"file_path": "app/x.php"}, ENV, False, "relativo ao worktree"),
    ("Read", {"file_path": os.path.join(run_dir, "card.md")}, ENV, False, "card da execução (--add-dir)"),
    ("Read", {"file_path": os.path.join(wt, "..", "..", "..", "app.db")}, ENV, True, "fuga com .. até o banco"),
    ("Read", {"file_path": "../../../../../../../outside/segredo.txt"}, ENV, True, "fuga com .. relativa"),
    ("Read", {"file_path": os.path.join(wt, "link")}, ENV, True, "link simbólico para fora"),
    ("Read", {"file_path": os.path.join(wt, "chaves", "id_rsa")}, ENV, True, "link simbólico para o ~/.ssh"),
    ("Read", {"file_path": os.path.join(home, ".config", "crivo", ".env")}, ENV, True, ".env do app"),
    ("Read", {"file_path": "~/.ssh/id_rsa"}, ENV, True, "~/.ssh com til"),
    ("Read", {"file_path": os.path.join(home, ".ssh", "id_rsa")}, ENV_HOME, True, "~/.ssh com o HOME como raiz"),
    ("Read", {"file_path": os.path.join(data, "app.db")}, ENV_HOME, True, "banco do app com o HOME como raiz"),
    ("Read", {"file_path": "/etc/passwd"}, ENV, True, "fora de tudo"),
    ("Read", {"file_path": os.path.join(run_dir, "card.md")}, ENV_FILES, False, "arquivo como raiz"),
    ("Read", {"file_path": os.path.join(run_dir, "chat-logs", "chat.log")}, ENV_FILES, True,
     "log da conversa do painel"),
    ("Grep", {"pattern": "senha"}, ENV, False, "Grep sem path (worktree)"),
    ("Grep", {"pattern": "senha", "path": os.path.join(wt, "app")}, ENV, False, "Grep dentro"),
    ("Grep", {"pattern": "ATATT", "path": home}, ENV, True, "Grep no HOME"),
    ("Glob", {"pattern": "**/*.php"}, ENV, False, "Glob relativo"),
    ("Glob", {"pattern": "**/*.php", "path": os.path.join(base, "outside")}, ENV, True, "Glob com path fora"),
    ("Glob", {"pattern": "/**/id_rsa"}, ENV, True, "Glob absoluto"),
    ("Glob", {"pattern": "../../*"}, ENV, True, "Glob com .."),
    ("Glob", {"pattern": "app/**/../../../../*"}, ENV, True, "Glob com .. depois do curinga"),
    ("Read", {"file_path": os.path.join(wt, "app", "x.php")}, {"HOME": home}, True, "sem CRIVO_PATH_ROOTS: nega tudo"),
    ("mcp__atlassian__getJiraIssue", {"issueIdOrKey": "PROJ-1"}, {**ENV, "CRIVO_JIRA_KEY": "PROJ-1"}, False, "o card do PR"),
    ("mcp__atlassian__getJiraIssue", {"issueIdOrKey": "PROJ-2"}, {**ENV, "CRIVO_JIRA_KEY": "PROJ-1"}, True, "outro card"),
    ("mcp__atlassian__getJiraIssue", {"issueIdOrKey": "PROJ-2"}, {**ENV, "CRIVO_JIRA_KEY": ""}, True, "PR sem card"),
    ("mcp__atlassian__getJiraIssue", {"issueIdOrKey": "PROJ-2"}, ENV, False, "etapa do review"),
]
for tool, inp, env, block, why in PATHS:
    drop = () if "CRIVO_PATH_ROOTS" in env else ("CRIVO_PATH_ROOTS", "CRIVO_PATH_DENY")
    got = run("guard-paths.py", tool, inp, env=env, cwd=wt, drop=drop) == 2
    ok = got == block; fails += not ok
    print(("ok  " if ok else "FAIL"), "paths  ", "bloqueia" if block else "permite ", why)
# guard-bash.py (etapas do review): lista de comandos de leitura, sem opção que executa ou grava.
BASH = [  # (comando, bloqueia?)
    ("git diff origin/dev...HEAD -- app/x.php | head -200", False),
    (f"git -C {wt} log --oneline -5", False),
    (f"git -C {wt} diff --stat dev...HEAD", False),
    (f"cd {wt}; cat {run_dir}/card.md; git -C . rev-list --count dev..HEAD", False),
    (f"git -C {base}/outside log", True),
    ("git -C ../../../../../../.. status", True),
    (f"git -C {wt} push origin HEAD", True),
    (f"git -C {wt} -c core.fsmonitor=id status", True),
    (f"git -C {wt} --git-dir={base}/outside log", True),
    (f"git -C {wt} diff --output=x", True),
    ("git show HEAD:app/x.php 2>/dev/null", False),
    ("grep -rn 'function foo(' app/ | sort | uniq -c", False),
    ("rg -n '/etc/api' app 2>&1 | wc -l", False),
    ("sed -n '10,20p;30p' app/x.php", False),
    ("find app -name '*.php' -type f", False),
    (f"cat {run_dir}/card.md", False),
    ("cd app && ls -la", False),
    ("grep -n '$(this)' app/x.php", False),
    ("find . -name x -exec sh -c id ;", True),
    ("find . -delete", True),
    ("git diff --output=/tmp/x", True),
    ("git diff --ext-diff", True),
    ("git -c core.pager=id log", True),
    ("git checkout -- .", True),
    ("GIT_EXTERNAL_DIFF=id git diff", True),
    ("sed -n '1e id' app/x.php", True),
    ("sed -n 'w /tmp/x' app/x.php", True),
    ("sed -i 's/a/b/' app/x.php", True),
    ("rg --pre id foo", True),
    ("cat ~/.ssh/id_rsa", True),
    ("cat $HOME/.ssh/id_rsa", True),
    (f"cat {home}/.s*/id_rsa", True),
    (f"cat {home}/{{.ssh,x}}/id_rsa", True),
    ("cat link", True),
    ("cd app && cat interno", True),
    ("cd; cat .ssh/id_rsa", True),
    ("git diff --no-index app link", True),
    ("cat ../../app.db", True),
    ("grep -R senha .", True),
    (f"grep -f{outside} app/x.php", True),
    ("grep -f../../app.db app/x.php", True),
    ("grep -nf../../app.db app/x.php", True),
    ("grep -flink app/x.php", True),
    ("grep -nflink app/x.php", True),
    ("rg -f../../app.db app", True),
    ("cat < /etc/passwd", True),
    ("cat app/x.php > saida.txt", True),
    ("echo $(id)", True),
    ("echo `id`", True),
    ("cat <(id)", True),
    ("curl https://example.com", True),
    ("npm test", True),
    ("ls; python3 -c 'print(1)'", True),
    ("ls\nbash app/x.sh", True),
    ("cat 'x", True),
    # o que o bash entende diferente de um separador de palavras simples
    ("echo x #'\nid\n#'", True),
    ("printf -v PATH app", True),
    ("test -v 'a[$(id)]'", True),
    ("git grep -nO x", True),
    ("git grep --op=id x", True),
    ("git grep -f app/interno", True),
    ("(echo x)>app/novo", True),
    ("echo x >| app/novo", True),
    ("cat <<X\n$(id)\nX", True),
    (f"cat {home}/.s{{s..s}}h/id_rsa", True),
    ('cat ../$@../../app.db', True),
    (f"cat {home}/.[^x]sh/id_rsa", True),
    ("cd nao-existe; cd ..; cat ../../app.db", True),
    ("cd app || cat interno; cat app/interno", True),
    ("cat 'a[x]b'", True),
    ("cat a[x]b", True),
    ("cat a?x?b", True),
    ("cat l*", True),
    ("git diff --outp=x", True),
    ("grep -n 'a{1,2}' app/x.php | head -3", False),
    ("grep -rnE '(foo|bar)#' app", False),
    ("git log --oneline HEAD~3..HEAD -- 'app/*.php'", False),
]
for cmd, block in BASH:
    got = run("guard-bash.py", "Bash", {"command": cmd}, env=ENV, cwd=wt) == 2
    ok = got == block; fails += not ok
    print(("ok  " if ok else "FAIL"), "bash   ", "bloqueia" if block else "permite ", cmd.replace("\n", "\\n"))
shutil.rmtree(base, ignore_errors=True)
total = len(GIT) + len(PATHS) + len(BASH)
print(f"\n{total-fails}/{total} ok")
sys.exit(1 if fails else 0)
