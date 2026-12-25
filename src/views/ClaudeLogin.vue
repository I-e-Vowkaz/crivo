<script setup lang="ts">
import { computed, nextTick, ref, useTemplateRef, watch } from "vue";
import { openUrl } from "@tauri-apps/plugin-opener";
import { errorText } from "../api";
import SieveScene from "./SieveScene.vue";
import {
  cancelLogin,
  login,
  loginBusy,
  loginDone,
  loginError,
  loginNeeded,
  loginWaiting,
  lookAgain,
  sendCode,
  startLogin,
} from "../claudeLogin";

const code = ref("");
const input = useTemplateRef("input");

const reason = computed(() => {
  const l = login.value;
  if (l?.status === "missing") return "Não achei o Claude Code neste computador. Instale em claude.com/claude-code e confira de novo.";
  if (l?.from_env) return `O Claude recusou a credencial de ${l.from_env}, com que o Crivo foi aberto. Troque o valor, ou abra o app sem a variável.`;
  if (l?.status === "ready") return "O Claude recusou o login guardado neste computador. Entre de novo para os reviews voltarem.";
  return "O Claude Code está sem login, e sem ele nenhum review roda.";
});

watch(loginWaiting, async (on) => {
  code.value = "";
  await nextTick();
  if (on) input.value?.focus();
});

async function openPage() {
  try {
    await openUrl(login.value!.url!);
  } catch (e) {
    loginError.value = errorText(e);
  }
}
</script>

<template>
  <div class="claude-login">
    <template v-if="loginWaiting">
      <p role="status">
        Termine de entrar na aba do navegador que acabou de abrir. O Crivo percebe sozinho.
        <button v-if="login?.url" type="button" class="link" @click="openPage">Não abriu? Abrir a página de login</button>
      </p>
      <SieveScene v-if="!loginError" scene="waiting" />
      <form @submit.prevent="sendCode(code)">
        <label>
          Se o Claude mostrar um código, cole aqui
          <input ref="input" v-model="code" type="text" autocomplete="off" spellcheck="false" maxlength="2000" />
        </label>
        <button type="submit" :disabled="loginBusy || !code.trim()">Enviar código</button>
        <button type="button" class="secondary" @click="cancelLogin">Cancelar</button>
      </form>
    </template>
    <template v-else-if="loginNeeded">
      <p role="alert">{{ reason }}</p>
      <div class="alert-actions">
        <button v-if="login?.status !== 'missing' && !login?.from_env" type="button" :disabled="loginBusy" @click="startLogin">
          Entrar com o Claude
        </button>
        <button type="button" class="secondary" :disabled="loginBusy" @click="lookAgain">Conferir de novo</button>
      </div>
    </template>
    <p v-else-if="loginDone" role="status">Login feito. A peneira já pode trabalhar.</p>
    <p v-if="loginError" class="msg error" role="alert">{{ loginError }}</p>
    <div v-if="loginError && !loginWaiting && !loginNeeded" class="alert-actions">
      <button type="button" class="secondary" @click="loginError = ''">Fechar</button>
    </div>
  </div>
</template>

<style scoped>
.claude-login > p:first-child {
  margin: 0;
}
.claude-login form {
  margin-top: 10px;
}
.claude-login label {
  flex: 1 1 260px;
}
</style>
