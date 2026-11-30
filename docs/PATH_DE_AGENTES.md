# PATH de agentes: diagnóstico y diseño

Por qué un agente recién instalado no se veía hasta reiniciar Atic, y cómo se
arregló. Todo el código vive en `crates/agents` (`exe.rs`, `user_path.rs`).

## 1. Cómo se armaba el PATH

Tres consumidores, tres fuentes:

| Quién | Fuente del PATH |
|---|---|
| El agente/CLI que lanza Atic (`launcher` + `resolve`, ACP en `code/acp.rs`, comandos en `agent_setup.rs`, `agents_tab.rs`, `sidecar.rs`) | `search_dirs()`: PATH del proceso + fresco del sistema |
| La consola integrada (`kit/console.rs` → `Console::spawn`) | `cached_path_var()`: lo último calculado, con TTL de 5 s y recálculo en segundo plano |
| El agente de Atic Code (`sidecar/agent.mjs`) | `setPath` con `merged_path_var()` que le manda la pill al conectarse y antes de lanzar (`sidecar.rs`) |

El PATH del proceso queda congelado al arrancar Atic. `search_dirs()` lo
compensaba releyendo el sistema en cada llamada:

- **Windows:** `dirs_from_registry()` lee `HKCU\Environment\Path` y
  `HKLM\…\Environment\Path` con `RegGetValueW` + `RRF_RT_REG_SZ` (ya expande
  `%SystemRoot%`…), y se suma `windows_known_dirs()`.
- **macOS:** al PATH del proceso se sumaban `macos_user_dirs()`
  (`~/.local/bin`, `~/.opencode/bin`, `~/.cargo/bin`, `~/.bun/bin`,
  `~/.volta/bin`, `Library/pnpm`, `~/.local/node/bin`, nvm, fnm,
  `/opt/homebrew/bin`, `/usr/local/bin`…), porque una app abierta desde el
  Finder hereda el PATH mínimo del sistema.

## 2. Por qué no se veía lo recién instalado

1. **La consola usaba el caché.** `Console::spawn` ponía en el entorno
   `cached_path_var()`: si el caché se había calculado antes de la
   instalación (o si todavía no había ningún cálculo y devolvía `None`), la
   pestaña nueva heredaba el PATH viejo. El TTL de 5 s ayudaba solo si pasaba
   el tiempo suficiente entre instalar y abrir.
2. **En la terminal del usuario faltaba la carpeta.** El instalador de
   OpenCode deja el ejecutable en `%USERPROFILE%\.opencode\bin`, que no siempre
   entra al PATH de usuario; Atic lo encontraba por sus carpetas conocidas,
   pero `opencode` en una terminal externa seguía sin existir hasta llamar al
   `.exe` a mano.

## 3. Dónde instala cada uno (solo lo que el código ya contempla)

| Agente | Windows | macOS |
|---|---|---|
| Codex | npm global (`%APPDATA%\npm\codex.cmd`) o nativo `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin\codex.exe` | npm global |
| OpenCode | npm global (`@opencode/cli`) o standalone `%USERPROFILE%\.opencode\bin` | standalone `~/.opencode/bin` (gana al shim npm) o npm/Homebrew |
| Cursor (`cursor-agent`) | instalador `cursor.com/install?win32=true` (ruta del CLI no fijada en el código) | `curl https://cursor.com/install` (ruta no fijada) |
| Antigravity (`agy`) | `antigravity.google/cli/install.ps1` (ruta no fijada) | `antigravity.google/cli/install.sh` (ruta no fijada) |
| Grok | `x.ai/cli/install.ps1`, `~/.grok/bin` | `~/.grok/bin` |
| Claude | `claude.ai/install.ps1`, `~/.local/bin/claude.exe` | `claude.ai/install.sh`, `~/.local/bin/claude` |

**Dudas anotadas:** la ruta exacta donde quedan `cursor-agent` y `agy` tras su
instalador nativo no está fijada en el código; si no coinciden con el PATH ni
con las carpetas conocidas, `resolve` no los verá hasta que el instalador los
ponga en el registro. No se inventaron rutas: si aparecen, se agregan a
`windows_known_dirs()` / `macos_user_dirs()`.

## 4. PATH fresco bajo demanda

- `exe::refresh_path() -> Option<OsString>` es la función canónica: relee el
  sistema, actualiza el caché y (solo en Windows) el entorno del proceso, y
  devuelve el valor. `refresh_process_path()` queda como alias para los
  llamadores que ya existían.
- Se llama **al abrir cada consola nueva** (`Console::spawn`) y **al
  re-detectar agentes** (`load_agent_versions`, `inspect`), así que instalar
  con Atic abierta se ve sin reiniciar. Las consolas ya abiertas conservan su
  entorno, como cualquier terminal.
- `invalidate_path_cache()` olvida lo guardado para quien re-detecta sin
  abrir nada.
- **macOS:** además se pregunta `$SHELL -l -c 'echo $PATH'` con 1,2 s de tope
  y caché de 60 s (`login_shell_dirs()`). Si el shell se demora, la consola se
  abre igual con las carpetas conocidas y el valor del shell llega en segundo
  plano para la próxima.

## 5. `opencode` por su nombre en la terminal

- La consola de Atic suma a SU entorno las carpetas conocidas (incluido
  `%USERPROFILE%\.opencode\bin` y `Programs\OpenAI\Codex\bin`, agregadas en
  este cambio), así que `opencode` funciona por su nombre ahí aunque la
  carpeta no esté en el PATH del usuario.
- Para la terminal del usuario, el panel de agentes puede ofrecer
  **«Agregar al PATH»** con `user_path.rs`:
  - `agent_exe_dir(cli)` → la carpeta a agregar; `user_path_has(dir)` → si
    mostrar el botón; `user_path_target_desc()` → dónde se escribe, para la
    confirmación.
  - Windows: agrega a `HKCU\Environment\Path` (**nunca** al de máquina),
    conservando `REG_SZ`/`REG_EXPAND_SZ`, sin duplicar (sin distinguir
    mayúsculas) y rechazando en vez de truncar (tope 32 767); luego avisa con
    `WM_SETTINGCHANGE` para que las terminales nuevas lo vean sin cerrar
    sesión.
  - macOS: agrega `export PATH="<dir>:$PATH" # atic-agent-path` a
    `~/.zprofile` solo con confirmación; la marca permite quitarlo después
    (`unpersist_agent_dir`).
  - Si la plataforma no sabe hacerlo de forma segura, devuelve `Err` y no se
    ofrece el botón (documentado en el código, no a medias en la UI).

## 6. Pruebas

Lógica pura, sin tocar el registro ni archivos reales (el destino se pasa como
parámetro; en pruebas, temporal):

- `exe.rs`: fusión con orden y sin duplicados (los dos criterios de caja),
  no agregar lo que ya está, juntar sin dejar el PATH vacío, partir con `;` y
  `:`, encontrar un ejecutable en carpetas temporales (`.cmd` en Windows,
  pelado en Unix).
- `user_path.rs`: no duplicar al agregar (los dos separadores), tope sin
  truncar, línea de `~/.zprofile` sin duplicados y reversible por carpeta, y
  carpeta desde la ruta resuelta con resolvedor falso.
