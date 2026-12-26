#!/usr/bin/env python3
"""Prova do Bitbucket de ponta a ponta: sync, review, publicação e resposta a comentário.

API do Bitbucket e `claude` falsos, numa pasta temporária. Rode `cargo build` em src-tauri antes:
  python3 scripts/bitbucket_demo.py
"""
import hashlib, hmac, json, os, pathlib, shutil, signal, socket, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import webhook_demo as demo

BOT, ANA = "{b0t}", "{ana}"
SCOPES = "read:pullrequest:bitbucket, read:repository:bitbucket, read:user:bitbucket, write:pullrequest:bitbucket"
PULLS = "/2.0/repositories/acme/site/pullrequests"


def make_pull(number, src, dest, **extra):
    # a API do Bitbucket devolve o commit com 12 caracteres
    return {"id": number, "title": "Ajuste na soma", "description": "", "state": "OPEN", "draft": False,
            "created_on": "2026-12-01T00:00:00Z", "updated_on": "2026-12-01T00:00:00Z", "comment_count": 0,
            "links": {"html": {"href": f"https://example.com/pr/{number}"}},
            "author": {"uuid": ANA, "display_name": "Ana"}, "reviewers": [], "participants": [],
            "source": {"branch": {"name": demo.BRANCHES[number]}, "commit": {"hash": src[:12]},
                       "repository": {"full_name": "acme/site"}},
            "destination": {"branch": {"name": "main"}, "commit": {"hash": dest[:12]},
                            "repository": {"full_name": "acme/site"}}} | extra


def bitbucket_api(pulls, posts, repo):
    class Api(BaseHTTPRequestHandler):
        def reply(self, body, status=200):
            raw = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("X-Oauth-Scopes", SCOPES)
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            path = self.path.split("?")[0]
            pages = {"/2.0/user": {"uuid": BOT, "display_name": "Crivo", "account_id": "bot-1"},
                     "/2.0/repositories/acme": {"size": 1, "values": []},
                     "/2.0/repositories/acme/site": repo,
                     PULLS: {"values": [p for p in pulls.values() if p["state"] == "OPEN"]},
                     f"{PULLS}/7/comments/1": {"id": 1, "user": {"uuid": BOT}}}
            pages |= {f"{PULLS}/{n}": p for n, p in pulls.items()}
            self.reply(pages.get(path, {}), 200 if path in pages else 404)

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            posts.append((self.path, body))
            # na PR 8 o Bitbucket recusa a âncora do comentário
            if "/8/" in self.path and "inline" in body:
                return self.reply({"error": {"message": "inline inválido"}}, 400)
            self.reply({"id": len(posts), "links": {"html": {"href": "https://example.com/c"}}}, 201)

        def log_message(self, *_):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Api)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}/2.0"


def send(url, event, body, secret=demo.SECRET):
    raw = json.dumps(body | {"repository": {"full_name": "acme/site"}}).encode()
    headers = {"X-Event-Key": event, "X-Request-UUID": str(time.time()), "Content-Type": "application/json",
               "X-Hub-Signature": "sha256=" + hmac.new(secret.encode(), raw, hashlib.sha256).hexdigest()}
    try:
        return urllib.request.urlopen(urllib.request.Request(url, raw, headers), timeout=5).status
    except urllib.error.HTTPError as e:
        return e.code


def main():
    if not demo.BIN.is_file():
        sys.exit(f"não achei {demo.BIN}; rode `cargo build` em src-tauri")
    base = pathlib.Path(tempfile.mkdtemp(prefix="crivo-bitbucket-"))
    posts, log, fails, proc = [], [], [], None

    def check(what, ok, detail=""):
        print(f"{'ok  ' if ok else 'FAIL'} {what}", flush=True)
        if not ok:
            fails.append(what)
            print(detail or "\n".join(log[-25:]))

    def wait(test, seconds=45):
        end = time.time() + seconds
        while time.time() < end and not test():
            time.sleep(0.1)
        return bool(test())

    logged = lambda *parts: any(all(p in line for p in parts) for line in log)
    to = lambda number: [b for path, b in posts if path == f"{PULLS}/{number}/comments"]

    try:
        (base / "bin").mkdir()
        (base / "projects").mkdir()
        (base / "bin/claude").write_text(demo.FAKE_CLAUDE)
        (base / "bin/claude").chmod(0o755)
        shas, dest = demo.make_repo(base)
        pulls, repo = {}, {"is_private": True, "full_name": "acme/site"}
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = {"PATH": f"{base}/bin:{os.environ['PATH']}", "HOME": str(base), "XDG_DATA_HOME": f"{base}/data",
               "CRIVO_BITBUCKET_API": bitbucket_api(pulls, posts, repo), "CRIVO_SECRET_BITBUCKET_TOKEN": "token-falso-123",
               "CRIVO_SECRET_WEBHOOK_SECRET": demo.SECRET, "DBUS_SESSION_BUS_ADDRESS": "unix:path=/nonexistent"}
        conf = ["--email", "bot@example.com", "--workspace", "acme", "--bitbucket-repos", "site", "--repos-root",
                f"{base}/projects", "--scope", "all", "--webhook-port", str(port), "--webhook-bind", "127.0.0.1"]
        r = subprocess.run([demo.BIN, "configure", *conf], env=env, capture_output=True, text=True)
        check("configura e valida o token", r.returncode == 0, r.stdout + r.stderr)
        proc = subprocess.Popen([demo.BIN, "serve"], env=env, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL, text=True)
        threading.Thread(target=lambda: log.extend(iter(proc.stderr.readline, "")), daemon=True).start()
        check("o receptor subiu", wait(lambda: logged("ouvindo em")))
        url = f"http://127.0.0.1:{port}/webhook"

        pulls[7] = make_pull(7, shas[7], dest)
        check("assinatura errada: 401", send(url, "pullrequest:created", {"pullrequest": pulls[7]}, "outro") == 401)
        send(url, "pullrequest:created", {"pullrequest": pulls[7]})
        check("review publicado", wait(lambda: logged("site#7", "1 publicado(s)")))
        check("achado sai na linha do arquivo", [b.get("inline") for b in to(7)] == [{"path": "soma.js", "to": 1}], to(7))
        send(url, "pullrequest:updated", {"pullrequest": pulls[7]})
        check("mesmo commit: não revisa de novo", wait(lambda: logged("site#7", "já foi revisado"), 10) and len(to(7)) == 1)

        pulls[8] = make_pull(8, shas[8], dest)
        send(url, "pullrequest:created", {"pullrequest": pulls[8]})
        check("âncora recusada: vira comentário geral", wait(lambda: logged("site#8", "1 publicado(s)"))
              and ["inline" in b for b in to(8)] == [True, False] and "soma.js:1" in json.dumps(to(8)[1]), to(8))

        def comment(cid, uuid, text, **extra):
            who = {"uuid": uuid, "account_id": uuid.strip("{}"), "type": "user"} | extra
            send(url, "pullrequest:comment_created", {"pullrequest": {"id": 7}, "comment": {
                "id": cid, "parent": {"id": 1}, "user": who, "content": {"raw": text}, "inline": {"path": "soma.js", "to": 1}}})

        comment(90, BOT, "eu mesmo")
        comment(91, "{outro-bot}", "oi", type="AppUser")
        comment(92, ANA, "por que subtrai?")
        comment(92, ANA, "por que subtrai?")
        check("responde a pessoa, uma vez, na mesma conversa", wait(lambda: len(to(7)) > 1)
              and not wait(lambda: len(to(7)) > 2, 4) and to(7)[1].get("parent") == {"id": 92}, to(7))

        repo["is_private"] = False
        comment(93, ANA, "e agora?")
        check("repositório público: não responde a quem pode ser de fora",
              wait(lambda: logged("93", "repositório público"), 10) and len(to(7)) == 2)
        repo["is_private"] = True

        other = {"repository": {"full_name": "visita/site"}}
        pulls[9] = make_pull(9, shas[9], dest)
        pulls[9]["source"] |= other
        send(url, "pullrequest:created", {"pullrequest": pulls[9]})
        check("PR de fork: recusado com motivo, sem review", wait(lambda: logged("site#9", "fork"), 40)
              and not logged("site#9", "iniciado"))

        pulls[7]["state"] = "MERGED"
        send(url, "pullrequest:fulfilled", {"pullrequest": pulls[7]})
        check("PR mesclado: arquivos apagados", wait(lambda: logged("site#7", "arquivos apagados")))
        proc.send_signal(signal.SIGTERM)
        check("para sem erro", proc.wait(40) == 130)
    finally:
        if proc and proc.poll() is None:
            proc.kill()
            proc.wait()
        shutil.rmtree(base, ignore_errors=True)
    print(f"\n{'tudo certo' if not fails else f'{len(fails)} falha(s)'}")
    sys.exit(bool(fails))


if __name__ == "__main__":
    main()
