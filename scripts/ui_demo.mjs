// Prova das telas: abre o build do front (`npm run build` antes) num Chrome sem janela, com perfil
// temporário, a CSP do app e um backend falso no lugar do Rust.
//   node scripts/ui_demo.mjs [pasta para as imagens]
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, normalize } from "node:path";

const root = join(import.meta.dirname, "..");
const shots = process.argv[2];
const csp = JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"))).app.security.csp;
const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".woff2": "font/woff2" };

// roda na página, antes do app
function backend() {
  const now = "2026-12-01T10:00:00Z";
  const EVIL = `Falta teste. [link](https://example.com/x) <img src=x onerror="window.pwned=1"><form action="https://example.com"><button>Entrar</button></form><script>window.pwned=1</` + `script>`;
  const pr = (id, category) => ({ id, repo: "site", provider: "github", owner: "acme", bb_id: id, title: `PR ${id}`, url: "https://example.com", author: "ana",
    category, changes_requested: false, changed_since_sync: false, approved_by_me: false, reviewed_sha: null, needs_rereview: false,
    same_commits_reviewed_at: null, reviewers: [], source_branch: `b${id}`, dest_branch: "main", updated_on: now, peer: null, comment_count: 1, fix: null,
    last_run: category === "review_requested" ? run(id) : null });
  const run = (id) => ({ id: `r${id}`, status: "completed", stage: null, started_at: now, findings: 1, high: 1, improvements: 0, warning: null, outdated: false });
  const finding = { seq: 1, kind: "bug", severity: "high", file: "soma.js", line: 1, title: "A soma subtrai", description: "x", steps: [], validation: "ok", in_diff: true,
    markdown: EVIL, impact: "x", confidence: "confirmed", audit_decision: "confirmado" };
  const full = (rid) => ({ ...run(1), id: rid, pr_id: 1, repo_slug: null, branch: null, audit_status: "completed", quality_status: "completed", card_key: null,
    finished_at: now, cost_usd: 0.3, error: null, rc_status: null, rc_summary: null, rc_sent_url: null, run_dir: "/tmp/x", findings: [finding], resolved: [],
    log: [], steps: [], calls: [], card_check: null, delivery: null, risks: [], delivery_text: null });
  const comment = (id, status) => ({ id, seq: id, bb_comment_id: id, finding_run_id: null, finding_seq: null, author: "ana", body: EVIL, path: "soma.js", line: 1,
    outdated: false, url: null, created_on: now, replies: [], status, explanation: "A soma subtrai.", error: null, applied_at: null, messages: [],
    edits: [{ file: "soma.js", line: 1, end_line: 1, existing_code: "a - b", improved_code: "a + b" }] });
  const fix = { id: "f1", kind: "pr", pr_id: 2, repo_slug: null, branch: null, base_branch: null, status: "ready", stage: "pronto", error: null, cost_usd: 0.1,
    base_sha: "a", card_key: null, commit_sha: null, commit_subject: null, pushed_at: null, created_at: now, run_dir: "/tmp/f", busy: false, terminal: false,
    comments: [comment(1, "procede"), comment(2, "procede")] };
  const branch = { name: "b9", date: now, sha: "a".repeat(40), subject: "s", upstream: null, track: "", head: true, last_run: run(9), fix: null };
  const store = { "github.repos": ["acme/site"], "repos.root": "/home/dev/codigo", "bitbucket.repos": [] };
  const calls = (window.calls = []);
  window.hold = null; // promessa que segura a leitura das configurações
  const answers = {
    list_prs: () => ({ prs: [pr(1, "review_requested"), pr(3, "review_requested"), pr(2, "authored")], last_sync: now }),
    sync_prs: () => ({ user: "eu", repos: [], requests: 1 }),
    review_get: (a) => full(a.runId), chat_get: () => ({ messages: [], busy: false }), review_published: () => ({}), review_comment_text: () => ["x"],
    fix_get: () => fix, fix_get_branch: () => null,
    fix_approve: (a) => { Object.assign(fix.comments.find((c) => c.id === a.commentId), { status: "applied", applied_at: now }); return ["soma.js"]; },
    local_branches: () => [{ slug: "site", kind: "outro", base: "main", last_commit: now, error: null, branches: [branch] }],
    diff_files: () => ({ files: [], base_sha: "a", head_sha: "b", commits_after: 0 }),
    triggers_list: () => [], node_runtimes: () => [], trigger_scripts: () => [],
    usage_get: () => ({ runs_completed: 0, cost_avg: 0, cost_min: 0, cost_max: 0, cost_total: 0, agents: [], recent: [] }),
    roadmap_get: () => {
      if (window.offline) throw "GitHub: sem rede";
      return { now: [], next: [{ number: 20, title: "<b>Pedido aceito</b>", url: "https://github.com/I-e-Vowkaz/crivo/issues/20" }],
        done: [{ number: 7, title: "Suporte a GitHub", url: "https://github.com/I-e-Vowkaz/crivo/issues/7" }] };
    },
    setting_get: async (a) => { await window.hold; return store[a.key] ?? null; },
    setting_set: (a) => { store[a.key] = a.value; },
    app_info: () => ({ version: "0", db_path: "/x", schema_version: 17, schema_latest: 17, keyring_error: null }),
    secret_status: (a) => ({ kind: a.kind, saved: false }), bitbucket_account: () => null, claude_limit_get: () => null,
    claude_login_get: () => ({ status: "ready", sign_in: "none", url: null, account: null, refused: false, from_env: null }),
    webhook_get: async () => { await window.hold; return { enabled: false, port: 8377, bind: "127.0.0.1", max_parallel: 5, post_improvements: true,
      secret_saved: true, address: null, error: null, log: [] }; },
  };
  let n = 0;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    transformCallback: () => ++n,
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
    invoke: async (cmd, args = {}) => {
      calls.push([cmd, args]);
      if (cmd.startsWith("plugin:")) return ++n;
      if (!answers[cmd]) throw `sem resposta falsa: ${cmd}`;
      return structuredClone(await answers[cmd](args));
    },
  };
}

const server = createServer((req, res) => {
  const path = normalize(new URL(req.url, "http://x").pathname);
  const file = join(root, "dist", path === "/" ? "index.html" : path);
  try {
    const body = readFileSync(file);
    res.writeHead(200, { "Content-Type": types[extname(file)] ?? "application/octet-stream", "Content-Security-Policy": csp }).end(body);
  } catch {
    res.writeHead(404).end();
  }
});
await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
const url = `http://127.0.0.1:${server.address().port}/`;
const profile = mkdtempSync(join(tmpdir(), "crivo-ui-"));
const chrome = spawn(process.env.CHROME ?? "google-chrome", ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
  "--no-first-run", "--disable-extensions", "--window-size=1400,900", "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
let fails = 0;
const check = (what, ok, detail) => {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok || detail === undefined ? "" : `: ${JSON.stringify(detail)}`}`);
  if (!ok) fails++;
};
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));

try {
  const port = await new Promise((ok, no) => {
    let text = "";
    chrome.stderr.on("data", (d) => { const m = (text += d).match(/127\.0\.0\.1:(\d+)\/devtools/); if (m) ok(m[1]); });
    chrome.on("error", no);
    setTimeout(() => no(new Error("o Chrome não abriu")), 20_000);
  });
  const page = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === "page");
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((ok) => ws.addEventListener("open", ok));
  let id = 0;
  const waiting = new Map(), problems = [];
  ws.addEventListener("message", (m) => {
    const d = JSON.parse(m.data);
    if (d.id) return waiting.get(d.id)?.(d.result ?? d);
    if (d.method === "Runtime.exceptionThrown") problems.push(d.params.exceptionDetails.exception?.description ?? d.params.exceptionDetails.text);
    if (d.method === "Runtime.consoleAPICalled" && ["error", "warning"].includes(d.params.type)) problems.push(d.params.args.map((a) => a.value ?? a.description).join(" "));
    if (d.method === "Log.entryAdded" && d.params.entry.level === "error" && !attack(d.params.entry)) problems.push(d.params.entry.text);
  });
  // o que o texto malicioso tenta e a CSP barra, a imagem falsa dele e o ícone da aba (o app não tem)
  const attack = (e) => /inline event handler/.test(e.text) || /\/(x|favicon\.ico)$/.test(e.url ?? "");
  const send = (method, params = {}) => new Promise((ok) => { waiting.set(++id, ok); ws.send(JSON.stringify({ id, method, params })); });
  const js = async (expression) => {
    const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? expression);
    return r.result.value;
  };
  const shot = async (name) => shots && writeFileSync(join(shots, `${name}.png`), Buffer.from((await send("Page.captureScreenshot")).data, "base64"));
  const button = (text, scope = "document") => `[...${scope}.querySelectorAll("button")].find((b) => b.textContent.trim().startsWith(${JSON.stringify(text)}) && b.offsetParent)`;
  const click = async (text, scope) => { await js(`${button(text, scope)}.click()`); await sleep(300); };
  const type = (sel, text) => js(`(() => { const e = [...document.querySelectorAll(${JSON.stringify(sel)})].find((x) => x.offsetParent); e.value = ${JSON.stringify(text)}; e.dispatchEvent(new Event("input", { bubbles: true })); })()`);
  const text = () => js("document.body.innerText");
  const called = (cmd) => js(`window.calls.filter((c) => c[0] === ${JSON.stringify(cmd)}).map((c) => c[1])`);

  for (const d of ["Page", "Runtime", "Log"]) await send(`${d}.enable`);
  await send("Page.addScriptToEvaluateOnNewDocument", { source: `(${backend})()` });
  await send("Page.navigate", { url });
  await sleep(1500);

  check("abre em Para eu revisar", (await text()).includes("PR 1"));
  await js(`[...document.querySelectorAll("tr")].find((r) => r.innerText.includes("PR 1")).click()`);
  await sleep(600);
  await shot("review");
  check("painel do review abre", (await text()).includes("A soma subtrai"), await called("review_get"));

  await click("Meus PRs");
  await js(`[...document.querySelectorAll("tr")].find((r) => r.innerText.includes("PR 2")).click()`);
  await sleep(500);
  await shot("comentarios");
  check("HTML do comentário não vira formulário nem script",
    await js(`!document.querySelector(".md form, .md button, .md script, .md [onerror]") && !window.pwned`));
  await js(`document.querySelector(".md a").click()`);
  await sleep(200);
  check("link do comentário abre no navegador, e o app fica", (await js("location.href")) === url && (await called("plugin:opener|open_url")).length === 1);

  await click("Conversar");
  await type(".composer textarea", "rascunho que não pode sumir");
  await js(`window.dispatchEvent(new Event("focus"))`);
  await sleep(400);
  check("o rascunho resiste à releitura", (await js(`[...document.querySelectorAll(".composer textarea")].map((t) => t.value).join()`)).includes("não pode sumir"));
  await click("Comentários", `document.querySelector(".panel-tabs")`);
  await click("Aprovar e aplicar");
  check("aprovar grava só o item clicado", JSON.stringify(await called("fix_approve")) === '[{"commentId":1}]', await called("fix_approve"));
  check("commit espera o outro item", await js(`${button("Commit e push")}.disabled`));

  await click("Minhas branches");
  await js(`document.querySelector("details.project summary").click()`);
  await sleep(300);
  await js(`document.querySelector("details.project tr").click()`);
  await sleep(500);
  await click("Conversa", `document.querySelector(".panel")`);
  await type(".composer textarea", "pergunta pela metade");
  await click("Correções", `document.querySelector(".panel")`);
  await click("Review", `document.querySelector(".panel")`);
  check("trocar Review e Correções guarda a pergunta", (await js(`[...document.querySelectorAll(".composer textarea")].map((t) => t.value).join()`)).includes("pela metade"));
  await shot("branch");

  await js("window.hold = new Promise((ok) => (window.release = ok)); 0");
  await click("Configurações");
  const save = `[...document.querySelectorAll("button")].filter((b) => b.textContent.trim().startsWith("Salvar") && b.type === "submit")`;
  check("Salvar espera as configurações carregarem", await js(`${save}.length > 2 && ${save}.every((b) => b.disabled)`));
  await js("window.release()");
  await sleep(500);
  await click("Salvar repositórios");
  check("salvar mantém o que estava gravado", JSON.stringify((await called("setting_set")).at(-1)) === '{"key":"github.repos","value":["acme/site"]}', await called("setting_set"));
  await shot("configuracoes");

  await click("Roadmap");
  const roadmap = await text();
  check("roadmap mostra os três grupos e o título como texto",
    ["Agora", "Nada em andamento", "Depois", "<b>Pedido aceito</b>", "Já saiu", "Suporte a GitHub"].every((t) => roadmap.includes(t)), roadmap);
  await shot("roadmap");
  await click("Pedir algo");
  check("Pedir algo abre o formulário no navegador", (await called("plugin:opener|open_url")).at(-1).url.endsWith("/issues/new?template=pedido.yml"));
  await js("window.offline = true");
  await click("Recarregar");
  const offline = await text();
  check("roadmap sem rede mostra o erro e mantém a lista", ["sem rede", "Suporte a GitHub"].every((t) => offline.includes(t)));
  await js("window.offline = false");
  await click("Recarregar");
  check("recarregar tira o erro", !(await text()).includes("sem rede"));

  for (const t of ["Gatilhos", "Uso", "Para eu revisar"]) await click(t);
  check("nenhum erro no console", !problems.length, problems);
  ws.close();
} finally {
  chrome.kill();
  await new Promise((ok) => (chrome.exitCode !== null ? ok() : chrome.on("exit", ok)));
  server.close();
  try {
    rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  } catch (e) {
    // um processo do Chrome ainda pode gravar no perfil: sobra de /tmp não reprova as telas
    console.warn(`aviso: não apaguei ${profile}: ${e.message}`);
  }
}
console.log(`\n${fails ? `${fails} falha(s)` : "tudo certo"}`);
process.exit(fails ? 1 : 0);
