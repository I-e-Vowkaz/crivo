# Crivo

App desktop (Tauri 2, Rust e Vue 3) que revisa pull requests do GitHub e do Bitbucket com agentes do Claude Code. A janela atende uma pessoa; o `serve` atende um servidor. O pacote e o executável se chamam `pr-review-orchestrator`, e o nome fica assim: instalações, units e skills dependem dele.

## O caminho de um review

1. `review::launch` cria a execução e um worktree no commit exato do PR. O clone da pessoa não muda.
2. Sonnet revisa, o app confere cada `arquivo:linha`, Haiku propõe melhorias, um juiz dá nota, Opus audita os bugs, o card (se houver) é conferido critério a critério, e o `delivery-reporter` relata o que o PR fez contra o que foi pedido.
3. `review/publish.rs` é o único caminho para publicar achados no PR.

| | App | `serve` |
| --- | --- | --- |
| PRs | `sync.scope`: `mine` (padrão) ou `all` | sempre todos |
| Início | clique, ou webhook com o app aberto | webhook |
| PR perdido | recupera o que mudou desde a última vez no ar | recupera todos sem review |
| Publicação | depois da confirmação, ou `webhook.auto_publish` | automática, só comentário |

## O que usar

| Para | Use |
| --- | --- |
| Ambiente | Node 22+, npm, Rust estável, WebKitGTK 4.1, Python 3 (hooks) |
| Claude | o comando `claude` instalado, com o login da própria pessoa |
| Banco | SQLite com `rusqlite`; migrations em `src-tauri/src/db/migrations` |
| Segredos | cofre do sistema (`keyring`), ou variável, arquivo e systemd no servidor |
| Webhook | `hyper` com HMAC-SHA256 |
| Interface | Vue 3 com `<script setup lang="ts">`, sem biblioteca de componentes |
| Testes | `cargo test`, `node --test` e `scripts/test_guards.py` |

Não use Docker para desenvolver. O `packaging/deb` já existia e é opcional.

## Comandos

- `npm run tauri dev`: abre o app em desenvolvimento
- `cd src-tauri && cargo test --lib`, `npm test` e `npm run build`: rode os três antes de dar algo por pronto
- `npm run tauri build -- --no-bundle`: só o executável; sem a opção, gera também o `.rpm`
- `npm run assets`: gera `src/tokens.css`, `docs/tokens.css` e `docs/art.js`; rode depois de mudar `tokens.json` ou `art.ts`
- `npm run art`: mostra os quadros da peneira no terminal; `npm run art reviewing -- --play` anima
- `python3 scripts/webhook_demo.py`: prova o webhook de ponta a ponta, com GitHub e `claude` falsos; `--janela` testa o receptor do app
- `python3 scripts/bitbucket_demo.py`: o mesmo com o Bitbucket, mais a resposta a comentário
- `python3 scripts/fix_demo.py`: prova a correção de comentários, do pedido ao push, com um committer que tenta trapacear
- `node scripts/ui_demo.mjs`: prova as telas num Chrome sem janela, com backend falso; rode depois de `npm run build`
- `python3 scripts/window_demo.py`: prova que abrir o app de novo não derruba o primeiro (abre uma janela)

**Nunca rode o app ou os comandos contra o banco real para testar.** Ele fica em `~/.local/share/com.vowkaz.crivo` e migra ao abrir. Aponte `HOME` e `XDG_DATA_HOME` para uma pasta temporária.

## Onde fica cada coisa

- `src-tauri/src/hosting/`: tudo que depende do provedor. `RepoRef` não usa rede; `Provider` é o cliente autenticado. O resto do app não compara o nome do provedor.
- `src-tauri/src/review/`: as etapas, o chat, os repositórios relacionados e a publicação
- `src-tauri/src/cleanup.rs`: apaga os arquivos dos PRs mesclados ou recusados
- `src-tauri/src/webhook/`: `server` (HTTP e assinatura), `event`, `receiver` (o laço, igual no app e no `serve`), `sweep` (a varredura de 15 em 15 min), `review_job`, `comment_job`, `control` (liga e desliga pela tela)
- `src-tauri/src/claude_login.rs`: login do Claude Code pela tela (`claude auth login`, link e código); o token nunca passa pelo app
- `src-tauri/src/fix/`: correção de comentários, a única parte que grava código
- `src-tauri/src/roadmap.rs`: a aba Roadmap, lida das issues públicas do Crivo sem token. `roadmap` aceita um pedido, `agora` marca o que está em andamento, e fechar como concluída leva a "Já saiu"
- `src-tauri/src/cli/`: um arquivo por comando do terminal
- `claude/`: agentes, schemas, hooks e skills que vão no pacote
- `src/`: interface; `art.ts` é a peneira e `views/SieveScene.vue` a mostra
- `design-system/project/`: tokens e regras visuais
- `docs/`: a página do GitHub Pages e o `agent.md`, manual para um agente externo
- `packaging/`: units do systemd e skills do Claude Code

## Regras que não podem quebrar

- **O conteúdo do PR não é confiável.** As etapas do review e a análise de comentários passam por `guard-git.py`, `guard-bash.py` e `guard-paths.py`: só comandos de leitura, só dentro da execução e do clone. Ferramenta nova para um agente precisa de um caso em `scripts/test_guards.py`.
- **PR de fora espera um clique.** Fork de repositório público aberto por quem não é membro (`pull_requests.external`) nunca é revisado sozinho.
- **O que começa sozinho respeita o teto** de `review/budget.rs`. O clique da pessoa não é barrado.
- **`cleanup.rs` só apaga depois de confirmar no provedor** que o PR fechou, e nunca uma correção aprovada sem push.
- **Os agentes não recebem tokens.** Só o backend fala com o provedor.
- **`REQUEST_CHANGES` só com clique.** Nenhum caminho automático pede mudanças.
- **Webhook:** nada é lido do corpo antes de conferir a assinatura. Repositório não cadastrado e commit já revisado são ignorados.
- **Texto que sai para o PR** passa por `review/outgoing.rs`: nos achados, segredo vira `***`; numa resposta a comentário, texto com cara de credencial não sai. Menção, HTML e `/comando` escritos pelo agente são desarmados.
- **Bitbucket:** o token aceita leitura e `write:pullrequest`. Qualquer outro escopo de escrita é recusado.
- **Migration publicada não muda.** Crie outra.
- **Um processo por banco:** `serve` e `review-open` dividem o `review-open.lock`, e o `serve` não sobe com o app aberto. A janela tem a própria trava (`app.lock`): abrir de novo só traz a primeira para a frente.
- O repositório é público: nada de nomes de empresa, cards reais, e-mails, credenciais ou caminhos pessoais.

## Interface

- Leia `design-system/project/README.md` antes de mexer na tela. Use os tokens, nunca cores soltas.
- Interface, mensagens e textos dos agentes em português.
- A arte é enfeite: vem sempre com texto, para com `prefers-reduced-motion` e nunca ocupa o lugar de um erro.

## Commits

Formato `<branch> <tipo>: <descrição>`, com tipos feat, fix, refactor, test, docs, chore, perf e style. Sem linhas de atribuição.
