#!/usr/bin/env bash
# Abre Atic como lo vería alguien que acaba de instalarlo: sin configuración, sin sesiones de
# agentes, sin proyectos y con un PATH mínimo. Usa un HOME de mentira, así que no toca tus datos
# ni tus agentes (los CLI buscan su sesión en ~/.claude, ~/.codex, etc.).
#
#   bash scripts/pill-fresh-mac.sh           # pill completa con el onboarding (perfil nuevo)
#   bash scripts/pill-fresh-mac.sh --code    # solo la ventana de Atic Code (sin onboarding)
#   bash scripts/pill-fresh-mac.sh --keep    # reutiliza el perfil de la vez anterior
#   bash scripts/pill-fresh-mac.sh --stop    # cierra esa pill de prueba
#   bash scripts/pill-fresh-mac.sh --build   # compila lo último y arma una copia APARTE de la app
#                                            # (no cierra ni reemplaza tu pill real); luego se abre sola
#
# Ojo: la pill de prueba convive con la tuya, pero las dos pelean el borde de arriba de la
# pantalla y los atajos globales. Ciérrala con --stop al terminar. El llavero del sistema sí es
# el tuyo: un agente con sesión guardada ahí puede aparecer conectado.
#
# Sin --build usa la copia de la última vez (o, si no hay, la app de desarrollo ya compilada).
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pill="$repo/apps/atic"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/Library/Caches/atic-gpui-target}"
target="$CARGO_TARGET_DIR"
fresh_app="${ATIC_FRESH_APP:-/tmp/atic-fresh-app/Atic Fresh.app}"
fresh="${ATIC_FRESH_HOME:-/tmp/atic-fresh-home}"
if [[ -x "$fresh_app/Contents/MacOS/atic-pill" ]]; then
  bin="$fresh_app/Contents/MacOS/atic-pill"
else
  bin="$target/debug/Atic Pill.app/Contents/MacOS/atic-pill"
fi

# Arma una copia aparte de la app con lo último del repo, sin tocar la pill de desarrollo en uso.
build_fresh_app() {
  export RUSTC_WRAPPER=""
  export CARGO_PROFILE_DEV_OPT_LEVEL="${CARGO_PROFILE_DEV_OPT_LEVEL:-1}"
  echo "→ compilando la pill…"
  cargo build --manifest-path "$pill/Cargo.toml" -j "${PILL_JOBS:-4}"
  if [[ ! -f "$pill/sidecar/dist/agent.mjs" || "$pill/sidecar/agent.mjs" -nt "$pill/sidecar/dist/agent.mjs" ]]; then
    echo "→ empaquetando el agente de Atic Code…"
    (cd "$pill/sidecar" && pnpm install --frozen-lockfile >/dev/null && pnpm run build >/dev/null)
  fi
  local base="$target/debug/Atic Pill.app"
  if [[ ! -d "$base" ]]; then
    echo "Falta $base: compila una vez con scripts/pill-dev-mac.sh para tener la base de la app." >&2
    exit 1
  fi
  echo "→ armando $fresh_app"
  rm -rf "$(dirname "$fresh_app")"
  mkdir -p "$(dirname "$fresh_app")"
  cp -R "$base" "$fresh_app"
  cp "$target/debug/pill-gpui" "$fresh_app/Contents/MacOS/atic-pill"
  cp "$pill/sidecar/dist/agent.mjs" "$fresh_app/Contents/Resources/sidecar/agent.mjs"
  [[ -x "$target/release/atic-mcp" ]] && cp "$target/release/atic-mcp" "$fresh_app/Contents/MacOS/atic-mcp"
  for f in "$fresh_app/Contents/MacOS/atic-mcp" "$fresh_app/Contents/MacOS/atic-apple"; do
    [[ -f "$f" ]] && codesign --force --options runtime --sign - "$f"
  done
  codesign --force --options runtime --entitlements "$pill/macos/entitlements.plist" --sign - "$fresh_app"
  bin="$fresh_app/Contents/MacOS/atic-pill"
}

if [[ "${1:-}" == "--stop" ]]; then
  # Solo la pill con el HOME de mentira (se reconoce por su entorno): la tuya NO se toca.
  for pid in $(pgrep -f "/Contents/MacOS/atic-pill" || true); do
    if ps eww -p "$pid" 2>/dev/null | grep -q "HOME=$fresh"; then kill "$pid"; echo "cerrada la pill de prueba ($pid)"; fi
  done
  exit 0
fi
for arg in "$@"; do
  [[ "$arg" == "--build" ]] && build_fresh_app
done
if [[ ! -x "$bin" ]]; then
  echo "No encuentro $bin: compila antes con scripts/pill-dev-mac.sh o usa --build" >&2
  exit 1
fi

mode=full
keep=0
for arg in "$@"; do
  case "$arg" in
    --code) mode=code ;;
    --keep) keep=1 ;;
  esac
done
[[ $keep == 0 ]] && rm -rf "$fresh"
mkdir -p "$fresh"
echo "Perfil de mentira: $fresh"
env_args=(HOME="$fresh" PATH="/usr/bin:/bin:/usr/sbin:/sbin")
[[ $mode == code ]] && env_args+=(CODE_ALONE=1)
# Sin `exec` y en segundo plano: así la terminal queda libre y `--stop` la encuentra por su HOME.
env "${env_args[@]}" "$bin" >"$fresh/pill.log" 2>&1 &
echo "Abierta (pid $!). Para cerrarla: bash scripts/pill-fresh-mac.sh --stop"
