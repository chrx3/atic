# Desarrollo guiado por especificaciones y el ciclo planificar → implementar → verificar

Fecha: 2026-11-29. Autor: subagente de investigación (Atic Code).
Alcance: qué hacen de verdad Spec Kit, OpenSpec, Kiro, BMAD-METHOD, Task Master, Superpowers y (de pasada) Gentle AI para que un agente de código entregue trabajo correcto; qué patrones se repiten y mejoran la calidad; y qué de eso conviene implementar en Atic Code.

Cómo leerlo: **[verificado]** significa que lo leí en la fuente citada (URL y, cuando aplica, el archivo exacto). **[suposición]** es conocimiento general o inferencia mía, y hay que confirmarlo antes de diseñar encima. **[cita del proveedor]** es una afirmación que la herramienta hace de sí misma (o de su competencia) y que no comprobé.

Fuentes locales leídas: `docs/DELEGACION_SUBAGENTES.md`, `AGENTS.md` del repo principal, `apps/atic/src/code/delegate.rs` (guía `DELEGATION_GUIDE` y límites), `apps/atic/src/code/agent_menu.rs` (skills locales), `apps/atic/src/code/permissions.rs` (modo plan) y `docs/INVESTIGACION_FLUJO_DESARROLLO_AGENTES.md` (otro investigador, para no repetirlo).

Nota de método: la búsqueda web integrada falló en esta sesión («Web search cancelled»), así que toda la verificación externa se hizo abriendo URLs directas (`webfetch`) de repos y documentación oficial. No instalé, ejecuté ni probé ninguna de estas herramientas: lo que sigue describe lo que sus docs y su código público dicen, no lo que vi funcionando.

---

## 1. Las herramientas, una por una

### 1.1 GitHub Spec Kit

**[verificado]** (https://github.com/github/spec-kit, `README.md`; https://raw.githubusercontent.com/github/spec-kit/main/spec-driven.md; `templates/spec-template.md`, `templates/plan-template.md`, `templates/tasks-template.md`, `templates/checklist-template.md`, `templates/constitution-template.md` leídos por API de GitHub).

El flujo actual (Spec Kit 1.0) se instala con `uv tool install specify-cli` y `specify init <proyecto> --integration <agente>`, y se opera desde el chat del agente con *skills* encadenadas, una por vez, revisando cada resultado: `/speckit-constitution` (una vez por proyecto, principios de calidad, testing y mantenibilidad), `/speckit-specify` (qué y por qué), `/speckit-plan` (cómo), `/speckit-tasks`, `/speckit-implement` y `/speckit-converge`, repitiendo implement/converge hasta que el informe diga `Converged`. Hay dos procesos empaquetados como extensiones: **bug fixing** (`/speckit-bug-assess` → `/speckit-bug-fix` → `/speckit-bug-test`, con veredicto final `verified`, `partial` o `failed`, y solo `verified` confirma el arreglo) y **evaluación de ideas** (`go`, `needs-clarification` o `kill`). El README actual convive con `spec-driven.md`, que describe la versión anterior con comandos con punto (`/speckit.specify`) y una «constitución» de nueve artículos: es la misma idea con nombres y empaques distintos, y conviene no mezclar ambas.

Los artefactos viven bajo `specs/[###-feature-name]/`: `spec.md`, `plan.md`, `research.md`, `data-model.md`, `contracts/`, `quickstart.md` y `tasks.md`; los bugs y las evaluaciones agregan `.specify/bugs/<slug>/` y `.specify/assessments/<slug>/`. El detalle interesante no es la carpeta sino cómo están escritas las plantillas: la de spec prohíbe el «cómo» («✅ Focus on WHAT users need and WHY / ❌ Avoid HOW to implement») y obliga a marcar lo que no se sabe con `[NEEDS CLARIFICATION: pregunta]` en vez de inventarlo; la de plan trae *gates* de preimplementación («¿usas ≤3 proyectos?», «¿usas el framework directamente?») que hay que pasar o justificar por escrito; la de tareas agrupa por historia de usuario con etiquetas `[P]` (paralelizable) y `[US1]` (trazabilidad), exige rutas de archivo exactas y, por cada historia, un campo **Independent Test** («cómo verificar que esta historia funciona sola»). Las pruebas son opcionales y solo se incluyen si la spec las pide.

Los **criterios de aceptación** son las historias con sus escenarios en `spec.md`, más los checklists de calidad de requisitos. Esos checklists tienen una regla que vale la pena copiar: son «reviewer-owned», el marcador `[x]` solo lo pone un revisor, y el comando de implementación «lee el estado de los checkboxes como *gate* y no debe modificar los marcadores» **[verificado, `checklist-template.md`]**. O sea: quien implementa no puede aprobarse a sí mismo. La parte humana es revisar cada fase antes de seguir (el README insiste: «one at a time, reviewing each result before continuing») y resolver los `[NEEDS CLARIFICATION]`.

### 1.2 OpenSpec

**[verificado]** (https://github.com/Fission-AI/OpenSpec, `README.md`; `docs/writing-specs.md`; `docs/reviewing-changes.md`).

El flujo es más liviano y está pensado para *brownfield*: `openspec init`, y luego `/openspec-explore` (pensar sin comprometerse) o directamente `/openspec-propose <cambio>`, que crea `openspec/changes/<nombre>/` con `proposal.md` (por qué y qué), `specs/` (requisitos con escenarios), `design.md` (solo si el cambio es grande) y `tasks.md` (checklist de implementación). Después `/openspec-apply-change` implementa tarea por tarea, `/openspec-verify-change` (perfil expandido) revisa, y `/openspec-archive-change` archiva en `openspec/changes/archive/<fecha>-<nombre>/` y **actualiza la spec viva** en `openspec/specs/<capacidad>/spec.md`. La clave del modelo: cada cambio es un *delta* contra la spec permanente, con secciones `## ADDED`, `## MODIFIED` y `## REMOVED Requirements`; al archivar, lo agregado se suma, lo modificado reemplaza y lo eliminado se va.

Los **criterios de aceptación** son requisitos con `SHALL`/`MUST` (o `SHOULD`/`MAY` cuando corresponde) y al menos un escenario `GIVEN / WHEN / THEN` que lo ejerza de verdad. Su doc es explícito en el filtro: «¿un tester que nunca vio el código podría decir si pasó?». La comprobación posterior (`/opsx:verify`) mira tres dimensiones y reporta severidades: **completitud** (¿están todas las tareas y requisitos, hay escenario sin cobertura?), **corrección** (¿la implementación hace lo que dice la spec, casos borde?) y **coherencia** (¿las decisiones de diseño aparecen en el código?). Y algo poco común: **no bloquea el archivado**, solo muestra los huecos y deja la decisión al humano. Su propia comparación con Spec Kit dice que este último es «thorough but heavyweight. Rigid phase gates, lots of Markdown, Python setup» **[cita del proveedor]**.

El humano revisa en dos momentos y en un orden pensado para poder arrepentirse temprano: primero `proposal.md` (¿es el problema correcto?, ¿se coló algo fuera de alcance?), después las specs (¿«listo» está bien definido?, ¿cuál es el caso que me molestaría que se rompiera y está cubierto?) y al final `tasks.md` (¿cada tarea mapea a un requisito?). La doc dice que ese primer review «es el que más te ahorra, y el que la gente se salta».

### 1.3 Kiro (AWS)

**[verificado]** (https://kiro.dev/docs/specs.md, `/docs/specs/feature-specs.md`, `/docs/specs/best-practices.md`, `/docs/steering.md`, `/docs/hooks.md`, `/docs/hooks/types.md`).

Kiro tiene tres piezas que se complementan. **Specs**: toda spec genera `requirements.md` (o `bugfix.md`), `design.md` y `tasks.md` bajo `.kiro/specs/<feature>/`, con dos variantes —*requirements-first* (comportamiento → diseño) y *design-first* (diseño → requisitos)— y atajos como *Quick Spec* (los tres artefactos de una pasada, sin *approval gates*). Los requisitos usan notación **EARS**: `WHEN [condición] THE SYSTEM SHALL [comportamiento]`, elegida por ser traducible a casos de prueba. Para bugs, además de lo que debe cambiar, se documenta lo que **debe seguir igual** (`WHEN … THEN the system SHALL CONTINUE TO …`) y Kiro genera pruebas basadas en propiedades. **Steering**: archivos Markdown en `.kiro/steering/` (o `~/.kiro/steering/` global) con inclusión `always`, `fileMatch` (por glob), `manual` (`#archivo`) o `auto` (por descripción, como una skill); los base son `product.md`, `tech.md` y `structure.md`. **Hooks**: JSON en `.kiro/hooks/` con disparadores como `PreToolUse` (salir con código 2 bloquea y devuelve el error al agente), `PostFileSave`, `Stop`/`AgentStop` (con `decision: "block"` puede obligar al agente a dar otra vuelta con una razón), `PreTaskExecution` y `PostTaskExecution` (antes y después de cada tarea de la spec), `PreCompaction` y `PostCompaction`.

Los **criterios de aceptación** se comprueban en dos capas: revisión humana de cada fase (con comentarios sobre pasajes exactos en Markdown Review) y ejecución de tareas con estado en vivo. Al ejecutar todas las tareas, Kiro arma un grafo de dependencias y corre en **olas**: las independientes a la vez, las dependientes después. Hay dos funciones de verificación explícitas: **Analyze Requirements** (inconsistencias, ambigüedades, restricciones en conflicto, huecos; «toma minutos, no segundos») y **Correctness** (pruebas basadas en propiedades, solo en el IDE). También puede marcar tareas ya hechas con *Sync Files* cuando el código se adelantó al plan.

La parte humana es fuerte: elegir flujo al crear la spec, aprobar (o pedir cambios en) cada documento antes de que se genere el siguiente, y decidir cuándo una spec está lista para implementar. La doc de buenas prácticas incluso recomienda saltarse el flujo completo (Quick Spec) cuando la feature está bien entendida y el equipo no necesita los puntos de aprobación.

### 1.4 BMAD-METHOD

**[verificado]** (https://github.com/bmad-code-org/BMAD-METHOD, `README.md`; https://docs.bmad-method.org/start/how-bmad-works/).

BMAD v7 ya no es «un montón de agentes con nombres»: hay un agente `bmad` que hace de *chief of staff* y dos carriles. **Fast Lane**: un cambio chico va directo a `bmad-build` y a verificación. **Full Depth**: cuatro etapas — *clarify* (¿por qué y vale la pena?), *plan* (¿qué, cómo y en qué orden?), *build and verify* (¿funciona?) y *learn and adjust* (¿qué cambiamos?)— con agentes especialistas (analista, PM, PO, UX, arquitecto, dev) que se recomiendan según lo que pides. Los artefactos no son «specs» sueltas: son un **árbol de tickets** — iniciativa → épica → historia — donde «el ticket es la spec»; cada archivo de iniciativa o épica guarda requisitos numerados, restricciones, qué significa «listo», qué queda fuera y enlaces a los documentos compartidos de UX y arquitectura. La historia es «una capacidad completa que una persona puede ver funcionando de punta a punta», y puede ser un *spike* de investigación o un bug.

Los **criterios de aceptación** viven en la historia, que por defecto se escribe completa con criterios claros para que el agente sepa qué verificar; una historia marcada `hitl` (*human in the loop*) avisa que una persona hace parte del trabajo fuera del código (montar una tablet, aprobar algo). La comprobación tiene un detalle que vale oro: **una build siempre termina en `built`; solo el humano (o un script/sesión que él indique) marca `done`**. El tamaño también está calibrado: una sesión de build es «un objetivo enfocado, ~500 líneas cambiadas sin contar tests, en pocos archivos, en un chat nuevo»; si el pedido mezcla dos objetivos, `bmad-build` ofrece separar el segundo.

El humano decide en los puntos donde hace falta juicio: BMAD investiga el repo y los documentos primero y solo pregunta lo que no puede resolver, pero **cuando asume algo o deja una pregunta abierta, la marca en el ticket**, porque la sesión siguiente trata lo escrito como resuelto. También puede pedir una crítica independiente (`bmad-advanced-elicitation`) o una discusión entre agentes (`bmad-party-mode`). En organizaciones hay cinco aprobaciones formales antes de avanzar.

### 1.5 Task Master (Taskmaster)

**[verificado]** (https://github.com/eyaltoledano/claude-task-master, `README.md`; https://tryhamster.com/docs/taskmaster/capabilities/task-structure; docs oficiales en tryhamster.com).

Es el más pequeño de la lista y el más concreto: un gestor de tareas para desarrollo con IA, usable por MCP (36 herramientas, ~21.000 tokens; hay modos `standard` de 15 y `core` de 7 para no comerse el contexto) o por CLI (`task-master parse-prd`, `list`, `next`, `show`, `expand`, `analyze-complexity`, `research`, `loop`, `move --from-tag=… --to-tag=…`). El flujo es: escribes un PRD en `.taskmaster/docs/prd.txt`, `parse-prd` lo convierte en tareas en `tasks.json`, revisas y ajustas dependencias, `next` te da la próxima tarea cuyas dependencias están satisfechas, y la implementas con el agente. Hay «tags» o *workstreams* para separar frentes (backlog, in-progress, done) y mover tareas entre ellos respetando dependencias.

Los **criterios de aceptación** son el campo `testStrategy` de cada tarea: «cómo verificar que funcionó» (el ejemplo de la doc es «Deploy and confirm 'Hello World' response»). Los demás campos son `id`, `title`, `description`, `status` (`pending`/`in-progress`/`done`/`deferred`), `dependencies`, `priority`, `details` (instrucciones de implementación), `subtasks` y `metadata` libre (para enlazar issues, sprints, UUIDs; con la advertencia explícita de no guardar secretos). La comprobación no es automática: el agente marca `done` y el humano confía en el `testStrategy`; el análisis de complejidad (1–10) y `expand` sirven para que las tareas sean del tamaño correcto antes de empezar, no para verificar después.

La parte humana es la más grande de todas: escribir un PRD detallado («mientras más detallado, mejores tareas»), revisar las tareas generadas y sus dependencias, validar que no haya ciclos, y actualizar el plan cuando la implementación se desvía. La licencia es MIT **con cláusula Commons** (no puedes vender Task Master ni ofrecerlo como servicio hospedado) **[verificado en LICENSE del README]**, un detalle si alguien piensa integrarlo.

### 1.6 Superpowers

**[verificado]** (https://github.com/obra/superpowers, `README.md`; `skills/writing-plans/SKILL.md`; `skills/subagent-driven-development/SKILL.md`).

No es un CLI ni un formato de specs: es una **metodología hecha de skills que se activan solas** en el agente que ya usas (Claude Code, Codex, Cursor, OpenCode, Gemini, Copilot, Grok y más). El flujo básico: `brainstorming` (saca de la conversación qué quieres y por qué, y lo devuelve para corregir; los cambios chicos se acuerdan en el chat, los proyectos producen un documento de diseño) → `using-git-worktrees` (workspace aislado y baseline de tests limpio) → `writing-plans` → `subagent-driven-development` o `executing-plans` → `test-driven-development` (RED-GREEN-REFACTOR, y borra código escrito antes de los tests) → `requesting-code-review` → `finishing-a-development-branch`.

Los artefactos son el documento de diseño y el **plan** (`docs/superpowers/plans/YYYY-MM-DD-<feature>.md`), con encabezado fijo (Goal, Architecture, Tech Stack, Spec, **Global Constraints** con valores exactos copiados de la spec, **Review Focus** con los cinco modos de falla que la spec implica y ningún test cubre) y tareas que son «la unidad más chica que tiene su propio ciclo de test y merece un revisor». Cada paso es una acción con resultado comprobable: «escribe el test que falla» → «córrelo y confirma que falla» → «implementa lo mínimo» → «córrelo y confirma que pasa» → «commit»; cada paso trae el comando y la salida que significa que pasó. La regla de tamaño es explícita: un paso está bien cuando el implementador «puede escribir exactamente una cosa razonable». Y hay un antídoto contra el plan que reemplaza al código: un plan mucho más largo que la spec «es una transcripción del programa, no un plan».

Los **criterios de aceptación** son los tests del plan más una revisión de dos preguntas obligatorias por tarea: **cumplimiento de spec** (`Spec ✅/❌`) y **calidad del código**, ambas requeridas; la autorrevisión del implementador nunca reemplaza la revisión. El controlador corre además una revisión de toda la rama al final, con el modelo más capaz disponible. La parte humana: aprobar el diseño y el plan, y elegir el modo de ejecución (subagente por tarea, más caro y más exhaustivo, o inline con una sola revisión al final). El documento es inusualmente honesto sobre sus propios fracasos: guarda un **ledger** en archivo porque «la memoria no sobrevive a la compactación» y hay sesiones que re-despacharon tareas ya hechas; prohíbe al revisor dar por buenas cosas sin diff («never dispatch a task reviewer without a diff file»); y prohíbe al controlador prejuzgar hallazgos («si tu prompt dice 'no marques X', te estás ahorrando un loop de revisión»).

### 1.7 Gentle AI, de pasada

**[verificado]** (https://github.com/Gentleman-Programming/gentle-ai, `README.md`). Otro investigador lo cubre a fondo; aquí solo lo que aporta al tema.

Su tesis es «verificar le gana a generar». **ODD** (*Organic Driven Development*) mantiene chico lo chico: una tarea se ejecuta inline, sin subagentes ni documento, cuando se entiende, el riesgo está contenido y se puede retomar desde el diff; solo se vuelve «grande» cuando no se puede retomar así (varias sesiones, esperas externas, requisitos que no sobreviven a la compactación). El documento de la tarea grande **guarda la spec textual** y «cada handoff apunta a él en vez de parafrasearlo». **RDD** (*Receipt-Driven Development*) congela el candidato exacto antes de revisarlo, elige la profundidad por riesgo (pasivo / un lente / los cuatro: riesgo, resiliencia, legibilidad, fiabilidad), permite a lo más una corrección acotada y es informativo: commit, push y release siguen siendo del humano. Su regla de delegación es la más útil: se delega solo cuando puedes **nombrar la razón** — exploración, escritores en paralelo con superficie de edición disjunta, relevo de contexto, o verificador independiente (nunca el mismo modelo que escribió el cambio).

Su benchmark es de proveedor y n=1 **[cita del proveedor]**, pero el dato es pertinente: con la spec **pasada por referencia** el agente aprobó 26 de 26 chequeos ocultos; con handoffs parafraseados, 23 de 26 tras dos rondas.

---

## 2. Patrones comunes que de verdad mejoran la calidad

Lo que sigue no es «lo que todas hacen»: es lo que aparece en las fuentes junto con evidencia o con una razón explícita. Marco con **[fuerte]** lo que varias herramientas justifican y con **[débil]** lo que aparece pero sin evidencia pública.

1. **Especificar antes de codificar, y separar el «qué» del «cómo» [fuerte].** Spec Kit lo prohíbe en la plantilla; OpenSpec lo pide con `SHALL` y escenarios; Kiro usa EARS precisamente porque se traduce a tests. La razón práctica: un error de una frase en una spec se corrige gratis; el mismo error en 300 líneas de código ya no. Y el «cómo» se pudre: la spec sobrevive a un cambio de librería si no nombra la librería.

2. **Requisitos observables y con escenario que los ejerza [fuerte].** El filtro de OpenSpec («¿un tester que no vio el código puede decir si pasó?») y el de Kiro (`WHEN/THE SYSTEM SHALL`) son el mismo. Un requisito sin escenario es una intención; un escenario que repite el requisito con otras palabras no prueba nada. Y el caso que más rinde no es el feliz: es el que te molestaría ver roto.

3. **Tareas chicas, con rutas y verificación propias [fuerte].** Superpowers: un paso = una acción con resultado comprobable, y el plan trae el comando y la salida esperada. Spec Kit: rutas exactas y `[P]`/`[US1]`. BMAD: ~500 líneas por sesión de build. Task Master: `testStrategy` por tarea. La consecuencia es que un revisor puede **rechazar una tarea y aprobar la de al lado**, que es lo que permite avanzar sin revisar todo junto al final.

4. **«Definición de terminado» con evidencia, no con afirmación [fuerte].** Superpowers: «evidence over claims», el paso de verificación incluye la salida que significa que pasó. OpenSpec: `/verify` reporta completitud/corrección/coherencia. Spec Kit: `converge` hasta `Converged` y veredicto `verified/partial/failed` en bugs. La forma más fuerte que encontré es la de Kiro y los hooks: `AgentStop` puede devolver el agente a trabajar con una razón («compila y reporta los errores»), y `PostTaskExecution` corre justo después de cada tarea de la spec.

5. **Revisión independiente, y que el que implementa no se apruebe [fuerte].** El checklist de Spec Kit es *reviewer-owned* y el comando de implementación no puede tocar los marcadores. Superpowers exige una revisión por tarea con dos veredictos y prohíbe que el implementador despache a su propio revisor (lo llama defecto, no rigor). Gentle AI usa un «verificador independiente» para cambios de riesgo. No es desconfianza del agente: es que un agente que acaba de escribir el código comparte sus propios puntos ciegos.

6. **Memoria de decisiones en archivo, no en la conversación [fuerte].** Superpowers escribe un ledger con `Ruling: <qué decidí> — <por qué> — <qué cuesta si me equivoco>` porque la compactación borra el contexto. OpenSpec archiva el delta y actualiza la spec viva. Kiro tiene *steering* persistente y *Sync Files*. BMAD deja las decisiones en el ticket y marca las suposiciones. Gentle AI tiene Engram. El patrón: **lo que se decidió tiene que estar donde la próxima sesión lo lea**, no donde esta sesión lo recuerda.

7. **Proporcionalidad: el ceremonial se ajusta al riesgo [fuerte].** BMAD tiene Fast Lane; OpenSpec permite arreglar un typo con veinte segundos de revisión y advierte que el error más común no es un requisito mal escrito sino «un cambio que en realidad son tres cambios»; Kiro tiene Quick Spec; Gentle AI deja el trabajo chico inline. Lo contrario —spec, plan, tareas y checklist para un cambio de una línea— es cómo se abandona el método.

8. **Pasar el plan por referencia, no parafraseado [débil, con evidencia de proveedor].** Superpowers genera un archivo de *brief* por tarea y le dice al subagente «lee esto primero, son tus requisitos, con los valores exactos», y prohíbe pegarle el historial de las tareas anteriores. Gentle AI reporta que parafrasear handoffs pierde restricciones (13 chequeos fallando, 23/26 después de dos rondas). Aplica directo a `atic_delegate`, que recibe solo `text`.

9. **Un revisor que ve el diff exacto y congelado [débil].** Superpowers entrega el diff como archivo y con el `BASE` correcto (nunca `HEAD~1`, que trunca tareas de varios commits). Gentle AI congela el candidato antes de revisar para que la evidencia pertenezca a la versión exacta. Sin eso, la revisión se hace sobre «lo que el worktree parecía hace un rato».

10. **Trazabilidad requisito → tarea → test [débil].** Spec Kit etiqueta `[US1]`; OpenSpec exige que cada tarea mapee a un requisito y avisa si hay una tarea huérfana; BMAD numera requisitos en el ticket. Sirve para lo inverso también: si un requisito no tiene tarea, el plan está incompleto y nadie lo nota hasta el final.

Lo que **no** encontré como patrón de calidad, aunque se repita: los roles con nombre y personalidad (analista, PM, PO). BMAD los usa para enrutar conversación, no como control de calidad; nada en las fuentes sugiere que un «arquitecto llamado Winston» produzca mejores requisitos que una checklist.

---

## 3. Cómo se implementaría en Atic Code

Punto de partida real de Atic Code (todo **[verificado en el repo]**, ver `docs/DELEGACION_SUBAGENTES.md` y `apps/atic/src/code/delegate.rs`): `atic_delegate` abre una conversación hija **en la misma carpeta y espacio que el padre**, con el agente y modelo pedidos; el hijo **no ve la conversación del padre**, recibe solo `text`; el resultado vuelve como `<atic-subagent>` con `session`, `status` y `result`, recortado a 16.000 caracteres (`MAX_REPLY`), con `atic_read` para leer más; hay `atic_prompt`, `atic_cancel`, `atic_close`, `atic_permission`, `atic_list_agents/models`; profundidad máxima 2 y 4 hijos trabajando a la vez (30 en cola); el modo plan existe y un hijo en modo plan se abre en solo lectura; las skills se listan desde `.claude/skills` del proyecto y `~/.claude/skills` (`agent_menu.rs:223-257`); los hooks que existen hoy son los de Claude Code (`settings.json`) y los de las consolas, no un hook propio de Atic.

De ahí salen tres conclusiones de diseño: (a) como padre e hijo **comparten carpeta**, un brief escrito en un archivo es visible para ambos sin copiarlo, lo que habilita pasarlo por ruta; (b) como el resultado está topado a 16k, **la evidencia tiene que ser corta y explícita** (comando + código de salida + últimas líneas), no un volcado; (c) como los agentes son de cinco proveedores distintos, **lo que se implemente en el prompt funciona en todos, y lo que se implemente como hook solo en algunos**.

### 3.1 Modo especificación o plantilla de encargo para `atic_delegate` (S)

Es la pieza con mejor relación costo/beneficio y se puede hacer sin código. Dos partes:

- **Plantilla de encargo** (una skill `encargo`, en `.claude/skills/encargo/SKILL.md`, o un archivo `docs/ENCARGO.md` que el padre lee y completa) con siete campos fijos: *objetivo* (una frase), *contexto y rutas* (los archivos que importan, no «explora el repo»), *restricciones* (qué no tocar, qué patrón seguir, qué ya se descartó), *criterios de aceptación* (numerados, observables: «cuando X, el sistema hace Y»), *comandos de verificación* (el comando exacto y la salida que significa que pasó), *qué entregar* (reporte corto: archivos tocados, veredicto por criterio, comandos corridos con su resultado, qué quedó sin verificar) y *qué no hacer* (no delegar, no commitear, no instalar).
- **Regla de paso por ruta**: en vez de pegar el encargo largo en `text`, el padre escribe `docs/planes/<slug>/T<n>.md` y pasa la ruta, con la frase «lee esto primero, son tus requisitos, con los valores exactos». Aprovecha que comparten carpeta, evita que el padre cargue en su contexto lo que ya escribió, y deja el brief como artefacto revisable.

Además hay que tocar la guía de delegación (`DELEGATION_GUIDE`, `delegate.rs:38-52`), que hoy ya pide «el objetivo, las rutas que importan, lo que ya descartaste, las restricciones y qué debe entregar» **[verificado]**: agregarle «y los criterios de aceptación con su comando de verificación» y «el reporte debe traer la evidencia, no la afirmación». Costo: una página de texto y ~5 líneas de guía. Riesgo: bajo, es reversible.

### 3.2 Archivo de tareas por proyecto (S, con vista M)

Un archivo Markdown versionado por proyecto, `docs/planes/<slug>.md`, con tareas `- [ ] T1 …`, cada una con su criterio de aceptación entre paréntesis y, al cerrarse, la evidencia (`- [x] T1 … — \`cargo test …\` 12 passed`). No hace falta inventar formato: el repo ya usa `PLAN.md` y `docs/TAREAS_*.md` como convención.

- **S**: la convención y una sección en la skill `encargo` que obliga a crear/actualizar ese archivo antes de delegar la primera tarea, y a marcarlo **solo el padre** (nunca el hijo: si el hijo puede marcar, se cumple el punto 5 en contra).
- **M**: una vista que lea ese archivo y muestre las tareas en la ventana de agentes (reusando las tarjetas de subagentes) con estado y evidencia. Útil, pero no es lo que mejora la calidad: lo que la mejora es que el archivo exista y lo lea el próximo turno.

### 3.3 El padre comprueba antes de dar por bueno al hijo (M)

Hoy el padre recibe `result` y, si el hijo dice «listo, tests pasando», no tiene forma barata de saber si es cierto. Tres niveles, de menor a mayor costo:

- **S (prompt)**: en `DELEGATION_GUIDE`, exigir que al llegar el `<atic-subagent>` el padre (1) lea el diff (`git diff` o el panel de cambios), (2) corra él mismo los comandos de verificación del brief —no los del reporte del hijo—, (3) compare criterio por criterio y (4) si falta algo, delegue de nuevo con los hallazgos y las objeciones, sin arreglarlo él salvo que sea chico (la guía ya dice «los arreglos chicos que salgan de una revisión, hazlos tú» **[verificado]**).
- **M**: una herramienta `atic_verify` en `atic-mcp` que corra un comando en la carpeta de la conversación (o del hijo) y devuelva código de salida, duración y las últimas N líneas, con el mismo techo de permisos que ya existe. Así el padre no depende de que su agente sepa usar la shell, el resultado es corto y uniforme entre los cinco agentes, y queda como evidencia en la tarjeta. Ojo con el caso real de este repo: compilar la pill toma 4–10 minutos, así que los comandos de verificación tienen que ser baratos y nombrados en el brief (tests con filtro, `cargo check` acotado), no «corre todo».
- **L**: un *gate* automático al cerrar el hijo, que corra el comando configurado y no deje marcar la tarea como hecha si falla. Es lo que hace Kiro con `PostTaskExecution` y `AgentStop` con `decision: "block"`, pero en Atic choca con que los hooks de hoy son de cada agente (Claude `settings.json`) y Codex/Cursor/Grok no comparten ese mecanismo **[verificado parcial: los hooks de Atic son de consolas; los de Claude, de `settings.json`]**. Hacerlo bien requiere hub + configuración + UI, y solo lo justificaría evidencia de que los autorreportes fallan seguido.

### 3.4 Revisor independiente (S, con automatización M)

Un segundo `atic_delegate` a **otro proveedor** (por ejemplo, el padre en Claude y el revisor en Codex) con tres insumos: el brief de la tarea, el diff exacto entre el `BASE` anotado antes de despachar y `HEAD` (no `HEAD~1`), y los criterios de aceptación copiados textuales. El encargo pide un veredicto doble —cumplimiento de spec y calidad— con hallazgos en `archivo:línea` y severidad, y prohíbe arreglar nada: solo reportar. La guía de Atic ya dice que cada revisión nueva es un `atic_delegate` nuevo con los hallazgos y las objeciones **[verificado]**, así que la parte de prompt es casi gratis; lo que falta es que el padre **no pueda** saltarse el paso. Automatizarlo (que el hub ofrezca «revisar» al cerrar un hijo, con el diff ya empaquetado) es M.

### 3.5 Memoria de decisiones (S)

`docs/decisiones.md` con una línea por decisión aceptada: fecha, decisión, por qué, qué cuesta si estaba mal, y enlace al plan. Lo escribe el padre al cerrar una tarea o una revisión; los briefs lo citan en «contexto». Es el patrón que Superpowers necesita para sobrevivir a la compactación y el que OpenSpec resuelve archivando deltas, en la versión mínima que cabe en Atic sin tocar código.

### 3.6 Orden recomendado y tamaño

| Pieza | Tamaño | Qué toca | Por qué en ese orden |
|---|---|---|---|
| Plantilla de encargo + guía | S | texto (skill y `delegate.rs`) | Cero riesgo, se prueba en un día y mejora todos los hijos |
| Archivo de tareas + decisiones | S | convención | Da memoria entre sesiones; sin esto, el resto se pierde |
| Revisor independiente | S (prompt) / M (UI) | texto / hub | Ataca el autoengaño, que es el riesgo central |
| Modo especificación (spec → aprobar → tareas) | M | skill + tarjeta de aprobación (reusa modo plan) | Necesita que el humano apruebe; sin eso es ceremonia |
| `atic_verify` (comando + evidencia) | M | `atic-mcp` + hub | Convierte «dice que pasó» en «pasó» |
| Gate automático al cerrar hijo | L | hub + config + UI | Solo si los datos muestran que hace falta |

**Cómo lo probaría, honestamente:** tres tareas de dificultad parecida, una sin brief, una con brief de siete campos, una con brief más revisor independiente; medir reprocesos (cuántas veces hubo que re-delegar) y tiempo total, no impresiones. No lo medí: es una propuesta, no un resultado.

---

## 4. Riesgos y qué no conviene copiar

1. **Burocracia que frena.** El riesgo más mencionado, y por las propias herramientas: OpenSpec dice que Spec Kit tiene «rigid phase gates» y demasiado Markdown **[cita del proveedor]**; Kiro inventó Quick Spec porque el flujo con aprobaciones «se sentía demasiado pesado»; BMAD tiene Fast Lane. Un «modo especificación» obligatorio en Atic para cambiar un texto sería el fracaso más probable de esta propuesta. Mitigación: el modo se activa por tamaño y riesgo, y el caso chico va directo.

2. **Especificaciones que se desactualizan.** Es el problema que el SDD dice resolver y que en la práctica todas parchean: Kiro tiene *Sync Files* para marcar tareas ya hechas y recomienda «actualizar requisitos → actualizar diseño → sincronizar»; OpenSpec archiva deltas para que la spec viva no derive; Spec Kit habla de «living specs» pero su propio README enlaza un blog sobre el tema, señal de que no está resuelto. En Atic, un `docs/planes/` que nadie actualiza es peor que no tenerlo: la próxima sesión lo trata como verdad. Mitigación: una spec por cambio (no una spec gigante del proyecto), archivarla al cerrar, y que el padre sea el único que la edita.

3. **Agentes que cumplen la letra y no el espíritu.** Es el riesgo central cuando el criterio es una checklist: el agente marca casillas sin que el comportamiento sea correcto. Los antídotos que vi funcionar en las fuentes son tres y ninguno es «pedirle que sea cuidadoso»: **evidencia ejecutable** en vez de afirmación, **revisor distinto del implementador** y **criterios que un tercero pueda comprobar** («un tester que no vio el código»). El cuarto, más sutil: el checklist no lo marca quien implementa (Spec Kit).

4. **Confianza en el autorreporte.** Superpowers lo dice sin rodeos: la autorrevisión del implementador no reemplaza la revisión, y el revisor no debe volver a correr los tests que el implementador ya corrió **en el mismo código**. La combinación correcta es: el implementador corre y reporta; el revisor confía en esa evidencia *del mismo diff*; el padre corre una verificación independiente y barata. Si el padre no corre nada, el flujo es teatro.

5. **Handoffs parafraseados.** Pegar un resumen del plan en `text` pierde restricciones y valores exactos; Gentle AI lo mide y Superpowers lo prohíbe explícitamente. En Atic es fácil de evitar porque comparten carpeta: pasa la ruta.

6. **Contexto que se come el presupuesto.** Task Master trae 36 herramientas MCP y ~21.000 tokens por defecto; por eso ofrece modos reducidos. Superpowers documenta un despacho real de 42k caracteres donde «99% era historial pegado». En Atic, cada instrucción extra en `DELEGATION_GUIDE` se paga en todas las conversaciones: la plantilla de encargo debe vivir en una skill que se carga cuando se usa, no en la guía permanente.

7. **Paralelismo sin puerta de revisión.** Kiro corre tareas independientes en olas y Spec Kit marca `[P]`; está bien para throughput, pero si las tareas se ejecutan en paralelo y la revisión es al final, el costo del error se multiplica. Superpowers advierte lo contrario: «nunca despaches varios implementadores en paralelo» por conflictos. En Atic, con hijos en la misma carpeta **[verificado]**, el paralelismo de escritura es especialmente riesgoso (otro investigador cubre el aislamiento por worktree).

8. **Qué no conviene copiar, concretamente:** (a) la constitución de nueve artículos como *gate* obligatorio, incluido el TDD no negociable, cuando el proyecto no tiene un test que corra en segundos; (b) los roles con nombre y personalidad como si fueran control de calidad; (c) el requisito de instalar un CLI de Python o Node para empezar (Spec Kit, BMAD, Task Master): Atic ya tiene el agente y las skills; (d) el «run all tasks» sin revisión intermedia; (e) copiar el formato completo de `tasks.md` de Spec Kit (fases, `[P]`, `[US1]`, dependencias, estrategia de entrega) para un cambio de tres archivos.

---

## 5. Lo no verificado

- **No instalé ni ejecuté ninguna herramienta.** Todo lo anterior viene de README, docs y plantillas. No vi un flujo completo funcionando, no medí tiempos ni calidad, y no probé ninguna en Windows ni macOS.
- **Spec Kit tiene dos historias conviviendo.** `spec-driven.md` describe comandos con punto (`/speckit.specify`), la constitución de nueve artículos y las plantillas con `[NEEDS CLARIFICATION]`; el `README.md` actual usa guiones (`/speckit-specify`), skills, extensiones, presets, bundles y workflows. No verifiqué cuál está deprecada ni desde qué versión; los artefactos que cito están en `templates/` de `main` y coinciden con `spec-driven.md`. La semántica exacta de `converge` (qué cuenta como `Converged`) solo la leí en una frase del README.
- **Kiro**: no leí la página de *Correctness* (solo sé que existe y que es property-based, por la tabla de `/docs/specs.md` ni la de `analyze-requirements`); no verifiqué qué modelos ni superficies soportan cada hook (la tabla marca IDE/CLI/Web/Mobile y hay diferencias por versión de CLI); no comprobé el costo real de *Analyze Requirements* («minutos») ni si entra en el plan gratuito. Las cinco aprobaciones formales de BMAD en organizaciones las leí mencionadas, no documentadas.
- **Task Master cambió de piel**: el repo es `claude-task-master` pero la doc y la marca ahora son «Taskmaster» de Hamster (`tryhamster.com`), y el README apunta casi todo allá. No verifiqué si el paquete npm y el MCP siguen siendo los mismos, ni la página de «Loop» o «TDD Workflow». La licencia con cláusula Commons la leí en el badge y el texto del README, no en el archivo `LICENSE` completo.
- **Superpowers**: no leí el repo de evals (`superpowers-evals`) ni los templates `implementer-prompt.md`, `task-reviewer-prompt.md`, `references/fix-loop.md`; lo que digo de la revisión sale de `SKILL.md`. No verifiqué si el «subagent-driven» funciona igual en OpenCode que en Claude Code.
- **BMAD**: no leí el árbol de tickets en detalle (`reference/ticket-tree/`), ni cómo se comporta `bmad-build-auto`, ni el contenido de un ticket real. La cifra de ~500 líneas por sesión es una guía de la doc, no un límite medido.
- **Gentle AI**: el benchmark de spec por referencia (26/26 vs 23/26) es del proveedor, n=1, en su propio harness; no lo reproduje. No leí `docs/usage.md` ni `docs/review-integration.md`, así que el detalle de ODD/RDD viene del README.
- **Atic Code**: verifiqué en el repo que las skills se listan desde `.claude/skills` y `~/.claude/skills`, pero **no** que Codex, Cursor, OpenCode o Grok las carguen o las respeten: el menú las muestra; si el agente ACP las invoca con `/nombre` o las ignora, no lo probé. Tampoco verifiqué si un hijo abierto en modo plan puede escribir el archivo de tareas (debería poder, si el padre se lo pide, pero el modo plan es solo lectura **[verificado parcial]**). Los tamaños S/M/L son mi estimación, no una medición.
- **Lo que no busqué**: adopción real, estrellas, issues, casos de equipos, comparaciones de costo. Y no busqué alternativas fuera de la lista pedida (salvo Gentle AI de pasada), así que puede haber herramientas mejores que no aparecen.

---

## Anexo: fuentes leídas

| Fuente | URL | Qué confirmé |
|---|---|---|
| Spec Kit README | https://github.com/github/spec-kit | Flujo de skills, extensiones bug/assess, `converge`, veredictos |
| Spec Kit metodología | https://raw.githubusercontent.com/github/spec-kit/main/spec-driven.md | Principios, plantillas, gates, constitución |
| Spec Kit plantillas | `templates/{spec,plan,tasks,checklist,constitution}-template.md` | Campos, `[P]`/`[US1]`, Independent Test, checklist reviewer-owned |
| OpenSpec README | https://github.com/Fission-AI/OpenSpec | Flujo propose/apply/archive, artefactos, stores beta |
| OpenSpec writing-specs | https://raw.githubusercontent.com/Fission-AI/OpenSpec/main/docs/writing-specs.md | `SHALL`, escenarios, deltas, tamaño de cambio |
| OpenSpec reviewing-changes | https://raw.githubusercontent.com/Fission-AI/OpenSpec/main/docs/reviewing-changes.md | Dos reviews, `/verify`, tres dimensiones, severidades |
| Kiro specs | https://kiro.dev/docs/specs.md | Tres archivos, olas de ejecución, tipos de spec |
| Kiro feature specs | https://kiro.dev/docs/specs/feature-specs.md | Requirements-first / design-first, EARS |
| Kiro best practices | https://kiro.dev/docs/specs/best-practices.md | Quick Spec vs estándar, Sync Files, bugfix, `#spec` |
| Kiro steering | https://kiro.dev/docs/steering.md | `.kiro/steering`, modos de inclusión, AGENTS.md |
| Kiro hooks | https://kiro.dev/docs/hooks.md y `/docs/hooks/types.md` | JSON, `PreToolUse` código 2, `AgentStop` block, `Pre/PostTaskExecution` |
| BMAD README | https://github.com/bmad-code-org/BMAD-METHOD | v7, Fast Lane/Full Depth, módulos, MIT |
| BMAD cómo funciona | https://docs.bmad-method.org/start/how-bmad-works/ | Cuatro etapas, ticket = spec, `built` vs `done`, tamaños |
| Task Master README | https://github.com/eyaltoledano/claude-task-master | MCP/CLI, 36 herramientas, licencia, proveedores |
| Task Master estructura | https://tryhamster.com/docs/taskmaster/capabilities/task-structure | Campos, `testStrategy`, metadata |
| Superpowers README | https://github.com/obra/superpowers | Flujo de skills, subagent-driven, filosofía |
| Superpowers writing-plans | `skills/writing-plans/SKILL.md` | Encabezado, tamaño de paso, autoevaluación |
| Superpowers subagent-driven | `skills/subagent-driven-development/SKILL.md` | Revisión por tarea, ledger, diff con BASE, modelo por rol |
| Gentle AI README | https://github.com/Gentleman-Programming/gentle-ai | ODD, RDD, razones para delegar, spec por referencia |
| Repo Atic | `docs/DELEGACION_SUBAGENTES.md`, `apps/atic/src/code/{delegate,agent_menu,permissions}.rs` | Límites, `<atic-subagent>`, skills locales, modo plan |
