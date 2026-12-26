#!/bin/sh
# Instala ou atualiza o Crivo para o seu usuário:
#   curl -fsSL https://raw.githubusercontent.com/I-e-Vowkaz/crivo/main/install.sh | sh
#
# CRIVO_DIR      pasta do código (padrão: ~/.local/src/crivo)
# CRIVO_PREFIX   onde instalar (padrão: ~/.local)
# CRIVO_REPO     endereço do repositório git
# CRIVO_SERVICE  1 para ligar o receptor de webhooks no systemd do usuário
set -eu

say() { printf '%s\n' "$@"; }
die() { printf 'Erro: %s\n' "$*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

check_deps() {
  [ "$(uname -s)" = Linux ] || die "o Crivo só roda no Linux."
  [ "$(id -u)" != 0 ] || die "rode com o seu usuário, não como root: o Crivo usa o seu login do Claude Code."
  missing=
  for c in git curl node npm cargo pkg-config python3 cc; do has "$c" || missing="$missing $c"; done
  if has pkg-config && ! pkg-config --exists webkit2gtk-4.1; then missing="$missing webkit2gtk-4.1"; fi
  if [ -n "$missing" ]; then
    say "Falta instalar:$missing" "" \
      "Fedora: sudo dnf install git curl nodejs npm python3 gcc webkit2gtk4.1-devel openssl-devel librsvg2-devel" \
      "Debian/Ubuntu: sudo apt install git curl python3 build-essential pkg-config libwebkit2gtk-4.1-dev" \
      "  libssl-dev librsvg2-dev libdbus-1-dev" \
      "Rust: https://rustup.rs    Node 22 ou mais novo: https://nodejs.org" >&2
    die "instale o que falta e rode de novo."
  fi
  [ "$(node -p 'process.versions.node.split(".")[0]')" -ge 22 ] || die "o Node precisa ser 22 ou mais novo: $(node -v)."
}

get_code() {
  if [ -e "$dir/.git" ]; then
    grep -q '"name": "pr-review-orchestrator"' "$dir/package.json" 2>/dev/null ||
      die "$dir é outro projeto. Escolha outra pasta com CRIVO_DIR."
    say "Atualizando $dir"
    git -C "$dir" pull -q --ff-only || die "não consegui atualizar $dir. Seus arquivos ficaram como estavam."
    return
  fi
  if [ -e "$dir" ] && [ -n "$(ls -A "$dir" 2>/dev/null || echo arquivo)" ]; then
    die "$dir já existe e não está vazia. Escolha outra pasta com CRIVO_DIR."
  fi
  say "Baixando para $dir"
  mkdir -p "$(dirname "$dir")"
  git clone -q --depth 1 "$repo" "$dir"
}

# Grava a entrada padrão em $1 só se o arquivo ainda não existir.
create() {
  if [ -e "$1" ]; then say "Mantido: $1"; cat >/dev/null; return; fi
  mkdir -p "$(dirname "$1")"
  (umask 077 && cat >"$1")
  say "Criado: $1"
}

install_app() {
  assets="$prefix/lib/PR Review Orchestrator"
  mkdir -p "$prefix/bin" "$assets"
  rm -rf "$assets/claude.new"
  cp -R "$dir/claude" "$assets/claude.new"
  cp -R "$dir/packaging/claude-skill" "$assets/claude.new/skills"
  rm -rf "$assets/claude"
  mv "$assets/claude.new" "$assets/claude"
  # troca por rename: funciona com o app aberto, que segue na versão antiga até fechar
  cp "$dir/src-tauri/target/release/pr-review-orchestrator" "$bin.new"
  chmod 755 "$bin.new"
  mv -f "$bin.new" "$bin"
  icon="$prefix/share/icons/hicolor/128x128/apps/crivo.png"
  mkdir -p "$(dirname "$icon")"
  cp "$dir/src-tauri/icons/128x128.png" "$icon"
}

configure() {
  create "$prefix/share/applications/crivo.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Crivo
Comment=Review de PRs com agentes do Claude Code
Exec="$bin"
Icon=$icon
Categories=Development;
EOF
  create "$conf/serve.env" <<EOF
# Segredos do receptor de webhooks (crivo-serve.service). Só o seu usuário lê este arquivo.
CRIVO_SECRET_WEBHOOK_SECRET=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
#CRIVO_SECRET_GITHUB_TOKEN=
#CRIVO_SECRET_BITBUCKET_TOKEN=
EOF
  create "$unit" <<EOF
[Unit]
Description=Crivo: receptor de webhooks

[Service]
EnvironmentFile=$(printf %s "$conf" | sed 's/%/%%/g')/serve.env
Environment="PATH=$(printf %s "$PATH" | sed 's/%/%%/g')"
ExecStart="$(printf %s "$bin" | sed 's/%/%%/g')" serve --bind 127.0.0.1 --port 8377
KillSignal=SIGTERM
KillMode=mixed
TimeoutStopSec=60
Restart=on-failure
RestartSec=10
SuccessExitStatus=130
RestartPreventExitStatus=2

[Install]
WantedBy=default.target
EOF
}

# Tudo numa função: um download cortado no meio não roda nada.
main() {
  repo=${CRIVO_REPO:-https://github.com/I-e-Vowkaz/crivo.git}
  dir=${CRIVO_DIR:-$HOME/.local/src/crivo}
  prefix=${CRIVO_PREFIX:-$HOME/.local}
  case $dir in /*) ;; *) dir=$PWD/$dir ;; esac
  case $prefix in /*) ;; *) prefix=$PWD/$prefix ;; esac
  bin=$prefix/bin/pr-review-orchestrator
  conf=${XDG_CONFIG_HOME:-$HOME/.config}/crivo
  unit=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/crivo-serve.service

  check_deps
  get_code
  cd "$dir"
  say "Instalando os pacotes do npm"
  npm ci --no-audit --no-fund --loglevel=error </dev/null
  say "Compilando (a primeira vez leva alguns minutos)"
  npm run tauri build -- --no-bundle </dev/null
  install_app
  configure

  if [ "${CRIVO_SERVICE:-}" = 1 ]; then
    systemctl --user daemon-reload
    systemctl --user enable crivo-serve.service
    systemctl --user restart crivo-serve.service
  fi

  say "" "Crivo instalado em $bin"
  has claude || say "Falta o Claude Code, que faz os reviews: https://claude.com/claude-code"
  other=$(command -v pr-review-orchestrator || true)
  [ "$other" = "$bin" ] || say "Atenção: no seu PATH, pr-review-orchestrator é ${other:-nenhum}. Use $bin."
  say "Abra pelo menu ou rode: $bin" "Pelo terminal: $bin configure --help" \
    "Webhook e servidor: $dir/docs/agent.md"
}

main "$@"
