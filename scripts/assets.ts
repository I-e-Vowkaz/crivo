/** Gera `src/tokens.css`, `docs/tokens.css` e `docs/art.js`; rode com `npm run assets`. */
import { readFileSync, writeFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";

const { color, font, shape } = JSON.parse(readFileSync("design-system/project/tokens.json", "utf8"));
const lines = Object.entries({ ...color, ...font, ...shape }).map(([k, v]) => `  --${k}: ${v};`);
const note = "gerado por scripts/assets.ts; não edite";
const css = `/* ${note} */\n:root {\n  color-scheme: dark;\n${lines.join("\n")}\n}\n`;
writeFileSync("src/tokens.css", css);
writeFileSync("docs/tokens.css", css);
const art = stripTypeScriptTypes(readFileSync("src/art.ts", "utf8"), { mode: "strip" });
writeFileSync("docs/art.js", `// ${note}\n${art}`);
