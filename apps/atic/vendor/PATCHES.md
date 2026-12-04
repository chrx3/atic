# GPUI parcheado

`vendor/gpui` es `gpui` 0.2.2 de crates.io con doce cambios. Lo usa toda
la pill (y `../gpui-m3`) por el `[patch.crates-io]` de `Cargo.toml`.

El diff exacto contra el original está en `vendor/gpui.patch`.

## Qué cambia

1. **`src/platform/mac/window.rs`, `window_did_change_key_status`.** Con un
   «se volvió la ventana activa» que no lo es (pasa con el panel del notch y con
   ventanas que se abren con la app inactiva), GPUI llamaba a `resignKeyWindow`
   con el candado de la ventana tomado. AppKit vuelve a entrar al mismo
   manejador con `windowDidResignKey:`, que pide el mismo candado: la pill se
   quedaba pegada para siempre. Ahora suelta el candado antes.
2. **`src/window.rs`, `update_window_or_defer`.** Cuando el sistema avisa un
   cambio de tamaño, de posición, de apariencia o de ventana activa en medio de
   una actualización de GPUI (AppKit llama de vuelta en el acto desde
   `setFrame:` o `makeKeyAndOrderFront:`), GPUI no podía tomar la app y perdía
   el aviso («RefCell already borrowed»): la ventana quedaba con un tamaño o un
   estado de foco viejo. Ahora el aviso se reintenta en la siguiente vuelta.
3. **`src/platform/mac/window.rs`, `move_traffic_light`.** Con barras más
   altas que la nativa (Atic Code pide los semáforos centrados en 50 px), GPUI
   los bajaba fuera de su contenedor (`NSTitlebarContainerView`, de 28 px) y
   AppKit los recortaba: no se veían o quedaban a medias y sin clics. Ahora el
   contenedor crece hasta `2·y + alto del botón` (como Electron con
   `trafficLightPosition`), y al salir de pantalla completa
   (`windowDidExitFullScreen:`) se vuelven a poner.
4. **`src/window.rs`, `on_request_frame` y `on_hover_status_change`.** AppKit
   también pide un cuadro en el acto (`windowDidBecomeKey:`, `displayLayer:`)
   cuando otra ventana cambia dentro de una actualización: al cerrar una, la
   siguiente pasa a ser la activa. Con la app tomada, cada `update` del cuadro
   fallaba («RefCell already borrowed», de a dos o tres seguidos en el registro)
   y se perdían los `on_next_frame` ya sacados de la cola. Ahora ese cuadro se
   salta (`app_busy`): la ventana sigue sucia y el display link la dibuja en el
   siguiente vsync, con sus callbacks. El aviso de hover usa
   `update_window_or_defer` como los de tamaño y foco.

5. **`src/platform/mac/metal_renderer.rs` y `window.rs`, el lienzo recortado.**
   La ventana de la pill es transparente y cubre la pantalla, pero solo se ve
   la pill. GPUI igual pedía drawables, la textura intermedia de los trazos y
   su copia con antialiasing ×4 del tamaño de toda la ventana: en una pantalla
   Retina, más de 200 MB de memoria gráfica. Ahora el drawable va desde la
   esquina superior izquierda hasta donde pinta la escena (`scene_extent`, en
   pasos de 64 px, y se achica solo si sobra más de la mitad). La capa sigue
   del tamaño de la vista y muestra el drawable arriba a la izquierda sin
   escalarlo (`contentsGravity` y `layerContentsPlacement` *top left*): un
   cuadro que llega atrasado cae en su lugar y nunca se ve estirado. (Mover y
   achicar la capa al recorte deformaba el notch por un cuadro.) Además, las
   texturas de los trazos se crean recién cuando hay trazos y se sueltan a los
   5 s sin ellos, en GPUs de Apple la de antialiasing es `Memoryless`, y un
   drawable de más de media pantalla (la mira, la pizarra) usa dos buffers en
   vez de tres.

6. **`src/platform/windows/directx_renderer.rs`, menos memoria gráfica.** La
   ventana de la pill cubre la pantalla y GPUI reservaba a ese tamaño tres
   buffers, la textura intermedia de los trazos y su copia con antialiasing ×4
   (unos 66 MB en 1920×1080). Ahora usa dos buffers, y las texturas de los
   trazos se crean con el primer trazo y se sueltan a los 5 s sin trazos, como
   en macOS. El lienzo recortado del punto 5 todavía no está en Windows.

7. **`src/color.rs`, `set_rgb_hook`.** Un gancho opcional en `rgb` y `rgba`
   para cambiar colores en vivo en la pill de desarrollo (`src/tweak.rs` y
   `tweaks.json`): así vale para todos los `rgb(0x…)` de la pill y de
   `gpui-m3` sin tocar cada llamada. Sin gancho (release), `rgb` hace lo de
   siempre más una lectura atómica.

8. **`src/platform/mac/window.rs`, el foco en una vista nativa.** La vista
   previa de Atic Code pone una vista web (WKWebView, `code/preview.rs`) dentro
   de la ventana. AppKit pasa flechas y atajos por `performKeyEquivalent:` de
   toda la jerarquía, y GPUI los tomaba aunque el foco fuera de la página: las
   flechas se escribían como caracteres y Cmd+A/C/V no le llegaban. Ahora, con
   otra vista nativa como primer respondedor, GPUI deja pasar la tecla; y un
   clic en la vista de GPUI le devuelve el foco (si no, el teclado seguía en la
   página).

9. **`src/platform/windows/directx_renderer.rs` y `events.rs`, la vista web
   en Windows.** La vista previa es una ventana hija (WebView2). El lienzo de
   DirectComposition se creaba encima de las hijas (`CreateTargetForHwnd(hwnd,
   true)`) y la tapaba: la página cargaba sin verse. Ahora va debajo, como la
   vista nativa en macOS. Y un clic en GPUI le devuelve el teclado a la ventana
   si lo tenía una hija; si no, la barra de dirección no recibía lo escrito.

10. **`src/platform/mac/platform.rs`, `set_cursor_style`.** GPUI fija el
   cursor en cada cuadro (Arrow si ningún hitbox pide otro). En la franja del
   borde de una ventana redimensionable (Atic Code, Ajustes, Reuniones) eso
   pisaba el cursor de redimensionar que pone AppKit, y parpadeaba entre los
   dos. Ahora, con el mouse a pocos px del borde (o en una esquina) de la
   ventana de más arriba que recibe el mouse y se puede redimensionar, GPUI no
   toca el cursor (`mouse_in_window_resize_edge`). La ventana de la pill no es
   redimensionable: no cambia nada ahí.

11. **`src/platform/mac/window.rs`, `start_display_link`.** Si la ventana
   no tiene pantalla en ese momento (al reacomodarse, al despertar o al
   desbloquear), GPUI apagaba el display link y no lo volvía a crear hasta un
   `windowDidChangeScreen` que podía no llegar: la pill seguía viva, pero en
   pantalla quedaba un cuadro viejo (la tira «pegada» abierta). Ahora sigue la
   pantalla principal (`NSScreen::mainScreen`).

12. **`src/window.rs`, `src/platform/windows/directx_renderer.rs`,
    `src/platform/windows/window.rs` y `src/platform/windows/events.rs`,
    recuperación del atlas tras `device_lost`.** Al perder el dispositivo
    DirectX (`WM_GPUI_GPU_DEVICE_LOST`), el atlas de texturas queda vacío y el
    redibujo forzado (`WM_GPUI_FORCE_UPDATE_WINDOW`) llamaba a `window.draw`
    sin `refreshing = true`: las vistas cacheadas (`AnyView::cached`, como las
    secciones de Atic Code) repetían sprites con `AtlasTextureId` ya liberados
    y la ventana quedaba sin texto ni íconos SVG hasta mover el mouse (además,
    si la ventana estaba minimizada o en `app_busy`, se perdía el
    `force_render`). Ahora `force_render` sobrevive a `app_busy` y activa
    `window.refreshing = true`, Windows conserva `needs_force_render` mientras
    la ventana esté minimizada y, si `DirectXRenderer` omite un lote por
    textura ausente del atlas, agenda un único redibujo completo para
    re-subirla sin entrar en bucle.

## Qué se sacó (sin cambio de código)

`examples/`, `docs/`, `tests/`, `Cargo.toml.orig`, `.cargo-ok`,
`.cargo_vcs_info.json`, y los bloques `[[example]]`/`[[test]]` de
`Cargo.toml`.

## Rehacerlo con otra versión

```bash
G=~/.cargo/registry/src/index.crates.io-*/gpui-<versión>
rm -rf vendor/gpui && mkdir vendor/gpui
cp -R $G/src $G/resources $G/build.rs $G/README.md $G/LICENSE-APACHE $G/Cargo.toml vendor/gpui/
# borrar los [[example]]/[[test]] de vendor/gpui/Cargo.toml
patch -p1 -d vendor/gpui < vendor/gpui.patch   # revisar a mano si no aplica
```

Después probar en Mac abrir Ajustes y Reuniones desde el notch y escribir en
el lanzador (`set_focusable`, `bring_to_front` y `make_key` en
`src/platform/macos/win.rs`). Para el lienzo recortado, mirar que la pill se
vea entera al abrir y cerrar paneles y que Ajustes y Atic Code se dibujen bien
al cambiarles el tamaño.
