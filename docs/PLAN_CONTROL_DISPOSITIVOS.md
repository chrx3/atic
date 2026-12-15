# Control entre dispositivos: plan

Plan escrito el 2026-11-28.

**Avance al 2026-12-15** (sin probar con dos equipos reales, en un teléfono ni
en Windows; el código de Windows solo pasa `cargo check`):

- Fase 1: `Msg::Approach` (borde que avisa, ≤30/s, `CAP_APPROACH`), franja en
  el borde de entrada, gota del cruce a ~620 ms sin rebote, brillo rojo cuando
  te miran, ruta y latencia del enlace (`Service::link_quality`). Falta
  normalizar DPI y sincronizar modificadores y Bloq Mayús.
- Fase 2: documento `layout3` compartido (`CAP_LAYOUT3`, `Msg::Layout3`,
  `Msg::Exit`), cruce solo en el solape, varios equipos a la vez
  (`Service::set_share`), cadena A–B–C y lienzo arrastrable en Ajustes
  (`layout_canvas.rs`). Pendiente: la rotación quedó a medias (el `Exit` de
  un equipo girado no se des-rota y los `Move` no se rotan; hoy nada pone
  `rot` ≠ 0), en una esquina un empuje en diagonal avisa un solo lado, y un
  equipo olvidado puede volver al documento si otro lo sigue mandando (no se
  muestra ni se cruza a él). «Identificar» no está.
- Equipo simulado: un segundo proceso en el mismo equipo hace de otro frente a
  la pill real, sin tocar mouse ni portapapeles ([`EQUIPO_SIMULADO.md`](EQUIPO_SIMULADO.md)).
- Fase 3: `xfer2` (progreso, velocidad, cancelar, pausar y reanudar tras un
  corte) y `clip2` (acuse e historial de los últimos 5). El arrastre al borde
  envía al soltar. Falta la carpeta común, que se decide aparte.
- Fase 4: hasta 60 fps, cuadro viejo a 200 ms (500 ms por un enlace lento),
  puntero aparte (`screen_cursor`), toque (`touch`) y el celular como un
  rectángulo más del lienzo (`cursor_in`, `Service::set_virtual`,
  `phone_cursor.rs`). Falta el codificador por hardware de Windows y medir la
  latencia. Un modificador apretado antes de cruzar al celular no cuenta allá.
- Fase 5: cámara y micrófono del celular (`camera`, `mic`), apagados de fábrica
  y con permiso en cada pedido; ventana de cámara y pista de reunión. Falta la
  salida para OBS.

Sale de tres revisiones
de solo lectura del repo (mejoras al control entre equipos, celular como monitor,
celular como cámara y micrófono) y de los prototipos de `docs/demos/compartir/`,
cuyo README lista lo que cada uno pediría al protocolo. Las rutas y líneas son
las que citaron esas revisiones.

El plan de agentes en otros equipos (`docs/PLAN_AGENTES_REMOTOS.md`) está en
pausa y no se toca aquí.

## Qué queremos

1. **Mejorar el control entre equipos:** el cruce del cursor, el orden de las
   pantallas, el portapapeles y los archivos, con animaciones al pasar.
2. **Celular como monitor:** una segunda pantalla de verdad, con toque y teclado.
3. **Celular como cámara y micrófono** del PC o el Mac.

## Lo que ya tenemos

- **kvm** (`crates/kvm`): cruce por borde con `Enter{side, along}`, `Move`,
  `Button`, `Wheel`, `Key`, portapapeles (1 MB texto, 20 MB PNG) y archivos por
  una corriente propia. Todo por iroh, cifrado y sin cuentas.
- **Pantalla PC → celular con toque**, ya funcionando: captura y codificación por
  hardware en Mac (ScreenCaptureKit + VideoToolbox), decodificación por hardware
  en Android (MediaCodec con `KEY_LOW_LATENCY`), transporte `atic/video/2` con
  BBR, varios monitores (`ScreenInfo`/`SetMonitor`) y puntero absoluto
  (`InputEvent::PointerTo`) inyectado con SendInput y CGEvent.
- **Cámara en el protocolo, sin usar:** `VideoSource::Camera` (`video.rs:77-80`)
  existe y nada lo emplea. La feature `PHOTO` ya deja que el PC pida una foto.
- **Consentimiento ya resuelto:** el PC pide (`PcRequests`) y el celular acepta
  en cada sesión. Android 14+ no deja crear un servicio de cámara o micrófono en
  segundo plano, así que el PC no puede encenderlos a escondidas.
- **Compatibilidad hacia atrás:** `read_msg` salta los mensajes desconocidos
  (`kvm/proto.rs:198-218`) y las capacidades (`layout2`, `held`) gatean lo nuevo.

## Lo que falta o falla hoy

Del control entre equipos:

- **Una imagen copiada bloquea el mouse.** `ClipImage` (hasta 32 MB en base64) va
  por el mismo stream que `Move` y `Key` (`service.rs:223`). Probable bug.
- **Un mensaje por evento.** No se juntan los `Move` y se hace `flush` por mensaje
  (`proto.rs:162`).
- **Fallos en silencio:** un portapapeles sobre el tope devuelve `None` sin avisar
  (`clip.rs:119,124`), y `send_files` sin enlace no emite nada (`service.rs:929`).
- **Sin nada visible al cruzar.** No hay overlay: solo cambia el texto del tab. En
  macOS el cursor queda congelado y visible en el borde (`macos.rs:463`).
- **El layout es un lado y `along`.** No hay solape real, rotación, ni más de dos
  equipos (`Service.share` es `Option<Share>`, `Grab.side` es un solo lado). El
  mapeo entre pantallas de distinto tamaño es proporcional, no geométrico.
- **Archivos sin progreso, cancelar ni reanudar,** y el arrastre al borde envía en
  cuanto toca, sin esperar a que se suelte (`source.rs:155`).
- **Sin normalizar DPI ni sensibilidad,** ni sincronizar modificadores y Bloq Mayús.

Del celular como monitor:

- **El toque es un mouse, no touch.** No existe `InputEvent::Touch`.
- **30 fps** (`SHARE_FPS`, `phone_screen.rs:660`) y el puntero va dentro del video.
- **Windows codifica por CPU** (OpenH264) y captura con DXGI sin probar. Es lo que
  impide 60 fps sostenidos.
- **No hay pantalla virtual:** hoy solo se puede espejar.

Del celular como cámara y micrófono:

- **Android no tiene cámara propia** (ni CameraX ni permiso `CAMERA`).
- **No hay audio por la red** (ni Opus ni AAC). `MicRecorder` graba a 16 kHz para
  reuniones.
- **No hay dispositivo virtual** en el PC.

## Reglas de compatibilidad (valen para todas las fases)

- **No se cambia el ALPN `atic/kvm/1`.** Todo mensaje nuevo solo se manda si el
  otro anunció la capacidad (`layout3`, `xfer2`, `clip2`…), igual que `layout2` y
  `held`. Si no, el equipo viejo lo descarta en silencio.
- **`share.json` conserva `sides`,** derivado para pares adyacentes, y agrega el
  documento nuevo con `#[serde(default)]`.
- **Cada variante nueva de `Msg` toca el `match` de `Target::handle`**
  (`target.rs:94`).
- **No cambiar la semántica de `Enter.along`.** Si el origen lo calcula en el
  sistema del destino con `Hello.screens`, un destino viejo sigue funcionando.
- **Una prueba de compatibilidad de `Hello` y `Msg`** en `proto.rs`, siguiendo
  `el_saludo_nuevo_y_el_viejo_se_entienden`, antes de agregar mensajes.

## Fases

Los tamaños son relativos (S, M, L), no fechas. Cada fase termina con **una sola
compilación** de la pill, avisando antes (4 a 10 minutos y mucha memoria; ver
AGENTS.md). Los crates se validan con `cargo test --locked -p <crate>`.

### Fase 0: arreglos baratos y seguros (S cada uno)

Ninguno rompe compatibilidad. Se compila una vez al final.

- Mandar las imágenes del portapapeles por una corriente aparte, y gatearlo por
  capacidad (a un equipo viejo se le sigue mandando como hoy).
- Juntar los `Move` cada 4 a 8 ms y quitar el `flush` por mensaje (solo emisor).
- Avisar lo que no se pudo enviar: portapapeles sobre el tope y `send_files` sin
  enlace.
- Esconder el cursor congelado en macOS.
- Pruebas: geometría con alturas distintas, compatibilidad de `Hello`/`Msg`, y la
  del bloqueo imagen/`Move`.

### Fase 1: el momento del cruce (M)

Lo que ya se ve en `traspaso-cursor.html`.

- **Overlay:** una ventana `PopUp` transparente por pantalla, con clics pasantes
  (precedentes en `spread.rs:73`, `main.rs:8223`, `win32/win.rs:205`).
- **Borde que respira** (tira de ~14 px, `Tween` a ≤30 fps y quieto en reposo) y
  **anillo de quién tiene el control** (`Event::Controlled` ya lo informa).
- **Estela:** buffer de ~10 posiciones muestreadas a ≤60 Hz por un atómico,
  nunca `cx.notify()` por evento. Es lo de menor valor y va al final.
- `Msg::Approach{side, along}` para encender el borde del destino antes de cruzar,
  más presencia (RTT, quién controla).
- Normalizar DPI y sensibilidad entre un Mac en puntos y un PC en píxeles, y
  sincronizar modificadores y Bloq Mayús al cruzar.

Antes de dibujar nada, leer `.claude/skills/transiciones-fluidas/SKILL.md` y el
skill `m3-expressive-gpui`: una vista hermana, nunca en la raíz de la pill, y
revisar tema claro y oscuro.

### Fase 2: layout libre y más de dos equipos (L)

El de `ordenar-pantallas.html`.

- **Documento nuevo** `layout3`: `devices:[{id, x, y, w, h, rot}]` en unidades
  lógicas normalizadas por DPI, con un `rev`. Las aristas se derivan por par.
- **El cruce solo ocurre dentro del solape** y se mapea linealmente entre los dos
  intervalos. Fuera del solape no cruza.
- **Rotación** del celular o de un monitor: se reorientan `side` y `along`.
- **Más de dos equipos (cadenas A–B–C):** `Service.share` pasa a un mapa y
  `Grab.on_move` se generaliza. El equipo físico es el controlador y mantiene el
  grafo. Un `Exit{side, along}` nuevo reemplaza a `Back` (que queda como el caso
  del lado de entrada) y el controlador abre el enlace a C bajo demanda.
- **Lienzo en Ajustes** con imán, guías, franja de cruce e «Identificar».
- Pruebas de integración con tres `Service` (como las de `service.rs:1068`).

### Fase 3: portapapeles y archivos (M)

- **Archivos `xfer2`:** `Offer.id`, `Progress{have}`, `Cancel`, `Resume{offset}` y
  `Ack`, sobre una corriente bidi. Tarjeta de transferencia con velocidad y tiempo
  restante.
- **Portapapeles `clip2`:** `ClipMeta{seq, size, ts}` y `ClipAck`, más un
  historial en `computers.rs` con los últimos 5.
- **El arrastre al borde espera a que se suelte** y devolverlo cancela el envío.
- **Carpeta común** («Atic Drive» del prototipo): queda fuera hasta cerrar el
  diseño del inventario y el estado «solo aquí / en todos». Se decide aparte.

### Fase 4: celular como monitor, sin driver (M a L)

Lo que se logra sin instalar nada.

1. **Medir de extremo a extremo** con la infraestructura actual (Mac, 30 fps) y
   subir a 60 fps. Bajar `STALE` de 500 ms a unos 200 ms. Las cifras de 60 fps y
   menos de 100 ms son estimaciones, no mediciones.
2. **Puntero del PC aparte,** como mensaje liviano a ~60 Hz que el celular dibuja
   encima (ya listado como pendiente en `PANTALLA_CELULAR.md:62`).
3. **Cruce del cursor hacia el celular,** reutilizando `source.rs` y `layout.rs`:
   el celular entra en el lienzo de la fase 2 como un rectángulo más. El PC deja
   de mostrar el cursor y manda `PointerTo` al celular.
4. **`InputEvent::Touch{id, phase, x, y, pressure}`** negociado por capacidad:
   Windows con `InjectTouchInput` o `InjectSyntheticPointerInput`; macOS **emulado
   con mouse y rueda** (no hay API pública de touch).
5. **Orientación:** el celular manda siempre en el espacio de la imagen mostrada
   y no necesita conocer la rotación.
6. **Windows:** codificador y decodificador por hardware con Media Foundation
   (NVENC, QuickSync, AMF). Es la pieza más cara (L) y la que habilita 60 fps
   allá. En Mac ya está.

Esto es un **espejo de una región o de un monitor físico,** no un monitor: las
ventanas no se «mudan» al celular. La experiencia completa viene con la fase 7.

### Fase 5: celular como cámara y micrófono, sin driver (M cada una)

Lo que sirve a Atic, a las reuniones y a OBS sin tocar el sistema.

1. **Android:** cámara con CameraX → MediaCodec, con foreground service tipo
   `camera`, permiso `CAMERA` y una feature `CAMERA` apagada por defecto
   (el PC pide, el celular acepta por sesión, como la pantalla). Se manda por
   `atic/video/2` con `VideoSource::Camera`.
2. **PC:** ventana de cámara (patrón de `phone_screen.rs`) y el cuadro disponible
   para grabar o mezclar en las reuniones.
3. **Audio:** AudioRecord a 48 kHz mono y Opus por un canal nuevo, con el reloj de
   sesión común para sincronizar con el video. El micrófono del celular pasa a
   ser una pista de reunión en `crates/audio`.
4. **Controles:** cámara frontal o trasera, resolución, flash, zoom, y ahorro de
   calor (720p30, 2 a 4 Mbps, pantalla atenuada). Un mensaje `VideoControl` nuevo.
5. **Privacidad:** indicador visible en el celular (notificación con botón de
   parar) y en el PC («recibiendo cámara de X»); si se cierra la ventana, se corta.
6. **Salida para OBS** (RTSP, SRT, NDI o captura de la ventana) en M a L. Con OBS
   en medio, Zoom, Meet y Teams ven una cámara virtual sin que Atic firme nada.

Latencia objetivo, también estimada y sin medir: 150 a 250 ms en LAN y menos de
400 ms por relay.

### Fase 6: dispositivos virtuales de verdad (L cada uno, con riesgo de distribución)

Exige decisiones de firma e instalación. Va al final a propósito.

| Pieza | Camino | Riesgo |
| --- | --- | --- |
| Monitor virtual en macOS | `CGVirtualDisplay`, API privada que usan DeskPad y BetterDisplay | Apple puede romperla sin aviso; no sirve para la Mac App Store; hay que probar cómo la captura ScreenCaptureKit trata una pantalla virtual |
| Monitor virtual en Windows | Instalar Virtual-Display-Driver (MIT, firmado vía SignPath) como opcional, o un IddCx propio | Un driver propio exige firma por Partner Center con certificado EV; el de terceros puede dar pantalla negra tras actualizar el driver de la GPU |
| Cámara virtual en Windows 11 | `MFCreateVirtualCamera` con un `IMFMediaSource` propio (crate `windows`) | Solo Windows 11; Windows 10 exige un filtro DirectShow de 32 y 64 bits |
| Cámara virtual en macOS | CoreMediaIO Camera Extension (target Swift aparte, perfil de aprovisionamiento) | Aprobación manual del usuario y la app en `/Applications`; no pude confirmar con Apple si exige Developer ID |
| Micrófono virtual | **Integrar VB-Cable (Windows) o BlackHole (macOS)** ya instalados | Depende de terceros; un driver propio es XL (certificado EV, y un cambio de confianza del kernel de Windows desde abril de 2026 que no verifiqué) |

## Cómo repartirlo entre subagentes

Un dueño por archivo, para que no se pisen:

| Pista | Toca | Agente sugerido |
| --- | --- | --- |
| Protocolo kvm (fases 0, 2, 3) | `crates/kvm` (`proto.rs`, `service.rs`, `layout.rs`, `files.rs`, `clip.rs`) | Claude: es el código más delicado |
| UI del cruce (fase 1) | overlay, `computers_notch.rs`, `computers.rs` | OpenCode (diseño) |
| Lienzo de pantallas (fase 2) | Ajustes, `computers_settings.rs` | OpenCode (diseño) |
| Video y toque (fase 4) | `crates/sync/src/video.rs`, `phone_screen.rs`, `platform/*/control.rs` | Claude |
| Codificador de Windows (fase 4) | `crates/capture` | Codex |
| Android: cámara, audio, toque | `atic-android` | Claude |
| Dispositivos virtuales (fase 6) | targets nuevos por SO | uno por SO, tras decidir la firma |

Reglas del proceso:

- **Una compilación por fase,** avisando antes. Nunca dos a la vez.
- **Revisión por otro proveedor** al cerrar la fase 2 (geometría y compatibilidad)
  y antes de cualquier driver o extensión de la fase 6.
- **Lo de Windows no se puede validar en este Mac.** Toda pieza de Windows queda
  marcada como «compila, sin ver funcionar» hasta que se pruebe en un PC.
- Los prototipos de `docs/demos/compartir/` son la referencia visual. Faltan los
  de monitor, cámara y micrófono; se pueden agregar antes de implementar.

## Riesgos que no se resuelven solo con código

- **API privada de macOS** para el monitor virtual: se puede romper con cualquier
  versión.
- **Firma de drivers en Windows** (certificado EV, Partner Center): el mayor costo
  de distribución de todo el plan.
- **Nada de lo de Windows se ha visto funcionar** (DXGI, codificación, inyección).
- **Play Store** puede revisar el uso de servicios de cámara y micrófono.
- **Los números de latencia y fps** de las fases 4 y 5 son estimaciones.

## Decisiones que te tocan

1. **¿Empezamos por la fase 0?** Recomendado: sí. Son arreglos chicos, uno de ellos
   un probable bug (la imagen que bloquea el mouse), y no rompen nada.
2. **Monitor: ¿sin driver primero (fase 4) y el virtual después (fase 6)?**
   Recomendado: sí. El espejo con cruce de cursor y toque ya se siente como una
   pantalla extra, y el virtual de Mac se agrega después sin rehacer nada.
3. **Cámara: ¿basta con OBS para Zoom y Meet, o quieres cámara virtual propia?**
   Recomendado: OBS por ahora; la cámara virtual propia cuesta una extensión de
   sistema en Mac y COM en Windows.
4. **Micrófono: ¿aceptas depender de VB-Cable y BlackHole?** Recomendado: sí. Un
   driver propio es de lo más caro y de menos valor.
5. **Windows: ¿Virtual-Display-Driver de terceros o un IddCx propio?** Recomendado:
   el de terceros como instalación opcional.
6. **¿Entra «Atic Drive» (carpeta común) en este plan o queda para después?**
   Recomendado: después. Primero la fase 3.
