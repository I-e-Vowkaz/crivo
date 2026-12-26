<script setup lang="ts">
import { computed, onMounted } from "vue";
import { checkLogin, login, loginBusy, loginError, loginNeeded, loginWaiting, lookAgain, signOut, startLogin } from "../claudeLogin";
import ClaudeLogin from "./ClaudeLogin.vue";

const badge = computed(() => {
  const l = login.value;
  if (!l) return { kind: "off", text: "conferindo" };
  if (loginWaiting.value) return { kind: "running", text: "entrando" };
  if (l.status === "missing") return { kind: "error", text: "não encontrado" };
  if (loginNeeded.value) return { kind: "error", text: "sem login" };
  return l.status === "ready" ? { kind: "ok", text: "conectado" } : { kind: "off", text: "não sei" };
});
const plan = computed(() => {
  const p = login.value?.account?.plan ?? "";
  return p && p[0].toUpperCase() + p.slice(1);
});
const settled = computed(() => !!login.value && !loginWaiting.value && !loginNeeded.value);

onMounted(() => {
  // um erro antigo já não interessa; o de um login em andamento, sim
  if (!loginWaiting.value) loginError.value = "";
  checkLogin();
});
</script>

<template>
  <section class="card">
    <h2>
      Claude
      <span :class="['badge', badge.kind]">{{ badge.text }}</span>
    </h2>
    <ClaudeLogin />
    <template v-if="settled && login!.from_env">
      <p class="muted small">
        O Crivo foi aberto com <code>{{ login!.from_env }}</code> e usa essa credencial, não o login deste computador.
      </p>
    </template>
    <template v-else-if="settled">
      <p v-if="login!.status === 'unknown'">
        O Claude Code não disse se há login. Atualize-o, ou entre de novo por aqui.
      </p>
      <p v-else-if="login!.account?.email">
        {{ login!.account.email }}<span v-if="plan" class="muted small"> — plano {{ plan }}</span>
      </p>
      <p class="muted small">
        É a mesma conta do Claude Code neste computador: se você sair aqui, o <code>claude</code> do terminal também sai,
        e os reviews em andamento falham. Para trocar, escolha a outra conta na página do Claude que vai abrir.
      </p>
      <div class="alert-actions">
        <template v-if="login!.status === 'ready'">
          <button type="button" class="secondary" :disabled="loginBusy" @click="startLogin">Trocar de conta</button>
          <button type="button" class="secondary" :disabled="loginBusy" @click="signOut">Sair da conta</button>
        </template>
        <template v-else>
          <button type="button" :disabled="loginBusy" @click="startLogin">Entrar com o Claude</button>
          <button type="button" class="secondary" :disabled="loginBusy" @click="lookAgain">Conferir de novo</button>
        </template>
      </div>
    </template>
  </section>
</template>
