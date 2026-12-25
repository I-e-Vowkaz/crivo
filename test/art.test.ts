import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { stripTypeScriptTypes } from "node:module";
import { COLS, FPS, ROWS, frame, message, messages, text, width, type Scene } from "../src/art.ts";

const scenes: Scene[] = ["loading", "reviewing", "approved", "rejected"];

test("kanji e kana valem duas colunas; blocos, Braille e formas valem uma", () => {
  assert.equal(width("篩合格"), 6);
  assert.equal(width("ふるザッ"), 8);
  assert.equal(width("█▓▒░▀▄⠁⣿▣◆◈▦"), 12);
});

test("todas as linhas de todos os quadros têm a mesma largura", () => {
  for (const scene of scenes) {
    for (let i = 0; i < FPS * 30; i++) {
      const lines = text(frame(scene, i / FPS));
      assert.equal(lines.length, ROWS);
      for (const l of lines) assert.equal(width(l), COLS, `${scene} quadro ${i}: ${l}`);
    }
  }
});

test("a peneira retém bug e TODO e deixa o código bom passar", () => {
  for (let i = 0; i < FPS * 30; i++) {
    const below = text(frame("reviewing", i / FPS)).slice(6, 9).join("");
    assert.doesNotMatch(below, /[◆◈▣]/);
  }
  assert.match(text(frame("rejected", 0)).join(""), /◆.*不合格/s);
  assert.doesNotMatch(text(frame("approved", 2)).join(""), /[◆◈]/);
});

test("toda cena tem mensagem, e a de review começa por Peneirando", () => {
  for (const s of scenes) assert.ok(messages[s].length);
  assert.equal(message("reviewing", 0), "Peneirando...");
});

test("a página usa a mesma arte do app", () => {
  const built = stripTypeScriptTypes(readFileSync("src/art.ts", "utf8"), { mode: "strip" });
  assert.ok(readFileSync("docs/art.js", "utf8").endsWith(built), "rode npm run assets");
});
