# Sin reinicio: agentes recién instalados o con sesión recién iniciada

Que en Atic nunca haya que cerrar y reabrir la app para tomar un agente recién
instalado (Claude, OpenCode, Codex, Cursor, Antigravity, Grok) o con la sesión
recién iniciada, ni para el chat ni para la consola. Es lo primero que le pasa a
un usuario nuevo.

Base previa (ver `docs/PATH_DE_AGENTES.md`): `crates/agents/src/exe.rs` tiene
`refresh_path()` (PATH fresco bajo demanda, caché de 5 s `PATH_CACHE_TTL` y, en
macOS, `login_shell_dirs()` con caché de 60 s `LOGIN_SHELL_TTL`), la consola
(`apps/atic/src/kit/console.rs::Console::spawn`) y el lanzamiento ACP
(`apps/atic/src/code/acp.rs`) lo usan, y el onboarding y la pestaña Agentes
re-detectan cada 4–5 s (`code/agent_setup.rs::inspect_all`,
`code/agents_tab.rs::schedule_agents_poll`).

Esta tanda audita de punta a punta y arregla lo que todavía se quedaba con el
estado del arranque.

## Resumen: escenario por escenario

| Escenario | Antes | Ahora |
|---|---|---|
| a. Instalo Claude Code con Atic abierto y abro un chat nuevo con Claude | NO funcionaba sin reabrir (el daemon guardaba `CLAUDE` y el PATH al arrancar) | ARREGLADO: el pedido `start` lleva el PATH y el `claude` frescos y el sidecar los aplica |
| b. Instalo OpenCode/Codex/Cursor/Antigravity/Grok con Atic abierto y abro un chat nuevo | A MEDIAS: el lanzamiento encontraba el CLI (resolve fresco), pero la lista del chat y el selector seguían sin él hasta reabrir o pasar por la pestaña Agentes | ARREGLADO: re-detección en segundo plano al abrir un chat nuevo y al abrir el selector de proveedor |
| c. Inicio sesión en un agente desde otra terminal con Atic abierto | A MEDIAS: las cuotas lo notan solas (cachés con TTL e invalidación por fecha); el selector, solo al re-chequear | ARREGLADO a medias: el selector re-detecta al abrir un chat nuevo y al abrirlo; las cuotas ya se actualizaban solas |
| d. Abro una consola NUEVA después de instalar | FUNCIONABA (`Console::spawn` usa `refresh_path()`) | Sin cambios |
| d2. Consola que YA estaba abierta | Por diseño conserva su entorno (como cualquier terminal); confundía | ARREGLADO: un aviso con botón «Nueva consola», una vez por agente |
| e. `atic-mcp` y la delegación | FUNCIONABA (`mcp_binary()` sin caché; `procSpawn` con PATH fresco) | Sin cambios salvo que `start` de Claude también lleva PATH fresco |
| f. Cachés estáticos | La mayoría ya vencían solos (5 s / 60 s / 12 s) o se invalidaban | ARREGLADO: `invalidate()` explícito en `PathCache`; el detalle de agentes ya se olvidaba con `forget()`; el resto documentado abajo |

## a. Chat nuevo con Claude Code recién instalado

`apps/atic/sidecar/agent.mjs` guarda `CLAUDE` al arrancar (`let CLAUDE =
process.env.ATIC_CLAUDE_PATH`, línea ~50) y `startSession` lo usaba tal cual en
`pathToClaudeCodeExecutable`. El único que lo ponía al día era `setPath`, que la
pill manda al **conectarse** (`sidecar.rs::Link::open`, líneas ~505–508) y antes
de lanzar ACP, pero **no** al abrir una sesión de Claude: con la pill ya
conectada e instalando Claude después, `CLAUDE` quedaba viejo hasta reconectar.

Arreglo (mínimo, en los dos lados):

- La pill manda lo fresco en cada `start` de Claude (`code/mod.rs::ensure_live`):
  `params["path"]` (`exe::refresh_path()`) y `params["claude"]`
  (`sidecar::claude_path()`).
- El sidecar lo aplica al abrir la sesión (`agent.mjs::startSession`) con la
  ayuda pura `freshFrom(params)` (exportada para probarla), que pasa por el
  `setPath` que ya existía. `procSpawn` ya hacía lo suyo con `path`.

Si Claude se instala con Atic abierta, el próximo chat nuevo lo encuentra sin
reiniciar nada (ni la pill ni el daemon: no hace falta `shutdown`).

## b. Chat nuevo con OpenCode/Codex/Cursor/Antigravity/Grok recién instalado

El lanzamiento en sí ya era fresco: `acp.rs::Session::command_line` (línea ~542)
pasa por `exe::launcher` → `exe::resolve` → `exe::search_dirs` (línea ~96), que
relee el registro (Windows) y las carpetas conocidas en **cada** llamada, sin
caché global. Y `launch_daemon` (línea ~550) manda `"path":
exe::refresh_path()` para que el `.cmd` de npm encuentre `node`. Abrir el chat
nuevo encontraba el binario.

Lo que estaba viejo era la **lista**: `CodeView::acp_installed`
(`code/mod.rs`, línea ~793) se llenaba una vez al abrir la ventana
(`CodeView::new`, `crate::agents::on_path` por CLI) y solo volvía a mirarse en
la pestaña Agentes (`load_agent_versions` + `schedule_agents_poll` cada 5 s,
`solo mientras está a la vista), al activar la ventana con la pestaña a la
vista, o en el primer `load_setup`. El selector de proveedor
(`agent_menu.rs::agent_segments`, vía `provider_states` en `mod.rs`) y
`apply_default_provider` leían esa lista en cada `render`, pero sobre datos
viejos: el agente recién instalado no salía hasta reabrir o pasar por Agentes.

Arreglo:

- `CodeView::refresh_provider_presence` (`mod.rs`): re-detecta instalado/no
  instalado en segundo plano (stats al disco, ningún proceso lanzado, nunca en
  `render`) y aplica con `apply_installed`.
- Se llama al abrir un chat nuevo (`new_chat`, `new_loose_chat`, que además
  pasan por `load_setup(false)`) y al abrir el selector de proveedor
  (`menu_act` con `Act::Open(Sub::Model)` en `agent_menu.rs`).
- `apply_installed` centraliza lo que antes estaba repartido: actualiza
  `acp_installed`, `claude_path`, las marcas `cli` de `setup_reports` (sin tocar
  la sesión sabida), sondea lo recién visible (`refresh_agent`, una sesión de
  prueba por agente nuevo, como ya hacía `CodeView::new`), le pasa el PATH
  fresco al daemon (`sidecar.refresh_path()`) y dispara el aviso del punto 3.
  La detección del arranque, `pick_start_agent` y `load_agent_versions` pasan
  por él, así que la primera vez también deja la base completa (incluido
  Claude, que `load_agent_versions` antes no contemplaba para `claude_path`).

## c. Sesión iniciada en otra terminal con Atic abierto

- **Cuotas**: ya lo notaban solas. `quota/mod.rs::fetch_overview` cachea 60 s
  (`CACHE_TTL`) pero con `sources_stamp()`: si cambia lo detectado o la fecha
  de alguna credencial (login, logout, rotar una clave), el snapshot viejo no
  vale. `claude_usage` cachea 12 s (`CACHE_TTL`). `codex_usage::detected` usa el
  directorio de sesiones o el launcher fresco; `opencode_usage::detected` lee
  `auth.json`/DB; `cursor_usage`, `grok_usage` y `antigravity_usage` leen sus
  credenciales en cada chequeo. Ninguno guarda «sesión sí/no» para siempre
  (salvo `LAST_GOOD` de Antigravity, que es solo el último snapshot bueno para
  seguir pintando si la API falla).
- **Selector**: `provider_states` (`mod.rs`) sale de `setup`/`setup_reports`
  (sesión) y de `acp_installed` (instalado). La sesión de Claude/Codex se
  re-chequea con `load_setup` (poll mientras falta algo, al activar la ventana
  si falta algo, «Volver a revisar», y ahora **al abrir un chat nuevo**); la de
  OpenCode sale de archivos y se refresca con cada `inspect`. Con el arreglo del
  punto b, abrir un chat nuevo o el selector re-detecta instalado, y el chat
  nuevo además re-chequea la sesión. Límite conocido: abrir el selector solo
  re-detecta instalado (barato, sin lanzar CLIs); la sesión de Claude/Codex se
  confirma por las vías anteriores, no en cada apertura del menú.

## d. Consolas

- **Nueva**: funcionaba. `Console::spawn` (`kit/console.rs`, líneas ~168–174)
  pone `refresh_path()` en el entorno del PTY: una pestaña nueva encuentra el
  comando recién instalado.
- **Abierta**: conserva su entorno a propósito, como cualquier terminal. Como
  eso confunde («lo instalé y la consola no lo ve»), ahora hay aviso (punto 3).

## e. `atic-mcp` y delegación

- `agents_settings::mcp_binary()` (líneas ~32–56) resuelve junto al exe en cada
  llamada, sin caché: `delegate.rs` lo pide por llamada. Nada que invalidar.
- El PATH de los hijos: `procSpawn` ya recibía el fresco de la pill
  (`acp.rs::launch_daemon`) y el sidecar lo aplica (`setPath` en `procSpawn`).
  Las sesiones de Claude no lo recibían: ahora `start` también lo lleva
  (punto a). El arranque del daemon (`spawn_daemon`, `sidecar.rs`) ya usaba
  `apply_fresh_path`, y cada conexión reenvía `setPath`.

## f. Cachés estáticos: lista completa

Solo los que tocan detección de agentes y cuotas (el resto de la app —fuentes,
emojis, i18n— no influye aquí):

| Caché | Dónde | Antes | Ahora |
|---|---|---|---|
| `PATH_CACHE` (PATH fusionado, TTL 5 s + recálculo en segundo plano) | `crates/agents/src/exe.rs`, líneas ~270–320 | Vencía solo | Igual + `invalidate()` explícito y `invalidate_path_cache()` usándolo (para quien re-detecta sin abrir nada) |
| `LOGIN_SHELL_CACHE` (PATH del login shell en macOS, 60 s) | `exe.rs`, líneas ~441–473 | Vencía solo | Sin cambios: 60 s es el compromiso documentado |
| `NODE_CACHE` (veredicto `node -v` por ruta **y fecha**) | `code/sidecar.rs`, líneas ~146–171 | Reinstalar el mismo path invalida por `mtime` | Sin cambios (ya era correcto) |
| `STATE.info` (detalle por agente: cuenta, cupo, subs, mcp) | `code/agent_details.rs`, líneas ~50–56 | Persiste hasta `forget()` | Sin cambios: `load_agent_versions` ya llama a `forget()` en cada revisión y el detalle recarga al abrirse |
| `CACHE` del overview de cuotas (60 s + `sources_stamp` por credenciales) | `quota/mod.rs`, líneas ~146–248 | Se invalida al cambiar credenciales | Sin cambios |
| `CACHE` de `fetch_account_usage` (12 s) | `quota/claude_usage.rs`, líneas ~95–120 | Vencía solo | Sin cambios: 12 s no esconde un login |
| `LAST_GOOD` (último snapshot bueno) | `quota/antigravity_usage.rs`, líneas ~83–97 | Solo lectura si la API falla | Sin cambios |
| `CACHE` de skills (10 s) | `code/agent_menu.rs::local_skills` | No toca agentes | Sin cambios |
| `TEXTS` internados | `code/agent_menu.rs::interned` | Fuga deliberada de pocos textos | Sin cambios |

## 3. Aviso de consola abierta

Cuando la detección (la de la pestaña Agentes, la del onboarding al terminar un
paso, o la de `refresh_provider_presence`) ve que un agente pasó de no
instalado a instalado mientras hay consolas abiertas (`terminals.count() > 0`),
un toast breve y accionable:

- Un agente: «Instalaste Codex: tus consolas abiertas no lo ven todavía. Abre
  una nueva.» (`pill.code.setup.installedToast`, `{name}`).
- Varios a la vez: «Instalaste 2 agentes: …» (`installedToastMany`, `{n}`).
- Botón «Nueva consola» (`pill.code.setup.newConsole`): abre una consola nueva
  con el PATH fresco reutilizando `terminals.open(None, None, …)` (lo mismo que
  «Nueva consola»); si falla, el error va al toast normal.

Reglas (lógica pura `agent_setup::became_available(prev, now, announced)`):

- `prev == None` (primer arranque, todo «pasa» de desconocido a instalado):
  nunca se avisa.
- Cada agente se avisa una sola vez por instalación (`announced_agents` en
  `CodeView`; lo desinstalado no cuenta).
- Sin consolas abiertas no se avisa (no hay a quién le importe el entorno
  viejo); al abrir la primera consola después no se repite: ya quedó anotado.

## Pruebas

- `crates/agents/src/exe.rs`: un ejecutable falso que «se instala» después de
  la primera búsqueda se ve en la siguiente sin tocar ningún caché global; e
  invalidar el `PathCache` vuelve al sistema. (Lógica con carpetas temporales;
  no tocan PATH, registro ni archivos del usuario.)
- `apps/atic/src/code/agent_setup.rs`: `became_available` — primer arranque sin
  aviso, agente nuevo, ya avisado, desinstalación, orden del catálogo.
- `apps/atic/sidecar/daemon.test.mjs`: `freshFrom` pura (qué saca de un
  `start`, sin inventar nada). Sintaxis verificada con `node --check` (las
  dependencias del sidecar no están instaladas aquí, así que `node --test` no
  corre en esta máquina: queda pendiente en CI).
- Sin pruebas para lo visual (el toast con botón reutiliza `Toast::action`,
  como el «Deshacer» de marcas).

## Archivos tocados

- `apps/atic/sidecar/agent.mjs`: `freshFrom` (nueva, exportada) y su uso en
  `startSession`.
- `apps/atic/sidecar/daemon.test.mjs`: prueba de `freshFrom`.
- `crates/agents/src/exe.rs`: `PathCache::invalidate()` + 2 pruebas.
- `apps/atic/src/code/agent_setup.rs`: `became_available` + prueba.
- `apps/atic/src/code/mod.rs`: campos `seen_agents`/`announced_agents`/
  `toast_console`; `refresh_provider_presence`, `apply_installed`,
  `open_fresh_console`; ganchos en `CodeView::new`, `new_chat`,
  `new_loose_chat`, `ensure_live` (`path`+`claude` en `start`).
- `apps/atic/src/code/setup.rs`: `pick_start_agent` pasa por `apply_installed`.
- `apps/atic/src/code/agents_tab.rs`: `load_agent_versions` pasa por
  `apply_installed` (y detecta `claude_path` en segundo plano).
- `apps/atic/src/code/agent_menu.rs`: al abrir el selector de proveedor
  (`Act::Open(Sub::Model)`) se re-detecta en segundo plano.
- `apps/atic/src/code/view.rs`: el toast muestra «Nueva consola» mientras el
  aviso es el de un agente recién instalado.
- `apps/atic/assets/i18n/pill.es.json`, `pill.en.json`: `installedToast`,
  `installedToastMany`, `newConsole`.
- Este documento (nuevo).

## Qué quedó sin hacer o dudoso

- **No pude compilar ni correr pruebas Rust**: restricción de la tarea (nada de
  `cargo`). Leí el código de punta a punta buscando errores, incluido
  `#[cfg(windows)]`, pero hay que compilar en Windows y macOS. Dudas concretas
  de que compile:
  - `Option::is_none_or` (estable desde Rust 1.82; el repo ya lo usa en
    `exe.rs`, así que debería estar bien).
  - Tipos en `apply_installed`/`became_available` (todo `&'static str` unificado;
    revisar el primer error del compilador si discrepa).
  - `agent_setup::agent_name` es `pub(super)`: visible desde `mod.rs` (mismo
    módulo `code`), igual que `store_setup_report` ya usado desde `setup.rs`.
  - `Toast::action` con dos argumentos seguidos (como el «Deshacer» existente).
- **Windows sin probar aquí**: el caso reportado era Windows. El camino crítico
  (`search_dirs` → registro, `refresh_path`, `Console::spawn`, `procSpawn` con
  `cmd /C`) ya existía y no se tocó; lo nuevo en Windows es `apply_installed`
  (puro Rust multiplataforma) y el `start` con `path`/`claude`. Verificar allá:
  instalar Codex/OpenCode con Atic abierto, abrir chat nuevo (debe salir en el
  selector y chatear) y que el toast salga con consolas abiertas.
- **`claude` sin `path` o viceversa en `freshFrom`**: `setPath` ignora lo que no
  es texto no vacío; si la pill manda solo uno, el otro conserva su valor. Bien.
- **Firmas nuevas**:
  - `agent_setup::became_available(prev: Option<&HashSet<&'a str>>, now: &[&'a str], announced: &HashSet<&'a str>) -> Vec<&'a str>`
  - `agent.mjs::freshFrom(params) -> { path, claude } | null`
  - `CodeView::refresh_provider_presence(cx)`, `apply_installed(acp, claude, cx)`, `open_fresh_console(window, cx)`
  - `exe::PathCache::invalidate(&mut self)` (privado; el público sigue siendo `invalidate_path_cache()`)
  - `setup::pick_start_agent` ahora recibe `claude: Option<PathBuf>`.
- **i18n**: `installedToastMany` usa `{n}` con el número; si se prefiere nombrar
  a cada uno, el toast de un agente ya lleva `{name}`.
