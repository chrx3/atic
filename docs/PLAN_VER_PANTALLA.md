# Ver la pantalla de otro computador

Desde un computador vinculado en **Computadores** (`atic-kvm`, mouse y teclado
compartidos) se puede ver la pantalla del otro, también desde otra red: los
códigos de invitación de kvm ya vinculan entre redes y iroh pasa por relay
cuando no hay camino directo.

Se reutiliza lo que ya hace el celular:

- Captura y H.264 de la pantalla del PC: `apps/atic/src/phone_screen.rs`
  (`share`; macOS con ScreenCaptureKit + VideoToolbox, Windows con DXGI/BitBlt +
  OpenH264).
- Transporte `atic/video/2` (`crates/sync/src/video.rs`): un cuadro por stream,
  bitrate adaptable, descarte de cuadros atrasados.
- La ventana que decodifica y pinta (`PhoneScreen`).

## Fase 1: solo ver

### Transporte

- `atic-sync` expone `video::serve_screen(conn, share)` (atiende a quien pide
  ver; `share = Err(motivo)` rechaza y el motivo le llega al otro) y
  `video::watch_screen(endpoint, remote, …) -> ScreenView` (el lado que mira, el
  mismo `start_watcher` del celular). No cambia el protocolo ni el flujo del
  celular. `video_transport` pasa a público.
- `atic-kvm` depende de `atic-sync` (no hay ciclo: `atic-sync` no conoce kvm).
  Así todo lo de red queda en kvm y la pill solo pone quién comparte
  (`Service::set_screen_handler`) y contesta pedidos.
- El endpoint de kvm suma el ALPN `atic/video/2` (solo v2) con BBR en todo el
  endpoint, como el del celular: el ALPN no se sabe antes de aceptar.
- Solo se atiende a equipos **vinculados**; un desconocido se corta sin aviso
  (para que no llene la pantalla de pedidos).
- El `Hello` de kvm anuncia `CAP_SCREEN = "screen"`. Un equipo viejo no lo
  anuncia y la UI no le muestra «Ver pantalla»; si igual se intentara, su
  endpoint no ofrece el ALPN y la conexión falla limpia.

### Permiso (pregunta cada vez por defecto)

- Por equipo vinculado, en `kvm/share.json` de la pill (lo propio de
  Computadores ya vive ahí, no en `config.json`): `never` / `ask` (si falta) /
  `always`.
- Flujo: llega la conexión de video → kvm manda `Event::ScreenAsked { ask, id,
  name }` y espera la respuesta (`Service::answer_screen(ask, bool)`) hasta
  `SCREEN_ASK_TIMEOUT` (30 s); sin respuesta, rechaza y avisa con
  `Event::ScreenAskGone`. La pill contesta sola con `always`/`never`; con `ask`
  abre el notch en Computadores con la tarjeta del pedido: Aceptar, Rechazar y
  «Siempre para este equipo».
- Las conexiones mantienen el latido de iroh mientras se espera la respuesta.

### Mientras te miran

- `Event::ScreenWatched { on }` al empezar y al terminar; queda en el log de
  la pill.
- El tab de la pill dice «<equipo> ve tu pantalla» (punto rojo) mientras dure.
- Computadores (notch y Ajustes) muestra «<equipo> está viendo tu pantalla» con
  «Dejar de compartir» (`Service::stop_screen`, cierra la conexión de video).
- Pasar el permiso a «No» corta a ese equipo si estaba mirando; olvidar el
  equipo también.

### Mirar

- «Ver pantalla» en cada equipo conectado que anuncia `screen` (notch y
  Ajustes).
- La ventana es `PhoneScreen` generalizada (origen celular o computador): mismo
  hilo de decodificación; título «Pantalla de <equipo>», «Esperando a que
  <equipo> acepte…» hasta el primer cuadro, el motivo si rechazan, selector de
  pantalla si el otro tiene varias, y **sin entrada** (no manda mouse ni
  teclado). Cerrar la ventana deja de mirar.
- Quien comparte no apunta los toques del celular a la pantalla compartida
  (`share_with_computer`, sin `PointerAim`).

### Textos

Claves `pill.screen.*` en `assets/i18n/pill.{es,en}.json`.

### Cómo probarlo (dos equipos)

1. Los dos con esta versión, vinculados en Computadores (en la misma red, o
   con el código de invitación desde otra).
2. En A: Computadores → el equipo B → «Ver pantalla». En A se abre la ventana
   esperando.
3. En B se abre el notch con el pedido: Aceptar. A ve la pantalla de B; B ve el
   aviso y su tab dice que lo miran.
4. B: «Dejar de compartir» → la ventana de A muestra que se cortó. Probar
   también Rechazar, no contestar (30 s), «Siempre para este equipo» y el
   selector «Ver tu pantalla» en Ajustes (No / Preguntar / Siempre).
5. Desde otra red: lo mismo; la conexión va por relay (más lenta, el bitrate
   baja solo).

## Fase 2: controlar

Hecho en la pill (el resto lo decide el crate `atic-kvm`):

- Permiso aparte por equipo (`screen_control` en `kvm/share.json`, apagado por
  defecto y nunca heredado del de ver), con su switch «Puede controlar mi
  pantalla» en Ajustes → Computadores. Pasar el acceso a ver a «No» lo apaga
  también. Al arrancar, el servicio recibe el permiso guardado de cada equipo.
- Entrada por la sesión de kvm, no por el video: la pill manda
  `ScreenInput` (puntero normalizado 0–1, botones, rueda y teclas HID) y el
  crate decide solo cuándo hay control (vista activa, permiso, capacidad y
  área) y la pausa: mientras el dueño usa su equipo físico, el estado es
  `Paused`, se descarta la entrada del visitante y a los 1,5 s vuelve a `On`.
- Quien comparte le dice al crate qué monitor comparte con cada equipo
  (`set_screen_area`, en el espacio del cursor del sistema) al empezar y en
  cada cambio de pantalla, y `None` al terminar: es el mismo guardián de
  `PointerAim` del celular, ahora `Aim::{Phone, Computer}` en los dos caminos
  (software y hardware).
- La ventana del visor lleva el botón «Controlar» (apagado si el otro no lo
  permite; en pausa muestra «<equipo> está usando su equipo» y el cursor
  vuelve a ser el normal). Al apagarlo, al perder el foco o al cerrarla se
  suelta todo lo apretado (botones, teclas y modificadores); los movimientos
  van a ~60/s como mucho. Al volver de la pausa sigue solo.
- Quien comparte se entera: el tab dice «<equipo> controla tu pantalla» en
  rojo (antes que el aviso de que lo miran) y la franja de «te están mirando»
  pasa a «controla tu pantalla» (o «en pausa mientras usas tu equipo»), con el
  mismo «Dejar de compartir». El pedido de pantalla dice «ver y controlar» si
  ese equipo tiene el permiso.

Desde la 0.9.2, controlar y compartir el mouse son dos modos aparte:

- «Controlar» pide el permiso en el momento (`Msg::AskControl`, capacidad `ask_control`):
  el otro contesta Rechazar, Solo ver, Siempre o Aceptar. «Aceptar» vale mientras dure la
  vista; «Siempre» queda guardado. El switch de Ajustes sigue sirviendo.
- Con la ventana al frente, el gancho de `atic-kvm` manda todo el teclado al otro
  (`Grab::send_keys_to`), también ⌘Tab; Ctrl+Alt+Esc lo devuelve. Sin el permiso para
  escuchar el teclado, van las teclas que reciba la ventana, con los límites de abajo.
- Mientras se controla, el cursor no cruza por el borde (`Grab::pause_crossing`).

Límites del teclado (`apps/atic/src/screen_keys.rs`): se manda la posición
física de la tecla según la distribución US, así que con distribuciones
distintas en cada equipo un signo puede salir otro; las letras con tilde y la
«ñ» no tienen HID y se pierden; los atajos que captura el sistema del que
mira (⌘Tab, ⌘Espacio, la tecla Windows, Ctrl+Alt+Supr) nunca llegan a la
ventana. Solo van los modificadores izquierdos.

## Fase 3: extras

- Audio del sistema.
- Varias vistas a la vez y elegir calidad (ancho/bitrate) desde el visor.
- Pantalla completa y zoom en el visor.
- Portapapeles y archivos desde el visor (kvm ya los mueve).
- Ver desde el celular la pantalla de un computador vinculado a otro.
