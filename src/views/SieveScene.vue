<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from "vue";
import { play, rowsOf, type Scene } from "../art";

/** Peneira animada. O desenho é só enfeite: o texto ao lado diz o mesmo. */
const props = defineProps<{ scene: Scene; text?: string; held?: number; word?: string }>();

const canvas = ref<HTMLCanvasElement | null>(null);
const line = ref("");
let stop: (() => void) | undefined;

function start() {
  stop?.();
  if (canvas.value) stop = play(canvas.value, props.scene, (m) => (line.value = m), () => ({ held: props.held, word: props.word }));
}
onMounted(start);
onUnmounted(() => stop?.());
watch(() => props.scene, start);
</script>

<template>
  <figure class="sieve">
    <canvas ref="canvas" aria-hidden="true" :style="{ aspectRatio: `48 / ${rowsOf(scene) * 1.8}` }" />
    <figcaption :class="{ alert: scene === 'rejected', ok: scene === 'approved' }">{{ text ?? line }}</figcaption>
  </figure>
</template>

<style scoped>
.sieve {
  margin: 14px 0;
  display: grid;
  justify-items: center;
  gap: 8px;
}
canvas {
  width: min(100%, 432px);
  font-family: var(--mono);
}
figcaption {
  color: var(--muted);
  font-size: 0.85rem;
  text-align: center;
}
figcaption.ok {
  color: var(--ok);
}
figcaption.alert {
  color: var(--alert);
}
</style>
