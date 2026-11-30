# Calidad de los agentes en Atic Code: plan

Estado al 2026-11-29. Es un plan: no hay código de esto escrito. Junta seis
investigaciones de solo lectura (en `docs/investigacion/CALIDAD_*.md`) y dos
videos que pasó el usuario (resúmenes que él entregó; no se vieron los videos ni
se verificaron sus cifras).

## Principio: sirve a todos, no solo a Atic

Atic y Atic Code son públicos. Todo lo de este plan se diseña para cualquier
usuario y cualquier proyecto (web, escritorio, móvil, backend, librerías, en
cualquier lenguaje). Reglas:

- Nada depende de la pill, de GPUI ni de Rust. Lo propio de nuestro repo
  (`PILL_*`, `scope_m3`, `AGENTS.md` de Atic) es una configuración de
  ejemplo, nunca un supuesto del código.
- Cada proyecto declara lo suyo en `.atic/checks.json`: cómo se prueba, cómo
  se compila y cómo se arranca. Atic autodetecta lo común y no inventa lo demás.
- Si un tipo de proyecto no tiene nada que ver con una pieza (una API no tiene
  captura), la pieza se apaga sola en vez de fallar.
- Nuestro repo es el primer caso de prueba, no la especificación.

## Qué queremos

Que cuando varios agentes trabajan en paralelo (con worktrees por subagente, ver
`PLAN_WORKTREES_SUBAGENTES.md`), lo que entregan sea correcto sin que el usuario
tenga que leer cada cambio, y poder integrarlo más rápido.

## Lo que dicen las fuentes

**Los videos** (una ingeniera del equipo de Grok Bot, SpaceXAI; sus cifras son
autoinformadas):
- **Pirámide de confianza:** en la base, comprobaciones deterministas (diseño de
  API, restricciones de arquitectura, reglas de lint); encima, verificación en
  ejecución y formal. No se confía en vigilar, se hace que lo correcto sea lo
  fácil.
- **Bucle de retroalimentación:** el agente prueba su propio trabajo con tests y
  una herramienta que le deja usar la app («Control Glass»).
- **Evals de agentes:** un agente evaluador prueba las skills de otros, las
  puntúa y corrige sus instrucciones.
- **Barreras estructurales:** prohibir patrones (por ejemplo `useEffect`) y
  rediseñar para que el camino más corto sea el correcto.
- **Revisar artefactos, no código:** videos, capturas y diagramas.
- **Cimientos primero:** automatizar un código sucio solo multiplica la basura.

**Gentle AI** (`Gentleman-Programming`, verificado en su repo): delegar solo con
una razón nombrada (y si hay duda, hacerlo en el mismo agente); la especificación
va por referencia a un archivo, no parafraseada; pruebas primero con evidencia
observada; commits de unas 400 líneas; revisión que solo informa y el humano
mergea; memoria persistente.

**Otras fuentes** (Anthropic, OpenAI, Cognition, Cursor, Spec Kit, OpenSpec, Kiro,
BMAD, Superpowers, METR): verificación ejecutable como compuerta; revisor
independiente con contexto limpio y sin escritura; plan escrito antes de
implementar; un solo escritor por área; evidencia siempre visible; reglas duras
en el sistema (hooks, permisos) y no súplicas en el prompt.

**Las fallas que hay que evitar:** declarar terminado sin verificar; ablandar o
saltar tests (METR midió 30,4 % de corridas con trampa en una prueba, y pedir
«no hagas trampa» casi no sirve); salirse del alcance; perder el hilo en
contextos largos; compilar pero no hacer lo pedido. Revisar con otro modelo solo
sirve si el revisor no participó, puede ejecutar algo que falle, tiene el
encargo y no puede arreglar lo que revisa.

## Lo que ya tiene Atic Code

Delegación con roles (`implementation/research/review/design/test`), subagentes
de otro proveedor o modelo, límites y cola, `owns` (hoy acota sesiones, no
archivos), el despertar del padre con un resultado, hooks de parada de Claude
como ejemplo real, skills, MCP y memoria de archivos. Y, por esta sesión: los
demos `PILL_*`, `PILL_FPS`, capturas de ventana, grabación de pantalla, el log de
la pill y worktrees por subagente en la rama `wt/integration`.

**Lo que falta:** casi todo lo de calidad. Hoy «terminar» es que el agente dejó
de hablar: nadie verifica, revisa ni exige evidencia.

## Piezas, por rentabilidad

Tamaños: S ≤ ½ día, M 1–2, L 3–5. Son estimaciones de los investigadores.

| # | Pieza | Tamaño | Notas |
| --- | --- | --- | --- |
| Q0 | **Plantilla de encargo** con «terminado significa…»: objetivo, rutas, restricciones, criterios observables, comandos de verificación, entregable y prohibiciones; el brief va por ruta de archivo. Más un **rol `review` ciego**: sin escritura, con contexto limpio, que cita archivo:línea y cierra con APROBADO o CAMBIOS PEDIDOS | S | Funciona **hoy** solo con texto en `DELEGATION_GUIDE`, sin código nuevo |
| Q1 | **`.atic/checks.json`** por proyecto (lint, tipos, tests, build) con autodetección, y un **runner** en serie con tiempos máximos y **una sola compilación pesada a la vez** | S–M | Respeta lo de que la pill no se compila en paralelo |
| Q2 | **Compuerta al terminar el hijo o el turno:** corre los checks, devuelve los fallos al mismo agente con un presupuesto (2 rondas), y escala al padre o al usuario; el agente adjunta evidencia pero la compuerta corre los comandos ella misma | M | Hay hook de parada en Claude, Codex, Cursor y Gemini (distintos); OpenCode no tiene parada con continuación documentada |
| Q3 | **Herramienta para que el agente vea la app** (nombre provisorio `atic_run`; ya no `atic_ui`): arranca la app con el comando que declare el proyecto, espera a que esté lista, toma captura, lee el log, hace un clic o escribe texto, y la cierra. **Genérica para cualquier proyecto**, con adaptadores por tipo de app: escritorio (captura de la ventana del proceso), web (navegador sin ventana), terminal y móvil. Lo específico de Atic (`PILL_OPEN`, demos `PILL_*`) es un adaptador interno más | M | Es el «Control Glass» de Atic, pero pensado para todos. El comando de arranque va en `.atic/checks.json` (Q1). Primero escritorio (lo que ya se hace a mano), después web. Una API o un backend no tienen nada que ver: para eso valen los checks |
| Q4 | **Estado en la tarjeta del subagente:** verificando / falló / revisado por X / listo, con botones «Reintentar» y «Ver salida»; y adjuntar capturas de antes y después | M | Se apoya en `subagents.rs` |
| Q5 | **Reglas del repo como comprobaciones deterministas:** convertir lo escrito en `AGENTS.md` (por ejemplo «toda vista usa `scope_m3`») en pruebas o lints que fallan | S–M | Primero medir qué reglas hoy no se cumplen (cimientos) |
| Q6 | **Tests congelados y detector de trampas:** los tests escritos antes se commitean y el implementador no puede editarlos; aviso automático si el diff toca tests, desactiva lint o fija resultados | S–M | Contra el 30 % de trampa de METR |
| Q7 | **Revisor de otro proveedor** vía `atic_delegate`, solo en implementaciones grandes por defecto | M–L | La ventaja natural de Atic; aún no hay benchmark propio |
| Q8 | **Evals de skills:** casos de prueba por skill y un evaluador de otro proveedor que puntúa | L | Después, y con datos |
| Q9 | **Medición local** de cuatro números por entrega (aprobado al primer intento, reversiones, tiempo hasta fusionar, costo) | M | Sin burocracia |

Orden recomendado: **Q0 ya** (sin código), luego **Q1 → Q2 → Q4** (compuerta
usable), **Q3** en paralelo (es independiente), después Q5 y Q6, y al final Q7,
Q8 y Q9.

## Cómo encaja con los worktrees

Solo las ramas que pasaron la compuerta entran a la fusión; la compilación
pesada se hace una vez, desde la rama de integración. Cada hijo aislado es un
solo escritor sobre su rama.

## Riesgos

- **Ceremonia que frena:** lo admiten Spec Kit, OpenSpec y Kiro. Por eso Q0 y Q2
  deben ser livianas y proporcionales al tamaño del cambio.
- **Cumplir la letra y no el espíritu**, y confiar en el autorreporte del agente.
- **Cuota:** el revisor cruzado es otra llamada. Modo por defecto «solo
  implementaciones grandes».
- **Hooks no uniformes** entre proveedores: la compuerta general (Q2) debe vivir
  en Atic y no depender de cada CLI.
- **Cifras de los videos** autoinformadas; no hay medición propia todavía.

## Decisiones que te tocan

1. ¿Empezamos por Q0 (solo texto, hoy mismo) y Q3 (ver la app, la verificación
   visual)? Es lo que más rinde con menos riesgo. Decidido: Q3 se diseña
   genérico para cualquier proyecto, no solo para la pill (ver «Principio»).
2. ¿La compuerta (Q2) corre siempre, solo en implementaciones grandes, o manual?
   Recomendado: solo grandes.
3. ¿El revisor de otro proveedor (Q7) entra en la primera tanda o después de
   medir Q2? Recomendado: después.
4. ¿Quieres que los checks del propio repo de Atic (Q5) sean la primera
   «pirámide de confianza», empezando por medir cuántas reglas de `AGENTS.md`
   hoy no se cumplen?
