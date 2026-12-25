/** Mostra quadros da peneira no terminal: `npm run art [cena]`; `--play` anima. */
import { FPS, frame, message, text, type Scene } from "../src/art.ts";

const scenes: Scene[] = ["loading", "reviewing", "approved", "rejected"];
const args = process.argv.slice(2);
const chosen = scenes.filter((s) => !args.some((a) => scenes.includes(a as Scene)) || args.includes(s));
const show = (s: Scene, t: number) => {
  const title = `--- ${s} (t = ${t.toFixed(2)} s) ${"-".repeat(20)}`;
  return [title, ...text(frame(s, t)).map((l) => `|${l}|`), message(s, t)].join("\n");
};

if (args.includes("--play")) {
  let i = 0;
  setInterval(() => process.stdout.write(`\x1b[2J\x1b[H${show(chosen[0], i++ / FPS)}\n`), 1000 / FPS);
} else {
  for (const s of chosen) for (const t of [0.25, 1.5]) console.log(show(s, t));
}
