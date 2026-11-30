# Prototipos «Compartir» — próxima generación

Se abren con doble clic (`file://`): sin build, sin servidor, sin dependencias.
Solo datos simulados y JS plano. Textos en español de Chile con tuteo.

| Archivo | Qué muestra |
| --- | --- |
| `index.html` | Índice con las 6 tarjetas y switch claro/oscuro. |
| `celular-pantalla.html` | El Pixel como pantalla de verdad: ventana en el PC, segunda pantalla y trackpad inverso. |
| `ordenar-pantallas.html` | Lienzo para ordenar equipos con imán, guías, franja de cruce, rotación e identificar. |
| `traspaso-cursor.html` | El momento del traspaso con tu mouse real: estela, borde que respira, quién tiene el control. |
| `portapapeles.html` | Copiar y pegar entre equipos con viaje visible, historial de 5 y límites. |
| `archivos-nube.html` | Envío de archivos con progreso + Atic Drive con el Pixel casi lleno y optimización. |
| `mis-equipos.html` | Tablero que integra todo, en escritorio y en marco de celular 390 × 844. |
| `celular-monitor.html` | El Pixel como monitor extra: cruce del cursor, puntero aparte a 60 Hz sobre video a 30 cps, rotación, gestos, espejo vs virtual. |
| `celular-camara.html` | El Pixel como cámara web del PC: previa generada, lente/resolución/flash/zoom/enfoque, consentimiento por sesión y dónde se ve. |
| `celular-microfono.html` | El Pixel como micrófono: nivel simulado, sincronía A/V, ruido/ganancia/silencio, pista de reunión con transcripción y micrófono virtual. |
| `indicadores-de-control.html` | 6 propuestas M3 Expressive para animar el cruce del cursor y el indicador persistente de «controlado desde X», con tabla de costo gpui-m3 y recomendación. |

`compartir.css` + `compartir.js` son compartidos. `compartir.js` es script
clásico a propósito (los módulos ES no cargan por `file://`), igual que
`docs/demos/liquid.js`.

## Decisiones de diseño (y por qué)

1. **Color por rol M3, no por decoración.** Cada equipo tiene su container
   (Mac = primary, PC = secondary, Pixel = tertiary-amapola, tablet =
   tertiary-verde). El traspaso y la franja de cruce siempre usan
   primary: el color significa «por aquí pasa el cursor», no «qué lindo».
   El estado (ok/warn/error) va en pastillas separadas para no pelear con
   la identidad del equipo.
2. **El puntero local es un objeto aparte del video.** En
   `celular-pantalla.html` el cursor celeste lo dibuja el PC a 60 Hz sobre
   el video: aunque el video baje a 15 cps, el puntero no se pega. Las
   ondas de toque y el resaltado del campo confirman cada acción porque
   el video siempre llega tarde.
3. **El cruce se explica con geometría, no con texto.** La franja de cruce
   (`ordenar-pantallas.html`) muestra el tramo real compartido entre dos
   bordes de distinto tamaño; el borde que respira
   (`traspaso-cursor.html`) se enciende solo donde entrará el cursor. Es la
   misma idea del `along` (0–1) que ya usa `crates/kvm/src/layout.rs`.
4. **Todo envío tiene sus 4 estados.** Vacío → en curso (progreso,
   velocidad, tiempo restante) → éxito, error o cancelado con reintento.
   Nada queda a medias en silencio: el portapapeles fallido vuelve al
   origen y el archivo cortado ofrece reintentar.
5. **El celular manda en Drive.** El caso «casi lleno» es la pantalla
   principal de `archivos-nube.html`, no un borde: optimizar muestra
   cuánto se libera antes de tocar nada y deja marcadores ☁ en vez de
   borrar.

## Movimiento

- Duraciones: 120 ms feedback, 220 ms cambios de estado, 380 ms vistas,
  640 ms solo el momento focal (materialización del cursor).
- Easing propio: `--ease-spring: cubic-bezier(0.34,1.28,0.64,1)` para lo
  que se arrastra o aparece; salidas siempre más rápidas que las entradas.
- Solo `transform` y `opacity` en lo animado; `prefers-reduced-motion`
  reduce o salta las secuencias pero deja el feedback (color/etiqueta).
- Nada de `transition: all`; radios concéntricos, sombras en capas,
  `text-wrap: balance` en títulos, números tabulares, áreas ≥40 px.

## Qué se necesitaría en el protocolo (por prototipo)

1. **Celular-pantalla:** mensaje de puntero liviano a ~60 Hz (x, y, clic)
   que el celular dibuja encima del video (ya pedido en
   `docs/PANTALLA_CELULAR.md` punto 3); eventos táctiles
   (tap/drag/scroll) PC→celular; canal HID de teclado PC→celular;
   trackpad inverso (relativo celular→PC + tap = clic).
2. **Ordenar:** el layout libre (rectángulos x, y, w, h por equipo) tiene
   que viajar entre equipos y guardarse; hoy `Msg::Hello` manda
   `screens` pero el lado es un `Side` único — haría falta un mapa
   «vecino por borde + franja» o el lienzo completo compartido.
3. **Traspaso:** `Enter { side, along }` ya lleva el punto exacto; faltaría
   el aviso previo («voy saliendo por aquí») para encender el borde que
   respira antes del cruce, más el estado «quién tiene el control» visible
   en todos los equipos.
4. **Portapapeles:** ya existen `ClipText`/`ClipImage` con topes
   (1 MB / 20 MB); faltaría acuse de recibido, reintento y el historial
   (quién copió qué y cuándo) si se quiere mostrar en todos.
5. **Archivos/nube:** el envío ya existe (`crates/kvm/src/files.rs`: una
   corriente por envío, a Descargas o al portapapeles del otro equipo).
   Faltaría progreso en vivo, cancelar y reanudar, y para Atic Drive el
   inventario por equipo, el estado «solo aquí / en todos» y el marcador ☁
   (metadata sin bytes). El celular no usa este canal hoy.
6. **Tablero:** presencia (conectado/dormido/batería), calidad del camino
   (directo vs relay, RTT) y accesos; casi todo existe en el servicio
   (`computers.rs`), faltaría exponerlo junto y el wake remoto.
7. **Monitor extra:** puntero del PC aparte a ~60 Hz que el celular dibuja
   encima (`PANTALLA_CELULAR.md` punto 3, fase 4 del plan); cruce del cursor
   reutilizando `source.rs` y `layout.rs` con el celular como un rectángulo
   más; `InputEvent::Touch` negociado por capacidad (Windows con
   `InjectTouchInput`; macOS emulado con mouse y rueda, sin API pública);
   espejo de región o monitor físico sin instalar nada; monitor virtual de
   verdad solo con driver (`CGVirtualDisplay` en macOS, API privada;
   Virtual-Display-Driver o IddCx propio en Windows, con firma).
8. **Cámara:** Android con CameraX → MediaCodec, servicio visible tipo
   `camera` + permiso `CAMERA` (feature apagada por defecto; el PC pide, el
   celular acepta por sesión; Android 14+ impide encenderla a escondidas);
   transporte por `atic/video/2` con `VideoSource::Camera` (hoy sin usar) +
   mensaje `VideoControl` nuevo; ventana en el PC y cuadro para reuniones;
   salida a Zoom/Meet/Teams vía OBS (Virtual Camera); cámara virtual propia
   solo si se instala (MF en Windows 11, CoreMediaIO en macOS, fase 6).
9. **Micrófono:** AudioRecord a 48 kHz mono + Opus por un canal nuevo, con el
   reloj de sesión común para ir a la par del video; pista de reunión en
   `crates/audio`; micrófono virtual solo integrando VB-Cable (Windows) o
   BlackHole (macOS) ya instalados (un driver propio es XL, fase 6).

## Lo que es solo maqueta (honesto)

Videos, fotos, velocidades, RTT, baterías y errores son simulados. El
arrastre usa `setPointerCapture` real y el teclado escribe de verdad en la
nota del Pixel, pero ningún byte cruza la red. En las 3 páginas nuevas
(`celular-monitor.html`, `celular-camara.html`, `celular-microfono.html`)
todo patrón «generado» sale de `<canvas>` dibujado por JS: nunca se pide la
cámara ni el micrófono reales (`getUserMedia` no aparece en ningún archivo),
el nivel de audio, la transcripción, la temperatura y la detección de
VB-Cable/BlackHole son guiones. No se probó con lector de pantalla más allá
de roles/etiquetas básicas.
