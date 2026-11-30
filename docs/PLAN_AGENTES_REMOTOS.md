# Agentes en otros equipos: plan

Estado al 2026-11-28. Es un plan: no hay código escrito. Sale de tres revisiones
de solo lectura del repo (transporte e identidad, agente y delegación, VPS y
celular). Las rutas y líneas citadas son las de esas revisiones.

## Qué queremos

Que un agente de Atic Code pueda mandar trabajo a otro equipo vinculado (otro
PC, un VPS) con `atic_delegate`, igual que hoy delega a un subagente local, y
que su resultado vuelva al padre como el mensaje `<atic-subagent>` de siempre.
El celular es el mando: ve lo que corre en los otros equipos, aprueba permisos y
lanza tareas. Todo con **cifrado de extremo a extremo y sin cuentas**: la
identidad de un equipo es su clave, y se vincula con un código de un solo uso.

## Lo que ya tenemos

- **Cifrado y sin cuentas.** iroh ya nos da QUIC con TLS 1.3 autenticado por
  clave pública (`conn.remote_id()` es fiable). `crates/kvm` y `crates/sync` ya
  vinculan equipos con código o ticket, con límite de intentos y bloqueo.
- **Una API serializable de delegación.** El hub (`apps/atic/src/code/hub.rs`,
  `delegate.rs`) ya habla JSON: `HubCall`, los cuerpos de los endpoints y
  `Outcome`. `hub.rs:351-590` es solo enmarcado HTTP, y se puede cambiar por
  frames sobre iroh sin tocar los handlers de `delegate.rs`.
- **Un llamador sin conversación padre.** `Caller::External` ya espera siempre,
  tiene techo de permisos `default` (`external_ceiling`) y puede volver a
  `/v1/wait` si se corta. Un nodo remoto es casi un `External` con identidad.
- **El celular ya es mando y vigía.** Ve tarjetas de agentes, contesta permisos
  (`Decide`, `Answer`), lanza conversaciones (`NewChat`), y maneja varios PCs
  (`SyncLink.kt:94-100`). El protocolo no distingue un PC de un VPS.
- **Compilan en Linux:** `atic-core`, `atic-agents`, `atic-mcp`, `atic-sync`,
  `atic-kvm`. El sidecar de Node ya es un daemon (`--daemon`).

## Lo que no tenemos

- **Un canal PC↔PC para agentes.** `sync` es PC↔celular y `kvm` es PC↔PC pero
  con códigos de pantalla. Hace falta un ALPN nuevo: `atic/node/1`.
- **Permisos por equipo.** `peers.json` y `phone.json` solo dicen «este equipo
  es conocido». La confianza es simétrica y no tiene alcances.
- **Envío del código.** No hay sync de proyecto. `kvm/files.rs` copia `.git/` y
  `node_modules` y lo deja en Descargas.
- **Un nodo sin ventana.** El controlador de conversaciones vive dentro de
  `CodeView` (GPUI, ~6000 líneas), y la pill no compila en Linux.
- **Entrega exactamente una vez.** La deduplicación de `peer.rs` está en memoria
  (`SEEN_MAX = 512`): tras reiniciar o reconectar, una tarea podría ejecutarse
  dos veces.

## Diseño

### Dónde se corta: el hub, no el chat

Recomendado (opción A de la revisión): `atic_delegate` acepta `node`. El hub
local crea un chat proxy con `Delegation.remote = Some(nodo)`. Una tarea local
llama `/v1/delegate` y luego `/v1/wait` contra el nodo, y al terminar entra por
`delegate_finished`, de donde sale el `<atic-subagent>` de siempre. **No se
serializan los eventos del chat**: solo los cuerpos de los endpoints y `Outcome`.

Descartada por ahora (opción B): exponer el protocolo del daemon para ver el
transcript en vivo. Obliga a un sidecar por chat y a correr `acp.rs` en los dos
lados. Se puede agregar después como «ver en vivo» sobre `AgentEntry`.

### Identidad

Mantener las claves actuales (kvm para PC y VPS, sync para el celular) y unir
solo la lista y la interfaz con un `nodes.json` que apunte a cada id. Migrar a
una clave única es más limpio, pero si la clave cambia, los vinculados dejan de
reconocer al equipo (`link.rs:462-473`). Se puede hacer después, sin prisa.

### Confianza con alcances (el cambio más importante)

**Vincular no da ejecución de código.** Un equipo vinculado por kvm o sync no
puede mandar agentes. Para eso el receptor otorga un permiso explícito y
asimétrico («este equipo me puede mandar tareas»), con:

- carpetas o proyectos permitidos (nada de «cualquier carpeta», que hoy tiene
  `External`);
- agentes y modelos permitidos (filtrando `hub_agents` y `hub_models`);
- techo de permisos por nodo: el mínimo entre `external_ceiling` y lo que fije el
  dueño. **`bypassPermissions` negado por defecto** en tareas remotas;
- máximo de hijos simultáneos y duración máxima;
- aprobación manual de la primera delegación de cada nodo;
- rutas bloqueadas (reutilizar `project::is_blocked`);
- registro de auditoría legible y revocación que **corta las sesiones vivas**
  (copiar `Desktop::revoke` de sync; el `forget` de kvm no lo hace).

### Modelo de amenaza

Es ejecución remota de código, así que se diseña pensando en lo que sale mal:

1. **El texto del encargo es entrada no confiable.** Puede venir de otro modelo,
   y ese modelo puede haber leído algo malicioso.
2. **Los permisos los contesta una persona, nunca un agente.** En un VPS sin
   nadie mirando, el permiso llega al celular o a la pill del delegante, no al
   LLM que delegó (inyección de prompt en cadena). Si nadie responde, se niega.
3. **Sin ciclos.** Profundidad 1 entre equipos: un hijo remoto no delega a otro
   equipo, y sin el MCP `atic` por defecto. Evita A→B→A.
4. **Clave robada.** En un VPS no hay llavero, y la clave queda en archivo con
   permisos 0600. Hay que decidir si se cifra en reposo (ver decisiones).
5. **Reintentos.** `task_id` persistente como clave de idempotencia y
   reanudación con número de secuencia, para no ejecutar dos veces.
6. **Fuga de metadatos.** Hoy todo usa los relays públicos de n0 y publica la
   dirección en su DNS. Un relay propio configurable queda para el final.
7. **Cuota del proveedor.** Un CLI logueado con suscripción en un VPS puede
   chocar con los términos del proveedor. Hay que revisarlo antes de recomendarlo.

### El código llega así

1. **El equipo ya tiene el repo (MVP).** Se manda `project` y `ref`, y el
   remoto hace `git worktree add`, que `cwd_allowed` ya entiende. Es barato y
   seguro. No lleva los cambios sin commitear.
2. **Bundle por iroh (segundo paso).** `git bundle` más `git stash create`,
   enviado con el canal de archivos. Sirve para un VPS vacío y lleva lo sucio. El
   resultado vuelve como bundle o parche, **nunca aplicado solo**: el padre lo
   revisa.
3. Descartados: remoto git efímero (servidor y credenciales) y rsync por iroh
   (grande y arriesga filtrar secretos).

## Fases

Los tamaños son relativos (S, M, L), no fechas.

### Fase 0: decisiones y protocolo (S)

Escribir el protocolo `atic/node/1` (Hello con versión y capacidades, un stream
por tarea, secuencia de eventos, `task_id`) y el modelo de amenaza de arriba.
Sin código. Salida: este documento con las decisiones cerradas.

### Fase 1: cimientos de confianza (M)

- Crate nuevo con ALPN `atic/node/1`, `nodes.json` con alcances, revocación que
  corta sesiones, auditoría.
- Vínculo por ticket de texto + aprobación humana, reutilizando `ticket.rs` y
  `PairGate` (límite de intentos).
- Tests en proceso: vínculo, rechazo, revocación en caliente, mensajes
  desconocidos sin cortar la sesión.

Nada de agentes todavía: solo «dos equipos que se reconocen y se pueden cortar».

### Fase 2: delegar PC ↔ PC (L)

Es la fase que da valor al usuario (Mac ↔ Windows) sin esperar al VPS.

- `hub.rs`: `Caller::Remote(EndpointId)` y transporte por frames iroh.
- `delegate.rs`: chat proxy, `Delegation.remote`, `owns`/`sees` por nodo,
  techos, reanudación y `DelegationTag` con el nodo (para sobrevivir al reinicio).
- `crates/atic-mcp`: parámetro `node` y `atic_list_nodes`.
- Política por nodo en la configuración y su pantalla en Ajustes.
- UI: estados `Connecting`, `Offline`, `Lost`, `Resuming`; etiqueta «Codex · PC
  del taller»; una desconexión **no** es un hijo perdido: pasa a `Offline` y
  reanuda con `/v1/wait` (`watch_stall` necesita latido remoto).
- Código al remoto: opción 1 (repo ya existe).

### Fase 3: código sucio y retorno (M)

Bundle por iroh y devolución de parche. Se puede hacer en paralelo con la
fase 2 si hay manos, porque toca el canal de archivos y no el hub.

### Fase 4: nodo sin ventana, el VPS (L)

La pieza más grande y la que más conviene validar antes de comprometerse:

- Extraer de `CodeView` un controlador de sesiones sin GPUI (`sidecar`, `acp`,
  `codex`, `delegate`; hoy `acp.rs` usa `crate::i18n`).
- Binario `atic-node` (plantilla: `crates/kvm/src/bin/atic-kvm.rs`): `serve`,
  `pair`, `nodes`, `login <agente>`.
- Llavero con respaldo en archivo (`atic-core` pide libdbus en Linux).
- Vínculo por terminal: ticket impreso (con QR en ASCII) y aprobación por
  consola. El token ya dura 5 minutos y es de un solo uso.
- Login de agentes sin pantalla (`claude login`, `codex login --device-auth`,
  `opencode auth login`, o clave de API), reutilizando `login_line`.
- Instalador de un comando: systemd de usuario (con `enable-linger`), launchd y
  tarea programada de Windows.
- CI que construya un binario distribuible para Linux (hoy no existe).

### Fase 5: celular como mando de nodos (S a M)

- Pantalla «pegar código» (ya existe `SyncLink.pair(ticket)`).
- «PC» pasa a «nodo» en la interfaz; mostrar qué corre en cada uno.
- Aprobar permisos de tareas remotas y lanzar tareas en un nodo.
- El celular **no ejecuta** agentes. Termux es un experimento aparte, no un
  producto: Android mata los procesos hijos y la app de Play no puede lanzar
  binarios de otra app.

### Fase 6: pulido (según necesidad)

Relay propio configurable, rotación de clave, pantalla de auditoría, clave única
entre kvm, sync y agentes.

## Cómo repartirlo entre subagentes

Un dueño por archivo, para que no se pisen:

| Pista | Toca | Agente sugerido |
| --- | --- | --- |
| Protocolo y confianza (fase 1) | crate nuevo, `ticket.rs`, `nodes.json` | Claude |
| Hub y delegación (fase 2) | `hub.rs`, `delegate.rs` | Claude: es el código más delicado |
| MCP (fase 2) | `crates/atic-mcp` | Cualquiera, es chico |
| UI (fase 2) | `subagents.rs`, `sidebar.rs`, `marks.rs`, Ajustes | OpenCode (diseño) |
| Código al remoto (fase 3) | canal de archivos, `git.rs` | Codex |
| Nodo sin ventana (fase 4) | extraer de `code/`, binario nuevo | Claude, con revisión |
| Android (fase 5) | `atic-android` | Claude |

Reglas del proceso:

- **Una compilación por fase**, avisando antes (la pill tarda 4 a 10 minutos y
  mucha memoria; ver AGENTS.md). Los crates se validan con
  `cargo test --locked -p <crate>`.
- **Revisión de seguridad por otro proveedor** al cerrar las fases 1 y 2, con un
  encargo que contenga el código y no mis conclusiones. Es donde un error cuesta
  más.
- Pruebas de amenaza escritas antes que el código de la fase 2: encargo
  malicioso, permiso sin respuesta, reintento tras reconexión, nodo revocado en
  medio de un turno, ciclo entre tres equipos.

## Riesgos que no se resuelven solo con código

- **Extraer el controlador de GPUI (fase 4)** es el mayor riesgo técnico: ~6000
  líneas en `CodeView` y `phone.rs` llama a `code::link::*`.
- **Nada de esto se ha probado en Linux** (ni el sidecar ni los CLIs de los
  agentes en un servidor).
- **Términos de los proveedores** para usar suscripciones en un VPS.
- **Compatibilidad:** un PC o celular viejo no conoce lo nuevo. Se resuelve con
  `feature` en el Hello, pero hay que usarlo desde el primer día.

## Decisiones que te tocan

1. **¿Confianza asimétrica por defecto?** Recomendado: sí. Vincular no basta; el
   receptor da el permiso «puede mandarme tareas» aparte.
2. **¿VPS ahora o después de PC ↔ PC?** Recomendado: después. La fase 2 ya sirve
   para Mac ↔ Windows, y la 4 es la más cara y la menos probada.
3. **¿Solo equipos con el repo, o bundle desde el inicio?** Recomendado: primero
   «ya tiene el repo», bundle en la fase 3.
4. **Clave de un VPS en archivo 0600, o cifrada con una frase?** Una frase evita
   el robo del archivo, pero impide el arranque sin intervención.
5. **¿Relay propio?** Mientras no, la dirección de cada equipo se publica en el
   DNS de n0. Depende de cuánto te importe esa fuga de metadatos.
