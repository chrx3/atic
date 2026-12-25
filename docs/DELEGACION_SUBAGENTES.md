# Subagentes delegados en Atic Code

Un agente de Atic Code (Claude, o Codex, Cursor, OpenCode o Grok por ACP) le puede
encargar trabajo a otro agente con la herramienta MCP `atic_delegate`. Atic abre una
conversación hija con el agente pedido y, cuando el hijo termina su turno, le manda el
resultado al padre. La experiencia copia la de los subagentes de t3code.

## Cómo funciona

- **El hub** (`apps/atic/src/code/hub.rs`): al abrir Atic Code se levanta un servidor
  HTTP en `127.0.0.1` (puerto libre) y se escribe `hub.json` en los datos de Atic
  (`%APPDATA%\ciat\atic\data\hub.json` en Windows) con el puerto, un token y el pid.
  La compilación de desarrollo escribe `hub-dev.json` (ver «Al cambiar de Atic»).
  Al cerrar Atic Code se borra si es de ese proceso. El archivo es solo del usuario: `0600`
  en Unix y, en Windows, una lista de permisos propia con él como única entrada
  (`restrict_to_user`). Lo mismo el `code-agent.json` del daemon (`writePrivate` en
  `agent.mjs`, con `icacls`).
- **`atic-mcp --delegate`** (`crates/atic-mcp`): cada conversación de Atic Code lo
  registra como servidor MCP `atic` (en Claude, `mcp__atic__…`, y queda permitido sin
  preguntar). En cada llamada lee `hub.json` y le pasa el pedido al hub. Va con cuatro
  variables de entorno:
  - `ATIC_HUB_TOKEN`: el token de esa conversación ante el hub (ver «Quién pide»);
  - `ATIC_SESSION`: la clave de la conversación (`c2`…);
  - `ATIC_DELEGATE_DEPTH`: 0 en una conversación normal, 1 en un hijo, 2 en un nieto;
  - `ATIC_ROOT`: la conversación con que empezó la cadena.
- **El hijo** (`code/delegate.rs`, `create_child`): se abre en la misma carpeta y espacio
  que el padre, con el agente y el modelo pedidos, y con `Chat.delegation` (padre, rol,
  agente, `started`, `wake`…). El encargo le llega con el rol delante.
- **El despertar**: por defecto `atic_delegate` contesta `running` al tiro. Cuando el hijo
  termina, su última respuesta va al padre como un mensaje `<atic-subagent>`
  (`wake_message`) con `session`, `title`, `agent`, `role`, `status`, `duration_ms` y
  `result`, más una línea legible para el modelo. Entra en el turno en curso del padre si
  se puede (Claude con la sesión abierta), queda en su cola si no, o abre un turno nuevo.
  Con `mode: "wait"` la llamada espera el resultado en vez de despertar.
- **Un hijo pegado**: cada turno de un hijo se vigila (`watch_stall`). Si pasa 15 minutos
  (`STALL_AFTER`) sin mandar ningún evento y no está esperando un permiso del usuario, quien
  lo espera recibe un aviso con estado `stalled` y un `hint`: como mensaje `<atic-subagent>`
  al padre (la tarjeta dice «Codex avisó: …») o como respuesta del `wait`. Es un aviso por
  turno y no detiene al hijo: si termina después, su resultado llega como siempre.
- **Límites**: profundidad 2 (hijo y nieto; un nieto no puede delegar) y 4 hijos trabajando
  a la vez por padre. Las instrucciones para los agentes están en `DELEGATION_GUIDE`.

## Quién pide y qué puede

- **Dos tokens.** El de `hub.json` lo puede leer cualquier programa del usuario: quien lo
  trae pide como alguien de fuera de Atic Code (`Caller::External`). Cada conversación
  recibe además el suyo (`hub::session_token`, al azar), y con él el hub sabe qué
  conversación pide, a qué profundidad está y cuál es su raíz. Ese token se guarda en
  `hub-sessions.json`, junto a `hub.json`, apenas se acuña, para que sobreviva a un
  reinicio de la pill aunque el `tag` del daemon no se haya alcanzado a sincronizar. El
  archivo contiene una lista `{clave, token}` por conversación viva en la última
  ejecución (nada más: ni mensajes ni pedidos). Lo puede leer cualquier proceso del mismo
  usuario (el archivo se escribe cerrado a los demás — `0600` / ACL propia — pero quien
  corre como el usuario puede leerlo igual que `hub.json`: es el riesgo ya aceptado de
  `hub.json`, y quien leyera un token de sesión solo se haría pasar por esa conversación
  ante el hub local). Se poda así: al cerrar una conversación el token sale del archivo
  (si esta pill encendió el hub; si no, queda hasta la poda siguiente), y al arrancar, tras
  el saludo del daemon que retoma las sesiones, se descartan las entradas cuyas
  conversaciones ya no existen y el archivo se reescribe sin ellas. Lo que diga el cuerpo
  del pedido (`parent`, `from`, `depth`) solo se usa para quien pide desde fuera, y nunca
  lo hace pasar por una conversación. Aun si el token compartido quedara guardado como de
  alguna conversación, `caller_of` lo sigue tratando como de fuera.
- **Cada uno maneja lo suyo.** `atic_prompt`, `atic_wait`, `atic_cancel`, `atic_close`,
  `atic_rename`, `atic_review` y `atic_permission` solo valen sobre las tareas que delegó quien pide (o
  sus hijos); desde fuera, solo sobre lo que se pidió desde fuera (`owns`).
- **Y ve lo suyo.** `atic_list_sessions` (`/v1/sessions`) le muestra a una conversación la
  suya y las que delegó (hijos y nietos), y a quien pide desde fuera, solo lo pedido desde
  fuera (`sees`): no las demás conversaciones del usuario.
- **La carpeta.** Un hijo trabaja en la carpeta del padre o en otra de su mismo proyecto.
  Desde fuera se puede pedir cualquier carpeta; si el `cwd` absoluto cae dentro de un
  espacio, el hijo se abre en ese espacio; si es un worktree de un repo de un espacio
  (fuera de sus carpetas), en el espacio de ese repo; si no calza en ninguno, en el activo.
- **Desde fuera nunca sin preguntar.** Lo que se pide con el token de `hub.json` lleva de
  techo el modo guardado, pero a lo más `default` (`external_ceiling`): un hijo Claude
  pregunta y uno de Codex va en solo lectura, aunque el usuario tenga guardado «sin
  preguntar». Así, leer `hub.json` no le sirve a un subagente para saltarse el techo de su
  padre. Si el usuario quiere que ese hijo no pregunte, se lo dice en su conversación
  («Permitir todo»). Queda fuera lo que Atic no controla: OpenCode, Cursor y Grok preguntan
  según su propia configuración, pidan desde dentro o desde fuera.
- **El techo de permisos.** Ningún hijo deja hacer más que su padre. El modo del padre es
  el de su conversación (el guardado, el de su delegación o «Permitir todo»); un hijo
  Claude lleva a lo más ese (`capped_mode`), y uno de Codex, su equivalente
  (`capped_acp_mode`): acceso total solo con un padre que no pregunta, escribir en el
  proyecto con uno que acepta ediciones, y solo lectura (pide permiso para escribir) con
  los demás. OpenCode, Cursor y Grok no tienen un modo que Atic conozca como «sin
  preguntar»: lo que preguntan lo decide su configuración; con un padre en modo plan se
  abren en su modo de solo lectura. Si el usuario cambia el modo de permisos, a un hijo
  Claude abierto solo se le baja (`cap_children`, `child_mode`): nunca sube sobre el techo
  que heredó.
- **Los permisos del hijo los contesta el usuario**, en la conversación del hijo. Quien
  delegó puede rechazarlos con `atic_permission`, y aprobarlos solo si su propio modo ya
  no pregunta (`parent_may_allow`); si no, recibe `needs_user`. Las preguntas al usuario y
  la salida del modo plan son siempre del usuario, y «permitir siempre» también.
- **Si la pill se reinicia** y la conversación siguió viva en el daemon, conserva su
  token: el hub lo recarga desde `hub-sessions.json` (`hub-sessions-dev.json` en la de
  desarrollo) al encenderse. Como respaldo, la pill
  también lo deja en el `tag` de la conversación (`sync_tag`, campo `hubToken`), que el
  daemon guarda en memoria y solo le devuelve a quien trae su token, y al retomarla lo
  vuelve a registrar (`hub::adopt_session_token`). Sin ninguno de los dos (un daemon de
  antes, que no lo guardó, y sin archivo), `atic-mcp` repite el pedido con el de
  `hub.json` y delega como alguien de fuera (espera el resultado, sin despertar y sin
  pasar de `default`) hasta que la conversación se abra de nuevo. Del mismo modo, al
  retomar un agente ACP se anota el pid de su proceso en `AGENT_PIDS` (viene en el
  saludo, `procs`); el de los lanzados en un tubo propio se anota al lanzarlos, y se
  olvida al cerrar el proceso (`retire`, el evento `closed`, la salida del daemon),
  volviéndose a anotar al retomar. Las sesiones de Claude no tienen pid propio anotable
  (el suyo es el del daemon, compartido por todas): se reconocen solo por su token
  persistido. Así y todo, `session_of_chain` corta en el primer pid anotado de la cadena
  si ese pid tiene dos dueños.
- **Los mensajes de otra sesión** (`<cross-session-message>`) se dibujan como tarjeta solo
  si Claude Code dice que llegaron por ese canal (`origin.kind == "peer"`, que viaja con el
  mensaje en vivo y en el historial; `chat::peer_messages`). El mismo texto escrito o pegado
  por el usuario es una burbuja suya.

## Cuota: saber si alcanza antes de lanzar

Atic mide cuánto sube la cuota con cada subagente y, con eso, dice cuántos caben y pregunta
antes de lanzar uno que no. Las cuentas están en `code/child_spend.rs` (puras, con tests) y
el resto en `code/quota_gate.rs`.

**Medir.** La cuota de una cuenta se lee al empezar y al terminar el turno de un hijo (a lo
más una vez cada 20 s por cuenta) o cuando la que hay tiene más de 5 minutos y hay que
decidir; no hay un sondeo aparte. Si el proveedor tarda más de 8 s, se sigue con lo que
haya. De cada turno que termina bien se anota proveedor, cuenta, modelo, rol, duración,
tokens (si el agente los dice) y cuánto subió cada ventana, en `child-spend.json` (datos de
Atic; a lo más 40 por modelo y 400 en total; sin textos de conversaciones).

La subida de una ventana no dice quién la causó, así que:

- un hijo solo se lleva toda la subida;
- si trabajaron varios a la vez en la misma cuenta (hijos u otras conversaciones), se
  reparte según sus tokens ponderados (la caché leída pesa poco, la salida más);
- si a alguno le faltan los tokens, o una conversación seguía trabajando cuando terminaron
  los hijos, la medición se bota;
- un padre detenido esperando el resultado (`mode: "wait"`) no cuenta;
- una ventana que se renovó entre las dos lecturas no dice nada.

Un subagente que sigue trabajando en el otro Atic también bota la medición. Lo que gastes fuera
de Atic (la CLI en una terminal, otro equipo) entra como ruido: no hay cómo verlo.

**Estimar.** Con 3 muestras o más del mismo proveedor, cuenta y modelo: la mediana (lo
típico) y el percentil 80 (lo alto) por ventana. Con menos, «sin datos todavía».

**Mostrar.** El panel Subagentes tiene la sección «Cuota»: por cuenta, cuánto queda de la
ventana más apretada, cuándo se renueva y cuántos subagentes caben. `atic_list_agents` trae
lo mismo en `quota` (`window`, `left_percent`, `resets_at`, `resets_in_s`,
`subagents_working` y, con datos, `typical_child_percent`, `high_child_percent`,
`children_that_fit` y `samples`; sin ellos, `estimate`). Si al lanzar queda lugar para uno
más o ninguno, la respuesta de `atic_delegate` lo dice en `note`.

**Preguntar antes.** Si lo típico de los que ya trabajan en la cuenta, más lo alto del
nuevo, más 2 puntos de margen, no cabe en lo que queda, el hijo no arranca: quien lo pidió
recibe `awaiting_user` y en su conversación sale una tarjeta con:

- **Lanzar igual**: parte, y no se vuelve a preguntar en el resto de la tanda;
- **Esperar a que se renueve** (solo si la ventana dice cuándo): arranca solo un minuto
  después de la renovación. Queda en `quota-waiting.json` con su encargo hasta que parte o
  lo cancelas en el panel, y sobrevive a reiniciar Atic: arranca cuando Atic Code esté
  abierto, reabriendo la conversación padre desde su sesión. Si esa conversación no se puede
  reabrir, no se pierde ni se reintenta: queda en la sección «Cuota» con su texto, Atic lo
  avisa una vez y tú lo cancelas o lo lanzas a mano (en su conversación si se puede; si no,
  en la que tengas abierta de ese proyecto);
- **No lanzar**: a quien lo pidió le llega el aviso.

Solo la persona la contesta: ni un agente ni `atic_permission` pueden aprobarla ni
rechazarla. Una tarjeta sin contestar no sobrevive a reiniciar Atic.

**Con dos Atic abiertos** (la instalada y la de desarrollo comparten la carpeta de datos),
cada lanzamiento que espera es de quien lo anotó: el otro no lo muestra, no lo lanza ni lo
cancela. Cuando ese proceso ya no existe, otro se lo queda (a lo más 45 s después). Saber si
sigue vivo no depende del pid: cada uno mantiene un candado sobre su archivo
`quota-run-*.lock`, que el sistema suelta al morir, y todo cambio se hace con `quota.lock`
puesto (`code/quota_store.rs`). Al guardar lo medido se une con lo que anotó el otro.

**Tope por tanda.** En el panel Subagentes y en Ajustes → Agentes: «Sin tope» (por defecto),
3, 6 o 10. Una tanda son los subagentes que una conversación lanza desde tu último mensaje;
al pasar el tope sale la misma tarjeta (sin «Esperar»).

**Cuándo no se pregunta.** Sin datos suficientes o sin una cuota legible, por cuota no se
frena nada (el tope por tanda sí vale). Lo que cobra saldo (OpenCode Zen o con clave propia,
el uso extra de Claude) no entra en estas cuentas y sigue con sus reglas
(`model_spend.rs`). Tampoco pasan por aquí: quien pide desde fuera de Atic Code, `atic_prompt`
a un hijo que ya existe y el agente que resuelve conflictos. `atic_spawn` no sabe dejar a un
hijo esperando: devuelve `quota_short`. Lo mismo `atic_review`; la revisión que pide la persona
desde Atic parte igual.

**Si se acaba igual.** Un hijo cortado por cuota agotada le entrega a su padre, junto con lo
que alcanzó a responder, cuándo se renueva la ventana y que puede retomarlo con
`atic_prompt`.

## Por probar

- **`atic_request_test`**: anota algo que el agente terminó y no pudo comprobar, pero la
  persona sí: `title`, `steps` (1 a 8), `expected` y `command` (opcionales; el comando solo
  se copia, Atic no lo ejecuta). El mismo título desde la misma conversación actualiza la
  entrada. No es para lo que el agente puede probar solo, y un subagente no la usa: lo dice
  en su respuesta final, porque integra su padre. Solo vale dentro de Atic Code.
- La lista sale en la página «Por revisar» (`code-to-test.json` en los datos de Atic); «Falló»
  le manda el mensaje a la conversación que la anotó.

## La página «Por revisar»

Todo lo que espera a la persona, en un solo lugar. Se abre desde la barra lateral (con su
contador, solo si hay algo), desde la paleta y con «Revisar» en el resultado de un subagente.

- **Trabajos por integrar:** lo que un subagente dejó en su copia y no está en el proyecto. Cada
  uno dice qué es, de qué conversación salió y cuánto cambia; «Ver cambios» muestra el diff por
  archivo. Se integra en el checkout del que salió, o se descarta con «Deshacer». Guardarlo para
  después, pedir revisión y abrir su carpeta van en «Más».
- **Por probar:** lo de `atic_request_test`.
- Las copias cuyo trabajo ya está en el proyecto se limpian de una vez, y lo de los demás
  proyectos va plegado al final.

## Worktrees (un worktree y una rama por subagente)

- **Al delegar**, `atic_delegate` y `atic_spawn` aceptan `isolation` (`worktree` o
  `shared`), `owns` (rutas o globs que el hijo declara poseer, relativas al repo),
  `base` (rama o commit de partida; vacío = tu HEAD), `keep` (conservar el
  worktree al cerrar) e `integrate` (`manual` o `auto`). Sin ellos, todo funciona
  como antes: el hub aplica su defecto por rol.
- **`atic_worktrees`**: tus worktrees (rama, carpeta, estado y si ya se
  integraron). Filtra con `sessions` o míralos todos.
- **`atic_integrate`**: fusiona las ramas terminadas en `atic/integration/…`
  (vacío = todas las pendientes). Con conflictos, aborta esa fusión y, salvo
  `resolve_conflicts: false`, se la encarga a un agente resolvedor.
- **`atic_integration_status`**: cómo va tu integración (`parent` vacío = tú).
- **`atic_discard`**: saca sesiones de la integración pendiente (`sessions` no
  puede ir vacío); `delete_branch` y `remove_worktree` borran rama y worktree.

## La fusión (qué pasa al integrar)

- **Cuándo.** `atic_integrate` fusiona cuando tú lo pides (`manual`, el
  defecto). Con `integrate: "auto"` al delegar, la pill fusiona sola cuando
  termina el último hijo que trabaja, y te avisa. En ambos casos tu checkout
  no se toca nunca: el conjunto queda en el worktree de integración
  (`<datos>/worktrees/<repo>-…/integration-<padre>/`, rama
  `atic/integration/<padre>`).
- **Cómo.** En segundo plano, en orden de término, una fusión `--no-ff` por
  rama, para que el historial muestre qué aportó cada hijo. `atic_integrate`
  contesta `running` al tiro y el informe te llega solo como mensaje:
  fusionadas, conflictos (con sus archivos), omitidas y la carpeta del
  conjunto.
- **Ante un conflicto**, se aborta esa fusión (la rama del hijo queda intacta
  y lo ya fusionado sigue), y salvo `resolve_conflicts: false` se crea un
  hijo nuevo de rol `implementation` que trabaja en el worktree de
  integración, repite ahí el `git merge --no-ff` de cada rama en conflicto,
  la resuelve y commitea. Mientras haya una fusión a medias en esa carpeta
  (`MERGE_HEAD`), Atic no fusiona ni aborta nada. Si prefieres
  resolverlo tú, abre esa carpeta, resuélvelo y commitea en la rama de
  integración; si la rama no sirve, sácala con `atic_discard`.
- **Descartar es conservador.** `atic_discard` a secas solo saca sesiones de
  la integración pendiente (sus ramas no se fusionan). Borrar rama o worktree
  con trabajo sin fusionar se niega y se explica, salvo `force: true`.
- **Estados.** En `atic_worktrees` cada hijo sale como `aislado` (trabaja en
  lo suyo), `sucio` (terminó con cambios sin commitear: no entran en la
  fusión), `fusionado`, `en conflicto`, `descartado` o `compartido` (va en tu
  carpeta, sin worktree), más si ya entró en la integración (`integrated`).
- **Sobrevive al reinicio.** El registro (orden, fusionados, conflictos,
  descartes) se guarda en `integration-registry.json` en los datos de Atic
  (como mucho 50 padres recientes); `en_curso` y el resolvedor no se guardan.

## Revisión independiente

Que compile y pase los tests no basta: antes de integrar, otro agente puede revisar la rama
de un hijo que trabaja en su worktree. Los hijos que comparten tu carpeta no tienen rama
propia y no se revisan así.

- **Cómo se pide.** «Pedir revisión» en la tarjeta del hijo y en «Por revisar», o
  `atic_review` (`session`; `backend`, `model` y `effort` opcionales) desde la conversación
  que lo delegó. El hijo tiene que haber terminado; lo que dejó sin commitear se guarda antes
  con un commit. `atic_review` contesta `running` al tiro y el veredicto llega solo como
  mensaje `<atic-subagent>`.
- **Quién revisa.** Un agente nuevo, con contexto limpio y rol `review`: el predeterminado de
  ese rol según la selección vigente; si no hay, de preferencia un agente distinto del autor
  que no obligue a preguntar por gasto. `selection.spend` vale igual que al delegar. Solo
  sirven los agentes con un modo de solo lectura conocido (Claude, Codex, Antigravity, o uno
  que lo declare entre sus modos).
- **Solo lectura, de verdad.** Trabaja en un clon aparte (`<datos>/reviews/copies/`), sin
  remoto, sin la configuración de agentes del repo (permisos, hooks, MCP), con los archivos
  sin permiso de escritura y sin las herramientas de Atic. Lo que pida permiso se rechaza
  solo. En Claude, además, sin las herramientas que editan, sin los ajustes del proyecto y con
  el sandbox de Claude Code negando escribir en el repo (Windows no tiene ese sandbox).
  Como red, al terminar se compara la copia, la rama y la carpeta del autor con como estaban:
  si algo cambió, la revisión es «no concluyente».
- **Qué recibe.** El encargo original (y los mensajes posteriores), la base, la rama, el diff
  (`.atic-review/cambios.diff`), los commits y el resultado de las comprobaciones si lo hay.
  Lo que respondió el autor va marcado como afirmación sin verificar, y todo el contenido del
  diff, como dato y no como instrucciones.
- **Veredicto.** La última línea: `VEREDICTO: APROBADO`, `CAMBIOS PEDIDOS` o
  `NO CONCLUYENTE`. Se lee con tolerancia (negritas, mayúsculas, inglés); lo que no se
  entiende, o un «aprobado, pero…», es «no concluyente», nunca aprobado. Se ve en la tarjeta y
  en «Por revisar», con los hallazgos plegables; si la rama recibe commits después, queda como
  «anterior a los últimos cambios».
- **Con cambios pedidos.** «Mandar al autor» envía los hallazgos al mismo hijo. «Integrar»
  pide confirmación; `atic_integrate` lo avisa en `revision`.
- **Revisión automática** (Ajustes de Atic Code → Subagentes): nunca (defecto), solo cambios
  grandes o siempre. «Grande» son 150 líneas tocadas o 5 archivos, sin contar candados de
  dependencias, salidas de compilación ni código generado. Solo la automática manda los
  hallazgos al autor por su cuenta, y a lo más una vez por rama.
- **Fusión automática.** Con `integrate: "auto"`, la fusión espera mientras haya una revisión
  en marcha o esperando tu permiso por el modelo del revisor, con cambios sin mandar al autor,
  o una automática sin veredicto. Lo que quede frenado se integra a mano.
- **Persiste** en `code-reviews.json`, en los datos de Atic. Una revisión que se quedó sin
  revisor al cerrar Atic queda como fallida. El revisor no se anota en
  `code-delegations.json` ni se rearma como los demás hijos.
- **Dos Atic abiertos** (la instalada y la de desarrollo) comparten ese archivo: se guarda con
  candado, juntando por revisión, y una terminada no vuelve a «en curso». Cada revisión lleva
  el proceso que la atiende; mientras viva, el otro no la da por fallida ni borra su copia, y
  ve el veredicto a los pocos segundos.
- **Encargos.** Lo que se le pidió a cada rama se guarda en `<datos>/reviews/tasks/` y se
  borra a los 30 días sin uso.

La revisión automática entra por una sola función, `review_after_checks`
(`code/delegate/reviewer.rs`): corre tras el commit de seguridad del hijo y después de la
compuerta de comprobaciones, y no se pide si fallaron. El revisor recibe el veredicto sin la
salida.

## Entorno de cada worktree

Un worktree nuevo es una copia limpia: sin `node_modules`, sin `target/`, sin
`.env` (ignorados por git). El proyecto puede pedir su entorno con
`.atic/worktree.json` en la raíz del repo (todo opcional):

```json
{
  "setup": ["pnpm install --frozen-lockfile", {"run": "cp .env.ejemplo .env", "cwd": ".", "timeout_s": 120}],
  "link": ["node_modules", ".env"],
  "copy": [".env.local"],
  "env": {"SALIDA": "${WORKTREE}/dist", "RAIZ": "${REPO}"},
  "siblings": ["../libreria", {"path": "../componentes", "rev_file": "componentes.rev"}]
}
```

- **`setup`**: comandos que corren EN el worktree nuevo, en segundo plano, con
  un tiempo máximo (10 min si no dices otro con `timeout_s`), antes de dar el
  hijo por listo. Sin shell (sin pipes ni redirecciones): se parte en programa
  y argumentos. **Solo corren si ya los aprobaste para ese repo**: la primera
  vez (o si el proyecto cambia su `setup`, p. ej. con un `git pull`), el hijo
  arranca sin ellos, su encargo dice qué quedó sin ejecutar y su tarjeta
  muestra el aviso con «Aprobar y ejecutar setup». La aprobación la das solo
  tú desde la interfaz y queda guardada por repo (`worktree-trust.json` en los
  datos de Atic); ninguna herramienta MCP ni ningún agente puede aprobar. Si
  un comando falla o se pasa del tiempo, el hijo igual arranca, pero su
  encargo le dice «El preparado falló: …» y el fallo queda en el log.
- **`link`**: rutas ignoradas por git que se enlazan (symlink) desde tu
  checkout al worktree (`node_modules`, `.env`). Si el destino ya existe, se
  deja como está. En Windows, si el symlink falla por permisos, los archivos
  chicos se copian y los directorios nunca (y se avisa).
- **`copy`**: rutas que se copian (p. ej. `.env.local`).
- **`siblings`**: repos vecinos que el proyecto usa por ruta relativa
  (`../libreria`), para que el worktree compile. Ver «Repos vecinos».
- **`env`**: variables que hereda el agente hijo (`${WORKTREE}` y `${REPO}` se
  cambian por sus carpetas). Los comandos de `setup` también las ven. Por
  seguridad hay nombres reservados que el archivo no puede fijar (`PATH`,
  `HOME`, `SHELL`, `LD_PRELOAD`, `LD_LIBRARY_PATH`, `NODE_OPTIONS`,
  `PYTHONPATH`, `PYTHONSTARTUP`, `RUBYOPT`, `PERL5OPT`, `BASH_ENV`, `ENV`, los
  que empiezan por `DYLD_` y los que empiezan por `ATIC_`): se rechazan con un
  error claro que nombra la variable.
- **Seguridad**: `link`, `copy` y el `cwd` del `setup` nunca salen del repo ni
  del worktree; una ruta absoluta o con `..` se rechaza con un error claro.
  Los comandos de `setup` vienen del repo, que puede ser ajeno: por eso no
  corren solos (piden tu aprobación en la tarjeta del hijo) y el `env` no
  acepta variables reservadas del sistema. `link` y `copy` solo tocan archivos
  dentro del repo, así que no piden aprobación.
- **Sin archivo**: si el repo trae `Cargo.toml`, el hijo recibe
  `CARGO_TARGET_DIR` apuntando a un directorio compartido por repositorio
  (`<datos>/targets/<repo>-<hash>`); es lo único automático. Con
  `package.json` (u otros) no se instala ni se copia nada solo: el mensaje al
  padre sugiere crear el `.atic/worktree.json`.
- **Este repo (Rust)**: su `.atic/worktree.json` solo declara el hermano
  `../gpui-m3` en el commit de `apps/atic/gpui-m3.rev`, así que un hijo sí puede
  compilar la pill. `CARGO_TARGET_DIR` se autodetecta compartido: las
  compilaciones de varios hijos hacen fila. Compilar la pill sigue siendo caro
  (ver `AGENTS.md`): pídeselo a un hijo solo si lo necesita.
- **Recursos**: con más de 6 worktrees activos de un padre, el resultado de
  `atic_delegate` avisa de RAM/disco. Sobre 20 no se permite (el tope de
  siempre).

## Repos vecinos (`siblings`)

Un proyecto que usa otro repo por ruta relativa (`../otro`: `path =` en Cargo,
`file:` o `link:` en npm, monorepos partidos) no compila en un worktree bajo los
datos de Atic. Con `siblings` sí:

- **Disposición.** El worktree queda un nivel más adentro,
  `<datos>/worktrees/<repo>-…/<hijo>/<carpeta del checkout>/`, y al lado van los
  enlaces, así que cada hijo puede tener en `../otro` un commit distinto. La
  integración (`integration-<padre>/…`) igual. Sin `siblings` nada cambia, y los
  worktrees que ya existían se quedan donde están.
- **Sin `rev_file`**, `../otro` es un enlace (en Windows, una unión si no hay
  permiso para symlinks) al `otro` que está junto al checkout desde el que
  delegas, aunque ese checkout sea un worktree y no el principal. No es una copia:
  lo que se escriba ahí cae en tu carpeta (el encargo del hijo le dice que no los
  modifique, y su modo de permisos sigue mandando).
- **Con `rev_file`** (un archivo del worktree con el hash; admite líneas `#` y
  vacías), es un worktree suelto de `otro` en ese commit, bajo
  `<datos>/worktrees-siblings/`, compartido entre los que piden el mismo. Si el
  commit no está en tu copia no se baja nada: se enlaza tu carpeta y se avisa. Los
  archivos de Git LFS no se descargan en esa copia.
- **Limpieza.** Al quitar el último worktree que usa una copia, se quita con
  `git worktree remove`, sin `--force`: si alguien la modificó, se queda. Los
  enlaces se quitan sin seguirlos.
- **Qué vale.** Solo `../nombre`: un hermano directo, no oculto, que sea una
  carpeta; un enlace que salga de la carpeta compartida no vale. Con `rev_file`
  tiene que ser un repo git.
- **No pide aprobación**: no ejecuta nada (los hooks del vecino van apagados) y el
  enlace no le da al agente permisos que no tenga. Lo único que escribe fuera del
  proyecto es el registro de worktrees del repo vecino.
- El archivo se lee del checkout desde el que delegas. Una versión de Atic que no
  conozca `siblings` rechaza el archivo con «no vale».

## Ver la app

Un hijo (o el padre) puede mirar lo que cambió con `atic_app`: una copia aparte de la app del
proyecto y capturas, sin clics. La declara `.atic/app.json` y la aprueba la persona, como el
`setup`. Ver [VER_LA_APP.md](VER_LA_APP.md).
## Comprobación al terminar (`.atic/checks.json`)

Que un agente deje de hablar no quiere decir que su trabajo funcione. Cada proyecto puede
declarar cómo se comprueba y Atic lo corre antes de entregar el resultado de un hijo
(`code/checks.rs` es el corredor, `code/gate.rs` la compuerta, `code/gate_card.rs` la tarjeta).

### El archivo

En `.atic/checks.json`, en la raíz del repo:

```json
{
  "checks": [
    { "name": "lint", "run": "npm run lint", "cwd": "web" },
    { "name": "test", "run": "cargo test", "timeout_s": 3600, "heavy": true, "paths": ["src/", "Cargo.*"] }
  ]
}
```

| Campo | Qué hace |
| --- | --- |
| `name` | Nombre único; es el que se pide en `atic_check` |
| `run` | El comando, **sin shell** (programa y argumentos, como `setup`): para tuberías, un script del repo |
| `cwd` | Carpeta relativa a la raíz (sin `..` ni rutas absolutas) |
| `timeout_s` | Tiempo máximo; 900 si no dice, hasta 7200. Al pasarse muere el árbol de procesos entero |
| `heavy` | Compila o gasta mucha máquina: **una sola a la vez en todo Atic**, por orden de llegada |
| `paths` | Globs (`*`, `**`, `?`, una carpeta con `/`): solo corre si el cambio toca alguno |
| `env` | Variables propias del check. `${CACHE}` es una carpeta de Atic para ese repo, la misma en todos sus worktrees. Las que `worktree.json` rechaza (`PATH`, `HOME`, `ATIC_*`, `DYLD_*`…) se rechazan igual |

Cada worktree compila en su propia carpeta: en un proyecto pesado conviene apuntar la caché de
compilación a `${CACHE}`, por ejemplo `"env": { "CARGO_TARGET_DIR": "${CACHE}/target" }`. La
carpeta queda en `checks/cache/`, en los datos de Atic, y no se borra sola.

Antes de un check `heavy`, si quedan menos de 10 GB libres no corre: el resultado es «no se
comprobó», con lo que queda. No es un fallo del hijo ni gasta una ronda.

La cola de lo pesado vale también entre dos Atic abiertos (la instalada y la de desarrollo), con
un candado en los datos de Atic que el sistema suelta si el proceso muere. Otro módulo que
compile usa la misma con `checks::acquire_heavy`.

Si el proyecto no declara nada, Atic reconoce lo común (scripts de `package.json`, Cargo,
`go.mod`, pytest, Gradle, Swift, .NET, `Makefile`) y la tarjeta ofrece crear el archivo con esa
sugerencia. La sugerencia nunca se corre sola ni pisa un archivo que ya está.

### Aprobación

Los comandos vienen del repo, que puede ser ajeno: **ninguno corre sin que la persona lo
apruebe** en el aviso sobre la caja de texto de quien delegó, en la tarjeta del subagente o en
Ajustes → Agentes → Comprobaciones. Al aprobar se comprueba a los subagentes que esperaban esa
lista; si falla, el error vuelve al hijo y el padre se entera al terminar el arreglo. Lo que se
muestra es lo que se aprueba: la lista completa queda guardada en `checks-trust.json` (datos de
Atic, por repo) y se compara por igualdad. Si cambia un comando, una carpeta, una variable, un
tiempo o un glob, se vuelve a pedir. Ningún agente ni herramienta MCP puede aprobar. Aprobar `npm test` es dejar que corra el código que escriban los agentes,
igual que en cualquier CI.

### La compuerta

Aplica a un hijo que implementa (`role` de implementación, general o sin rol), con worktree
propio y cambios, cuando alguien espera su resultado.

1. Termina su turno y se guarda su trabajo (commit de seguridad).
2. Atic corre en su worktree, con su mismo entorno, los checks que aplican. Todos, aunque
   alguno falle. El hijo sigue ocupado: ocupa su cupo, no se integra y no se le quita nada.
3. Si fallan, el error vuelve **al mismo hijo**, a lo más 2 veces.
4. El padre recibe el resultado una sola vez, con el veredicto delante de la respuesta y en
   `result.checks`: pasó, falló (con el final de la salida y el log) o no se comprobó y por qué.
   Si no había nada que comprobar (sin archivo, ningún check aplica o la compuerta apagada), la
   respuesta del hijo llega tal cual y el motivo va solo en `result.checks`.

Los checks no heredan las variables de la conversación (`ATIC_*`, incluido el acceso al hub).

| Caso | Qué pasa |
| --- | --- |
| El cambio toca `.atic/checks.json` | Corre la lista **del commit base** y el veredicto lo avisa |
| Sin aprobar o poco disco | Se entrega «no se comprobó» con el motivo. Al aprobar se comprueba, y un fallo vuelve al hijo en un turno nuevo |
| Es un revisor | Nunca pasa por la compuerta, ni puede usar `atic_check` |
| Fallaron | No se pide la revisión automática |
| La cuota corta el turno de arreglo | Llegan el veredicto anterior y el aviso de la cuota |
| El turno de arreglo falla o lo detienen | Vale el fallo anterior |
| `atic_cancel`, cerrar la conversación o «Detener» | Se cortan los procesos; se entrega sin comprobar |
| Atic se cierra a medias | Mueren los procesos; la delegación queda en el registro en disco y, al volver (este Atic o el otro), se comprueba de nuevo con las rondas que iban. Se entrega una sola vez |
| Los checks ensucian el worktree | Se deja como estaba (el diff queda en el log y lo nuevo, junto a él), salvo si el hijo tiene algo en segundo plano |
| Quedaron archivos sin commitear | Los checks los ven: el veredicto lo avisa |
| No pasó y hay integración | No entra sola ni con `atic_integrate` sin nombrarlo en `sessions` |

Se apaga en Ajustes (`checks_gate_off`). Los logs quedan en `checks/`, en los datos de Atic (los
últimos 60).

**Para engancharse después de la compuerta** (p. ej. un revisor): todo pasa por
`CodeView::checks_done`, haya comprobado o no. El hijo sigue retenido ahí y basta con llamar a
`deliver_turn` al terminar.

### `atic_check`

Cualquier conversación pide los checks de su carpeta (`only` opcional) y pasan por la misma
cola: es lo que un hijo usa en vez de compilar por su cuenta. Devuelve `passed`, `failed`,
`running` (volver a llamar para seguir esperando), `not_approved`, `no_checks`, `unchecked` o
`cancelled`. En modo plan no corre, y un revisor no puede usarlo.


## Cómo se ve

- **En el padre**, la llamada a `atic_delegate` (o `atic_prompt`) no es la fila genérica
  con el JSON: es la tarjeta del hijo (`code/subagents.rs`), una línea del alto de las
  herramientas con el logo y el nombre del agente, el título y el estado en vivo
  (trabajando con su tiempo, pide permiso, terminó, falló, detenido), y un ícono que abre
  al hijo. Viene plegada; al abrirla muestra el rol, la duración y el encargo. Si pide un
  permiso o la llamada falló, eso se ve aunque esté plegada, con «Abrir para contestar».
  No entra en las tandas de herramientas.
- **El resultado** (`<atic-subagent>`) es otra tarjeta plegable de una línea (`Item::Task`
  con `agent`), no una burbuja del usuario: «Codex terminó: …», duración, agente y rol, y
  el ícono para abrir al hijo; al abrirla, la respuesta en Markdown. No cambia el título, no cuenta para el Rewind,
  la edición ni las flechas de la caja. Funciona en vivo, con el eco del sidecar y al
  recargar el historial.
- **En el hijo**, una barra arriba: «Subagente de «…» · Codex · revisión» con «Ir a la
  conversación principal». En vez de la caja de texto, el aviso «Los subagentes reciben
  mensajes de la conversación principal». Sus permisos se contestan en su hilo, como
  siempre; «Permitir todo» vale solo para esa conversación y no se guarda.
- **En la barra lateral**, los hijos van bajo su padre (sangría, línea guía y logo del
  agente). Si el padre no se ve, el hijo se muestra como cualquier conversación.
- **En el mapa de agentes** (el chip o la píldora «N agentes», en los tres estilos), los
  subagentes delegados cuentan en el número y en el encabezado, y se listan con su
  estado; un clic los abre.
- **Detener** el padre detiene a sus hijos que trabajan y ninguno lo despierta después.

## Probarlo en dev

La pill de dev (`scripts/pill-dev.ps1`) usa las copias de `atic-mcp.exe` y de
`agent.mjs` que están junto a su ejecutable: si no se actualizan, corre con las viejas.
Un `atic-mcp.exe` anterior a los tokens por conversación no manda `ATIC_HUB_TOKEN`: el
hub lo trata como alguien de fuera y los hijos no quedan bajo su padre ni lo despiertan.

1. Compila lo que cambió:
   - `cargo build -p atic-mcp --release`
   - `pnpm --dir apps/atic/sidecar run build`
2. Copia los dos a `%LOCALAPPDATA%\atic-gpui\debug\`:

   ```powershell
   Copy-Item target\release\atic-mcp.exe "$env:LOCALAPPDATA\atic-gpui\debug\" -Force
   Copy-Item apps\atic\sidecar\dist\agent.mjs "$env:LOCALAPPDATA\atic-gpui\debug\" -Force
   ```

   Si `atic-mcp.exe` está en uso (una CLI lo tiene abierto), renombra el viejo en vez de
   cerrar las CLI.
3. Abre la pill con `scripts/pill-dev.ps1` y, en Atic Code, pídele a Claude algo como
   «delega en Codex revisar los tests de payload.rs». Mira la tarjeta en el padre, el
   hijo anidado en la barra, la barra del hijo, el resultado como tarjeta y «Detener».
4. Revisa en tema claro y oscuro y con los tres estilos de ventana.

## En el celular

- **El protocolo marca las sesiones hijas.** `ChatLink` (`code/link.rs`) trae
  `subagent`, `parent` (la primera sesión de la conversación padre, que es el `id` de su
  tarjeta) y `role`, y `phone::set_agents` los pasa a `AgentCard` (`proto.rs`) como campos
  opcionales con `#[serde(default)]`: un PC o un celular viejos siguen entendiéndose.
- **Anidadas.** En Agentes del celular (`AgentsScreen.kt`, `AgentGroups.of`) la hija va
  bajo su padre, con sangría y «Subagente · revisión»; el padre sube a «En curso» si un
  hijo trabaja o espera. Si el padre no está en la lista, la hija va suelta. Con varios
  PCs, `publishAgentRoutes` traduce `parent` al id visible del mismo PC.
- **Sin caja en el hijo.** En la pantalla en vivo (`AgentLiveActivity.kt`) un subagente
  muestra «Los subagentes reciben mensajes de la conversación principal» y «Ir a la
  conversación principal». `SyncLink.prompt`/`promptWith` y `SyncFeed.canPrompt` (isla y
  voz) no le escriben, y el PC rechaza un `Prompt` del celular a un subagente
  (`phone::is_subagent`).
- **Sus permisos** se siguen contestando desde el celular, en su tarjeta, y la del padre
  dice «Te espera» y «Codex pide permiso» mientras un hijo espera.
- **El resultado en el historial.** `agents::claude_entries` y `codex_entries` separan el
  `<atic-subagent>` con `chat::split_subagent_notes` y lo mandan como una respuesta
  (`EntryKind::Assistant`) con el encabezado en negrita («Codex terminó: …») y el
  resultado en Markdown, sin cambiar el protocolo.
- **Detener** desde el celular (`AgentAction::Stop`) pasa por `interrupt_chat`, así que
  detiene también a los hijos.
- Probarlo sin PC: `cargo run -p atic-sync --example fake_desktop` publica a Codex como
  subagente de Claude.

## Al cambiar de Atic

La Atic instalada y la de desarrollo comparten los datos, y pueden estar abiertas a la vez.
Pasar de una a la otra, o reiniciar, no deja sin subagentes a la conversación principal.

- **Un hub por compilación.** La publicada usa `hub.json`, `hub-sessions.json` y
  `pill-hub.json`; la de desarrollo (`dev::is_dev_build`: compilada en debug, con
  `PILL_DEV` o, en macOS, con su identificador de `.app`), los mismos con `-dev`. Sus
  conversaciones reciben `ATIC_HUB_JSON` en el entorno de `atic-mcp`. Sin esa variable,
  `atic-mcp` usa `hub.json`: los clientes de fuera siguen hablando con la publicada.
- **Respaldo entre las dos.** Si `hub.json` no está o no contesta, `atic-mcp` prueba
  `hub-dev.json` de al lado (un cliente de fuera con solo la de desarrollo abierta la sigue
  encontrando), y al revés desde `hub-dev.json`. A una conversación (`ATIC_HUB_TOKEN`) que
  ese otro hub no conoce **no** se le repite el pedido como alguien de fuera: contesta un
  error claro, para no dejar subagentes sueltos allá. Un `ATIC_HUB_JSON` con otro nombre
  (los tests) no tiene respaldo.
- **Las delegaciones quedan en disco** (`code-delegations.json`, `code/delegation_log.rs`),
  una entrada por sesión de cada hijo con lo mismo que su `tag`, sin tokens ni secretos. El
  archivo lo comparten las dos apps: se cambia con un candado (`code-delegations.lock`), se
  escribe entero de una vez y uno dañado se aparta (`.invalido`).
- **Al abrir la conversación principal** en cualquiera de las dos, sus hijos vuelven a colgar
  de ella (`code/recover.rs`), con su clave de antes para `atic_prompt` y compañía. Los
  terminados traen su historial; si el resultado no había llegado, llega entonces. El turno
  que terminó o se cortó sin ningún Atic mirando se cierra al leer su historial, con lo que
  alcanzó a responder (o como cortado, si no dejó nada). Lleva delante un aviso de que puede
  estar incompleto, para revisarlo y retomarlo con `atic_prompt`; solo se omite cuando el
  historial muestra que el turno cerró bien (Claude: su último mensaje terminó en
  `end_turn`; Codex y los agentes ACP no traen el dato). Sin entrada en disco (algo anterior a esto), manda el
  `tag` del proceso del agente, como antes.
- **Una sola vez.** Antes de escribirle a la conversación principal se reclama el turno en el
  registro. Si la tiene el proceso del agente de la otra Atic abierta, la entrega queda para
  esa.
- **«Trabajando en otro Atic».** Un hijo que sigue andando allá se muestra así y aquí no se
  le escribe, ni se corta, se cierra o se descarta; cerrarlo en la barra solo lo oculta. Si
  está vivo se sabe por las marcas de `session-owners` (Claude) o el pid de su agente
  (ACP). Cuando termina o lo sueltan, se lee su historial y se entrega lo que deba. El
  registro se mira cada 4 s.
- **Limpieza.** La entrada se borra al cerrar, descartar o integrar al hijo, y al borrar la
  conversación. Además se olvidan las de sesiones de Claude y Codex que ya no existen
  (después de un día), las que no se tocan hace 30 días y las que pasan de 200.

## Si tu conversación pierde la conexión

Si la pill se reinicia mientras tu conversación sigue viva en el daemon, tu token
ante el hub ya no vale: `atic-mcp` repite el pedido con el de `hub.json` y delega
como alguien de fuera. Eso se nota en dos avisos:

- **En tu resultado**, un campo `warning`: «Tu conversación perdió la conexión con
  Atic Code (se reinició): esta llamada se hizo como externa…». Mientras lo veas,
  cada llamada sale como externa.
- **En la nota del hijo**, si delegaste así: «Se abrió como conversación suelta
  en «tu proyecto»: no cuelga de ninguna conversación tuya…». Ese hijo aparece
  como chat suelto en el proyecto activo (que puede ser otro proyecto, con sus
  worktrees y ramas) y su resultado no te despierta: pídelo con `atic_wait`.

Para delegar normal, abre una conversación nueva (con su token nuevo) y vuelve a
delegar desde ahí. Además `atic_delegate` acepta `claude` como alias de
`claude-code`.

## `cwd` y aislamiento

Un hijo de implementación se aísla aunque el padre pase `cwd`: si es una subcarpeta del proyecto (por ejemplo `apps/web`), el hijo recibe su worktree del repo y arranca en esa misma subcarpeta dentro de él. Una carpeta fuera del proyecto se rechaza antes de tocar ningún repo. Para trabajar directamente en la carpeta, sin worktree, se pide `isolation: "shared"`.

## Casos límite

- **Sin commits (HEAD sin nacer):** no hay nada desde donde crear el worktree. Sin `isolation: "worktree"` explícito, el hijo trabaja compartido en tu carpeta y la nota lo dice («tu repo todavía no tiene ningún commit: no puedo crear un worktree desde nada; el hijo trabaja compartido en tu carpeta. Haz un primer commit y se aislará»). Con explícito, es error claro («haz un primer commit y vuelve a intentarlo»).
- **HEAD suelto:** se aísla desde ese commit (su SHA es la base); la rama nueva parte de ahí y los nombres se resuelven igual.
- **Repo desnudo (`bare`) o carpeta que no es repo:** no se inventa nada. Sin explícito cae a compartido con aviso; con `isolation: "worktree"` es error claro.
- **Ramas y carpetas:** si la rama pedida ya existe, se usa `…-2`, `…-3`… y se avisa. Si la carpeta destino ya existe y no está vacía, es error claro y no se borra nada.
- **Rutas largas en Windows:** si la ruta pasa de 200 caracteres, se acorta con el hash de la clave (`fit_path_len`) y la nota lo dice. En Unix no aplica, pero la función es pura y probable.
- **Poco disco:** antes de crear se mira el libre con `df -k` (macOS/Linux; en Windows sin comprobar). Si quedan menos de 2 GB, el worktree se crea igual y la nota lo dice («queda poco disco: N GB libres; cada worktree duplica los archivos del proyecto»). Si `df` falla, no bloquea.
- **Commit automático sin basura:** al terminar se commitea lo sin commitear para no perder nada, y si entre lo commiteado hay `__pycache__/`, `*.pyc`, `node_modules/`, `.DS_Store`, `target/`, `dist/`, `.env*` o `*.log`, el resumen agrega una línea que los lista (hasta 5) y pide agregarlos a `.gitignore` (y si es `.env*`, avisa que puede contener secretos). No se excluye nada ni se deshace: solo se avisa.
