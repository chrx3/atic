# Plan: un worktree y una rama por subagente, con fusión en una rama de integración

Cómo hacer que cada subagente de Atic Code trabaje aislado en su propio worktree y rama, sin pisar a los demás, y que al terminar todo se fusione en una rama de integración para probar el conjunto. Diseño de conexión entre delegación, MCP y UI. El módulo de bajo nivel `apps/atic/src/code/worktrees.rs` (crear/listar/eliminar worktrees, fusionar ramas) lo escribe otro subagente en paralelo; acá se da por hecho que existirá con `create(repo, base_ref, name)`, `list(repo)`, `status(path)`, `merge_all(repo, integration_branch, branches)`, `abort`, `remove(path, force)` y `prune_stale(repo)`.

## 1. Estado actual (verificado en el código)

Todo lo que sigue lo leí en el repo; si algo no se pudo verificar se marca con *(no verificado)*.

- **Entrada MCP:** `crates/atic-mcp/src/tools.rs:414-455` (`Delegar`: `backend/kind/cwd/text/mode/role/permission_mode/model/effort/label`) y su handler `atic_delegate` en `tools.rs:683-742`. El `cwd` se documenta como «dentro del proyecto o worktree del mismo repositorio» (`tools.rs:421-426`). El protocolo HTTP viaja en `crates/atic-mcp/src/payload.rs:142-175` (`DelegateRequest`) y `102-125` (`SpawnRequest`).
- **Quién pide:** el hub (`apps/atic/src/code/hub.rs:83-90` `Caller::Session/External`, `133-141` `session_token`, `516-532` `route`, `535-545` `answer_limit/wait_seconds`). Sin token de conversación se pide como fuera y no hay despertar.
- **Creación del hijo:** `apps/atic/src/code/delegate.rs:1384-1682` (`create_child`). Va en el espacio y la carpeta del padre (`delegate.rs:1394-1401`: `workspace`, `cwd = chat.cwd`, `roots = [chat.cwd] + carpetas del espacio`). El `cwd` pedido solo vale si existe (`1517-1520`) y si pasa `cwd_allowed` (`1521-1538`); si no, error `bad_request` con la lista de carpetas permitidas. Hoy **no se crea ningún worktree ni rama**: el hijo comparte el checkout del padre y varios hijos editan los mismos archivos a la vez.
- **Qué es «mismo repositorio»:** `delegate.rs:599-601` (`cwd_within`) y `603-635` (`git_common_dir` + `cwd_allowed`): se resuelve el `.git` real y se compara el `commondir`, así un worktree existente ya pasa como carpeta válida sin cambiar nada. Punto ideal para enganchar la creación automática (ver §2).
- **Límites:** profundidad 2 (`delegate.rs:57` `MAX_DEPTH`, chequeo en `1416-1418`) y tope de hijos trabajando por padre (`1419-1428`: `working >= configs.subagent_limit() || waiting > 0`). El tope por defecto es 6 (`config.rs:542` `DEFAULT_SUBAGENT_LIMIT`), máximo elegible 20 (`config.rs:544`), paso de subida 2 (`config.rs:546`), getter en `config.rs:606-611`. Cola de espera hasta 30 (`delegate.rs:61` `MAX_QUEUED`, arranque en `1686-1708` `start_queued`). Con 17 hijos y tope 6, 11 quedan en `queued` hasta que se liberen cupos: el diseño tiene que contar con fusión parcial y con que no todos trabajan a la vez.
- **Datos del hijo:** `delegate.rs:245-272` (`Delegation`: `parent/parent_session/root/depth/role/backend/permission_mode/external/started/wake/waiters/last`), persistencia mínima en `282-319` (`to_tag`/`from_tag`, sin worktree ni rama: habrá que extenderla), reenganche tras reinicio en `182-205` (`relink_children`) y `211-221` (`subagent_sessions`).
- **Ciclo de vida:** el turno arranca en `1729-1747` (`start_child_turn`, pone `wake`, `started`, `last = None`), termina en `2083-2117` (`delegate_finished`: guarda `last`, vacía `waiters`, despierta al padre con `wake_parent` en `2135-2144`, libera cupo con `start_queued`), se pierde a mitad en `2120-2125` (`delegate_lost`), se cierra en `1998-2019` (`hub_close`: `drop_queued` + `retire` + `start_queued`, sin borrar nada del disco). `retire` solo apaga el proceso (`code/mod.rs:3297-3305`). Detener al padre detiene a los hijos que trabajan (`delegate.rs:2191-2204` `interrupt_children`).
- **Propiedad:** `delegate.rs:917-938` (`owns`/`sees`): cada conversación maneja y ve lo suyo y lo de sus hijos/nietos. Las herramientas nuevas tienen que reusar esto.
- **Arranque del agente:** `apps/atic/sidecar/agent.mjs:262-265` (`startSession({key, cwd}`, `createCwd` lo crea) y `293-294` (`options.cwd`). El `cwd` del hijo es literalmente el `cwd` del proceso del agente. Cambiar el `cwd` al worktree basta para aislarlo; no hay que tocar el sidecar salvo para variables de entorno (§7).
- **Git actual:** `code/git.rs:141-155` (`status`), `124-132` (`run`), `228-230` (`branch_of`), `216-226` (`changes_in`); acciones en `code/git_actions.rs:62-81` (`spawn_git`), `221-249` (`do_commit`), `252-283` (`do_push/pull`). Todo corre `git -C <root>` en segundo plano. No hay nada de worktrees ni merges hoy.
- **UI actual:** tarjeta de llamada en `code/subagents.rs:182-300` (`delegate_card`: logo, agente, título, `state_badge` en `97-131`, error y botón de subir tope en `250-279`), resultado en `305-333` (`subagent_note`), barra del hijo en `337-369`, aviso en vez de caja en `373-400`, mapa de agentes en `433-529` (fila con agente, rol, modelo/esfuerzo y tiempo). `ChildState` en `delegate.rs:782-798` (`Starting/Working/Permission/Done/Failed/Stopped/Queued/Idle/Gone`).
- **Rutas de datos:** `crates/core/src/paths.rs:11-91` (`AppDirs`: `data_dir`, `hub_path`). No hay carpeta de worktrees todavía (decisión en §2).
- **Guía del modelo:** `delegate.rs:38-52` (`DELEGATION_GUIDE`) y `414-420` (`role_prefix`). Hay que agregar el párrafo de aislamiento (§3).
- **`worktrees.rs` no existe todavía en este árbol** (lo escribe el otro subagente en paralelo; no se pudo verificar su firma más allá del encargo).

## 2. Ciclo de vida de un worktree por subagente

### Dónde se crea: en `create_child`, antes de `Chat::new`

El único punto de creación es `delegate.rs:1561-1681` (construcción del `Chat` hijo). Propuesta:

1. Resolver `cwd` efectivo como hoy (`1517-1538`).
2. Si toca aislamiento (ver abajo), llamar a `worktrees::create(repo, base_ref, name)` y usar la ruta devuelta como `cwd` del hijo. Guardar en `Delegation` (struct extendida): `worktree: Option<PathBuf>`, `branch: Option<String>`, `base_ref: Option<String>`, `integration: Option<String>` (la rama de integración del padre), `owns: Vec<String>` (declaración del encargo, §3) y `keep: bool` (conservar al cerrar).
3. Si falla la creación, fallar el `delegate` con `bad_request`/nuevo código `worktree_failed` y el motivo (disco, git ausente, no es repo): mejor un error claro que un hijo a medio aislar. Nunca caer en silencio al checkout compartido, salvo rol de solo lectura (§3) o `isolation: "shared"` explícito.

`cwd_allowed` (`632-635`) ya acepta worktrees del mismo repo, así que un `cwd` manual a un worktree existente sigue funcionando sin cambios.

### Parámetro nuevo: `isolation: "worktree" | "shared"`

En `DelegateRequest` (`payload.rs:142-175`), `Delegar` (`tools.rs:414-455`) y `DelegateBody` (el parseado en `delegate.rs`, junto a `hub_delegate` en `1844-1876`):

- `isolation?: "worktree" | "shared"`. Opcional, por defecto según rol:
  - `implementation` (y `general`, `test`, `design` cuando vayan a editar): **`worktree`**.
  - `research` y `review` sin intención de editar: **`shared` de solo lectura** (como hoy, sin crear nada; el techo de permisos ya los deja en lectura si el padre está en plan: `capped_mode`/`capped_acp_mode` en `delegate.rs:433-555`).
- Regla explícita: si el modelo pide `isolation: "worktree"` con rol `research/review`, se respeta igual (puede querer dejar notas o un borrador). Si pide `shared` con rol `implementation`, se acepta pero se avisa en la `note` del `Outcome` («compartes checkout con tu padre: coordinen archivos») porque pisa archivos.
- Compatibilidad: hubs/MCP viejos no mandan el campo → vale el defecto por rol. No rompe el contrato (`payload.rs` usa `skip_serializing_if`/`default` en todo).

### Dónde viven los worktrees: recomendado fuera del repo, bajo datos de Atic

Dos candidatas:

- **(A) `<datos de Atic>/worktrees/<repo-slug>/<session>/<hijo>/`** — recomendado.
- **(B) `../<repo>-wt/<session>-<hijo>/`** al lado del checkout.

Recomendación **(A)**, por:

1. No ensucia el árbol del usuario ni aparece en su `git status`/IDE; se limpia con `prune_stale` sin tocar su proyecto.
2. Un solo lugar para vigilar disco y para el registro persistente.
3. (B) rompe el `../gpui-m3` por ruta relativa (`apps/atic/Cargo.toml:98` `gpui-m3 = { path = "../../../gpui-m3" }`): cualquier worktree fuera de `dev/` deja de compilar la pill (ver §7). Con (A) pasa lo mismo, pero como es la ubicación oficial se resuelve una vez con enlace/symlink o variable (ver §7) en vez de depender de dónde clonó cada usuario.

`repo-slug`: hash corto del `commondir` (`git_common_dir`, `delegate.rs:608-628`) o `real_path(root)`; `session`: clave del padre (rotada por reinicio: usar también `root` de `Delegation` para agrupar).

### Nombres de rama: `atic/<padre>/<hijo>-<slug>`

- Formato: `atic/<parent-key>/<child-key>-<slug-4>` (ej. `atic/c12/c34-revisar-pagos`). Corto, único por hijo, agrupable por padre con `git branch --list 'atic/<padre>/*'`.
- Rama base: la rama del padre en el momento de delegar (`branch_of(chat.cwd)` o `HEAD` del repo; si el padre está en `detached HEAD`, usar el SHA). Si el padre tiene cambios sin commitear: **no se los lleva el hijo** (el worktree parte del commit, no del árbol sucio). Se avisa en la tarjeta («el padre tenía cambios sin commitear: el hijo parte de `<sha>`») y en la `note` del `Outcome`. Alternativa descartada: `git stash` automático del padre — peligroso y sorpresivo.
- El hijo trabaja directamente sobre su rama (checkout del worktree ya en ella). No necesita `git checkout -b` manual.

### Si la carpeta no es un repo git: fallback claro

- `status()` de `git.rs:141-155` ya devuelve `is_repo: false`. Si `isolation == "worktree"` y no hay repo: fallar con `not_a_repo` («esta conversación no está en un git: usa `isolation: shared` o abre un proyecto con git») salvo que el padre pida `shared` explícito. No inventar un repo (`git init`) por cuenta propia.
- Submódulos: `worktrees::create` debe crearse con `--no-checkout` + lectura de `.gitmodules` *(detalle del otro módulo; acá solo se exige)*: si el repo tiene submódulos, el worktree los deja sin inicializar y se avisa en la tarjeta («submódulos sin inicializar»); el hijo puede pedir `git submodule update --init` y eso pasa por sus permisos normales. No bloquear por esto.

### Cuándo y cómo se elimina

- **Cuándo:** en `hub_close` (`1998-2019`) y en el cierre automático por inactividad (~60 s, ver doc de delegación §«Cómo funciona»), **solo si** la rama ya se fusionó en la integración o el usuario eligió descartar (ver §4). Si hay cambios sin fusionar, el worktree **se conserva** y la tarjeta del hijo cerrado dice «aislado · sin fusionar · Abrir carpeta».
- **Cómo:** `worktrees::remove(path, force=false)`; `force=true` solo con confirmación del usuario (diálogo como `GitConfirm` en `git_actions.rs:18-25`) o `atic_discard` explícito (§5). Tras borrar, `prune_stale(repo)` en arranque y en `close_idle` (`mod.rs:3308-3319`) para huérfanos (padre cerrado, pill reiniciada).
- **Opción de conservar:** `keep: true` en el `DelegateRequest` o botón «Conservar worktree» en la tarjeta (ver §6). Sirve para depurar o para seguir a mano.

### Persistencia ante reinicio de la pill

Extender `DelegationTag` (`delegate.rs:323-343`) con `worktree/branch/base_ref/integration/owns/keep`. Hoy `to_tag`/`from_tag` (`282-319`) guardan solo lo mínimo y `relink_children` (`182-205`) reata padres; sin esto, tras reiniciar la pill los worktrees quedan huérfanos y la UI no sabe qué rama mostrar. El registro en disco (el `tag` del daemon) es la fuente de verdad hasta que `worktrees::list` confirme.

## 3. Prevención de choques

El aislamiento por worktree elimina el pisado de archivos, pero dos hijos pueden tocar las mismas rutas lógicas y el merge dolerá después. Prevención en dos capas:

### Declaración `owns` en el encargo

- Nuevo campo opcional en `Delegar`/`DelegateRequest`: `owns?: string[]` (rutas relativas al repo, ej. `["apps/atic/src/code/git*.rs"]`). El padre (modelo) la escribe; la guía se lo pide (abajo).
- Al crear cada hijo, `create_child` compara su `owns` con la de sus hermanos vivos (`children_of`, `delegate.rs:2214-2216`). Si hay intersección: **no se bloquea**, pero el `Outcome` trae `note: "aviso: c7 también declara apps/…/x.rs; coordinen o fusionen con cuidado"` y la tarjeta muestra «solapa con c7». Bloquear sería peor (falsos positivos por globs, el modelo reintentaría en bucle).
- Sin `owns`: sin aviso. No se infiere del texto del encargo *(no verificado: no hay parser de rutas del encargo; no hacerlo)*.

### Qué se le dice al hijo (extensión de `DELEGATION_GUIDE`)

Agregar a `delegate.rs:38-52` un párrafo así (tuteo, corto, para el modelo):

> Si tu encargo dice «trabajas aislado en tu worktree/rama», respétalo: solo edita dentro de tu carpeta, no cambies de rama ni toques `main`/`dev` ni ramas `atic/…` ajenas. Al terminar, deja tu trabajo commiteado en tu rama con un mensaje claro («`<tarea>: <qué cambiaste>`») y sin pushear: la fusión la hace tu padre. Tu última respuesta resume qué archivos tocaste y en qué rama quedaron.

Y al `role_prefix` (`414-420`) anteponer, cuando hay aislamiento, una línea con datos concretos: `Trabajas aislado en <worktree> (rama <branch>, base <sha>). Commitea al terminar; no hagas push.` El hijo no necesita saber de sus hermanos.

El commit al terminar lo hace el propio hijo como parte del encargo (tiene sus permisos normales, con techo del padre). *No verificado: si el agente hijo ignora la instrucción y deja cambios sin commitear, `worktrees::status` los detecta y la fusión los trata como «sucio» (ver §4); no se fuerza commit automático desde la pill porque correría con identidad del usuario sin su mensaje.*

## 4. Fusión automática en una rama de integración

### Cuándo se dispara

Dos modos, ambos por orden explícita (nunca fusionar solo porque «terminaron todos» sin que nadie lo pida; una fusión sorpresa en una rama compartida es difícil de deshacer para el usuario):

1. **Automática al completar el grupo:** si el padre delegó con `integrate: "auto"` (nuevo campo opcional en `Delegar`), cuando el último hijo vivo termina (`delegate_finished` + `children_of` sin `busy` ni `queued`), la pill crea/actualiza la integración y avisa al padre con un `<atic-subagent>` de estado `integrated`/`conflict`. Recomendado solo para grupos que no tocan código crítico.
2. **Manual:** botón «Fusionar todo» en la tarjeta del padre / comando `atic_integrate` (§5). Es el defecto. El padre humano o el modelo lo piden cuando quieren.

En ambos casos la fusión corre en segundo plano (como `spawn_git`, `git_actions.rs:62-81`) y no bloquea el turno del padre.

### Dónde y cómo: worktree de integración aparte, merge secuencial `--no-ff`

- Se crea (una vez por padre) un worktree de integración en `<datos>/worktrees/<repo>/integration-<padre>/` sobre la rama `atic/integration/<padre>` (creada desde la misma `base_ref` del grupo; si ya existe, se reusa y se avanza solo con merges).
- Estrategia: `merge_all(repo, integration_branch, branches)` fusiona en **orden de finalización**, un `git merge --no-ff <rama-hijo>` por vez, para que el historial muestre qué aportó cada hijo. Orden por dependencia declarada *(no verificado: hoy no hay campo de dependencias entre hijos; si se quiere, añadir `after?: string[]` en un segundo paso, no en la fase 1)*.
- Por qué `--no-ff`: con fast-forward se pierde qué vino de cada hijo y el «revert de un hijo» se vuelve quirúrgico-imposible. El costo (un commit de merge por hijo) vale la pena.
- El checkout del usuario **no se toca nunca**: ni el padre ni el usuario cambian de rama. Probar el conjunto = abrir la carpeta del worktree de integración o cambiar el padre a esa rama a mano.

### Ante conflictos: abortar esa fusión, rama intacta, reporte accionable

- `merge_all` fusiona rama por rama; si una conflicta: `abort` de **esa** fusión (`git merge --abort`), la rama del hijo queda intacta, la integración conserva lo fusionado hasta ahí, y el resultado marca `conflict` con la lista de archivos (`git diff --name-only --diff-filter=U`, mismo estilo que `FileChange::is_conflict` en `git.rs:43-50`).
- La tarjeta del hijo pasa a «en conflicto» y el padre recibe el reporte. Opciones (las tres desde la UI o MCP):
  1. **Reintentar tras rebasar el hijo sobre la integración:** se le manda al hijo (o a uno nuevo) «actualiza tu rama desde `atic/integration/<padre>` y resuelve; vuelve a commitear». Requiere que el hijo siga vivo o retomable (`atic_prompt` lo levanta solo, ver doc de delegación).
  2. **Delegar la resolución a un «resolvedor»:** un `atic_delegate` nuevo con rol `implementation`, con el contexto de ambos lados (ramas y archivos en conflicto) y `owns` = los archivos en conflicto. Su rama se fusiona después.
  3. **Descartar al hijo:** `atic_discard` (§5): su rama no entra en la integración; el worktree se conserva o borra según `keep`.
- Nunca resolver conflictos automáticamente por estrategia (`-X ours/theirs`): silencioso y peligroso.

### Resultado

- Rama `atic/integration/<padre>` lista para probar (abrir carpeta, correr tests, abrir PR). Botón «Crear PR» *(solo si ya existe flujo de PR en la app; si no, queda como fase posterior — no verificado si hay apertura de PR hoy)*.
- El padre recibe un mensaje con: ramas fusionadas, commits resultantes, ramas en conflicto con sus archivos, y ruta del worktree de integración.

## 5. Superficie para el agente padre (MCP)

Todo en `crates/atic-mcp` (`tools.rs` + `payload.rs`), con `owns`/`sees` como las demás (solo lo que delegó cada uno, `delegate.rs:917-938`).

### Cambios en `atic_delegate` (y `atic_spawn`)

| Campo nuevo | Tipo | Qué hace |
|---|---|---|
| `isolation` | `"worktree" \| "shared"` | §2. Defecto por rol. |
| `owns` | `string[]` | Rutas que declara poseer (§3). |
| `keep` | `boolean` | Conservar worktree al cerrar. |
| `integrate` | `"auto" \| "manual"` | `manual` por defecto (§4). |

Textos de ayuda (cortos, para el modelo): en `cwd` ya existe; añadir a `isolation`: «`worktree` (por defecto al implementar) le da al hijo su carpeta y rama propias; `shared` comparte tu checkout (solo para leer o revisar)».

### Herramientas nuevas

- **`atic_worktrees`** — lista mis worktrees (hijos míos): `{ session, backend, role, branch, cwd, base_ref, ahead_behind, files_changed: [{path, added, removed}], status: "aislado\|sucio\|fusionado\|en conflicto", integrated: boolean }`. Lee `Delegation` extendida + `worktrees::status/list` + `git.rs:status/changes_in`. Respeta `sees`.
- **`atic_integrate`** — `{ sessions?: string[] (vacío = todos los terminados), strategy?: "sequence" (reservado), message?: string }` → `{ integration_branch, merged: [session], conflicts: [{session, files}], worktree }`. Dispara `merge_all` en segundo plano; contesta `running` y despierta con el resultado (mismo patrón que `delegate` async).
- **`atic_integration_status`** — `{ parent?: string (yo por defecto) }` → `{ integration_branch, worktree, merged, pending, conflicts, ahead_behind }`. Barato y sin efectos.
- **`atic_discard`** — `{ sessions: string[], delete_branch?: boolean (defecto false), remove_worktree?: boolean (defecto false salvo keep=false) }`. Saca hijos de la integración pendiente; con confirmación del usuario si borra rama o worktree con cambios (mismo diálogo que `GitConfirm`).

Todas con `deny_unknown_fields` y esquemas portátiles (`esquema.rs:19-118`): solo objetos/arrays/string/boolean, sin `$ref`, para que Gemini/Antigravity no rechacen el listado.

## 6. Superficie para el usuario (UI)

Todo reuse de `subagents.rs`; sin pantallas nuevas, sin píxeles diseñados acá (medidas y estados en términos generales).

- **Tarjeta del hijo (`delegate_card`, `subagents.rs:182-300`):** añadir una segunda línea de contexto git bajo el título: `rama · carpeta corta · +a/−r` (de `git.rs:status`/`changes_in`), y el estado extendido: `aislado` (trabajando en su worktree), `sucio` (terminó sin commitear), `fusionado`, `en conflicto` (con archivos). Nuevos `ChildState` o sub-estado en `Delegation.last`: preferible sub-estado (`isolation_status`) para no romper `child_state` (`delegate.rs:802-815`) ni `state_badge` (`subagents.rs:97-131`).
- **Botones en la tarjeta / barra del padre:** «Abrir carpeta» (abre el worktree en el explorador/IDE), «Ver cambios» (panel de cambios apuntando al worktree), «Fusionar todo» (solo en el padre cuando hay ≥1 hijo terminado sin fusionar), «Descartar», «Conservar worktree» (toggle de `keep`). Reusar `action()` (`subagents.rs:31-54`) y el diálogo de confirmación (`git_actions.rs:18-25`) para borrados.
- **Dónde:** en la tarjeta plegable existente (cabecera + `body` al abrir, como el encargo recortado a `BRIEF_CHARS` en `59-65`) y una fila de integración en el mapa de agentes (`subagent_map`, `433-529`) cuando hay rama de integración: `atic/integration/<padre> · N fusionados · M en conflicto`.
- **Estados vacíos/errores:** sin worktree (rol compartido) no se muestra línea git; si `git` no está o el repo falla, el mismo tratamiento que `Repo.error` (`git.rs:89-93`): «no se pudo leer» en vez de «limpio». Si el disco se llena al crear, el error del `delegate` lo dice y la tarjeta muestra el error como hoy (`subagents.rs:262-279`).

## 7. Entorno por worktree (importante en este repo)

- **`CARGO_TARGET_DIR`:** no compartir el `target/` del checkout principal entre 17 worktrees a la vez. Un `target` compartido con bloqueos (`cargo` bloquea el `target`) serializa los builds y, peor, este repo avisa que **compilar la pill toma 4–10 min y mucha RAM y que no se compila en paralelo** (`AGENTS.md` §«Prioridad: probar cambios pronto»). Recomendación: cada worktree con su `CARGO_TARGET_DIR` propio bajo `<datos>/targets/<repo>/<hijo>/` (gasta disco pero evita bloqueos y mezclas), y documentar que **probar compilando desde worktrees paralelos está desaconsejado**: los hijos hacen `cargo test -p <crate>` o `cargo check` de su área, y la compilación completa de la pill se hace una vez desde la integración. El sidecar debe pasarle el `CARGO_TARGET_DIR` al hijo por entorno (extensión de `mcp_env`, `delegate.rs:851-857`, y `options.env` en `agent.mjs`).
- **`node_modules`, `.env`, puertos:** cada worktree necesita su install (`pnpm install` o enlace) y su `.env` (copiar el del repo base sin secretos: ver §8; los secretos no viajan al worktree). Puertos del hub/sidecar ya son por proceso (`hub.rs:301-349` puerto libre + `hub.json`), sin choque esperado *(no verificado a fondo con 17 agentes MCP a la vez; vigilar descriptores y puertos efímeros)*.
- **`../gpui-m3` hermano:** `apps/atic/Cargo.toml:98` lo trae por ruta relativa (`../../../gpui-m3`). Un worktree fuera de `dev/` lo rompe. Opciones: (a) el worktree vive bajo `<datos>` y `worktrees::create` deja un enlace `../gpui-m3`→ real junto a él (frágil); (b) variable `GPUI_M3_PATH`/parche de `Cargo.toml` por worktree (ensucia el diff); (c) documentar que los hijos no compilan la pill, solo crates sin UI o dejan el código listo y la integración compila una vez (recomendado para fase 1). Decisión propuesta: **(c) ahora, (a) como mejora** si se quiere compilar por hijo. *Hecho después como `siblings` en `.atic/worktree.json` (un enlace por hijo): ver «Repos vecinos» en `DELEGACION_SUBAGENTES.md`.*
- **Scripts de setup por proyecto:** campo opcional en la config del espacio (ej. `worktree_setup: ["pnpm install", "cp .env.ejemplo .env"]`) que la pill corre al crear el worktree, con salida visible en la tarjeta y timeout. Sin script, el worktree sale del `git checkout` pelado. *(No verificado: dónde vive hoy la config por espacio — `Configs`/`by_workspace` en `config.rs:530-539`; el campo nuevo iría ahí.)*

## 8. Seguridad y permisos

- **Aislamiento real:** un hijo con `isolation: "worktree"` no puede escribir fuera de su worktree. Hoy `cwd_allowed` (`delegate.rs:632-635`) ya limita a carpetas del proyecto o worktrees del mismo repo; extender la validación a «el hijo aislado solo opera dentro de su `worktree`» (sus herramientas de archivo/shell ya corren con su `cwd`; *no verificado: si algún agente acepta rutas absolutas fuera de su `cwd`, hace falta el chequeo en el daemon/sidecar, no solo en `create_child`*).
- **Secretos en ramas:** el worktree hereda el `.git` pero no los archivos ignorados (`.env`, certificados): no copiar secretos al crear; el setup los pide o los referencia. Las ramas `atic/…` nunca se pushean automáticamente (`do_push` es manual en `git_actions.rs:252-266`); el push solo lo pide el usuario y con aviso de que la rama contiene trabajo de agentes.
- **Permisos subordinados:** todo lo de hoy sigue valiendo (`capped_mode`/`capped_acp_mode` `433-555`, `parent_may_allow` `565-571`, `external_ceiling` `454-459`, techo `child_ceiling` `1370-1376`, bajada de modos `cap_children` `1805-1824`). El worktree no amplía permisos: solo cambia dónde escriben.
- **`hub.json` y tokens:** sin cambios (`hub.rs:190-221`, `128-184`). Un hijo no hereda el token de su padre fuera de su `ATIC_HUB_TOKEN`.

## 9. Casos límite

1. **17 hijos con tope 6 (defecto) / 20 (máximo):** 11+ quedan en `queued` (`MAX_QUEUED 30` en `delegate.rs:61` lo soporta; `start_queued` en `1686-1708` los arranca por orden). La integración manual espera a que terminen; la automática solo integra a los terminados y avisa de los pendientes. Si el usuario quiere 17 a la vez, sube el tope desde la tarjeta (`subagents.rs:253-260`) — con el aviso de RAM/disco de §7. Límite duro 20 (`MAX_SUBAGENT_LIMIT`): 17 cabe.
2. **Hijo que muere a mitad:** `delegate_lost` (`2120-2125`) marca `failed`; su rama/worktree se conservan (puede tener commits parciales) y la tarjeta dice «falló · rama conservada». Se puede retomar con `atic_prompt` o descartar.
3. **Padre que se cierra:** los hijos siguen abiertos hoy (son `Chat` independientes); con worktrees, quedan huérfanos pero no se borran: `prune_stale` + registro los reclama al reabrir (ver §2 persistencia). Cerrar al padre no borra ramas.
4. **Reinicio de la pill con worktrees vivos:** el `tag` extendido (§2) + `relink_children`/`adopt_session_token` (delegación §«Si la pill se reinicia») los reata; los que no reatan se listan en `atic_worktrees` como huérfanos con botón de reclamar/descartar.
5. **Disco lleno:** `create` falla antes de abrir el hijo (error claro, sin hijo a medias). Avisar el tamaño estimado (un worktree git es barato; el `target/` por hijo no: ver §7).
6. **Ramas con el mismo nombre:** el nombre incluye claves únicas (`c12/c34`), colisión casi imposible; si la rama ya existe (reintento), se sufija `-2` y se avisa. Nunca se reutiliza una rama ajena.
7. **Git no instalado / repo roto:** `git.rs:120-132` (`run`) ya distingue «no se pudo leer» de «limpio». Sin git, `worktree` falla con mensaje («instala git o usa `shared`»); con repo roto, igual.
8. **Repos enormes:** el worktree en sí es barato (`git worktree add` no duplica objetos), pero el build por worktree no lo es (§7). Por eso la fase 1 no compila por hijo.

## 10. Pruebas

### Con repos git temporales (automatizables, las del módulo git)

En `worktrees.rs` (el otro subagente): crear worktree desde `HEAD` y desde SHA, `list`/`status` con archivos nuevos/modificados/borrados/renombres, `merge_all` sin conflictos (verificar `--no-ff` y orden), con conflictos (verificar `abort`, rama intacta, lista de archivos en `U`), `remove(force=false)` que se niega con cambios sin fusionar, `remove(force=true)`, `prune_stale` con worktrees huérfanos, rama base con padre sucio (el hijo no ve el sucio), submódulos sin inicializar (aviso, no bloqueo), repo que no es repo (error claro), `git` ausente (error claro). En `delegate.rs` (esta fase): tests puros de `owns`-solapado, nombre de rama (unicidad, saneado), defecto de `isolation` por rol, y `DelegationTag` con los campos nuevos (round-trip).

### Solo a mano (UI y sistema)

Tarjetas con rama/carpeta/± líneas en claro y oscuro, botones «Abrir carpeta / Ver cambios / Fusionar todo / Descartar / Conservar», estado «en conflicto» con archivos, integración que no toca el checkout del usuario, 17 hijos con tope 6 y con tope 20 (observar RAM/disco/puertos), reinicio de la pill con worktrees vivos, hijo muerto a mitad, padre cerrado, `../gpui-m3` roto desde worktree (confirmar el aviso), setup por proyecto, y el flujo «probar en integración → abrir PR».

## 11. Fases de implementación (ordenadas, con archivos y tamaños)

> Archivos por fase elegidos para no pisarse entre subagentes en paralelo. Tamaños: S = un turno corto, M = un turno largo o dos, L = varios turnos.

- **Fase 0 — `worktrees.rs` (otro subagente, en paralelo, M):** `apps/atic/src/code/worktrees.rs` nuevo + `mod.rs` (registro) + tests con repos temporales. Bloquea las fases 2–4; no bloquea la 1.
- **Fase 1 — Contrato y guía (S, en paralelo con fase 0):** `crates/atic-mcp/src/payload.rs` (campos `isolation/owns/keep/integrate` en `DelegateRequest`), `crates/atic-mcp/src/tools.rs` (`Delegar` + 4 herramientas nuevas con esquemas portátiles), `delegate.rs:38-52` + `414-420` (párrafo de aislamiento en `DELEGATION_GUIDE` y prefijo con worktree/rama). Sin comportamiento todavía: los campos se aceptan y se ignoran con `note`. Archivos: solo esos tres; no toca `create_child` ni UI.
- **Fase 2 — Creación y ciclo de vida (M, tras fase 0):** `delegate.rs` (`Delegation` + `DelegationTag` + `create_child` + `hub_close` + `relink_children`), `chat.rs`/`mod.rs` solo para el registro del tag si hace falta, `hub.rs` solo si hay rutas nuevas (mejor reusar `/v1/*` existentes para las 4 herramientas). Incluye fallback no-repo, nombre de rama, aviso de padre sucio y `prune_stale` en `close_idle` (`mod.rs:3308-3319`). No toca UI ni fusión.
- **Fase 3 — Fusión e integración (M, tras fase 2):** `delegate.rs` (`merge_all`, disparo auto/manual, reporte `<atic-subagent>`, estados `fusionado/en conflicto`), worktree de integración aparte, botones de tarjeta que llaman a lo mismo que el MCP. Toca `delegate.rs` + `subagents.rs` (solo la fila de integración). No toca `git.rs`/`git_actions.rs` salvo reusarlos.
- **Fase 4 — UI de tarjetas y mapa (S, tras fase 2, en paralelo con fase 3 con acuerdo de líneas):** `subagents.rs` (línea git, botones, fila de integración) + `delegate.rs` (sub-estado `isolation_status`, `child_setup`-like para ± líneas). Para no chocar con fase 3: fase 3 solo agrega la fila de integración al final de `subagent_map` (`433-529`); fase 4 solo toca `delegate_card` (`182-300`) y `state_badge` (`97-131`). Coordinar el rango por adelantado.
- **Fase 5 — Entorno y setup (S–M, tras fase 2, en paralelo):** `delegate.rs:851-857` (`mcp_env` + `CARGO_TARGET_DIR` por hijo), `agent.mjs:293-304` (pasar env, si hace falta), `config.rs:530-539` (campo `worktree_setup` por espacio), docs de `../gpui-m3` (§7, decisión c). No toca fusión ni tarjetas.
- **Fase 6 — Endurecimiento (S):** casos límite §9 que falten (disco, git ausente, ramas duplicadas, huérfanos tras reinicio), textos de ayuda finales, pruebas manuales §10 y subida de tope documentada (`MAX_SUBAGENT_LIMIT 20` alcanza para 17).

Dependencias: 0 y 1 en paralelo → 2 → 3 y 4/5 en paralelo (con reparto de archivos) → 6.

## 12. Riesgos y decisiones que te tocan (con recomendación)

1. **¿Aislar por defecto al implementar?** Sí (ver §2): el pisado de archivos es el dolor de hoy y el costo (disco + setup) se mitiga con §7. `research/review` siguen compartidos por defecto.
2. **¿Fusión automática o siempre manual?** Manual por defecto, `auto` opt-in por grupo (§4). Una fusión sorpresa es difícil de explicar y de deshacer.
3. **¿Dónde viven los worktrees?** `<datos>/worktrees/…` (§2, opción A). Único lugar limpiable, no ensucia el proyecto.
4. **¿Un `target/` por worktree o compartido?** Uno por worktree bajo `<datos>/targets/` y desaconsejar compilar la pill en paralelo (§7). Compartirlo serializa y mezcla; compilar 17 pills a la vez tumba la máquina.
5. **¿Resolver conflictos automáticamente?** No: abortar, reportar y ofrecer rebase o resolvedor (§4). Lo automático silencioso pierde trabajo.
6. **¿Subir el tope para 17 a la vez?** Sí hasta 20 (ya permitido), con aviso de RAM/disco y recomendando tope 6–10 salvo máquina grande (§9.1). 17 cabe en `MAX_SUBAGENT_LIMIT`; no hace falta cambiar el límite duro.

---

*Verificado contra: `apps/atic/src/code/delegate.rs`, `hub.rs`, `subagents.rs`, `chat.rs`, `mod.rs`, `config.rs`, `git.rs`, `git_actions.rs`, `crates/atic-mcp/src/tools.rs`, `payload.rs`, `esquema.rs`, `crates/core/src/paths.rs`, `apps/atic/sidecar/agent.mjs`, `apps/atic/Cargo.toml` y `docs/DELEGACION_SUBAGENTES.md`. No verificado (marcado arriba): firma final de `worktrees.rs` (la escribe otro subagente), chequeo de rutas absolutas fuera del `cwd` en el daemon/sidecar, comportamiento con 17 MCP a la vez, y si hay apertura de PR en la app.*
