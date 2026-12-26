<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import ClaudeAccount from "./ClaudeAccount.vue";
import WebhookSettings from "./WebhookSettings.vue";
import { api, errorText, formatDate, jiraSite, normalizeJiraSite, type AppInfo, type BitbucketAccount, type BitbucketRepo } from "../api";

const info = ref<AppInfo | null>(null);
const email = ref("");
const workspace = ref("");
const githubRepos = ref("");
const githubToken = ref("");
const githubTokenSaved = ref(false);
const githubAccount = ref("");
const githubMode = ref("gh");
/** Repositórios monitorados (slugs) e a lista do workspace para marcar. */
const monitored = ref<string[]>([]);
const repoList = ref<BitbucketRepo[]>([]);
const repoFilter = ref("");
const reposLoading = ref(false);
const reposError = ref("");
const reposRoot = ref("");
const jiraSiteInput = ref("");
const syncScope = ref<"mine" | "all">("mine");
const tokenSaved = ref(false);
const tokenInput = ref("");
const account = ref<BitbucketAccount | null>(null);
const busy = ref(false);
/** Projetos ocultados na tela "Minhas branches". */
const hiddenProjects = ref<string[]>([]);
const message = ref<{ kind: "ok" | "error"; text: string } | null>(null);

/** Os campos já têm o que está salvo. Antes disso, Salvar gravaria os vazios por cima. */
const ready = ref(false);

async function load() {
  try {
    const get = api.settingGet;
    email.value = (await get<string>("bitbucket.email")) ?? "";
    workspace.value = (await get<string>("bitbucket.workspace")) ?? "";
    const r = await get<string[] | string>("bitbucket.repos");
    monitored.value = Array.isArray(r) ? r : (r ?? "").split(",").map((x) => x.trim()).filter(Boolean);
    githubRepos.value = ((await get<string[]>("github.repos")) ?? []).join(", ");
    githubMode.value = (await get<string>("github.auth_mode")) ?? "gh";
    reposRoot.value = (await get<string>("repos.root")) ?? "";
    jiraSiteInput.value = (await get<string>("jira.site")) ?? "";
    syncScope.value = (await get<string>("sync.scope")) === "all" ? "all" : "mine";
    hiddenProjects.value = (await get<string[]>("branches.hidden")) ?? [];
    ready.value = true;
  } catch (e) {
    message.value = { kind: "error", text: errorText(e) };
    return;
  }
  // o cofre pode falhar (sem Secret Service, por exemplo) sem levar os campos junto
  try {
    info.value = await api.appInfo();
    githubTokenSaved.value = (await api.secretStatus("github")).saved;
    tokenSaved.value = (await api.secretStatus("bitbucket")).saved;
    account.value = await api.bitbucketAccount();
    if (tokenSaved.value) loadRepos();
  } catch (e) {
    message.value = { kind: "error", text: errorText(e) };
  }
}

/** Lista os repositórios do workspace salvo (precisa do token). Não bloqueia o resto da tela. */
async function loadRepos() {
  reposLoading.value = true;
  reposError.value = "";
  try {
    repoList.value = await api.bitbucketRepos();
  } catch (e) {
    reposError.value = errorText(e);
  } finally {
    reposLoading.value = false;
  }
}

/** Os da lista mais os monitorados que o workspace não mostra (apagados, sem acesso); marcados primeiro. */
const repoRows = computed(() => {
  const inList = new Set(repoList.value.map((r) => r.slug));
  const rows = [
    ...repoList.value.map((r) => ({ slug: r.slug, name: r.name, outside: false })),
    ...monitored.value.filter((s) => !inList.has(s)).map((s) => ({ slug: s, name: s, outside: true })),
  ];
  const q = repoFilter.value.trim().toLowerCase();
  const shown = q ? rows.filter((r) => r.slug.toLowerCase().includes(q) || r.name.toLowerCase().includes(q)) : rows;
  const on = (r: { slug: string }) => monitored.value.includes(r.slug);
  return [...shown.filter(on), ...shown.filter((r) => !on(r))];
});

function toggleRepo(slug: string, checked: boolean) {
  monitored.value = checked ? [...new Set([...monitored.value, slug])] : monitored.value.filter((s) => s !== slug);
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
    busy.value = false;
  }
}

const hiddenMsg = ref<{ kind: "ok" | "error"; text: string } | null>(null);

async function showProject(slug: string) {
  hiddenMsg.value = null;
  try {
    const rest = hiddenProjects.value.filter((x) => x !== slug);
    await api.settingSet("branches.hidden", rest);
    hiddenProjects.value = rest;
    hiddenMsg.value = { kind: "ok", text: `${slug} volta a aparecer em Minhas branches.` };
  } catch (e) {
    hiddenMsg.value = { kind: "error", text: errorText(e) };
  }
}

const splitList = (s: string) => s.split(",").map((x) => x.trim()).filter(Boolean);
const saveAccount = () =>
  run(async () => {
    await api.settingSet("bitbucket.email", email.value.trim());
    await api.settingSet("bitbucket.workspace", workspace.value.trim());
    await api.settingSet("bitbucket.repos", monitored.value);
  }, "Bitbucket salvo.");

const saveProjectSettings = () => run(async () => {
    await api.settingSet("repos.root", reposRoot.value.trim());
    await api.settingSet("sync.scope", syncScope.value);
    const site = normalizeJiraSite(jiraSiteInput.value);
    await api.settingSet("jira.site", site);
    jiraSiteInput.value = site;
    jiraSite.value = site;
  }, "Pasta dos projetos, Jira e lista de PRs salvos.");

const saveGithubRepos = () => run(async () => {
  await api.settingSet("github.repos", splitList(githubRepos.value));
}, "Repositórios GitHub salvos.");

const saveGithubToken = () => run(async () => {
  const account = await api.githubSaveToken(githubToken.value);
  githubAccount.value = account.login;
  githubMode.value = account.mode;
  githubTokenSaved.value = true;
  githubToken.value = "";
}, "Token GitHub validado e salvo.");

const useGh = () => run(async () => {
  const account = await api.githubUseGh();
  githubAccount.value = account.login;
  githubMode.value = account.mode;
}, "Credencial local do gh validada.");
const loginGh = () => run(() => api.githubLogin(), "Conclua o login OAuth 2 no terminal e depois valide a credencial aqui.");
const deleteGithubToken = () => run(async () => {
  await api.secretDelete("github");
  githubTokenSaved.value = false;
  githubMode.value = "gh";
}, "Token GitHub removido.");

const saveToken = () =>
  run(async () => {
    account.value = await api.bitbucketSaveToken(tokenInput.value);
    tokenSaved.value = true;
    tokenInput.value = "";
    loadRepos();
  }, "Token salvo.");

const deleteToken = () =>
  run(async () => {
    tokenSaved.value = (await api.secretDelete("bitbucket")).saved;
    account.value = null;
  }, "Token removido.");

onMounted(load);
</script>

<template>
  <p v-if="message" :class="['msg', message.kind]">{{ message.text }}</p>
  <ClaudeAccount />
  <section class="card">
    <h2>GitHub.com</h2>
    <form class="grid" @submit.prevent="saveGithubRepos">
      <label class="wide">Repositórios monitorados (owner/repo, separados por vírgula)
        <input v-model="githubRepos" placeholder="minha-org/meu-repo" />
      </label>
      <div><button type="submit" :disabled="busy || !ready">Salvar repositórios</button></div>
    </form>
    <p class="muted small">Autenticação atual: {{ githubMode === "token" ? "token" : "GitHub CLI" }} {{ githubAccount ? `(${githubAccount})` : "" }}</p>
    <div class="token">
      <form @submit.prevent="saveGithubToken">
        <input v-model="githubToken" type="password" autocomplete="off" placeholder="Token GitHub" />
        <button type="submit" :disabled="busy || !githubToken.trim()">Usar token</button>
        <button v-if="githubTokenSaved" type="button" class="secondary" :disabled="busy" @click="deleteGithubToken">Remover token</button>
      </form>
      <button type="button" class="secondary" :disabled="busy" @click="useGh">Usar login do gh nesta máquina</button>
      <button type="button" class="secondary" :disabled="busy" @click="loginGh">Entrar com OAuth 2 pelo gh</button>
      <p class="muted small">Depois de concluir o login no terminal, clique em “Usar login do gh nesta máquina”.</p>
    </div>
  </section>
  <section class="card">
    <h2>Projetos locais, Jira e lista de PRs</h2>
    <form class="grid" @submit.prevent="saveProjectSettings">
      <label class="wide">
        Pasta dos clones locais (cada repo em &lt;pasta&gt;/&lt;repo&gt;; GitHub também aceita &lt;pasta&gt;/&lt;owner&gt;/&lt;repo&gt;)
        <input v-model="reposRoot" type="text" autocomplete="off" placeholder="~/Projects (padrão)" />
      </label>
      <label class="wide">
        Site do Jira (opcional; deixe vazio para usar apenas a descrição da PR e GitHub Issues)
        <input v-model="jiraSiteInput" type="text" autocomplete="off" placeholder="empresa.atlassian.net" />
      </label>
      <label class="wide">
        PRs que o Crivo lista
        <select v-model="syncScope">
          <option value="mine">Só os meus (revisor ou autor)</option>
          <option value="all">Todos os PRs abertos dos repositórios (agente autônomo)</option>
        </select>
      </label>
      <div><button type="submit" :disabled="busy || !ready">Salvar</button></div>
    </form>
  </section>
  <section class="card">
    <h2>Bitbucket</h2>
    <form class="grid" @submit.prevent="saveAccount">
      <label>
        Email da conta Atlassian
        <input v-model="email" type="email" autocomplete="off" placeholder="voce@empresa.com.br" />
      </label>
      <label>
        Workspace
        <input v-model="workspace" type="text" autocomplete="off" placeholder="minha-empresa" />
      </label>
      <div class="wide repo-picker">
        <div class="repo-head">
          <span>Repositórios monitorados ({{ monitored.length }})</span>
          <button type="button" class="secondary small-btn" :disabled="reposLoading || !tokenSaved" @click="loadRepos">
            {{ reposLoading ? "Buscando…" : "Atualizar lista" }}
          </button>
        </div>
        <p v-if="!tokenSaved" class="muted small">Salve e valide o token para listar os repositórios do workspace.</p>
        <p v-else-if="reposError" class="msg error">{{ reposError }}</p>
        <input v-if="repoRows.length > 8 || repoFilter" v-model="repoFilter" type="search" autocomplete="off" placeholder="filtrar repositórios" />
        <ul v-if="repoRows.length" class="repo-list">
          <li v-for="r in repoRows" :key="r.slug" :class="{ on: monitored.includes(r.slug) }">
            <label class="check repo-row">
              <input type="checkbox" :checked="monitored.includes(r.slug)" @change="toggleRepo(r.slug, ($event.target as HTMLInputElement).checked)" />
              <span class="repo-slug">{{ r.slug }}</span>
              <span v-if="r.name !== r.slug" class="repo-name">{{ r.name }}</span>
              <span v-if="r.outside" class="badge off push">fora do workspace</span>
            </label>
          </li>
        </ul>
        <p v-else-if="tokenSaved && !reposLoading && !reposError" class="muted small">Nenhum repositório encontrado.</p>
        <p class="muted small">Mudou o workspace? Salve e use "Atualizar lista". A seleção só vale depois de Salvar.</p>
      </div>
      <div><button type="submit" :disabled="busy || !ready">Salvar</button></div>
    </form>

    <div class="token">
      <div>
        API token
        <span :class="['badge', tokenSaved ? 'ok' : 'off']">{{ tokenSaved ? "salvo" : "não salvo" }}</span>
        <span v-if="account" class="muted small">— {{ account.user.display_name }}, validado em {{ formatDate(account.validated_at) }}</span>
      </div>
      <form @submit.prevent="saveToken">
        <input
          v-model="tokenInput"
          type="password"
          autocomplete="off"
          :placeholder="tokenSaved ? 'colar um token novo para substituir' : 'colar o token'"
        />
        <button type="submit" :disabled="busy || !tokenInput.trim()">Salvar token</button>
        <button v-if="tokenSaved" type="button" class="secondary" :disabled="busy" @click="deleteToken">Remover</button>
      </form>
      <p class="muted small">
        Leitura: <code>read:pullrequest</code>, <code>read:repository</code>, <code>read:user</code>. Para publicar os
        achados como comentário no PR, acrescente <code>write:pullrequest</code> (qualquer outro escopo de escrita é
        recusado). Fica no cofre do sistema e nunca volta para esta tela.
      </p>
    </div>

  </section>

  <WebhookSettings />

  <section class="card">
    <h2>Minhas branches</h2>
    <p class="muted small">Projetos ocultados na tela Minhas branches. Mostrar devolve o projeto para a lista.</p>
    <p v-if="!hiddenProjects.length" class="muted small">Nenhum projeto oculto.</p>
    <ul v-else class="hidden-list">
      <li v-for="slug in hiddenProjects" :key="slug">
        <code>{{ slug }}</code>
        <button type="button" class="secondary small-btn" @click="showProject(slug)">Mostrar</button>
      </li>
    </ul>
    <p v-if="hiddenMsg" :class="['msg', hiddenMsg.kind]">{{ hiddenMsg.text }}</p>
  </section>

  <section v-if="info" class="card">
    <h2>Sobre</h2>
    <dl>
      <dt>Versão</dt>
      <dd>{{ info.version }}</dd>
      <dt>Banco</dt>
      <dd><code>{{ info.db_path }}</code></dd>
      <dt>Schema</dt>
      <dd>{{ info.schema_version }} de {{ info.schema_latest }}</dd>
      <dt>Cofre do sistema</dt>
      <dd>
        <span v-if="!info.keyring_error" class="badge ok">acessível</span>
        <span v-else class="badge error">{{ info.keyring_error }}</span>
      </dd>
    </dl>
  </section>
</template>
