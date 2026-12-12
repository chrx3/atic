#!/usr/bin/env bash
# Tiras de cuadros de la pill, sin ventana y sin tocar la pill del usuario.
#
#   bash scripts/pill-frames.sh <tira-grande|inicio|cara-derecha|costado|mas|mas-costado> [cada N cuadros en la tira]
#
# Dibuja la escena con las funciones de forma de la pill (`apps/atic/src/frames.rs`), la avanza
# en pasos de 16 ms con Metal sin ventana y deja un PNG por cuadro más `<escena>-tira.png`
# (los cuadros lado a lado) en la carpeta de salida, que imprime al final. Compila en
# su propio target (`~/Library/Caches/atic-gpui03-agent`), con prioridad baja.
#
# Variables: PILL_FRAMES_OUT (carpeta de salida), CARGO_TARGET_DIR (otro target).
set -euo pipefail

scene="${1:-}"
case "$scene" in
  tira-grande|inicio|cara-derecha|costado|mas|mas-costado) ;;
  *) echo "uso: scripts/pill-frames.sh <tira-grande|inicio|cara-derecha|costado|mas|mas-costado> [cada]" >&2; exit 2 ;;
esac

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/Library/Caches/atic-gpui03-agent}"
export PILL_FRAMES_SCENE="$scene"
export PILL_FRAMES_EVERY="${2:-4}"
export PILL_FRAMES_OUT="${PILL_FRAMES_OUT:-${TMPDIR:-/tmp}/pill-frames/$scene}"
rm -rf "$PILL_FRAMES_OUT"

# Un solo hilo: Metal y el sistema de texto quieren el hilo principal del proceso de prueba.
nice -n 15 cargo test --manifest-path "$root/apps/atic/Cargo.toml" -j 3 \
  frames::guarda_los_cuadros -- --ignored --nocapture --test-threads=1

echo "tira: $PILL_FRAMES_OUT/$scene-tira.png"
echo "cuadros: $PILL_FRAMES_OUT"
