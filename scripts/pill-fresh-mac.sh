#!/usr/bin/env bash
# Abre Atic como lo vería alguien que acaba de instalarlo: sin configuración, sin sesiones de
# agentes, sin proyectos y con un PATH mínimo. Usa un HOME de mentira, así que no toca tus datos
# ni tus agentes (los CLI buscan su sesión en ~/.claude, ~/.codex, etc.).
#
#   bash scripts/pill-fresh-mac.sh           # pill completa con el onboarding (perfil nuevo)
#   bash scripts/pill-fresh-mac.sh --code    # solo la ventana de Atic Code (sin onboarding)
#   bash scripts/pill-fresh-mac.sh --keep    # reutiliza el perfil de la vez anterior
#   bash scripts/pill-fresh-mac.sh --stop    # cierra esa pill de prueba
#
# Ojo: la pill de prueba convive con la tuya, pero las dos pelean el borde de arriba de la
# pantalla y los atajos globales. Ciérrala con --stop al terminar. El llavero del sistema sí es
# el tuyo: un agente con sesión guardada ahí puede aparecer conectado.
#
# Requiere haber compilado antes con scripts/pill-dev-mac.sh.
set -euo pipefail

target="${CARGO_TARGET_DIR:-$HOME/Library/Caches/atic-gpui-target}"
bin="$target/debug/Atic Pill.app/Contents/MacOS/atic-pill"
fresh="${ATIC_FRESH_HOME:-/tmp/atic-fresh-home}"

if [[ "${1:-}" == "--stop" ]]; then
  pkill -f "$bin" -P 1 >/dev/null 2>&1 || true
  # Solo la de HOME de mentira: la pill real sigue.
  for pid in $(pgrep -f "Atic Pill.app/Contents/MacOS/atic-pill" || true); do
    if ps eww -p "$pid" 2>/dev/null | grep -q "HOME=$fresh"; then kill "$pid"; echo "cerrada la pill de prueba ($pid)"; fi
  done
  exit 0
fi
if [[ ! -x "$bin" ]]; then
  echo "No encuentro $bin: compila antes con scripts/pill-dev-mac.sh" >&2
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
