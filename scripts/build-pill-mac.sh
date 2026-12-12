#!/usr/bin/env bash
# Arma la Atic de macOS para publicar: la pill GPUI como `Atic.app`
# (com.ciat.atic, el mismo identificador de la app de Tauri), universal
# (Apple Silicon + Intel), con el servidor MCP y el agente de Atic Code, y
# firmada. Es el `build-installer.ps1` de Windows para Mac.
#
# Con el mismo identificador y la misma firma («Atic Dev» de
# ~/.tauri/atic-signing-identity, ver docs/MACOS.md) macOS conserva los
# permisos que ya tenía la Atic de Tauri: el updater de Tauri cambia el
# contenido de /Applications/Atic.app por esta y la vuelve a abrir.
#
# Uso (desde cualquier carpeta):
#   bash scripts/build-pill-mac.sh                 # universal
#   ATIC_MAC_ARCHS=aarch64 bash scripts/build-pill-mac.sh   # solo Apple Silicon (pruebas)
#
# En dos etapas (el release de GitHub Actions compila cada arquitectura en su
# propio runner):
#   ATIC_MAC_ARCHS=x86_64 ATIC_MAC_BINS_OUT=<dir> bash scripts/build-pill-mac.sh
#     solo compila y deja pill-gpui, atic-mcp y atic-apple en <dir>/x86_64/
#   ATIC_MAC_BINS_IN=<dir> bash scripts/build-pill-mac.sh
#     no compila: arma y firma la .app con <dir>/<arquitectura>/
#
# Deja target/pill-mac/Atic.app. Compila en ~/Library/Caches/atic-gpui-target
# (o $CARGO_TARGET_DIR), el mismo de `pill-dev-mac.sh`. Una arquitectura a la
# vez y con -j 4 (PILL_JOBS): con LTO completo, en 8 GB no da para más.

set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pill="$repo/apps/atic"
pill_target="${CARGO_TARGET_DIR:-$HOME/Library/Caches/atic-gpui-target}"
jobs="${PILL_JOBS:-4}"
bins_out="${ATIC_MAC_BINS_OUT:-}"
bins_in="${ATIC_MAC_BINS_IN:-}"

if [[ -z "$bins_in" && ! -d "$repo/../gpui-m3" ]]; then
  echo "Falta ../gpui-m3 (los componentes de Atic Code): git clone https://github.com/chrx3/gpui-m3.git $(cd "$repo/.." && pwd)/gpui-m3" >&2
  exit 1
fi

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/apps/atic/Cargo.toml" | head -1)"
read -r -a archs <<< "${ATIC_MAC_ARCHS:-aarch64 x86_64}"

pills=()
mcps=()
apples=()
for arch in "${archs[@]}"; do
  triple="$arch-apple-darwin"
  if [[ -n "$bins_in" ]]; then
    for bin in pill-gpui atic-mcp atic-apple; do
      [[ -s "$bins_in/$arch/$bin" ]] || { echo "Falta $bins_in/$arch/$bin" >&2; exit 1; }
    done
    pills+=("$bins_in/$arch/pill-gpui")
    mcps+=("$bins_in/$arch/atic-mcp")
    apples+=("$bins_in/$arch/atic-apple")
    continue
  fi
  rustup target add "$triple" > /dev/null
  echo "→ compilando la pill para $triple (release, varios minutos)…"
  CARGO_TARGET_DIR="$pill_target" cargo build --locked --manifest-path "$pill/Cargo.toml" --release --target "$triple" -j "$jobs"
  pills+=("$pill_target/$triple/release/pill-gpui")
  echo "→ compilando atic-mcp para ${triple}…"
  CARGO_TARGET_DIR="$repo/target" cargo build --locked --manifest-path "$repo/Cargo.toml" -p atic-mcp --release --target "$triple" -j "$jobs"
  mcps+=("$repo/target/$triple/release/atic-mcp")
  # La voz de macOS y Apple Intelligence (Swift, macOS 26+). En un macOS más
  # viejo no abre y la pill sigue con Groq.
  echo "→ compilando atic-apple para ${triple}…"
  swift_arch="${arch/aarch64/arm64}"
  swiftc -parse-as-library -O -target "$swift_arch-apple-macos26.0" \
    "$pill/macos/apple/main.swift" -o "$pill_target/atic-apple-$swift_arch"
  apples+=("$pill_target/atic-apple-$swift_arch")
  if [[ -n "$bins_out" ]]; then
    mkdir -p "$bins_out/$arch"
    cp "$pill_target/$triple/release/pill-gpui" "$bins_out/$arch/pill-gpui"
    cp "$repo/target/$triple/release/atic-mcp" "$bins_out/$arch/atic-mcp"
    cp "$pill_target/atic-apple-$swift_arch" "$bins_out/$arch/atic-apple"
  fi
done

if [[ -n "$bins_out" ]]; then
  echo "Binarios en $bins_out"
  exit 0
fi

echo "→ empaquetando el agente de Atic Code…"
# Instala solo si falta: pnpm 10 corta `install` por el script de esbuild
# (ERR_PNPM_IGNORED_BUILDS) aunque ya esté todo.
if [[ ! -d "$pill/sidecar/node_modules" ]]; then
  (cd "$pill/sidecar" && pnpm install --frozen-lockfile > /dev/null)
fi
(cd "$pill/sidecar" && pnpm run build > /dev/null)

out="$repo/target/pill-mac"
app="$out/Atic.app"
contents="$app/Contents"
echo "→ armando $app ($version)"
rm -rf "$app"
mkdir -p "$contents/MacOS" "$contents/Resources/sidecar"
lipo -create -output "$contents/MacOS/atic-pill" "${pills[@]}"
lipo -create -output "$contents/MacOS/atic-mcp" "${mcps[@]}"
lipo -create -output "$contents/MacOS/atic-apple" "${apples[@]}"
# Un script no es código firmable: va en Resources, no junto al ejecutable.
cp "$pill/sidecar/dist/agent.mjs" "$contents/Resources/sidecar/agent.mjs"
cp "$repo/apps/atic/assets/app/icon.icns" "$contents/Resources/AppIcon.icns"
sed -e "s/@NAME@/Atic/g" -e "s/@ID@/com.ciat.atic/g" -e "s/@VERSION@/$version/g" \
  "$pill/macos/Info.plist" > "$contents/Info.plist"
printf 'APPL????' > "$contents/PkgInfo"
# Atic Code como su propia app (ícono en el Dock, Cmd+Tab): el mismo ejecutable,
# que al ver el identificador `com.ciat.atic.code` abre solo Atic Code. La pill lo
# abre desde aquí (`platform::open_code_app`).
code_app="$contents/Helpers/Atic Code.app"
mkdir -p "$code_app/Contents/MacOS" "$code_app/Contents/Resources/sidecar"
cp "$contents/MacOS/atic-pill" "$code_app/Contents/MacOS/atic-code"
cp "$contents/MacOS/atic-mcp" "$code_app/Contents/MacOS/atic-mcp"
cp "$pill/sidecar/dist/agent.mjs" "$code_app/Contents/Resources/sidecar/agent.mjs"
cp "$repo/apps/atic/assets/app/icon.icns" "$code_app/Contents/Resources/AppIcon.icns"
# Una app normal (en el Dock), no una utilidad de la barra de menús como la pill.
sed -e "s/@NAME@/Atic Code/g" -e "s/@ID@/com.ciat.atic.code/g" -e "s/@VERSION@/$version/g" \
  -e "s#<string>atic-pill</string>#<string>atic-code</string>#" \
  -e "/<key>LSUIElement<\/key>/{n;s#<true/>#<false/>#;}" \
  "$pill/macos/Info.plist" > "$code_app/Contents/Info.plist"
printf 'APPL????' > "$code_app/Contents/PkgInfo"

identity="${APPLE_SIGNING_IDENTITY:-}"
if [[ -z "$identity" && -f "$HOME/.tauri/atic-signing-identity" ]]; then
  identity="$(tr -d '\n' < "$HOME/.tauri/atic-signing-identity")"
fi
if [[ -z "$identity" || "$identity" == "-" ]]; then
  echo "Sin identidad de firma: firmo ad-hoc. Los que vienen de la Atic de Tauri tendrán que volver a dar los permisos." >&2
  identity="-"
elif ! security find-identity -v -p codesigning | grep -qF "$identity"; then
  echo "La identidad '$identity' no está en el Llavero (ver docs/MACOS.md)." >&2
  exit 1
fi
echo "→ firmando con «${identity}»"
codesign --force --options runtime --timestamp=none --sign "$identity" "$contents/MacOS/atic-mcp"
codesign --force --options runtime --timestamp=none --sign "$identity" "$contents/MacOS/atic-apple"
# Lo de adentro se firma antes que la app que lo contiene.
codesign --force --options runtime --timestamp=none --sign "$identity" "$code_app/Contents/MacOS/atic-mcp"
codesign --force --options runtime --timestamp=none --entitlements "$pill/macos/entitlements.plist" \
  --sign "$identity" "$code_app"
codesign --force --options runtime --timestamp=none --entitlements "$pill/macos/entitlements.plist" \
  --sign "$identity" "$app"
codesign --verify --deep --strict "$app"
lipo -info "$contents/MacOS/atic-pill"
echo "Lista: $app"
