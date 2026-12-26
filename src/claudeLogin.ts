import { computed, ref } from "vue";
import { api, errorText, type ClaudeLogin } from "./api";

/** Compartilhado: o aviso do topo e o cartão de Configurações mostram o mesmo login. Null até a primeira resposta. */
export const login = ref<ClaudeLogin | null>(null);
export const loginError = ref("");
export const loginBusy = ref(false);
/** Acabou de entrar: fica ligado por alguns segundos, para a tela avisar. */
export const loginDone = ref(false);

export const loginWaiting = computed(() => login.value?.sign_in === "waiting");
export const loginNeeded = computed(() => {
  const l = login.value;
  return !!l && !loginWaiting.value && (l.status === "signed-out" || l.status === "missing" || l.refused);
});

let timer: ReturnType<typeof setTimeout> | undefined;
let doneTimer: ReturnType<typeof setTimeout> | undefined;
let latest = 0;
let checkedAt = 0;

export async function checkLogin(again = false) {
  clearTimeout(timer);
  const mine = ++latest;
  checkedAt = Date.now();
  let now: ClaudeLogin;
  try {
    now = await api.claudeLoginGet(again);
  } catch (e) {
    if (mine === latest) loginError.value = errorText(e);
    return;
  }
  if (mine !== latest) return;
  const waited = loginWaiting.value;
  const needed = loginNeeded.value;
  if (now.sign_in === "waiting") {
    timer = setTimeout(() => checkLogin(), 2000);
  } else if (waited && now.sign_in === "done" && now.status === "ready") {
    loginError.value = "";
    loginDone.value = true;
    clearTimeout(doneTimer);
    doneTimer = setTimeout(() => (loginDone.value = false), 10_000);
  } else if (waited && now.sign_in === "failed") {
    loginError.value ||= "O login não terminou. Comece de novo.";
  }
  login.value = now;
  // entrou pelo terminal: o erro da tentativa anterior já não vale
  if (needed && !loginNeeded.value && !loginWaiting.value) loginError.value = "";
}

/** Quem entrou pelo terminal volta para a janela: confere, sem abrir um processo a cada troca de foco. */
export function checkLoginOnFocus() {
  if (!loginBusy.value && Date.now() - checkedAt > 10_000) checkLogin();
}

async function attempt(action: () => Promise<void>) {
  loginError.value = "";
  loginDone.value = false;
  loginBusy.value = true;
  try {
    await action();
  } catch (e) {
    loginError.value = errorText(e);
  }
  await checkLogin();
  loginBusy.value = false;
}

export const startLogin = () => attempt(api.claudeLoginStart);
export const sendCode = (code: string) => attempt(() => api.claudeLoginCode(code));
export const cancelLogin = () => attempt(api.claudeLoginCancel);
export const signOut = () => attempt(api.claudeLogout);
export async function lookAgain() {
  loginError.value = "";
  loginBusy.value = true;
  await checkLogin(true);
  loginBusy.value = false;
}
