#!/usr/bin/env bash
# La pill con hot reload de GPUI 0.3 (solo macOS, debug): `dx serve --hot-patch`
# compila la pill una vez y, al guardar un archivo de `apps/atic/src`, la parcha
# en caliente sin recompilar entera ni reabrirla. Los cambios en `crates/*`,
# `../gpui-m3` o en tipos y structs piden una compilación completa (dx la hace sola).
#
# Necesita el `dx` de Dioxus 0.7.10 (la versión que fija GPUI) en ~/.cargo/bin
# (no el de Deno de Homebrew) y `brew install openssl@3`.
#
# dx arma su propia .app con `apps/atic/Dioxus.toml`: el mismo identificador
# (`com.ciat.atic.pill`) y la misma firma («Atic Dev», ver docs/MACOS.md) que
# `pill-dev-mac.sh`, así que macOS conserva los permisos ya dados.
#
# Uso: bash scripts/pill-hot-mac.sh   (Ctrl+C para salir)
set -euo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pill="$repo/apps/atic"
dx="$HOME/.cargo/bin/dx"
if ! "$dx" --version 2>/dev/null | grep -q '^dioxus 0.7.10'; then
  echo "Falta el dx de Dioxus 0.7.10 en $dx (ver el encabezado de este script)." >&2
  exit 1
fi
if ! security find-identity -v -p codesigning | grep -qF "Atic Dev"; then
  echo "La identidad «Atic Dev» no está en el Llavero: macOS pedirá los permisos de nuevo." >&2
fi
# El Info.plist de la pill, con el ejecutable que arma dx (`pill-gpui`).
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$pill/Cargo.toml" | head -1)"
sed -e "s/@NAME@/Atic Pill/g" -e "s/@ID@/com.ciat.atic.pill/g" -e "s/@VERSION@/$version/g" \
  -e "s#<string>atic-pill</string>#<string>pill-gpui</string>#" \
  "$pill/macos/Info.plist" > "$pill/macos/Info.hot.plist"
# Cierra la pill abierta: tiene el candado de instancia única.
pkill -a -f '\.app/Contents/MacOS/(atic-pill|pill-gpui)( |$)' 2>/dev/null || true
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/Library/Caches/atic-gpui-target}"
# sccache no deja usar el incremental que necesita el hot patch.
export RUSTC_WRAPPER=""
# La pill se relanza responsable de sí misma para usar sus propios permisos
# (`apps/atic/src/platform/macos/hot_reload.rs`).
export PILL_HOT_RELOAD=1
# Tras un hot patch, dx deja un `index.html` en la raíz de la .app: con él la
# firma falla («unsealed contents present in the bundle root») al volver a abrir.
rm -f "$CARGO_TARGET_DIR/dx/pill-gpui/debug/macos/PillGpui.app/index.html"
# Sin cambios en la pill, cargo no vuelve a enlazar y dx falla («Missing linker
# args for fat link»): se fuerza el enlace del crate de la pill (unos segundos).
touch "$pill/src/main.rs"
cd "$pill"
# GPUI solo arma el hot reload con debug_assertions, y `Cargo.toml` se los apaga
# a gpui (por los shaders de DirectX en Windows). dx compila con el perfil
# `desktop-dev`, que hereda de `dev`.
# Firma con la identidad estable (sin Hardened Runtime: los parches del hot reload
# son bibliotecas ad-hoc y con él no cargarían).
exec "$dx" serve --hot-patch --platform macos --features hot-reload \
  --codesign=true --apple-team-id="Atic Dev" --apple-entitlements="$pill/macos/entitlements.plist" \
  --cargo-args="--config=profile.desktop-dev.package.gpui.debug-assertions=true" "$@"