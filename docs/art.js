// gerado por scripts/assets.ts; não edite
/** Arte da peneira em caracteres. Cada quadro é uma grade; kanji e kana ocupam duas colunas. */
                   
             
               
              
              
          
            
               
             
              
                                                        
                       
              
             
           
 

/** O que a execução real diz à cena; sem isto, a peneira do review sorteia o que cai. */
                         
                                 
                
                                                       
                
 

export const COLS = 48;
export const ROWS = 10;
/** Altura das cenas que dividem espaço com listas e formulários. */
export const LOW_ROWS = 6;
export const FPS = 8;

const SIEVE_ROW = 5;
const LOW_SIEVE_ROW = 3;
/** Losangos que cabem lado a lado na malha. */
const HELD_MAX = 9;
const MESH = 12;
const SIEVE_COL = 6;
const SIEVE_WIDTH = 36;
const BRAILLE = "⠁⠂⠄⠆⠇⠏⠟⠿⣿";
/** Caem soltos, com espaço dos lados: podem passar um pouco da coluna. */
const LOOSE = new Set("▣◆◈◇▼");
const SHAKE = [0, 1, 0, -1];

const WIDE                     = [
  [0x1100, 0x115f],
  [0x2e80, 0x303e],
  [0x3041, 0xa4cf],
  [0xac00, 0xd7a3],
  [0xf900, 0xfaff],
  [0xfe30, 0xfe6f],
  [0xff00, 0xff60],
  [0xffe0, 0xffe6],
];

/** Colunas que o texto ocupa numa fonte monoespaçada. */
export function width(text        )         {
  let n = 0;
  for (const ch of text) n += WIDE.some(([a, b]) => ch.codePointAt(0)  >= a && ch.codePointAt(0)  <= b) ? 2 : 1;
  return n;
}

const noise = (n        ) => {
  const v = Math.sin(n * 127.1) * 43758.5453;
  return v - Math.floor(v);
};

class Grid {
  rows          ;

  constructor(height        ) {
    this.rows = Array.from({ length: height }, () => []);
  }

  put(row        , col        , text        , ink     ) {
    for (const ch of text) {
      const w = width(ch);
      if (ch !== " " && row >= 0 && row < this.rows.length && col >= 0 && col + w <= COLS) {
        const line = this.rows[row].filter((c) => c.col + width(c.ch) <= col || c.col >= col + w);
        this.rows[row] = [...line, { col, ch, ink }].sort((a, b) => a.col - b.col);
      }
      col += w;
    }
  }

  center(row        , text        , ink     ) {
    this.put(row, Math.floor((COLS - width(text)) / 2), text, ink);
  }
}

function sieve(g      , shake        , ink     , row = SIEVE_ROW) {
  const mesh = "▦".repeat(MESH);
  const col = SIEVE_COL + shake;
  g.put(row, col, `▀▄▄ ${mesh} 篩 ${mesh} ▄▄▀`, ink);
  g.put(row, col + 4 + MESH + 1, "篩", "accent");
}

/** O que cai: PR (▣), bug (◆) e TODO (◈). Bug e TODO param na malha; o PR passa em pontos Braille. */
function fall(g      , tick        , scene       , real         ) {
  const lanes = 7;
  for (let i = 0; i < lanes; i++) {
    const period = 14;
    const at = tick + Math.floor(noise(i + 3) * period);
    const [step, round] = [at % period, Math.floor(at / period)];
    const col = SIEVE_COL + 5 + Math.floor((i + 0.5) * ((SIEVE_WIDTH - 10) / lanes));
    const pick = noise(i * 7 + round * 13);
    const kind = real || scene === "approved" ? 0 : pick < (scene === "rejected" ? 0.7 : 0.35) ? (pick < 0.2 ? 2 : 1) : 0;
    const [ch, ink] = ([["▣", "text"], ["◆", "alert"], ["◈", "alert"]]         )[kind];
    if (step < SIEVE_ROW) {
      g.put(step, col, ch, ink);
      if (step > 0) g.put(step - 1, col, "⠇", "muted");
    } else if (kind > 0) {
      g.put(SIEVE_ROW - 1, col, ch, ink);
    } else if (step - SIEVE_ROW < 3) {
      const depth = step - SIEVE_ROW;
      g.put(SIEVE_ROW + 1 + depth, col - 1 + (i % 3), BRAILLE[2 - depth], "accent");
    }
  }
}

function banner(g      , word        , ink     , tick        , still         ) {
  const wave = "░▒▓█";
  const shift = still ? 0 : tick % wave.length;
  const left = [...wave].map((_, i) => wave[(i + wave.length - shift) % wave.length]).join("");
  g.center(g.rows.length - 1, `${left} ${word} ${[...left].reverse().join("")}`, ink);
}

/** Um "z" sobe devagar da peneira parada. */
function doze(g      , tick        ) {
  const step = Math.floor((tick % 48) / 6);
  if (step < LOW_SIEVE_ROW) g.put(LOW_SIEVE_ROW - 1 - step, 26 + step * 2, step === 2 ? "Z" : "z", "muted");
}

/** Três marteladas no bug preso; ele vira ◇ e passa pela malha. */
function hammer(g      , tick        ) {
  const [step, round] = [tick % 16, Math.floor(tick / 16)];
  const col = SIEVE_COL + 6 + Math.floor(noise(round + 5) * HELD_MAX) * 3;
  const above = LOW_SIEVE_ROW - 1;
  if (step < 12) {
    const hit = step % 4 === 2;
    g.put(above, col, "◆", "alert");
    g.put(hit ? above - 1 : above - 2, col, "▼", "text");
    if (hit) g.put(above - 1, col + 2, "カン", "muted");
  } else if (step < 14) {
    g.put(above, col, "◇", "accent");
  } else {
    g.put(LOW_SIEVE_ROW + 1, col, "◇", "accent");
  }
}

/** O PR pronto sobe uma vez e fica no alto. */
function rise(g      , tick        ) {
  const top = Math.max(0, LOW_SIEVE_ROW - 1 - Math.floor(tick / 4));
  g.put(top, 23, "▣", "accent");
  for (let row = top + 1; row < LOW_SIEVE_ROW; row++) g.put(row, 23, "⠇", "muted");
}

/** Linhas de um diff; a luz passa por uma de cada vez. */
function scan(g      , tick        ) {
  const lines = LOW_ROWS - 1;
  const lit = Math.floor(tick / 2) % lines;
  for (let row = 0; row < lines; row++) {
    const on = row === lit;
    const size = 10 + Math.floor(noise(row + 2) * 22);
    g.put(row, 7, `${row % 3 === 1 ? "-" : "+"} ${(on ? "▓" : "░").repeat(size)}`, on ? "accent" : "muted");
  }
}

function lowFrame(scene       , tick        )           {
  const g = new Grid(LOW_ROWS);
  if (scene === "reading") scan(g, tick);
  else sieve(g, 0, scene === "idle" ? "muted" : "text", LOW_SIEVE_ROW);
  if (scene === "idle") doze(g, tick);
  if (scene === "fixing") hammer(g, tick);
  if (scene === "delivered") rise(g, tick);
  if (scene === "waiting") g.put(1, 22, tick % 8 < 4 ? "> █" : ">", "accent");
  const [word, ink] = LOW_BANNER[scene] ;
  banner(g, word, ink, tick, scene === "idle" || scene === "delivered");
  return g.rows;
}

const LOW_BANNER                                        = {
  idle: ["休憩中", "muted"],
  fixing: ["修理中", "text"],
  delivered: ["送信済", "accent"],
  reading: ["読込中", "text"],
  waiting: ["待機中", "text"],
};

/** Linhas do quadro da cena. */
export const rowsOf = (scene       ) => (scene in LOW_BANNER ? LOW_ROWS : ROWS);

/** Monta o quadro de um instante. Mesmo estado e mesmo tempo dão sempre o mesmo quadro. */
export function frame(scene       , seconds        , detail         = {})           {
  const tick = Math.floor(seconds * FPS);
  if (scene in LOW_BANNER) return lowFrame(scene, tick);
  const g = new Grid(ROWS);
  const moving = scene === "loading" || scene === "reviewing";
  const shake = moving ? SHAKE[Math.floor(tick / 2) % SHAKE.length] : 0;
  if (scene === "loading") {
    g.center(1, "ふるふる", "muted");
    const fill = Math.floor(tick / 2) % (MESH + 1);
    g.center(3, `${"⣿".repeat(fill)}${"⠂".repeat(MESH - fill)}`, "accent");
  } else {
    fall(g, tick, scene, detail.held !== undefined);
  }
  const held = Math.min(HELD_MAX, detail.held ?? (scene === "rejected" ? HELD_MAX : 0));
  for (let i = 0; i < held; i++) {
    g.put(SIEVE_ROW - 1, SIEVE_COL + 6 + i * 3, detail.held === undefined && i % 3 === 1 ? "◈" : "◆", "alert");
  }
  sieve(g, shake, scene === "rejected" ? "muted" : "text");
  if (moving && shake) {
    g.put(SIEVE_ROW, shake > 0 ? 0 : COLS - 4, "ザッ", "muted");
  }
  if (scene === "approved") {
    for (let i = 0; i < 12; i++) {
      g.put(SIEVE_ROW + 1 + (i % 3), SIEVE_COL + 4 + ((i * 11 + tick) % 28), i % 4 ? "⠿" : "◇", "accent");
    }
  }
  const [word, ink] = (
    { loading: ["準備中", "muted"], reviewing: ["審査中", "text"], approved: ["合格", "accent"], rejected: ["不合格", "alert"] }
  )[scene             ]                 ;
  banner(g, detail.word ?? word, ink, tick, !moving);
  return g.rows;
}

/** O quadro em texto, cada linha com exatamente `COLS` colunas. */
export function text(rows          )           {
  return rows.map((cells) => {
    let [line, at] = ["", 0];
    for (const c of cells) {
      line += " ".repeat(c.col - at) + c.ch;
      at = c.col + width(c.ch);
    }
    return line + " ".repeat(COLS - at);
  });
}

export const messages                          = {
  loading: ["Sacudindo a peneira para buscar os PRs...", "Chamando os PRs pelo nome..."],
  reviewing: [
    "Peneirando...",
    "Peneirando... bug grande não passa na malha.",
    "Peneirando... achei um TODO de 2019, ele mandou lembranças.",
    "Peneirando... código bom cai do outro lado.",
  ],
  approved: ["Passou na peneira: nenhum bug encontrado."],
  rejected: ["Ficou coisa na peneira. Veja os achados abaixo."],
  idle: ["Nada para peneirar. A peneira tirou um cochilo."],
  fixing: ["Desamassando o que ficou na malha...", "Martelando com cuidado. Nada muda no código sem a sua aprovação."],
  delivered: ["Correção entregue. A peneira bateu o ponto."],
  reading: ["Lendo o diff, linha por linha..."],
  waiting: ["A peneira espera você voltar do navegador."],
};

/** Mensagem do momento: troca a cada 6 segundos. */
export const message = (scene       , seconds        ) =>
  messages[scene][Math.floor(seconds / 6) % messages[scene].length];

/** Desenha um quadro no canvas, cada caractere preso à própria coluna. */
export function draw(canvas                   , rows          ) {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const css = getComputedStyle(canvas);
  const [cellW, cellH, ratio] = [canvas.clientWidth / COLS, canvas.clientHeight / rows.length, window.devicePixelRatio || 1];
  canvas.width = Math.round(canvas.clientWidth * ratio);
  canvas.height = Math.round(canvas.clientHeight * ratio);
  ctx.scale(ratio, ratio);
  ctx.font = `${cellW / 0.6}px ${css.fontFamily}`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  rows.forEach((cells, y) => {
    for (const c of cells) {
      ctx.fillStyle = css.getPropertyValue(`--${c.ink}`);
      const w = width(c.ch) * cellW;
      // fonte reserva pode ter o glifo mais largo que a coluna: encolhe por igual, sem espremer
      const max = LOOSE.has(c.ch) ? w * 1.7 : w * 1.05;
      const fit = Math.min(1, max / ctx.measureText(c.ch).width);
      ctx.save();
      ctx.translate(c.col * cellW + w / 2, (y + 0.5) * cellH);
      ctx.scale(fit, fit);
      ctx.fillText(c.ch, 0, 0);
      ctx.restore();
    }
  });
}

/** Anima a cena até a função devolvida ser chamada. Com movimento reduzido, fica num quadro parado. */
export function play(canvas                   , scene       , onMessage                        , detail               = () => ({}))             {
  const still = window.matchMedia("(prefers-reduced-motion: reduce)");
  const start = performance.now();
  const tick = () => {
    if (document.hidden) return;
    const t = still.matches ? 1.5 : (performance.now() - start) / 1000;
    draw(canvas, frame(scene, t, detail()));
    onMessage(message(scene, still.matches ? 0 : t));
  };
  tick();
  document.fonts?.ready.then(tick);
  const timer = setInterval(tick, 1000 / FPS);
  return () => clearInterval(timer);
}
