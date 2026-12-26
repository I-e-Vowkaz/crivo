# Crivo

O Crivo revisa PRs do Bitbucket e do GitHub.com com agentes do Claude Code e usa cards do Jira e issues GitHub referenciadas como spec. O Sonnet analisa o código, o Haiku aponta complexidade desnecessária, um juiz dá nota a cada melhoria e o Opus confere os bugs encontrados. O relatório sai em Rust, de forma determinística, e a revisão nunca grava no repositório. Pode rodar na sua máquina, com você no comando, ou num servidor, revisando sozinho cada PR que chega pelo webhook. Também ajuda a resolver os comentários dos seus PRs, revisa branches locais e sobe os serviços do dia a dia. Funciona pela janela ou pelo terminal.

App desktop em Tauri 2, com backend em Rust e interface em Vue 3. A interface e os textos dos agentes estão em português.

## O que faz

- Lista os PRs abertos em que você está envolvido: os que você precisa revisar e os que você abriu, com quem pediu mudanças e quem aprovou.
- Publica no PR, como comentário, os achados que você escolher. No GitHub também pede mudanças.
- Recebe webhooks: PR aberto, reaberto ou atualizado é revisado em segundo plano.
- Revisa um PR sob demanda, num worktree separado no commit exato do PR. Seu checkout nunca é tocado.
  1. O Sonnet roda a skill `review-branch`, que lança o agente `branch-reviewer` e classifica cada achado por severidade.
  2. O app confere cada `arquivo:linha` no commit revisado.
  3. O Haiku procura complexidade desnecessária, consultas repetidas e testes que falham ou são instáveis, respeitando as convenções do repositório (`CLAUDE.md`, `AGENTS.md`, `.cursor/rules`, `.claude/rules`).
  4. Um juiz (Sonnet) dá nota de 0 a 10 a cada melhoria e descarta as que mudam o comportamento.
  5. O Opus confere todos os bugs válidos e marca cada um como confirmado, severidade ajustada, falso positivo ou evidência insuficiente.
  6. Em PRs do GitHub, o agente `rc-validator` (Sonnet) valida no código os bugs que o Opus não derrubou e as melhorias de nota 7 ou mais, decide o que bloqueia o merge, o que vai como sugestão e o que fica de fora, junta achados com a mesma causa e escreve cada comentário. O painel mostra o pedido de mudanças pronto; você desmarca o que não quiser e envia com um clique (`REQUEST_CHANGES` se houver bloqueante, senão comentário).
  7. Com Jira, o Sonnet confere cada critério do card no código. Não são achados: é a lista do que o PR entrega.
  8. O Sonnet relata o que o PR fez, compara com o que o card pediu (ou com a descrição, sem card) e o app lista os achados numa tabela com título e risco.
- Marca como corrigidos os achados de reviews anteriores que o novo não repete.
- Chat sobre o review, com memória e com acesso de leitura ao projeto do outro lado da task (front ↔ back).
- Meus PRs: busca os comentários abertos, analisa cada um com o Sonnet (procede, não procede ou resposta) e aplica só as sugestões que você aprovar, num worktree próprio. Commit pelo agente `committer` e push sem force.
- Minhas branches: o mesmo review e a mesma correção para branches locais, ainda sem PR.
- Gatilhos: sobe e para os serviços do dia a dia (scripts npm ou comandos shell), como as run configurations de uma IDE.
- Uso: custo médio por review e por agente.
- Roadmap: o que já saiu e o que vem no Crivo, com um botão para pedir algo pelas issues do GitHub.

## Requisitos

- Linux. O código usa `/proc`, `~/.local/share` e o systemd do usuário; não há build para macOS nem Windows.
- [Claude Code](https://code.claude.com/docs/en/overview) instalado (`claude` no PATH). Se ele estiver sem login, entre pelo próprio app: o botão "Entrar com o Claude" roda `claude auth login`, e a credencial fica só com o Claude Code. Num servidor, rode `claude auth login` no terminal. Para uso com token de execução, inicie o Crivo com `CLAUDE_CODE_OAUTH_TOKEN` no ambiente; o app repassa somente essa credencial ao processo do Claude.
- Para Bitbucket, um API token com `read:pullrequest`, `read:repository` e `read:user`, mais `write:pullrequest` para publicar comentários. O app recusa qualquer outro escopo de escrita.
- Para GitHub.com, um token com acesso aos repositórios (Pull requests: escrita para publicar; Contents: escrita para push) ou o GitHub CLI `gh` autenticado.
- Jira é opcional. Para ler seus cards, configure o site do Jira no app e o MCP do Atlassian no `~/.claude.json` com o nome `atlassian`. Sem Jira, o review usa o título e a descrição da PR e, no GitHub, as issues referenciadas.
- Os repositórios clonados localmente em `<pasta>/<repo>`; para GitHub, também é aceito `<pasta>/<owner>/<repo>`. O `origin` do clone GitHub deve apontar para o repositório da PR.
- Para `npm run tauri build` no sistema: Rust (stable), Node 22 e as dependências do Tauri 2 para Linux (WebKitGTK 4.1). Para gerar o `.deb` sem instalar Rust ou bibliotecas de desenvolvimento no sistema, use Docker ou Podman.

## Instalar

```bash
curl -fsSL https://raw.githubusercontent.com/I-e-Vowkaz/crivo/main/install.sh | sh
```

O instalador confere as dependências, compila o app e instala em `~/.local`, sem sudo. Rode de novo para atualizar: configurações, segredos e a unit do systemd que já existirem ficam como estão. `CRIVO_DIR`, `CRIVO_PREFIX` e `CRIVO_SERVICE=1` mudam a pasta do código, o destino e se o receptor já sai ligado.

## Dois modos

| | App | Servidor (`serve`) |
| --- | --- | --- |
| Quais PRs | os da sua conta ou todos, você escolhe | todos os abertos dos repositórios cadastrados |
| Quando revisa | no clique, ou pelo webhook com o app aberto | quando o webhook chega |
| Publicação | depois que você confirma (ou automática, se você ligar) | automática, só como comentário |

Cada review gasta o seu plano do Claude. O que começa sozinho tem um teto diário, e PR de quem não é membro de um repositório público espera um clique.

## Compilar

```bash
npm install
npm run tauri build      # gera o .rpm em src-tauri/target/release/bundle/rpm/
npm run build:deb         # gera o .deb num container Ubuntu 22.04 (Docker ou Podman)
```

A cada merge na `main`, o GitHub Actions (`.github/workflows/pacotes.yml`) gera o `.deb` e o `.rpm` no Ubuntu 22.04 e os deixa para baixar na execução, na aba Actions. Também dá para rodar à mão em Actions → Pacotes → Run workflow.

Para desenvolver: `npm run tauri dev`. Testes: `cd src-tauri && cargo test --lib`, `npm test` e `npm run build`.

## Configurar

Abra o app, vá em Configurações e preencha:

- a conta do Claude, se o Claude Code ainda estiver sem login;
- email da conta Atlassian, workspace do Bitbucket e os repositórios monitorados, se usar Bitbucket;
- os repositórios GitHub no formato `owner/repo` e autenticação por token ou `gh`, se usar GitHub;
- a pasta dos clones locais;
- opcionalmente, o site do Jira (ex.: `empresa.atlassian.net`) para ler cards pelo MCP;
- o API token do Bitbucket, que vai para o cofre do sistema (Secret Service) e nunca volta para a tela;
- se os PRs listados são os da sua conta ou todos;
- opcionalmente, o webhook.

Para buscar um card do Jira, inclua a chave (`PROJ-123`) na branch ou no título da PR. No GitHub, issues referenciadas explicitamente no título ou na descrição da PR (como `#123` ou `owner/repo#123`) também entram na spec do review.

A skill `review-branch` e os agentes `branch-reviewer` e `committer` vão no pacote, em `claude/user/`. Se você tiver versões próprias em `~/.claude/skills/review-branch` e `~/.claude/agents/`, o app usa as suas.

## Pelo terminal

```bash
pr-review-orchestrator -p PROJ-123            # revisa o PR da branch e imprime o relatório
pr-review-orchestrator prs --sync             # painel do dia: o que revisar e como estão os seus PRs
pr-review-orchestrator comments PROJ-123      # comentários abertos dos seus PRs da branch
pr-review-orchestrator --sync                 # só atualiza a lista de PRs
pr-review-orchestrator review-open --max 5    # revisa os PRs abertos que ainda não têm review
pr-review-orchestrator publish RUN_ID         # publica no PR os achados de um review pronto
pr-review-orchestrator configure --help       # as Configurações pelo terminal
pr-review-orchestrator serve --help           # o receptor de webhooks
```

Cada comando tem `--help`. Em `packaging/claude-skill/` há skills do Claude Code que chamam esses comandos, e em `packaging/systemd/` um timer que atualiza a lista todo dia.

O manual para dar a um agente está em [docs/agent.md](docs/agent.md).

## Webhook

O receptor atende `POST /webhook` e aceita só chamadas assinadas com o seu segredo (HMAC-SHA256). Há dois jeitos de ligar:

- **No app:** Configurações, seção Webhook. Funciona com o app aberto e só publica no PR se você marcar essa opção.
- **No servidor:** `systemctl --user enable --now crivo-serve`. Revisa e publica sozinho. O segredo é criado pelo instalador em `~/.config/crivo/serve.env`.

Os dois ouvem em `127.0.0.1:8377`, que a internet não alcança. Para o provedor chegar lá, use um túnel (`tailscale funnel 8377`, ou `cloudflared tunnel --url http://127.0.0.1:8377` para testar) ou um proxy com HTTPS. Cadastre `https://seu-endereco/webhook` no provedor com o mesmo segredo:

- **GitHub:** tipo `application/json`; eventos Pull requests, Issue comments e Pull request review comments.
- **Bitbucket:** eventos Pull request Created, Updated, Merged, Declined e Comment created. Lá não existe evento de PR reaberto.

O receptor também confere a lista ao subir e a cada 15 minutos, e revisa o que ficou sem review: tudo no `serve`; no app, só o que mudou desde a última vez que ele esteve no ar. Em repositório público, PR de fork aberto por quem não é membro espera um clique seu. O que começa sozinho para em US$ 50 por dia; mude o teto na mesma tela ou com `configure --daily-budget`.

Quando o PR é mesclado ou recusado, o Crivo apaga os worktrees e os logs dele. Os achados, os custos e o log principal ficam. Uma correção que você aprovou e ainda não enviou também fica.

Rascunho, repositório não cadastrado e commit já revisado são ignorados. Exemplo de proxy e solução de problemas em [docs/agent.md](docs/agent.md#servidor-autônomo). Para ver tudo funcionando sem rede: `cd src-tauri && cargo build && python3 ../scripts/webhook_demo.py`.

## Provedores (para quem mexe no código)

Tudo que depende do Bitbucket ou do GitHub fica em `src-tauri/src/hosting/`. O `RepoRef` resolve o que não usa rede (caminho do clone, rótulo, filtro `--repo`, refs do git) e o `Provider::connect` é a factory que devolve o cliente autenticado (sync, comentários abertos, push da correção, contexto extra, publicação). O resto do app não compara o nome do provedor. Um provedor novo é uma variante a mais em `Kind` e em `Provider`, e o compilador aponta cada método que precisa tratá-la.

## Segurança

- O review só lê. O hook `claude/hooks/guard-git.py` bloqueia commit, push, merge, rebase, tag e checkout ou reset de branch protegida.
- O conteúdo do PR é tratado como dado. Nas etapas do review, `guard-bash.py` só deixa passar comandos de leitura, sem as opções que executam ou gravam, e `guard-paths.py` só deixa ler a pasta da execução e o clone.
- Só o backend usa os tokens; os agentes recebem conteúdo, nunca credenciais. Os logs passam por um filtro que mascara segredos.
- A correção de comentários é a única parte que grava código: só no worktree dela, só o que você aprovou, sem force e nunca em branch protegida.
- No app, nada é publicado sem o seu clique, a não ser que você ligue a publicação automática do webhook. O `serve` publica comentários sozinho. Pedir mudanças exige sempre um clique.
- Antes de sair, o texto passa por um filtro que mascara os segredos conhecidos e o que parecer credencial.

## Custo

Medido em uso real: um review típico custa entre US$ 0,25 e US$ 0,35 (Sonnet), mais cerca de US$ 0,32 quando o Opus entra. O Haiku fica em torno de US$ 0,03. A aba Uso mostra os números das suas execuções.

## Apoie

Se o Crivo te ajuda, considere contribuir via Pix: `8759bf8d-e16f-4646-ab96-8807a3997b0c`
