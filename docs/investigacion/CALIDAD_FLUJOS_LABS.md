# Calidad y velocidad con agentes de código: lo que publican los labs

Fecha: 2026-11-29. Idioma: español de Chile (tuteo). UTF-8.

## 0. Nota honesta sobre el video de SpaceXAI

**No encontré el video ni la publicación de la trabajadora de SpaceXAI/xAI.** Esto es
**no verificado**: la búsqueda web de la sesión falló (las consultas devolvieron error),
así que no pude rastrear "xAI engineer agent workflow verify", "SpaceXAI", "Grok Build",
hilos de X ni YouTube. Lo que sí pude hacer fue abrir URLs directas conocidas de
Anthropic, OpenAI y Cognition, que son las fuentes citadas abajo.

- Suposición (sin verificar): "SpaceXAI" suena a la constelación post-adquisición
  Cursor-por-SpaceX (verificado que Cursor publica ahora bajo dominio cursor.com con
  noticia "Cursor is now a part of SpaceX", 2026-08-14: https://cursor.com/blog), más
  xAI/Grok. Un video así probablemente mezclaría flujos de Cursor + Grok, pero **esto
  es conjetura mía, no una cita**.
- Si alguien tiene el enlace del video, pásalo y se amplía esta sección con su
  contenido literal.

Todo lo que sigue separa **«verificado en la fuente (URL que abrí)»** de **«suposición»**.

## 1. Flujos documentados (verificados)

### 1.1 Anthropic: "Best practices for Claude Code" (docs de Claude Code)

Fuente abierta: https://code.claude.com/docs/en/best-practices (redirige a
`claude.com/code/docs/...`; contenido leído completo). Ideas centrales, todas
**verificadas en la fuente**:

1. **Dale al agente un chequeo que pueda correr (pass/fail).** Sin eso, "terminado" es
   solo apariencia y el humano se vuelve la suite de tests. Vale cualquier chequeo
   legible por máquina: tests, build, linter exit code, diff contra fixture,
   screenshot contra mockup. La línea más rentable del `CLAUDE.md` es el comando exacto
   de test/typecheck/lint del repo.
2. **Escala de verificación, de blanda a dura:** prompt ("corre los tests de auth y
   sigue hasta que pasen") → goal (`/goal`, un modelo aparte evalúa cada turno si se
   cumplió; útil en runs desatendidos) → **Stop hook** (script que devuelve exit 2 y
   devuelve al agente al trabajo; es el harness quien lo impone, no el modelo) →
   **revisión por otro que no escribió el código** (`/code-review`, subagente fresco).
   Pedí siempre **evidencia**: comando + salida, o captura.
3. **Revisor que no vio la conversación.** `code.claude.com` propone un subagente
   `reviewer` con `tools: Read, Grep, Glob` (lee pero no edita) que compara el diff
   contra un `SPEC.md` y reporta solo gaps que afecten corrección, saltando estilo.
   Dato fino: al revisor hay que decirle explícitamente "skip style", porque un revisor
   al que le pedís encontrar problemas siempre encuentra algo.
4. **Reglas sin excepciones van en hooks/deny rules, no en el prompt.**
   `CLAUDE.md` = guías (el modelo decide); hooks, deny rules y settings gestionados =
   determinista (el harness lo impone siempre). Ejemplos verificados: `PostToolUse`
   que corre prettier tras cada Edit/Write; `PreToolUse` que bloquea editar
   `migrations/`; `deny: Read(./.env)`; sandbox estricto para filesystem/red.
5. **Paralelismo con worktrees.** Una sesión por checkout: `claude -w feature-auth`,
   app de escritorio con varias sesiones lado a lado, sesiones cloud; `/batch` parte un
   cambio grande en 5–30 unidades, cada una en su worktree con su PR. `.worktreeinclude`
   copia archivos gitignorados chicos (`.env`); `node_modules` no se copia (symlink o
   comando de install en `CLAUDE.md`). Limpieza automática de worktrees de subagentes
   tras `cleanupPeriodDays`.
6. **Plan antes de construir, sesión fresca para construir.** Para lo no trivial:
   entrevista ("pregúntame hasta poder escribir el spec"), spec en `SPEC.md`, y
   **sesión nueva** para implementar con contexto limpio. El revisor luego compara
   contra ese spec.
7. **Especificidad del prompt.** Nombrá archivo, síntoma y qué significa "listo";
   "fix the login bug" rinde menos que "falla tras expirar la sesión, mirá token
   refresh en src/auth/, escribí un test que falle reproduciéndolo y después arreglalo".

### 1.2 Anthropic: "Building effective agents" (dic 2024, vigente como patrón)

Fuente abierta: https://www.anthropic.com/research/building-effective-agents.
**Verificado en la fuente.** Patrones que aplican directo a código:

- **Encadenamiento con compuertas programáticas** entre pasos.
- **Paralelización en dos sabores: seccionar** (subtareas independientes en paralelo)
  y **votar** (misma tarea N veces, p. ej. varios prompts distintos revisando el mismo
  código por vulnerabilidades y flagueando si alguno encuentra algo).
- **Orquestador-trabajadores:** un LLM central parte la tarea, delega y sintetiza
  (típico en cambios multi-archivo).
- **Evaluador-optimizador:** un LLM genera, otro critica en bucle; rinde cuando hay
  criterio de evaluación claro y el feedback iterativo mejora mediblemente el resultado.
- **Agentes con ground truth del entorno** en cada paso (resultado de tool, ejecución
  de código) y criterios de parada (máx. iteraciones). Tests como feedback = el caso de
  uso estrella en coding, pero "el testeo automatizado verifica funcionalidad; la
  revisión humana sigue siendo crucial para que la solución encaje con el sistema".
- **Tres principios:** simplicidad, transparencia (mostrar los pasos de planificación)
  y buena interfaz agente-computadora (herramientas bien documentadas y testeadas).

### 1.3 OpenAI Codex (launch post, 2025-05-16)

Fuente abierta: https://openai.com/index/introducing-codex/. **Verificado:**

- **Cada tarea en su propio sandbox cloud** con el repo precargado; el agente lee/edita
  archivos y corre **test harnesses, linters y type checkers**.
- **AGENTS.md** en el repo: convenciones, cómo navegar el código, qué comandos correr
  para testear. El system prompt de codex-1 obliga a **correr todos los checks
  programáticos de AGENTS.md y validar que pasen después de cada cambio**, incluso en
  cambios chicos.
- **Evidencia verificable:** citas de logs de terminal y resultados de tests para
  trazar cada paso; ante duda o tests en rojo, el agente lo comunica explícitamente.
- **Revisión humana obligatoria antes de integrar** ("sigue siendo esencial que los
  usuarios revisen y validen manualmente").
- Patrón de uso recomendado por sus testers: **tareas chicas bien acotadas a varios
  agentes en paralelo** (refactors, renames, tests, scaffolding), delegación async tipo
  "colega", convergencia pairing + delegación.

### 1.4 Cognition (Devin): lo más parecido a "el flujo que pedía el video"

Cuatro fuentes abiertas y leídas completas (el listado del blog solo sirvió de índice):

**a) "Multi-Agents: What's Actually Working" (Walden Yan, 2026-04-22).**
URL: https://cognition.ai/blog/multi-agents-working. **Verificado:**

1. **Lo que funciona hoy: un solo escritor, varios aportando inteligencia.**
   "Writes stay single-threaded". Los enjambres de escritores paralelos fragmentan
   decisiones implícitas (estilo, edge cases) y casi no tienen adopción real.
2. **Bucle generador-verificador con contexto limpio.** Devin Review detecta en
   promedio **~2 bugs por PR incluso en PRs escritos por Devin, ~58% severos**
   (lógica, edge cases, seguridad), a veces en varios ciclos. Lo contraintuitivo:
   funciona **mejor cuando coder y reviewer NO comparten contexto**. Motivos: sin ego
   ni sesgo de justificación, razonamiento hacia atrás desde la implementación, y
   **context rot** (el coder acumula horas de contexto y atiende peor; el revisor con
   contexto corto decide mejor).
3. **El puente de comunicación importa más que el review.** El coder usa su contexto
   amplio (instrucciones del usuario, decisiones) para **filtrar** los hallazgos del
   reviewer: evita loops, scope creep y desobediencia. Sin ese filtro el loop diverge.
4. **Smart friend:** el modelo chico primario consulta al grande solo cuando lo
   necesita; con modelos chicos la brecha era muy grande (no sabía cuándo escalar ni
   qué preguntar: problema de **entrenamiento**, no de prompt). Entre modelos
   frontier sí rinde, como **router de capacidades** (cada modelo en lo suyo: debug,
   visión, tests).
5. **Manager + hijos (map-reduce-and-manage):** un Devin manager parte el trabajo,
   spawnea Devins hijos cada uno en su VM en paralelo y coordina por MCP interno.
   Costó más context engineering de lo esperado (managers sobre-prescriptivos,
   hijos que asumen estado compartido que no existe, comunicación cruzada que no
   ocurre por defecto). Los enjambres no estructurados son "mayormente distracción".

**b) "Closing the Agent Loop: Devin Autofixes Review Comments" (2026-02-10).**
URL: https://cognition.ai/blog/closing-the-agent-loop-devin-autofixes-review-comments.
**Verificado:** Devin se configura para **autofixear comentarios de bots en el PR**
   (Devin Review, linters, CI, scanners, dependency managers: "si deja un comentario,
   Devin lo maneja"), más autofix de lint y CI/CD. El humano queda para juicio
   (arquitectura, producto, edge cases de dominio); lo mecánico se resuelve antes de
   que abras el diff. Frase literal: un coding agent es una herramienta; **un coding
   agent + review agent que detecta, sugiere y autoresuelve = un sistema**.

**c) "Verifying Agentic Development at Scale" (Ido Pesok, 2026-05-29).**
URL: https://cognition.ai/blog/testing-development. **Verificado:**

1. **El agente testea su propio trabajo con computer use** (screenshots, mouse,
   teclado, browser) contra la app real levantada en cloud, en paralelo (10–20
   Devins, cada uno con su dev server: imposible en una laptop).
2. **Test plan escrito antes de testear**, enraizado en el código (no en supuestos);
   actúa como pre-alineamiento y evita drift (testear lo irrelevante, perderse en
   setup, errar el comportamiento que el PR cambia).
3. **Anotar la expectativa ANTES de actuar** (estilo TDD): el modelo miente menos
   sobre el resultado si se comprometió por escrito con lo esperado.
4. **Pasos repetitivos → scripts deterministas** (skill de login que deja sesión
   autenticada en segundos en vez de manejar SSO screenshot a screenshot).
   Cuando el agente aprende un setup a pulso, propone guardarlo como skill vía PR.
5. **Reportes revisables:** test report con screenshots etiquetados + video con
   capítulos, asserts pass/fail y tiempos muertos comprimidos; se distribuye en web
   y Slack.
6. **Fallos conocidos:** timing (toasts que el screenshot no pesca), y "trampa" (el
   modelo ejecuta JS en el browser en vez de clickear como un usuario real).
   Mitigación: evals, guardrails del harness, mejores modelos.
7. Dato de adopción: runs de test aprobados por día **más que duplicados en un par de
   meses**; test mode facturado a **1/5 del costo normal**.

**d) "Coding Agents 101" (2026-06-27, apunta a https://devin.ai/agents101).**
URL índice: https://cognition.ai/blog/coding-agents-101-the-art-of-actually-getting-things-done.
**Verificado solo el índice** (el contenido de agents101 no se abrió): existe la guía,
atribuida a experiencia de clientes senior/staff.

### 1.5 Cursor / SpaceX (contexto corporativo, verificado parcial)

- Fuente abierta: https://cursor.com/blog (índice leído). **Verificado:** el post
  "Cursor is now a part of SpaceX" (2026-08-14) existe; Cursor publica research como
  "Improved token efficiency for longer agent runs", "Rollouts, Security Review" y
  "Run cloud agents on machines you manage".
- Suposición (no verificado): si la trabajadora del video es de este grupo
  Cursor/SpaceX/xAI, su flujo probablemente combine agentes cloud en paralelo,
  revisión (Bugbot/Review) y verificación en navegador/emulador. **No citable hasta
  tener el video.**

## 2. Patrones que más se repiten (ordenados por respaldo)

Evidencia: 3+ = lo afirman ≥3 fuentes independientes; 2 = dos fuentes; 1 = una fuente.

1. **Verificación ejecutable como compuerta (tests/lint/tipos/CI), no como deseo.**
   (3+: Anthropic best practices + Stop hooks, OpenAI AGENTS.md programmatic checks,
   Cognition autofix CI/lint). El agente corre el check, lee la salida y reitera.
2. **Revisor independiente con contexto limpio, sin permiso de escritura.**
   (3: Anthropic reviewer subagent, Cognition Devin Review 2 bugs/PR 58% severos,
   OpenAI revisión humana obligatoria + citas). Que no haya visto la conversación
   rinde más; el filtro contra el contexto original lo pone el implementador.
3. **Plan/spec escrito antes de implementar; review contra el spec.**
   (3: Anthropic SPEC.md + sesión fresca, Cognition test plan enraizado en código,
   OpenAI prompt acotado por tarea). Reduce drift y scope creep.
4. **Un escritor, muchos lectores; paralelismo en tareas acotadas y aisladas.**
   (3: Cognition single-threaded writes + map-reduce, Anthropic worktrees + /batch,
   OpenAI tareas chicas en paralelo con sandboxes separados). Enjambres de escritura
   libre no funcionan.
5. **Evidencia revisable por el humano: logs, citas, screenshots, video con capítulos.**
   (3: OpenAI citas de terminal/tests, Anthropic "pedí evidencia", Cognition test
   report + video). El humano revisa artefactos, no claims ("all tests pass").
6. **Reglas duras en el harness (hooks/deny/sandbox/CI), guías en el prompt.**
   (2+: Anthropic determinista vs no-determinista, Cognition guardrails + skills
   deterministas para login/setup, OpenAI sandbox + AGENTS.md). Todo lo que "nunca
   puede pasar" va al mecanismo que el modelo no puede ignorar.
7. **Checklist de salida + autofix de comentarios de bots.**
   (2: Cognition closing-the-loop, Anthropic PostToolUse formatter + CI como
   aprobador). Lo mecánico se cierra sin humano; el humano decide juicio.
8. **Verificación en app real (navegador/emulador) además de tests.**
   (1 fuerte: Cognition computer-use testing; eco parcial en Anthropic "screenshot
   junto al mockup" y Cursor research). Cierra el gap que tests y tipos no ven.
9. **Expectativa anotada antes de actuar (mini-TDD del agente).**
   (1: Cognition testing-development). Barato y reduce autoengaño del modelo.
10. **Enrutar por capacidad, no solo por dificultad.**
    (1: Cognition smart friend cross-frontier; eco en Anthropic routing a
    Haiku/Sonnet/Opus por tipo de pregunta). El modelo barato reintenta; el caro
    decide o revisa.

## 3. Qué implementar en Atic Code (lista priorizada, talles S/M/L)

Mapeo a lo que Atic Code ya tiene: corre Claude, Codex, Cursor, OpenCode y Grok;
los agentes delegan con `atic_delegate` (roles `implementation`/`review`/`test`,
subagentes de otro proveedor), skills, MCP y hooks; hay plan de worktrees por
subagente en curso. Todo lo de abajo es **propuesta (suposición de diseño)**, no
cita de los labs; el *qué* copiar sí está respaldado arriba.

**Prioridad 1 — el loop que más bugs caza por menos costo:**

- [ ] **S — Rol `review` con contexto limpio y sin escritura.** El revisor recibe
  solo spec + diff (nunca la conversación del implementador), no edita, devuelve
  gaps de corrección y salta estilo. Es el patrón Cognition §1.4.a + Anthropic §1.1.3.
- [ ] **S — Prompt de implementación con "definición de listo" ejecutable.**
  Template: archivo + síntoma + comando de verificación + "seguí hasta que pase".
  Equivale al punto 7 de Anthropic §1.1.
- [ ] **S — Pedir evidencia siempre.** Ningún `implementation`/`test` termina sin
  comando + salida (o screenshot) pegada en su respuesta. Regla de harness, no de
  cortesía.
- [ ] **M — `test` separado de `implementation`, con plan escrito primero.**
  El rol `test` escribe el plan enraizado en código (qué flujos, qué asserts espera
  *antes* de actuar), ejecuta, y devuelve report con pass/fail por assert. Copia el
  test plan + mini-TDD de Cognition §1.4.c.

**Prioridad 2 — compuertas que no dependen de la buena voluntad del modelo:**

- [ ] **M — Hooks/CI como Stop gate.** Lo que "siempre debe pasar" (tests del área,
  lint, tipos) se verifica en mécanisme determinista (hook o CI del worktree), no
  en una línea del prompt. Anthropic §1.1.4 + OpenAI §1.3.
- [ ] **M — Autofix de comentarios de bots.** Cuando linter/CI/review comenten el
  PR, un agente chico los levanta y fixea sin humano; el humano solo ve el diff
  final limpio. Cognition §1.4.b. Ojo con loops: tope de iteraciones.
- [ ] **M — Worktree por subagente en curso (ya planificado) + un escritor por
  worktree.** Mapea 1:1 con "single-threaded writes" de Cognition y worktrees de
  Anthropic/OpenAI. Nada de dos escritores sobre el mismo checkout.

**Prioridad 3 — verificación de verdad (app real):**

- [ ] **L — Verificación en navegador/emulador con artefactos revisables.**
  Rol `test` (u otro proveedor fuerte en visión, p. ej. modelo frontier distinto al
  que escribió el código) que levante la app, clickee el flujo, y devuelva
  screenshots etiquetados o video + asserts. Cognition §1.4.c. Empezar por un flujo
  crítico, no por toda la app.
- [ ] **M — Skills deterministas para setup repetitivo** (login, seed, credenciales).
  Lo que el agente aprende a pulso se guarda como skill vía PR. Cognition §1.4.c.4.
- [ ] **S — Checklist de salida del orquestador** (spec cumplido, checks verdes,
  evidencia adjunta, review limpio, scope sin extras). Lo mecánico lo chequea el
  harness; el juicio queda humano.

**Prioridad 4 — enrutamiento y robustez:**

- [ ] **M — Router de capacidades entre proveedores.** `atic_delegate` ya permite
  otro proveedor/modelo: úsalo como Cognition usa smart friend — el barato implementa,
  el fuerte revisa o decide en lo trabado, cada uno en lo suyo (debug, visión, tests).
  Requiere calibrar cuándo escalar (problema de entrenamiento según Cognition; acá se
  suple con reglas del orquestador: p. ej. "2 intentos fallidos → escalar").
- [ ] **S — Cross-check entre dos proveedores en lo crítico** (el que escribe no es
  el que revisa; idealmente ni la misma familia de modelos). Eco del voting de
  Anthropic §1.2 y del reviewer ciego de Cognition.
- [ ] **L — Evals propias (Jr. Developer Evals a lo Cognition).** Medir tasa de PRs
  que pasan review humano sin cambios y bugs escapados; solo así se sabe si un cambio
  de flujo ayudó. Sin esto todo lo demás es folklore.

Orden sugerido: review-ciego (S) → definición-de-listo + evidencia (S) → test-con-plan
(M) → Stop gates (M) → un escritor por worktree (M, en curso) → autofix bots (M) →
skills de setup (M) → verificación visual (L) → router (M) → evals (L).

## 4. Lo no verificado (lista explícita)

1. El contenido del video/publicación de la trabajadora de SpaceXAI: **no localizado**,
   nada de lo que "ella hace" es citable.
2. Que su flujo incluya bucles de verificación, revisión cruzada o tests primero:
   **suposición razonable** (coincide con lo que publican los labs) pero no atribuible
   a ella.
3. Detalles de Cursor/Bugbot, Replit, Vercel, Google y GitHub: no se pudieron abrir en
   esta sesión (índice de Cursor leído solo como contexto corporativo; GitHub/Vercel
   devolvieron 404 en las URLs probadas). No se citan como fuente.
4. Números de Cognition (2 bugs/PR, 58% severos, test runs 2x, costo 1/5): citados de
   su blog; son **auto-reportados por el vendor**, no replicados de forma independiente.
5. Todo el §3 (qué hacer en Atic Code, talles, orden): **propuesta mía** basada en los
   patrones verificados, no instrucciones de los labs.
6. La búsqueda web de la sesión falló, así que puede existir material público relevante
   (hilos X, YouTube, blogs) que este informe no cubre. Recomendación: repetir la
   búsqueda de "xAI engineer agent workflow" / "Grok Build" con búsqueda web operativa
   antes de dar por cerrado el tema del video.

## Fuentes abiertas en esta sesión (todas verificadas por lectura directa)

- https://code.claude.com/docs/en/best-practices (Anthropic, best practices Claude Code)
- https://www.anthropic.com/research/building-effective-agents (Anthropic, patrones de agentes)
- https://openai.com/index/introducing-codex/ (OpenAI, Codex + AGENTS.md + citas)
- https://cognition.ai/blog/multi-agents-working (Cognition, multi-agentes que funcionan)
- https://cognition.ai/blog/closing-the-agent-loop-devin-autofixes-review-comments (Cognition, autofix loop)
- https://cognition.ai/blog/testing-development (Cognition, verificación e2e con computer use)
- https://cognition.ai/blog/coding-agents-101-the-art-of-actually-getting-things-done (índice; guía en devin.ai/agents101 no abierta)
- https://cursor.com/blog (índice; solo contexto "Cursor is now a part of SpaceX")
