#!/usr/bin/env bash
# La pill GPUI en macOS: compila, la empaqueta como .app, la firma y la abre.
# Es el `pill-dev.ps1` de Windows para Mac.
#
# Empaquetada, la pill tiene su propio nombre en Ajustes del Sistema (los
# permisos de Accesibilidad, Pantalla y Micrófono quedan a nombre de ella y no
# de la terminal), avisos con clic y su ícono. Firmada con la identidad propia
# de ~/.tauri/atic-signing-identity («Atic Dev», ver docs/MACOS.md) macOS
# conserva los permisos entre compilaciones; sin ella, firma ad-hoc y hay que
# volver a darlos después de cada compilación.
#
# Uso (desde cualquier carpeta):
#   bash scripts/pill-dev-mac.sh            # debug, cierra la anterior y abre
#   bash scripts/pill-dev-mac.sh --release  # optimizada
#   bash scripts/pill-dev-mac.sh --no-open  # solo compila y empaqueta
#   bash scripts/pill-dev-mac.sh --install  # además la copia a /Applications
#   bash scripts/pill-dev-mac.sh --watch    # recompila y reabre al guardar
#   PILL_FAKE_NOTCH=1 bash scripts/pill-dev-mac.sh  # simula el notch de una MacBook
#
# Con --watch vigila la pill, `crates/` y `../gpui-m3`; al guardar compila y
# reabre la pill, de a una compilación: lo que se guarde mientras compila entra
# en la siguiente. Si no compila, la pill anterior sigue abierta. Ctrl+C sale.
#
# Las variables `PILL_*` de la terminal pasan a la pill abierta.
#
# Compila en ~/Library/Caches/atic-gpui-target (o $CARGO_TARGET_DIR) para no
# chocar con `tauri dev`. La .app queda en <target>/<perfil>/Atic Pill.app.

set -euo pipefail

profile=debug
open_app=1
install=0
watch=0
for arg in "$@"; do
  case "$arg" in
    --release) profile=release ;;
    --no-open) open_app=0 ;;
    --install) install=1 ;;
    --watch) watch=1 ;;
    *) echo "Opción desconocida: $arg" >&2; exit 1 ;;
  esac
done

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pill="$repo/apps/atic"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/Library/Caches/atic-gpui-target}"

if [[ ! -d "$repo/../gpui-m3" ]]; then
  echo "Falta ../gpui-m3 (los componentes de Atic Code): git clone https://github.com/chrx3/gpui-m3.git $(cd "$repo/.." && pwd)/gpui-m3" >&2
  exit 1
fi

# El perfil dev de la pill usa incremental (un cambio chico recompila en
# segundos), y sccache lo prohíbe: el build falla con «incremental compilation
# is prohibited». En debug la pill compila sin el wrapper; tampoco le servía:
# el target es fijo, las dependencias se compilan una vez, y el crate de la
# pill, que es lo que se recompila, sccache no lo cachea. Un RUSTC_WRAPPER
# vacío anula el `rustc-wrapper` de ~/.cargo/config.toml.
[[ "$profile" == debug ]] && export RUSTC_WRAPPER=""

# En Mac la pill de dev va con opt-level 1: sin optimizar, la Pizarra tardaba
# muchísimo en aparecer, y un cambio chico recompila igual de rápido. El
# `Cargo.toml` se queda en 0 porque en Windows/MSVC optimizado + incremental
# corrompe el enlazado. Se pisa con CARGO_PROFILE_DEV_OPT_LEVEL=0.
export CARGO_PROFILE_DEV_OPT_LEVEL="${CARGO_PROFILE_DEV_OPT_LEVEL:-1}"

cargo_args=(build --manifest-path "$pill/Cargo.toml" -j "${PILL_JOBS:-4}")
[[ "$profile" == release ]] && cargo_args+=(--release)

update_pill() {
  echo "→ compilando la pill ($profile)…"
  local inicio=$SECONDS
  # Con `||` afuera (el modo watch) `set -e` no corta la función: el error va a mano.
  cargo "${cargo_args[@]}" || { echo "La pill no compiló." >&2; return 1; }
  echo "→ compilada en $((SECONDS - inicio)) s"

  # El agente de Atic Code, empaquetado en un solo archivo: se rehace si cambió cualquiera
  # de sus módulos (los tests no entran).
  if [[ ! -f "$pill/sidecar/dist/agent.mjs" || -n "$(find "$pill/sidecar" -maxdepth 1 -name '*.mjs' ! -name '*.test.mjs' -newer "$pill/sidecar/dist/agent.mjs")" ]]; then
    echo "→ empaquetando el agente de Atic Code…"
    (cd "$pill/sidecar" && pnpm install --frozen-lockfile >/dev/null && pnpm run build >/dev/null)
  fi

  # La voz de macOS y Apple Intelligence: un ayudante en Swift (macOS 26+).
  apple_bin="$CARGO_TARGET_DIR/$profile/atic-apple"
  if [[ ! -x "$apple_bin" || "$pill/macos/apple/main.swift" -nt "$apple_bin" ]]; then
    echo "→ compilando atic-apple (Swift)…"
    swiftc -parse-as-library -O -target "$(uname -m)-apple-macos26.0" "$pill/macos/apple/main.swift" -o "$apple_bin" ||
      echo "No se pudo compilar atic-apple: la pill sigue con Groq." >&2
  fi

  version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/apps/atic/Cargo.toml" | head -1 || echo 0.0.0)"
  name="Atic Pill"
  id="com.ciat.atic.pill"
  app="$CARGO_TARGET_DIR/$profile/$name.app"
  contents="$app/Contents"

  echo "→ armando $app"
  rm -rf "$app"
  mkdir -p "$contents/MacOS" "$contents/Resources/sidecar"
  cp "$CARGO_TARGET_DIR/$profile/pill-gpui" "$contents/MacOS/atic-pill"
  # Un script no es código firmable: va en Resources, no junto al ejecutable.
  cp "$pill/sidecar/dist/agent.mjs" "$contents/Resources/sidecar/agent.mjs"
  cp "$repo/apps/atic/assets/app/icon.icns" "$contents/Resources/AppIcon.icns"
  [[ -x "$apple_bin" ]] && cp "$apple_bin" "$contents/MacOS/atic-apple"
  # El servidor MCP de Atic, si está compilado (cargo build -p atic-mcp --release).
  # Primero el del target de dev (el que compila `cargo build -p atic-mcp --release` aquí): el
  # instalado puede ser viejo y no traer las herramientas nuevas.
  for mcp in "$CARGO_TARGET_DIR/release/atic-mcp" "$repo/target/release/atic-mcp" "/Applications/Atic.app/Contents/MacOS/atic-mcp"; do
    if [[ -x "$mcp" ]]; then
      cp "$mcp" "$contents/MacOS/atic-mcp"
      break
    fi
  done
  sed -e "s/@NAME@/$name/g" -e "s/@ID@/$id/g" -e "s/@VERSION@/$version/g" \
    "$pill/macos/Info.plist" > "$contents/Info.plist"
  printf 'APPL????' > "$contents/PkgInfo"
  # Atic Code como su propia app (ícono en el Dock, Cmd+Tab): la misma pill, que al
  # ver su identificador abre solo Atic Code. El de desarrollo no es el de la
  # instalada (`com.ciat.atic.code`): con el mismo, tocar un aviso de esta abría
  # la de /Applications.
  code_app="$contents/Helpers/Atic Code.app"
  mkdir -p "$code_app/Contents/MacOS" "$code_app/Contents/Resources/sidecar"
  cp "$contents/MacOS/atic-pill" "$code_app/Contents/MacOS/atic-code"
  cp "$pill/sidecar/dist/agent.mjs" "$code_app/Contents/Resources/sidecar/agent.mjs"
  cp "$repo/apps/atic/assets/app/icon.icns" "$code_app/Contents/Resources/AppIcon.icns"
  [[ -x "$contents/MacOS/atic-mcp" ]] && cp "$contents/MacOS/atic-mcp" "$code_app/Contents/MacOS/atic-mcp"
  # Una app normal (en el Dock), no una utilidad de la barra de menús como la pill.
  sed -e "s/@NAME@/Atic Code/g" -e "s/@ID@/com.ciat.atic.pill.code/g" -e "s/@VERSION@/$version/g" \
    -e "s#<string>atic-pill</string>#<string>atic-code</string>#" \
    -e "/<key>LSUIElement<\/key>/{n;s#<true/>#<false/>#;}" \
    "$pill/macos/Info.plist" > "$code_app/Contents/Info.plist"
  printf 'APPL????' > "$code_app/Contents/PkgInfo"

  identity="${APPLE_SIGNING_IDENTITY:-}"
  if [[ -z "$identity" && -f "$HOME/.tauri/atic-signing-identity" ]]; then
    identity="$(tr -d '\n' < "$HOME/.tauri/atic-signing-identity")"
  fi
  if [[ -n "$identity" && "$identity" != "-" ]] && ! security find-identity -v -p codesigning | grep -qF "$identity"; then
    echo "La identidad '$identity' no está en el Llavero: firmo ad-hoc." >&2
    identity=""
  fi
  identity="${identity:--}"
  echo "→ firmando con «${identity}»"
  for bin in "$contents/MacOS/atic-mcp" "$contents/MacOS/atic-apple"; do
    [[ -f "$bin" ]] && codesign --force --options runtime --sign "$identity" "$bin"
  done
  # Lo de adentro se firma antes que la app que lo contiene.
  [[ -f "$code_app/Contents/MacOS/atic-mcp" ]] && codesign --force --options runtime --sign "$identity" "$code_app/Contents/MacOS/atic-mcp"
  codesign --force --options runtime --entitlements "$pill/macos/entitlements.plist" \
    --sign "$identity" "$code_app"
  codesign --force --options runtime --entitlements "$pill/macos/entitlements.plist" \
    --sign "$identity" "$app"

  if [[ "$install" == 1 ]]; then
    echo "→ copiando a /Applications"
    rm -rf "/Applications/$name.app"
    cp -R "$app" "/Applications/$name.app"
    app="/Applications/$name.app"
  fi

  if [[ "$open_app" == 1 ]]; then
    # Cierra la pill que esté abierta (la de dev, la instalada en Atic.app o la
    # suelta) y abre la nueva. Si queda una viva, la nueva ve el candado de
    # instancia única y se cierra sola.
    # También `Atic Code.app`: si no, seguiría con el ejecutable anterior.
    pattern='\.app/Contents/MacOS/(atic-pill|atic-code|pill-gpui)( |$)|atic-gpui-target/.*/pill-gpui( |$)'
    # `-a`: sin él, pgrep y pkill se saltan sus ancestros, y desde Atic Code
    # (un agente que corre bajo la pill) la pill abierta no se ve.
    pkill -a -f "$pattern" 2>/dev/null || true
    for _ in {1..20}; do
      pgrep -a -f "$pattern" >/dev/null || break
      sleep 0.25
    done
    pkill -a -9 -f "$pattern" 2>/dev/null || true
    sleep 0.25
    if pgrep -a -f "$pattern" >/dev/null; then
      echo "✗ no se pudo cerrar la pill abierta (pid $(pgrep -a -f "$pattern" | tr '\n' ' ')); ciérrala y abre: $app" >&2
      return 1
    fi
    # `open` no hereda el entorno de la terminal: las variables de la pill
    # (PILL_FAKE_NOTCH, PILL_DEV, PILL_DEBUG, PILL_FPS…) se pasan a mano.
    open_args=()
    while IFS='=' read -r var _; do
      open_args+=(--env "$var=${!var}")
    done < <(env | grep -E '^PILL_[A-Z_]+=' || true)
    open ${open_args[@]+"${open_args[@]}"} "$app"
    echo "→ abierta: $app"
  fi
}

if [[ "$watch" == 0 ]]; then
  update_pill
  exit
fi

# Sin fswatch en el sistema: cada segundo busca archivos más nuevos que la
# marca. Lo que cambia el ejecutable: código, manifiestos y lo que entra con
# `include_bytes!`/`include_str!`; fuera, las carpetas de compilación y de Node.
carpetas=("$pill" "$repo/crates")
[[ -d "$repo/../gpui-m3" ]] && carpetas+=("$(cd "$repo/../gpui-m3" && pwd)")
marca="$(mktemp -t pill-watch)"
trap 'rm -f "$marca"' EXIT

cambios() {
  find "${carpetas[@]}" \( -name target -o -name node_modules -o -name dist -o -name .git \) -prune -o \
    -type f \( -name '*.rs' -o -name '*.toml' -o -name '*.svg' -o -name '*.png' -o -name '*.json' -o -name '*.swift' -o -name '*.mjs' \) \
    -newer "$marca" -print 2>/dev/null
}

touch "$marca"
update_pill || true
echo "Vigilando cambios (Ctrl+C para salir)…"
while true; do
  sleep 1
  cambiado="$(cambios | head -1)"
  [[ -z "$cambiado" ]] && continue
  # Junta en una sola compilación los guardados seguidos (varios archivos, el
  # formateo del editor).
  touch "$marca"
  sleep 0.4
  while [[ -n "$(cambios | head -1)" ]]; do
    touch "$marca"
    sleep 0.4
  done
  echo
  echo "[$(date +%H:%M:%S)] Cambió ${cambiado#"$(dirname "$repo")/"}"
  update_pill || true
done
