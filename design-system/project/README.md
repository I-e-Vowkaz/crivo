# Crivo

Crivo é peneira. A tela mostra o que caiu, o que ficou retido e o que passou.

## Cores

Os valores ficam em `tokens.json`. Rode `npm run assets` depois de mudar.

- `bg`, `card` e `sunken` são os fundos. Só há tema escuro.
- `text` é o texto e `muted`, o apoio.
- `accent` (verde) é o que passou e o que se pode acionar.
- `alert` (laranja) é o que ficou retido: bug, falha e aviso. Vem sempre com uma frase; a cor sozinha não basta.

## Tipografia e forma

- Tudo em monoespaçada (`mono`).
- Cantos retos. Cartões e painéis têm um canto cortado (`cut`) e marcas verdes em cima.

## A peneira

O desenho está em `src/art.ts` e vale para o app e para a página.

| Elemento | Caracteres | Quer dizer |
| --- | --- | --- |
| PR | `▣` | o que cai |
| Bug e TODO | `◆` `◈` | ficam na malha |
| Malha | `▦` e `▀▄` | a peneira, com `篩` (peneira) no centro |
| Código bom | Braille (`⠁` a `⣿`) | passa para baixo |
| Faixa | `░▒▓█` | o estado: `準備中`, `審査中`, `合格`, `不合格`, ou a etapa do review |
| Martelo | `▼` e `◇` | o bug sendo consertado e o bug resolvido |

| Cena | Onde aparece |
| --- | --- |
| `loading` | buscando PRs com a lista vazia |
| `reviewing`, `approved`, `rejected` | painel do review; os `◆` são os achados reais, até 9 |
| `idle` | lista de PRs vazia, já sincronizada e sem erro |
| `fixing`, `delivered` | correção em análise e correção enviada |
| `reading` | diff que demora mais de 0,4 s |
| `waiting` | login do Claude no navegador |

As cinco últimas são baixas (6 linhas), porque dividem espaço com listas e formulários.

- Kanji e kana ocupam duas colunas; o resto, uma. `width()` faz a conta, e o teste confere todos os quadros.
- ASCII só em detalhe fino.
- O estado "reprovado" quer dizer que há achados. Ele não reprova o PR no provedor.
- Review que falhou, foi cancelado ou ficou incompleto não ganha peneira: mostra o erro.
- Mensagens em português e com humor, sem esconder número, erro ou o que fazer.
- Com `prefers-reduced-motion`, o quadro fica parado.
