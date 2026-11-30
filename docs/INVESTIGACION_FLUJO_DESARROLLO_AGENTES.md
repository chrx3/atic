# Flujo de desarrollo con varios agentes en paralelo: investigación y propuesta para Atic Code

Fecha: 2026-11-29. Autor: subagente de investigación (Atic Code).
Alcance: qué ofrecen herramientas parecidas a Atic Code para trabajar con varios agentes en paralelo sobre un mismo repositorio y para el flujo completo (aislar, revisar, fusionar, publicar), y qué debería tener Atic Code.

Cómo leer este documento: todo lo marcado con **[verificado]** lo leí directamente en la fuente citada (URL y archivo). Lo marcado con **[suposición]** es conocimiento general o inferencia mía y deberías confirmarlo antes de diseñar sobre eso. La búsqueda web integrada no funcionó en esta sesión (devolvió error), así que toda la verificación externa se hizo con lecturas directas de URLs (`webfetch`) de repos y docs oficiales.

Fuentes locales leídas: `docs/DELEGACION_SUBAGENTES.md` y `AGENTS.md` del repo principal, `apps/atic/src/code/delegate.rs`, `hub.rs`, `git.rs`, `git_actions.rs` (más búsquedas en `subagents.rs`, `rewind.rs`, `sidebar.rs`), y `~/.claude/projects/-Users-chrstsg-dev-atic/memory/ideas-de-t3code-estado.md`.

---

## 1. Resumen ejecutivo (10 líneas)

1. Todas las herramientas comparadas aíslan a cada agente en su propio worktree con su propia rama; Atic Code es la única donde los hijos comparten carpeta y rama del padre y se pisan.
2. T3 Code y Conductor son el modelo a copiar: un hilo = un worktree = una rama = una unidad revisable que termina en PR.
3. Claude Code aporta el mecanismo más fino: `isolation: worktree` por subagente, `.worktreeinclude` para llevarse el `.env`, y reglas que bloquean escribir fuera del worktree.
4. El flujo completo que falta en Atic Code es: crear worktree + rama por hijo, fusionar las ramas hijas en una rama de integración del padre para probar todo junto, y abrir la PR con `gh`.
5. La revisión se resuelve con diff por agente/turno, comentarios que vuelven al agente y aceptar-por-archivo; Cursor aporta los checkpoints para revertir.
6. El entorno por worktree se resuelve con un script de setup versionado más copia de archivos ignorados, y puertos distintos por worktree.
7. Sin limpieza automática (worktrees huérfanos, ramas viejas, `target/` duplicados) el disco se llena en semanas; T3 tiene las reglas exactas para copiar.
8. La cola, los avisos al teléfono y los límites de paralelismo ya existen a medias en Atic Code; falta mostrarlos y pulirlos.
9. Los riesgos grandes son tres: fusiones entre agentes que tocan lo mismo, builds que se pisan (un solo `target/` bloqueado) y ramas que se publican sin querer.
10. Propuesta: 4 hitos, del aislamiento (imprescindible) a las PR automáticas y la limpieza; casi todo es tamaño M o menor y reusa el panel de cambios que ya existe.

---

## 2. Tabla comparativa

Leyenda: ✅ lo tiene, ❌ no lo tiene / no verificado, ◐ a medias. La columna «Fuente» dice qué leí de verdad.

| Capacidad | T3 Code | Conductor | Claude Code | Cursor | Codex (app/CLI) | OpenCode / Zed | Atic Code hoy |
|---|---|---|---|---|---|---|---|
| Aislamiento: un worktree + una rama por agente/hilo | ✅ worktree por hilo, rama propia **[verificado]** | ✅ workspace = rama = working tree **[verificado]** | ✅ `--worktree`, `isolation: worktree` por subagente **[verificado]** | ◐ hilos cloud con entorno propio **[suposición]** | ✅ cloud: entorno por tarea **[suposición]** | ❌ no verificado | ❌ hijos en la misma carpeta y rama del padre |
| Crear worktree/rama desde la UI o el agente | ✅ hilo nuevo en worktree, `delegate_task` con worktree **[verificado]** | ✅ «New workspace», desde rama/PR/issue **[verificado]** | ✅ `--worktree`, herramienta `EnterWorktree` **[verificado]** | ◐ no verificado | ◐ no verificado | ❌ no verificado | ❌ solo acepta un hijo en un worktree ya creado a mano |
| Rama de integración donde se junta lo de varios agentes | ◐ rama base + comparación contra base; stacks de PRs **[verificado]** | ◐ una workspace por unidad; revisión por workspace **[verificado]** | ❌ cada sesión/PR va por su lado **[suposición]** | ❌ no verificado | ❌ no verificado | ❌ no verificado | ❌ no existe |
| Fusión asistida (merge de ramas hijas, resolver conflictos) | ✅ merge/rebase de stacks, «Load new commits» **[verificado]** | ✅ ayuda del agente a resolver conflictos + re-test **[verificado]** | ◐ manual con git **[suposición]** | ◐ manual **[suposición]** | ◐ manual **[suposición]** | ❌ no verificado | ❌ no existe |
| Crear PR desde la herramienta (título/descripción, CI) | ✅ commit+push+PR desde el hilo, borrador IA, checks, auto-merge, watch/babysit con wake **[verificado]** | ✅ crear PR, draft de descripción, checks, merge y archivar **[verificado]** | ◐ `gh` a mano desde el agente **[suposición]** | ◐ PR desde la UI **[suposición]** | ✅ PR automática al terminar la tarea cloud **[suposición]** | ❌ no verificado | ❌ no existe (solo commit/push/pull) |
| Revisión de diff por agente/turno | ✅ diff por turno, por commits, contra rama base, comentarios inline al composer **[verificado]** | ✅ Diff Viewer + comentarios que vuelven al agente + `Review` con IA **[verificado]** | ◐ diff en CLI/desktop **[suposición]** | ✅ diff + checkpoints **[verificado parcial]** | ✅ review dedicado sin tocar el árbol **[verificado parcial]** | ❌ no verificado | ◐ panel de cambios global, sin diff por agente |
| Checkpoints y revertir por turno | ✅ «Edit from here» + «Revert files too» solo en worktrees **[verificado]** | ◐ no verificado | ◐ rewind de sesión **[suposición]** | ✅ checkpoints auto + restore solo-archivos **[verificado]** | ✅ checkpoints git antes/después **[verificado parcial]** | ❌ no verificado | ◐ rewind de conversación; sin restore de archivos verificado |
| Scripts de setup por worktree | ✅ `t3.json`: `runOnWorktreeCreate` (sync/async), sparse, submódulos **[verificado]** | ✅ setup script + «Files to copy» + `.worktreeinclude` versionable **[verificado]** | ✅ `.worktreeinclude`, hooks `WorktreeCreate/Remove` **[verificado]** | ◐ no verificado | ◐ setup de entorno cloud **[suposición]** | ❌ no verificado | ❌ no existe |
| Copiar `.env` / ignorados al worktree | ✅ vía setup scripts **[verificado]** | ✅ Files to copy **[verificado]** | ✅ `.worktreeinclude` (solo patrones gitignorados) **[verificado]** | ❌ no verificado | ❌ no verificado | ❌ no verificado | ❌ no existe |
| Puertos/entorno aislado por worktree | ✅ `previewUrl`, puertos en detalle del hilo **[verificado]** | ✅ `CONDUCTOR_PORT` (+10 por workspace), modo nonconcurrent **[verificado]** | ◐ manual **[suposición]** | ◐ no verificado | ❌ no verificado | ❌ no verificado | ❌ no existe |
| `target/`/`node_modules` compartidos o separados | ◐ `cargo clean` al settle; sparse-checkout **[verificado]** | ◐ archive scripts; repo por persona **[verificado]** | ◐ `cleanupPeriodDays`, hooks **[verificado parcial]** | ❌ no verificado | ❌ no verificado | ❌ no verificado | ❌ no existe |
| Colas (dirigir/encolar mensajes) | ✅ queue/steer, `@` hilos y modelos **[verificado]** | ◐ no verificado | ◐ no verificado en esta sesión | ✅ queue + Send now + steer **[verificado]** | ◐ no verificado | ❌ no verificado | ✅ cola del padre, wake, `mode: wait`, `queued` **[verificado local]** |
| Notificaciones (teléfono, watch) | ✅ push, Live Activities, watch/babysit de PR con wake **[verificado]** | ◐ no verificado | ◐ no verificado | ◐ no verificado | ◐ no verificado | ❌ no verificado | ✅ tarjetas `<atic-subagent>`, stalled, celular con hijas anidadas **[verificado local]** |
| Límites de paralelismo visibles | ✅ tope de agentes, auto-settle, threads Working **[verificado]** | ◐ run mode concurrent/nonconcurrent **[verificado]** | ◐ locks de worktree **[verificado]** | ◐ no verificado | ◐ no verificado | ❌ no verificado | ✅ tope 4 hijos + 30 en cola, profundidad 2 **[verificado local]** |
| Limpieza y salud (huérfanos, ramas, disco) | ✅ reglas por inactividad/settle/PR-mergeada, «Delete now», protege cambios locales **[verificado]** | ✅ archive script + archivar workspaces **[verificado]** | ✅ sweep periódico + prompts al salir **[verificado]** | ◐ no verificado | ◐ no verificado | ❌ no verificado | ❌ no existe |

Fuentes leídas de verdad (todas con `webfetch` el 2026-11-29):

- T3 Code: `docs/user/subagents.md`, `source-control.md`, `thread-sidebar.md`, `t3-json.md`, `diffs.md`, `project-settings.md`, `composer.md`, `snap-shot.md`, README (`github.com/pingdotgg/t3code`, rama `main`).
- Claude Code: `code.claude.com/docs/en/worktrees.md`, `code.claude.com/docs/en/sub-agents.md` (primeros ~600 líneas; el doc completo es larguísimo).
- Conductor: `conductor.build/docs` (intro), `concepts/workspaces-and-branches`, `concepts/workflow`, `concepts/parallel-agents`, `reference/diff-viewer`, `reference/checks`, `reference/scripts`.
- Cursor: `cursor.com/docs/agent/overview` (checkpoints, queue/steer, side chats, `/goal`).
- Codex: `developers.openai.com/codex/cli` (subagentes, review, cloud).
- OpenCode: `opencode.ai/docs` (solo la intro; no verifiqué aislamiento ni worktrees).
- No verificado (ni siquiera intentado a fondo o con error): Graphite/stacked PRs (la URL devolvió 404), Jules, Devin, GitHub Copilot coding agent, Zed, Crystal, Sculptor. Lo que digo de ellos abajo es **[suposición]** basada en conocimiento general.

Nota sobre T3 Code: el clon local que cita la memoria (`ideas-de-t3code-estado.md`) es de principios de noviembre 2026; los docs online que leí son la versión actual y traen cosas que ese clon no tenía (stacks, guides, `t3.json` con `runOnSettle`). Si algo no te cuadra con lo que recuerdas del clon, fíate de los docs online.

---

## 3. Lista priorizada de funciones para Atic Code

Tamaños: S = días, M = 1–3 semanas, L = un mes o más (la pill compila lento; todo lo de UI en GPUI cuesta más de lo que parece). Impacto desde el punto de vista del usuario que delega en 2–4 agentes a la vez.

### (a) Aislamiento y fusión de agentes en paralelo (lo más importante)

1. **Worktree + rama por subagente al delegar** (alto, M). Hoy `create_child` (`apps/atic/src/code/delegate.rs:1384`) abre al hijo en la misma carpeta del padre y `cwd_allowed` (`delegate.rs:632`) solo *tolera* un worktree creado a mano: no crea nada. Lo que hay que copiar de T3 (`delegate_task` con worktree aislado) y Claude Code (`isolation: worktree`): un parámetro `worktree: true | "nombre"` en `atic_delegate` que haga `git worktree add ../<repo>-<hijo> -b atic/<tema>-<id>`, abra al hijo ahí y lo registre como su `cwd`. Reglas: un hijo = un worktree = una rama; el padre nunca escribe en ramas hijas; bloquear cambios de rama mientras un hijo corre en ese checkout (como hace T3: «los hilos que comparten checkout comparten rama»).
2. **Rama de integración del padre** (alto, M). La pieza que ninguna herramienta trae hecha y que el pedido pide explícitamente: al delegar en paralelo, el padre (o Atic) crea `atic/integracion-<tema>` desde la base y fusiona en ella las ramas hijas (`git merge --no-ff hija...`) para compilar y probar todo junto. Si un hijo actualiza su rama, re-fusionar. Esto convierte N chats sueltos en una unidad testeable y es la base de la PR final.
3. **Fusión asistida con detección de conflictos** (alto, M). Copiar el flujo de Conductor (Checks + «pídele al agente que resuelva») y T3 (stacks, «Load new commits»): al fusionar, si hay conflicto, marcar el archivo en conflicto en el panel de cambios (el panel ya distingue sección `Conflict`, `git.rs:44`), avisar al padre con una tarjeta y ofrecer «que lo resuelva <hijo>» (nuevo `atic_delegate` con el conflicto como encargo) o resolución manual. Nunca auto-resolver en silencio.
4. **Un agente revisor del diff integrado** (medio, S). T3 tiene «Review guides» y Conductor la acción `Review`: un rol `revisión` que ya existe en Atic (`roleLabel`, `delegate.rs:738`) pero sin herramientas propias. Añadir `revisar <rama-hija>` como encargo de una línea que devuelve hallazgos ordenados, y que sus comentarios puedan volver al hijo como `atic_prompt`.

### (b) PR automáticas

5. **Crear la PR con `gh`** (alto, S). El panel de cambios ya sabe commit/push/pull (`git_actions.rs`). Falta: `gh pr create --title --body` con título/descripción redactados por el propio padre a partir de los commits (T3 lo configura en «Commits & pull requests»; Atic puede reusar el modelo barato/actual), `--base` a la rama de integración o a `main`, y enlace resultante clicable. Requiere `gh` autenticado; si no está, el botón lo dice y no falla en silencio (como el resto de `git_actions.rs`, que avisa con toast).
6. **Estado de CI en el panel** (medio, M). Copiar la pestaña Checks de Conductor y «checks» de T3: `gh pr checks --watch` simplificado a 3 estados (corriendo / verde / rojo) por rama hija y por la integración, con aviso al padre cuando algo falla. Sin esto la PR automática es ciega.
7. **Abrir en el navegador + watch/babysit** (medio, S). `gh browse` / abrir URL; y copiar el «watch/babysit a PR» de T3: el padre pide que le avisen (poll cada ~2 min) si falla el CI, hay reviews o se mergea, despertando al padre solo entonces. Ojo: en Atic ya existe el despertar; es reusar `wake_message` (`delegate.rs:682`), no inventar otro canal.

### (c) Revisión de cambios

8. **Diff por agente** (alto, M). El panel muestra el estado global del repo (`git.rs`: `Repo`/`FileChange`); hay que poder filtrar «qué cambió el hijo X»: `git diff base...rama-hija` por cada hijo con worktree. Vista mínima: lista de archivos por hijo con +/− (los datos ya existen: `added`/`removed` en `FileChange`). Esto es lo que más se mira cada día; va antes que cualquier lujo.
9. **Aceptar por archivo** (medio, M). T3 marca archivos vistos; Conductor manda comentarios al agente. Versión Atic: por archivo del diff del hijo, «traer a integración» (checkout de ese archivo a la rama de integración) o «devolver al hijo» (comentario que llega como `atic_prompt`). Empieza solo-lectura + traer; el devolver puede esperar.
10. **Checkpoints y revertir por turno** (alto, S/M). Cursor lo hace automático; T3 con «Revert files too» (solo worktrees); Codex con checkpoints git. En Atic: antes de cada turno de un hijo con worktree, `git stash`/commit auto «checkpoint»; «revertir al checkpoint N» = `git reset --hard` + aviso. Barato porque cada hijo ya va a tener su rama. Sin esto, probar agentes en paralelo da miedo.

### (d) Entorno por worktree

11. **Script de setup versionado + copiar `.env`** (alto, S). Copiar `t3.json` (mínimo viable: `scripts[]` con `runOnWorktreeCreate`, sync o async) o el setup script de Conductor: un `atic/setup-hijo.sh` (o el comando que ya use el repo) que corre tras `git worktree add`, más copia de una lista explícita de ignorados (`.env`, `.env.local`) al estilo `.worktreeinclude` de Claude Code (solo patrones gitignorados, nunca tracked). Sin esto cada hijo parte roto y el usuario lo configura a mano N veces.
12. **Puertos distintos por worktree** (medio, S). Copiar `CONDUCTOR_PORT`: Atic asigna `ATIC_PORT`/`ATIC_PORT+1...` por hijo y se lo pasa en el entorno; el encargo del hijo lo menciona. Evita que dos dev-servers se maten por el 3000.
13. **No duplicar `target/` ni `node_modules` a lo loco** (medio, M). El riesgo real en Rust: N worktrees × `target/` = disco lleno y builds que se pisan. Opciones por orden de preferencia: `CARGO_TARGET_DIR` por worktree + `cargo clean` al archivar el hijo (como el `runOnSettle` de T3); sccache si ya está; documentar que el `target` compartido entre worktrees daña (locks). Para Node, `node_modules` por worktree vía el setup script (rápido con pnpm). Medir disco antes de automatizar de más.
14. **Modo «un solo recurso»** (bajo, S). Copiar el run mode nonconcurrent de Conductor: por repo, «solo un hijo corre el dev-server a la vez». Un checkbox; casi gratis.

### (e) Limpieza y salud

15. **Reglas de limpieza automática** (medio, S). Copiar tal cual las de T3 (`Settings → Worktrees → Cleanup`): borrar worktree del hijo cuando su PR se mergea, a los N días de inactivo, o al archivar/cerrar el hilo; *nunca* con cambios locales sin commit salvo confirmación («Keep worktrees with local changes»); botón «liberar ahora» con lo que se borró y lo que se kept. Hoy Atic no borra nada: esto evita el cementerio de `../repo-hijo-*`.
16. **Detector de huérfanos y ramas viejas** (medio, S). `git worktree list --porcelain` vs hijos vivos de `delegate.rs` + ramas `atic/*` sin PR y sin actividad: una fila en el panel («3 worktrees huérfanos, 1,2 GB») con «borrar» por ítem. Incluye `git worktree unlock/remove --force` con confirmación, como documenta Claude Code.
17. **Medidor de disco por worktree** (bajo, S). `du -sh` por worktree en el mismo panel. Sin números, la limpieza no se usa.

### (f) Notificaciones y colas

18. **Centro de avisos del padre** (medio, S). Ya existe casi todo: tarjetas `<atic-subagent>`, `stalled` a los 15 min, permisos que esperan, hijo anidado en la barra, celular (`DELEGACION_SUBAGENTES.md:91-162`). Falta juntarlo: una vista «qué esperan mis hijos» (permiso × hijo, stalled × hijo, CI rojo × rama) en vez de cazar tarjetas. Y bajar el `STALL_AFTER` para hijos con worktree o hacerlo configurable: 15 min es mucho cuando estás mirando.
19. **Cola visible y dirigida** (bajo, S). T3/Cursor ya lo tienen y Atic copió la mitad (Alt+Enter, chip «Dirigir», ideas-de-t3code-estado.md). Para hijos: «encolar instrucción al hijo X» + ver la cola por hijo. Reusa `atic_prompt`; es UI, no protocolo.
20. **Límites explicados en la UI** (bajo, S). El tope (4 hijos, 30 en cola, profundidad 2; `delegate.rs:56-73`) hoy solo lo conoce el modelo vía la guía. Mostrar «2/4 trabajando · 1 en cola» en el mapa de agentes evita delegaciones que nacen muertas.

### (g) Lo que las otras hacen y a Atic Code NO le conviene

- **Auto-merge / auto-settle agresivo** (T3 auto-settlea a los 7 días o al mergear la PR; Conductor archiva workspaces). No copiar el automatismo: en Atic el usuario es una sola persona en su PC; archivar o borrar sin su «sí» pierde trabajo. Copiar solo las reglas con confirmación.
- **Publicar la rama con un clic sin fricción**. Conductor/T3 están pensadas para push+PR rápido; en Atic una rama `atic/*` puede llevar secretos del `.env` copiado por el setup (punto 11). Todo push de rama hija pide confirmación y el setup avisa qué archivos ignorados copió.
- **Guías de review con IA por defecto en cada PR** (T3 Review guides). Cuesta tokens en cada push y duplica al rol `revisión` que ya existe. Dejarlo como encargo manual, no automático.
- **Sparse-checkout y submódulos configurables** (T3/Claude). Potente pero casi nadie lo necesita; posponer hasta que un repo real lo pida. Lo mismo el layout custom de worktrees multi-repo.
- **Límites de dispositivos/entornos remotos y «PR sharing»** (T3). Atic corre en el PC del usuario; no hay flota de entornos que enrutar. No diseñar para eso.
- **Mover al hijo de checkout a mitad de tarea** (`EnterWorktree` interactivo de Claude). En Atic el `cwd` del hijo se fija al delegar; permitir mudanzas a medias multiplica los estados rotos (locks, ramas a medio fusionar). Si hace falta otro checkout, se delega de nuevo.

---

## 4. Qué de esto ya existe en Atic Code (con archivo y línea) y qué falta

Leído en `/Users/chrstsg/dev/atic-control/apps/atic/src/code/` (los números son aproximados al árbol actual; búscalos por símbolo si se movieron).

**Existe:**

- Delegación entre proveedores con hub local y tokens por conversación: `hub.rs` (servidor en localhost, `hub.json` con puerto/token/pid), `delegate.rs:12-18` (contrato `atic-mcp --delegate`, `ATIC_HUB_TOKEN`, `ATIC_SESSION`, `ATIC_DELEGATE_DEPTH`, `ATIC_ROOT`).
- Guía de delegación para los modelos: `DELEGATION_GUIDE` (`delegate.rs:38-52`): cuándo delegar, qué poner en el encargo, cola, `atic_close` a los ~60 s.
- Hijo como conversación hija con `Chat.delegation` (padre, rol, agente, `started`, `wake`): `create_child` (`delegate.rs:1384`).
- **Tolerancia** (no creación) de worktrees: `cwd_allowed` acepta la carpeta del padre o un worktree del mismo repo (`delegate.rs:630-635`, vía `git_common_dir`, `delegate.rs:608-628`). Hay test (`delegate.rs:2680`).
- Despertar async al padre + `mode: "wait"`, cola con tope, `stalled` a los 15 min (`STALL_AFTER`, `delegate.rs:72`), hints por estado (`delegate.rs:76-90`).
- Topes: profundidad 2, 4 hijos por padre, 30 en cola (`delegate.rs:56-61`).
- Techo de permisos heredado (`capped_mode`, `capped_acp_mode`, `external_ceiling`) y permisos contestados por el usuario en el hilo hijo (`DELEGACION_SUBAGENTES.md:42-90`).
- UI: tarjetas `<atic-subagent>`, hijo anidado en la barra, mapa de agentes, detener en cascada, celular (`subagents.rs`; `DELEGACION_SUBAGENTES.md:91-162`).
- Panel de cambios por repo: rama, `git status` + `numstat`, secciones Staged/Work/Untracked/Conflict (`git.rs:1-100`); acciones stage/unstage/discard/commit/push/pull en segundo plano con toasts y limpieza de credenciales (`git_actions.rs:1-86`).
- Rewind de conversación (`rewind.rs`), stash de borradores (`stash.rs`), cola/dirigir, tandas de herramientas, chat al margen (ideas-de-t3code-estado.md).

**Falta (todo el capítulo 3 menos los puntos 18-20 parciales):**

- Crear worktree + rama al delegar (punto 1); no hay ningún `git worktree add` ni `git branch` en el código: la única mención a `worktree add` es un comentario (`delegate.rs:604`).
- Rama de integración y fusión (2, 3); diff por agente (8); aceptar-por-archivo (9); checkpoints de archivos (10).
- `gh pr create`, estado de CI, abrir en navegador, watch de PR (5, 6, 7). Confirmado por búsqueda: no hay `gh`, ni `pr`, ni `worktree remove`, ni detector de huérfanos en `code/`.
- Setup por worktree, copia de `.env`, puertos, `CARGO_TARGET_DIR` (11-14); limpieza automática, huérfanos, disco (15-17).

---

## 5. Riesgos y trampas conocidas

1. **Dos agentes tocan los mismos archivos.** Es el riesgo nº 1 y por eso el aislamiento (punto 1) va primero: sin worktrees, dos hijos editando el mismo archivo se pisan en silencio y el resultado compila pero está mal. Con worktrees el conflicto aparece al fusionar (punto 3), que es donde debe aparecer. Regla de oro para la guía: reparte por archivos/carpetas que no se solapen y escríbelo en el encargo.
2. **Builds que se pisan.** `cargo` bloquea el `target/`; dos hijos con el mismo `CARGO_TARGET_DIR` se serializan o fallan con locks. Cada worktree con su `target/` (punto 13) lo evita pero multiplica el disco: un `target/` de la pill son GB. No hay almuerzo gratis; mide y limpia (puntos 15-17).
3. **Estado compartido en `.git`.** Los worktrees comparten el `.git` del repo: locks (`index.lock`), `git gc` a destiempo, y hooks que corren en el checkout equivocado. Claude Code lo documenta (sección «What worktrees share») y Conductor mueve la config a variables (`CONDUCTOR_*`) en vez de archivos compartidos. Atic debería pasarle todo al hijo por entorno/encargo, no por archivos en el repo.
4. **Secretos en ramas.** El setup copia `.env` al worktree (punto 11) y luego la rama se pushea para la PR (punto 5): un `.env` mal ignorado termina en GitHub. Mitigación: la copia usa lista explícita + chequeo de `.gitignore` (como `.worktreeinclude`: solo gitignorados), y el push de rama hija siempre con confirmación que liste archivos ignorados copiados.
5. **Ramas que se publican sin querer.** `git push --set-upstream` desde un hijo, o la PR automática contra `main` en vez de contra la integración. Mitigación: el hijo no pushea (no tiene permiso de red saliente salvo setup); solo el padre/usuario publica, y el destino por defecto es la rama de integración, no `main`.
6. **Worktrees huérfanos que rompen git.** Borrar la carpeta sin `git worktree remove` deja el metadata (`…/.git/worktrees/<nombre>`) y `git worktree list` se queja; con lock peor. Por eso la limpieza (puntos 15-16) usa `remove`/`unlock`, nunca `rm`, y con confirmación si hay cambios.
7. **Windows.** Rutas largas, junctions que `remove` no debe seguir, `git -C` con `\` (el código ya lo cuida: `git_actions.rs:120` convierte a `/`). Probar la creación/limpieza de worktrees en Windows antes de cantar victoria; es el SO principal de Atic.
8. **El padre como cuello de botella.** N hijos despiertan al padre a la vez; cada `<atic-subagent>` trae hasta 16 000 caracteres (`MAX_REPLY`, `delegate.rs:59`). Con 4 hijos en paralelo el contexto del padre se llena de resultados. Mitigación: resumen corto obligatorio en el encargo («tu última respuesta: qué hiciste + archivos tocados», que la guía ya pide, `delegate.rs:51`) y `atic_read` por offset para el detalle.
9. **Stall falso en comandos largos.** Un hijo compilando Rust no emite eventos en 15 min y parece pegado. Antes de bajar `STALL_AFTER`, distingue «sin eventos» de «sin progreso»: si el worktree del hijo sigue cambiando archivos, no está pegado. Barato de implementar con `mtime`.
10. **Deuda de ramas `atic/*`.** Sin limpieza, en un mes hay 40 ramas. Las ramas hijas llevan fecha/id y dueño (`atic/<hijo>-<tema>-<id>`); la limpieza las borra tras el merge (punto 15). Nunca reuses el prefijo `t3/` de T3: colisionaría si el usuario también usa T3 en el mismo repo.

---

## Apéndice: correspondencia con el pedido

- Resumen ejecutivo: §1. Tabla comparativa: §2. Funciones priorizadas (a)–(g): §3. Qué existe / qué falta: §4 (con archivos y líneas). Riesgos: §5.
- Lo no verificado está marcado **[suposición]** o «no verificado» en la tabla; en particular Graphite, Jules, Devin, Copilot coding agent, Zed, Crystal/Sculptor y los detalles de Cursor-cloud, Codex-cloud y OpenCode más allá de lo citado.
- No se tocó código, no se hizo commit ni push, no se instaló nada, no se compiló nada. Solo se crea este documento.
