# Calidad Gentle: qué hacen Gentle AI y Gentle Shell y qué copiar a Atic Code

Fecha: 2026-11-29. Investigación solo con fuentes públicas, sin instalar nada.
Todo lo que dice «verificado» tiene su URL o ruta de archivo al lado. Lo que no
pude confirmar está en la sección 5.

## 1. Qué son (en 5 líneas) y quién las hace

- **Gentle AI** (`gentle-ai`, a veces «Gentle Stack») no es un agente: es un
  binario Go que **configura los agentes que ya usás** (Claude Code, OpenCode,
  Codex, Cursor, Pi y 13 más) con memoria persistente, un flujo de trabajo
  (ODD), skills curadas, MCPs, persona y revisión acotada opcional.
  Verificado en https://github.com/Gentleman-Programming/gentle-ai (~9,7k
  estrellas, licencia MIT).
- **Gentle Shell** (paquete npm `gentle-pi`, repo `gentle-shell`, ~3,1k
  estrellas, MIT) es **el workspace Pi-nativo**: terminal con agentes
  paralelos, tareas en vivo, diffs de Git, memoria, control de permisos y panel
  propio. Verificado en
  https://github.com/Gentleman-Programming/gentle-shell. Ojo: funciona solo
  con Pi, no es multi-backend.
- **Engram** (~8,3k estrellas, MIT) es la memoria persistente: un binario Go
  con SQLite + FTS5, servidor MCP, HTTP API, CLI y TUI. Verificado en
  https://github.com/Gentleman-Programming/engram.
- Las hace **Alan Buscaglia (Gentleman Programming)**, con la regla declarada
  «verificar le gana a generar». Verificado en el README de `gentle-ai`
  (sección «About the author»).
- Se instalan con Homebrew (`brew install gentleman-programming/tap/gentle-ai`),
  script `install.sh` o `go install`, y después se corre `gentle-ai install`
  para elegir agentes, componentes y persona. Soportan 17 agentes
  (verificado en
  https://github.com/Gentleman-Programming/gentle-ai/blob/main/docs/agents.md:
  Claude Code, OpenCode, Kilo Code, Gemini CLI, Cursor, VS Code Copilot, Codex,
  Windsurf, Antigravity, Kimi, Qwen, Kiro, OpenClaw, Trae, GitHub Copilot CLI,
  Pi, Hermes y Conductor solo detección). **No instalan ningún agente**, solo
  escriben su configuración (con backup previo de cada archivo).

Antecesor archivado: `agent-teams-lite` (orquestador + 9 subagentes en puro
Markdown, SDD) se archivó en marzo de 2026 a favor de `gentle-ai`, y el SDD
se retiró en la v4.0.0. Verificado en
https://github.com/Gentleman-Programming/agent-teams-lite. Si ves tutoriales
que hablan de «9 subagentes y SDD», son de esa época: ya no corre.

## 2. El mecanismo de calidad, paso a paso

Todo lo de abajo sale de tres docs (rama `main`):
`docs/usage.md` (ODD), `docs/trigger-rules.md` (cuándo delegar) y
`docs/review-integration.md` (RDD). Los cito resumidos.

### 2.1 El flujo: ODD (Organic Driven Development)

Corre por defecto en cada pedido, sin que nadie pida «un plan». Resumen fiel
de `docs/usage.md`:

1. **Authorize**: ¿el pedido autoriza un cambio? Lo que es pregunta,
   explicación o propuesta se queda en solo-lectura, sin artefactos.
2. **Explore**: leer el código existente primero, en proporción al pedido.
3. **Resolve uncertainty**: una sola pregunta enfocada y solo si la respuesta
   la tiene que dar el humano (cambia alcance, riesgo, permisos o entrega);
   decisiones independientes se agrupan; el consentimiento del proveedor
   nunca se pide por texto.
4. **Classify**: chico o grande con el **test de resume**: es chico si está
   entendido, el riesgo está contenido y el trabajo **se podría retomar solo
   con el pedido más el `git diff`**. Si no pasa ese test, es grande. La
   cantidad de archivos o de líneas **nunca** decide.
5. **Track before the first write**: solo el trabajo grande crea un
   **documento de feature** `odd/tasks/<feature-name>.md` antes del primer
   write, más su espejo en Engram (`odd/<feature-name>/tasks`). Lo chico no
   crea ningún artefacto durable. El doc cita tu spec **verbatim** (strings
   exactos, mensajes de error, ejemplos) en `## Specs` numerados (`S#`), las
   tareas en `## Tasks` con ID estable y spec linkeado, y todo lo append-only
   en `## Log` (L1 es tu pedido original textual).
6. **Implement task by task**: cada tarea por la ruta más chica posible, con
   test-first por defecto y checks aplicables; cada item se tilda solo con
   **prueba observada**, nunca por relato. Los handoffs a subagentes pasan
   **referencia al documento** (leé hasta `## Log`), jamás paráfrasis del
   pedido. Commits en slices revisables de ~400 líneas authored en la rama de
   feature (rama primero si estás en la default), con tests y docs junto a la
   conducta y mensaje Conventional Commit; una unidad de alto riesgo va en su
   propio commit para que la revisión la tome sola.
7. **Close**: reporta el resultado verificado, cada check fallido o pendiente
   y el próximo paso. El candidato a revisión es un commit de unidad o un
   slice de PR, **nunca un checkbox de TODO ni la rama acumulada**.

### 2.2 Cuándo delegar: reglas de trigger (lo más copiable)

El padre trabaja inline por defecto y delega **solo si puede nombrar la
razón** (`docs/trigger-rules.md`). En duda, trabaja inline:

| Razón | Condición concreta |
| --- | --- |
| **Exploración** | Entender supera un batch inline (~3 llamadas y 10k tokens, o más de ~5
búsquedas secuenciales). Un solo explorador read-only devuelve un mapa corto
con evidencia `path:line`. |
| **Writers paralelos** | Dos o más unidades independientes de conducta (código + tests + docs
juntos, superficies de edición disjuntas), cada una de varios minutos de
trabajo (~varios archivos o ~100 líneas cambiadas). Lo dependiente no es
independiente; nunca se parte una conducta en «tests / docs / código». |
| **Context backstop** | Una sesión larga le pasa su próxima unidad acotada a un worker fresco. |
| **Verificador independiente** | El cambio nombra un item de alto riesgo (datos, seguridad, contratos
compartidos, concurrencia, entrega, o sin test que atrape una regresión).
Nunca por el tier de riesgo nativo solo, ni por el modelo que escribió el
cambio. |

Nada de esto se decide por tamaño de tarea, cantidad de archivos ni precio
del modelo. Tamaño chico probado por ellos (benchmark local, n=1): un bug de
3 líneas pasó de 335 s / 56 turnos a **77 s / 10 turnos** solo por ir inline
sin subagentes.

### 2.3 Qué se verifica y cuándo

- **Test-first por defecto** (`docs/usage.md`): si hay un test runnable
  relevante y un resultado esperado claro, se exige RED observado antes de
  implementar → GREEN → REFACTOR. Si no, el agente explica la excepción y
  corre checks funcionales igual. **Un test RED por cada regla pedida**, más
  **un test por cada comando u opción existente que toque el cambio**,
  probando que su conducta anterior se mantiene (comparan stdout, stderr y
  exit code contra `git stash`/HEAD). Nada de relleno.
- **RDD (Receipt-Driven Development)**: activado por defecto, opt-out con
  `gentle-ai review mode disable`. Congela el candidato exacto (lineage,
  revisión, target) **antes** de que alguien lo mire; la profundidad sale del
  candidato, no del juicio del modelo: `passive` queda en lectura estructural
  sin revisor, `medium` un solo lente, `high` los 4R canónicos (**Risk,
  Resilience, Readability, Reliability**). A lo sumo **una corrección
  acotada**; después cierra. El resultado es **informacional**: commit, push y
  release los decide el humano con la política normal del repo.
- **Comando de riesgo previo**: `gentle-ai review assess` clasifica el riesgo
  sin crear autoridad de revisión, y el orquestador ejecuta el
  `next_transition.command` verbatim que devuelve. Los comandos son la fuente
  de verdad, no la prosa del modelo («deterministic by design»: el binario
  Go es dueño de las transiciones, no el LLM).
- **Judgment Day** (skill `judgment-day`, Cursor/Antigravity): dos jueces
  independientes revisan el mismo target congelado y, tras correcciones
  aprobadas, re-juzgan el ledger congelado más el delta (máximo dos rondas
  de fix).

### 2.4 Memoria persistente (Engram)

Protocolo inyectado al agente (verificado en el README de `engram` y
`docs/engram.md` de `gentle-ai`):

- Al arrancar: `mem_current_project` → `mem_context` + `mem_search`
  (orientarse antes de escribir; **buscar antes de repetir** una decisión).
- Durante: `mem_save` solo conocimiento durable (bug arreglado, decisión,
  convención, patrón), con `topic_key` estable para temas que evolucionan
  (ej. `architecture/auth-model`); `mem_save_prompt` preserva tu pedido.
- Al cerrar o compactar: `mem_session_summary` (objetivo, descubrimientos,
  próximos pasos) como handoff; resume leyendo memoria + archivo de tarea y
  reconciliando, y si Engram no está disponible lo reporta como espejo
  pendiente en vez de inventar éxito.
- Proyecto por remote de git (normalizado); TUI con `engram tui`,
  export/import por git (`.engram/`) y Cloud opcional. Herramientas MCP:
  `mem_save/search/context/timeline/get_observation/update/review/judge/
  compare/session_start/session_end/session_finalize/doctor`, más
  `mem_consolidate` y `mem_merge_projects`.
- Detección de conflicto: avisa de memorias relacionadas o contradictorias
  para que el agente las juzgue.

### 2.5 Skills que se activan solas

- **Skill registry** (`docs/skill-registry.md`): índice en disco del proyecto
  (`.atl/skill-registry.md`) con nombre, descripción completa, scope y **path
  exacto del `SKILL.md`**. El orquestador matchea tarea contra descripciones y
  **le pasa paths al subagente, no resúmenes**: el hijo lee el archivo real.
  Explícitamente rechazan «compact rules» (resumir skills) porque distorsionan
  la intención del autor. Refresh con `gentle-ai skill-registry refresh`,
  cableado a hooks de arranque donde el agente lo soporta.
- Skills incluidas (verificado en `docs/components.md`): `judgment-day`,
  `go-testing`, `skill-creator`, `skill-improver`, `branch-pr`,
  `issue-creation`, `skill-registry`, `chained-pr`, `cognitive-doc-design`,
  `comment-writer`, `work-unit-commits`, `rdd-defect-workflow`. Las de
  frameworks (React, Tailwind…) viven en otro repo comunitario.
- Detalle que vale oro (`skills/work-unit-commits/SKILL.md`): commit por
  **unidad de trabajo** (conducta entregable + sus tests + sus docs, que
  cuenta una historia y se puede revertir sin daño), nunca por tipo de
  archivo; cada unidad trae comando de test enfocado + resultado exacto,
  comando de runtime + resultado (o `N/A` con motivo) y frontera de rollback.

### 2.6 Cómo evitan el «terminado» sin evidencia

Cinco candados encadenados, todos verificados en los docs citados:

1. **Checkoffs solo con prueba observada** (ODD paso 6): tildar sin evidencia
   no existe como concepto válido.
2. **El candidato a revisión nunca es un TODO ni la rama acumulada**: es el
   commit de unidad o el slice, contra el boundary revisado anterior.
3. **Evidencia ligada al candidato congelado**, no al recuerdo del modelo: la
   revisión corre sobre árboles inmutables (los revisores jamás miran el
   worktree vivo), y una refutación con `refuter` + validador acotado decide
   qué findings bloquean.
4. **Hooks de arnés**: en Claude Code, `SessionStart` registra el candidato
   inicial y `Stop` recuerda solo los candidatos que esa sesión produjo; el
   `review assess` previo a cada commit de unidad obliga a mirar el tier de
   riesgo antes de seguir.
5. **Frontera de delivery humana**: ningún recibo de revisión autoriza commit,
   push, PR ni release; `review validate` y los gates siempre reportan
   `invalidated/unmanaged` o `disabled/unmanaged`.

## 3. Tabla mecanismo → cómo lo hace → cómo se haría en Atic Code

Atic Code hoy (verificado en `docs/DELEGACION_SUBAGENTES.md` y
`docs/TAREAS_ORQUESTACION_MCP.md`): `atic_delegate` con backend auto o
explícito, roles (implementation/research/review/design/test), despertar
async con `<atic-subagent>`, `mode: "wait"`, profundidad 2, 4 hijos por
padre, techo de permisos heredado, skills, MCP y hooks de Claude, memoria de
archivos y worktrees por subagente en curso.

| Mecanismo Gentle | Cómo lo hace | Cómo se haría en Atic Code |
| --- | --- | --- |
| Test de resume chico/grande | «¿Se retoma con pedido + diff?» (`usage.md`, `trigger-rules.md`) | Una regla en la guía de delegación: si el encargo no se entiende con el
texto del `atic_delegate` más el diff, el padre crea archivo de tarea en el
repo antes de delegar; si sí, delega directo sin archivo. |
| Delegar solo con razón nombrada | Tabla exploración / writers / backstop / verificador; en duda inline | Endurecer el prompt de `atic_delegate`: el padre nombra la razón
(`explore`, `parallel-writers`, `backstop`, `verify`) en el encargo; sin
razón, trabaja él. Calza con tus roles `research` y `test` actuales. |
| Spec por referencia, no paráfrasis | `S#` verbatim, el worker lee hasta `## Log` y reporta qué `S#` cubrió | Norma de encargo: pegar el requisito textual exacto (strings, errores,
ejemplos) en `text` y prohibir resumirlo; el hijo devuelve qué parte
verificó, con comando + salida. |
| Un verificador solo en alto riesgo | `review assess` + 1 revisor independiente solo si hay item high-risk | Usar el rol `review` de `atic_delegate` solo cuando el cambio toque datos,
seguridad, contratos compartidos, concurrencia o entrega; lo demás se cierra
con tests. |
| Test-first + tests de no-regresión | 1 RED por regla + 1 test por comando tocado, diff contra HEAD | Regla de cierre del hijo: cada resultado trae test creado (o excepción
explicada), comando corrido y resultado exacto; el padre no acepta «listo»
sin eso. |
| Work-unit commits ~400 líneas | `work-unit-commits/SKILL.md`: conducta + tests + docs por commit | Pedirlo en encargos grandes: un commit por unidad con Conventional
Commit, tests al lado, y el doc de tarea anotando qué commit sostiene cada
tarea. |
| Skill registry por paths exactos | `.atl/skill-registry.md`, pasar paths no resúmenes | Si tus skills se activan solas por descripción, sumar un índice
nombre → trigger → path exacto que el padre consulte antes de delegar, y que
el encargo cite paths en vez de «usá tal skill». |
| Memoria con protocolo | `mem_context` al arrancar, `mem_save` durable, `mem_session_summary`
al cerrar, `topic_key` estable | Mismo protocolo sobre tu memoria de archivos: leer memoria al abrir,
guardar solo decisiones/descubrimientos con clave estable, y dejar handoff
(qué, qué falta, dónde) al cerrar cada hijo. |
| Revisión informacional, delivery humano | RDD: congela, revisa, informa; el humano mergea | Ya lo tenés en espíritu (techo de permisos, aprobación del usuario):
explicitar que un `review` nunca autoriza push/PR/merge, solo informa. |
| Judgment Day | Dos jueces + re-juzgado acotado (2 rondas) sobre ledger congelado | Para cambios críticos: dos `atic_delegate` rol `review` en paralelo con el
mismo encargo + una sola ronda de fix, en vez de un revisor solitario. |
| Hooks + doctor + backups | `SessionStart`/`Stop`, skill-registry hook, `doctor` read-only,
snapshot antes de cada escritura | Hooks de Claude que recuerden «¿qué candidatos dejaste sin verificar?» al
cerrar, y un `doctor` de Atic Code que verifique hub, agentes disponibles y
permisos sin mutar nada. |
| Deny-list de paths sensibles | `~/.ssh`, `*.pem`, `.env*`, etc. bloqueados por defecto | Comparar con tu techo de permisos actual y copiar las entradas que te
falten. |

## 4. Lo que NO conviene copiar y por qué

- **El instalador que reescribe configs globales.** `gentle-ai install/sync`
  inyecta secciones managed en `~/.claude`, `~/.codex`, `opencode.json`,
  etc. Atic Code ya gestiona a sus agentes vía hub + `atic-mcp`; meter otro
  escritor de dotfiles globales es conflicto seguro y soporte infinito. Copiá
  las reglas, no el instalador.
- **RDD completo con lineages y burns.** El `review-integration.md` real es
  un motor de transacciones con worktrees candidatos, autoridad nativa en Go,
  threat model propio y ~400 líneas de casos borde. Para Atic es
  sobreingeniería: ya tenés roles `review`, worktrees por subagente y techo
  de permisos. Quedate con «verificador solo en alto riesgo + una corrección
  acotada + revisión informacional».
- **Gentle Shell como producto.** Es Pi-nativo a propósito (ellos mismos
  dicen que instalarlo no establece paridad con Pi en otros agentes). Atic
  Code es multi-backend (Claude, Codex, Cursor, OpenCode, Grok): el shell no
  te sirve, te sirven sus reglas de orquestación, que ya son agnósticas en
  `gentle-ai`.
- **Modo YOLO / Auto de permisos.** Relaja preguntas para runs largos
  autónomos. Atic ya decidió lo contrario con fundamento
  (`DELEGACION_SUBAGENTES.md`: «ningún hijo deja hacer más que su padre»,
  permisos del hijo los contesta el usuario). No lo aflojes por copiar.
- **SDD y sus 9 subagentes fijos.** Ellos mismos lo retiraron en v4.0.0 por
  insostenible («cada cambio había que replicarlo») y lo reemplazaron por
  ODD proporcional. No resucites el cadáver.
- **Los benchmarks como argumento.** Son n=1 con suites ocultas propias y
  admiten que la tarea grande «sigue tomando ~3× más». Sirven como
  intuición, no como promesa.
- **Telemetría, GGA (cambiador de proveedor), temas y personas.** La primera
  es operativa de ellos; el cambiador de proveedor duplica tu `backend auto`;
  lo cosmético no mueve la aguja de calidad.

## 5. Lo no verificado

- **Efecto real.** No instalé nada (regla del encargo) ni corrí sus flujos;
  todo es lectura de docs y READMEs. Los videos demo del README no los
  reproduje.
- **Benchmarks.** Las cifras de «Measured» (335 s → 77 s, etc.) son
  corridas únicas (n=1) declaradas por ellos en ambos READMEs; no hay
  replicación independiente a la vista.
- **Detalle interno Pi.** El prompt real del orquestador Pi vive en el
  paquete `gentle-pi` (ellos advierten que el bloque `routing/pi.md` que
  publica `gentle-ai` es espejo, no paridad). No revisé ese paquete.
- **Skills una por una.** Leí completos `work-unit-commits/SKILL.md`,
  `skill-registry.md` y los índices; del resto (`judgment-day`,
  `rdd-defect-workflow`, prompts de `gentle-shell/prompts/`, agentes
  `odd/`) solo las descripciones del índice y los docs. Los paths exactos
  pueden haber cambiado en `main` después de esta lectura.
- **Precios y modelos.** Las tablas de routing por modelo/effort cambian
  seguido; verificá `docs/agents.md` y `usage.md#model-assignment` el día que
  implementes algo.
- **`gentle-shell-gpui` y `gentle-dot`.** Existen en la org (Rust y
  asistente de escritorio) pero no los investigué: fuera del alcance del
  pedido.
