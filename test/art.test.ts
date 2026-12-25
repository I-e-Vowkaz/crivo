import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { stripTypeScriptTypes } from "node:module";
import { COLS, FPS, frame, message, messages, rowsOf, text, width, type Scene } from "../src/art.ts";
import { sceneStage } from "../src/pipeline.ts";

const scenes: Scene[] = Object.keys(messages) as Scene[];

test("kanji e kana valem duas colunas; blocos, Braille e formas valem uma", () => {
  assert.equal(width("篩合格"), 6);
  assert.equal(width("ふるザッ"), 8);
  assert.equal(width("█▓▒░▀▄⠁⣿▣◆◈▦"), 12);
});

test("todas as linhas de todos os quadros têm a mesma largura", () => {
  for (const scene of scenes) {
    for (let i = 0; i < FPS * 30; i++) {
      const lines = text(frame(scene, i / FPS));
      assert.equal(lines.length, rowsOf(scene));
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

test("com achados reais, a malha segura exatamente os que existem", () => {
  const stuck = (held: number, i: number) => (text(frame("reviewing", i / FPS, { held })).join("").match(/[◆◈]/g) ?? []).length;
  for (let i = 0; i < FPS * 30; i++) {
    assert.equal(stuck(0, i), 0);
    assert.equal(stuck(3, i), 3);
    assert.equal(stuck(40, i), 9);
  }
});

test("a faixa e a frase seguem a etapa do review", () => {
  assert.deepEqual(sceneStage("Sonnet revisando (skill)", 0), {});
  assert.deepEqual(sceneStage(null, 2), {});
  assert.equal(sceneStage("validando os achados", 0).word, "確認中");
  assert.equal(sceneStage("Sonnet validando o pedido de mudanças (2 achado(s))", 2).word, "検討中");
  assert.match(sceneStage("Opus auditando 3 achado(s)", 3).text!, /3 achado/);
  assert.match(text(frame("reviewing", 1, { word: "監査中" })).join(""), /監査中/);
});

test("o conserto solta o bug e a entrega para no alto", () => {
  assert.match(text(frame("fixing", 0)).join(""), /◆/);
  assert.match(text(frame("fixing", 15 / FPS))[4], /◇/);
  assert.deepEqual(frame("delivered", 2), frame("delivered", 60));
});

test("a página usa a mesma arte do app", () => {
  const built = stripTypeScriptTypes(readFileSync("src/art.ts", "utf8"), { mode: "strip" });
  assert.ok(readFileSync("docs/art.js", "utf8").endsWith(built), "rode npm run assets");
});
