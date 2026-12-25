import { marked } from "marked";
import DOMPurify from "dompurify";
import { openUrl } from "@tauri-apps/plugin-opener";

/** Só o que o Markdown gera: o texto vem do PR ou do Claude e não pode imitar um pedaço do app. */
const CLEAN = {
  FORBID_TAGS: ["style", "form", "input", "button", "textarea", "select", "option", "dialog", "svg", "math"],
  FORBID_ATTR: ["style", "class", "id", "name"],
  ALLOW_DATA_ATTR: false,
};

/** Markdown de fora → HTML sanitizado. */
export const renderMd = (text: string) =>
  DOMPurify.sanitize(marked.parse(text, { async: false, gfm: true, breaks: true }) as string, CLEAN);

/** Link dentro do texto abre no navegador, e não no lugar do app. */
export function openMdLinks() {
  document.addEventListener("click", (e) => {
    const a = (e.target as Element | null)?.closest?.(".md a");
    if (!a) return;
    e.preventDefault();
    const href = a.getAttribute("href") ?? "";
    if (/^https?:\/\//i.test(href)) openUrl(href).catch(() => {});
  });
}
