import { onUnmounted } from "vue";

/**
 * Eventos, foco e relógio de um componente, desfeitos ao desmontar. A assinatura de um evento é
 * assíncrona: se a tela fecha antes de ela terminar, é desfeita assim que chega.
 */
export function useLive() {
  let gone = false;
  const undo: (() => void)[] = [];
  const add = (u: () => void) => {
    if (gone) u();
    else undo.push(u);
  };
  onUnmounted(() => {
    gone = true;
    undo.forEach((u) => u());
  });
  return {
    gone: () => gone,
    on: (sub: Promise<() => void>) => sub.then(add),
    every(ms: number, fn: () => void) {
      const t = setInterval(fn, ms);
      add(() => clearInterval(t));
    },
    focus(fn: () => void) {
      window.addEventListener("focus", fn);
      add(() => window.removeEventListener("focus", fn));
    },
  };
}
