<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { api, errorText, formatDate, type WebhookView } from "../api";
import { useLive } from "../live";

const view = ref<WebhookView | null>(null);
const form = ref({ enabled: false, port: 8377, bind: "127.0.0.1", publish: false });
const publicUrl = ref("");
const secret = ref("");
/** Teto diário em dólares; 0 tira o teto. */
const budget = ref({ daily: 50, repo: 0 });
const busy = ref(false);
const message = ref<{ kind: "ok" | "error"; text: string } | null>(null);
/** Os campos já têm o que está salvo. */
const ready = ref(false);
const live = useLive();

const hookUrl = computed(() => {
  const base = publicUrl.value.trim().replace(/\/+$/, "").replace(/\/webhook$/, "");
  return base ? `${base}/webhook` : "";
});
const exposed = computed(() => !["127.0.0.1", "::1"].includes(form.value.bind.trim()));

async function refresh() {
  try {
    view.value = await api.webhookGet();
  } catch (e) {
    message.value = { kind: "error", text: errorText(e) };
  }
}

async function run(action: () => Promise<void>, ok: string) {
  busy.value = true;
  message.value = null;
  try {
    await action();
    message.value = { kind: "ok", text: ok };
  } catch (e) {
    message.value = { kind: "error", text: errorText(e) };
  } finally {
    await refresh();
    busy.value = false;
  }
}

const save = () =>
  run(async () => {
    await api.settingSet("webhook.public_url", publicUrl.value.trim());
    await api.settingSet("budget.daily_usd", budget.value.daily || 0);
    await api.settingSet("budget.repo_daily_usd", budget.value.repo || 0);
    await api.webhookSave({ ...form.value, bind: form.value.bind.trim() });
  }, "Webhook salvo.");

function generate() {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  secret.value = [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** Copia antes de gravar: depois de salvo, o segredo não volta para a tela. */
const saveSecret = () =>
  run(async () => {
    const value = secret.value.trim();
    await writeText(value);
    await api.webhookSaveSecret(value);
    secret.value = "";
  }, "Segredo salvo e copiado: cole no cadastro do webhook no provedor.");

onMounted(async () => {
  live.every(5000, refresh);
  await refresh();
  if (view.value) {
    const { enabled, port, bind, publish } = view.value;
    form.value = { enabled, port, bind, publish };
  }
  try {
    publicUrl.value = (await api.settingGet<string>("webhook.public_url")) ?? "";
    budget.value = {
      daily: (await api.settingGet<number>("budget.daily_usd")) ?? 50,
      repo: (await api.settingGet<number>("budget.repo_daily_usd")) ?? 0,
    };
    ready.value = view.value !== null;
  } catch (e) {
    message.value = { kind: "error", text: errorText(e) };
  }
});
</script>

<template>
  <section class="card">
    <h2>
      Webhook
      <span :class="['badge', view?.address ? 'ok' : 'off']">{{ view?.address ? "ouvindo" : "parado" }}</span>
    </h2>
    <p class="muted small">
      O provedor avisa quando um PR é aberto, reaberto ou atualizado, e o Crivo revisa sozinho, em segundo plano. Só
      valem os repositórios monitorados, os PRs da lista escolhida acima e commits ainda não revisados. PR de quem não é
      membro do repositório espera um clique seu. O teto não barra os reviews que você pede.
    </p>
    <p v-if="view?.error" class="msg error">O receptor não subiu: {{ view.error }}</p>
    <p v-if="message" :class="['msg', message.kind]">{{ message.text }}</p>

    <form class="grid" @submit.prevent="save">
      <label class="check wide">
        <input v-model="form.enabled" type="checkbox" />
        Receber webhooks enquanto o app estiver aberto
      </label>
      <label>
        Porta
        <input v-model.number="form.port" type="number" min="1" max="65535" required />
      </label>
      <label>
        Endereço
        <input v-model="form.bind" type="text" autocomplete="off" placeholder="127.0.0.1" required />
      </label>
      <label>
        Teto por dia (US$, 0 sem teto)
        <input v-model.number="budget.daily" type="number" min="0" step="any" required />
      </label>
      <label>
        Teto por dia e repositório (US$)
        <input v-model.number="budget.repo" type="number" min="0" step="any" required />
      </label>
      <label class="wide">
        URL pública (do túnel ou do proxy com HTTPS)
        <input v-model="publicUrl" type="url" autocomplete="off" placeholder="https://crivo.exemplo.com" />
      </label>
      <label class="check wide">
        <input v-model="form.publish" type="checkbox" />
        Publicar o resultado e responder comentários no PR sem esperar a minha confirmação
      </label>
      <p v-if="exposed" class="msg warn wide">
        Fora de 127.0.0.1, a porta fica aberta para a rede. Prefira um túnel ou proxy com HTTPS.
      </p>
      <div><button type="submit" :disabled="busy || !ready">Salvar</button></div>
    </form>

    <div class="token">
      <div>
        Segredo
        <span :class="['badge', view?.secret_saved ? 'ok' : 'off']">
          {{ view?.secret_saved ? "salvo" : "não salvo" }}
        </span>
      </div>
      <form @submit.prevent="saveSecret">
        <input
          v-model="secret"
          type="password"
          autocomplete="off"
          :placeholder="view?.secret_saved ? 'segredo novo para substituir' : 'gere ou cole um segredo'"
        />
        <button type="button" class="secondary" @click="generate">Gerar</button>
        <button type="submit" :disabled="busy || !secret.trim()">Salvar e copiar</button>
      </form>
      <p class="muted small">
        No provedor, cadastre a URL <code>{{ hookUrl || "https://<sua-url>/webhook" }}</code> com este mesmo segredo.
        GitHub: tipo <code>application/json</code>, eventos Pull requests, Issue comments e Pull request review
        comments. Bitbucket: Pull request criado, atualizado, mesclado, recusado
        e comentário criado.
      </p>
    </div>

    <template v-if="view?.log.length">
      <h3>Últimos eventos</h3>
      <p v-for="([at, text], i) in view.log" :key="i" class="small">
        <span class="muted">{{ formatDate(new Date(at * 1000).toISOString()) }}</span> {{ text }}
      </p>
    </template>
  </section>
</template>
