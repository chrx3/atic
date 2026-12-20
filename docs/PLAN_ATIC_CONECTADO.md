# Plan — Atic conectado: todas las herramientas como acciones (tipo MCP)

Objetivo: que cada herramienta de Atic (Reuniones, Clipboard, Capturas, Textos,
Sistema, Flip, Ahora suena, Pomodoro, Atic Code…) y el celular con Atic Android
expongan lo que saben hacer como **acciones** con nombre, descripción y esquema,
y que esas acciones se puedan usar desde tres lados:

1. **Agentes** (Claude, Codex, OpenCode… dentro o fuera de Atic Code), por el
   servidor MCP `atic` que ya existe.
2. **Las otras herramientas de Atic**: una reunión que termina manda su resumen
   al celular; una captura se envía al celular con un botón.
3. **El celular**: ejecuta acciones del PC, y el PC (o un agente) ejecuta
   acciones del celular: mandarle un archivo, un enlace o un texto, hacerlo
   sonar, pedirle una foto, leer y contestar sus avisos.

> Estado: **decidido, F0 y F1 en curso** (2026-12-19). Decisiones al final.

## Lo que ya existe

Hoy hay tres canales separados, cada uno con su forma de hablar:

| Canal | Qué lleva | Dónde |
| --- | --- | --- |
| **Hub de Atic Code** | HTTP en localhost con token por conversación (`hub.json`, `hub-sessions.json`). 14 rutas `/v1/*` | `apps/atic/src/code/hub.rs`, `delegate.rs` |
| **Puente del editor** | TCP en localhost, una línea JSON por pedido (`editor-bridge.json`) | `docs/EDITOR_AGENTE.md`, `crates/atic-mcp/src/editor.rs` |
| **Enlace con el celular** | iroh, mensajes `ToDesktop` / `ToPhone` con funciones anunciadas (`feature::*`), video, audio y archivos aparte | `crates/sync` (`proto.rs`, `desktop.rs`, `phone.rs`), `apps/atic/src/phone*.rs` |

El servidor MCP `atic` (`crates/atic-mcp`) ya publica:

- 16 herramientas de delegación: `atic_delegate`, `atic_prompt`, `atic_wait`,
  `atic_list_agents`, `atic_list_models`, `atic_list_sessions`, `atic_read`,
  `atic_cancel`, `atic_close`, `atic_permission`, `atic_spawn`, `atic_rename`,
  `atic_worktrees`, `atic_integrate`, `atic_integration_status`, `atic_discard`.
- 7 del editor de grabaciones: `atic_editor_list`, `_state`, `_frames`,
  `_transcript`, `_activity`, `_edit`, `_export`.

El protocolo con el celular ya cubre mucho de lo que se quiere exponer:

- PC → celular (`ToPhone`): `Ring`, `OpenUrl`, `TakePhoto`, `ShareScreen`,
  `ShareCamera`, `RequestControl`, `Clip`, `NoticeReply`, `NoticeDismiss`,
  `CallAction`, `ArtifactReady`, archivos por `FileHeader` (con `file_offer`).
- Celular → PC (`ToDesktop`): `Command` (`PcCommand`: música, volumen, bloquear,
  diapositivas, suspender), `Input`, `Prompt`, `NewChat`, `ListProjects`,
  `ListChanges`, `FetchFile`, `SearchFiles`, `Notice`, `Call`, `Clip`, `OpenUrl`.

O sea, **las capacidades ya están; falta una capa común** que las nombre, las
describa y las deje usar desde cualquier lado con los mismos permisos.

### Los límites de hoy

- El hub vive dentro de Atic Code: si su ventana no está abierta, `atic-mcp`
  contesta «Atic Code no está abierto». Una acción del celular o del clipboard no
  debería depender de esa ventana.
- Cada canal tiene su propio formato, su propio token y su propio manejo de
  errores. Sumar una herramienta nueva significa tocar `atic-mcp`, la pill y,
  si llega al celular, el protocolo y Android.
- El celular solo puede pedir lo que tiene un mensaje propio en `ToDesktop`.
  Cada acción nueva necesita un mensaje nuevo, una función nueva y una versión
  nueva de las dos apps.

## Propuesta

### 1. Un registro de acciones en el núcleo de la pill

Cada herramienta declara sus acciones al arrancar:

```text
Accion {
  id:          "phone.send_file"          // dominio.verbo
  titulo:      "Mandar un archivo al celular"
  descripcion: lo que lee el modelo (qué hace, cuándo usarla)
  entrada:     JSON Schema
  salida:      JSON Schema (opcional)
  riesgo:      lee | actua | envia_fuera | sensible
  disponible:  fn() -> Result<(), motivo>  // p. ej. «no hay celular conectado»
  ejecutar:    fn(entrada, quien_pide) -> resultado
}
```

- **Un solo dueño por acción:** la herramienta que la implementa. El registro
  solo la publica, revisa permisos y anota quién la usó.
- `disponible` explica por qué no se puede ahora («el celular no anunció
  `photo`», «la cámara está apagada en Ajustes»), en vez de que la acción
  desaparezca y el agente adivine.
- `quien_pide` es una conversación de Atic Code, un agente de fuera (token de
  `hub.json`), el celular (con su equipo emparejado) u otra herramienta.

### 2. Sacar el hub de Atic Code al núcleo de la pill

El mismo servidor HTTP en localhost, pero arrancado por la pill. Las rutas de
delegación siguen y se suman dos genéricas:

- `GET /v1/actions`: el catálogo (filtrable por dominio), con disponibilidad.
- `POST /v1/actions/run`: `{ id, input }` → resultado o error con motivo.

Las rutas de delegación siguen contestando «Atic Code no está abierto» cuando
corresponde. Las demás acciones funcionan siempre que la pill esté viva. El
puente del editor puede pasar a ser acciones `editor.*` del mismo registro y
retirarse después.

### 3. `atic-mcp` publica el registro

Dos formas posibles (ver decisión D1):

- **Herramientas por acción** (`atic_phone_send_file`, `atic_clipboard_recent`…),
  generadas del catálogo, con `tools/list_changed` cuando cambia (se conecta o
  se desconecta el celular). Los modelos las usan mejor, pero cada una ocupa
  contexto.
- **Dos herramientas genéricas** (`atic_actions` para buscar y describir,
  `atic_run` para ejecutar). Casi no ocupan contexto, pero el modelo tiene que
  buscar primero.

Recomendación: un **núcleo fijo chico** (delegación, `atic_actions`, `atic_run` y
las 5–8 acciones más usadas del celular como herramientas propias) y el resto
por `atic_run`. Así no se infla el contexto de cada chat (ver la nota sobre
cuota en contexto largo).

### 4. El celular, como cliente y como proveedor

- **Proveedor:** las acciones `phone.*` se registran solas al conectarse un
  celular, según las funciones que anunció (`files`, `find`, `links`,
  `photo`, `notices`…). Con dos celulares, cada acción recibe `device`.
  Detrás de cada una va un mensaje `ToPhone` que ya existe, sin cambios en
  Android para la fase 1.
- **Cliente:** una función nueva `actions` en el protocolo con dos mensajes:
  `ToDesktop::ListActions` y `ToDesktop::RunAction { id, input }`, más su
  respuesta. Con eso Android puede mostrar y ejecutar cualquier acción del PC sin
  un mensaje nuevo por acción. Los mensajes específicos que ya existen
  (`Command`, `Prompt`…) siguen: no se rompe nada con equipos viejos.

### 5. Permisos y confianza

| Riesgo | Ejemplos | Regla por defecto |
| --- | --- | --- |
| `lee` | ver el clipboard reciente, estado del celular, lista de reuniones | Libre para conversaciones de Atic Code; de fuera, con el token |
| `actua` | crear una tarea en Textos, pausar la música, iniciar Pomodoro | Libre, con registro |
| `envia_fuera` | mandar un archivo o un enlace al celular, hacerlo sonar | Tarjeta de permiso la primera vez por conversación; «permitir siempre» en Ajustes |
| `sensible` | leer los avisos del celular, pedir una foto, cámara, pantalla, controlar la entrada | Siempre pregunta, salvo que el usuario la deje abierta explícitamente |

- Las acciones que mueven el mouse o el teclado del PC **no se publican a
  agentes**: Atic no secuestra el mouse del usuario. Quedan solo para el celular,
  como hoy.
- Los interruptores que ya existen mandan: si la cámara está apagada en Ajustes
  o en la app, `phone.take_photo` no está disponible y lo dice.
- Un registro de uso (quién, qué acción, cuándo, resultado) visible en Ajustes →
  Conexiones, para saber qué hizo cada agente.

### 6. Eventos (después)

Para que las herramientas se encadenen sin que alguien pregunte en bucle:
eventos con nombre (`meeting.finished`, `phone.notice`, `clipboard.copied`,
`agent.done`) a los que se suscriben otras herramientas o un agente (como hoy
llegan los `<atic-subagent>`). Sobre eso se pueden armar automatizaciones
simples: «cuando termine una reunión, manda el resumen al celular».

## Fases

| Fase | Qué | Toca | Resultado visible |
| --- | --- | --- | --- |
| **F0** | Registro de acciones y hub en el núcleo de la pill. Las rutas de delegación pasan por él sin cambiar su contrato | pill, `atic-mcp` | Nada nuevo a la vista; `atic_list_agents` funciona con Atic Code cerrado (contesta que no está abierto, sin cortar) |
| **F1** | Acciones del celular: `phone.status`, `send_file`, `send_text`, `open_url`, `ring`, `take_photo`, `notices` (leer y contestar), `clip` | pill, `atic-mcp` | Un agente le manda un archivo o un enlace al celular. **Sin cambios en Android** |
| **F2** | Acciones del escritorio: Clipboard, Capturas, Reuniones (lista, transcripción, resumen), Textos (tareas), Sistema (volumen, pantallas), Ahora suena, Pomodoro, Flip. El editor pasa al registro | pill | Un agente arma la tarea con la transcripción de la última reunión, toma una captura, etc. |
| **F3** | El celular como cliente: función `actions`, `ListActions` / `RunAction` y una pantalla «Acciones» en Android | `crates/sync`, pill, **atic-android** | Desde el celular se ejecuta cualquier acción del PC |
| **F4** | Botones entre herramientas: «Mandar al celular» en Capturas, Clipboard, Reuniones y Archivos de Atic Code, todos por el registro | pill | Un botón en cada herramienta |
| **F5** | Eventos y automatizaciones simples | pill, Android | «Cuando termine X, haz Y» |

F1 es la de más valor por menos trabajo: el protocolo ya tiene los mensajes y
el usuario lo pidió directamente.

## Decisiones (2026-12-19)

- **D1.** Núcleo fijo chico como herramientas propias (delegación,
  `atic_actions`, `atic_run` y las acciones más usadas del celular); el resto
  por `atic_run`.
- **D2.** El hub pasa al núcleo de la pill. Atic Code se le engancha al abrirse;
  con Atic Code cerrado, las rutas de delegación contestan que no está abierto.
- **D3.** `envia_fuera` queda **abierto**: el celular emparejado es de
  confianza. Se anota en el registro de uso, sin preguntar.
- **D4.** Los agentes de fuera ven **todas** las acciones.
- **D5.** Se prueba en Mac y Windows antes de publicar (recomendado, aceptado).
- **D6.** Pendiente para F3; por ahora, lista genérica (recomendado, aceptado).

`sensible` sigue preguntando siempre (leer avisos, foto, cámara, pantalla).

## Relacionado

- [`PLAN_ORQUESTACION_MCP.md`](PLAN_ORQUESTACION_MCP.md): ya decía que dictado,
  OCR y captura serían «tools nuevas en el mismo servidor `atic`».
- [`EDITOR_AGENTE.md`](EDITOR_AGENTE.md): el primer puente fuera de la delegación.
- [`PLAN_CONTROL_DISPOSITIVOS.md`](PLAN_CONTROL_DISPOSITIVOS.md),
  [`MOBILE.md`](MOBILE.md) y `atic-android/docs/plan-pc-controla-celular.md`.
- [`PLAN_AGENTES_REMOTOS.md`](PLAN_AGENTES_REMOTOS.md): en pausa; el registro
  de acciones le serviría el día que se retome (acciones de otro equipo).
