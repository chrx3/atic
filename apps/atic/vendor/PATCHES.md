# GPUI parcheado

`vendor/` trae cuatro crates de GPUI 0.3.0 de crates.io con arreglos de Atic.
Los usa toda la pill (y `../gpui-m3`) por el `[patch.crates-io]` de
`Cargo.toml`:

| Crate | Qué es |
| --- | --- |
| `gpui` | El framework |
| `gpui_platform_macos` | Ventanas, eventos y teclado de macOS |
| `gpui_platform_apple` | El renderer Metal y el texto de Apple |
| `gpui_renderer_d3d11` | El renderer DirectX 11 |

El diff exacto contra los originales está en `vendor/gpui.patch`.

## Qué cambia

### `gpui`

1. **`src/window.rs`, `update_window_or_defer`.** Cuando el sistema avisa un
   cambio de tamaño, de posición, de ventana activa o de hover en medio de una
   actualización de GPUI (AppKit llama de vuelta en el acto desde `setFrame:` o
   `makeKeyAndOrderFront:`), GPUI no podía tomar la app y perdía el aviso
   («RefCell already borrowed»): la ventana quedaba con un tamaño o un estado
   de foco viejo. Ahora el aviso se reintenta en la siguiente vuelta. (La
   apariencia ya la difiere GPUI 0.3.)
2. **`src/window.rs`, `on_request_frame`.** AppKit también pide un cuadro en el
   acto (`windowDidBecomeKey:`, `displayLayer:`) cuando otra ventana cambia
   dentro de una actualización. Con la app tomada, ese cuadro se salta
   (`app_busy`, con `AppCell::is_borrowed` en `src/app.rs`): la ventana sigue
   sucia y el display link la dibuja en el siguiente vsync. GPUI 0.3 solo
   cubre el caso reentrante durante un dibujo.
3. **`src/view.rs` y `src/window.rs`, vistas cacheadas.** Una vista en caché
   (`AnyView::cached`) que leyó una entidad notificada desde el último cuadro
   (un modelo, no solo una vista) se vuelve a dibujar (`notified_entities`).
4. **`src/window.rs`, `reuse_paint`.** Las zonas de control de la ventana
   (arrastre de la barra de título, botones) de una vista cacheada sobreviven
   al reuso; si no, desaparecían en cada cuadro en que la vista no se redibuja.
5. **`src/color.rs`, `set_rgb_hook`.** Un gancho opcional en `rgb` y `rgba`
   para cambiar colores en vivo en la pill de desarrollo (`src/tweak.rs` y
   `tweaks.json`). Sin gancho (release), `rgb` hace lo de siempre más una
   lectura atómica.
6. **`src/app.rs`, `open_window_sync` pública.** En 0.3 `open_window` devuelve
   una tarea y abre la ventana en la siguiente vuelta. La pill abre sus
   ventanas dentro de una actualización y usa el handle en el acto (nivel
   nativo, foco, posición), como con GPUI 0.2: usa la versión síncrona.
7. **`src/keymap/binding.rs` y `src/platform/keystroke.rs`, `&str`.** En 0.3
   `KeyBinding::new` y `Keystroke::parse` piden `&'static str`, aunque no lo
   necesitan. La pill arma sus atajos desde la configuración del usuario.
8. **`src/window.rs`, `with_element_opacity` y `element_opacity` públicas**,
   como en 0.2 (`code/spinners.rs`).
9. **`src/scene.rs`, `Scene::painted_extent`.** Hasta dónde pinta la escena,
   para el lienzo recortado de Metal (punto 11).

10. **`src/interactive.rs` y `src/window.rs`, texto de otras apps.** GPUI solo
    recibe archivos. `FileDropEvent::TextEntered` trae el texto y llega a los
    `on_drop` y `drag_over` de `ExternalText`, como `ExternalPaths`.

### `gpui_platform_apple`

11. **`src/metal_renderer.rs`, el lienzo recortado.** La ventana de la pill es
    transparente y cubre la pantalla, pero solo se ve la pill. GPUI pedía tres
    drawables del tamaño de toda la ventana (unos 20 MB cada uno en Retina).
    Ahora el drawable va desde la esquina superior izquierda hasta donde pinta
    la escena (en pasos de 64 px, y se achica solo si sobra más de la mitad),
    y la capa lo muestra arriba a la izquierda sin escalarlo
    (`kCAGravityTopLeft`): un cuadro que llega atrasado cae en su lugar y nunca
    se ve estirado. (En 0.3 los trazos van por tiles, sin las texturas
    intermedias de 0.2, y la de profundidad es `Memoryless` en GPUs de Apple.)

### `gpui_platform_macos`

12. **`src/window.rs`, `setLayerContentsPlacement`.** La vista de GPUI fija su
    capa arriba a la izquierda (si no, AppKit estira el drawable recortado).
13. **`src/window.rs`, `start_display_link`.** Si la ventana no tiene pantalla
    (al reacomodarse, al despertar o al desbloquear), sigue la pantalla
    principal. Antes se quedaba sin display link hasta un
    `windowDidChangeScreen` que podía no llegar, y en pantalla quedaba un
    cuadro viejo.
14. **`src/window.rs`, `dragging_entered`.** Si el arrastre no trae archivos, lee
    su texto y manda `TextEntered` (punto 10). Las ventanas se siguen registrando
    solo para archivos: la que quiera texto lo pide
    (`platform/macos/win.rs`, `accept_text_drops`). En Windows todavía no está.

### `gpui_renderer_d3d11`

15. **`src/directx_renderer.rs`, dos buffers.** La ventana
    de la pill cubre la pantalla; GPUI reservaba tres buffers de ese tamaño. El
    lienzo recortado todavía no está en Windows.

## Lo que GPUI 0.3 ya trae (se sacó)

Los arreglos de foco con la vista web de la vista previa de Atic Code (macOS y
Windows) se sacaron: esa vista ya no existe.


El candado al cambiar de ventana activa en macOS, los semáforos en barras
altas y al salir de pantalla completa, la WebView2 debajo del lienzo de
DirectComposition, el atlas tras `device_lost` (el render forzado ya refresca
las vistas cacheadas y una textura faltante se omite) y las texturas de los
trazos (ya no existen). El cursor de redimensionar del borde en macOS
(arreglo 10 de 0.2) no se llevó: 0.3 pone el cursor con *cursor rects* y
AppKit manda en el borde. Hay que confirmarlo en la app.

## Qué se sacó (sin cambio de código)

`examples/`, `tests/`, `benches/`, `docs/`, `test_fonts/`, `Cargo.lock`,
`Cargo.toml.orig`, `.cargo_vcs_info.json`, y los bloques
`[[example]]`/`[[test]]`/`[[bench]]` de cada `Cargo.toml`.

## Rehacerlo con otra versión

```bash
V=<versión>
for c in gpui gpui_platform_macos gpui_platform_apple gpui_renderer_d3d11; do
  curl -sSL https://static.crates.io/crates/$c/$c-$V.crate | tar xz -C /tmp
  rm -rf vendor/$c && mkdir vendor/$c
  for f in src resources build.rs README.md LICENSE-APACHE Cargo.toml; do
    [ -e /tmp/$c-$V/$f ] && cp -R /tmp/$c-$V/$f vendor/$c/
  done
done
# borrar los [[example]]/[[test]]/[[bench]] de cada vendor/*/Cargo.toml
(cd vendor && patch -p1 < gpui.patch)   # revisar a mano si no aplica
```

`gpui_platform_apple/build.rs` busca `../gpui` (este `vendor/gpui`) para
generar los encabezados de los shaders: los crates tienen que quedar juntos.

Después probar en Mac abrir Ajustes y Reuniones desde el notch y escribir en
el lanzador. Para el lienzo recortado, mirar que la pill se vea entera al abrir
y cerrar paneles y que Ajustes y Atic Code se dibujen bien al cambiarles el
tamaño.