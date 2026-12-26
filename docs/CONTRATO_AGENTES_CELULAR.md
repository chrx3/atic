# Contrato: Atic Code en el celular

Cómo se hablan la pill (PC) y Atic Android para manejar los agentes. El transporte es
`crates/sync` (iroh, JSON con marco); el celular lo usa por UniFFI (`crates/sync/ffi`).

Reglas:

- **Un equipo viejo sigue funcionando.** Un mensaje nuevo solo sale si el otro lado anunció su
  función (`feature`). Los campos nuevos llevan `#[serde(default)]`.
- **El PC manda.** Solo anuncia lo que está permitido en Ajustes → Celular. Lo que cambia algo
  o le escribe a un agente pide `devices.prompt`; bajar archivos pide `devices.files`.
- **Nunca salen** llaves, credenciales ni `.env` (`phone/chat_paths.rs`), tampoco dentro de una
  diferencia. «Omitir permisos» (`bypassPermissions`) solo si el PC lo permite (`bypass_allowed`).
  Los permisos de los agentes se aprueban en el celular con huella o PIN.
- Textos para la persona, en el idioma del PC; el celular decide con `code`, nunca con el texto.

## Operaciones (`code_ops`)

`ToDesktop::CodeOp{reqId, op, input}` → `ToPhone::CodeReply{reqId, ok, result|code+message}`.
`input` y `result` son JSON como texto (hasta 1 MB y 3 MB). Cada operación se anuncia como
`op:<nombre>`: sin eso el celular no la ofrece y cae a lo de antes. `ToPhone::CodePush{topic,
payload}` avisa cambios sin pedirlos.

`agentId` es siempre el id con que el PC nombra la conversación (el de la tarjeta o el de una
guardada). `projectId`, el de `Projects`.

Códigos de error: `bad_request`, `not_found`, `not_allowed`, `closed` (Atic Code cerrada),
`timeout`, `failed` (se intentó y falló; `message` dice qué), `conflict` (cambió mientras tanto),
`too_large`.

### Conversación (`phone/ops/chat.rs` + `code/phone_ops/chat.rs`)

| Operación | Permiso | Entrada | Respuesta |
| --- | --- | --- | --- |
| `chat.prompt` | prompt | `{agentId, text, steer?, clientId, clipIds?, attachments?}` | `{state: "sent"\|"steered"\|"queued", queueId?}` |
| `chat.queue.remove` | prompt | `{agentId, id}` | `{}` |
| `chat.queue.edit` | prompt | `{agentId, id, text}` | `{}` |
| `tool.output` | — | `{agentId, toolId, part: "detail"\|"diff", offset, limit}` | `{text, next: número\|null, total}` |

- `clientId` lo pone el celular: repetirlo (un reintento) devuelve la misma respuesta y no manda
  dos veces. El celular borra lo escrito recién con la respuesta `ok`.
- `attachments`: ids de archivos mandados con `FileKind::Attachment` (abajo).
- `offset`, `limit` y `next` en bytes de UTF-8, cortando en borde de carácter.

### Conversaciones (`phone/ops/sessions.rs` + `code/phone_ops/sessions.rs`)

| Operación | Permiso | Entrada | Respuesta |
| --- | --- | --- | --- |
| `sessions.marks` | — | `{}` | `{sessions: {<agentId>: {pinned, settled, snoozedUntilMs, title?}}}` (solo las que tienen algo) |
| `sessions.update` | prompt | `{agentId, pinned?, settled?, snoozedUntilMs?, title?}` (0 quita el pospuesto; `title` vacío vuelve al automático) | la marca nueva de esa conversación |
| `sessions.list` | — | `{projectId, query?, before?, limit?}` | `{sessions: [como ProjectSession], next: cursor\|null}` |
| `chat.options` | — | `{agentId}` o `{projectId, agent?}` | `{agent, models: [{id, label, efforts?: [id]}], efforts: [{id, label}], modes: [{id, label, description?}], current: {model, effort, mode}}` |
| `chat.new` | prompt | `{projectId, agent?, model?, effort?, mode?, text, attachments?, clipIds?, clientId}` | `{chatKey}` |
| `chat.rewind.list` | — | `{agentId}` | `{points: [{id, text, atMs?}], files: bool}` (`files`: también puede devolver los archivos) |
| `chat.rewind` | prompt | `{agentId, pointId, what: "conversation"\|"files"\|"both"}` | `{text, agentId?, chatKey?, projectId?, newChat?}`: `text` es el mensaje de ese punto, para editarlo. Con `conversation` o `both` la conversación sigue en una rama nueva: el celular se cambia a `agentId` (la original queda como estaba). Si era el primer mensaje no hay rama: viene `newChat: true` con su `projectId` y se parte con `chat.new` |

Aviso `sessions.marks`: el mismo cuerpo que la operación, entero, cuando cambia algo en el PC.

### Git (`phone/ops/git.rs`, sin ventana)

`repo` es el id que da `git.status` (no una ruta que el celular invente); las rutas son relativas
al repo y se revisan (sin `..`, dentro del repo, no bloqueadas).

| Operación | Permiso | Entrada | Respuesta |
| --- | --- | --- | --- |
| `git.status` | — | `{agentId}` | `{repos: [{id, name, branch, upstream?, ahead, behind, files: [{path, from?, status, section: "staged"\|"work"\|"untracked"\|"conflict", partial, added, removed, blocked}]}]}` |
| `git.diff` | — | `{agentId, repo, path, staged, offset?, limit?}` | `{text, next, total, binary, blocked}` (diff unificado de git, sin color) |
| `git.stage`, `git.unstage` | prompt | `{agentId, repo, paths}` | el `git.status` nuevo |
| `git.discard` | prompt | `{agentId, repo, paths}` | el `git.status` nuevo |
| `git.commit` | prompt | `{agentId, repo, message, all?}` (`all`: prepara todo antes) | `{hash, subject, status}` |
| `git.push`, `git.pull` | prompt | `{agentId, repo}` | `{message, status}` |
| `git.log` | — | `{agentId, repo, limit?}` | `{commits: [{hash, subject, author, atMs, pushed}]}` |

Descartar y subir piden confirmación en el celular. Nunca `push --force`. Los errores van sin
credenciales (`scrub` de `git_actions.rs`).

### Uso (`phone/ops/usage.rs`)

`usage.get` `{}` → `{providers: [{id, name, plan?, updatedMs?, windows: [{id, label, usedPercent,
resetsAtMs?}]}]}`. Lo que el PC ya sabe: no sale a internet ni gasta cuota por pedirlo.

### Terminal (`phone/ops/terminal.rs`, sin ventana)

Consolas propias del celular, en el proceso de la pill: no son las de la ventana de Atic Code, y
cada celular ve solo las suyas. Todas piden `devices.terminal`, un permiso aparte, **apagado de
fábrica**: con una consola se puede leer y borrar cualquier cosa del usuario del PC, también lo que
el resto del contrato bloquea. Sin él no se anuncia ninguna; apagarlo, o desvincular el celular,
cierra las que haya. En el celular se entra con huella o PIN.

| Operación | Entrada | Respuesta |
| --- | --- | --- |
| `terminal.list` | `{}` | `{terminals: [{id, title, folder, agentId?, projectId?, running, exitCode?, openedAtMs}]}` |
| `terminal.open` | `{agentId? \| projectId?, cols, rows, clientId}` (uno de los dos: de ahí sale la carpeta) | `{id}` |
| `terminal.watch` | `{id \| null, cols?, rows?}` (`null` deja de mirar) | la pantalla entera (abajo), o `{}` |
| `terminal.ack` | `{id, rev}` | `{}` |
| `terminal.input` | `{id, seq, text?, paste?, key?: {name, ctrl?, alt?, shift?}}` (uno de los tres) | `{}` |
| `terminal.resize` | `{id, cols, rows}` | `{}` |
| `terminal.scroll` | `{id, epoch, before, limit}` | `{lines: [{row, runs}], next: número \| null}` |
| `terminal.close` | `{id}` | `{}` |

- `clientId` como en `chat.prompt`: repetir `terminal.open` no abre dos.
- `input.seq` lo pone el celular, sube de a uno por consola desde 1: el PC escribe en ese orden y
  bota un `seq` repetido (las operaciones se atienden a la vez y podrían llegar cruzadas). Si falta
  uno más de 2 s, sigue con lo que hay. Tras `terminal.list`, o tras un corte, el celular puede
  volver a partir de 1 (la app se cerró): por eso pide la lista antes de retomar una.
- `text` son caracteres tal cual; `paste` va entre marcas de pegado si el programa las pidió;
  `key.name`: `enter`, `tab`, `escape`, `backspace`, `delete`, `up`, `down`, `left`, `right`, `home`,
  `end`, `pageup`, `pagedown`, `f1`…`f12`, o un carácter (`c` con `ctrl`). Lo traduce el PC, que sabe
  en qué modo está el programa.
- Tamaño: de 20×5 a 400×200; fuera de eso se ajusta.

**La pantalla** (respuesta de `terminal.watch`, y aviso `terminal` solo al celular que mira):

`{id, epoch, rev, reset, cols, rows, cursor: {row, col, visible}, lines: [{row, runs}], history, alt,
title?, running, exitCode?}`

- `reset: true` trae todas las filas; si no, solo las que cambiaron. `rev` sube de a uno; si se
  salta, o cambia el `epoch` (otro tamaño, pantalla limpiada), se vuelve a pedir con `terminal.watch`.
- `row` parte en 0 arriba. `history` es cuántas líneas hay sobre la pantalla; en `terminal.scroll`,
  `before` y `row` cuentan hacia arriba desde ella (1 es la que está justo encima). `before` es la
  última que ya se tiene, así que la primera página se pide con 0; `next` es el `before` de la
  siguiente. Con un `epoch` viejo contesta `conflict`. `epoch` es un número.
- `runs: [{c, t, w?, f?, b?, s?}]`: columna donde parte, texto, `w: 2` si son caracteres de ancho doble,
  color de letra y de fondo (0–255 de la paleta, o `"#rrggbb"`; sin él, el del tema) y estilo, con
  letras: `b` negrita, `d` tenue, `i` cursiva, `u` subrayado, `x` tachado, `r` invertido. Lo que falta de la
  fila son espacios sin color.
- A lo más ~15 avisos por segundo, con lo último: lo intermedio no se manda. Con más de 30 sin
  `terminal.ack`, el PC espera y después manda solo cómo quedó.

Si se cierra desde el PC, quien la mira recibe un último aviso con `running: false`.

El PC avisa en su pantalla cuando un celular abre una consola, y en Ajustes → Celular se ven y se
cierran. A lo más 6 por celular; se cierran solas tras 12 horas sin que nadie las mire.

## La conversación en vivo (`chat_patch`)

Al mirar (`watch_agent`), en vez de `AgentEntries` llega `ChatPatch`:

1. El primero trae `reset`, su `rev`, un `epoch`, las últimas partes, `older` y `queued`. Si el
   `epoch` es el que el celular ya tenía y lo nuevo se toca con lo suyo, conserva lo anterior que
   había pedido por páginas; con otro `epoch`, o con un hueco en medio, lo bota.
2. Después, solo lo que cambió: `appends` (el texto que va escribiendo), `entries` (nuevas, o que
   reemplazan a su clave), `removed` y `queued` si cambió la cola. `rev` sube de a uno.
3. Si `rev` se salta, el celular vuelve a pedir mirar y recibe todo de nuevo.
4. `EntryKey{seq, part}` ordena. `ChatHistory{before}` → `ChatPage` trae lo anterior, con el mismo
   `epoch` (con otro, se bota).

El resultado de una herramienta llega reemplazando la parte de su llamada (misma clave), no como
una parte aparte.

## Archivos (`file_resume`, `attach_files`)

- **Sin tope.** Lo único que limita es el espacio libre de quien recibe, que se revisa con el
  encabezado antes de aceptar.
- **Seguir uno cortado:** `FileHeader.key` identifica el contenido (ruta, tamaño y fecha). Quien
  recibe guarda lo que alcanzó en `.<key>.part` y contesta `FileAnswer{accept, offset}`; quien
  manda parte en `offset`. Volver a pedir el mismo archivo sigue donde quedó.
- **Cancelar:** `cancel_file(id)`. Si algo no termina de llegar: `FileReceiveFailed`.
- **Adjuntos para un agente:** `send_file` con `FileKind::Attachment`; el id del envío es el que va
  en `attachments`. En el PC quedan en `code-attachments/celular/<id>/` (`phone/ops/attachments.rs`).
