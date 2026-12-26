<script setup lang="ts">
// O que já saiu e o que vem no Crivo. Lê `roadmap_get`, que busca as issues públicas aceitas.
import { onMounted, ref } from "vue";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, errorText, type Roadmap } from "../api";

const ISSUES = "https://github.com/I-e-Vowkaz/crivo/issues";
const groups = [
  { key: "now", title: "Agora", empty: "Nada em andamento." },
  { key: "next", title: "Depois", empty: "Nenhum pedido aceito na fila." },
  { key: "done", title: "Já saiu", empty: "Nenhuma entrega registrada." },
] as const;

const roadmap = ref<Roadmap | null>(null);
const error = ref("");
const loading = ref(false);

async function load() {
  loading.value = true;
  error.value = "";
  try {
    roadmap.value = await api.roadmapGet();
  } catch (e) {
    error.value = errorText(e);
  } finally {
    loading.value = false;
  }
}
onMounted(load);
</script>

<template>
  <div>
    <div class="toolbar">
      <button @click="openUrl(`${ISSUES}/new?template=pedido.yml`)">Pedir algo</button>
      <button class="secondary" :disabled="loading" @click="load">{{ loading ? "Lendo…" : "Recarregar" }}</button>
      <a href="#" class="small" @click.prevent="openUrl(`${ISSUES}?q=is%3Aopen+label%3Apedido+-label%3Aroadmap`)">Ver pedidos em análise</a>
    </div>
    <p class="muted small">O pedido abre no navegador, precisa de conta no GitHub e fica público. Se for aceito, aparece aqui.</p>
    <p v-if="error" class="msg error">{{ error }}</p>

    <template v-if="roadmap">
      <section v-for="g in groups" :key="g.key" class="card">
        <h2>{{ g.title }}</h2>
        <p v-if="!roadmap[g.key].length" class="muted small">{{ g.empty }}</p>
        <ul v-else>
          <li v-for="i in roadmap[g.key]" :key="i.number">
            {{ i.title }} <a href="#" class="small" :aria-label="`Abrir a issue ${i.number} no GitHub`" @click.prevent="openUrl(i.url)">#{{ i.number }}</a>
          </li>
        </ul>
      </section>
    </template>
  </div>
</template>
