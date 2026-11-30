# Pipeline de calidad para el trabajo de agentes en Atic Code

Auditoría de lo que hay hoy + diseño de un pipeline de verificación, revisión
cruzada, corrección con presupuesto y estado visible. No se escribió ni se tocó
código para este informe; solo se leyó el repo.

Convención: las rutas de código son de `atic-control` (donde se leyó el código,
`apps/atic/src/code/`, `crates/…`). Los dos docs de diseño se leyeron en
`/Users/chrstsg/dev/atic/docs/` (`DELEGACION_SUBAGENTES.md`,
`PLAN_WORKTREES_SUBAGENTES.md`); el contenido relevante es el mismo en ambos
árboles salvo que se indique lo contrario.

## 1. Auditoría: qué existe hoy

### 1.1 Delegación y ciclo de vida del hijo (base del pipeline)

- **Guía del modelo** (`apps/atic/src/code/delegate.rs:38-52`, `DELEGATION_GUIDE`):
  hoy enseña a delegar, a no aprobar permisos ajenos y a seguir hints. **No
  pide criterios de aceptación ni comandos de verificación.** Es el lugar más
  barato para la etapa (a): un párrafo más acá cambia lo que todos los hijos
  reciben, sin tocar nada más.
- **Prefijo de rol** (`delegate.rs:414-419`, `role_prefix`): el encargo llega al
  hijo con `«Actúa como el subagente de {nombre}…»`. Hoy solo nombra el rol; es
  el gancho natural para anteponer la definición de terminado (rama, commit,
  comandos que corrió, salida adjunta).
- **Roles conocidos** (`delegate.rs:401-411`, `role_name`; `742-745`,
  `role_label`; `crates/atic-mcp/src/tools.rs:200-217`, `RolDelegado`):
  `implementation`, `research`, `review`, `design`, `test`, `general`. **El rol
  `review` ya existe** y ya se usa para pedir revisiones a otro agente: la
  revisión cruzada (etapa c) puede hacerse hoy solo con plantillas, sin código.
  Lo que falta es la plantilla que obliga a citar evidencia y el encadenamiento
  automático.
- **Estructura del hijo** (`delegate.rs:245-272`, `Delegation`: `parent`,
  `parent_session`, `root`, `depth`, `role`, `backend`, `permission_mode`,
  `external`, `started`, `wake`, `waiters`, `last`). **No hay ningún campo de
  calidad** (rama, worktree, estado de verificación, reintentos): el pipeline
  exige extenderla (y su persistencia, abajo).
- **Persistencia ante reinicio** (`delegate.rs:282-318`, `to_tag`/`from_tag`;
  `323-343`, `DelegationTag`). Solo guarda lo mínimo. Cualquier estado de
  calidad (`verificando`, `reintentos: n`, `revisado_por`) tiene que agregarse
  acá o se pierde al reiniciar la pill.
- **Fin del turno** (`delegate.rs:2083-2117`, `delegate_finished`): guarda el
  `Outcome` en `last`, resuelve `waiters`, despierta al padre con
  `wake_message` (`682-716`, mensaje `<atic-subagent>` con `session`, `title`,
  `agent`, `role`, `status`, `duration_ms`, `result`) y libera cupo con
  `start_queued`. **Hoy «terminar» = «el agente dejó de hablar».** No hay
  ninguna compuerta entre el fin del turno y el despertar al padre: ese es
  exactamente el punto de inserción de la compuerta automática (etapa b). Ojo:
  `delegate_finished` corre en el hilo de UI de GPUI; la verificación tiene que
  ser async en segundo plano (mismo patrón que `spawn_git`), nunca bloqueante.
- **Hijo perdido** (`delegate.rs:2120-2125`, `delegate_lost`) y **despertar al
  padre** (`2135-2144`, `wake_parent`: entra al turno en curso, a la cola, o
  abre turno nuevo). El pipeline reusa este mecanismo para reportar
  `verified`, `failed_checks` o `conflict`: son nuevos `status` del mismo
  mensaje, no un canal nuevo.
- **Vigilancia de pegados** (`delegate.rs:1797-1799`, `watch_stall`,
  `STALL_AFTER` = 15 min): avisa `stalled` sin detener al hijo. La verificación
  (que puede tardar: tests, builds) necesita su propio timeout mayor y su
  propio aviso, no puede reusar el de 15 min del turno.
- **Límites** (profundidad 2, `delegate.rs:57` `MAX_DEPTH`, chequeo en
  `1416-1418`; tope 6 por defecto `config.rs:542` `DEFAULT_SUBAGENT_LIMIT`,
  máximo 20 en `config.rs:544`; cola hasta 30, `delegate.rs:61`
  `MAX_QUEUED`). Implicancia: **un revisor cruzado consume un cupo de hijo**.
  Con tope 6 y un pipeline implementación → verificación → revisión, un padre
  con 3 implementaciones paralelas ya necesita ~6 cupos si verifica y revisa en
  paralelo. El presupuesto de reintentos tiene que contar turnos, no solo
  intentos, o la cola se tapona.

### 1.2 Entrada MCP (qué ve el agente padre)

- **`atic_delegate`** (`tools.rs:414-455`, handler en `683-742`):
  `backend/kind/cwd/text/mode/role/permission_mode/model/effort/label`. **No
  hay campos de calidad** (`acceptance`, `verify`, `owns`, `keep`,
  `integrate`): el plan de worktrees ya propone `isolation/owns/keep/integrate`
  (plan §5) y este pipeline propone sumar `acceptance`/`verify` o reusar `text`
  con plantilla. Decisión en §6.
- **`DelegateRequest`** (`payload.rs:142-175`) y **`SpawnRequest`**
  (`102-125`): el contrato HTTP. Todo campo nuevo va con
  `#[serde(default, skip_serializing_if)]` para no romper hubs/MCP viejos
  (el plan ya lo exige por compatibilidad).
- **`Outcome` / `OutcomeStatus`** (`payload.rs:46-56`, `18-33`):
  `Running/Done/Failed/Cancelled/Timeout/PermissionTimeout/Stalled/Queued`.
  Faltan estados de calidad (`Verifying`, `FailedChecks`, `Reviewed`,
  `NeedsFix`). Se pueden agregar sin romper nada viejo si el lector los trata
  como `Done` con nota (o reusar `text`/`hint`). Ver §3.
- **Propiedad** (`delegate.rs:917-938`, `owns`/`sees`): cada conversación
  maneja y ve lo suyo y lo de sus hijos/nietos. Las herramientas nuevas
  (`atic_verify`, `atic_review`) tienen que reusar esto: un padre solo verifica
  o revisa lo que delegó él.
- **No existe** `atic_verify`, `atic_review`, ni nada parecido en `tools.rs`
  (lista completa de herramientas verificada por grep: `list/agents/models/
  sessions/spawn/prompt/rename/delegate/wait/read/cancel/close/permission`).
- **Esquemas portátiles** (`esquema.rs:19-118`, citado en el plan §5): sin
  `$ref`, solo objetos/arrays/string/boolean, o Gemini/Antigravity rechazan el
  listado. Obliga a que los esquemas de `atic_verify`/`atic_review` sean planos.

### 1.3 Configuración por espacio/proyecto

- **`Configs.by_workspace`** (`config.rs:421`) y **`ModelPrefs`**
  (`config.rs:363-371`, `by_role`/`by_kind` con `resolve` en `373-416`): ya hay
  precedente de «predeterminados por rol al delegar» para modelos. La
  configuración de calidad (qué comandos corren, tiempos máximos, modo
  siempre/solo-grandes/manual) encaja en el mismo molde: una estructura
  hermana (`QualityPrefs`, por espacio y por rol) en vez de inventar otro
  sistema. Hoy **no existe ningún campo de calidad** en `Configs` (verificado
  por grep: ni `verify`, ni `quality`, ni `lint` aparecen).
- **`orchestrator_decides`** (`config.rs:518`): el orquestador contesta
  permisos de sus hijos. El pipeline lo reusa tal cual: en modo desatendido, el
  bucle de corrección puede correr comandos de verificación sin despertar al
  usuario.
- **Límite de subagentes** (`config.rs:531-546`, `606-611`): configurable,
  con test (`954-961`). Subirlo para el pipeline no requiere cambio de código,
  solo documentar el costo (§4).

### 1.4 Hooks y compuertas (el ejemplo real que ya funciona)

- **Hooks de proveedor** (`crates/agents/src/hooks.rs`): Atic ya instala hooks
  en Claude (`hook_settings`, `50-76`: eventos `SessionStart`/`UserPrompt`,
  `PostToolUse`, `Stop`), Codex (`codex_profile`, `134-166`) y Kimi
  (`kimi_config`, `187-221`). El mecanismo de «correr algo al terminar»
  existe y está probado en los tres proveedores.
- **El sidecar no verifica**: `agent.mjs:305-316` (`canUseTool`) solo media
  permisos; no hay hook de verificación ni de Stop propio en el sidecar. La
  compuerta automática tiene que vivir en la pill (Rust), no en `agent.mjs`,
  porque el sidecar es por conversación y la política es por proyecto/padre.
- **El ejemplo de `~/.claude/settings.json`**: hook `Stop` que corre el
  detector de diseño (`impeccable hook`, timeout 30 s, mensaje «Design deep
  pass») y hook `PostToolUse` en `Edit|Write` (timeout 5 s). Es la prueba de
  que el patrón «compuerta al terminar + reporte» funciona en la práctica y de
  que los tiempos importan (5 s vs 30 s según el momento). El pipeline copia
  este patrón pero en la pill: verificación rápida al terminar cada hijo,
  revisión profunda solo cuando toca.

### 1.5 Git y diff (materia prima de la revisión)

- **`git.rs:123-132`** (`run`: corre `git -C <dir>` sin shell),
  **`141-155`** (`status`), **`216-226`** (`changes_in`),
  **`228-230`** (`branch_of`). Todo en segundo plano. La compuerta y el
  revisor reusan esto: diff contra la rama base para el revisor, `status` para
  detectar «terminó sin commitear», `branch_of` para saber dónde está cada
  hijo.
- **`git_actions.rs:62-81`** (`spawn_git`), **`221-249`** (`do_commit`),
  **`252-283`** (`do_push/pull`). El patrón `spawn_*` en segundo plano es el
  que tiene que copiar el corredor de verificación. El push es manual y lo pide
  el usuario: las ramas de agentes nunca se pushean solas (el plan §8 lo
  mantiene).
- **No existe `worktrees.rs`** en este árbol (verificado: `ls` falla). El plan
  de worktrees por subagente lo escribe otro subagente en paralelo. El pipeline
  de calidad **depende de él** para aislar y para «verificar cada rama antes
  de fusionar»; sin worktrees, la verificación corre sobre el checkout
  compartido y dos hijos se pisan. §5 ordena las fases en consecuencia.

### 1.6 UI (dónde se muestra el estado)

- **Tarjeta del hijo** (`subagents.rs:182-300`, `delegate_card`): agente,
  título, estado en vivo, rol/duración/encargo al abrirla; permisos y errores
  visibles aun plegada. Es donde va la segunda línea git + estado de calidad
  (plan §6 ya prevé la línea `rama · carpeta · +a/−r`).
- **Resultado** (`subagents.rs:305-333`, `subagent_note`): tarjeta plegable con
  el Markdown del hijo. La salida de verificación (recortada) y el veredicto
  del revisor van acá o en una tarjeta hermana del mismo estilo.
- **Estados** (`delegate.rs:783-798`, `ChildState`:
  `Starting/Working/Permission/Done/Failed/Stopped/Queued/Idle/Gone`;
  insignias en `subagents.rs:97-131`, `state_badge`). Hay que agregar los de
  calidad sin romper `child_state` (`802-815`): el plan propone un sub-estado
  (`isolation_status`); este pipeline propone la misma técnica
  (`quality_status`, §3).
- **Mapa de agentes** (`subagents.rs:433-529`): fila por hijo con agente, rol,
  modelo/esfuerzo y tiempo. La fila de integración (`atic/integration/<padre>
  · N fusionados · M en conflicto`) ya la prevé el plan; el pipeline suma
  «N verificados · M por revisar».
- **Botones**: hoy la tarjeta permite subir el tope (`253-260`) y abrir al
  hijo. Faltan «Reintentar», «Ver salida», «Fusionar todo», «Descartar»
  (plan §6). Todos reusan `action()` (`subagents.rs:31-54`) y el diálogo de
  confirmación (`git_actions.rs:18-25`).

### 1.7 Qué falta (resumen)

1. Campos de calidad en `Delegar`/`DelegateRequest` y en
   `Delegation`/`DelegationTag`.
2. Corredor de verificación (comandos por proyecto, timeouts, sin paralelismo
   de builds pesadas) + compuerta en `delegate_finished`.
3. Herramientas `atic_verify`/`atic_review` (o una sola) con `owns`/`sees`.
4. Plantillas de encargo con definición de terminado + plantilla de revisor con
   evidencia obligatoria.
5. Estados de calidad en tarjeta y mapa + botones Reintentar/Ver salida.
6. Configuración por espacio/proyecto (comandos, tiempos, modo) + detección
   automática de comandos habituales.
7. `worktrees.rs` (otro subagente; dependencia previa para aislamiento real).

## 2. Diseño del pipeline, por etapas

Flujo: `implementación → compuerta automática → revisión cruzada → (bucle de
corrección | listo para fusionar)`. Cada etapa es independiente: se puede
encender por partes (§5) y cada una aporta valor sola.

### (a) Definición de terminado en el encargo

El padre incluye en cada encargo de implementación un bloque fijo (plantilla
en la guía, no código):

> **Terminado significa:** 1) cambios commiteados en tu rama con mensaje
> claro; 2) corriste `<comandos>` y pasan; 3) tu última respuesta trae:
> qué cambiaste (archivos), la salida recortada de cada comando y qué quedó
> sin verificar. Sin estos tres, tu turno se marca «sin evidencia» y vuelve.

- Dónde vive la plantilla: apéndice de `DELEGATION_GUIDE`
  (`delegate.rs:38-52`) + anteposición en `role_prefix` (`414-419`) con los
  comandos concretos del proyecto (los resuelve la pill al crear al hijo, §4).
- Para `atic_delegate` se documenta un campo opcional `acceptance: string[]`
  (o se deja dentro de `text` con la plantilla; decisión en §6). Con plantilla
  sola, sin campo nuevo, ya funciona hoy.
- El encargo también fija la **rama base** para el diff del revisor
  (`main`, `dev` o el SHA del padre) y el **presupuesto** («tenés hasta N
  rondas de corrección; si no sale, lo escala al usuario»).

### (b) Compuerta automática al terminar el hijo

Cuando `delegate_finished` recibe `Done`, en vez de despertar al padre de
inmediato, la pill marca al hijo `Verifying` y corre en segundo plano
(patrón `spawn_git`) los comandos del proyecto para su rama/worktree:

1. Resolver comandos: archivo del proyecto → config del espacio →
   autodetección (§4). Si no hay nada que correr (proyecto sin tests ni lint),
   se marca `Sin verificación (sin comandos)` y se despierta igual: **nunca se
   bloquea por falta de config**.
2. Correr secuencial con timeout por comando (defecto propuesto: 5 min;
   configurable). Salida recortada (últimas ~40 líneas por comando) guardada
   en el `Delegation` extendido.
3. Veredicto: `Verificado` (todo pasa) → se despierta al padre con el reporte
   + se habilita la revisión; `Falló <comando>` → no se despierta con éxito:
   va al bucle (d).

Restricciones duras (del repo, no negociables):

- **Nunca compilar la pill en paralelo.** `AGENTS.md` lo avisa (4–10 min,
  mucha RAM, una compilación a la vez). Reglas: un solo slot global de
  «build pesada» (mutex/cola en la pill); los hijos corren `cargo test -p
  <crate>` o `cargo check` de su área, nunca el build completo; la compilación
  completa se hace una vez desde la rama de integración. Si un hijo pide
  compilar la pill, la compuerta lo rechaza con el motivo y sugiere el comando
  chico.
- El corredor corre con el techo de permisos del hijo (mismo `capped_mode`):
  verificar no amplía permisos.
- Timeout global por verificación (defecto 15 min, alineado con
  `STALL_AFTER`): si vence, `Verificación vencida` → bucle o escalado, nunca
  espera infinita.

### (c) Revisión cruzada por otro proveedor/modelo

Solo entra si la compuerta pasó (revisar código que ni compila es quemar
cuota). Un hijo nuevo con `role: "review"`, **de otro proveedor o modelo que
el implementador** (el `ModelPrefs.by_role` puede fijar `review` a un backend
distinto por defecto; si el usuario pidió un modelo explícito, se respeta y se
avisa si coincide con el implementador):

- Recibe: el encargo original, el diff contra la rama base
  (`git diff base...rama`, recortado si es enorme: stat completo + hunks con
  tope), la salida de la verificación y la lista de archivos.
- Plantilla obligatoria (en la guía del revisor), con tres reglas:
  1. **Evidencia citada**: cada hallazgo trae `archivo:línea`. Sin cita, el
     hallazgo no cuenta.
  2. **Clasificación**: `bloqueante` (rompe, regresión, seguridad, trampa §e),
     `sugerencia` (se puede fusionar igual), `ruido` (se ignora).
  3. **Veredicto único al final**: `APROBADO` o `CAMBIOS_PEDIDOS` + lista de
     bloqueantes. Sin veredicto, la revisión se marca inválida y no cuenta
     (evita el «se ve bien 👍» sin contenido).
- El revisor trabaja `shared`/solo lectura (techo `plan` si el padre está en
  plan): no toca código, así no necesita worktree propio y no gasta setup.
- Si el diff es trivial (solo docs, menos de N líneas configurables), la
  revisión se puede saltear según el modo (§4): no todo cambio merece dos
  llamadas.

### (d) Bucle de corrección con presupuesto

Los fallos (de la compuerta o bloqueantes del revisor) vuelven al **mismo hijo
implementador** con `atic_prompt`: mensaje con el fallo, la salida recortada
y la orden de corregir + volver a verificar. Reglas:

- **Presupuesto N rondas** (defecto 2, configurable por espacio; cada ronda =
    un turno del implementador + una compuerta; la revisión cruzada solo se
    repite al final, no en cada ronda, para ahorrar cuota).
- Cada ronda suma el historial del fallo anterior al encargo (el hijo ve qué
  ya intentó, no repite a ciegas).
- Al agotar N: **escala**. El padre recibe `<atic-subagent>` con
  `status: needs_attention`: qué falló en cada ronda, diff actual, sugerencia
  (pedir a otro agente, achicar el encargo, intervenir a mano). El padre
  decide; el pipeline nunca reintenta infinito ni descarta trabajo solo.
- `atic_cancel`/`hub_close` conservan rama y salida (como hoy se conserva el
  hijo): retomar es `atic_prompt` de nuevo, no empezar de cero.

### (e) Detección de trampas

Dos capas, porque ninguna alcanza sola:

1. **Automática (señales baratas en el diff, sin LLM)**: la compuerta marca
   avisos si el diff toca archivos de test eliminando aserciones
   (`-assert`, `-expect`, `-test_`, `-should`), si agrega desactivaciones de
   lint (`eslint-disable`, `#[allow(clippy`, `# pylint: disable`,
   `// nolint`, `@ts-ignore`/`nocheck`), si achica tests sin achicar código, o
   si hardcodea resultados (`return true`, valores fijos donde antes había
   cálculo). Son **avisos, no bloqueos** (hay desactivaciones legítimas): van
   al revisor como «mirá acá».
2. **Revisor (plantilla)**: sección fija «¿El diff ablanda tests, desactiva
   lint o hardcodea resultados? Citá líneas o declará que no hay». Obliga a
   mirar; el costo es una línea más en la plantilla.

### (f) Evidencia obligatoria

El hijo no se declara terminado sin adjuntar la salida de la verificación:

- La plantilla (a) lo exige en la última respuesta (comandos + salida
  recortada + lo no verificado).
- La compuerta no confía en su palabra: corre los comandos ella misma sobre
  su rama. Si el hijo dice «pasa» y la compuerta dice «falla», el reporte
  marca la discrepancia como bloqueante directo al bucle (es la trampa más
  común y la más fácil de agarrar).
- La tarjeta muestra el veredicto con la salida a un clic («Ver salida»): lo
  no verificable a simple vista se vuelve visible por defecto.

## 3. Integración con las demás piezas

### Worktrees + rama de integración (depende del otro subagente)

- Cada hijo implementador trabaja en su worktree/rama
  (`atic/<padre>/<hijo>-<slug>`, plan §2). La compuerta (b) corre **sobre esa
  rama**, nunca sobre el checkout del usuario.
- **Verificar antes de fusionar**: `atic_integrate` (plan §5) solo fusiona
  ramas con estado `Verificado + APROBADO` (o con dispensa explícita del
  usuario/padre, que queda registrada). Ramas en conflicto o sin verificar no
  entran al `merge_all`.
- **Verificación completa después**: tras fusionar, corre la suite de la rama
  de integración (`atic/integration/<padre>`) una vez: es el único momento
  donde se permite el build pesado (§2, un slot). Si falla, el reporte dice
  qué hijos participaron y se reabre bucle contra el o los sospechosos
  (bisect manual primero, no automático: lo automático acá es caro y frágil).
- Sin `worktrees.rs` todavía, el orden es: fase de plantillas ya (sirve sobre
  checkout compartido) → compuerta sobre checkout con aviso de pisado →
  aislamiento real cuando exista el módulo (§5).

### `atic_delegate` / MCP

- Campos nuevos propuestos en `Delegar` + `DelegateRequest` (todos opcionales,
  con default, estilo `skip_serializing_if`): `acceptance: string[]`
  (criterios), `verify: "auto" | "manual" | "skip"` (defecto `auto`),
  más los del plan (`isolation/owns/keep/integrate`). Si el usuario prefiere
  menos campos, `acceptance` puede vivir dentro de `text` con la plantilla y no
  se agrega nada (§6, decisión 1).
- Herramientas nuevas (esquemas planos por `esquema.rs`, con `owns`/`sees`
  como las demás):
  - **`atic_verify`** `{ session, commands?: string[] }` → corre la
    compuerta a pedido sobre la rama del hijo; contesta `running` y despierta
    con el veredicto (mismo patrón async que `delegate`). Sirve para
    «Reintentar» manual y para que el padre verifique sin esperar al fin de
    turno.
  - **`atic_review`** `{ session, reviewer?: { backend, model }, base?: string }`
    → abre el hijo revisor con el diff y la plantilla; contesta `running` y
    despierta con `APROBADO`/`CAMBIOS_PEDIDOS`. El padre también puede hacerlo
    a mano con `atic_delegate` + `role: review` + la plantilla: la herramienta
    solo lo vuelve una llamada.
- Propiedad y límites: verificar/revisar consumen ejecución pero **no cupo de
  hijo permanente** (el revisor sí es un hijo y cuenta para el tope mientras
  trabaja; la verificación es un proceso, no un hijo, y no cuenta).

### UI (todo en `subagents.rs`, sin pantallas nuevas)

- Tarjeta del hijo: segunda línea `rama · carpeta corta · +a/−r` (plan §6) +
  insignia de calidad: `verificando…` (con spinner, como `Working`),
  `falló lint` / `falló tests` (rojo, como `Failed` pero con el comando),
  `revisado por X` (acento, con veredicto al abrir), `listo` (ok).
  Implementación: sub-estado `quality_status` en `Delegation.last`/extendido,
  sin tocar `ChildState` ni `state_badge` (misma técnica que el plan propone
  para `isolation_status`).
- Botones en la tarjeta: **«Reintentar»** (→ `atic_verify` o `atic_prompt`
  según el caso), **«Ver salida»** (abre la salida recortada en el cuerpo de
  la tarjeta), **«Fusionar todo»** / **«Descartar»** (del plan).
- Mapa de agentes: `N verificados · M por revisar · K en conflicto` junto a la
  fila de integración.
- Permisos y errores de verificación se ven aun plegada (misma regla que
  permisos/errores hoy).

## 4. Configuración y costo

### Quién decide qué comandos corren (orden)

1. **Archivo del proyecto** (propuesto): `.atic/quality.toml` en la raíz del
   repo — `commands = ["cargo test -p {crate}", …]`, `timeout_s`,
   `skip_paths`, `heavy_build = false`. Vive en git, lo edita el equipo, vale
   para todos los agentes. Alternativa: sección en el `config.json` del
   espacio; se recomienda el archivo porque viaja con el repo y no con la
   máquina (los worktrees lo heredan gratis).
2. **Config del espacio** (`QualityPrefs` hermana de `ModelPrefs`,
   `config.rs:363-371`): por rol y global, para lo que no está en el archivo.
3. **Autodetección** (si no hay nada): según archivos presentes —
   `Cargo.toml` → `cargo test` / `cargo check` (del área tocada si se puede
   inferir, si no del crate), `package.json` → `pnpm lint/test/typecheck` (solo
   los scripts que existan), `pytest.ini/pyproject` → `pytest -x -q`,
   `go.mod` → `go test ./…`. Solo comandos que existan; si no hay ninguno:
   `Sin verificación` y se sigue (etapa b, paso 1).

### Tiempos máximos (defectos propuestos, todo configurable)

- Por comando: 5 min. Verificación total: 15 min. Build pesada (integración):
  45 min, un slot global. Vencido un timeout → estado `vencido` → bucle o
  escalado, nunca bloqueo.

### Qué se salta en proyectos sin tests

Todo: sin comandos detectados ni configurados no hay compuerta ni revisión
obligatoria. La tarjeta dice `sin verificación` (visible, no silencioso) y el
padre puede igual pedir `atic_review` manual. En modo `solo-grandes`, además
se saltea la revisión cruzada en diffs triviales (solo docs o < N líneas).

### Costo en cuota (modos)

La revisión cruzada es **una llamada extra por implementación** (más las
rondas del bucle). Tres modos por espacio, conmutable por el usuario:

- **`siempre`**: compuerta + revisión en todo. Máxima calidad, máximo costo.
  Para código que va a `main`.
- **`solo-grandes`** (recomendado por defecto): compuerta siempre; revisión
  solo si el diff supera N líneas o toca rutas críticas (configurables).
  Equilibrio para el día a día.
- **`manual`**: compuerta siempre (es barata: CPU local, no cuota de LLM… salvo
  el tiempo del hijo esperando); revisión solo a pedido (`atic_review` o
  botón). Para explorar y prototipar.
- La compuerta automática no gasta cuota de modelo (son procesos locales),
  pero sí tiempo de máquina y del hijo en espera: por eso el slot único de
  build pesada y los timeouts.

## 5. Fases de implementación (S/M/L, sin pisarse)

Tamaños: S = un turno corto, M = un turno largo o dos, L = varios turnos.
Reparto pensado para worktrees separados: cada fase toca archivos distintos.

- **Fase 0 — Plantillas y guía (S, ya, sin código).** Agregar a
  `DELEGATION_GUIDE` (`delegate.rs:38-52`) el párrafo de aislamiento del plan
  + el bloque «definición de terminado» (etapa a) + la plantilla del revisor
  (etapa c: evidencia, clasificación, veredicto) + la sección anti-trampas
  (etapa e). Solo `delegate.rs` (cadenas de texto). No bloquea nada y ya sirve
  con `role: review` a mano. **Hacelo primero.**
- **Fase 1 — Contrato MCP (S, en paralelo con fase 0).**
  `crates/atic-mcp/src/payload.rs` (`DelegateRequest`: `acceptance/verify` +
  los del plan; `OutcomeStatus`: estados nuevos tratables como `Done`),
  `crates/atic-mcp/src/tools.rs` (`Delegar` + `atic_verify` + `atic_review`
  con esquemas planos). Los campos se aceptan y se anotan en `note` hasta que
  exista el comportamiento. No toca `create_child` ni UI.
- **Fase 2 — Estado y ciclo de vida (M, tras el módulo worktrees del otro
  subagente).** `delegate.rs`: extender `Delegation` + `DelegationTag`
  (`worktree/branch/base_ref/quality_status/retries_left/verify_log`),
  `to_tag`/`from_tag`, `relink_children`, defecto de `verify` por rol,
  presupuesto de rondas. `hub.rs` solo si hay rutas nuevas (mejor reusar
  `/v1/*`). No toca UI ni fusión.
- **Fase 3 — Compuerta automática (M, tras fase 2).** Módulo nuevo
  `apps/atic/src/code/quality.rs` (resolución de comandos: archivo →
  espacio → autodetección; corredor con timeouts y slot único de build
  pesada; señales anti-trampas) + enganche en `delegate_finished`
  (`delegate.rs:2083-2117`, async, sin bloquear UI) + `.atic/quality.toml` de
  este repo como ejemplo + `QualityPrefs` en `config.rs`. No toca tarjetas.
- **Fase 4 — Revisión cruzada automática (M, tras fase 3).** `delegate.rs`:
  disparo del revisor al pasar la compuerta (con backend/modelo distinto,
  plantilla del revisor, diff recortado), reintento de revisión inválida (sin
  veredicto), `atic_review` manual. Comparte `quality.rs` para el diff.
  Acordar con fase 5 el rango tocado en `subagents.rs` (fase 4 no toca UI:
  reporta por `<atic-subagent>` como hoy).
- **Fase 5 — UI de calidad (S, tras fase 2, en paralelo con 3–4).**
  `subagents.rs`: segunda línea git + insignias (`state_badge`, `97-131` sin
  romper `ChildState`: leer `quality_status`), botones Reintentar/Ver
  salida/Fusionar/Descartar, fila del mapa. Solo este archivo (+ cadenas i18n).
- **Fase 6 — Integración con fusión (S–M, tras fases del plan de worktrees).**
  `atic_integrate` solo acepta ramas `Verificado + APROBADO` (o dispensa
  registrada), verificación de la rama de integración con el slot pesado,
  reporte. Toca `delegate.rs` (disparo) + `quality.rs` (corredor).
- **Fase 7 — Endurecimiento (S).** Timeouts, disco lleno, git ausente, ramas
  duplicadas, huérfanos tras reinicio, textos finales, pruebas manuales
  (tarjetas en claro/oscuro, 17 hijos con tope 6 y 20, reinicio con
  verificaciones vivas).

Dependencias: 0 y 1 ya → (módulo worktrees del otro subagente +) 2 → 3 y 5 en
paralelo → 4 y 6 → 7.

## 6. Riesgos y decisiones del usuario (6, con recomendación)

1. **¿`acceptance`/`verify` como campos nuevos de `atic_delegate` o dentro de
   `text` con plantilla?** Campos: más prolijo y configurable; `text`: cero
   cambios de contrato y sirve hoy. Recomendación: **plantilla en `text` ya
   (fase 0), campos en fase 1** cuando haya comportamiento que los lea.
2. **¿Archivo `.atic/quality.toml` en el repo o sección en el config del
   espacio?** Recomendación: **archivo en el repo** (viaja con git, lo heredan
   los worktrees, lo edita el equipo); el config del espacio solo como
   override y para timeouts/modo.
3. **¿Revisión cruzada siempre o solo en cambios grandes?** Recomendación:
   **modo `solo-grandes` por defecto** (compuerta siempre, revisión según
   tamaño/rutas): cada revisión es una llamada de otro proveedor y el costo se
   nota en uso intensivo.
4. **¿Quién puede dispensar una rama sin verificar para fusionarla?** Solo el
   usuario con confirmación explícita (diálogo como `GitConfirm`), nunca el
   modelo solo: una dispensa silenciosa anula todo el pipeline.
   Recomendación: **botón con confirmación + registro en el reporte**.
5. **¿Verificación sobre checkout compartido antes de que existan worktrees?**
   Recomendación: **sí, con aviso visible de posible pisado** (las plantillas
   y la compuerta ya aportan valor; el aislamiento real llega con el otro
   subagente). No prometer aislamiento hasta que exista `worktrees.rs`.
6. **¿Presupuesto de reintentos por defecto?** Recomendación: **2 rondas** con
   revisión cruzada solo al final; al agotar, escalado al padre/usuario con el
   historial completo, nunca descarte silencioso ni reintento infinito.

## Qué no se pudo verificar

- `worktrees.rs` no existe en este árbol (lo escribe otro subagente en
  paralelo): todo lo que depende de worktrees/ramas de integración se diseña
  sobre el encargo del plan, no sobre código leído.
- `agent_menu.rs` / `agents_tab.rs`: grep no mostró menciones a roles,
  verificación o calidad (posible UI de roles en otro archivo no revisado).
- `crates/agents/src/mcp_install.rs`: solo se confirmó que instala MCP, no el
  detalle de flags por proveedor.
- `agent.mjs`: se leyó por grep (permisos `305-316`, sin verificación); no se
  leyó entero.
- Comportamiento con muchos agentes MCP a la vez (puertos, descriptores),
  apertura de PR desde la app y contenido exacto de `esquema.rs:19-118`: se
  toman del plan de worktrees, no se re-verificaron.
- No se compiló ni se corrió nada (por regla de la tarea).
