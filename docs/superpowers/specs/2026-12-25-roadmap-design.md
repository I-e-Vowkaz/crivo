# Roadmap do Crivo com pedidos pelas issues

Data: 2026-12-25.

## Por quê

Quem usa o Crivo quer ver o que já saiu e o que vem, e poder pedir. Pedido aceito entra no roadmap sem versão nova do app.

## Objetivos

- Aba "Roadmap", entre "Uso" e "Configurações", com três grupos sem datas: Agora, Depois e Já saiu.
- Qualquer pessoa com conta no GitHub cadastra um pedido.
- Aceitar é pôr uma etiqueta. Só quem tem permissão no repositório consegue.

## Fora do escopo

Votação, edição ou aceite pela tela, integração com o Jira, cópia na página do GitHub Pages, comando no terminal e cache local.

## Abordagens

- **A. Issues do GitHub (escolhida).** Sem servidor, e as permissões já existem. Quem pede precisa de conta no GitHub.
- B. Servidor próprio: dispensa a conta, mas exige banco, login e proteção contra spam.
- C. Arquivo no repositório: pedir vira abrir um PR, e a lista só muda ao atualizar o app.

## Etiquetas

| Issue | Onde aparece |
| --- | --- |
| `pedido` (o formulário põe sozinho) | só no GitHub, em análise |
| `roadmap`, aberta | Depois |
| `roadmap` e `agora`, aberta | Agora |
| `roadmap`, fechada como concluída | Já saiu, a mais recente primeiro |
| `roadmap`, fechada por outro motivo | não aparece |

Pull request com a etiqueta é ignorado: a API do GitHub mistura os dois.

## Desenho

- **Leitura no backend**, porque o CSP da janela só permite falar com o app. O comando `roadmap_get` faz um GET em `/repos/I-e-Vowkaz/crivo/issues?labels=roadmap&state=all&per_page=100` e devolve os três grupos com número, título e link.
- **Sem token:** o da pessoa não é enviado. O `github::Api` passa a omitir o cabeçalho de autorização quando não há token. O GitHub limita a leitura anônima a 60 por hora por IP; a aba lê ao abrir e em "Recarregar".
- **Tela `Roadmap.vue`** no padrão de `Usage.vue`: barra com "Pedir algo", "Recarregar" e o link "ver pedidos em análise", mais um cartão por grupo. Grupo vazio tem uma frase. Erro aparece como nas outras abas, e "Recarregar" tenta de novo.
- **Conteúdo não confiável:** só o título aparece, como texto simples. O autor pode editá-lo depois do aceite. O link é montado pelo app com o número da issue, não lido da resposta.
- **Formulário** `.github/ISSUE_TEMPLATE/pedido.yml`, com dois campos: o que você quer e para quê. Avisa que a issue é pública e pede para não incluir dados da empresa. Só funciona depois do merge na `main`.

## Limite conhecido

Uma página de 100 issues. Passando disso, é preciso paginar.

## Testes

- `cargo test`: cada linha da tabela de etiquetas, PR ignorado e pedido sem cabeçalho de autorização.
- `scripts/ui_demo.mjs`: a aba mostra os três grupos e o erro.
- `npm test` e `npm run build`.

## No GitHub, fora do código

Criar as etiquetas `pedido`, `roadmap` e `agora`, e as issues fechadas de "Já saiu". As duas coisas são públicas e só acontecem depois da confirmação do dono, com a lista na mão.

Proposta para "Já saiu":

1. Servidor autônomo que revisa PRs pelo webhook
2. Relato da entrega: o que o PR fez contra o que foi pedido
3. Login do Claude pela tela
4. Pedido de mudanças no GitHub montado por agente
5. Suporte a GitHub, além do Bitbucket
6. Pacotes .deb e .rpm gerados a cada merge
