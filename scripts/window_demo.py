#!/usr/bin/env python3
"""Prova da janela única: abre o app numa pasta temporária, abre de novo várias vezes e confere que a
primeira janela continua viva. Abre uma janela de verdade. Rode depois de `cargo build`:
  python3 scripts/window_demo.py [binário]
"""
import os, pathlib, shutil, subprocess, sys, tempfile, time

BIN = pathlib.Path(__file__).resolve().parent.parent / "src-tauri/target/debug/pr-review-orchestrator"


def main():
    binary = sys.argv[1] if len(sys.argv) > 1 else BIN
    base = pathlib.Path(tempfile.mkdtemp(prefix="crivo-janela-"))
    env = os.environ | {"HOME": str(base), "XDG_DATA_HOME": f"{base}/data"}
    data, fails = base / "data/com.vowkaz.crivo", []

    def check(what, ok):
        print(f"{'ok  ' if ok else 'FAIL'} {what}")
        if not ok:
            fails.append(what)

    first = subprocess.Popen([binary], env=env)
    try:
        time.sleep(6)
        check("a janela abriu", first.poll() is None and (data / "app.pid").read_text() == str(first.pid))
        again = [subprocess.run([binary], env=env, timeout=15, capture_output=True, text=True) for _ in range(5)]
        check("abrir de novo sai na hora", all(r.returncode == 0 and "já está aberto" in r.stderr for r in again))
        time.sleep(5)
        check("a primeira janela segue viva", first.poll() is None)
        first.kill()
        first.wait()
        first = subprocess.Popen([binary], env=env)
        time.sleep(4)
        check("depois de morta à força, abre outra", first.poll() is None)
        subprocess.run([binary], env=env, timeout=15, capture_output=True)
        time.sleep(3)
        check("e ela também atende", first.poll() is None)
    finally:
        first.kill()
        first.wait()
        shutil.rmtree(base, ignore_errors=True)
    print(f"\n{'tudo certo' if not fails else f'{len(fails)} falha(s)'}")
    sys.exit(bool(fails))


if __name__ == "__main__":
    main()
