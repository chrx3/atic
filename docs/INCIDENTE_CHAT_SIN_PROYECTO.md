# Chat retomado «sin proyecto» y vacío

Fecha: 2026-11-30. Una conversación de un proyecto («Dashboard 2.0», sesión larga con
rama «Rama actual y estado») se veía con el encabezado «Chat sin proyecto», el historial
vacío y el estado viejo «Waiting on a subagent», después de reiniciar la pill varias veces.

## Causa raíz

El archivo de la sesión estaba intacto (1034 mensajes leídos con el `dir` correcto), y el
historial guardado (`code-history.json`) la listaba bajo su proyecto. Lo que estaba mal era
el **`cwd` con que el daemon tenía guardada esa sesión**: el proceso `claude --resume=<id>`
corría con cwd en la carpeta de los chats sueltos (`pill/code-chats`), y el `snapshot()` del
daemon (`apps/atic/sidecar/agent.mjs`) lee los mensajes con `getSessionMessages(s.sessionId,
{ dir: s.cwd })`, que resuelve el archivo como `<proyectos>/<cwd-con-guiones>/<id>.jsonl`.
Con el `cwd` suelto ese archivo no existe y devuelve `[]`: de ahí el chat vacío.

El mecanismo, por partes:

1. El daemon sobrevive a la pill y guarda cada sesión por clave con el `cwd` que la pill le
   mandó en `start` (`startSession`, `agent.mjs`). Ese `cwd` no se revisa nunca más.
2. La pill confiaba ciegamente en el `cwd` del saludo: `adopt_sessions` armaba
   `Chat::new(key, workspace_for_cwd(&cwd), cwd)` (`apps/atic/src/code/mod.rs`), así que una
   sesión envenenada volvía como chat suelto en cada arranque, con historial vacío.
3. Lo mismo al abrirla a mano: `attach_session` usaba el espacio que le pasaban sin
   contrastarlo con la sesión.

El **primer envenenamiento** (cómo llegó el `cwd` suelto al daemon la primera vez) no se
pudo determinar con certeza sin el daemon vivo: la hipótesis más probable es que la sesión
se abrió o retomó una vez con el espacio de los sueltos (un `attach`/`start` con `LOOSE`),
y desde entonces el daemon arrastró ese `cwd` en cada arranque. Lo que lo confirmaría: el
`code-agent.log` (ahora con el `dlog` de abajo), el `cwd` de esa sesión en el saludo
(`hello.sessions[].cwd`) o el cwd del proceso `claude` hijo. Certeza del mecanismo: alta;
del primer origen: media.

Descartados como causa: `005ca630` (chat nuevo y proveedor por defecto), `e47cb8c8`
(onboarding de agentes) y `03267fa6` (modo sin permisos) no tocan `cwd`, espacios ni
adopción; la rama `wt/refresh` (sin mezclar) solo añade redetección de agentes y los
parámetros `path`/`claude` en `ensure_live`.

## Arreglo

- `apps/atic/src/code/mod.rs:2334` — `fixed_session_place`: si el `cwd` es la carpeta de
  los sueltos pero la sesión pertenece a un proyecto conocido (un chat ya abierto fuera de
  los sueltos, y si no el historial), devuelve el espacio y la carpeta del proyecto;
  si no, `None` y vale lo de antes. Es pura y tiene pruebas.
- `adopt_sessions` (`mod.rs:2416`): usa la corrección, y si con ella el saludo vino sin
  mensajes, los vuelve a pedir con la carpeta buena (`sessionMessages` acepta `dir`). El
  archivo de la sesión no se toca.
- `adopt_agents` (`mod.rs:2531`) y `attach_session` (`mod.rs:3344`): misma corrección al
  crear el chat, para sesiones ACP y al abrir desde el Historial o la barra.
- `apps/atic/sidecar/agent.mjs:1374` — el `catch` que tragaba el fallo de lectura ahora
  deja un `dlog` con la clave, la sesión, el motivo y el `dir` usado.
- Pruebas en `mod.rs:5871` (`espacios_de_prueba` con datos sintéticos: nunca los reales):
  proyecto que no se retoma como suelto, carpeta buena sin cambios, suelta y desconocida
  sin cambios, la abierta manda sobre el historial, gemelo suelto no tapa al proyecto y
  sesión ACP también se corrige.

## Cómo recuperar un chat que ya quedó así

Sin perder la conversación (el archivo de la sesión no se toca en ningún paso):

1. Cierra el chat «sin proyecto» con su × (si muestra trabajo en curso, espera a que
   termine): eso cierra el proceso que tenía el `cwd` equivocado.
2. Abre la conversación desde el Historial o la barra, bajo su proyecto: se retoma con el
   `cwd` del proyecto y el historial completo.
3. Con el arreglo, además, al adoptar se corrige solo el lugar y, si el saludo vino vacío,
   se re-pide el historial con la carpeta buena.

## Pendiente y dudas

- El `cwd` envenenado sigue en el daemon hasta que su proceso se cierra (por inactividad o
  al cerrar el chat): la pantalla se autocorrige con el reintento, pero el próximo saludo
  puede traer todavía el `cwd` viejo. No se añadió un `setCwd` al daemon a propósito
  (cambio mínimo); si reaparece, el `dlog` nuevo lo muestra.
- No se pudo compilar ni probar aquí (restricción de la tarea): falta `cargo test` y
  comprobar en la app que un chat envenenado se adopta en su proyecto con historial.
- Visto de pasada y no tocado (otra causa de chat vacío): el menú «Abrir» reconstruye el
  `SessionInfo` con `agent: None`, así que una sesión Codex abierta desde ahí se retoma
  como si fuera de Claude.
