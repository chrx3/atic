//! Prototipo de la pill de Atic en GPUI: tab acoplado a cualquier borde o gota
//! flotante, tira de herramientas al pasar el cursor, rueda con gotas
//! líquidas y el panel del Clipboard.

// En release, sin consola: el log va a archivo (`init_log`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod app_menu;
mod appearance;
mod settings;
#[cfg(target_os = "macos")]
mod permission_setup;
mod prompts;
mod prompt_editor;
mod onboarding;
mod face;
#[cfg(target_os = "macos")]
mod apple_settings;
mod app_icon;
mod board;
/// La calculadora del lanzador de Atic.
use atic_calc::calc;
mod agent_prompts;
mod agents;
mod agents_settings;
mod color;
mod computers;
mod computers_notch;
mod computers_settings;
mod migrate;
mod migrate_ui;
mod backup;
mod backup_ui;
mod layout_canvas;
mod cross_overlay;
#[cfg(target_os = "macos")]
mod edge_drop;
mod key_hud;
mod capture;
mod scroll_capture;
#[cfg_attr(target_os = "macos", path = "clip_image_macos.rs")]
mod clip_image;
mod clipboard;
mod clipboard_owner;
mod coach;
mod config_watch;
mod customize;
mod dev;
mod redact;
mod received_files;
mod freeze_watch;
mod release;
mod emoji;
mod file_fly;
mod flip;
mod flip_board;
mod flip_export;
mod flip_pages;
mod fonts;
mod keymap;
#[cfg(target_os = "macos")]
mod mac_smoke;
mod general_settings;
mod geometry;
mod star;
mod storage_saver;
mod strip_geometry;
#[cfg(all(test, target_os = "macos"))]
mod frames;
mod glide;
mod glass_pieces;
mod native_controls;
mod dictation;
mod dictation_link;
mod dictation_settings;
mod headcount;
mod hang;
mod history;
mod housekeeping;
mod hover;
mod i18n;
mod icons;
mod liquid;
mod live_loupe;
mod peeks;
mod actions;
mod automations;
mod automations_settings;
mod events;
mod phone;
mod phone_share;
mod phone_cursor;
mod phone_camera;
mod phone_screen;
mod screen_keys;
mod pomodoro;
mod home_panel;
mod pomodoro_panel;
mod phone_settings;
mod phone_setup;
mod phone_use;
mod photo_editor;
use hover::HoverExt;
use theme::SmallText;
mod pill_look;
mod pill_settings;
mod pill_tools;
use pill_tools::{Layout, Page, StripId};
mod wheel_m3;
mod launcher;
mod launcher_extra;
mod local_stt;
mod meetings;
mod menu_mode;
mod meter;
mod notch_chat;
mod convert;
mod drop_tools;
mod secrets;
mod selftest;
mod screen_audio;
mod screen_cursor;
mod touch_input;
mod recording_editor;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod edit_project;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod edit_ops;
mod screen_recording;
mod shelf;
mod shortcuts_settings;
mod snippets;
mod spread;
mod code;
mod kit;
mod system;
mod tab_size;
mod tasks;
mod theme;
mod media;
// Copiado de Atic: lo que la pill no usa todavía se queda igual que allá.
#[allow(dead_code)]
mod quota;
mod tray;
mod tweak;
mod updater;
mod usage;
mod whats_new;
mod text_area;
mod text_window;
mod text_select;
mod text_input;
mod paste_queue;
mod paths;
mod platform;
use platform::{drag, glass, hotkeys, ocr, paste, privacy, running, tray_icon, win};
mod restart;
mod single_instance;

use std::borrow::Cow;
use std::f32::consts::{PI, TAU};
use std::time::{Duration, Instant};

use anyhow::Result;
use gpui::{
    canvas, div, img, point, prelude::*, px, rgb, size, svg, App, AssetSource, Bounds,
    BoxShadow, ClipboardItem, Context, Corners, Entity, Focusable, Hsla, MouseButton,
    MouseDownEvent, MouseUpEvent, SharedString, Subscription, StyledImage, TransformationMatrix, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
};

use strip_geometry::StripTile;
use anim::{cubic_bezier, ease_back_out, ease_island, ease_smooth_out, lerp, segment, Anim, SpringKind, SpringTrack, Tween};
use snippets::{SnippetEvent, SnippetsPanel};
use clipboard::{ClipboardPanel, Content, PanelEvent, Picture, BAND_H, PANEL_W};

use geometry::{Edge, Rect};

// Medidas de `pillStage.ts`, `pillPlan.ts` y `wheelGeometry.ts`.
const TAB_LENGTH: f32 = 124.0;
const TAB_THICK: f32 = 40.0;
const TAB_RADIUS: f32 = 22.0;
/// Los hombros del tab: el arco cóncavo con que se funde con la orilla de la
/// pantalla (`liquid::Silhouette::top_tab`, `geometry::tab_outline`).
const NOTCH_SHOULDER: f32 = 14.0;

fn notch_shoulder() -> f32 {
    tweak::num("notch.shoulder", NOTCH_SHOULDER)
}
const DISC_R: f32 = 26.0;
const MARK_SIZE: f32 = 32.0;
/// El verde del aviso de actualización: el de lo listo en la bandeja.
const UPDATE_GREEN: u32 = 0x6cc48a;
const TOOL_W: f32 = 44.0;
const TOOL_GAP: f32 = 2.0;
// La tira grande (`Pill::strip_big`): dos filas de fichas con el ícono arriba y
// el nombre debajo. El ancho de la ficha es el que deja caber «Portapapeles»
// a 11 px (70,9 px medidos) con 2 px de aire a cada lado.
const BIG_TILE_W: f32 = 78.0;
const BIG_TILE_H: f32 = 60.0;
const BIG_GAP: f32 = 4.0;
/// El aire entre la piel y las fichas, el mismo en todos los lados: arriba,
/// abajo, junto a la cara y en el borde opuesto. Concéntrico con la piel:
/// radio de la piel (`TAB_RADIUS`) = radio de la ficha + este margen.
const BIG_PAD: f32 = 8.0;
/// El grosor de la franja con la tira grande abierta: dos filas y su aire.
const BIG_BAND: f32 = BIG_PAD * 2.0 + BIG_TILE_H * 2.0 + BIG_GAP;
/// El grosor de la franja en un costado: dos columnas de fichas y su margen.
const BIG_SIDE_BAND: f32 = BIG_PAD * 2.0 + BIG_TILE_W * 2.0 + BIG_GAP;
const BIG_ICON: f32 = 24.0;
/// Desde lo alto de la ficha: el centro del ícono, y donde empieza el nombre.
const BIG_ICON_Y: f32 = 20.0;
const BIG_LABEL_Y: f32 = 36.0;
const BIG_LABEL_SIZE: f32 = 11.0;
const BIG_LABEL_H: f32 = 14.0;
/// El radio de una ficha: el de la piel menos el aire entre ella y la orilla.
const BIG_RADIUS: f32 = TAB_RADIUS - BIG_PAD;
const TOOL_ICON: f32 = 16.0;
/// Lo que hay que deslizar sobre la carátula para desplegar un paso entero
/// de Ahora suena.
const SCROLL_RANGE: f32 = 140.0;
/// Menos que esto (en pasos) no cuenta como gesto: vuelve a donde estaba.
const SCROLL_NUDGE: f32 = 0.06;
/// Sin eventos por este rato se acomoda: corto cuando ya se soltó (la
/// inercia terminó), más largo con los dedos quietos sobre el trackpad o
/// con la rueda, que no avisa cuando se suelta.
const SCROLL_IDLE_RELEASED: Duration = Duration::from_millis(90);
const SCROLL_IDLE: Duration = Duration::from_millis(450);
/// Lo que tarda el despliegue en recorrer una parada con la rueda del mouse.
/// A ritmo parejo: la forma del notch y el vistazo ya traen su curva, y
/// sumarles otra hacía que el panel se abriera casi de golpe.
const WHEEL_STOP_S: f32 = 0.45;
/// Desde el borde hasta el centro de la rueda cuando gotea del tab.
const WHEEL_DEPTH: f32 = TAB_THICK + 20.0 + 126.0;
const WHEEL_BOX: f32 = 252.0;
const WHEEL_RING: f32 = 0.28 * 232.0;
const WHEEL_BLOB_R: f32 = 28.0;
const WHEEL_CORE_R: f32 = 29.0;
const WHEEL_ICON: f32 = 21.0;
const WHEEL_HIT_R: f32 = 126.0;

// Línea de tiempo de la rueda, en ms. Más lenta que la real (110 ms + 16 ms
// por gota) para que el efecto líquido se alcance a ver.
const CORE_DROP_MS: f32 = 300.0;
const BLOB_START_MS: f32 = 150.0;
const BLOB_STAGGER_MS: f32 = 24.0;
const BLOB_MS: f32 = 300.0;
const ICON_DELAY_MS: f32 = 180.0;
const ICON_MS: f32 = 140.0;
/// Cambiando de página, lo que tardan los gajos viejos en volver al núcleo
/// (escalonados como al brotar). Los nuevos brotan a mitad de camino.
const WHEEL_LEAVE_MS: f32 = 170.0;
const CLOSE_SPEED: f32 = 2.5;

/// Esquinas de la burbuja de vista previa y del lanzador centrado.
const PANEL_CORNER: f32 = 20.0;
/// Distancia a la que se corta el cuello de la burbuja.
const PANEL_NECK_REACH: f32 = 12.0;
// Notch: una herramienta no sale de la pill sino que la pill misma se estira
// hasta su tamaño, en el borde donde está acoplada (arriba, al centro). La
// franja de `TAB_THICK` de arriba del panel queda para la marca y el contenido
// va debajo, en el mismo cuerpo. En un costado el panel es alto y angosto,
// pegado a ese borde (`geometry::notch_rect`).
const NOTCH_MORPH_MS: f32 = 300.0 * anim::SLOW;
/// El panel en un costado: más angosto que arriba y tan alto como pida su
/// contenido, hasta casi todo el alto del área de trabajo (`SIDE_PANEL_MARGIN`
/// arriba y abajo).
const SIDE_PANEL_W: f32 = 380.0;
const SIDE_PANEL_MARGIN: f32 = 12.0;
/// El ancho con el que el editor mide sus filas hasta saber dónde se abre
/// (`CustomizePanel::width`): el del panel de arriba.
pub(crate) const CUSTOMIZE_W: f32 = PANEL_W;
/// El margen del contenido del panel dentro de su ancho.
pub(crate) const CUSTOMIZE_INSET: f32 = 12.0;
/// Un costado más bajo que esto no tiene notch: la pill vuela al de arriba.
const NOTCH_MIN_SIDE_H: f32 = 420.0;
/// El bloque que sale al lado de la columna en un costado (vistazos, aviso,
/// letra, dictado, uso): angosto, con el contenido en columna.
pub(crate) const SIDE_W: f32 = 300.0;
/// Lo que tardan en bajar o subir las franjas que cuelgan del tab (vistazos,
/// letra, dictado, uso): todas igual, así al relevarse una a otra la forma
/// crece o se achica pareja, sin una «U» entre dos ritmos.
pub(crate) const DRAWER_MS: u64 = 300;
/// La esquina cóncava donde ese bloque se une a la columna.
const SIDE_JOIN_R: f32 = 14.0;
/// Hueco a la izquierda del buscador donde va la marca (`clipboard::MARK_GAP`).
const MARK_GAP: f32 = 40.0;
const NOTCH_CONTENT_START_MS: f32 = 190.0 * anim::SLOW;
const NOTCH_CONTENT_MS: f32 = 130.0 * anim::SLOW;
const NOTCH_OPEN_MS: f32 = NOTCH_CONTENT_START_MS + NOTCH_CONTENT_MS;
const NOTCH_CLOSE_SPEED: f32 = 1.8;
/// M3 Expressive: cuánto estirado (0 a 1) tiene que ir el notch para que su
/// contenido empiece a entrar (`advance_notch_springs`).
const NOTCH_CONTENT_AT: f32 = 0.6;
/// El cambio de una herramienta a otra con el notch abierto (`tool_switch`):
/// lo que dura el relevo del contenido y cuánto baja el nuevo al entrar.
const SWITCH_MS: f32 = 260.0 * anim::SLOW;
const SWITCH_SLIDE: f32 = 6.0;
/// Vuelo de la gota hasta el notch de arriba (y de vuelta) cuando la pill
/// flota, o cuando el panel no cabe en el costado donde está.
const FLIGHT_MS: f32 = 340.0 * anim::SLOW;
const FLIGHT_BACK_MS: f32 = 300.0 * anim::SLOW;

// Vista previa: una burbuja que se desprende del costado del notch, como la
// semilla del panel flotante. Así la lista no salta y caben textos largos.
const PREVIEW_W: f32 = 320.0;
const PREVIEW_H: f32 = 220.0;
const PREVIEW_GAP: f32 = 14.0;
const PREVIEW_SEED: f32 = 36.0;
const PREVIEW_PAD: f32 = 12.0;

// Vistazo del Clipboard: el cursor sobre su herramienta estira el notch hacia
// abajo con las últimas copiadas, bajo la tira. Clic pega en la app de atrás
// (el overlay no roba el foco), arrastrar lleva a otra app y «Ver todo» sigue
// estirando el mismo notch hasta el panel.
const PEEK_COUNT: usize = 3;
const PEEK_DELAY: Duration = Duration::from_millis(350);
const PEEK_GRACE: Duration = Duration::from_millis(150);
/// Lo de arriba del vistazo del portapapeles: el título, como en los de
/// las otras herramientas (`peeks.rs`).
const PEEK_PAD: f32 = 30.0;
const PEEK_ROW: f32 = 36.0;
const PEEK_FOOTER: f32 = 30.0;
const PEEK_BOTTOM: f32 = 6.0;
const PEEK_DRAG: f32 = 6.0;
/// En Expressive, cada fila es de lista agrupada con dos renglones (44 y 2
/// hasta la siguiente) y el pie lleva «Ver todo» como botón tonal.
const PEEK_ROW_M3: f32 = 46.0;
const PEEK_GAP_M3: f32 = 2.0;
const PEEK_FOOTER_M3: f32 = 36.0;
const PEEK_SIDE_M3: f32 = 14.0;

/// El alto de una fila y del pie del vistazo del portapapeles en el estilo de
/// la pill: lo usan su alto (`peek_height`), sus clics (`peek_hit`) y su
/// página en el carrusel (`peeks.rs`).
fn peek_row_footer() -> (f32, f32) {
    if pill_look::content_scheme().is_some() {
        (PEEK_ROW_M3, PEEK_FOOTER_M3)
    } else {
        (PEEK_ROW, PEEK_FOOTER)
    }
}

const PASTE_FOCUS_DELAY: Duration = Duration::from_millis(220);
const PASTE_KEY_DELAY: Duration = Duration::from_millis(80);
/// Índices en `pill_tools::CATALOG`. El nivel de cada una lo elige el editor
/// (`pill_tools.rs`), así que ninguno de estos dice dónde se ve: solo cuál es.
const REUNIONES_TOOL: usize = 0;
pub(crate) const CLIPBOARD_TOOL: usize = 1;
pub(crate) const TEXTOS_TOOL: usize = 2;
pub(crate) const AGENTES_TOOL: usize = 3;
pub(crate) const SISTEMA_TOOL: usize = 4;
/// «Ahora suena»: también en pausa o sin nada sonando, para reanudar.
pub(crate) const MEDIA_TOOL: usize = 9;
/// Los avisos y la llamada del celular (`phone.rs`), en el panel de Agentes en
/// su modo «Celular».
pub(crate) const CELULAR_TOOL: usize = 10;
/// Rondas de enfoque con pausas (`pomodoro.rs`).
pub(crate) const POMODORO_TOOL: usize = 11;
/// El mouse y el teclado compartidos con otro computador (`computers.rs`):
/// su panel es «Computadores», dentro del Celular del notch.
pub(crate) const COMPUTADORES_TOOL: usize = 12;
/// Atic Code, la ventana de trabajo con agentes (`code/`): no tiene vistazo,
/// abre su ventana.
pub(crate) const CODE_TOOL: usize = 13;
/// El color del Pomodoro corriendo: su punto en el tab y su vistazo.
pub(crate) const POMODORO_RED: u32 = 0xf2674f;
/// Largo del tab con algo sonando: carátula a la izquierda, onda a la derecha.
const LIVE_LENGTH: f32 = 212.0;
const LIVE_ART: f32 = 24.0;
/// En pausa, la carátula queda atenuada con un ▶ este rato: para reanudar
/// sin buscar el reproductor.
const PAUSED_ART_FOR: Duration = Duration::from_secs(10 * 60);
/// Cuánto tiene que faltar la pista para darla por ida. El lector a veces
/// devuelve una lectura vacía suelta; sin este margen, cada una reiniciaba
/// los diez minutos de pausa y la carátula no se iba nunca.
const TRACK_GONE_GRACE: Duration = Duration::from_secs(3);
/// Margen entre el borde del tab y lo que va en sus extremos (carátula,
/// reloj, onda).
const SLOT_PAD: f32 = 9.0;
/// La onda: cuatro barras de 3 px separadas 6.
const BARS_W: f32 = 22.0;
/// La carátula como insignia de la gota flotante.
const LIVE_BADGE: f32 = 20.0;
/// El punto de privacidad: micrófono (naranja) o cámara (verde).
const PRIVACY_MIC: u32 = 0xf0a020;
const PRIVACY_CAM: u32 = 0x4cd964;

/// Lado a lado: el aire entre los dos paneles y lo que tarda en abrirse.
const PAIR_GAP: f32 = 10.0;
const PAIR_MS: u64 = 320;

/// Un deslizamiento de lado sobre el vistazo: lo acumulado y si ya pasó de
/// página (una por gesto, aunque siga la inercia).
#[derive(Default)]
struct Swipe {
    sum: f32,
    fired: bool,
    /// Lo recorrido de lado y vertical hasta decidir el eje, y el eje
    /// (`true` de lado) una vez decidido.
    travel: (f32, f32),
    axis: Option<bool>,
}

/// Qué muestra el notch abierto: todas las herramientas con panel comparten
/// el mismo cuerpo y cambiar de una a otra solo cambia el contenido.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotchTool {
    Clipboard,
    Textos,
    Apps,
    Agentes,
    Sistema,
    Media,
    /// Lo del celular: el panel de Agentes en su modo «Celular».
    Celular,
    /// El editor de los niveles de la pill (`customize.rs`).
    Personalizar,
    /// Reuniones: grabar, las últimas y su resumen (`meetings/notch.rs`).
    Reuniones,
    /// El Pomodoro completo (`pomodoro_panel.rs`).
    Pomodoro,
    /// Archivos arrastrados o soltados sobre el notch (`drop_tools::DropPanel`).
    Drop,
    /// El inicio de Atic: todas las herramientas y los Ajustes, con buscador
    /// (`home_panel.rs`). Se abre con un clic en la cara.
    Inicio,
}

/// La gota en camino hacia el notch o de vuelta a su lugar.
#[derive(Clone, Copy)]
struct Flight {
    from: (f32, f32),
    to: (f32, f32),
    started: Instant,
    back: bool,
    /// M3 Expressive: el recorrido sigue un resorte `SpatialSlow` en vez de
    /// la curva de siempre (se decide al despegar).
    spring: bool,
}

impl Flight {
    fn progress(&self, now: Instant) -> f32 {
        if self.spring {
            return anim::spring_progress(SpringKind::SpatialSlow, now.saturating_duration_since(self.started));
        }
        let total = if self.back { FLIGHT_BACK_MS } else { FLIGHT_MS };
        (now.duration_since(self.started).as_secs_f32() * 1000.0 / total).clamp(0.0, 1.0)
    }

    /// Centro de la gota: sube en arco (primero se despega, después acelera
    /// hacia el borde) para que se lea como un salto y no como un deslizamiento.
    fn center(&self, now: Instant) -> (f32, f32) {
        // El resorte ya trae su forma (arranca suave y frena al llegar).
        let t = if self.spring { self.progress(now) } else { ease_smooth_out(self.progress(now)) };
        let (x, y) = (lerp(self.from.0, self.to.0, t), lerp(self.from.1, self.to.1, t));
        let lift = (t * PI).sin() * 0.12 * distance(self.from, self.to).min(400.0);
        // Se curva hacia afuera del trayecto (a la izquierda del sentido de avance).
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        let len = dx.hypot(dy).max(1.0);
        (x - dy / len * lift * 0.5, y + dx / len * lift * 0.5)
    }
}

/// M3 Expressive: de dónde sale el panel al abrirse desde la tira (container
/// transform, `Pill::container_shape`), a lo largo del borde de arriba.
#[derive(Clone, Copy)]
struct NotchOrigin {
    /// El centro de la ficha tocada y la mitad de su ancho.
    tile: f32,
    half: f32,
    /// Dónde empezaba y terminaba la tira al tocarla.
    strip: (f32, f32),
}

/// Movimiento con el botón apretado a partir del cual es arrastre y no clic.
const DRAG_THRESHOLD: f32 = 4.0;
/// Presión larga sobre una ficha de la tira: abre el editor de los niveles.
/// El mismo plazo que en Atic (`STRIP_HOLD_MS`).
const STRIP_HOLD_MS: f32 = 480.0;
/// Cuánto tarda la piel de GPUI en llegar a la pantalla después del vidrio
/// (unos dos cuadros).
const GLASS_LAG: Duration = Duration::from_millis(34);
/// Cada cuánto se mira si el monitor cambió de resolución, escala o barra de
/// tareas (arrastrando, en cada cuadro).
const SCREEN_POLL: Duration = Duration::from_millis(500);
/// El sondeo del cursor: ~60/s con algo cerca o en marcha, ~20/s en calma.
const TICK_ACTIVE: Duration = Duration::from_millis(16);
const TICK_CALM: Duration = Duration::from_millis(50);
/// Solo la onda (música o dictado) y nada más en marcha: ~30 cuadros/s
/// bastan, sin despertar a 60 Hz mientras suena una canción.
const TICK_WAVE: Duration = Duration::from_millis(33);
/// Cada cuánto se releen los menús de la app de adelante si no cambió.
const MENUS_RECHECK: Duration = Duration::from_secs(10);
/// Con el cursor quieto este rato, la pill empieza a mirar a los costados.
const GLANCE_AFTER: Duration = Duration::from_secs(6);
/// A cuántos px de la pill el sondeo vuelve a ir rápido: a 50 ms por vuelta,
/// un cursor rápido recorre menos que esto antes de llegar.
const CALM_DISTANCE: f32 = 160.0;
/// Cuánto se estira, al arrastrar un archivo, lo que recibe el soltado alrededor de la pill.
const DROP_MARGIN: f32 = 20.0;
/// "Aplastón" al acoplarse: el grosor baja a 86 % al 38 % del tramo.
const SEAT_MS: f32 = 125.0;
const SEAT_DEPTH: f32 = 0.14;
/// Muro líquido que se forma al acercar la gota a un borde (`INFLUENCE`).
const WALL_REACH: f32 = 24.0;
const WALL_R: f32 = 60.0;

const STRIP_LEAVE_GRACE: Duration = Duration::from_millis(150);
const WHEEL_HOVER_DELAY: Duration = Duration::from_millis(180);
const WHEEL_HOVER_GRACE: Duration = Duration::from_millis(150);
const WHEEL_CLICK_GRACE: Duration = Duration::from_millis(400);
const BLINK_MS: f32 = 140.0;
/// Opacidad del tinte de la pill sobre el vidrio, por omisión (se cambia en
/// Apariencia).
const GLASS_TINT: f32 = 0.6;

fn wheel_open_ms(gajos: usize) -> f32 {
    BLOB_START_MS + BLOB_STAGGER_MS * (gajos.max(1) - 1) as f32 + ICON_DELAY_MS + ICON_MS
}

fn wheel_angle(index: usize, gajos: usize) -> f32 {
    index as f32 / gajos.max(1) as f32 * TAU - PI / 2.0
}

/// Centro y radio.
type Circle = ((f32, f32), f32);

/// Traza de eventos con `PILL_DEBUG=1`.
fn debug(message: impl FnOnce() -> String) {
    if std::env::var_os("PILL_DEBUG").is_some() {
        eprintln!("[pill] {}", message());
    }
}

/// El log a consola y a `pill.<fecha>.log` en la carpeta de logs de Atic, con
/// los pánicos. Los avisos y errores de GPUI (que usa `log`) también llegan:
/// sin eso, un error al dibujar deja la pill invisible sin decir por qué.
#[must_use = "si se descarta el guard, las últimas líneas antes del cierre se pierden"]
fn init_log() -> Option<atic_core::diagnostics::WorkerGuard> {
    let dir = paths::logs_dir().unwrap_or_else(|| std::env::temp_dir().join("atic-logs"));
    log_panics(dir.join("pill-panic.log"));
    // `transcribe_rs` anota cada frase que transcribe (los subtítulos en vivo
    // de Reuniones): el log no es lugar para lo que se dijo en una reunión.
    let guard = atic_core::diagnostics::init(&dir, "pill", "info,gpui=warn,transcribe_rs=warn");
    // Sin esto la memoria de las capturas no vuelve al sistema (`macos/Info.plist`).
    #[cfg(target_os = "macos")]
    if std::env::var("MallocLargeCache").as_deref() != Ok("0") {
        tracing::warn!("MallocLargeCache no está en 0: la memoria liberada desde otros hilos no vuelve al sistema");
    }
    guard
}

/// Deja cada pánico en `pill-panic.log`, escrito en el acto. Un pánico dentro del
/// procedimiento de ventana no puede desenrollarse y aborta el proceso: el registro
/// normal (en otro hilo) se pierde, y la pill corre sin consola.
fn log_panics(path: std::path::PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let thread = std::thread::current();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let text = format!(
            "{} pánico en el hilo «{}»: {info}\n{backtrace}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            thread.name().unwrap_or("?"),
        );
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = file.write_all(text.as_bytes());
        }
        tracing::error!("{info}");
        previous(info);
    }));
}

fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

struct Palette {
    skin: Hsla,
    text: Hsla,
    muted: Hsla,
}

impl Palette {
    /// Tema "atic" oscuro, con la piel elegida en Apariencia (lo que no cabe
    /// en un degradado usa su color del medio). En Expressive, los roles del
    /// esquema de la pill, que puede ser claro («Tema de la pill»).
    fn dark() -> Self {
        let tokens = pill_look::PillTokens::current();
        if let Some(s) = tokens.scheme {
            return Self { skin: tokens.skin, text: s.on_surface, muted: s.on_surface_variant };
        }
        Self {
            skin: appearance::current().skin.mid(),
            text: rgb(0xf0f0ea).into(),
            muted: rgb(0xa8a89e).into(),
        }
    }
}

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(name) = path.strip_prefix(BOLD_ICONS) {
            let svg = self.load(&format!("icons/{name}"))?;
            return Ok(svg.map(|svg| {
                let svg = String::from_utf8_lossy(&svg).replace("stroke-width=\"1.6\"", "stroke-width=\"2.2\"");
                Cow::Owned(svg.into_bytes())
            }));
        }
        if let Some(bytes) = icons::load(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        let bytes: &'static [u8] = match path {
            "icons/circle-dot.svg" => include_bytes!("../assets/icons/circle-dot.svg"),
            "icons/phone.svg" => include_bytes!("../assets/icons/phone.svg"),
            "icons/smartphone.svg" => include_bytes!("../assets/icons/smartphone.svg"),
            "icons/users.svg" => include_bytes!("../assets/icons/users.svg"),
            "icons/log-out.svg" => include_bytes!("../assets/icons/log-out.svg"),
            "icons/log-in.svg" => include_bytes!("../assets/icons/log-in.svg"),
            "icons/cloud.svg" => include_bytes!("../assets/icons/cloud.svg"),
            "icons/clipboard.svg" => include_bytes!("../assets/icons/clipboard.svg"),
            "icons/text-align-start.svg" => include_bytes!("../assets/icons/text-align-start.svg"),
            "icons/square-terminal.svg" => include_bytes!("../assets/icons/square-terminal.svg"),
            "icons/cpu.svg" => include_bytes!("../assets/icons/cpu.svg"),
            "icons/timer.svg" => include_bytes!("../assets/icons/timer.svg"),
            "icons/crop.svg" => include_bytes!("../assets/icons/crop.svg"),
            "icons/pencil.svg" => include_bytes!("../assets/icons/pencil.svg"),
            "icons/pipette.svg" => include_bytes!("../assets/icons/pipette.svg"),
            "icons/ellipsis.svg" => include_bytes!("../assets/icons/ellipsis.svg"),
            "icons/x.svg" => include_bytes!("../assets/icons/x.svg"),
            "icons/chevron-right.svg" => include_bytes!("../assets/icons/chevron-right.svg"),
            "icons/gauge.svg" => include_bytes!("../assets/icons/gauge.svg"),
            "icons/brain.svg" => include_bytes!("../assets/icons/brain.svg"),
            "icons/file.svg" => include_bytes!("../assets/icons/file.svg"),
            "icons/git-branch.svg" => include_bytes!("../assets/icons/git-branch.svg"),
            "icons/history.svg" => include_bytes!("../assets/icons/history.svg"),
            "icons/circle-x.svg" => include_bytes!("../assets/icons/circle-x.svg"),
            "icons/search.svg" => include_bytes!("../assets/icons/search.svg"),
            "icons/import.svg" => include_bytes!("../assets/icons/import.svg"),
            "icons/layers.svg" => include_bytes!("../assets/icons/layers.svg"),
            "icons/type.svg" => include_bytes!("../assets/icons/type.svg"),
            "icons/mic-vocal.svg" => include_bytes!("../assets/icons/mic-vocal.svg"),
            "icons/image.svg" => include_bytes!("../assets/icons/image.svg"),
            "icons/star.svg" => include_bytes!("../assets/icons/star.svg"),
            "icons/pin.svg" => include_bytes!("../assets/icons/pin.svg"),
            "icons/flip.svg" => include_bytes!("../assets/icons/flip.svg"),
            "icons/plus.svg" => include_bytes!("../assets/icons/plus.svg"),
            "icons/lock.svg" => include_bytes!("../assets/icons/lock.svg"),
            "icons/highlighter.svg" => include_bytes!("../assets/icons/highlighter.svg"),
            "icons/arrow-up-right.svg" => include_bytes!("../assets/icons/arrow-up-right.svg"),
            "icons/arrow-up.svg" => include_bytes!("../assets/icons/arrow-up.svg"),
            "icons/square.svg" => include_bytes!("../assets/icons/square.svg"),
            "icons/circle.svg" => include_bytes!("../assets/icons/circle.svg"),
            "icons/eraser.svg" => include_bytes!("../assets/icons/eraser.svg"),
            "icons/trash.svg" => include_bytes!("../assets/icons/trash.svg"),
            "icons/archive.svg" => include_bytes!("../assets/icons/archive.svg"),
            "icons/undo.svg" => include_bytes!("../assets/icons/undo.svg"),
            "icons/redo.svg" => include_bytes!("../assets/icons/redo.svg"),
            "icons/check.svg" => include_bytes!("../assets/icons/check.svg"),
            "icons/folder.svg" => include_bytes!("../assets/icons/folder.svg"),
            "icons/folder-plus.svg" => include_bytes!("../assets/icons/folder-plus.svg"),
            "icons/folders.svg" => include_bytes!("../assets/icons/folders.svg"),
            "icons/folder-open.svg" => include_bytes!("../assets/icons/folder-open.svg"),
            "icons/code.svg" => include_bytes!("../assets/icons/code.svg"),
            "icons/code-xml.svg" => include_bytes!("../assets/icons/code-xml.svg"),
            "icons/columns-2.svg" => include_bytes!("../assets/icons/columns-2.svg"),
            "icons/rows-2.svg" => include_bytes!("../assets/icons/rows-2.svg"),
            "icons/panel-left.svg" => include_bytes!("../assets/icons/panel-left.svg"),
            "icons/panel-top.svg" => include_bytes!("../assets/icons/panel-top.svg"),
            "icons/panel-notch.svg" => include_bytes!("../assets/icons/panel-notch.svg"),
            "icons/panel-right.svg" => include_bytes!("../assets/icons/panel-right.svg"),
            "icons/layout-grid.svg" => include_bytes!("../assets/icons/layout-grid.svg"),
            "icons/copy.svg" => include_bytes!("../assets/icons/copy.svg"),
            "icons/scan-text.svg" => include_bytes!("../assets/icons/scan-text.svg"),
            "icons/external-link.svg" => include_bytes!("../assets/icons/external-link.svg"),
            "icons/volume-2.svg" => include_bytes!("../assets/icons/volume-2.svg"),
            "icons/volume-1.svg" => include_bytes!("../assets/icons/volume-1.svg"),
            "icons/volume-x.svg" => include_bytes!("../assets/icons/volume-x.svg"),
            "icons/sun.svg" => include_bytes!("../assets/icons/sun.svg"),
            "icons/sun-dim.svg" => include_bytes!("../assets/icons/sun-dim.svg"),
            "icons/coffee.svg" => include_bytes!("../assets/icons/coffee.svg"),
            "icons/moon.svg" => include_bytes!("../assets/icons/moon.svg"),
            "icons/battery-charging.svg" => include_bytes!("../assets/icons/battery-charging.svg"),
            "icons/battery-full.svg" => include_bytes!("../assets/icons/battery-full.svg"),
            "icons/battery-medium.svg" => include_bytes!("../assets/icons/battery-medium.svg"),
            "icons/battery-low.svg" => include_bytes!("../assets/icons/battery-low.svg"),
            "icons/monitor.svg" => include_bytes!("../assets/icons/monitor.svg"),
            "icons/laptop.svg" => include_bytes!("../assets/icons/laptop.svg"),
            "icons/hard-drive.svg" => include_bytes!("../assets/icons/hard-drive.svg"),
            "icons/memory-stick.svg" => include_bytes!("../assets/icons/memory-stick.svg"),
            "icons/thermometer.svg" => include_bytes!("../assets/icons/thermometer.svg"),
            "icons/arrow-down.svg" => include_bytes!("../assets/icons/arrow-down.svg"),
            "icons/network.svg" => include_bytes!("../assets/icons/network.svg"),
            "icons/cast.svg" => include_bytes!("../assets/icons/cast.svg"),
            "icons/microchip.svg" => include_bytes!("../assets/icons/microchip.svg"),
            "icons/audio-lines.svg" => include_bytes!("../assets/icons/audio-lines.svg"),
            "icons/activity.svg" => include_bytes!("../assets/icons/activity.svg"),
            "icons/skip-back.svg" => include_bytes!("../assets/icons/skip-back.svg"),
            "icons/skip-forward.svg" => include_bytes!("../assets/icons/skip-forward.svg"),
            "icons/play.svg" => include_bytes!("../assets/icons/play.svg"),
            "icons/pause.svg" => include_bytes!("../assets/icons/pause.svg"),
            "icons/mic.svg" => include_bytes!("../assets/icons/mic.svg"),
            "icons/mic-off.svg" => include_bytes!("../assets/icons/mic-off.svg"),
            "icons/headphones.svg" => include_bytes!("../assets/icons/headphones.svg"),
            "icons/speaker.svg" => include_bytes!("../assets/icons/speaker.svg"),
            "icons/video.svg" => include_bytes!("../assets/icons/video.svg"),
            "icons/circle-check.svg" => include_bytes!("../assets/icons/circle-check.svg"),
            "icons/circle-help.svg" => include_bytes!("../assets/icons/circle-help.svg"),
            "icons/rotate-ccw.svg" => include_bytes!("../assets/icons/rotate-ccw.svg"),
            "icons/rotate-cw.svg" => include_bytes!("../assets/icons/rotate-cw.svg"),
            "icons/chevron-down.svg" => include_bytes!("../assets/icons/chevron-down.svg"),
            "icons/chevron-up.svg" => include_bytes!("../assets/icons/chevron-up.svg"),
            "icons/agents/claude.svg" => include_bytes!("../assets/icons/agents/claude.svg"),
            "icons/agents/openai.svg" => include_bytes!("../assets/icons/agents/openai.svg"),
            "icons/agents/opencode.svg" => include_bytes!("../assets/icons/agents/opencode.svg"),
            "icons/agents/cursor.svg" => include_bytes!("../assets/icons/agents/cursor.svg"),
            "icons/agents/antigravity.svg" => {
                include_bytes!("../assets/icons/agents/antigravity.svg")
            }
            "icons/agents/grok.svg" => include_bytes!("../assets/icons/agents/grok.svg"),
            "icons/mail.svg" => include_bytes!("../assets/icons/mail.svg"),
            "icons/sparkles.svg" => include_bytes!("../assets/icons/sparkles.svg"),
            "icons/languages.svg" => include_bytes!("../assets/icons/languages.svg"),
            "icons/arrow-left-right.svg" => include_bytes!("../assets/icons/arrow-left-right.svg"),
            "icons/scissors.svg" => include_bytes!("../assets/icons/scissors.svg"),
            "icons/cursor-fill.svg" => include_bytes!("../assets/icons/cursor-fill.svg"),
            "icons/cursor-edge.svg" => include_bytes!("../assets/icons/cursor-edge.svg"),
            "icons/corner-mask.svg" => include_bytes!("../assets/icons/corner-mask.svg"),
            "icons/corner-mask-bl.svg" => include_bytes!("../assets/icons/corner-mask-bl.svg"),
            "icons/corner-mask-br.svg" => include_bytes!("../assets/icons/corner-mask-br.svg"),
            "icons/minus.svg" => include_bytes!("../assets/icons/minus.svg"),
            "icons/fit-width.svg" => include_bytes!("../assets/icons/fit-width.svg"),
            "icons/captions.svg" => include_bytes!("../assets/icons/captions.svg"),
            "icons/settings-2.svg" => include_bytes!("../assets/icons/settings-2.svg"),
            "icons/mouse-pointer-2.svg" => include_bytes!("../assets/icons/mouse-pointer-2.svg"),
            "icons/line.svg" => include_bytes!("../assets/icons/line.svg"),
            "icons/arrow-curve.svg" => include_bytes!("../assets/icons/arrow-curve.svg"),
            "icons/step.svg" => include_bytes!("../assets/icons/step.svg"),
            "icons/pixelate.svg" => include_bytes!("../assets/icons/pixelate.svg"),
            "icons/focus.svg" => include_bytes!("../assets/icons/focus.svg"),
            "icons/eye-off.svg" => include_bytes!("../assets/icons/eye-off.svg"),
            "icons/bubble.svg" => include_bytes!("../assets/icons/bubble.svg"),
            "icons/magnify.svg" => include_bytes!("../assets/icons/magnify.svg"),
            "icons/ruler.svg" => include_bytes!("../assets/icons/ruler.svg"),
            "icons/sliders.svg" => include_bytes!("../assets/icons/sliders.svg"),
            "icons/download.svg" => include_bytes!("../assets/icons/download.svg"),
            "icons/smile.svg" => include_bytes!("../assets/icons/smile.svg"),
            "icons/audio-waveform.svg" => include_bytes!("../assets/icons/audio-waveform.svg"),
            "icons/notebook-pen.svg" => include_bytes!("../assets/icons/notebook-pen.svg"),
            "icons/bot.svg" => include_bytes!("../assets/icons/bot.svg"),
            "icons/sliders-vertical.svg" => include_bytes!("../assets/icons/sliders-vertical.svg"),
            "icons/scan.svg" => include_bytes!("../assets/icons/scan.svg"),
            "icons/brush.svg" => include_bytes!("../assets/icons/brush.svg"),
            "icons/notebook-tabs.svg" => include_bytes!("../assets/icons/notebook-tabs.svg"),
            "icons/music-2.svg" => include_bytes!("../assets/icons/music-2.svg"),
            "icons/mouse.svg" => include_bytes!("../assets/icons/mouse.svg"),
            "icons/chevron-left.svg" => include_bytes!("../assets/icons/chevron-left.svg"),
            "icons/power.svg" => include_bytes!("../assets/icons/power.svg"),
            // Los fondos de imagen del editor de grabaciones (JPEG, con su miniatura).
            path if path.starts_with("wallpapers/") => match recording_editor::wallpapers::asset(path) {
                Some(bytes) => bytes,
                None => return Ok(None),
            },
            // Los de gpui-m3 van bajo `m3/icons/`, así que no chocan con estos.
            other => match gpui_m3::Assets::load_icon(other).or_else(|| flip_board::icon(other)) {
                Some(bytes) => bytes,
                None => return Ok(None),
            },
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// Generador pseudoaleatorio mínimo para los parpadeos; no amerita una crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Dónde vive la pill cuando nadie la arrastra.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Home {
    /// Tab pegado a un borde, centrado en `along`.
    Docked { edge: Edge, along: f32 },
    /// Gota de 52 px centrada en `center`.
    Floating { center: (f32, f32) },
}

/// La forma de la pill en este cuadro.
#[derive(Clone, Copy)]
enum PillShape {
    Tab {
        edge: Edge,
        rect: Rect,
        along: f32,
        thick: f32,
        /// En un costado, el bloque al lado de la columna con lo que cuelga
        /// del tab (`geometry::side_block`). Arriba lo que cuelga va dentro de
        /// `rect`.
        block: Option<Rect>,
    },
    Disc {
        center: (f32, f32),
    },
}

#[derive(Clone, Copy, PartialEq)]
enum WheelOpener {
    Click,
    Hover,
    Shortcut,
}

#[derive(Clone, Copy, PartialEq)]
enum PressTarget {
    Mark,
    /// La carátula de lo que suena: abre Ahora suena.
    Art,
    /// Una ficha de la tira, del nivel que sea: herramienta, «Más», «Atrás» o
    /// «Personalizar».
    Tool(StripId),
    /// Un contador de la bandeja: abre Agentes.
    Tray,
    Body,
}

/// Dónde cae un punto dentro del vistazo.
#[derive(Clone, Copy, PartialEq)]
enum PeekHit {
    Row(usize),
    Footer,
}

/// Botón apretado sobre la pill: todavía puede ser clic o arrastre.
struct Press {
    cursor: (f32, f32),
    /// Posición de la pill al empezar (centro de la gota, o `along` del tab
    /// en `.0`).
    anchor: (f32, f32),
    target: PressTarget,
    dragging: bool,
}

struct Pill {
    overlay: Option<win::Overlay>,
    /// El vidrio esmerilado detrás de la pill (`glass.rs`).
    glass: Option<glass::Glass>,
    scale_factor: f32,
    cursor: Option<(f32, f32)>,
    /// Dónde tenía GPUI el mouse en el cuadro anterior (`feed_mouse_move`).
    #[cfg(target_os = "macos")]
    mouse_seen: Option<gpui::Point<gpui::Pixels>>,
    swipe: Swipe,
    born: Instant,
    last_frame: Instant,
    ticks: u64,
    /// Nada cerca ni en marcha: el sondeo va lento (`tick_every`).
    calm: bool,
    /// Lo único en marcha es la onda (`TICK_WAVE`).
    wave_only: bool,
    fps: (Instant, u32),
    /// Con `PILL_FPS`: el último cuadro, la pausa más larga entre dos, cuántos
    /// se atrasaron (más de 20 ms) y la CPU del hilo al empezar el segundo.
    fps_frames: (Instant, f32, u32, f64),

    monitor: Rect,
    /// El área de trabajo con que se arma la pill en este momento: la de
    /// `work_full` o, fundida con el notch, desde debajo de él (`sync_work`).
    work: Rect,
    /// El área de trabajo del monitor: arriba desde la orilla aunque haya
    /// notch, como en una pantalla sin él. Con esta se guarda el lugar.
    work_full: Rect,
    dockable: Vec<Edge>,
    /// El notch de la cámara (las MacBook), en lógicos: la pill acoplada en
    /// él se funde con él (`fused`).
    notch: Option<Rect>,
    /// El notch es de mentira (`PILL_FAKE_NOTCH`): se dibuja, para verlo.
    fake_notch: bool,
    /// Hasta dónde llegan los menús de la app activa (Archivo… Ayuda), en
    /// lógicos; `None` si no se sabe (`refresh_menus`).
    menus_end: Option<f32>,
    menus_checked: Instant,
    /// El `app_menus_changes` de la última lectura; `None`: hay que leerlos.
    menus_seen: Option<u64>,
    /// El monitor, la escala y la esquina de la ventana con que se calcularon
    /// `monitor` y `work`.
    screen: Option<(win::Screen, f32, Option<(i32, i32)>)>,
    screen_checked: Instant,
    /// La ventana va camino al monitor guardado: al llegar, `home` se vuelve
    /// a leer del archivo en vez de reubicarse desde el principal.
    restore_home: bool,
    /// El monitor al que va la ventana, mientras no llega.
    moving_to: Option<win::Screen>,
    /// «Traer pill» a otro monitor: al llegar, la gota se pone bajo el cursor.
    summon_pending: bool,
    home: Home,
    press: Option<Press>,
    seat_started: Option<Instant>,
    hover_since: Option<Instant>,

    strip: Anim,
    strip_leave_at: Option<Instant>,
    /// Desde cuándo `tick` pide un cuadro que no llega (`render` lo borra), y
    /// si ya se avisó en el log. Diagnóstico de la pill que queda congelada en
    /// pantalla mientras su estado sigue (la tira abierta con el cursor lejos).
    unrendered: (Option<Instant>, bool),
    /// El tamaño del tab en reposo (`tab_size.rs`): sin molestar y la escala.
    tab_size: tab_size::TabSize,
    /// Cuánto del modo sin molestar se ve (0 la cara, 1 solo los ojos).
    quiet: Tween,
    /// Fundida y sin molestar: cuánto se ven los ojos (tras un rato sin
    /// usarla se esconden y asoman cada tanto) y en qué ala van (1: izquierda).
    quiet_eyes: Tween,
    quiet_side: Tween,
    /// La última vez que se usó la pill sin molestar (`update_quiet_eyes`).
    quiet_touched: Instant,
    /// El ancho y el alto del tab en reposo, camino a los elegidos.
    rest_w: Tween,
    rest_h: Tween,
    /// Editando el notch cerrado: los tiradores, las fichas y lo agarrado.
    resizing: Option<tab_size::Edit>,
    /// Cuánto se lleva desplegado Ahora suena con el scroll (`on_scroll`):
    /// de 0 a 1 baja el vistazo, de 1 a 2 se abre el panel con la letra.
    scroll_pull: f32,
    /// Hay un despliegue siguiendo a los dedos: el vistazo y el panel no se
    /// animan solos hasta soltar.
    scroll_scrub: bool,
    /// Dónde estaba al empezar el gesto (`scroll_pull`).
    scroll_from: f32,
    /// El panel se abrió o se está cerrando con el scroll, o se abrió desde
    /// su vistazo: su contenido aparece a medida que crece, no recién al
    /// final, y el vistazo se funde en él (`media_peek_morph`).
    panel_scrolled: bool,
    /// Se levantaron los dedos: la inercia que sigue llegando todavía mueve,
    /// y cuando para se acomoda.
    scroll_released: bool,
    /// Hacia dónde fue el último movimiento (1 o -1): al acomodarse sigue
    /// para ese lado.
    scroll_dir: f32,
    scroll_last: Instant,
    /// Hasta dónde quiere llegar el scroll. Con el trackpad es `scroll_pull`
    /// mismo; con la rueda del mouse, `scroll_pull` lo alcanza suave en cada
    /// cuadro (`ease_scroll`).
    scroll_goal: f32,
    scroll_eased_at: Instant,
    /// El botón izquierdo estaba apretado en el sondeo anterior.
    button_was_down: bool,
    /// El cursor está sobre la letra que cuelga: si la letra ya estaba del
    /// todo afuera cuando llegó (solo entonces abre el vistazo).
    hang_entry: Option<bool>,
    strip_hover: Vec<Anim>,
    /// El hover de la columna de la cara con la tira grande abierta.
    face_hover: Anim,
    strip_pulse: Option<(usize, Instant)>,
    /// Lo que anima el estilo M3 Expressive de la pill (`pill_look.rs`).
    look: pill_look::LookState,
    /// Qué herramientas están a la vista, cuáles detrás de «Más» y cuáles
    /// fuera (`pill_tools.rs`). Lo elige el editor del notch.
    layout: Layout,
    /// Qué paso de la tira se está viendo. Cambia al tocar «Más», «Atrás» o
    /// «Personalizar».
    strip_page: Page,
    /// El cambio de paso en curso, mientras se anima.
    page_switch: Option<PageSwitch>,
    /// El reloj de la presión larga sobre una ficha: abre el editor.
    hold: Option<(PressTarget, Instant)>,

    wheel_target_open: bool,
    wheel_time: f32,
    /// El nivel que muestra la rueda: el suyo, aparte del de la tira.
    wheel_page: Page,
    /// Cuánto se corrió el brote de los gajos al cambiar de nivel: vuelven a
    /// salir del núcleo sin que este se recoja.
    wheel_bloom: f32,
    /// La página que se va al cambiar de nivel y el `wheel_time` del cambio:
    /// sus gajos se recogen mientras brotan los nuevos.
    wheel_leaving: Option<(Page, f32)>,
    wheel_opener: WheelOpener,
    wheel_leave_at: Option<Instant>,
    wheel_hover: Vec<Tween>,
    /// Expressive: los resortes de la rueda como menú FAB (`wheel_m3.rs`).
    wheel_m3: wheel_m3::WheelMotion,
    shortcut_was_down: bool,

    panel: Entity<ClipboardPanel>,
    /// Qué herramienta ocupa el notch (abierto o cerrándose).
    notch_tool: NotchTool,
    /// El lanzador (`launcher.rs`): otro contenido del mismo notch.
    launcher: Entity<launcher::LauncherPanel>,
    /// Agentes (`agents.rs`).
    agents: Entity<agents::AgentsPanel>,
    /// Sistema (`system.rs`).
    system: Entity<system::SystemPanel>,
    /// El editor de los niveles de la pill (`customize.rs`).
    customize: Entity<customize::CustomizePanel>,
    /// Archivos sobre el notch: invitación a soltar y opciones (`drop_tools.rs`).
    drop_panel: Entity<drop_tools::DropPanel>,
    /// El inicio de Atic (`NotchTool::Inicio`).
    home_panel: Entity<home_panel::HomePanel>,
    /// Lo que suena (`media.rs`) y su panel.
    media: media::Media,
    media_panel: Entity<media::MediaPanel>,
    /// Quién usa el micrófono o la cámara (`privacy.rs`).
    privacy: privacy::Privacy,
    /// La grabadora de Reuniones: la misma de la ventana (`meetings::Studio`).
    studio: Entity<meetings::Studio>,
    /// Reuniones en el notch: lo que abre su herramienta.
    meetings_notch: Entity<meetings::MeetingsNotch>,
    /// Grabando: el reloj que muestra el tab. Cambia una vez por segundo.
    rec_clock: Option<String>,
    pomodoro: pomodoro::Pomodoro,
    /// El foco del panel del Pomodoro (lo dibuja la pill: no es otra vista).
    pomodoro_focus: gpui::FocusHandle,
    /// La cara descansa a la derecha de la cámara (o del centro del tab) y
    /// ahí se queda al abrir la tira o un panel: se decide con todo cerrado y
    /// se guarda mientras haya algo abierto (`sync_face_side`).
    face_right: bool,
    /// La tira en grande (`pill_strip_large`): dos filas con nombres.
    strip_large: bool,
    /// Sin notch (`menu_mode.rs`): todo se abre bajo el ícono de la barra de
    /// menús.
    menu_mode: bool,
    /// El centro del ícono y el borde de abajo de la barra, en la ventana.
    menu_spot: (f32, f32),
    /// Se pidió el inicio en otro monitor: se abre al llegar la ventana.
    menu_pending: bool,
    /// El inicio de pasada al dejar el cursor sobre la carita (`menu_mode.rs`).
    menu_hover: menu_mode::MenuHover,
    /// Lo último puesto junto al ícono.
    menu_title: Option<String>,
    /// Lo que había crecido la franja de la tira al abrirse un panel
    /// (`strip_extra`).
    notch_from_extra: f32,
    /// El reloj del Pomodoro empezado, para el tab (cambia cada segundo).
    pomo_clock: Option<String>,
    /// Si el Pomodoro iba corriendo la última vez que se miró: una acción
    /// externa puede pausarlo o seguirlo sin que el texto del reloj cambie,
    /// y eso también se dibuja.
    pomo_running: bool,
    /// Computadores en el tab, donde el reloj: dónde anda el cursor («En Mac
    /// de Chris», «Desde LENOVO…») o un aviso corto, con el color del punto
    /// (`computers::tab_status`).
    kvm_tab: Option<(String, u32)>,
    /// Grabar la pantalla desde Capturas (`screen_recording.rs`).
    screen_rec: screen_recording::ScreenRecording,
    /// El tab con lo que suena: 0 normal, 1 con carátula (y onda si suena).
    live: Anim,
    /// Lo que suena está sonando (no en pausa).
    music_playing: bool,
    /// Desde cuándo está en pausa lo que sonaba.
    paused_since: Option<Instant>,
    /// Desde cuándo no hay pista (ver `TRACK_GONE_GRACE`).
    track_gone_since: Option<Instant>,
    /// Por qué el cursor sobre el tab no abre la tira, para `PILL_DEBUG`.
    strip_block: Option<&'static str>,
    /// El largo que necesita el tab para que quepa lo que muestra (`fit_length`).
    fit: Anim,
    /// Cuánto se ve el reloj de la izquierda (grabar, Pomodoro o
    /// Computadores): 0 escondido, 1 a la vista. La ficha y el tab crecen a
    /// la par con él, así el contenido no salta de sitio a mitad de camino.
    clock: Anim,
    /// La letra que cuelga del tab con lo que suena (`hang.rs`).
    hang: Anim,
    /// El relleno de la ola de la letra que cuelga y del vistazo (`media::wave_text`) y de qué
    /// letra es.
    lyric_fill: std::cell::Cell<media::lyric_wave::Fill>,
    lyric_wave_source: std::cell::Cell<Option<usize>>,
    /// El dictado (`dictation.rs`): el motor, su franja en el notch, el
    /// atajo de Atic y si estaba apretado en el cuadro anterior.
    dictation: dictation::Dictation,
    /// La cara hecha aviso de actualización (0..1, `face::paint_update`):
    /// mientras haya una versión nueva, aunque se haya dejado para «Luego».
    update_mark: Tween,
    /// El sistema pide reducir el movimiento: el aviso cambia sin morph y sin
    /// pulso. Se relee de vez en cuando (`sync_update_mark`).
    reduced_motion: bool,
    dict: Anim,
    dict_watch: dictation::Watch,
    dict_key_was_down: bool,
    /// El vistazo de uso de los agentes (`usage.rs`), al pasar sobre Agentes.
    usage: usage::Usage,
    usage_peek: Anim,
    /// En un costado, la altura a la que sale el bloque de lo que cuelga.
    block_along: Anim,
    /// Los vistazos de Color, Capturas, Textos, Flip y Sistema (`peeks.rs`).
    tool_peek: peeks::ToolPeek,
    usage_hover_since: Option<Instant>,
    usage_leave_at: Option<Instant>,
    /// El nivel de la salida, suavizado para la onda.
    level: f32,
    /// La ventana de Atic Code (`code`), si está abierta.
    code: Option<gpui::WindowHandle<code::CodeView>>,
    /// La gota volando hacia el notch o de vuelta.
    flight: Option<Flight>,
    /// Dónde vivía la pill antes de volar al notch; vuelve ahí al cerrarlo.
    away: Option<Home>,
    /// El lanzador en el centro de la pantalla (Ctrl+M), no en el notch.
    launcher_centered: bool,
    /// Los atajos globales de las herramientas (`hotkeys.rs`).
    hotkeys: std::sync::mpsc::Receiver<hotkeys::Action>,
    /// Lo pedido desde el ícono de la bandeja (`tray_icon.rs`).
    tray_icon: std::sync::mpsc::Receiver<tray_icon::Command>,
    /// Lo que pide el celular (`phone.rs`).
    phone: std::sync::mpsc::Receiver<phone::Command>,
    snippets: Entity<SnippetsPanel>,
    panel_open: bool,
    /// Alto del contenido del notch: sigue a lo que el panel necesita
    /// mostrar, así filtrar lo encoge o lo estira.
    notch_h: Anim,
    /// Lado a lado: con un panel fijado, abrir otra herramienta la pone a su
    /// derecha en vez de reemplazarlo. `pair` es la fijada (a la izquierda);
    /// se queda mientras el notch se angosta al soltarla. `pair_open` (0 a 1)
    /// ensancha el notch y trae la de la derecha: un solo progreso para los dos.
    pair: Option<NotchTool>,
    pair_open: Anim,
    /// Se está yendo la de la derecha (su atajo otra vez): `pair` es ella,
    /// dibujada a la derecha mientras se apaga, y la fijada vuelve a mandar.
    pair_right_leaving: bool,
    /// En un costado van una sobre otra (`stacked`): el alto de la de arriba,
    /// medido en cada sondeo.
    pair_top: f32,
    /// Un elemento del Portapapeles arrastrado dentro del notch, con el chat
    /// de Atic Code al lado: lo lleva la pill (una ficha bajo el cursor) y no
    /// el sistema, así nada cae en la app de abajo. Al salir del notch pasa
    /// a ser un arrastre normal (`start_drag`).
    notch_drag: Option<clipboard::Entry>,
    /// Burbuja de vista previa: 0 pegada al notch, 1 desprendida.
    preview: Tween,
    /// Lo que muestra; se queda mientras la burbuja vuelve al notch.
    preview_entry: Option<clipboard::Entry>,
    /// La bandeja: contadores del tab y vistazo de Agentes (`tray.rs`).
    tray: tray::Banner,
    /// Vistazo: 0 cerrado, 1 estirado con las últimas copiadas.
    peek: Anim,
    /// Las filas del vistazo del Clipboard, animadas: si llega una copia con
    /// él abierto, la forma crece pareja en vez de saltar una fila.
    peek_rows: Anim,
    peek_entries: Vec<clipboard::Entry>,
    peek_hover_since: Option<Instant>,
    /// Cuándo bajó el vistazo: el reloj de su entrada (letras, filas).
    peek_shown_at: Instant,
    peek_leave_at: Option<Instant>,
    peek_hovered: Option<PeekHit>,
    /// Botón apretado en el vistazo: clic pega, mover arrastra.
    peek_press: Option<(PeekHit, (f32, f32))>,
    /// `PILL_OPEN=peek`: el vistazo queda abierto un rato al arrancar.
    demo_peek_until: Option<Instant>,
    /// La mira de Capturas, encima de todo mientras dura (`capture.rs`).
    capture: Option<Entity<capture::CaptureView>>,
    /// Se espera la foto de la pantalla (captura, Flip o Pizarra). Dura a lo
    /// más `capture::FREEZE_DEADLINE` (`capture.rs`, `begin_pending`).
    capture_pending: bool,
    /// El número de la espera de ahora: lo que llegue de una anterior
    /// (cancelada o vencida) se descarta.
    pending_gen: u64,
    /// La mira que se está abriendo entra directo a elegir texto (el lanzador).
    capture_text: bool,
    /// El flip: la ventana del frente dada vuelta (`flip.rs`).
    flip: Option<Entity<flip::FlipView>>,
    flip_events: Option<Subscription>,
    flip_target: Option<paste::Target>,
    capture_events: Option<Subscription>,
    /// La pizarra, sobre la misma pantalla congelada (`board.rs`).
    board: Option<Entity<board::BoardView>>,
    board_events: Option<Subscription>,
    /// El cuentagotas de Color, encima de todo mientras dura (`color.rs`).
    color: Option<Entity<color::ColorView>>,
    color_events: Option<Subscription>,
    /// La mira o el cuentagotas en las otras pantallas (macOS).
    mirrors: spread::Mirrors,
    /// Algo que cuelga del notch un rato con la burbuja (la captura recién
    /// hecha) y hasta cuándo.
    toast: Option<(clipboard::Entry, Instant)>,
    /// La ventana estirada a todas las pantallas para la mira (`capture.rs`).
    span: Option<capture::Span>,
    /// Las capturas recientes, apiladas abajo a la derecha (`shelf.rs`).
    shelves: Vec<shelf::Shelf>,
    /// El id de la última foto del estante.
    shelf_seq: u64,
    panel_time: f32,
    /// M3 Expressive: cuánto se estiró el notch (resorte `SpatialSlow`, el
    /// mismo al abrir y al cerrar) y cuánto se ve su contenido (entra con
    /// `Effects` cuando el contenedor ya va en `NOTCH_CONTENT_AT`; sale con
    /// `EffectsFast`, antes de que el contenedor se achique). Mandan sobre
    /// `panel_time` salvo con el scroll o en vuelo (`notch_springs`).
    notch_open: SpringTrack,
    notch_content: SpringTrack,
    /// Las animaciones van con resortes (estilo M3 Expressive). Al cambiar el
    /// estilo en Apariencia, `restyle_motion` cambia de motor sin saltos.
    motion_expressive: bool,
    /// M3 Expressive: la ficha de la tira desde la que se abrió el notch, para
    /// que el panel crezca desde ella y vuelva a ella (`container_block`).
    notch_origin: Option<NotchOrigin>,
    /// Cerrándose: cuánto se había estirado el notch y en qué `panel_time`
    /// empezó a recogerse (`notch_grow`).
    close_from: Option<(f32, f32)>,
    /// Reabierto a medio cerrar: cuánto se veía el contenido. Es su piso hasta
    /// que la entrada normal lo alcanza, así no cae a cero y vuelve a entrar.
    content_hold: f32,
    /// Cambiando de herramienta con el notch abierto: de cuál viene y desde
    /// cuándo (el contenido viejo se va mientras entra el nuevo).
    /// El tercer valor es cuánto se veía la que se va al empezar el relevo
    /// (si se cambia de nuevo a mitad de otro, la que entraba sale desde ahí).
    tool_switch: Option<(NotchTool, Instant, f32)>,
    paste_target: Option<paste::Target>,

    eyes: (f32, f32),
    /// Hacia dónde miraban los ojos en el último cuadro pedido por el cursor.
    look_drawn: (f32, f32),
    /// Desde cuándo el cursor no se mueve.
    still_since: Instant,
    /// Una mirada al costado: hacia dónde y hasta cuándo.
    glance: Option<((f32, f32), Instant)>,
    next_glance: Instant,
    next_blink: Instant,
    blink_started: Option<Instant>,
    double_blink: bool,
    rng: Rng,
    _subscriptions: Vec<Subscription>,
}

/// Dónde gotea la rueda: desde qué punto, unida a qué círculo de la pill y
/// con qué centro final.
struct WheelPlace {
    source: (f32, f32),
    source_r: f32,
    anchor: Circle,
    center: (f32, f32),
    /// Expressive: dónde se planta el núcleo. En la gota, sobre ella aunque
    /// esté junto a una orilla (`wheel_m3::fan` abre los gajos en arco).
    core: (f32, f32),
    /// Expressive: dónde caben los gajos: el área de trabajo sin la franja
    /// del tab.
    room: Rect,
}

/// Geometría del panel en un instante de su línea de tiempo.
#[derive(Clone, Copy)]
struct PanelShape {
    rect: Rect,
    content: f32,
    /// El panel es el cuerpo estirado del notch: no tiene silueta, sombra ni
    /// cuello propios.
    notch: bool,
    /// El borde del notch: el contenido se recorta con las esquinas del lado
    /// que mira al escritorio.
    edge: Edge,
    /// Círculo de la pill y círculo del panel que une el cuello.
    anchor: Circle,
    near: Circle,
}

/// Geometría de la burbuja de vista previa.
#[derive(Clone, Copy)]
struct PreviewShape {
    rect: Rect,
    content: f32,
    anchor: Circle,
    near: Circle,
    shadow: f32,
}

/// Todo lo que se dibuja en un cuadro, calculado antes de pintar.
struct Frame {
    palette: Palette,
    /// Colores, tamaños y sombras del estilo de la pill (`pill_look.rs`).
    tokens: pill_look::PillTokens,
    /// Expressive: las fichas de la tira como grupo conectado, bajo los íconos.
    strip_segments: Vec<pill_look::StripSegment>,
    /// Expressive: el contenedor de la cara, con su forma de este cuadro.
    mark_container: Option<pill_look::MarkPaint>,
    /// El color de la cara (sobre su contenedor, el que va con él).
    mark_ink: Hsla,
    skin: Hsla,
    /// La piel para los contornos: lisa o en degradado (`appearance::Skin`).
    /// Pegada al notch, negra.
    fill: appearance::Skin,
    pill: PillShape,
    mark: (f32, f32),
    /// El tamaño de la cara y cuánto de ella son solo los ojos (`mark_look`).
    mark_size: f32,
    eyes_only: f32,
    /// Cuánto se ve la cara: sin molestar en el notch de la cámara, se esconde.
    mark_alpha: f32,
    /// Hacia qué lado de los ojos va el punto de avisos (-1: a la izquierda).
    pending_side: f32,
    /// El notch cerrado en el orden elegido: dónde va cada cosa y a qué
    /// escala (`tab_size.rs`). Sin él, cada cosa en su lugar de siempre.
    places: Option<tab_size::RestPlaces>,
    /// Sin molestar y con avisos sin ver: cuánto se ve el punto que
    /// parpadea junto a los ojos (0 sin él).
    pending_pulse: f32,
    eyes: (f32, f32),
    blink: f32,
    /// Cuánto de la cara es el aviso de actualización (0..1) y la fase de su
    /// pulso (`None` sin movimiento).
    update: f32,
    pulse: Option<f32>,
    strip_tools: Vec<IconDraw>,
    /// La tira grande: el nombre bajo cada ícono.
    strip_labels: Vec<StripLabel>,
    core: Option<(f32, f32, f32)>,
    core_anchor: Circle,
    blobs: Vec<(f32, f32, f32)>,
    wheel_icons: Vec<IconDraw>,
    wheel_shadow: Option<(f32, f32, f32, f32)>,
    /// Expressive: la rueda como menú FAB (núcleo y botones, sin íconos).
    wheel_m3: Option<wheel_m3::WheelPaint>,
    panel: Option<PanelShape>,
    preview: Option<PreviewShape>,
    /// Sin notch, el vistazo de una herramienta al lado de la tarjeta.
    side_card: Option<Rect>,
    walls: Vec<Circle>,
    /// En un costado con su bloque: la columna y el bloque en un solo
    /// contorno (`geometry::side_outline`).
    outline: Option<Vec<(f32, f32)>>,
    /// La pill es de vidrio: tinte translúcido sobre el blur de `glass.rs`.
    glass: bool,
    /// Sin notch: la piel, la cara y lo del tab no se pintan (`menu_mode.rs`).
    hidden: bool,
    /// Cuánto tapa ese tinte: más con contenido (`content_amount`), parejo
    /// en todo el tab para que no se vea un corte bajo la franja.
    tint: f32,
    /// Lo que suena: cuánto se ve (0..1), la carátula y dónde va.
    live: f32,
    art: Option<std::sync::Arc<gpui::RenderImage>>,
    art_center: Option<(f32, f32)>,
    /// El cursor está sobre la carátula o la onda: la carátula crece un poco,
    /// para que se note que abre algo.
    art_hover: bool,
    /// Nivel de la salida (0..1) y el reloj, para la onda.
    level: f32,
    time: f32,
    /// Color del ícono de privacidad, si algo usa el micrófono o la cámara.
    privacy: Option<u32>,
    /// Cuánto están abiertos la tira o el notch (0 a 1): lo que lleva la cara al
    /// extremo y el ícono de privacidad de su lado a debajo de ella.
    privacy_open: f32,
    /// Grabando una reunión: el reloj. Va donde iría la carátula.
    /// El reloj de la izquierda del tab y el color de su punto (grabar o
    /// Pomodoro).
    recording: Option<(String, Hsla)>,
    /// Cuánto se ve ese reloj (`clock`): entra y sale con fundido.
    rec_alpha: f32,
    /// En pausa: carátula atenuada con ▶ y sin onda.
    paused: bool,
    /// La onda a la derecha (`bars_shown`).
    bars: bool,
    /// Fundida con el notch de la cámara: el tab sube hasta la orilla, negro
    /// puro, sin vidrio ni sombra.
    fused: Option<Rect>,
    /// El notch de mentira (`PILL_FAKE_NOTCH`), que se dibuja encima de todo
    /// para ver dónde quedaría la cámara.
    fake_notch: Option<Rect>,
}

/// El nombre de una ficha de la tira grande, centrado en `center` y recortado
/// con elipsis a `max_w`.
struct StripLabel {
    text: SharedString,
    center: (f32, f32),
    color: Hsla,
    max_w: f32,
}

struct IconDraw {
    path: &'static str,
    center: (f32, f32),
    size: f32,
    color: Hsla,
    /// En vez del ícono, esta imagen: Ahora suena lleva la carátula de lo
    /// que suena, para que se entienda que ahí está la música.
    art: Option<std::sync::Arc<gpui::RenderImage>>,
    /// M3: la herramienta abierta, con el trazo más grueso (`BOLD_ICONS`).
    bold: bool,
}

/// Los íconos de lucide con el trazo más grueso: `icons/bold/x.svg` es
/// `icons/x.svg` con 2,2 en vez de 1,6. Marcan la herramienta abierta en la
/// tira y la rueda cuando el ícono no tiene Material Symbol (`icons::styled`).
const BOLD_ICONS: &str = "icons/bold/";

/// El cambio de paso de la tira («Más», «Atrás»), con el ritmo de los paneles
/// de Atic: las fichas que se van salen en el primer tramo, el tab se estira
/// entre medio y las nuevas entran al final, escalonadas, desde el lado al
/// que se avanza.
const PAGE_SWITCH_MS: f32 = 620.0;
/// Hasta dónde (de 0 a 1) salen las fichas viejas.
const PAGE_OUT_END: f32 = 0.42;
/// El tramo en que el tab cambia de largo.
const PAGE_LENGTH_START: f32 = 0.14;
const PAGE_LENGTH_SPAN: f32 = 0.72;
/// Desde dónde entran las nuevas, cuánto dura cada una y su escalón máximo.
const PAGE_IN_START: f32 = 0.48;
const PAGE_IN_SPAN: f32 = 0.34;
const PAGE_IN_STAGGER: f32 = 0.03;
/// Cuánto se corren las fichas al salir y al entrar.
const PAGE_SLIDE: f32 = 8.0;

/// Lo que muestra el despliegue del scroll a `pull` de recorrido (rueda o
/// trackpad, igual). Lo visible no va parejo con el recorrido: el vistazo
/// recién asoma en su segunda mitad y la forma del notch cambia casi todo al
/// principio del suyo. Cada tramo se recorre con una curva que reparte lo que
/// se ve, y en el vistazo (1) los dos frenan: una parada suave, sin tirón.
fn scroll_shown(pull: f32) -> f32 {
    if pull <= 1.0 {
        1.0 - (1.0 - pull).powi(2)
    } else {
        1.0 + (pull - 1.0).powi(2)
    }
}

/// El recorrido que muestra `shown` (`scroll_shown` al revés): un gesto que
/// empieza a medio camino parte de donde se ve.
fn scroll_raw(shown: f32) -> f32 {
    if shown <= 1.0 {
        1.0 - (1.0 - shown).max(0.0).sqrt()
    } else {
        1.0 + (shown - 1.0).sqrt()
    }
}

/// Cuánto se ve la herramienta que entra en un relevo, `t` ms después de
/// empezar (`tool_switch`).
fn switch_in(t: f32) -> f32 {
    ease_smooth_out(segment(t, SWITCH_MS * 0.3, SWITCH_MS * 0.7))
}

/// El `panel_time` en que la curva de abrir (`ease_island`) llega a `grow`,
/// antes del sobrepaso.
fn rising_time(grow: f32) -> f32 {
    let (mut low, mut high) = (0.0_f32, 0.5_f32);
    for _ in 0..20 {
        let mid = (low + high) / 2.0;
        if ease_island(mid) < grow {
            low = mid;
        } else {
            high = mid;
        }
    }
    high * NOTCH_MORPH_MS
}

fn ease_page(t: f32) -> f32 {
    cubic_bezier(0.45, 0.0, 0.2, 1.0, t)
}

struct PageSwitch {
    at: Instant,
    /// Las fichas del paso que se deja, para dibujarlas saliendo.
    from: Vec<StripId>,
    /// El largo del tab abierto al empezar.
    from_length: f32,
    /// 1 hacia «Más» (las nuevas llegan desde el final), -1 de vuelta.
    dir: f32,
    /// M3 Expressive: el progreso sigue un resorte `SpatialSlow` (los mismos
    /// tramos, `segment`, sobre él) en vez de ir parejo.
    spring: bool,
}

impl PageSwitch {
    fn progress(&self, now: Instant) -> f32 {
        if self.spring {
            return anim::spring_progress(SpringKind::SpatialSlow, now.saturating_duration_since(self.at));
        }
        (now.duration_since(self.at).as_secs_f32() * 1000.0 / PAGE_SWITCH_MS).clamp(0.0, 1.0)
    }
}

impl Pill {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let now = Instant::now();
        let seed = now.elapsed().as_nanos() as u64 ^ 0x9e37_79b9_7f4a_7c15;
        let panel = cx.new(ClipboardPanel::new);
        let snippets = cx.new(SnippetsPanel::new);
        let launcher = cx.new(launcher::LauncherPanel::new);
        let agents = cx.new(agents::AgentsPanel::new);
        let media = media::Media::start();
        actions::install_media(media.clone());
        // El Pomodoro y el dictado se comparten con las acciones tal cual
        // viven en la pill: un clon del mismo mango, sin otro dueño.
        let pomodoro = pomodoro::Pomodoro::load();
        actions::install_pomodoro(pomodoro.clone());
        let dictation = dictation::Dictation::new();
        actions::install_dictation(dictation.clone());
        let phone = phone::start(media.clone());
        // El mouse y el teclado compartidos con otro computador, si ya hay vinculados.
        computers::start();
        // Los restos de un traspaso de reuniones cortado.
        migrate::startup();
        let dict_watch = dictation::Watch::spawn();
        let hotkeys = hotkeys::spawn(dict_watch.clone());
        // Agentes lleva un mini reproductor al pie con lo mismo que suena.
        agents.update(cx, |panel, _| panel.media = Some(media.clone()));
        let privacy = privacy::Privacy::start();
        // Un solo hilo para hablar con el audio y las pantallas: lo usan
        // Sistema y Ahora suena (volumen y salida).
        let backend = system::os::Backend::start();
        actions::install_system(backend.clone());
        let media_panel = cx.new(|cx| media::MediaPanel::new(media.clone(), backend.clone(), cx));
        let system = cx.new(|cx| system::SystemPanel::new(privacy.clone(), backend, cx));
        let customize = cx.new(customize::CustomizePanel::new);
        let drop_panel = cx.new(drop_tools::DropPanel::new);
        let home_panel = cx.new(home_panel::HomePanel::new);
        let studio = meetings::studio(cx);
        let meetings_notch = cx.new(|cx| meetings::MeetingsNotch::new(studio.clone(), cx));
        // Una grabación de pantalla a medias no se pierde al salir (ni al actualizar).
        cx.on_app_quit(|pill: &mut Self, _| {
            pill.save_screen_recording_on_quit();
            // Una copia a medias se cancela ordenada: al repetirla, sigue donde quedó.
            backup::quit();
            // Lo que se está comprimiendo corta sin dejar nada a medias.
            storage_saver::stop();
            async {}
        })
        .detach();
        storage_saver::watch(cx);
        let subscriptions = vec![
            cx.subscribe(&meetings_notch, |pill, _, event: &meetings::MeetingsNotchEvent, cx| match event {
                meetings::MeetingsNotchEvent::Close => pill.close_panel(true, cx),
            }),
            // La grabadora avisa a ~20 fps mientras graba. El tab solo cambia
            // cuando cambia el segundo; el vistazo de Reuniones, con sus
            // medidores, cada vez.
            cx.observe(&studio, |pill, studio, cx| {
                let s = studio.read(cx);
                // El celular muestra el cronómetro y puede detenerla.
                phone::set_recording(s.recording().then(|| s.elapsed()).flatten().map(|elapsed| {
                    chrono::Utc::now().timestamp_millis() - elapsed.as_millis() as i64
                }));
                let clock = matches!(s.stage(), meetings::Stage::Recording | meetings::Stage::Stopping)
                    .then(|| s.elapsed().map(meetings::stopwatch))
                    .flatten()
                    .or_else(|| pill.screen_rec.clock());
                let peek = pill.tool_peek_owner() == Some(REUNIONES_TOOL);
                if clock != pill.rec_clock || peek {
                    pill.rec_clock = clock;
                    cx.notify();
                }
            }),
            cx.subscribe(&drop_panel, |pill, _, event: &drop_tools::DropPanelEvent, cx| match event {
                drop_tools::DropPanelEvent::Close => pill.close_panel(true, cx),
            }),
            cx.subscribe_in(&home_panel, window, |pill, _, event: &home_panel::HomeEvent, window, cx| match event {
                home_panel::HomeEvent::Close => pill.close_panel(true, cx),
                home_panel::HomeEvent::Open(entry) => pill.open_home_entry(*entry, window, cx),
                home_panel::HomeEvent::Record => pill.studio.update(cx, |studio, cx| studio.toggle_recording(cx)),
                home_panel::HomeEvent::Install => pill.agents.update(cx, |panel, cx| panel.tray_install(cx)),
                home_panel::HomeEvent::MediaToggle => pill.media.control(media::Control::Toggle),
            }),
            cx.subscribe(&customize, |pill, _, event: &customize::CustomizeEvent, cx| match event {
                customize::CustomizeEvent::Close => pill.close_panel(true, cx),
                customize::CustomizeEvent::Placed(layout) => pill.layout_changed(layout.clone(), cx),
            }),
            cx.subscribe(&media_panel, |pill, _, event: &media::MediaEvent, cx| match event {
                media::MediaEvent::Close => pill.close_panel(true, cx),
            }),
            cx.subscribe(&system, |pill, _, event: &system::SystemEvent, cx| match event {
                system::SystemEvent::Close => pill.close_panel(true, cx),
                system::SystemEvent::Action(action) => {
                    let action = *action;
                    pill.close_panel(false, cx);
                    if let Err(error) = launcher::system_action(action) {
                        eprintln!("sistema: {error}");
                    }
                }
            }),
            cx.subscribe_in(&agents, window, |pill, _, event: &agents::AgentsEvent, window, cx| {
                // «Ver» en el vistazo no encontró la terminal: el notch dice por qué.
                if matches!(event, agents::AgentsEvent::Explain) {
                    pill.open_notch(NotchTool::Agentes, window, cx);
                } else if matches!(event, agents::AgentsEvent::FreeSpace) {
                    pill.open_notch(NotchTool::Sistema, window, cx);
                    pill.system.update(cx, |panel, cx| panel.show_space(cx));
                } else {
                    pill.agents_event(event, cx)
                }
            }),
            cx.subscribe_in(
                &launcher,
                window,
                |pill, _, event: &launcher::LauncherEvent, window, cx| {
                    pill.launcher_event(event, window, cx)
                },
            ),
            cx.subscribe_in(&panel, window, |pill, _, event: &PanelEvent, window, cx| match event {
                PanelEvent::Paste(entry) => pill.paste(entry.clone(), cx),
                PanelEvent::Drag(entry) => pill.begin_drag(entry.clone(), cx),
                PanelEvent::Draw(entry) => pill.edit_entry(entry, window, cx),
                PanelEvent::ToCode(path) => {
                    pill.close_panel(false, cx);
                    pill.open_code(cx);
                    if let Some(handle) = pill.code {
                        let path = path.clone();
                        let _ = handle.update(cx, |view, window, cx| view.attach_from_pill(vec![path], window, cx));
                    }
                }
                PanelEvent::Close => pill.close_panel(true, cx),
            }),
            cx.subscribe(&snippets, |pill, _, event: &SnippetEvent, cx| match event {
                SnippetEvent::Paste(text) => pill.paste_text(text.clone(), cx),
                SnippetEvent::Close => pill.close_panel(true, cx),
            }),
            // Clic fuera del panel: la ventana pierde el foco y el panel se cierra,
            // salvo que esté fijado.
            cx.observe_window_activation(window, |pill, window, cx| {
                if !window.is_window_active() && pill.panel_open && !pill.panel_pinned(cx) {
                    pill.close_panel(false, cx);
                }
            }),
        ];

        let scale_factor = window.scale_factor();
        let viewport = window.viewport_size();
        let overlay = win::Overlay::attach(window);
        let viewport = Rect::new(
            0.0,
            0.0,
            f32::from(viewport.width),
            f32::from(viewport.height),
        );
        let (monitor, work, dockable, notch) = overlay
            .as_ref()
            .and_then(|overlay| screen_geometry(overlay, scale_factor))
            .unwrap_or((viewport, viewport, geometry::dockable_edges(&viewport, &viewport), None));
        log_notch(notch);
        let (notch, fake_notch) = (notch.map(|(rect, _)| rect), notch.is_some_and(|(_, fake)| fake));
        let screen = overlay.as_ref().and_then(|overlay| {
            Some((overlay.screen()?, scale_factor, overlay.origin()))
        });
        // Si la pill quedó en otro monitor, la ventana se va allá y, al
        // llegar, `refresh_screen` vuelve a leer dónde estaba. Si no, igual
        // se calza al suyo: GPUI la abre en lógicos y puede quedar corrida.
        let mut restore_home = false;
        let mut moving_to = None;
        if let Some((overlay, (current, _, _))) = overlay.as_ref().zip(screen) {
            let saved = saved_screen().filter(|saved| saved.monitor != current.monitor);
            restore_home = saved.is_some();
            moving_to = saved;
            overlay.move_to(&saved.unwrap_or(current));
        }
        let home = snap_home(
            load_home(&work, &dockable).unwrap_or_else(|| default_home(&work, notch.as_ref())),
            notch.as_ref(),
        );

        let glass = glass::enabled().then(glass::Glass::new).flatten();
        let tab_size = tab_size::load();
        dictation_link::register_pill();
        let mut pill = Self {
            overlay,
            glass,
            scale_factor,
            cursor: None,
            #[cfg(target_os = "macos")]
            mouse_seen: None,
            swipe: Swipe::default(),
            born: now,
            last_frame: now,
            ticks: 0,
            calm: false,
            wave_only: false,
            fps: (now, 0),
            fps_frames: (now, 0.0, 0, 0.0),
            monitor,
            work,
            work_full: work,
            dockable,
            notch,
            fake_notch,
            menus_end: None,
            menus_checked: now,
            menus_seen: None,
            screen,
            screen_checked: now,
            restore_home,
            moving_to,
            summon_pending: false,
            home,
            press: None,
            seat_started: None,
            hover_since: None,
            strip: Anim::of(Tween::new(0.0, Duration::from_millis(240), ease_island), SpringKind::Spatial),
            strip_leave_at: None,
            unrendered: (None, false),
            quiet: Tween::new(if tab_size.quiet { 1.0 } else { 0.0 }, Duration::from_millis(320), ease_island),
            quiet_eyes: Tween::new(1.0, Duration::from_millis(700), ease_island),
            quiet_side: Tween::new(0.0, Duration::from_millis(320), ease_island),
            quiet_touched: now,
            rest_w: Tween::new(tab_size.width, Duration::from_millis(320), ease_island),
            rest_h: Tween::new(tab_size.height, Duration::from_millis(320), ease_island),
            tab_size,
            resizing: None,
            scroll_pull: 0.0,
            scroll_scrub: false,
            scroll_from: 0.0,
            panel_scrolled: false,
            scroll_released: false,
            scroll_dir: 0.0,
            hang_entry: None,
            scroll_last: Instant::now(),
            scroll_goal: 0.0,
            scroll_eased_at: Instant::now(),
            button_was_down: false,
            // Como `.p-island-tool` en la web: crece con un leve rebote.
            // El hover es por posición en el paso que se está viendo, así que
            // hay uno por ficha del paso más largo.
            strip_hover: (0..pill_tools::STRIP_MAX)
                .map(|_| Anim::of(Tween::hover(0.0, Duration::from_millis(240), ease_island), SpringKind::Effects))
                .collect(),
            face_hover: Anim::of(Tween::hover(0.0, Duration::from_millis(240), ease_island), SpringKind::Effects),
            strip_pulse: None,
            look: pill_look::LookState::default(),
            layout: pill_tools::load(),
            strip_page: Page::Ring,
            page_switch: None,
            hold: None,
            wheel_target_open: false,
            wheel_time: 0.0,
            wheel_page: Page::Ring,
            wheel_bloom: 0.0,
            wheel_leaving: None,
            wheel_opener: WheelOpener::Click,
            wheel_leave_at: None,
            wheel_hover: (0..pill_tools::STRIP_MAX)
                .map(|_| Tween::hover(0.0, Duration::from_millis(120), ease_smooth_out))
                .collect(),
            wheel_m3: wheel_m3::WheelMotion::default(),
            shortcut_was_down: false,
            notch_h: Anim::of(
                Tween::new(panel.read(cx).desired_height(), Duration::from_millis(280), ease_smooth_out),
                SpringKind::SpatialSlow,
            ),
            pair: None,
            pair_open: Anim::of(Tween::new(0.0, Duration::from_millis(PAIR_MS), ease_island), SpringKind::SpatialSlow),
            pair_right_leaving: false,
            pair_top: 0.0,
            notch_drag: None,
            preview: Tween::new(0.0, Duration::from_millis(280), ease_smooth_out),
            preview_entry: None,
            peek: Anim::of(Tween::new(0.0, Duration::from_millis(DRAWER_MS), ease_island), SpringKind::Spatial),
            peek_rows: Anim::of(Tween::new(1.0, Duration::from_millis(DRAWER_MS), ease_island), SpringKind::Spatial),
            peek_entries: Vec::new(),
            peek_hover_since: None,
            peek_shown_at: now,
            peek_leave_at: None,
            peek_hovered: None,
            peek_press: None,
            demo_peek_until: std::env::var("PILL_OPEN")
                .is_ok_and(|tool| tool == "peek")
                .then(|| now + Duration::from_secs(12)),
            capture: None,
            capture_pending: false,
            pending_gen: 0,
            capture_text: false,
            flip: None,
            flip_events: None,
            flip_target: None,
            capture_events: None,
            board: None,
            board_events: None,
            color: None,
            color_events: None,
            mirrors: spread::Mirrors::default(),
            toast: None,
            span: None,
            shelves: Vec::new(),
            shelf_seq: 0,
            panel,
            notch_tool: NotchTool::Clipboard,
            launcher,
            agents,
            system,
            customize,
            drop_panel,
            home_panel,
            media,
            media_panel,
            privacy,
            studio,
            meetings_notch,
            rec_clock: None,
            pomodoro,
            pomodoro_focus: cx.focus_handle(),
            face_right: false,
            strip_large: atic_core::AppDirs::new()
                .ok()
                .map_or(true, |dirs| atic_core::Config::load(&dirs.config_path()).pill_strip_large),
            menu_mode: menu_mode::load(),
            menu_spot: (0.0, 0.0),
            menu_pending: false,
            menu_hover: Default::default(),
            menu_title: None,
            notch_from_extra: 0.0,
            pomo_clock: None,
            pomo_running: false,
            kvm_tab: None,
            screen_rec: Default::default(),
            tray: tray::Banner::new(),
            live: Anim::new(
                Tween::new(0.0, Duration::from_millis(320), ease_island),
                SpringTrack::new(0.0, SpringKind::SpatialFast).leaving(SpringKind::EffectsFast),
            ),
            music_playing: false,
            paused_since: None,
            track_gone_since: None,
            strip_block: None,
            fit: Anim::new(
                Tween::new(TAB_LENGTH, Duration::from_millis(320), ease_island),
                SpringTrack::new(TAB_LENGTH, SpringKind::SpatialFast).leaving(SpringKind::EffectsFast),
            ),
            // El reloj entra con el tab y sale más rápido que lo que entró.
            clock: Anim::new(
                Tween::new(0.0, Duration::from_millis(240), ease_island),
                SpringTrack::new(0.0, SpringKind::SpatialFast).leaving(SpringKind::EffectsFast),
            ),
            hang: Anim::of(Tween::new(0.0, Duration::from_millis(DRAWER_MS), ease_island), SpringKind::Spatial),
            lyric_fill: Default::default(),
            lyric_wave_source: Default::default(),
            dictation,
            // ~620 ms con `SLOW`; los tramos y sus curvas van al pintar.
            update_mark: Tween::new(0.0, Duration::from_millis(420), |t| t),
            reduced_motion: crate::code::style::system_reduced_motion(),
            dict: Anim::of(Tween::new(0.0, Duration::from_millis(DRAWER_MS), ease_island), SpringKind::Spatial),
            dict_watch,
            dict_key_was_down: false,
            usage: usage::Usage::default(),
            usage_peek: Anim::of(Tween::new(0.0, Duration::from_millis(DRAWER_MS), ease_island), SpringKind::Spatial),
            block_along: Anim::of(Tween::new(0.0, Duration::from_millis(240), ease_island), SpringKind::Spatial),
            tool_peek: peeks::ToolPeek::new(),
            usage_hover_since: None,
            usage_leave_at: None,
            level: 0.0,
            code: None,
            flight: None,
            away: None,
            launcher_centered: false,
            hotkeys,
            tray_icon: tray_icon::spawn(),
            phone,
            snippets,
            panel_open: false,
            panel_time: 0.0,
            notch_open: SpringTrack::new(0.0, SpringKind::SpatialSlow),
            notch_content: SpringTrack::new(0.0, SpringKind::Effects).leaving(SpringKind::EffectsFast),
            motion_expressive: false,
            notch_origin: None,
            close_from: None,
            content_hold: 0.0,
            tool_switch: None,
            paste_target: None,
            eyes: (0.0, 0.0),
            look_drawn: (0.0, 0.0),
            still_since: now,
            glance: None,
            next_glance: now,
            next_blink: now,
            blink_started: None,
            double_blink: false,
            rng: Rng(seed | 1),
            _subscriptions: subscriptions,
        };
        pill.sync_work();
        #[cfg(target_os = "macos")]
        tray_icon::set_panel_mode(pill.menu_mode);
        pill.sync_menu_spot();
        pill.schedule_blink(now);

        // `PILL_OPEN=clipboard` abre el panel al arrancar: para revisar el
        // diseño con una captura sin tener que mover el mouse.
        let open_on_start = std::env::var("PILL_OPEN")
            .ok()
            // `PILL_CLIP_DEMO=muchos` (solo en debug): el panel con datos falsos.
            .or_else(|| history::demo_dir().map(|_| "clipboard".to_string()));
        let notch_on_start = open_on_start.as_deref().and_then(notch_tool_named);
        // `PILL_OPEN_SEQ=clipboard,textos,cerrar`: abre esas herramientas una
        // tras otra con el notch abierto (cada `PILL_OPEN_STEP_MS`, 1500 por
        // omisión) y «cerrar» lo cierra: para ver el cambio de contenido y
        // el cierre en un borde sin teclas ni clics.
        if let Ok(seq) = std::env::var("PILL_OPEN_SEQ") {
            let step = std::env::var("PILL_OPEN_STEP_MS")
                .ok()
                .and_then(|ms| ms.parse().ok())
                .unwrap_or(1500);
            cx.spawn_in(window, async move |this, cx| {
                for name in seq.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                    cx.background_executor()
                        .timer(Duration::from_millis(step))
                        .await;
                    let name = name.to_string();
                    let alive = this.update_in(cx, |pill, window, cx| match notch_tool_named(&name) {
                        Some(tool) => pill.open_notch(tool, window, cx),
                        None => pill.close_panel(true, cx),
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        // `PILL_REC_TEST=<s>`: graba un pedazo de pantalla, sin audio, y sale de Atic a los
        // tantos segundos con la grabación en curso: el video tiene que quedar guardado.
        if let Some(secs) = std::env::var("PILL_REC_TEST").ok().and_then(|s| s.parse::<u64>().ok()) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let _ = this.update(cx, |pill, cx| {
                    let options = screen_recording::RecordOptions { mic: false, system: false, show_pill: true, smooth_cursor: false };
                    let region = atic_capture::Rect { x: 0, y: 0, width: 640, height: 400 };
                    pill.start_screen_recording(region, options, cx);
                });
                cx.background_executor().timer(Duration::from_secs(secs)).await;
                tracing::warn!("PILL_REC_TEST: saliendo con la grabación en curso");
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
        // `PILL_OPEN=editar-notch`: la edición del notch cerrado al arrancar.
        if open_on_start.as_deref() == Some("editar-notch") {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(600)).await;
                let _ = this.update(cx, |pill, cx| pill.start_resize(cx));
            })
            .detach();
        }
        let emoji_on_start = open_on_start.as_deref() == Some("emoji");
        if let Some(tool) = notch_on_start {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let _ = this.update_in(cx, |pill, window, cx| {
                    pill.open_notch(tool, window, cx);
                    if emoji_on_start {
                        pill.launcher.update(cx, |launcher, cx| launcher.open_emoji(cx));
                    }
                });
            })
            .detach();
        }
        // `PILL_OPEN=capture` o `board`: la mira o la pizarra al arrancar.
        if let Some(tool) = open_on_start.filter(|tool| {
            tool == "capture" || tool == "board" || tool == "flip" || tool == "shelf" || tool == "code"
        }) {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let _ = this.update_in(cx, |pill, window, cx| {
                    if tool == "code" {
                        pill.open_code(cx)
                    } else if tool == "board" {
                        pill.start_board(window, cx)
                    } else if tool == "flip" {
                        pill.start_flip(window, cx)
                    } else if tool == "shelf" {
                        pill.demo_shelf(cx)
                    } else {
                        pill.start_capture(false, window, cx)
                    }
                });
            })
            .detach();
        }

        // Sondeo del cursor global: la ventana deja pasar los clics casi siempre,
        // así que no recibe eventos de mouse mientras el cursor está afuera.
        cx.spawn_in(window, async move |this, cx| {
            let mut every = TICK_ACTIVE;
            loop {
                cx.background_executor().timer(every).await;
                match this.update_in(cx, |pill, window, cx| {
                    pill.tick(window, cx);
                    if theme::take_changed() {
                        cx.refresh_windows();
                    }
                    pill.tick_every()
                }) {
                    Ok(next) => every = next,
                    // En macOS una vuelta puede caer justo cuando AppKit le
                    // avisa algo a GPUI y la app está tomada: se reintenta.
                    // Cortar aquí dejaba la pill sin atajos ni dictado (el
                    // micrófono abierto) hasta reiniciarla.
                    Err(_) if this.upgrade().is_some() => every = TICK_ACTIVE,
                    Err(_) => break,
                }
            }
        })
        .detach();

        pill
    }

    /// Que se vea viva sin dibujar de más: con el cursor quieto un rato, de
    /// vez en cuando mira a un costado y vuelve. Los cuadros los pide solo el
    /// movimiento (los ojos y el parpadeo), no un reloj.
    fn look_around(&mut self, moved: bool, now: Instant, cx: &mut Context<Self>) {
        if moved {
            self.still_since = now;
            self.glance = None;
        } else if self.glance.is_some_and(|(_, until)| now >= until) {
            self.glance = None;
            cx.notify();
        } else if self.glance.is_none()
            && now.duration_since(self.still_since) >= GLANCE_AFTER
            && now >= self.next_glance
        {
            let angle = self.rng.next() * TAU;
            // Más hacia los lados que arriba o abajo.
            let direction = (angle.cos() * 0.7, angle.sin() * 0.35);
            let hold = 0.8 + self.rng.next() * 1.2;
            self.glance = Some((direction, now + Duration::from_secs_f32(hold)));
            self.next_glance = now + Duration::from_secs_f32(5.0 + self.rng.next() * 9.0);
            cx.notify();
        }
        // El parpadeo arranca en el cuadro: sin cuadros, hay que pedirlo.
        if self.blink_started.is_none() && now >= self.next_blink {
            cx.notify();
        }
    }

    /// Hacia dónde miran los ojos: el vistazo al azar o el cursor.
    fn look_target(&self, now: Instant) -> (f32, f32) {
        match (self.glance, self.cursor) {
            (Some((direction, _)), _) => direction,
            (None, Some((x, y))) => {
                let (mx, my) = self.mark_center(now);
                let (dx, dy) = (x - mx, y - my);
                let distance = dx.hypot(dy).max(1.0);
                let reach = (distance / 240.0).min(1.0);
                (dx / distance * reach, dy / distance * reach)
            }
            (None, None) => (0.0, 0.0),
        }
    }

    /// Si el cursor que se movió cambia algo a la vista: cerca de la pill, sí; lejos,
    /// solo si los ojos tienen que girar. Antes cada píxel de mouse en cualquier parte
    /// de la pantalla pedía un cuadro (20-60 por segundo mientras se usa el Mac).
    fn moved_matters(&mut self, now: Instant) -> bool {
        if self.cursor.is_some_and(|c| self.over_pill(c, now, CALM_DISTANCE)) {
            return true;
        }
        let target = self.look_target(now);
        let turned = (target.0 - self.look_drawn.0).abs() > 0.02 || (target.1 - self.look_drawn.1).abs() > 0.02;
        if turned {
            self.look_drawn = target;
        }
        turned
    }

    fn schedule_blink(&mut self, now: Instant) {
        let seconds = 2.6 + self.rng.next() * 6.4;
        self.next_blink = now + Duration::from_secs_f32(seconds);
    }

    // --- Forma de la pill -------------------------------------------------

    fn seat_scale(&self, now: Instant) -> f32 {
        let Some(started) = self.seat_started else {
            return 1.0;
        };
        let t = (now.duration_since(started).as_secs_f32() * 1000.0 / SEAT_MS).clamp(0.0, 1.0);
        let amount = if t < 0.38 {
            ease_smooth_out(t / 0.38)
        } else {
            1.0 - ease_smooth_out((t - 0.38) / 0.62)
        };
        1.0 - SEAT_DEPTH * amount
    }

    /// Lo fijo de la tira sin contar sus fichas (`pages` en 0): para lo que no las usa.
    /// La geometría vive en `strip_geometry.rs`.
    fn strip_form(&self) -> strip_geometry::Strip {
        strip_geometry::Strip {
            large: self.strip_large,
            edge: match self.home {
                Home::Docked { edge, .. } => Some(edge),
                Home::Floating { .. } => None,
            },
            pages: 0,
            face_right: self.face_right,
        }
    }

    /// `strip_form` con las fichas de la página más larga (`strip_pages`).
    fn strip_geo(&self) -> strip_geometry::Strip {
        strip_geometry::Strip { pages: self.strip_pages(), ..self.strip_form() }
    }

    /// El largo del tab con la tira abierta: el del paso que se ve o, mientras
    /// se cambia de paso, camino a él.
    fn strip_open_now(&self, now: Instant) -> f32 {
        let target = self.strip_geo().open_target();
        match &self.page_switch {
            Some(switch) => strip_geometry::switch_length(switch.from_length, target, switch.progress(now)),
            None => target,
        }
    }

    /// Cuántas fichas mide la tira de largo: la de la página más larga, en las
    /// dos: entrar a «Más» (casi siempre con menos herramientas) achicaba el
    /// tab, el cursor quedaba fuera sobre los «…» y la tira se recogía.
    /// Grabando, la principal trae además el control de detener.
    fn strip_pages(&self) -> usize {
        let recording = self.screen_rec.active();
        let pages = if pill_tools::more_open(&self.layout) {
            [Page::Ring, Page::More].map(|page| pill_tools::strip_page(&self.layout, page, recording).len()).into_iter().max().unwrap_or(0)
        } else {
            self.strip_slots().len()
        };
        pages.max(self.strip_slots().len())
    }

    /// Lo que ocupan la marca y las fichas con la tira abierta, sin el largo
    /// mínimo del tab (`strip_open_length`): el bloque que se alinea a un lado
    /// del tab.
    fn strip_block(&self) -> f32 {
        self.strip_geo().block()
    }

    /// El aire entre el borde del tab y la cara, y entre la cara y la primera
    /// ficha: el margen de la tira grande o los 6 px de la compacta.
    fn strip_pad(&self) -> f32 {
        self.strip_form().pad()
    }

    /// ¿Va la tira grande? Con la opción encendida (`pill_strip_large`) y la
    /// pill acoplada arriba o a un costado (en un costado, dos columnas); abajo,
    /// la compacta de siempre.
    fn strip_big(&self) -> bool {
        self.strip_form().big()
    }

    fn strip_vertical(&self) -> bool {
        self.strip_form().vertical()
    }

    /// Lo que mide una ficha a lo largo de la tira (en un costado, su alto).
    fn strip_tile_w(&self) -> f32 {
        self.strip_form().tile_w()
    }

    fn strip_gap(&self) -> f32 {
        self.strip_form().gap()
    }

    /// El grosor de la franja con la tira grande abierta del todo.
    fn strip_band_full(&self) -> f32 {
        self.strip_form().band_full()
    }

    /// Cuántas fichas mide de largo la tira (`Strip::cols`).
    fn strip_cols(&self) -> usize {
        self.strip_geo().cols()
    }

    /// Dónde cae la ficha `index` de `count` (`Strip::cell`).
    fn strip_cell(&self, index: usize, count: usize) -> (f32, f32, usize) {
        self.strip_geo().cell(index, count)
    }

    /// Dónde cae la ficha a lo ancho de la franja (`Strip::cross`).
    fn strip_cross(&self, index: usize, count: usize) -> (f32, f32) {
        self.strip_geo().cross(index, count)
    }

    /// Cuánto crece la franja con la tira grande abierta (`Strip::extra`). Con un
    /// panel abriéndose desde la tira se queda en lo que tenía: el contorno solo
    /// crece (regla 6).
    fn strip_extra(&self, now: Instant) -> f32 {
        self.strip_form().extra(self.strip.value(now), self.panel_open, self.notch_from_extra)
    }

    /// Cuánto de la franja grande se ve (0..1) con la franja de `thick` de grosor.
    fn strip_k(&self, thick: f32) -> f32 {
        self.strip_form().k(thick)
    }

    /// Lo alto de la ficha de la fila `row`, abierta del todo.
    fn strip_row_top(row: usize) -> f32 {
        strip_geometry::Strip::row_top(row)
    }

    /// La ficha `index` de `count` de la tira grande (`Strip::tile`).
    fn strip_tile(&self, index: usize, count: usize, thick: f32, u: f32, open: f32) -> StripTile {
        self.strip_geo().tile(&self.work, index, count, thick, u, open)
    }

    /// El centro del ícono de la ficha `slot` de la tira que se ve; sin la
    /// tira grande, `compact` (el de siempre: a `along`, a esa profundidad).
    fn strip_icon_point(&self, slot: usize, now: Instant, compact: (f32, f32)) -> (f32, f32) {
        let PillShape::Tab { thick, .. } = self.shape(now) else {
            return compact;
        };
        if !self.strip_big() {
            return compact;
        }
        let count = self.strip_slots().len();
        let u = self.strip_tool_along(slot, now);
        self.strip_tile(slot, count, thick, u, self.strip.value(now)).icon
    }

    /// De qué lado descansa la cara: a la derecha si en el orden elegido del
    /// notch cerrado queda a la derecha de la cámara (fundida) o del centro
    /// del tab, y solo arriba (en un costado y flotando, a la de siempre).
    /// Centrada cuenta como izquierda.
    fn rest_face_right(&self, now: Instant) -> bool {
        let Home::Docked { edge: Edge::Top, along } = self.home else {
            return false;
        };
        let Some(face) = self.rest_places(now).and_then(|places| places.center_of(tab_size::RestItem::Face)) else {
            return false;
        };
        let middle = match self.fused() {
            Some(notch) => notch.x + notch.w / 2.0,
            None => self.place_along(Edge::Top, &self.work, along, self.rest_length(now)),
        };
        face > middle + 2.0
    }

    /// Fija el lado de la cara, una vez por cuadro. Solo se vuelve a decidir
    /// con todo cerrado: con la tira o un panel abiertos, lo que cambie en el
    /// reposo (empieza una canción) no la cambia de lado a mitad del viaje.
    /// También se lo cuenta a los paneles, que dejan su hueco de ese lado.
    fn sync_face_side(&mut self, now: Instant) {
        if !matches!(self.home, Home::Docked { edge: Edge::Top, .. }) || self.flight.is_some() {
            self.face_right = false;
        } else if self.rest_calm(now) >= 0.999 {
            self.face_right = self.rest_face_right(now);
        }
        clipboard::set_mark_right(self.face_right);
        wheel_m3::set_large(self.strip_large);
    }

    /// A lo largo, dónde queda la marca con la tira abierta del todo, en un
    /// tab de `length` que empieza en `start` (`Strip::mark_slot`).
    fn strip_mark_slot(&self, start: f32, length: f32) -> f32 {
        self.strip_form().mark_slot(start, length)
    }

    fn tab_length(&self, now: Instant) -> f32 {
        let (rest, _) = self.rest_dims(now);
        let open = self.strip_open_now(now);
        strip_geometry::tab_length(rest, open, self.strip.value(now), self.rest_length(now))
    }

    /// El largo del tab cerrado: el elegido, o lo que pida lo que muestra.
    fn rest_length(&self, now: Instant) -> f32 {
        let (rest, _) = self.rest_dims(now);
        // Fundida, lo pone la cámara con sus alas (lo de la música ya está
        // en ellas).
        if let Some(notch) = self.fused() {
            return self.fused_length(&notch, now);
        }
        let live = lerp(rest, LIVE_LENGTH * self.rest_w.value(now), self.live.value(now));
        live.max(self.fit.value(now)).max(rest * 0.96)
    }

    /// El largo y el grosor del tab en reposo: el de siempre o, sin molestar,
    /// el de los ojos; los dos con la escala elegida. Fundida con el notch de
    /// la cámara, el de siempre: ahí manda el notch.
    fn rest_dims(&self, now: Instant) -> (f32, f32) {
        if self.fused().is_some() {
            return (TAB_LENGTH, TAB_THICK);
        }
        let quiet = self.quiet.value(now).clamp(0.0, 1.0);
        // El ancho y el alto elegidos son del notch normal: sin molestar
        // queda en sus ojos, siempre del mismo tamaño.
        (
            lerp(TAB_LENGTH * self.rest_w.value(now), tab_size::QUIET_LENGTH, quiet),
            lerp(TAB_THICK * self.rest_h.value(now), tab_size::QUIET_THICK, quiet),
        )
    }

    /// Cuánto está el tab en reposo (1) o abierto (0): la tira, el notch y lo
    /// que cuelga de él lo devuelven a su tamaño de siempre.
    fn rest_calm(&self, now: Instant) -> f32 {
        [
            self.strip.value(now),
            self.peek.value(now),
            self.tray_stretch(now).0,
            self.hang_amount(now),
            self.dict_amount(now),
            self.usage_amount(now),
            self.tool_peek_amount(now),
            self.notch_morph(),
        ]
        .into_iter()
        .fold(1.0, |calm, open| calm * (1.0 - open.clamp(0.0, 1.0)))
    }

    /// El grosor de la franja: el elegido en reposo, el de siempre abierta.
    fn rest_band(&self, now: Instant) -> f32 {
        lerp(TAB_THICK, self.rest_dims(now).1, self.rest_calm(now))
    }

    /// Hasta dónde llega la franja desde el borde, para el cursor: con el
    /// tab agrandado, más que la de siempre.
    /// `PILL_PEEK=reposo` o el número de una herramienta (`pill_tools::CATALOG`):
    /// como si el cursor estuviera quieto ahí en la tira, para revisar los
    /// vistazos con una captura sin mover el mouse. `reposo` es sobre «Más» o
    /// «Personalizar».
    fn demo_cursor(&self, now: Instant) -> Option<(f32, f32)> {
        static WANTED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let wanted = WANTED.get_or_init(|| std::env::var("PILL_PEEK").ok()).as_deref()?;
        if self.strip.target() != 1.0 {
            return Some(self.mark_center(now));
        }
        let slots = self.strip_slots();
        let tool = wanted.parse::<usize>().ok();
        let index = slots.iter().position(|slot| match tool {
            Some(_) => slot.tool() == tool,
            None => slot.tool().is_none(),
        })?;
        let PillShape::Tab { edge, thick, .. } = self.shape(now) else {
            return None;
        };
        let along = self.strip_tool_along(index, now);
        Some(if self.strip_big() {
            self.strip_tile(index, slots.len(), thick, along, self.strip.value(now)).icon
        } else {
            edge.point(&self.work, along, TAB_THICK / 2.0)
        })
    }

    /// Sobre la franja de la tira abierta, no en lo que cuelga de ella.
    pub(crate) fn over_strip_band(&self, p: (f32, f32), now: Instant) -> bool {
        self.strip.target() == 1.0
            && self.over_pill(p, now, 0.0)
            && matches!(self.shape(now), PillShape::Tab { edge, .. } if edge.depth_of(&self.work, p) <= self.band_reach(now))
    }

    fn band_reach(&self, now: Instant) -> f32 {
        self.rest_band(now).max(TAB_THICK + self.strip_extra(now))
    }

    /// El tamaño de la cara y cuánto de ella son solo los ojos (sin molestar
    /// y en reposo).
    fn mark_look(&self, now: Instant) -> (f32, f32) {
        let calm = self.rest_calm(now);
        let quiet = self.quiet.value(now).clamp(0.0, 1.0);
        // Fundida con el notch de la cámara, el tamaño elegido no cuenta,
        // pero sin molestar igual quedan solo los ojos.
        if self.fused().is_some() {
            let eyes = quiet * calm;
            return (lerp(MARK_SIZE, tab_size::QUIET_FACE, eyes), eyes);
        }
        let rest = lerp(MARK_SIZE * self.rest_h.value(now), tab_size::QUIET_FACE, quiet);
        (lerp(MARK_SIZE, rest, calm), quiet * calm)
    }

    /// El reloj a la izquierda del tab: el de grabar o, si no, el del Pomodoro.
    fn left_clock(&self) -> Option<&String> {
        self.rec_clock.as_ref().or(self.pomo_clock.as_ref()).or(self.kvm_tab.as_ref().map(|(text, _)| text))
    }

    /// Lo que va en el tab en reposo: a la izquierda el reloj de la grabación
    /// o la carátula; junto a la cara, los contadores de la bandeja; a la
    /// derecha la onda y el punto de privacidad. La cara va al centro, así que
    /// el tab mide el doble del lado más largo.
    fn fit_length(&self) -> f32 {
        if self.ordered_rest() {
            return self.rest_content_target();
        }
        // Sin molestar, el tab no se alarga por lo que muestra en reposo,
        // salvo por un reloj (grabando, el Pomodoro): eso no se esconde.
        if self.tab_size.quiet && self.left_clock().is_none() {
            return 0.0;
        }
        let (left_chip, right_chip) = tray::chip_reach(self.tray.chips);
        let left_slot = match self.left_clock() {
            // El punto (8) con su aire y el reloj en LABEL_MEDIUM tabular:
            // lo mismo que la ficha en `rest_items`, con su presencia.
            Some(text) => Some((22.0 + text.chars().count() as f32 * 7.0) * self.clock.target()),
            None => (self.live.target() == 1.0).then_some(LIVE_ART),
        };
        let privacy = !self.privacy.uses().is_empty();
        let right_slot = match (self.bars_shown(), privacy) {
            (true, true) => Some(BARS_W + 12.0),
            (true, false) => Some(BARS_W),
            (false, true) => Some(8.0),
            (false, false) => None,
        };
        let side = |chip: f32, slot: Option<f32>| {
            (MARK_SIZE / 2.0).max(chip) + slot.map_or(0.0, |w| 8.0 + w + SLOT_PAD)
        };
        2.0 * side(left_chip, left_slot).max(side(right_chip, right_slot))
    }

    /// La onda: solo con música sonando, y no grabando ni dictando (cada uno
    /// trae lo suyo; dos ondas confunden).
    fn bars_shown(&self) -> bool {
        self.music_playing
            && self.rec_clock.is_none()
            && !self.dictation_shown()
            && !self.tab_size.quiet
            && self.rest_shows(tab_size::RestItem::Wave)
    }

    /// El notch se está cerrando, o lo lleva el scroll a medio abrir: lo que
    /// tenía el tab en reposo sigue (o vuelve) en su lugar. Con el scroll da
    /// igual desde dónde partió: recogido a medio abrir, o detenido justo en
    /// el borde, el tab vacío se veía hasta que el gesto se acomodaba.
    pub(crate) fn settling_to_rest(&self) -> bool {
        self.panel_visible()
            && self.panel_time < NOTCH_OPEN_MS * 0.9
            && (!self.panel_open || self.scroll_scrub)
    }

    /// Cuánto se ve la actividad en vivo (la tira abierta la tapa).
    fn live_shown(&self, now: Instant) -> f32 {
        let strip = self.strip.value(now).clamp(0.0, 1.0);
        (self.live.value(now) * (1.0 - strip)).clamp(0.0, 1.0)
    }

    /// Centro de la carátula en el tab.
    /// Centro de la carátula: al principio del tab (a la izquierda, o arriba
    /// en los bordes laterales), o como insignia abajo a la derecha de la gota.
    fn art_center(&self, now: Instant) -> Option<(f32, f32)> {
        let mark = self.mark_center(now);
        // En el orden elegido del notch cerrado, donde le toca.
        if let Some(at) = self.rest_places(now).and_then(|places| places.at(tab_size::RestItem::Music)) {
            return Some(at);
        }
        Some(match self.shape(now) {
            PillShape::Tab { edge, rect, .. } if edge.is_vertical() => {
                (mark.0, rect.y + 9.0 + LIVE_ART / 2.0)
            }
            PillShape::Tab { rect, .. } => {
                let x = rect.x + 9.0 + LIVE_ART / 2.0;
                // Fundida y en reposo, en el ala derecha tras la marca.
                let x = match self.fused() {
                    Some(_) => lerp(x, self.fused_slot_x(mark.0) + LIVE_ART / 2.0, self.fused_rest(now)),
                    None => x,
                };
                (x, mark.1)
            }
            PillShape::Disc { center } => (center.0 + DISC_R * 0.68, center.1 + DISC_R * 0.68),
        })
    }

    /// El aviso de Computadores a la izquierda del tab (donde va el reloj de
    /// grabar), si es lo que se ve ahí.
    fn over_kvm_note(&self, p: (f32, f32), now: Instant) -> bool {
        if self.kvm_tab.is_none()
            || self.rec_clock.is_some()
            || self.pomo_clock.is_some()
            || self.strip.value(now) >= 0.5
            || self.panel_visible()
            || !self.over_pill(p, now, 0.0)
            || self.over_mark(p, now)
        {
            return false;
        }
        if let Some(places) = self.rest_places(now) {
            return places.over(tab_size::RestItem::Clock, p, 6.0);
        }
        match self.shape(now) {
            PillShape::Tab { edge, .. } if !edge.is_vertical() => p.0 < self.mark_center(now).0,
            _ => self.art_center(now).is_some_and(|center| distance(p, center) <= 12.0),
        }
    }

    /// La carátula o la onda: todo el tab menos la marca; en la gota, la
    /// insignia de la carátula.
    fn over_art(&self, p: (f32, f32), now: Instant) -> bool {
        if self.live_shown(now) <= 0.5 || self.left_clock().is_some() {
            return false;
        }
        match self.shape(now) {
            PillShape::Disc { .. } => self
                .art_center(now)
                .is_some_and(|c| distance(p, c) <= LIVE_BADGE / 2.0 + 4.0),
            PillShape::Tab { .. } => {
                self.over_pill(p, now, 0.0) && !self.over_mark(p, now) && self.tray_chip_at(p, now).is_none()
            }
        }
    }

    /// El panel de cada herramienta del notch.
    fn tool_view(&self, tool: NotchTool, cx: &mut Context<Self>) -> gpui::AnyElement {
        match tool {
            NotchTool::Pomodoro => self.pomodoro_panel(cx),
            NotchTool::Drop => self.drop_panel.clone().into_any_element(),
            NotchTool::Inicio => self.home_panel.clone().into_any_element(),
            NotchTool::Clipboard => self.panel.clone().into_any_element(),
            NotchTool::Textos => self.snippets.clone().into_any_element(),
            NotchTool::Apps => self.launcher.clone().into_any_element(),
            NotchTool::Agentes | NotchTool::Celular => self.agents.clone().into_any_element(),
            NotchTool::Sistema => self.system.clone().into_any_element(),
            NotchTool::Media => self.media_panel.clone().into_any_element(),
            NotchTool::Personalizar => self.customize.clone().into_any_element(),
            NotchTool::Reuniones => self.meetings_notch.clone().into_any_element(),
        }
    }

    /// Las herramientas que comparten panel dan lo mismo.
    fn tool_entity(tool: NotchTool) -> NotchTool {
        if tool == NotchTool::Celular { NotchTool::Agentes } else { tool }
    }

    /// Cuánto se estiró el notch hacia el tamaño de la herramienta (0..1, con
    /// el leve sobrepaso de `--ease-island` al abrirse).
    fn notch_morph(&self) -> f32 {
        if !self.at_notch() || !self.panel_visible() || self.centered_launcher() {
            return 0.0;
        }
        self.notch_grow()
    }

    /// Cuánto se estiró el notch: en M3 Expressive, su resorte (con un leve
    /// sobrepaso al abrirse; cerrándose no baja de cero); si no, la curva de
    /// siempre sobre `panel_time`.
    fn notch_grow(&self) -> f32 {
        if self.notch_springs() {
            return self.notch_open.value(self.last_frame).max(0.0);
        }
        self.notch_grow_by_time()
    }

    /// Los resortes mandan en el notch: M3 Expressive, salvo cuando lo lleva
    /// el scroll (ahí el gesto manda y sigue la curva de siempre).
    fn notch_springs(&self) -> bool {
        self.motion_expressive && !self.panel_scrolled
    }

    /// M3 Expressive: el notch y su contenido con resortes. El contenedor va
    /// con `SpatialSlow`, igual de ida y de vuelta; el contenido entra recién
    /// cuando el contenedor pasa `NOTCH_CONTENT_AT` y al cerrar se va primero
    /// (`EffectsFast`). `panel_time` sale de ellos para lo que todavía
    /// pregunta por él (`panel_visible`, `settling_to_rest`, el scroll).
    /// Devuelve si se mueven.
    fn advance_notch_springs(&mut self, now: Instant) -> bool {
        let open = self.panel_open;
        self.notch_open.set(if open { 1.0 } else { 0.0 }, now);
        let grow = self.notch_open.value(now);
        if !open {
            self.notch_content.set(0.0, now);
        } else if grow >= NOTCH_CONTENT_AT || self.notch_content.value(now) > 0.01 {
            // Reabierto a medio cerrar: lo que ya se veía no vuelve a cero.
            self.notch_content.set(1.0, now);
        }
        let moving = self.notch_open.is_running(now) || self.notch_content.is_running(now);
        self.panel_time = if open || moving {
            (grow.clamp(0.0, 1.0) * NOTCH_OPEN_MS).max(0.01)
        } else {
            0.0
        };
        moving
    }

    /// Cambia el motor de las animaciones con el estilo: cada una sigue desde
    /// el valor que se veía hacia el mismo destino. Los resortes del notch ya
    /// van al día (`advance` los alinea mientras manda el tiempo).
    fn restyle_motion(&mut self, expressive: bool, now: Instant) {
        self.motion_expressive = expressive;
        for track in [
            &mut self.strip,
            &mut self.hang,
            &mut self.dict,
            &mut self.usage_peek,
            &mut self.block_along,
            &mut self.notch_h,
            &mut self.pair_open,
            &mut self.peek,
            &mut self.peek_rows,
            &mut self.live,
            &mut self.fit,
            &mut self.clock,
        ] {
            track.restyle(expressive, now);
        }
        for track in self.strip_hover.iter_mut() {
            track.restyle(expressive, now);
        }
        self.face_hover.restyle(expressive, now);
        self.tool_peek.restyle_motion(expressive, now);
        self.tray.restyle_motion(expressive, now);
    }

    /// La curva del estirón según `panel_time`: con sobrepaso al abrirse
    /// (también siguiendo al scroll). Cerrándose solo, desde donde estaba y
    /// frenando al llegar: la de abrir al revés primero hinchaba el panel y
    /// después lo recogía de golpe.
    fn notch_grow_by_time(&self) -> f32 {
        let t = segment(self.panel_time, 0.0, NOTCH_MORPH_MS);
        if self.panel_scrolled {
            return ease_island(t);
        }
        match self.close_from {
            Some((from, at)) if !self.panel_open => {
                from * (1.0 - ease_smooth_out(1.0 - (self.panel_time / at).clamp(0.0, 1.0)))
            }
            _ => ease_island(t),
        }
    }

    /// La pill está acoplada donde el notch se abre en su lugar: arriba
    /// siempre; en otro borde, si el panel cabe ahí (`geometry::notch_fits`).
    fn at_notch(&self) -> bool {
        self.flight.is_none()
            && match self.home {
                Home::Docked { edge, .. } => {
                    geometry::notch_fits(edge, &self.work, SIDE_PANEL_W, NOTCH_MIN_SIDE_H)
                }
                Home::Floating { .. } => false,
            }
    }

    /// Acoplada a cualquier borde y quieta: ahí salen la tira, los vistazos,
    /// la letra y el dictado (en la gota no hay franja de donde colgarlos).
    pub(crate) fn docked_still(&self) -> bool {
        self.flight.is_none() && matches!(self.home, Home::Docked { .. })
    }

    /// Acoplada a un costado: lo que cuelga del tab va en un bloque angosto
    /// al lado de la columna, con su contenido en columna (`SIDE_W`).
    pub(crate) fn side_drawers(&self) -> bool {
        matches!(self.home, Home::Docked { edge, .. } if edge.is_vertical())
    }

    /// El ancho del panel en `edge`: arriba el de siempre, en un costado
    /// angosto.
    fn panel_w(edge: Edge) -> f32 {
        if edge.is_vertical() {
            SIDE_PANEL_W
        } else {
            PANEL_W
        }
    }

    /// Dónde puede estirarse el notch en `edge`: el área de trabajo; en un
    /// costado, sin los márgenes de arriba y abajo (el panel alto no toca las
    /// esquinas).
    fn notch_area(&self, edge: Edge) -> Rect {
        if edge.is_vertical() {
            let m = SIDE_PANEL_MARGIN;
            Rect::new(self.work.x, self.work.y + m, self.work.w, self.work.h - m * 2.0)
        } else {
            self.work
        }
    }

    /// El alto máximo del panel: arriba el de cada herramienta; en un
    /// costado, casi todo el alto del área de trabajo.
    pub(crate) fn panel_max_height(&self) -> Option<f32> {
        self.side_drawers().then(|| self.work.h - SIDE_PANEL_MARGIN * 2.0)
    }

    /// A qué altura sale el bloque de un costado: junto a la herramienta del
    /// vistazo abierto (con la tira abierta), o junto a la marca.
    fn block_anchor(&self, now: Instant) -> Option<f32> {
        if !self.side_drawers() {
            return None;
        }
        let tool = if let Some(tool) = self.tool_peek_anchor().or(self.tool_peek_owner()) {
            Some(tool)
        } else if self.peek.target() == 1.0 {
            Some(CLIPBOARD_TOOL)
        } else if self.usage_peek.target() == 1.0 || self.tray.is_open() {
            Some(AGENTES_TOOL)
        } else {
            None
        };
        // `tool` es su lugar en el catálogo; en la tira va donde la puso el
        // editor, o en otro paso (entonces el bloque sale junto a la marca).
        let index = tool.and_then(|tool| {
            self.strip_slots()
                .iter()
                .position(|&slot| slot == StripId::Tool(tool))
        });
        match index {
            Some(index) if self.strip.target() == 1.0 => Some(self.strip_tool_along(index, now)),
            _ => self.mark_along(now),
        }
    }

    /// Lleva el bloque de un costado a la altura que toca. Recién abierto
    /// aparece ahí mismo; abierto, se desliza (mismo tiempo y curva que el
    /// alto de los vistazos). Mientras se recoge se queda donde estaba.
    fn update_block(&mut self, now: Instant) {
        let opening = self.peek.target() == 1.0
            || self.tool_peek_owner().is_some()
            || self.usage_peek.target() == 1.0
            || self.tray.is_open()
            || self.hang.target() == 1.0
            || self.dict.target() == 1.0;
        let Some(anchor) = self.block_anchor(now).filter(|_| opening) else {
            return;
        };
        if self.drawers_stack(now) < 1.0 {
            self.block_along.snap(anchor);
        } else if (self.block_along.target() - anchor).abs() > 0.5 {
            self.block_along.set(anchor, now);
        }
    }

    /// Adónde vuela la gota cuando el notch no se puede abrir donde está:
    /// arriba, al centro del área de trabajo.
    fn notch_home(&self) -> Home {
        default_home(&self.work_full, self.notch.as_ref())
    }

    /// El área de trabajo para `home`: fundida con el notch, desde debajo de
    /// él; si no, la del monitor desde la orilla.
    fn work_for(&self, home: Home) -> Rect {
        match home {
            _ if self.menu_mode => self.work_full,
            Home::Docked { edge, along } => geometry::fused_notch(edge, along, self.notch.as_ref())
                .map_or(self.work_full, |notch| geometry::below_notch(&self.work_full, &notch)),
            Home::Floating { .. } => self.work_full,
        }
    }

    /// Pone `work` al día con el lugar de la pill. Va en cada sondeo y cuadro,
    /// y apenas cambia `home` o termina un vuelo.
    fn sync_work(&mut self) {
        self.work = match self.flight {
            Some(_) => self.work_full,
            None => self.work_for(self.home),
        };
    }

    /// Dónde queda a lo largo un tab de `length` acoplado en `along`: dentro
    /// de `area` y, arriba sin fundir, sin pisar el tramo del notch.
    fn place_along(&self, edge: Edge, area: &Rect, along: f32, length: f32) -> f32 {
        strip_geometry::place_along(edge, area, along, length, self.fused().is_some(), self.notch.as_ref())
    }

    /// El notch de la cámara, si la pill está fundida con él: acoplada
    /// arriba, quieta y centrada en él (`geometry::fused_notch`). Entonces es
    /// su extensión negra: sube hasta la orilla de la pantalla y en reposo
    /// pone la marca y los indicadores en las alas.
    fn fused(&self) -> Option<Rect> {
        if self.flight.is_some() || self.menu_mode {
            return None;
        }
        match self.home {
            Home::Docked { edge, along } => geometry::fused_notch(edge, along, self.notch.as_ref()),
            Home::Floating { .. } => None,
        }
    }

    /// Cuánto está en reposo la pill fundida (0..1): 1 sin nada abierto, con
    /// la marca en el ala junto a la cámara; 0 con la tira, un vistazo o el
    /// panel, que van bajo el notch con la marca en su franja.
    fn fused_rest(&self, now: Instant) -> f32 {
        let open = [
            self.strip.value(now),
            self.notch_morph(),
            self.peek.value(now),
            self.tray_stretch(now).0,
            self.hang_amount(now),
            self.dict_amount(now),
            self.usage_amount(now),
            self.tool_peek_amount(now),
        ]
        .into_iter()
        .map(|amount| amount.clamp(0.0, 1.0))
        .fold(0.0, f32::max);
        1.0 - open
    }

    /// El alto de la franja de la pill fundida en reposo, desde la orilla de
    /// arriba: el del notch. Más alta colgaba bajo él y tapaba el borde de
    /// las ventanas.
    fn fused_band(notch: &Rect) -> f32 {
        notch.h
    }

    /// El largo del tab fundido en reposo: la cámara y un ala a cada lado con
    /// lo que muestra, repartido en las dos (`fit`, `tab_size::split_wings`),
    /// o las alas del ancho elegido si son más. Antes iba todo en el ala
    /// derecha y la izquierda sobresalía lo mismo, vacía: el tab medía casi
    /// el triple del notch.
    fn fused_length(&self, notch: &Rect, now: Instant) -> f32 {
        let wing = ((self.fit.value(now) - notch.w) / 2.0).max(TAB_LENGTH * self.rest_w.value(now) / 2.0);
        // Sin molestar, apenas los ojos a cada lado; escondidos, el notch solo.
        let eyes = notch.w + 2.0 * tab_size::QUIET_WING * self.quiet_eyes.value(now).clamp(0.0, 1.0);
        lerp(geometry::fused_length(notch, wing), eyes, self.quiet_bare(now))
    }

    /// Donde empieza lo que va después de la marca y los contadores en el
    /// ala derecha (la carátula o el reloj), con la marca en `mark_x`.
    fn fused_slot_x(&self, mark_x: f32) -> f32 {
        mark_x + (MARK_SIZE / 2.0).max(self.fused_chips_reach()) + 8.0
    }

    /// Lo que ocupan los contadores en el ala: sin molestar no se ven.
    fn fused_chips_reach(&self) -> f32 {
        if self.tab_size.quiet {
            0.0
        } else {
            tray::fused_reach(self.tray.chips)
        }
    }

    /// Largo y grosor del notch estirado en `edge` (la franja es parte del
    /// panel): el panel va de pie, así que a un costado se mide al revés.
    fn notch_size(&self, edge: Edge, now: Instant) -> (f32, f32) {
        edge.extent(self.notch_w(edge, now), self.notch_h.value(now))
    }

    /// El ancho del notch abierto: el de un panel o, lado a lado, el de dos.
    fn notch_w(&self, edge: Edge, now: Instant) -> f32 {
        // En un costado no se ensancha: van una sobre otra.
        if edge.is_vertical() {
            return Self::panel_w(edge);
        }
        let pair = self.pair_amount(now);
        Self::panel_w(edge) * (1.0 + pair) + PAIR_GAP * pair
    }

    /// Lado a lado en un costado: una sobre otra, la fijada arriba (el panel
    /// ya es alto y angosto; ensancharlo tapaba media pantalla).
    fn stacked(&self) -> bool {
        self.pair.is_some() && matches!(self.home, Home::Docked { edge, .. } if edge.is_vertical())
    }

    /// Lo más que puede medir cada una de las dos apiladas.
    fn stacked_max(&self) -> Option<f32> {
        self.panel_max_height().map(|max| (max - PAIR_GAP) / 2.0)
    }

    /// Cuánto se abrió el lado a lado (0 sin pareja).
    fn pair_amount(&self, now: Instant) -> f32 {
        if self.pair.is_none() {
            return 0.0;
        }
        self.pair_open.value(now).clamp(0.0, 1.05)
    }

    fn shape(&self, now: Instant) -> PillShape {
        if let Some(flight) = &self.flight {
            return PillShape::Disc {
                center: flight.center(now),
            };
        }
        match self.home {
            Home::Docked { edge, along } => {
                let morph = self.notch_morph();
                let (full_length, full_thick) = self.notch_size(edge, now);
                let base = self.tab_length(now);
                // El vistazo del portapapeles, al ancho de un panel como los
                // demás (o al de la tira abierta, si es más ancha).
                let peek = self.peek.value(now);
                // El vistazo de la bandeja ensancha el tab y baja unas filas.
                let (tray, tray_h) = self.tray_stretch(now);
                // La letra cuelga del tab igual: más ancho y una franja abajo.
                let hang = self.hang_amount(now);
                // El dictado también: su franja con la onda del micrófono.
                let dict = self.dict_amount(now);
                // Y el vistazo de uso de los agentes, al ancho de un panel.
                let usage = self.usage_amount(now);
                // Y el vistazo de una herramienta, al ancho de la tira.
                let tool = self.tool_peek_amount(now);
                let (length, thick, block) = if edge.is_vertical() {
                    // En un costado lo que cuelga no ensancha la columna: sale
                    // en un bloque angosto al lado, a la altura de la
                    // herramienta bajo el cursor, que mide solo lo que ocupa
                    // su contenido (puesto en columna). Crece desde la
                    // columna a medida que bajan las franjas.
                    let open = [peek, tray, hang, dict, usage, tool]
                        .into_iter()
                        .fold(0.0, |open: f32, a| open + (1.0 - open) * a.max(0.0));
                    let (w, h) = (SIDE_W * open, self.drawers_stack(now));
                    let band = self.rest_band(now) * self.seat_scale(now) + self.strip_extra(now);
                    let block = (w > 1.0 && h > 1.0 && morph <= 0.0).then(|| {
                        geometry::side_block(edge, &self.work, band, self.block_along.value(now), w, h)
                    });
                    (base, band, block)
                } else {
                    let widen = |w: f32| {
                        let w = w + (PANEL_W.max(w) - w) * peek;
                        let w = Self::hang_length(self.tray_length(w, tray), hang);
                        let w = Self::dict_length(w, dict);
                        let w = Self::usage_length(w, usage);
                        Self::tool_peek_length(w, tool, self.tool_peek_width())
                    };
                    let usage_h = if usage > 0.0 { self.usage_height() * usage } else { 0.0 };
                    let tool_h = if tool > 0.0 { self.tool_peek_height(now) * tool } else { 0.0 };
                    let stack = self.peek_height(now) * peek
                        + tray_h * tray
                        + hang::HANG_H * hang
                        + dictation::DICT_H * dict
                        + usage_h
                        + tool_h;
                    // El aplastón de acoplado achica la franja; con el vistazo
                    // abierto vuelve a su grosor.
                    // Fundida con el notch, en reposo la franja va a su lado
                    // (las alas): bajo él queda solo lo que el tab es más alto
                    // que el notch. Con algo abierto, la franja entera baja.
                    let fused = self.fused().map(|notch| {
                        ((Self::fused_band(&notch) - notch.h).max(0.0) * self.seat_scale(now), self.fused_rest(now))
                    });
                    // La tira grande abierta: la franja de dos filas (`strip_extra`).
                    let band = strip_geometry::horizontal_band(self.rest_band(now) * self.seat_scale(now), peek, fused, self.strip_extra(now));
                    (widen(base), band + stack, None)
                };
                // M3 Expressive, abierto desde una ficha: el panel nace de ella.
                if let Some(shape) = self.container_shape(edge, along, length, thick, morph, now) {
                    return shape;
                }
                let length = lerp(length, full_length, morph);
                let thick = lerp(thick, full_thick, morph);
                // Al abrirse la tira crece hacia los dos lados; si no cabe, se
                // corre para no salirse del borde (estirándose hacia el panel,
                // también de los márgenes de un costado).
                let area = if morph > 0.0 { self.notch_area(edge) } else { self.work };
                // Fundida, centrada en la cámara: crece pareja hacia los dos
                // lados, en reposo y abierta (`place_along`).
                let along = self.place_along(edge, &area, along, length);
                PillShape::Tab {
                    edge,
                    rect: edge.tab_rect(&self.work, along, length, thick),
                    along,
                    thick,
                    block,
                }
            }
            Home::Floating { center } => PillShape::Disc { center },
        }
    }

    /// M3 Expressive, container transform: abierto desde una ficha de la tira
    /// (`notch_origin`), el panel no se estira desde la tira entera sino que
    /// nace de la ficha. Sigue siendo una sola forma con un solo dueño del
    /// contorno (`geometry::top_outline`, en `frame`):
    ///
    /// - La franja (la columna) va del largo de la tira al del panel. Mientras
    ///   abre no baja del largo que tenía la tira al tocarla: el contorno solo
    ///   crece (regla 6), aunque la tira se recoja por dentro.
    /// - El contenedor (el bloque) cuelga de la franja: va de la caja de la
    ///   ficha (su ancho, sin alto, con el radio que le permite su tamaño) a la
    ///   del panel, siempre dentro del largo de la franja.
    /// - Con `morph` en 1 los dos son el panel y desde ahí manda la forma de
    ///   siempre (sin salto: en ese punto coinciden). Al cerrar es lo mismo al
    ///   revés y el contenedor se encoge hacia la ficha (o hacia donde quede
    ///   dentro del tab, si la tira ya se recogió).
    ///
    /// El progreso es `morph` (el resorte del notch), así que interrumpir o
    /// reabrir a medias sigue desde la forma que se veía. Solo arriba, de a un
    /// panel y sin el scroll (que lleva su propia transformación).
    fn container_shape(&self, edge: Edge, home: f32, length: f32, thick: f32, morph: f32, now: Instant) -> Option<PillShape> {
        let origin = self.notch_origin?;
        if edge != Edge::Top || !self.notch_springs() || self.pair.is_some() || morph <= 0.0 || morph >= 0.999 {
            return None;
        }
        let area = self.notch_area(edge);
        let (full_length, full_thick) = self.notch_size(edge, now);
        let panel = self.place_along(edge, &area, home, full_length);
        let (p0, p1) = (panel - full_length / 2.0, panel + full_length / 2.0);
        let base = self.place_along(edge, &area, home, length);
        let mut c0 = lerp(base - length / 2.0, p0, morph);
        let mut c1 = lerp(base + length / 2.0, p1, morph);
        if self.panel_open {
            c0 = c0.min(lerp(origin.strip.0, p0, morph));
            c1 = c1.max(lerp(origin.strip.1, p1, morph));
        }
        let half = origin.half;
        let tile = origin.tile.clamp(c0 + half, (c1 - half).max(c0 + half));
        let k0 = lerp(tile - half, p0, morph).max(c0);
        let k1 = lerp(tile + half, p1, morph).min(c1);
        let along = (c0 + c1) / 2.0;
        let column = edge.tab_rect(&self.work, along, c1 - c0, thick);
        let depth = ((full_thick - thick) * morph).max(0.0);
        Some(PillShape::Tab {
            edge,
            rect: column,
            along,
            thick,
            block: Some(Rect::new(k0, column.bottom(), (k1 - k0).max(0.0), depth)),
        })
    }

    /// M3 Expressive: la ficha de la tira bajo el cursor, si desde ella se
    /// abre el notch (arriba, con la tira abierta).
    fn tile_origin(&self, now: Instant) -> Option<NotchOrigin> {
        if !self.motion_expressive || self.panel_visible() {
            return None;
        }
        let PillShape::Tab { edge: Edge::Top, rect, .. } = self.shape(now) else {
            return None;
        };
        let (index, _) = self.cursor.and_then(|c| self.strip_slot_at(c, now))?;
        let half = self.strip_cell(index, self.strip_slots().len()).1 / 2.0;
        Some(NotchOrigin {
            tile: self.strip_tool_along(index, now),
            half,
            strip: (rect.x, rect.right()),
        })
    }

    /// Posición de la marca a lo largo del tab (o el centro de la gota).
    fn mark_along(&self, now: Instant) -> Option<f32> {
        match self.shape(now) {
            PillShape::Tab { edge, .. } => Some(edge.along_of(self.mark_center(now))),
            PillShape::Disc { .. } => None,
        }
    }

    fn mark_center(&self, now: Instant) -> (f32, f32) {
        if let Some(center) = self.menu_mark(now) {
            return center;
        }
        match self.shape(now) {
            PillShape::Tab {
                edge,
                rect,
                along,
                thick,
                ..
            } => {
                // En reposo, al medio del tab; con la tira abierta, al
                // principio. Siempre en la franja junto al borde.
                let open = self.strip.value(now).clamp(0.0, 1.0);
                // El principio de la tira sola, sin lo que la ensancha
                // (vistazos, bandeja, uso): el tab crece hacia los dos lados y
                // las fichas se quedan donde están. Si se corrieran, la de
                // debajo del cursor perdería el hover y el vistazo se cerraría.
                let (start, length) = match self.home {
                    Home::Docked { along: home, .. } => {
                        let length = self.tab_length(now);
                        let area = if self.notch_morph() > 0.0 { self.notch_area(edge) } else { self.work };
                        (self.place_along(edge, &area, home, length) - length / 2.0, length)
                    }
                    Home::Floating { .. } => (edge.along_of((rect.x, rect.y)), self.tab_length(now)),
                };
                // En reposo, donde le toca en el orden elegido del notch cerrado.
                let rest_along = self.rest_places(now).and_then(|places| places.center_of(tab_size::RestItem::Face));
                // Fundida y en reposo, en su ala junto a la cámara.
                let fused = self.fused().map(|notch| {
                    let normal = self
                        .rest_places(now)
                        .and_then(|places| places.at(tab_size::RestItem::Face))
                        .unwrap_or_else(|| geometry::right_wing(&notch, Self::fused_band(&notch), MARK_SIZE));
                    ((lerp(normal.0, self.quiet_eyes_x(&notch, now), self.quiet_bare(now)), normal.1), self.fused_rest(now))
                });
                // Con el notch abierto va a la izquierda de la franja de arriba del panel (el
                // hueco `MARK_GAP` de los buscadores), en cualquier borde: el panel va de pie.
                // Arriba esa franja es la del tab y la marca solo se corre a lo largo.
                strip_geometry::mark_point(&strip_geometry::MarkIn {
                    strip: self.strip_form(),
                    edge,
                    work: self.work,
                    rect,
                    along,
                    thick,
                    start,
                    length,
                    rest_along,
                    open,
                    band_reach: self.band_reach(now),
                    morph: self.notch_morph(),
                    fused,
                })
            }
            PillShape::Disc { center } => center,
        }
    }

    /// Dónde está la marca en el escritorio, para el vuelo de `file_fly.rs`:
    /// la fracción de la marca dentro del monitor, llevada al espacio de
    /// `atic_capture` (físicos en Windows, puntos en macOS: el mismo del
    /// overlay). `None` si la ventana aún no cubre ningún monitor.
    fn fly_dest(&self, now: Instant) -> Option<(f32, f32)> {
        let overlay = self.overlay.as_ref()?;
        let screen = overlay.screen()?;
        let mon = screen.monitor;
        let (mon_w, mon_h) = ((mon.right - mon.left) as f32, (mon.bottom - mon.top) as f32);
        if mon_w <= 0.0 || mon_h <= 0.0 || self.monitor.w <= 0.0 || self.monitor.h <= 0.0 {
            return None;
        }
        let (mx, my) = self.mark_center(now);
        let fx = ((mx - self.monitor.x) / self.monitor.w).clamp(0.0, 1.0);
        let fy = ((my - self.monitor.y) / self.monitor.h).clamp(0.0, 1.0);
        let mid = (mon.left + (mon_w / 2.0) as i32, mon.top + (mon_h / 2.0) as i32);
        let cap = atic_capture::monitors::from_point(mid.0, mid.1)?;
        Some((
            cap.bounds.x as f32 + fx * cap.bounds.width as f32,
            cap.bounds.y as f32 + fy * cap.bounds.height as f32,
        ))
    }

    /// El centro de la ficha `index` a lo largo, tal como se ve en este cuadro
    /// (en Expressive, con el ancho animado del grupo).
    fn strip_tool_along(&self, index: usize, now: Instant) -> f32 {
        self.strip_tool_along_in(&self.strip_layout(false, now), self.strip_first(now), index, now)
    }

    /// `strip_tool_along` con la tira (`strip_layout(false, now)`) y su
    /// principio (`strip_first`) ya calculados: para recorrer varias fichas
    /// sin rehacerlos por cada una.
    fn strip_tool_along_in(&self, layout: &[(f32, f32)], first: f32, index: usize, now: Instant) -> f32 {
        let open = self.strip.value(now).max(0.0);
        // Las del paso que se deja pueden ser más que las de ahora: van a su
        // lugar de siempre.
        let (start, width) = layout.get(index).copied().unwrap_or_else(|| {
            let (start, width, _) = self.strip_cell(index, layout.len().max(index + 1));
            (start, width)
        });
        // Con la cara a la derecha la tira crece desde ella hacia la izquierda (`Strip::tool_along`).
        let strip = if self.face_right { self.strip_geo() } else { self.strip_form() };
        strip.tool_along(first, start, width, open)
    }

    /// Donde empieza la tira: justo después de la marca.
    ///
    /// Fundida con el notch, después del lugar de la marca en la tira, no de
    /// donde va la marca: en reposo ella está en su ala, a la derecha de la
    /// cámara y fuera del tab, y mientras viaja de ahí al principio de la tira
    /// arrastraba las fichas hasta sacarlas por la orilla derecha de la piel.
    /// Así la tira crece desde su lugar dentro de la piel y la marca es lo
    /// único que viaja.
    fn strip_first(&self, now: Instant) -> f32 {
        // Con la cara a la derecha las fichas empiezan al principio del tab
        // (su bloque, alineado al final) y la marca queda tras la última.
        if self.face_right {
            if let (PillShape::Tab { edge, .. }, Home::Docked { along: home, .. }) = (self.shape(now), self.home) {
                let length = self.tab_length(now);
                let area = if self.notch_morph() > 0.0 { self.notch_area(edge) } else { self.work };
                let end = self.place_along(edge, &area, home, length) + length / 2.0;
                // La tira grande deja su margen antes de la primera ficha.
                return self.strip_geo().first_from_end(end);
            }
        }
        self.strip_form().first_after_mark(self.mark_slot_along(now).unwrap_or_default())
    }

    /// Dónde queda la marca a lo largo con la tira abierta del todo: al
    /// principio de la tira (o, con el notch abierto, en la franja del panel).
    /// Es `mark_center` sin el reposo (su lugar del notch cerrado y el ala).
    fn mark_slot_along(&self, now: Instant) -> Option<f32> {
        let PillShape::Tab { edge, rect, along, thick, .. } = self.shape(now) else {
            return None;
        };
        let Home::Docked { along: home, .. } = self.home else {
            return None;
        };
        let length = self.tab_length(now);
        let area = if self.notch_morph() > 0.0 { self.notch_area(edge) } else { self.work };
        let start = self.place_along(edge, &area, home, length) - length / 2.0;
        Some(strip_geometry::mark_slot_along(&strip_geometry::MarkIn {
            strip: self.strip_form(),
            edge,
            work: self.work,
            rect,
            along,
            thick,
            start,
            length,
            rest_along: None,
            open: 0.0,
            band_reach: self.band_reach(now),
            morph: self.notch_morph(),
            fused: None,
        }))
    }

    /// Hacia dónde va el ancho de la ficha `index` del grupo (Expressive): 1
    /// con el cursor encima o con su vistazo abierto (el objetivo de su
    /// hover).
    fn strip_widen_target(&self, index: usize) -> f32 {
        self.strip_hover.get(index).map_or(0.0, |hover| hover.target())
    }

    /// Dónde empieza y cuánto mide cada ficha del paso que se ve, con la tira
    /// abierta del todo (`pill_look::group_layout`). En Atic todas iguales,
    /// como siempre. `target`: la geometría a la que va el hover, la que usa
    /// el hit-test: con la que se ve, el borde entre dos fichas se correría
    /// bajo el cursor mientras se anima y el hover podría ir y volver.
    fn strip_layout(&self, target: bool, now: Instant) -> Vec<(f32, f32)> {
        let count = self.strip_slots().len();
        // En la tira grande no hay ensanche: el nombre ya está a la vista.
        if self.strip_big() {
            return (0..count)
                .map(|index| {
                    let (start, width, _) = self.strip_cell(index, count);
                    (start, width)
                })
                .collect();
        }
        let grow = if appearance::current().pill == appearance::PillStyle::Expressive {
            pill_look::group_grow()
        } else {
            0.0
        };
        let widen: Vec<f32> = (0..count)
            .map(|index| if target { self.strip_widen_target(index) } else { self.look.widen_of(index, now) })
            .collect();
        pill_look::group_layout(count, TOOL_W, TOOL_GAP, grow, &widen)
    }

    /// El rectángulo del tab tal como se ve: fundida con el notch, estirado
    /// hasta la orilla de arriba.
    fn skin_rect(&self, rect: Rect) -> Rect {
        match self.fused() {
            Some(notch) => geometry::under_notch(&rect, &notch),
            None => rect,
        }
    }

    /// Soltar archivos sobre la pill o el notch abre la hoja de `drop_tools`. Va debajo
    /// de los vistazos: si uno recibe el archivo (un equipo, el chat), este no lo ve.
    fn drop_zone(&self, now: Instant, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let rect = match (self.panel_shape(now), self.shape(now)) {
            (Some(panel), _) => panel.rect,
            (None, PillShape::Tab { rect, .. }) => rect,
            (None, PillShape::Disc { center }) => Rect::centered(center, DISC_R * 2.0, DISC_R * 2.0),
        };
        let pill = cx.entity().downgrade();
        let ear = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                // Los archivos se fueron sin soltarse: el notch vuelve a su lugar.
                window.on_mouse_event(move |event: &gpui::FileDropEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Bubble && matches!(event, gpui::FileDropEvent::Exited) {
                        let _ = pill.update(cx, |pill, cx| pill.drop_leave(window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();
        Some(
            div()
                .id("pill-drop-zone")
                .absolute()
                .left(px(rect.x - DROP_MARGIN))
                .top(px(rect.y - DROP_MARGIN))
                .w(px(rect.w + DROP_MARGIN * 2.0))
                .h(px(rect.h + DROP_MARGIN * 2.0))
                .rounded(px(24.))
                .on_drag_move::<gpui::ExternalPaths>(cx.listener(|pill, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, window, cx| {
                    if event.bounds.contains(&event.event.position) {
                        let count = event.drag(cx).paths().len();
                        pill.drop_hover(count, window, cx);
                    }
                }))
                .on_drop(cx.listener(|pill, paths: &gpui::ExternalPaths, window, cx| {
                    pill.drop_files(paths.paths().to_vec(), window, cx);
                }))
                .child(ear)
                .into_any_element(),
        )
    }

    /// Archivos arrastrados sobre la pill: el notch se abre con «suelta aquí». Solo si no hay
    /// otra herramienta abierta (esa recibe el archivo cuando se suelta).
    fn drop_hover(&mut self, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.home, Home::Docked { .. }) {
            return;
        }
        if self.panel_open && self.notch_tool == NotchTool::Drop {
            if self.drop_panel.read(cx).is_hover() {
                self.drop_panel.update(cx, |panel, cx| panel.show_hover(count, cx));
            }
            return;
        }
        if self.panel_open {
            return;
        }
        self.drop_panel.update(cx, |panel, cx| panel.show_hover(count, cx));
        self.open_notch(NotchTool::Drop, window, cx);
    }

    /// Los archivos salieron sin soltarse: cierra la invitación.
    fn drop_leave(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_open && self.notch_tool == NotchTool::Drop && self.drop_panel.read(cx).is_hover() {
            self.close_panel(false, cx);
        }
    }

    /// Archivos soltados: las opciones aparecen en el propio notch. Sin la pill acoplada a un
    /// borde, queda la hoja en ventana de siempre.
    fn drop_files(&mut self, files: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.agents.downgrade();
        let attach: drop_tools::AttachFn = std::rc::Rc::new(move |files, cx| {
            let _ = agents.update(cx, |panel, cx| panel.chat_attach(files, cx));
        });
        if !matches!(self.home, Home::Docked { .. }) {
            cx.defer(move |cx| drop_tools::open(files, attach, cx));
            return;
        }
        let shown = self.drop_panel.update(cx, |panel, cx| panel.show_options(files, attach, cx));
        if !shown {
            self.drop_leave(window, cx);
            return;
        }
        self.open_notch(NotchTool::Drop, window, cx);
        cx.notify();
    }

    fn over_pill(&self, p: (f32, f32), now: Instant, margin: f32) -> bool {
        if self.menu_mode {
            return false;
        }
        match self.shape(now) {
            PillShape::Tab { rect, block, .. } => {
                self.skin_rect(rect).contains(p, margin) || block.is_some_and(|block| block.contains(p, margin))
            }
            PillShape::Disc { center } => distance(p, center) <= DISC_R + margin,
        }
    }

    /// Sobre la marca: en la franja del tab, no en lo que cuelga debajo (la
    /// letra o un vistazo). Sin el alto, la columna de la marca bajaba por
    /// toda la letra y el centro de los versos no respondía al cursor.
    fn over_mark(&self, p: (f32, f32), now: Instant) -> bool {
        match self.shape(now) {
            PillShape::Tab { edge, rect, .. } => {
                self.skin_rect(rect).contains(p, 0.0)
                    && edge.depth_of(&self.work, p) <= self.band_reach(now)
                    && ((edge.along_of(p) - self.mark_along(now).unwrap_or_default()).abs()
                        <= self.mark_look(now).0 / 2.0 + 2.0
                        // Con la tira grande, toda su columna es la cara.
                        || self.face_column(now).is_some_and(|column| column.contains(p, 0.0)))
            }
            PillShape::Disc { center } => distance(p, center) <= DISC_R,
        }
    }

    /// La columna de la cara con la tira grande (`Strip::face_column`): de alto completo, es el
    /// botón de la cara.
    fn face_column(&self, now: Instant) -> Option<Rect> {
        let PillShape::Tab { thick, .. } = self.shape(now) else {
            return None;
        };
        self.strip_form().face_column(self.mark_center(now), thick, self.strip.value(now))
    }

    /// Sobre la cara en la franja del tab, no en lo que cuelga de ella (el
    /// vistazo que ella misma baja).
    fn over_face(&self, p: (f32, f32), now: Instant) -> bool {
        matches!(self.shape(now), PillShape::Tab { edge, .. } if edge.depth_of(&self.work, p) <= self.band_reach(now))
            && self.over_mark(p, now)
    }

    /// La ficha del paso que se está viendo bajo el cursor, si la hay.
    fn strip_slot_at(&self, p: (f32, f32), now: Instant) -> Option<(usize, StripId)> {
        let PillShape::Tab { edge, rect, thick, .. } = self.shape(now) else {
            return None;
        };
        if self.strip.value(now) < 0.85 || !rect.contains(p, 0.0) {
            return None;
        }
        // Solo en la franja: lo que cuelga de ella (vistazos, uso, letra; al
        // lado de la columna en un costado) no es la herramienta de al lado.
        // Si no, cruzar los anillos del uso «pasaba» por otras herramientas
        // y cerraba el vistazo.
        let depth = edge.depth_of(&self.work, p);
        let band = if self.strip_big() { thick.min(self.strip_band_full()) } else { TAB_THICK };
        if depth > band {
            return None;
        }
        let along = edge.along_of(p) - self.strip_first(now);
        let slots = self.strip_slots();
        let open = self.strip.value(now).max(0.0);
        let layout = self.strip_layout(true, now);
        if self.strip_big() && edge.is_vertical() {
            // En un costado, la ficha cuyo rectángulo (con medio hueco de
            // tolerancia, así entre dos no hay zona muerta) contiene al cursor.
            let (count, first) = (slots.len(), self.strip_first(now));
            let found = (0..count).find(|&index| {
                let u = self.strip_tool_along_in(&layout, first, index, now);
                let tile = self.strip_tile(index, count, thick, u, open);
                (p.0 - tile.center.0).abs() <= tile.size.0 / 2.0 + BIG_GAP / 2.0
                    && (p.1 - tile.center.1).abs() <= tile.size.1 / 2.0 + BIG_GAP / 2.0
            });
            return found.and_then(|index| Some((index, *slots.get(index)?)));
        }
        if self.strip_big() {
            // La fila por la profundidad (el hueco entre las dos cae en la
            // de arriba) y la ficha, entre las de esa fila.
            let count = slots.len();
            let first_row = count.div_ceil(2);
            let k = self.strip_k(thick);
            let second = depth > k * (BIG_PAD + BIG_TILE_H + BIG_GAP / 2.0);
            let (from, to) = if second { (first_row, count) } else { (0, first_row) };
            return pill_look::group_slot_at(&layout[from..to], BIG_GAP, open, along)
                .map(|local| from + local)
                .and_then(|index| Some((index, *slots.get(index)?)));
        }
        pill_look::group_slot_at(&layout, TOOL_GAP, open, along)
            .and_then(|index| Some((index, *slots.get(index)?)))
    }

    /// Las fichas del paso que se está viendo. Grabando la pantalla, la
    /// principal arranca con detener la grabación.
    fn strip_slots(&self) -> Vec<StripId> {
        pill_tools::strip_page(&self.layout, self.strip_page, self.screen_rec.active())
    }

    /// El rótulo de la ficha bajo el cursor, por fuera de la tira: sin él, sus
    /// íconos solo los entiende quien ya los conoce. El de una herramienta se
    /// apaga cuando baja un vistazo, que ya trae su título.
    fn strip_hint_element(&self, now: Instant) -> Option<gpui::AnyElement> {
        const GAP: f32 = 8.0;
        // Ancho para «Pizarra · pantalla completa · Esc sale».
        const W: f32 = 300.0;
        const H: f32 = 24.0;
        let PillShape::Tab { edge, thick, .. } = self.shape(now) else {
            return None;
        };
        // Cerrándose la tira se apaga con ella (antes se cortaba en un cuadro).
        let closing = segment(self.strip.value(now), 0.6, 0.25);
        if self.panel_visible() || self.page_switch.is_some() || closing <= 0.0 {
            return None;
        }
        let slots = self.strip_slots();
        // La luz de una herramienta también queda encendida por su vistazo
        // abierto: el nombre sale solo para la que está bajo el cursor.
        let under = self.cursor.and_then(|c| self.strip_slot_at(c, now)).map(|(index, _)| index);
        let big = self.strip_big();
        let (index, text, amount) = slots.iter().enumerate().find_map(|(index, slot)| {
            // En la tira grande el nombre ya está en la ficha: solo avisa cómo
            // se sale de las que usan toda la pantalla.
            if big && !slot.tool().is_some_and(pill_tools::fullscreen) {
                return None;
            }
            let mut amount = self.strip_hover[index].value(now).clamp(0.0, 1.0);
            if slot.tool().is_some() && under != Some(index) {
                amount = 0.0;
            }
            (amount > 0.05).then(|| (index, slot.hint(), amount))
        })?;
        let (x, y) = edge.point(&self.work, self.strip_tool_along(index, now), thick + GAP);
        let (mut left, mut top) = match edge {
            Edge::Top => (x - W / 2.0, y),
            Edge::Bottom => (x - W / 2.0, y - H),
            Edge::Left => (x, y - H / 2.0),
            Edge::Right => (x - W, y - H / 2.0),
        };
        // Con un vistazo abierto, el nombre baja con él y queda justo afuera,
        // a la altura del cursor (antes se apagaba y el nombre quedaba solo en
        // el título del vistazo, lejos de la herramienta).
        for rect in [self.tool_peek_rect(now), self.peek_rect(now)].into_iter().flatten() {
            match edge {
                Edge::Top => top = top.max(rect.y + rect.h + GAP),
                Edge::Bottom => top = top.min(rect.y - GAP - H),
                Edge::Left => left = left.max(rect.x + rect.w + GAP),
                Edge::Right => left = left.min(rect.x - GAP - W),
            }
        }
        let palette = Palette::dark();
        let chip = match pill_look::PillTokens::current().tooltip {
            // Expressive: el tooltip simple de M3.
            Some((bg, ink)) => {
                use gpui_m3::theme::type_scale::{self, TypeScaleExt as _};
                div()
                    .h(px(H))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(gpui_m3::corner::XS)
                    .bg(bg)
                    .text_color(ink)
                    .type_style(type_scale::BODY_SMALL)
                    .child(text)
            }
            None => div()
                .h(px(H))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(H / 2.0))
                .bg(palette.skin)
                .text_size(px(12.))
                .text_color(palette.text)
                .child(text),
        };
        Some(
            div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(W))
                .h(px(H))
                .flex()
                .map(|row| match edge {
                    Edge::Left => row.justify_start(),
                    Edge::Right => row.justify_end(),
                    _ => row.justify_center(),
                })
                .opacity(amount * closing)
                .font_family(crate::fonts::UI)
                .child(chip)
                .into_any_element(),
        )
    }

    /// El nombre del gajo bajo el cursor, justo debajo de la rueda: sus íconos
    /// solos no dicen qué abren. Las de pantalla completa dicen cómo salir.
    fn wheel_label_element(&self, now: Instant) -> Option<gpui::AnyElement> {
        const W: f32 = 300.0;
        const H: f32 = 24.0;
        if wheel_m3::on() {
            return self.wheel_m3_label(now);
        }
        if !self.wheel_target_open || !self.wheel_visible() {
            return None;
        }
        let slots = self.wheel_slots();
        // El que más se encendió: al pasar de un gajo al vecino, el nuevo.
        let (slot, amount) = slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| Some((*slot, self.wheel_hover.get(index)?.value(now).clamp(0.0, 1.0))))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, amount)| *amount > 0.05)?;
        let text = slot.hint();
        let center = self.wheel_place(now).center;
        let top = center.1 + WHEEL_RING + WHEEL_BLOB_R + 6.0;
        let palette = Palette::dark();
        Some(
            div()
                .absolute()
                .left(px(center.0 - W / 2.0))
                .top(px(top))
                .w(px(W))
                .h(px(H))
                .flex()
                .justify_center()
                .opacity(amount)
                .font_family(crate::fonts::UI)
                .child(
                    div()
                        .h(px(H))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(H / 2.0))
                        .bg(palette.skin)
                        .text_size(px(12.))
                        .text_color(palette.text)
                        .child(text),
                )
                .into_any_element(),
        )
    }

    /// La herramienta bajo el cursor, sea del nivel que sea. `Más`, «Atrás» y
    /// «Personalizar» no son herramientas: no devuelven ninguna.
    fn strip_tool_at(&self, p: (f32, f32), now: Instant) -> Option<usize> {
        self.strip_slot_at(p, now).and_then(|(_, slot)| slot.tool())
    }

    // --- Rueda --------------------------------------------------------------

    fn wheel_place(&self, now: Instant) -> WheelPlace {
        let keep_inside = |center: (f32, f32)| {
            Rect::centered(center, WHEEL_BOX, WHEEL_BOX)
                .clamped_into(&self.work)
                .center()
        };
        match self.shape(now) {
            PillShape::Tab {
                edge, along, thick, ..
            } => {
                // Fundida en reposo la franja bajo el notch es delgada: la
                // gota no nace detrás de la cámara.
                let thick = if self.fused().is_some() { thick.max(20.0) } else { thick };
                let center = keep_inside(edge.point(&self.work, along, WHEEL_DEPTH));
                let work = self.work;
                let room = match edge {
                    Edge::Top => Rect::new(work.x, work.y + thick, work.w, work.h - thick),
                    Edge::Bottom => Rect::new(work.x, work.y, work.w, work.h - thick),
                    Edge::Left => Rect::new(work.x + thick, work.y, work.w - thick, work.h),
                    Edge::Right => Rect::new(work.x, work.y, work.w - thick, work.h),
                };
                WheelPlace {
                    source: edge.point(&self.work, along, thick - 14.0),
                    source_r: 10.0,
                    anchor: (edge.point(&self.work, along, thick - 20.0), 20.0),
                    center,
                    core: center,
                    room,
                }
            }
            PillShape::Disc { center } => WheelPlace {
                source: center,
                source_r: DISC_R,
                anchor: (center, DISC_R),
                center: keep_inside(center),
                core: center,
                room: self.work,
            },
        }
    }

    fn wheel_visible(&self) -> bool {
        self.wheel_target_open || self.wheel_time > 0.0
    }

    fn wheel_fully_open(&self) -> bool {
        if wheel_m3::on() {
            return self.wheel_target_open && self.wheel_m3.ready();
        }
        self.wheel_target_open && self.wheel_time >= self.wheel_bloom + BLOB_START_MS + BLOB_MS
    }

    /// El cursor anda por la rueda: no se cierra sola ni deja pasar el clic.
    /// En Expressive cuenta también el espacio entre los botones.
    fn wheel_near(&self, p: (f32, f32), now: Instant) -> bool {
        if wheel_m3::on() {
            return self.wheel_m3_near(p, now);
        }
        self.wheel_target_at(p, now).is_some()
    }

    /// `None` fuera de la rueda, `Some(None)` en el centro, `Some(Some(i))` en
    /// el gajo número `i` del nivel a la vista.
    ///
    /// La rueda muestra solo el primer nivel (más la puerta a «Más»), como la
    /// tira antes de las dos páginas: el segundo nivel se abre desde la tira.
    fn wheel_target_at(&self, p: (f32, f32), now: Instant) -> Option<Option<usize>> {
        if wheel_m3::on() {
            return self.wheel_m3_target_at(p, now);
        }
        let center = self.wheel_place(now).center;
        let (dx, dy) = (p.0 - center.0, p.1 - center.1);
        let distance = dx.hypot(dy);
        if distance > WHEEL_HIT_R {
            return None;
        }
        if distance <= WHEEL_CORE_R {
            return Some(None);
        }
        let gajos = self.wheel_slots().len();
        let slice = TAU / gajos as f32;
        let angle = (dy.atan2(dx) + PI / 2.0 + slice / 2.0).rem_euclid(TAU);
        Some(Some((angle / slice) as usize % gajos))
    }

    /// Los gajos de la rueda: el nivel a la vista más la puerta a «Más» (o
    /// «Atrás»). «Personalizar» no: el editor solo se abre acoplada.
    fn wheel_slots(&self) -> Vec<StripId> {
        self.wheel_slots_of(self.wheel_page)
    }

    fn wheel_slots_of(&self, page: Page) -> Vec<StripId> {
        // La rueda no lleva el control de detener la grabación: es de la tira.
        pill_tools::strip_page(&self.layout, page, false)
            .into_iter()
            .filter(|&slot| slot != StripId::Customize)
            .collect()
    }

    /// Cambia el nivel de la rueda sin cerrarla: los gajos nuevos brotan del
    /// núcleo como al abrirla.
    fn go_to_wheel_page(&mut self, page: Page, now: Instant) {
        // Los gajos de la página que se va se recogen (antes se apagaban en
        // un cuadro y quedaba solo el núcleo) y los nuevos brotan a mitad.
        let old = self.wheel_slots();
        self.wheel_m3.switch_page(&old);
        self.wheel_leaving = Some((self.wheel_page, self.wheel_time));
        self.wheel_page = page;
        self.wheel_bloom = (self.wheel_time - BLOB_START_MS + WHEEL_LEAVE_MS * 0.5).max(0.0);
        for tween in self.wheel_hover.iter_mut() {
            tween.set(0.0, now);
        }
    }

    fn open_wheel(&mut self, opener: WheelOpener) {
        if self.wheel_time <= 0.0 {
            self.wheel_page = Page::Ring;
            self.wheel_bloom = 0.0;
            self.wheel_leaving = None;
        }
        self.wheel_target_open = true;
        self.wheel_opener = opener;
        onboarding::tour(onboarding::Tour::Wheel);
        self.wheel_leave_at = None;
    }

    fn toggle_wheel(&mut self, opener: WheelOpener) {
        if self.wheel_target_open {
            self.close_wheel();
        } else {
            self.open_wheel(opener);
        }
    }

    fn close_wheel(&mut self) {
        // El brote corrido no se deshace: el cierre parte de la rueda entera.
        self.wheel_time = (self.wheel_time - self.wheel_bloom).max(0.0);
        self.wheel_bloom = 0.0;
        self.wheel_leaving = None;
        self.wheel_target_open = false;
        self.wheel_leave_at = None;
    }

    // --- Panel --------------------------------------------------------------

    /// Atic Code al frente desde fuera de la pill (el menú «Ir» de macOS, el
    /// tutorial): pasa por la pill para no abrir una segunda ventana.
    pub(crate) fn open_code_from_app(cx: &mut App) {
        for handle in cx.windows() {
            let Some(pill) = handle.downcast::<Pill>() else {
                continue;
            };
            if pill.update(cx, |pill, _, cx| pill.open_code(cx)).is_ok() {
                return;
            }
        }
    }

    /// ⌘M con el lanzador abierto en el notch: lo lleva al centro o de vuelta.
    /// El notch no activa la app, así que la tecla llega por el menú y no por
    /// el foco de la vista.
    pub(crate) fn flip_launcher_centered(cx: &mut App) -> bool {
        for handle in cx.windows() {
            let Some(pill) = handle.downcast::<Pill>() else {
                continue;
            };
            let flipped = pill
                .update(cx, |pill, _, cx| {
                    if pill.notch_tool != NotchTool::Apps || !pill.panel_open {
                        return false;
                    }
                    pill.launcher.update(cx, |launcher, cx| launcher.flip_centered(cx));
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if flipped {
                return true;
            }
        }
        false
    }

    fn panel_visible(&self) -> bool {
        self.panel_open || self.panel_time > 0.0
    }

    /// El lanzador centrado no estira el notch: es una tarjeta aparte.
    fn centered_launcher(&self) -> bool {
        self.notch_tool == NotchTool::Apps && self.launcher_centered
    }

    fn panel_shape(&self, now: Instant) -> Option<PanelShape> {
        if !self.panel_visible() {
            return None;
        }
        if self.centered_launcher() {
            // Tipo Spotlight: en el tercio de arriba, crece desde una franja.
            let grow = self.notch_grow();
            let height = self.notch_h.value(now);
            let w = lerp(PANEL_W * 0.92, PANEL_W, grow);
            let h = lerp(BAND_H, height, grow);
            let rect = Rect::new(
                self.work.x + (self.work.w - w) / 2.0,
                self.work.y + self.work.h * 0.2,
                w,
                h,
            );
            // Sin cuello: los dos círculos lejos para que no se unan.
            let far = ((rect.x, rect.y - 1000.0), 1.0);
            return Some(PanelShape {
                rect,
                content: self.panel_content_amount(),
                notch: false,
                edge: Edge::Top,
                anchor: far,
                near: ((rect.x, rect.y), 1.0),
            });
        }
        // Sin notch: una tarjeta bajo el ícono de la barra de menús.
        if let Some(rect) = self.menu_card(now) {
            return Some(PanelShape {
                rect,
                content: self.panel_content_amount(),
                notch: false,
                edge: Edge::Top,
                anchor: ((rect.x, rect.y - 1000.0), 1.0),
                near: ((rect.x, rect.y), 1.0),
            });
        }
        // El notch: el contenido va donde termina, no donde va pasando; se
        // muestra recién cuando el cuerpo ya casi llegó. Mientras la gota
        // vuela todavía no hay notch.
        let Home::Docked { edge, along } = self.home else {
            return None;
        };
        if !self.at_notch() {
            return None;
        }
        let dummy = ((0.0, 0.0), 0.0);
        Some(PanelShape {
            rect: {
                let area = self.notch_area(edge);
                let w = self.notch_w(edge, now);
                let (length, _) = edge.extent(w, self.notch_h.value(now));
                let along = self.place_along(edge, &area, along, length);
                geometry::notch_rect(edge, &area, along, w, self.notch_h.value(now))
            },
            content: self.panel_content_amount(),
            notch: true,
            edge,
            anchor: dummy,
            near: dummy,
        })
    }

    /// Cuánto se ve el contenido del notch: en M3 Expressive, su resorte
    /// (`advance_notch_springs`); si no, según `panel_time`.
    fn panel_content_amount(&self) -> f32 {
        if self.notch_springs() {
            return self.notch_content.value(self.last_frame).clamp(0.0, 1.0);
        }
        self.panel_content_by_time()
    }

    /// Cuánto se ve el contenido según `panel_time`. Al abrirse solo aparece
    /// cuando el cuerpo ya casi llegó; siguiendo al scroll, a medida que crece
    /// (va recortado a la forma), para que no se vea vacío mientras se arrastra.
    fn panel_content_by_time(&self) -> f32 {
        let t = segment(self.panel_time, NOTCH_CONTENT_START_MS, NOTCH_CONTENT_MS);
        if self.panel_open && !self.panel_scrolled && self.content_hold > 0.0 {
            return ease_smooth_out(t).max(self.content_hold);
        }
        if self.panel_scrolled {
            ease_smooth_out(segment(self.panel_time, NOTCH_OPEN_MS * 0.15, NOTCH_OPEN_MS * 0.6))
        } else if self.panel_open {
            // Entra rápido y se asienta, como lo demás; al irse, parejo.
            ease_smooth_out(t)
        } else {
            t
        }
    }

    fn peek_height(&self, now: Instant) -> f32 {
        let rows = self.peek_rows.value(now);
        let (row, footer) = peek_row_footer();
        PEEK_PAD + rows * row + footer + PEEK_BOTTOM
    }

    /// Lo que el vistazo ocupa bajo la franja (al lado de la columna en un
    /// costado), con el notch estirado.
    fn peek_rect(&self, now: Instant) -> Option<Rect> {
        if self.panel_visible() || self.peek.value(now) <= 0.01 {
            return None;
        }
        self.drawers_area(now)
    }

    fn peek_hit(&self, p: (f32, f32), now: Instant) -> Option<PeekHit> {
        // El de siempre, o su página en el carrusel de vistazos.
        let rect = match self.peek_rect(now).filter(|_| self.peek.value(now) >= 0.85) {
            Some(rect) => rect,
            None => self.hosted_rect(CLIPBOARD_TOOL, now)?,
        };
        if !rect.contains(p, 0.0) {
            return None;
        }
        let y = p.1 - rect.y - PEEK_PAD;
        let rows = self.peek_entries.len();
        if y < 0.0 {
            return None;
        }
        let (row_h, footer_h) = peek_row_footer();
        let row = (y / row_h) as usize;
        if row < rows {
            Some(PeekHit::Row(row))
        } else if y < rows.max(1) as f32 * row_h + footer_h {
            Some(PeekHit::Footer)
        } else {
            None
        }
    }

    /// Pega sin abrir nada: el overlay no tiene el foco, así que la ventana
    /// activa es la app donde el usuario estaba.
    fn paste_from_peek(&mut self, entry: clipboard::Entry, cx: &mut Context<Self>) {
        let target = paste::foreground_target();
        self.peek.set(0.0, Instant::now());
        self.close_clipboard_page(Instant::now(), cx);
        println!("vistazo → pegar {}", entry.key);
        if let Some(item) = clipboard_item(&entry) {
            cx.spawn(async move |_, cx| paste_into(target, item, cx).await)
                .detach();
        }
    }

    /// La burbuja nace metida en el costado del notch, crece y se separa
    /// hasta `PREVIEW_GAP`, donde el cuello se corta. Va a la derecha si cabe.
    fn preview_shape(&self, now: Instant) -> Option<PreviewShape> {
        let t = self.preview.value(now);
        // Lado a lado no hay dónde: saldría junto al otro panel, con el cuello
        // cruzándolo. El texto ya se ve en la lista.
        if t <= 0.001 || self.preview_entry.is_none() || self.pair.is_some() {
            return None;
        }
        // Se desprende del cuerpo, o del bloque de un costado hacia el lado
        // libre.
        let body = match (self.home, self.shape(now)) {
            (Home::Docked { .. }, PillShape::Tab { rect, block, .. }) => block.unwrap_or(rect),
            _ => self.panel_shape(now)?.rect,
        };
        let right = self.work.right() - body.right() >= PREVIEW_W + PREVIEW_GAP + 8.0;
        let grow = (t / 0.7).min(1.0);
        let width = lerp(PREVIEW_SEED, PREVIEW_W, grow);
        let height = lerp(PREVIEW_SEED, PREVIEW_H, grow);
        // De metida a medias en el notch a separada.
        let gap = lerp(-PREVIEW_SEED / 2.0, PREVIEW_GAP, t);
        let top = (body.y + BAND_H).min(self.work.bottom() - height - 8.0);
        let x = if right {
            body.right() + gap
        } else {
            body.x - gap - width
        };
        let rect = Rect::new(x, top, width, height);
        // Con el notch más bajo que 40 px (encogiéndose, o el aplastón) el
        // rango se invierte: `clamp` entra en pánico con min > max.
        let neck_low = body.y + 20.0;
        let neck_y = (top + 24.0).clamp(neck_low, (body.bottom() - 20.0).max(neck_low));
        let near_r = PANEL_CORNER.min(width / 2.0).min(height / 2.0);
        let (anchor_x, near_x) = if right {
            (body.right() - 20.0, rect.x + near_r)
        } else {
            (body.x + 20.0, rect.right() - near_r)
        };
        Some(PreviewShape {
            rect,
            content: segment(t, 0.7, 0.3),
            anchor: ((anchor_x, neck_y), 20.0),
            near: ((near_x, neck_y), near_r),
            shadow: t,
        })
    }

    fn over_panel(&self, p: (f32, f32), now: Instant, margin: f32) -> bool {
        self.panel_shape(now)
            .is_some_and(|shape| shape.rect.contains(p, margin))
    }

    fn open_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_notch(NotchTool::Clipboard, window, cx);
    }

    /// Abre una herramienta en el notch. Con otra ya abierta solo cambia el
    /// contenido: el notch no se vuelve a abrir. Acoplada a un borde, el notch
    /// se estira ahí mismo; flotando (o si el panel no cabe en ese costado),
    /// primero vuela arriba (`tick` lleva el vuelo).
    pub(crate) fn open_notch(&mut self, tool: NotchTool, window: &mut Window, cx: &mut Context<Self>) {
        // El inicio no cuenta: el paso del tour pide abrir una herramienta de verdad.
        if tool != NotchTool::Inicio {
            onboarding::tour(onboarding::Tour::Tool);
        }
        if !self.panel_open {
            self.notch_from_extra = self.strip_extra(Instant::now());
        }
        // M3 Expressive: abierta desde una ficha, el panel crece desde ella.
        // Reabierto a medio cerrar sin ficha, sigue con la que tenía.
        if !self.panel_open {
            let origin = self.tile_origin(Instant::now());
            if origin.is_some() || !self.panel_visible() {
                self.notch_origin = origin;
            }
        }
        self.sync_menu_spot();
        if self.menu_mode && !self.panel_open {
            self.load_quick();
        }
        self.close_wheel();
        self.peek.set(0.0, Instant::now());
        self.tray.close(Instant::now());
        if self.panel_open && self.notch_tool == tool {
            return;
        }
        if !self.panel_open {
            self.paste_target = paste::foreground_target();
            // Se abre de nuevo: de a uno, como siempre.
            self.pair = None;
            self.pair_open.snap(0.0);
            self.pair_right_leaving = false;
        }
        // Lado a lado: la que ya está a la izquierda solo toma el foco; con la
        // de ahora fijada, la nueva se abre a su derecha.
        let entity = Self::tool_entity(tool);
        if self.panel_open && self.pair.is_some_and(|pair| Self::tool_entity(pair) == entity) {
            let handle = self.tool_focus(tool, cx);
            window.focus(&handle, cx);
            return;
        }
        let pairable = |t: NotchTool| !matches!(t, NotchTool::Apps | NotchTool::Personalizar | NotchTool::Drop | NotchTool::Inicio);
        let pairs = self.panel_open
            && !self.menu_mode
            && self.pair.is_none()
            && pairable(tool)
            && pairable(self.notch_tool)
            && Self::tool_entity(self.notch_tool) != entity
            && !self.centered_launcher()
            && self.tool_fixed(self.notch_tool, cx);
        if pairs {
            self.pair = Some(self.notch_tool);
            self.pair_open.set(1.0, Instant::now());
        }
        // Agentes y Celular son el mismo panel: sin relevo (se apagaba y
        // volvía a aparecer un panel que no cambió).
        if !pairs && self.panel_visible() && Self::tool_entity(self.notch_tool) != entity {
            let now = Instant::now();
            // A mitad de otro relevo, la que entraba se va desde lo que ya se
            // veía (antes saltaba a opaca y después se apagaba).
            let shown = self.tool_switch.map_or(1.0, |(_, at, _)| switch_in(now.duration_since(at).as_secs_f32() * 1000.0));
            self.tool_switch = Some((self.notch_tool, now, shown));
        }
        self.notch_tool = tool;
        match tool {
            NotchTool::Clipboard => self.panel.update(cx, |panel, cx| panel.reset(cx)),
            NotchTool::Textos => self.snippets.update(cx, |panel, cx| panel.reset(cx)),
            NotchTool::Apps => self.launcher.update(cx, |panel, cx| panel.reset(cx)),
            NotchTool::Agentes => self.agents.update(cx, |panel, cx| {
                panel.set_phone_mode(false, cx);
                panel.reset(cx)
            }),
            NotchTool::Celular => self.agents.update(cx, |panel, cx| {
                panel.set_phone_mode(true, cx);
                panel.reset(cx)
            }),
            NotchTool::Sistema => self.system.update(cx, |panel, cx| panel.reset(cx)),
            NotchTool::Media => self.media_panel.update(cx, |panel, cx| panel.reset(cx)),
            NotchTool::Personalizar | NotchTool::Pomodoro | NotchTool::Drop => {}
            NotchTool::Inicio => {
                let layout = self.layout.clone();
                self.home_panel.update(cx, |panel, cx| panel.reset(&layout, cx));
                self.sync_menu_status(cx);
            }
            NotchTool::Reuniones => self.meetings_notch.update(cx, |panel, cx| panel.reset(cx)),
        }
        self.sync_panel_limits(cx);
        // Cambiando de herramienta con el notch abierto, el alto va con
        // resorte hasta el de la nueva; cerrado, nace con el suyo.
        if !self.panel_visible() {
            self.notch_h.snap(self.panel_desired_height(cx));
        }
        // Vuelve a abrirse a medio cerrar: sigue desde el tamaño que tenía en
        // la curva de abrir, sin saltar.
        // El contenido no vuelve a cero: se queda en lo que se veía.
        self.content_hold = 0.0;
        if !self.panel_open && !self.panel_scrolled && self.close_from.is_some() && self.panel_time > 0.0 {
            self.content_hold = self.panel_content_amount();
            self.panel_time = rising_time(self.notch_grow());
        }
        self.close_from = None;
        self.panel_open = true;
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_focusable(true);
        }
        let focus = self.panel_focus(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn panel_desired_height(&self, cx: &Context<Self>) -> f32 {
        let desired = self.tool_desired_height(self.notch_tool, cx);
        // Lado a lado, los dos del mismo alto: el del más alto. Apiladas, la
        // suma, creciendo con el mismo progreso que las trae.
        let desired = match self.pair {
            Some(pair) if self.stacked() => {
                let half = self.stacked_max().unwrap_or(f32::MAX);
                let both = desired.min(half) + self.tool_desired_height(pair, cx).min(half) + PAIR_GAP;
                lerp(desired, both, self.pair_amount(Instant::now()).min(1.0))
            }
            Some(pair) => desired.max(self.tool_desired_height(pair, cx)),
            None => desired,
        };
        desired.min(self.panel_max_height().unwrap_or(f32::MAX)) + self.menu_quick_h()
    }

    fn tool_desired_height(&self, tool: NotchTool, cx: &Context<Self>) -> f32 {
        match tool {
            NotchTool::Clipboard => self.panel.read(cx).desired_height(),
            NotchTool::Textos => self.snippets.read(cx).desired_height(),
            NotchTool::Apps => self.launcher.read(cx).desired_height(),
            NotchTool::Agentes | NotchTool::Celular => self.agents.read(cx).desired_height(),
            NotchTool::Sistema => self.system.read(cx).desired_height(),
            NotchTool::Media => self.media_panel.read(cx).desired_height(),
            NotchTool::Personalizar => self.customize.read(cx).desired_height(),
            NotchTool::Pomodoro => pomodoro_panel::height(),
            NotchTool::Drop => self.drop_panel.read(cx).desired_height(),
            NotchTool::Inicio => self.home_panel.read(cx).desired_height(),
            NotchTool::Reuniones => self.meetings_notch.read(cx).desired_height(cx),
        }
    }

    /// Les dice a los paneles con lista hasta dónde pueden crecer: en un
    /// costado el panel es alto y angosto, y muestra todo lo que quepa en
    /// casi toda la altura (sin pasarse de lo que tiene: no queda espacio
    /// muerto abajo). El lanzador centrado sigue con su tope.
    fn sync_panel_limits(&mut self, cx: &mut Context<Self>) {
        // Apiladas en un costado, cada lista cabe en su mitad.
        let max = if self.stacked() { self.stacked_max() } else { self.panel_max_height() };
        let centered = self.launcher_centered;
        if self.panel.read(cx).max_height != max {
            self.panel.update(cx, |panel, _| panel.max_height = max);
        }
        if self.snippets.read(cx).max_height != max {
            self.snippets.update(cx, |panel, _| panel.max_height = max);
        }
        let launcher_max = max.filter(|_| !centered);
        if self.launcher.read(cx).max_height != launcher_max {
            self.launcher.update(cx, |panel, _| panel.max_height = launcher_max);
        }
        if self.agents.read(cx).max_height != max {
            self.agents.update(cx, |panel, _| panel.max_height = max);
        }
        let width = match self.home {
            Home::Docked { edge, .. } => Self::panel_w(edge),
            _ => CUSTOMIZE_W,
        };
        if self.customize.read(cx).width != width {
            self.customize.update(cx, |panel, _| panel.width = width);
        }
        if self.home_panel.read(cx).width != width || self.home_panel.read(cx).max_height != max {
            self.home_panel.update(cx, |panel, _| {
                panel.width = width;
                panel.max_height = max;
            });
        }
        if self.drop_panel.read(cx).width != width || self.drop_panel.read(cx).max_height != max {
            self.drop_panel.update(cx, |panel, _| {
                panel.width = width;
                panel.max_height = max;
            });
        }
    }

    fn panel_pinned(&self, cx: &Context<Self>) -> bool {
        // Lado a lado basta con que una esté fijada.
        self.tool_pinned(self.notch_tool, cx) || self.pair.is_some_and(|pair| self.tool_pinned(pair, cx))
    }

    /// Fijada con el pin (sin contar lo que la deja abierta un rato, como
    /// Atic Code respondiendo): lo que arma y suelta el lado a lado.
    fn tool_fixed(&self, tool: NotchTool, cx: &Context<Self>) -> bool {
        match tool {
            NotchTool::Agentes | NotchTool::Celular => self.agents.read(cx).pinned,
            other => self.tool_pinned(other, cx),
        }
    }

    fn tool_pinned(&self, tool: NotchTool, cx: &Context<Self>) -> bool {
        match tool {
            NotchTool::Clipboard => self.panel.read(cx).pinned,
            NotchTool::Textos => self.snippets.read(cx).pinned,
            NotchTool::Apps => self.launcher.read(cx).pinned,
            NotchTool::Agentes | NotchTool::Celular => self.agents.read(cx).holds_open(cx),
            NotchTool::Sistema => self.system.read(cx).pinned,
            NotchTool::Media => self.media_panel.read(cx).pinned,
            NotchTool::Personalizar | NotchTool::Pomodoro | NotchTool::Drop | NotchTool::Inicio => false,
            NotchTool::Reuniones => self.meetings_notch.read(cx).pinned,
        }
    }

    /// Lado a lado, el atajo de una de las dos cierra solo esa: la otra se
    /// queda y el notch se angosta. La de la izquierda se va como al soltar
    /// su pin; la de la derecha se apaga en su lugar.
    fn close_side(&mut self, tool: NotchTool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pair) = self.pair.filter(|_| !self.pair_right_leaving && self.pair_open.target() == 1.0) else {
            self.close_panel(true, cx);
            return;
        };
        let now = Instant::now();
        if Self::tool_entity(tool) == Self::tool_entity(pair) {
            self.pair_open.set(0.0, now);
        } else {
            // La fijada vuelve a ser la principal; la que se va queda como
            // pareja, a la derecha, hasta apagarse.
            self.pair = Some(self.notch_tool);
            self.notch_tool = pair;
            self.pair_right_leaving = true;
            self.tool_switch = None;
            self.pair_open.set(0.0, now);
        }
        window.focus(&self.panel_focus(cx), cx);
        cx.notify();
    }

    /// Donde soltar algo arrastrado desde el notch para que vaya al chat de
    /// Atic Code: su panel, cuando está al lado de otro (en la ventana).
    fn chat_drop_zone(&self, now: Instant) -> Option<Rect> {
        let pair = self.pair.filter(|_| self.panel_open && !self.pair_right_leaving && self.pair_open.target() == 1.0)?;
        let Home::Docked { edge, .. } = self.home else {
            return None;
        };
        let rect = self.panel_shape(now)?.rect;
        let one = Self::panel_w(edge);
        let agents = |tool: NotchTool| Self::tool_entity(tool) == NotchTool::Agentes;
        if edge.is_vertical() {
            let below = self.pair_top + PAIR_GAP;
            return if agents(pair) {
                Some(Rect::new(rect.x, rect.y, rect.w, self.pair_top))
            } else if agents(self.notch_tool) {
                Some(Rect::new(rect.x, rect.y + below, rect.w, (rect.h - below).max(0.0)))
            } else {
                None
            };
        }
        if agents(pair) {
            Some(Rect::new(rect.x, rect.y, one, rect.h))
        } else if agents(self.notch_tool) {
            Some(Rect::new(rect.x + one + PAIR_GAP, rect.y, one, rect.h))
        } else {
            None
        }
    }

    fn panel_focus(&self, cx: &Context<Self>) -> gpui::FocusHandle {
        self.tool_focus(self.notch_tool, cx)
    }

    fn tool_focus(&self, tool: NotchTool, cx: &Context<Self>) -> gpui::FocusHandle {
        match tool {
            NotchTool::Clipboard => self.panel.focus_handle(cx),
            NotchTool::Textos => self.snippets.focus_handle(cx),
            NotchTool::Apps => self.launcher.focus_handle(cx),
            NotchTool::Agentes | NotchTool::Celular => self.agents.focus_handle(cx),
            NotchTool::Sistema => self.system.focus_handle(cx),
            NotchTool::Media => self.media_panel.focus_handle(cx),
            NotchTool::Personalizar => self.customize.focus_handle(cx),
            NotchTool::Pomodoro => self.pomodoro_focus.clone(),
            NotchTool::Drop => self.drop_panel.focus_handle(cx),
            NotchTool::Inicio => self.home_panel.focus_handle(cx),
            NotchTool::Reuniones => self.meetings_notch.focus_handle(cx),
        }
    }

    /// «Computadores» en el notch: el panel Celular con su vista de
    /// Computadores (la herramienta de la tira, su vistazo y el código para
    /// vincular). Si el notch venía cerrado, nace con el alto de Computadores
    /// y no con el de los avisos del celular.
    pub(crate) fn open_computers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_visible = self.panel_visible();
        self.open_notch(NotchTool::Celular, window, cx);
        self.agents.update(cx, |panel, cx| panel.show_computers(cx));
        if !was_visible {
            self.notch_h.snap(self.panel_desired_height(cx));
        }
    }

    /// La herramienta `index` de la tira o la rueda.
    fn run_tool(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        onboarding::tour(onboarding::Tour::Tool);
        self.run_slot(StripId::Tool(index), window, cx)
    }

    /// Qué hace cada ficha de la tira. Las de segundo nivel son las mismas
    /// herramientas; solo cambian dónde están.
    fn run_slot(&mut self, slot: StripId, window: &mut Window, cx: &mut Context<Self>) {
        match slot {
            StripId::More => self.go_to_strip_page(Page::More),
            StripId::Back => self.go_to_strip_page(Page::Ring),
            StripId::Customize => self.open_customize(window, cx),
            // Donde estaba el reloj del tab, que la tira tapa al abrirse.
            StripId::StopRecording => {
                if self.screen_rec.active() {
                    self.stop_screen_recording("tira", cx);
                }
            }
            StripId::Tool(CLIPBOARD_TOOL) => self.open_notch(NotchTool::Clipboard, window, cx),
            StripId::Tool(TEXTOS_TOOL) => self.open_notch(NotchTool::Textos, window, cx),
            StripId::Tool(AGENTES_TOOL) => self.open_notch(NotchTool::Agentes, window, cx),
            StripId::Tool(SISTEMA_TOOL) => self.open_notch(NotchTool::Sistema, window, cx),
            StripId::Tool(MEDIA_TOOL) => self.open_notch(NotchTool::Media, window, cx),
            StripId::Tool(CELULAR_TOOL) => self.open_notch(NotchTool::Celular, window, cx),
            StripId::Tool(capture::TOOL) => self.start_capture(false, window, cx),
            StripId::Tool(board::TOOL) => self.start_board(window, cx),
            StripId::Tool(flip::TOOL) => self.start_flip(window, cx),
            StripId::Tool(color::TOOL) => self.start_color(window, cx),
            StripId::Tool(REUNIONES_TOOL) => self.open_notch(NotchTool::Reuniones, window, cx),
            StripId::Tool(POMODORO_TOOL) => self.open_notch(NotchTool::Pomodoro, window, cx),
            StripId::Tool(COMPUTADORES_TOOL) => self.open_computers(window, cx),
            StripId::Tool(CODE_TOOL) => {
                // Es otra ventana: el notch no se queda abierto detrás.
                if self.panel_open {
                    self.close_panel(false, cx);
                }
                self.open_code(cx);
            }
            StripId::Tool(_) => {}
        }
    }

    /// La tira grande o la compacta (Ajustes → Pill). Con la tira cerrada el
    /// cambio no se ve hasta que se abre.
    pub(crate) fn set_strip_large(&mut self, on: bool, cx: &mut Context<Self>) {
        self.strip_large = on;
        cx.notify();
    }

    /// Lo que se eligió en el inicio. Las herramientas con panel toman el lugar
    /// del inicio en el mismo notch; el resto (capturas, pizarra, Atic Code…)
    /// son otras ventanas o pantallas completas, así que el notch se cierra
    /// antes. Los Ajustes también.
    fn open_home_entry(&mut self, entry: home_panel::Entry, window: &mut Window, cx: &mut Context<Self>) {
        match entry {
            home_panel::Entry::Settings => {
                self.close_panel(false, cx);
                cx.defer(|cx| settings::open(cx));
            }
            home_panel::Entry::WhatsNew => {
                self.close_panel(false, cx);
                cx.defer(|cx| whats_new::open(cx));
            }
            home_panel::Entry::Quit => cx.quit(),
            // La despliega el mismo inicio.
            home_panel::Entry::More(_) => {}
            home_panel::Entry::Tool(tool) => {
                if !Self::tool_opens_in_notch(tool) {
                    self.close_panel(false, cx);
                }
                self.run_slot(StripId::Tool(tool), window, cx);
            }
        }
    }

    /// Si `run_slot` abre esta herramienta en el notch (y no en una ventana o
    /// en pantalla completa).
    fn tool_opens_in_notch(tool: usize) -> bool {
        [
            REUNIONES_TOOL,
            CLIPBOARD_TOOL,
            TEXTOS_TOOL,
            AGENTES_TOOL,
            SISTEMA_TOOL,
            MEDIA_TOOL,
            CELULAR_TOOL,
            POMODORO_TOOL,
            COMPUTADORES_TOOL,
        ]
        .contains(&tool)
    }

    /// Un atajo global: abre su herramienta, o la cierra si ya está abierta.
    fn run_hotkey(&mut self, action: hotkeys::Action, window: &mut Window, cx: &mut Context<Self>) {
        use hotkeys::Action;
        // Mantener el de Capturas llega con la mira ya abierta.
        if action == Action::CaptureHold {
            self.capture_held(cx);
            return;
        }
        // Detener la grabación vale en cualquier ventana (mira, pizarra, color,
        // flip): es la salida cuando el reloj del tab no se alcanza.
        if action == Action::StopRecording {
            if self.screen_rec.active() {
                self.stop_screen_recording("atajo", cx);
            }
            return;
        }
        // La mira, la pizarra, el color y el flip se cierran con Escape; otro
        // atajo encima los dejaría a medias. El suyo propio sí pasa y la cierra:
        // si se perdió el foco y Escape no le llega, es la salida (mientras
        // están abiertas, la ventana toma todos los clics de la pantalla).
        let own = match action {
            Action::Capture => self.capture.is_some(),
            Action::Board => self.board.is_some(),
            Action::Color => self.color.is_some(),
            Action::Flip => self.flip.is_some(),
            _ => false,
        };
        if !own && (self.capture.is_some() || self.board.is_some() || self.color.is_some() || self.flip.is_some()) {
            return;
        }
        let notch = |pill: &mut Self, tool: NotchTool, window: &mut Window, cx: &mut Context<Self>| {
            let open_side = pill.panel_open && (pill.notch_tool == tool || pill.pair == Some(tool));
            if open_side && pill.pair.is_some() {
                pill.close_side(tool, window, cx);
            } else if pill.panel_open && pill.notch_tool == tool {
                pill.close_panel(true, cx);
            } else {
                pill.open_notch(tool, window, cx);
            }
        };
        match action {
            Action::Launcher => self.toggle_launcher(window, cx),
            Action::Clipboard => notch(self, NotchTool::Clipboard, window, cx),
            Action::Snippets => notch(self, NotchTool::Textos, window, cx),
            Action::Capture => self.start_capture(true, window, cx),
            Action::CaptureHold => {}
            Action::Board => self.start_board(window, cx),
            Action::Color => self.start_color(window, cx),
            Action::Flip => self.start_flip(window, cx),
            Action::Agents => notch(self, NotchTool::Agentes, window, cx),
            Action::Code => {
                if self.panel_open {
                    self.close_panel(false, cx);
                }
                self.open_code(cx);
            }
            Action::Record => self.studio.update(cx, |studio, cx| studio.toggle_recording(cx)),
            Action::StopRecording => {}
            Action::Summon if self.menu_mode => self.toggle_menu_panel(window, cx),
            Action::Summon => self.summon_to_cursor(cx),
        }
    }

    /// Una entrada del menú de la bandeja.
    fn run_tray_command(&mut self, command: tray_icon::Command, window: &mut Window, cx: &mut Context<Self>) {
        use tray_icon::Command;
        match command {
            Command::OpenAtic => meetings::show(cx),
            Command::Settings => settings::open(cx),
            Command::WhatsNew => whats_new::open(cx),
            Command::Consoles => {
                self.open_code(cx);
                // Un clic en el globo de un aviso abre esa conversación, no solo Atic Code.
                if let Some(topic) = tray_icon::take_click_topic() {
                    if let Some(handle) = self.code.clone() {
                        let _ = handle.update(cx, |view, window, cx| view.select_chat(topic, window, cx));
                    }
                }
            }
            Command::Capture => self.run_hotkey(hotkeys::Action::Capture, window, cx),
            #[cfg(target_os = "macos")]
            Command::Panel => self.menu_icon_clicked(window, cx),
            #[cfg(target_os = "macos")]
            Command::ToggleNotch => self.switch_menu_mode(window, cx),
            // Archivos sobre el ícono de la barra de menús: sin notch es el único lugar donde
            // soltarlos, y abre las mismas opciones que la pill (`drop_files`).
            #[cfg(target_os = "macos")]
            Command::DropHover(count) => self.drop_hover(count, window, cx),
            #[cfg(target_os = "macos")]
            Command::DropLeave => {
                // Del ícono a la tarjeta que se abrió debajo: si el cursor llega a ella, sigue
                // abierta (ahí también se puede soltar).
                cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(350)).await;
                    let _ = this.update_in(cx, |pill, window, cx| {
                        let now = Instant::now();
                        let on_card = pill.cursor.is_some_and(|c| pill.panel_shape(now).is_some_and(|shape| shape.rect.contains(c, 0.0)));
                        if !on_card {
                            pill.drop_leave(window, cx);
                        }
                    });
                })
                .detach();
            }
            #[cfg(target_os = "macos")]
            Command::Dropped => {
                let files = tray_icon::take_dropped();
                if !files.is_empty() {
                    self.drop_files(files, window, cx);
                }
            }
            Command::Quit => cx.quit(),
        }
    }

    /// «Traer pill»: la gota queda bajo el cursor y ese es su lugar nuevo.
    /// Solo en el monitor donde ya está: llevar la ventana a otro es lo que
    /// hace el arrastre y aquí no se repite.
    fn summon_to_cursor(&mut self, cx: &mut Context<Self>) {
        if self.panel_open {
            self.close_panel(false, cx);
        }
        // En otro monitor: la ventana va allá y, al llegar, `refresh_screen`
        // pone la gota bajo el cursor.
        if let Some(overlay) = self.overlay.as_ref() {
            let current = overlay.screen();
            if let Some(target) = overlay.screen_under_cursor().filter(|t| current.is_some_and(|c| c.monitor != t.monitor)) {
                println!("[atajos] traer pill → otro monitor {:?}", target.monitor);
                overlay.move_to(&target);
                self.moving_to = Some(target);
                self.summon_pending = true;
                return;
            }
        }
        let Some(cursor) = self.cursor else {
            eprintln!("[atajos] traer pill: no se sabe dónde está el cursor");
            return;
        };
        println!("[atajos] traer pill → {cursor:?} (monitor {:?})", self.monitor);
        self.place_disc_at(cursor);
        cx.notify();
    }

    /// La gota bajo `cursor` (en el monitor de la ventana), y ese es su lugar.
    fn place_disc_at(&mut self, cursor: (f32, f32)) {
        let disc = Rect::centered(cursor, DISC_R * 2.0, DISC_R * 2.0).clamped_into(&self.monitor);
        self.home = Home::Floating { center: disc.center() };
        save_home(&self.home, &self.work_full, self.screen.as_ref().map(|(screen, _, _)| screen));
    }

    fn go_to_strip_page(&mut self, page: Page) {
        let now = Instant::now();
        if page != self.strip_page {
            self.page_switch = Some(PageSwitch {
                at: now,
                from: self.strip_slots(),
                from_length: self.strip_open_now(now),
                dir: if page == Page::More { 1.0 } else { -1.0 },
                spring: self.motion_expressive,
            });
        }
        self.strip_page = page;
        // Las fichas cambian de lugar: el hover y el pulso son de la posición,
        // no de la herramienta.
        for tween in self.strip_hover.iter_mut() {
            tween.set(0.0, now);
        }
        self.strip_pulse = None;
    }

    /// El editor de los niveles, como cara del notch.
    ///
    /// Solo acoplada: es donde vive la tira que se edita. La gota flotante
    /// no tiene tira.
    fn open_customize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.home, Home::Docked { .. }) {
            return;
        }
        onboarding::tour(onboarding::Tour::Customize);
        self.open_notch(NotchTool::Personalizar, window, cx);
    }

    /// Deja la disposición como quedó y lo guarda en el acto: no hay
    /// «Guardar», la tira ya queda así.
    fn layout_changed(&mut self, layout: Layout, cx: &mut Context<Self>) {
        pill_tools::save(&layout);
        self.show_layout(layout, cx);
    }

    fn show_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.layout = layout;
        // Si ya no hay nada en «Más», el segundo paso no tiene a quién mostrar.
        if !pill_tools::more_open(&self.layout) && self.strip_page == Page::More {
            self.strip_page = Page::Ring;
        }
        self.customize.update(cx, |panel, cx| panel.reset(cx));
        cx.notify();
    }

    /// El vuelo al notch y de vuelta. Corre en cada sondeo: abrir solo marca
    /// `panel_open`, y aquí se decide si hay que ir arriba o volver.
    fn fly(&mut self, now: Instant, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(flight) = self.flight {
            if flight.progress(now) < 1.0 {
                return;
            }
            self.flight = None;
            if flight.back {
                if let Some(home) = self.away.take() {
                    self.home = home;
                }
            } else {
                self.home = self.notch_home();
                // Llegó: el foco va al panel que ahora sí está montado.
                if self.panel_open {
                    let focus = self.panel_focus(cx);
                    window.focus(&focus, cx);
                }
            }
            if matches!(self.home, Home::Docked { .. }) {
                self.seat_started = Some(now);
            }
            cx.notify();
            return;
        }
        let wants_notch = self.panel_open && !self.centered_launcher();
        if wants_notch && !self.at_notch() {
            // Sale de donde esté (la gota, o un costado donde el panel no
            // cabe) hacia arriba.
            let from = self.mark_center(now);
            if self.away.is_none() {
                self.away = Some(self.home);
            }
            let Home::Docked { along, .. } = self.notch_home() else {
                return;
            };
            // Llega a su franja: bajo el notch si ahí se funde.
            let to = Edge::Top.point(&self.work_for(self.notch_home()), along, TAB_THICK / 2.0);
            self.strip.set(0.0, now);
            self.flight = Some(Flight {
                from,
                to,
                started: now,
                back: false,
                spring: self.motion_expressive,
            });
            cx.notify();
        } else if !self.panel_visible() && self.at_notch() {
            let Some(home) = self.away else {
                return;
            };
            let to = match home {
                Home::Docked { edge, along } => edge.point(
                    &self.work_for(home),
                    geometry::clamp_along(edge, &self.work_full, along, TAB_LENGTH),
                    TAB_THICK / 2.0,
                ),
                Home::Floating { center } => center,
            };
            self.strip.set(0.0, now);
            self.flight = Some(Flight {
                from: self.mark_center(now),
                to,
                started: now,
                back: true,
                spring: self.motion_expressive,
            });
            cx.notify();
        }
    }

    fn agents_event(&mut self, event: &agents::AgentsEvent, cx: &mut Context<Self>) {
        match event {
            agents::AgentsEvent::Close => self.close_panel(true, cx),
            // La terminal ya tiene el foco: no se le devuelve a la app de antes.
            agents::AgentsEvent::Left => self.close_panel(false, cx),
            agents::AgentsEvent::Code => {
                self.close_panel(false, cx);
                self.open_code(cx);
            }
            // La sesión vive en Atic Code: su conversación, como el clic en un aviso.
            agents::AgentsEvent::CodeChat(key) => {
                self.close_panel(false, cx);
                self.open_code(cx);
                if let Some(handle) = self.code {
                    let key = key.clone();
                    let _ = handle.update(cx, |view, window, cx| view.select_chat(key, window, cx));
                }
            }
            agents::AgentsEvent::CodeResume { session, cwd, title } => {
                self.close_panel(false, cx);
                self.open_code(cx);
                if let Some(handle) = self.code {
                    let (session, cwd, title) = (session.clone(), cwd.clone(), title.clone());
                    let _ = handle.update(cx, |view, window, cx| view.resume_session(session, cwd, title, window, cx));
                } else {
                    // Atic Code es otra app (otro proceso): se lo pide por archivo.
                    code::link::request_open(session, cwd, title);
                }
            }
            agents::AgentsEvent::Explain | agents::AgentsEvent::FreeSpace => {}
            // Un archivo que llegó del celular, soltado en otra app. Como en `start_drag`,
            // en una tarea aparte: el arrastre atiende eventos mientras dura.
            agents::AgentsEvent::DragFile(path) => {
                let paths = vec![path.to_string_lossy().into_owned()];
                cx.spawn(async move |_, _| {
                    if let Err(error) = drag::drag_files(&paths) {
                        eprintln!("arrastre → archivo del celular: {error}");
                    }
                })
                .detach();
            }
            agents::AgentsEvent::TerminalResume { line, dir, title } => {
                self.close_panel(false, cx);
                self.open_code(cx);
                if let Some(handle) = self.code {
                    let (line, dir, title) = (line.clone(), dir.clone(), title.clone());
                    let _ = handle.update(cx, |view, window, cx| view.resume_in_terminal(line, dir, title, window, cx));
                }
            }
        }
    }

    /// Al cerrar la mira, el cuentagotas o la pizarra: lo que la pill creía del
    /// mouse puede haber quedado a medias (un clic que empezó sobre ella y se
    /// soltó en la herramienta). Sin esto el notch quedaba abierto y sin
    /// responder hasta hacer otra cosa.
    pub(crate) fn settle_after_tool(&mut self) {
        self.press = None;
        self.hold = None;
        self.peek_press = None;
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.forget_passthrough();
        }
    }

    /// Empezar, pausar o seguir el Pomodoro (clic en la tira o en su vistazo).
    pub(crate) fn toggle_pomodoro(&mut self, cx: &mut Context<Self>) {
        self.pomodoro.toggle(Instant::now());
        self.sync_pomodoro(Instant::now(), cx);
    }

    /// El reloj del tab al día; si se acabó el tiempo, el aviso y el que
    /// sigue (en pausa).
    pub(crate) fn sync_pomodoro(&mut self, now: Instant, cx: &mut Context<Self>) {
        if let Some(ended) = self.pomodoro.tick(now) {
            let body = match ended {
                pomodoro::Mode::Focus => i18n::t("pill.pomodoro.doneFocus"),
                _ => i18n::t("pill.pomodoro.doneBreak"),
            };
            crate::platform::tray_icon::notify(i18n::t("tools.pomodoro.label"), body, false, None);
            if self.pomodoro.settings().sound {
                if let Ok(dirs) = atic_core::AppDirs::new() {
                    let config = atic_core::Config::load(&dirs.config_path());
                    crate::meetings::chime::play(
                        crate::meetings::chime::SoundAction::RecordingStart,
                        &config.sound_recording_start,
                        &config.output_device_id,
                    );
                }
            }
        }
        let clock = self.pomodoro.clock(now);
        if clock != self.pomo_clock {
            self.pomo_clock = clock;
            cx.notify();
        }
        // Corriendo/pausado puede cambiar desde una acción sin que el texto
        // del reloj se mueva (pausar congela los mismos «mm:ss»): se dibuja
        // igual, para que el panel y el vistazo no queden viejos.
        let running = self.pomodoro.running();
        if running != self.pomo_running {
            self.pomo_running = running;
            cx.notify();
        }
    }

    /// Muestra Atic Code (lo abre si hace falta).
    fn open_code(&mut self, cx: &mut Context<Self>) {
        // Empaquetada, Atic Code es su propia app (`Atic Code.app`, con su ícono en
        // el Dock). Sin ella (la pill de hot reload, Windows) se abre aquí.
        #[cfg(target_os = "macos")]
        if platform::open_code_app(true) {
            return;
        }
        if let Some(handle) = self.code {
            let alive = handle
                .update(cx, |_, window, _| {
                    // En macOS, `activate_window` con la app inactiva traba a GPUI: ahí
                    // alcanza con `bring_to_front`.
                    if crate::win::FOCUS_ON_OPEN {
                        window.activate_window();
                    }
                    win::bring_to_front(window);
                })
                .is_ok();
            if alive {
                return;
            }
        }
        match code::open_window(cx) {
            Ok(handle) => {
                let _ = handle.update(cx, |_, window, _| win::bring_to_front(window));
                self.code = Some(handle);
            }
            Err(error) => eprintln!("atic code: no se pudo abrir la ventana: {error}"),
        }
    }

    /// Atic Code abierta para algo que pidió el celular (un chat nuevo, retomar una
    /// conversación): si es su propia app, sin traerla al frente, porque quien lo pidió
    /// no está mirando el PC.
    fn open_code_behind(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if platform::open_code_app(false) {
            return;
        }
        self.open_code(cx);
    }

    /// Lo que el celular le pide a Atic Code: sus proyectos, un chat nuevo (abre la
    /// ventana si estaba cerrada: el chat vive ahí) y el modelo o el modo de una
    /// conversación. La respuesta vuelve al celular por `phone.rs`: enseguida o, si Atic
    /// Code es otra app (`Atic Code.app`), cuando ella conteste.
    fn serve_phone_code(&mut self, device: String, request: phone::CodeRequest, cx: &mut Context<Self>) {
        use crate::code::link;
        match request {
            phone::CodeRequest::ListProjects => phone::reply_projects(device, link::projects_for_phone(cx)),
            phone::CodeRequest::NewChat { req_id, workspace, agent, model, text, images } => {
                self.open_code_behind(cx);
                link::new_chat_from_phone(cx, workspace, agent.as_deref(), model, &text, images, move |result| phone::reply_chat(&device, req_id, result));
            }
            phone::CodeRequest::SetModel { session, model, effort } => {
                let links = link::chat_links(cx);
                let key = link::link_for(&links, &session).map(|l| l.key.clone());
                let done = phone::report_error(device, session);
                match key {
                    Some(key) => link::set_model_from_phone(cx, &key, &model, effort.as_deref(), done),
                    None => done(Err(crate::i18n::t("pill.phone.code.noChat").to_string())),
                }
            }
            phone::CodeRequest::SetMode { session, mode } => {
                let links = link::chat_links(cx);
                let key = link::link_for(&links, &session).map(|l| l.key.clone());
                let done = phone::report_error(device, session);
                match key {
                    Some(key) => link::set_mode_from_phone(cx, &key, &mode, done),
                    None => done(Err(crate::i18n::t("pill.phone.code.noChat").to_string())),
                }
            }
            phone::CodeRequest::Reply { session, request, reply } => {
                let links = link::chat_links(cx);
                let key = link::link_for(&links, &session).map(|l| l.key.clone());
                let done = phone::report_error(device, session);
                match key {
                    Some(key) => link::reply_from_phone(cx, &key, &request, reply, done),
                    None => done(Err(crate::i18n::t("pill.phone.code.noChat").to_string())),
                }
            }
            phone::CodeRequest::Op { ticket, op, input, open } => {
                if open {
                    self.open_code_behind(cx);
                }
                link::op_from_phone(cx, &op, input, open, Box::new(move |result| phone::ops::answered(ticket, result)));
            }
        }
    }

    /// Un texto ya armado (Textos): mismo pegado que el Clipboard.
    fn paste_text(&mut self, text: String, cx: &mut Context<Self>) {
        let target = self.paste_target;
        self.close_panel(false, cx);
        println!("pegar → texto de {} caracteres", text.chars().count());
        cx.spawn(async move |_, cx| {
            paste_into(target, ClipboardItem::new_string(text), cx).await
        })
        .detach();
    }

    fn close_panel(&mut self, restore_focus: bool, cx: &mut Context<Self>) {
        if !self.panel_open {
            return;
        }
        self.close_from = (self.panel_time > 0.0).then(|| (self.notch_grow(), self.panel_time));
        self.panel_open = false;
        // Sistema deja de releer el volumen y el brillo.
        self.system.update(cx, |panel, _| panel.active = false);
        self.media_panel.update(cx, |panel, _| panel.active = false);
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_focusable(false);
        }
        let target = self.paste_target.take();
        if restore_focus {
            if let Some(target) = target {
                paste::force_foreground(target);
            }
        }
        cx.notify();
    }

    fn paste(&mut self, entry: clipboard::Entry, cx: &mut Context<Self>) {
        let target = self.paste_target;
        self.close_panel(false, cx);
        let Some(item) = clipboard_item(&entry) else {
            return;
        };
        println!("pegar → entrada {}", entry.id);
        cx.spawn(async move |_, cx| paste_into(target, item, cx).await)
            .detach();
    }

    /// Empieza a arrastrar un elemento del Portapapeles: con el chat al lado,
    /// primero dentro del notch (`notch_drag`); si no, al tiro como arrastre
    /// del sistema.
    fn begin_drag(&mut self, entry: clipboard::Entry, cx: &mut Context<Self>) {
        if self.chat_drop_zone(Instant::now()).is_some() {
            self.notch_drag = Some(entry);
            cx.notify();
        } else {
            self.start_drag(entry, cx);
        }
    }

    /// Cada sondeo del arrastre dentro del notch: soltar sobre el chat lo deja
    /// ahí; salir del notch con el botón apretado lo pasa al sistema.
    fn follow_notch_drag(&mut self, cursor: Option<(f32, f32)>, now: Instant, cx: &mut Context<Self>) {
        let Some(entry) = self.notch_drag.clone() else {
            return;
        };
        if !win::left_button_down() {
            self.notch_drag = None;
            let on_chat = cursor.is_some_and(|c| self.chat_drop_zone(now).is_some_and(|zone| zone.contains(c, 0.0)));
            if on_chat {
                self.drop_on_chat(entry, cx);
            }
        } else {
            let in_notch = cursor.is_some_and(|c| self.panel_shape(now).is_some_and(|shape| shape.rect.contains(c, 0.0)));
            if !in_notch {
                self.notch_drag = None;
                self.start_drag(entry, cx);
            }
        }
        cx.notify();
    }

    /// Lo soltado sobre el chat: el texto a su campo; la imagen, adjunta.
    fn drop_on_chat(&mut self, entry: clipboard::Entry, cx: &mut Context<Self>) {
        let path = match &entry.content {
            Content::Text(text) => {
                let text = text.to_string();
                self.agents.update(cx, |agents, cx| agents.chat_insert(&text, cx));
                return;
            }
            Content::Color(label, _) => {
                let text = label.to_string();
                self.agents.update(cx, |agents, cx| agents.chat_insert(&text, cx));
                return;
            }
            Content::Image(Picture::File(path)) => path.to_path_buf(),
            Content::Image(Picture::Embedded(image)) => match write_drag_image(entry.id, image.bytes()) {
                Ok(path) => std::path::PathBuf::from(path),
                Err(error) => {
                    eprintln!("no se pudo preparar la imagen para el chat: {error}");
                    return;
                }
            },
        };
        self.agents.update(cx, |agents, cx| agents.chat_attach(vec![path], cx));
    }

    /// La ficha bajo el cursor mientras se arrastra dentro del notch, y el
    /// chat encendido si se soltaría ahí.
    fn notch_drag_element(&self, now: Instant) -> Vec<gpui::AnyElement> {
        let (Some(entry), Some(cursor)) = (self.notch_drag.as_ref(), self.cursor) else {
            return Vec::new();
        };
        let text = pill_look::ink(0xf0f0ea);
        let mut out = Vec::new();
        if let Some(zone) = self.chat_drop_zone(now).filter(|zone| zone.contains(cursor, 0.0)) {
            out.push(
                div()
                    .absolute()
                    .left(px(zone.x + 4.0))
                    .top(px(zone.y + 4.0))
                    .w(px(zone.w - 8.0))
                    .h(px(zone.h - 8.0))
                    .rounded(px(PANEL_CORNER))
                    .border_2()
                    .border_color(text.opacity(0.55))
                    .bg(text.opacity(0.05))
                    .into_any_element(),
            );
        }
        let label: String = match &entry.content {
            Content::Text(said) => said.chars().take(40).collect(),
            Content::Color(label, _) => label.to_string(),
            Content::Image(_) => crate::i18n::t("pill.notchChat.image").to_string(),
        };
        out.push(
            div()
                .absolute()
                .left(px(cursor.0 + 12.0))
                .top(px(cursor.1 + 10.0))
                .max_w(px(220.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(10.))
                .bg(pill_look::ink(0x2a2a28))
                .border_1()
                .border_color(text.opacity(0.18))
                .shadow_md()
                .pill_text(11.5, gpui_m3::theme::type_scale::BODY_SMALL)
                .text_color(text)
                .truncate()
                .child(label)
                .into_any_element(),
        );
        out
    }

    /// Texto como texto; imágenes como archivo PNG, igual que Atic.
    fn start_drag(&mut self, entry: clipboard::Entry, cx: &mut Context<Self>) {
        enum Payload {
            Text(String),
            Files(Vec<String>),
        }
        let payload = match &entry.content {
            Content::Text(text) => Payload::Text(text.to_string()),
            Content::Color(label, _) => Payload::Text(label.to_string()),
            // El PNG de Atic ya está en disco: se arrastra tal cual.
            Content::Image(Picture::File(path)) => {
                Payload::Files(vec![path.to_string_lossy().into_owned()])
            }
            Content::Image(Picture::Embedded(image)) => {
                match write_drag_image(entry.id, image.bytes()) {
                    Ok(path) => Payload::Files(vec![path]),
                    Err(error) => {
                        eprintln!("no se pudo preparar la imagen para arrastrar: {error}");
                        return;
                    }
                }
            }
        };
        // `DoDragDrop` corre un loop modal que sigue despachando mensajes a
        // GPUI. Desde el manejador del evento reentraría en la app mientras
        // está prestada; en una tarea aparte corre cuando ese préstamo terminó.
        cx.spawn(async move |this, cx| {
            let (outcome, text) = match payload {
                Payload::Text(text) => (drag::drag_text(&text), Some(text)),
                Payload::Files(paths) => (drag::drag_files(&paths), None),
            };
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(error) => {
                    eprintln!("arrastre → entrada {}: {error}", entry.id);
                    return;
                }
            };
            // Soltado sobre Atic Code: el texto va directo a la consola o a la caja que
            // está bajo el cursor (GPUI solo recibe archivos y el Ctrl+V de respaldo
            // caería en lo que tenga el foco). En macOS la ventana ya lo recibió sola si
            // aceptó el arrastre (`accept_text_drops`): no se inserta dos veces.
            let received = cfg!(target_os = "macos") && outcome.effect != 0;
            if let (false, Some(text), Some((window, point))) = (received, &text, paste::own_window_under_cursor()) {
                let code = this.update(cx, |pill, _| pill.code).ok().flatten();
                let taken = code
                    .and_then(|handle| handle.update(cx, |view, win, cx| view.drop_text(text, window, point, win, cx)).ok())
                    .unwrap_or(false);
                if taken {
                    return;
                }
            }
            // Se mira apenas se suelta, con el cursor todavía sobre el destino.
            let under_cursor = paste::target_under_cursor();
            let web_terminal = under_cursor.is_some_and(paste::needs_ctrl_shift_v);
            let fallback =
                paste::drop_needs_paste_fallback(outcome.dropped, outcome.effect, web_terminal);
            println!(
                "arrastre → entrada {}: soltado={} efecto={} respaldo={}",
                entry.id,
                outcome.dropped,
                outcome.effect,
                fallback && text.is_some()
            );
            if let (true, Some(text), Some(target)) = (fallback, text, under_cursor) {
                paste_into(Some(target), ClipboardItem::new_string(text), cx).await;
            }
        })
        .detach();
    }

    // --- Arrastrar la pill --------------------------------------------------

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Un clic que llega a la ventana no es «afuera»: si la rueda abre un panel al
        // apretar, el respaldo del `tick` lo veía bajar recién ahora y lo cerraba.
        self.button_was_down = true;
        // La mira, la pizarra y el flip atienden sus propios clics.
        if self.capture.is_some() || self.board.is_some() || self.flip.is_some() || self.color.is_some() {
            return;
        }
        // La gota en vuelo no se agarra.
        if self.flight.is_some() {
            return;
        }
        let now = Instant::now();
        // GPUI arma la posición con el último movimiento que vio, y mientras la
        // ventana dejaba pasar los clics no vio ninguno; el cursor global sí
        // está al día.
        let polled = self
            .overlay
            .as_ref()
            .and_then(|overlay| overlay.cursor(self.scale_factor));
        let position = polled.unwrap_or((f32::from(event.position.x), f32::from(event.position.y)));

        debug(|| {
            format!(
                "down en {position:?} (evento {:?}) home={:?} sobre_pill={}",
                event.position,
                self.home,
                self.over_pill(position, now, 0.0)
            )
        });
        if self.panel_open && self.over_panel(position, now, 0.0) {
            // Los elementos del panel atienden sus propios clics.
            return;
        }
        // Sin notch no hay tab que apretar ni arrastrar.
        if self.menu_mode {
            return;
        }
        if self.resize_mouse_down(position, now, cx) {
            return;
        }
        if self.tray_mouse_down(position, now) {
            cx.notify();
            return;
        }
        if let Some(hit) = self.peek_hit(position, now) {
            self.peek_press = Some((hit, position));
            cx.notify();
            return;
        }
        if self.panel_open
            && matches!(self.home, Home::Docked { .. })
            && self.over_pill(position, now, 0.0)
        {
            // Con el notch abierto la franja no se arrastra; la marca lo cierra.
            if self.over_mark(position, now) {
                self.close_panel(true, cx);
            }
            cx.notify();
            return;
        }
        // Grabando la pantalla, el reloj del tab la detiene y la guarda.
        if self.over_rec_clock(position, now) {
            self.stop_screen_recording("reloj del tab", cx);
            return;
        }
        // Llegaron archivos de otro computador: su aviso en el tab los muestra
        // en su carpeta (Finder o el Explorador).
        if self.over_kvm_note(position, now) {
            if let Some(path) = computers::tab_reveal() {
                let _ = paths::reveal(&path);
                return;
            }
        }
        if self.over_pill(position, now, 0.0) {
            let target = if self.tray_chip_at(position, now).is_some() {
                PressTarget::Tray
            } else if self.over_art(position, now) {
                PressTarget::Art
            } else if self.over_mark(position, now) {
                PressTarget::Mark
            } else if let Some(slot) = self.strip_slot_at(position, now).map(|(_, slot)| slot) {
                PressTarget::Tool(slot)
            } else {
                PressTarget::Body
            };
            let anchor = match self.home {
                Home::Docked { along, .. } => (along, 0.0),
                Home::Floating { center } => center,
            };
            // La presión larga sobre una ficha abre el editor: el reloj corre
            // mientras el botón siga abajo y sin moverse.
            self.hold = match (target, self.home) {
                (PressTarget::Tool(StripId::Tool(_)), Home::Docked { .. }) => {
                    Some((target, now))
                }
                _ => None,
            };
            self.press = Some(Press {
                cursor: position,
                anchor,
                target,
                dragging: false,
            });
        } else if self.wheel_fully_open() {
            match self.wheel_target_at(position, now) {
                Some(Some(index)) => {
                    let slot = self.wheel_slots()[index];
                    println!("rueda → {}", slot.label());
                    match slot {
                        StripId::More => self.go_to_wheel_page(Page::More, now),
                        StripId::Back => self.go_to_wheel_page(Page::Ring, now),
                        _ => {
                            self.close_wheel();
                            self.run_slot(slot, window, cx);
                        }
                    }
                }
                Some(None) => self.close_wheel(),
                None => {}
            }
        }
        cx.notify();
    }

    /// El botón se soltó: si no hubo arrastre fue un clic; si lo hubo, la pill
    /// se acopla o queda flotando.
    fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resize_release(cx) {
            return;
        }
        if self.tray_release(window, cx) {
            cx.notify();
            return;
        }
        if let Some((hit, _)) = self.peek_press.take() {
            match hit {
                PeekHit::Row(row) => {
                    if let Some(entry) = self.peek_entries.get(row).cloned() {
                        self.paste_from_peek(entry, cx);
                    }
                }
                PeekHit::Footer => self.open_panel(window, cx),
            }
            cx.notify();
            return;
        }
        let now = Instant::now();
        let Some(press) = self.press.take() else {
            return;
        };
        // Si la presión larga ya abrió el editor, `press` quedó en `None` y no
        // se llega acá: lo que se suelta antes del plazo es un clic normal.
        self.hold = None;
        debug(|| {
            format!(
                "release arrastrando={} home={:?}",
                press.dragging, self.home
            )
        });
        if press.dragging {
            onboarding::tour(onboarding::Tour::Move);
            self.settle(now);
        } else {
            match press.target {
                // Clic en la cara (con o sin presión larga), acoplada o
                // flotando: el inicio de Atic, con todas las herramientas y los
                // Ajustes. Con el notch abierto, la marca lo cierra (`mouse_down`).
                PressTarget::Mark => {
                    onboarding::tour(onboarding::Tour::Home);
                    self.close_wheel();
                    debug(|| "cara → inicio".to_string());
                    self.open_notch(NotchTool::Inicio, window, cx);
                }
                // En pausa, la carátula atenuada lleva un ▶: la reanuda.
                // La carátula pausa o reanuda; Ahora suena se abre con su
                // vistazo o con el scroll.
                PressTarget::Art => self.media.control(media::Control::Toggle),
                PressTarget::Tray => self.open_notch(NotchTool::Agentes, window, cx),
                PressTarget::Tool(slot) => {
                    let index = self.strip_slots().iter().position(|&id| id == slot).unwrap_or(0);
                    println!("tira → {}", slot.label());
                    self.strip_pulse = Some((index, now));
                    self.run_slot(slot, window, cx);
                }
                _ => {}
            }
        }
        cx.notify();
    }

    /// El scroll despliega y recoge siguiendo a los dedos. Sobre la carátula
    /// del tab (o el vistazo de Ahora suena), hacia uno baja el vistazo con
    /// los controles y después abre el panel con la letra. Con una
    /// herramienta abierta, hacia afuera lo va cerrando: en Ahora suena desde
    /// cualquier parte (no tiene listas con scroll propio), en las demás
    /// desde la franja de arriba. La inercia del trackpad sigue moviendo, y
    /// cuando para se acomoda hacia donde iba (`settle_scroll`).
    fn on_scroll(&mut self, event: &gpui::ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_mode {
            // Sin notch, el scroll solo pasa las páginas del vistazo de al lado.
            let p = (f32::from(event.position.x), f32::from(event.position.y));
            if self.tool_peek_over(p, Instant::now()) {
                self.peek_swipe(event, cx);
            }
            return;
        }
        if self.flight.is_some() || self.press.is_some() {
            return;
        }
        let now = Instant::now();
        self.scroll_last = now;
        match event.touch_phase {
            gpui::TouchPhase::Ended => {
                self.scroll_released = true;
                return;
            }
            gpui::TouchPhase::Started => self.scroll_released = false,
            gpui::TouchPhase::Moved => {}
            // Se interrumpió el gesto (otra ventana tomó el mouse): como si terminara.
            gpui::TouchPhase::Cancelled => {
                self.scroll_released = true;
                return;
            }
        }
        // De lado sobre el vistazo: el carrusel, no el despliegue.
        if !self.scroll_scrub && self.peek_swipe(event, cx) {
            return;
        }
        if !self.scroll_scrub {
            // La inercia de un gesto ya acomodado no empieza otro.
            if self.scroll_released {
                return;
            }
            let position = self
                .overlay
                .as_ref()
                .and_then(|overlay| overlay.cursor(self.scale_factor))
                .unwrap_or((f32::from(event.position.x), f32::from(event.position.y)));
            let start = if self.panel_visible() {
                let on_panel = self.panel_shape(now).is_some_and(|shape| {
                    let band = Rect::new(shape.rect.x, shape.rect.y, shape.rect.w, BAND_H + 6.0);
                    shape.notch
                        && shape.edge == Edge::Top
                        && if self.notch_tool == NotchTool::Media {
                            shape.rect.contains(position, 0.0)
                        } else {
                            band.contains(position, 0.0)
                        }
                });
                (self.panel_open && on_panel).then(|| 1.0 + self.panel_time / NOTCH_OPEN_MS)
            } else {
                let peek_open = self.tool_peek_owner() == Some(MEDIA_TOOL);
                let on_art = self.strip.target() != 1.0 && self.over_art(position, now);
                (on_art || (peek_open && self.tool_peek_over(position, now)))
                    .then(|| self.tool_peek_media_amount(now))
            };
            let Some(start) = start else {
                return;
            };
            let start = scroll_raw(start);
            self.scroll_scrub = true;
            self.scroll_pull = start;
            self.scroll_goal = start;
            self.scroll_eased_at = now;
            self.scroll_from = start;
            self.scroll_dir = 0.0;
        }
        let dy = f32::from(event.delta.pixel_delta(px(20.)).y);
        // Hacia uno: en Mac (desplazamiento natural) los dedos o la rueda que
        // bajan dan `dy > 0`; en Windows la rueda hacia uno da `dy < 0`.
        let pull = if cfg!(target_os = "macos") { dy } else { -dy };
        if pull.abs() > 0.5 {
            self.scroll_dir = pull.signum();
        }
        // Una herramienta que no es Ahora suena no tiene vistazo: se recoge
        // hasta cerrar, sin pasar por él.
        let media = !self.panel_open || self.notch_tool == NotchTool::Media;
        // Con el panel de Ahora suena el gesto puede seguir bajo 1 (cierra el
        // panel y después el vistazo); con otro panel, se recoge hasta él.
        let floor = if !media { 1.0 } else { 0.0 };
        // La rueda del mouse avanza de a muescas enteras: seguirla al pie de la
        // letra saltaba de golpe, y quedar a medio paso hacía que el acomodo
        // terminara de golpe. Cada muesca apunta a la parada siguiente
        // (vistazo, panel) y `ease_scroll` la recorre cuadro a cuadro.
        // En Mac la rueda llega en líneas con aceleración (0,1, 2,7…): todas
        // cuentan como muesca (el trackpad llega en píxeles). Un giro rápido
        // manda una ráfaga: mientras va en la primera mitad de una parada, más
        // rueda hacia el mismo lado no salta a la otra.
        let notch = matches!(event.delta, gpui::ScrollDelta::Lines(lines)
            if if cfg!(target_os = "macos") {
                lines.y != 0.0
            } else {
                lines.y.abs() >= 1.0 && (lines.y - lines.y.round()).abs() < 0.01
            });
        let burst = cfg!(target_os = "macos")
            && pull != 0.0
            && (self.scroll_goal - self.scroll_pull) * pull.signum() > 0.5;
        if notch {
            if !burst {
                if self.scroll_pull == self.scroll_goal {
                    // Parte quieto: el primer cuadro no arrastra el tiempo sin dibujar.
                    self.scroll_eased_at = now;
                }
                let next = if pull > 0.0 {
                    (self.scroll_goal + 0.01).floor() + 1.0
                } else {
                    (self.scroll_goal - 0.01).ceil() - 1.0
                };
                self.scroll_goal = next.clamp(floor, 2.0);
            }
        } else {
            self.scroll_goal = (self.scroll_goal + pull / SCROLL_RANGE).clamp(floor, 2.0);
            self.scroll_pull = self.scroll_goal;
            self.apply_scroll_pull(scroll_shown(self.scroll_pull), now, window, cx);
        }
        cx.notify();
    }

    /// Lleva `scroll_pull` hacia `scroll_goal` (la rueda del mouse), suave.
    /// Corre en cada cuadro de `render`, al ritmo de la pantalla: en el sondeo
    /// (`tick`) los temporizadores de Windows lo dejaban a 30-60 cuadros
    /// disparejos. Devuelve si sigue en camino.
    fn ease_scroll(&mut self, now: Instant, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let dt = now.duration_since(self.scroll_eased_at).as_secs_f32().min(0.05);
        self.scroll_eased_at = now;
        if !self.scroll_scrub || self.scroll_pull == self.scroll_goal {
            return false;
        }
        let gap = self.scroll_goal - self.scroll_pull;
        let step = dt / WHEEL_STOP_S;
        self.scroll_pull = if gap.abs() <= step { self.scroll_goal } else { self.scroll_pull + step * gap.signum() };
        self.apply_scroll_pull(scroll_shown(self.scroll_pull), now, window, cx);
        true
    }

    /// Lo que muestra el despliegue del scroll en `pull`: el vistazo hasta 1,
    /// el panel de 1 a 2.
    fn apply_scroll_pull(&mut self, pull: f32, now: Instant, window: &mut Window, cx: &mut Context<Self>) {
        // Volviendo con el mismo gesto: al llegar a 1 el panel de Ahora suena
        // ya tiene la forma del vistazo, así que se cierra ahí y el gesto sigue
        // cerrando el vistazo. Antes se quedaba en 1 hasta soltar los dedos.
        if pull < 1.0 && self.panel_open && self.notch_tool == NotchTool::Media {
            self.panel_time = 0.0;
            self.close_panel(false, cx);
        }
        if pull <= 1.0 && !self.panel_open {
            self.media_peek_follow(pull, now);
        } else {
            // El vistazo queda abajo mientras el notch crece desde él (o
            // vuelve a él): es el mismo bloque que se transforma en el panel.
            if self.notch_tool == NotchTool::Media || !self.panel_open {
                self.media_peek_follow(1.0, now);
            }
            if !self.panel_open {
                // Puede venir de `render`: abrir el notch (foco, paneles) va después.
                cx.defer_in(window, |pill, window, cx| {
                    if !pill.panel_open {
                        pill.open_notch(NotchTool::Media, window, cx);
                    }
                });
            }
            self.panel_scrolled = true;
            self.panel_time = (pull - 1.0) * NOTCH_OPEN_MS;
        }
    }

    /// Termina el despliegue del scroll hacia donde iba el último movimiento
    /// (un gesto rápido que recorrió poco igual llega). Si apenas se movió,
    /// vuelve a donde estaba.
    fn settle_scroll(&mut self, now: Instant, cx: &mut Context<Self>) {
        if !self.scroll_scrub {
            return;
        }
        self.scroll_scrub = false;
        // La rueda puede no haber llegado: se acomoda desde donde iba.
        self.scroll_pull = self.scroll_goal;
        let moved = self.scroll_pull - self.scroll_from;
        let target = if moved.abs() < SCROLL_NUDGE {
            self.scroll_from.round()
        } else if self.scroll_dir > 0.0 {
            self.scroll_pull.ceil()
        } else {
            self.scroll_pull.floor()
        };
        if self.panel_open {
            // El tick sigue el reloj del panel desde donde quedó.
            if target < 2.0 {
                self.close_panel(true, cx);
            }
        } else {
            self.media_peek_settle(target >= 1.0, now);
        }
        cx.notify();
    }

    /// Mueve la pill con el cursor. Devuelve si hay arrastre en curso.
    fn follow_drag(&mut self, now: Instant) -> bool {
        let Some(cursor) = self
            .overlay
            .as_ref()
            .and_then(|overlay| overlay.cursor(self.scale_factor))
        else {
            return false;
        };
        let Some(press) = self.press.as_mut() else {
            return false;
        };
        if !press.dragging {
            if distance(cursor, press.cursor) < DRAG_THRESHOLD {
                return false;
            }
            press.dragging = true;
            // Se movió: el gesto es arrastre de la pill, no presión larga.
            self.hold = None;
            self.wheel_target_open = false;
            self.wheel_time = (self.wheel_time - self.wheel_bloom).max(0.0);
            self.wheel_bloom = 0.0;
            self.wheel_leaving = None;
            self.strip.set(0.0, now);
        }

        match self.home {
            Home::Docked { edge, .. } => {
                if edge.depth_of(&self.work, cursor) > geometry::UNDOCK_DISTANCE {
                    // Se suelta del borde: pasa a ser gota bajo el cursor.
                    self.home = Home::Floating { center: cursor };
                    press.cursor = cursor;
                    press.anchor = cursor;
                } else {
                    let along =
                        press.anchor.0 + edge.along_of(cursor) - edge.along_of(press.cursor);
                    // Cerca del notch de la cámara se imanta a él y se funde.
                    let along = geometry::clamp_along(edge, &self.work_full, along, TAB_LENGTH);
                    self.home = snap_home(Home::Docked { edge, along }, self.notch.as_ref());
                    self.sync_work();
                }
            }
            Home::Floating { .. } => {
                let center = (
                    press.anchor.0 + cursor.0 - press.cursor.0,
                    press.anchor.1 + cursor.1 - press.cursor.1,
                );
                let disc =
                    Rect::centered(center, DISC_R * 2.0, DISC_R * 2.0).clamped_into(&self.monitor);
                self.home = Home::Floating {
                    center: disc.center(),
                };
            }
        }
        true
    }

    /// Al soltar: cerca de un borde acoplable se pega con el aplastón; si no,
    /// queda flotando donde cayó.
    fn settle(&mut self, now: Instant) {
        if let Home::Floating { center } = self.home {
            let disc = Rect::centered(center, DISC_R * 2.0, DISC_R * 2.0);
            debug(|| {
                format!(
                    "settle disco={disc:?} trabajo={:?} acoplables={:?}",
                    self.work, self.dockable
                )
            });
            if let Some(edge) = geometry::dock_candidate(&self.work_full, &disc, &self.dockable) {
                let along = geometry::dock_along(edge, &self.work_full, center, TAB_LENGTH);
                self.home = snap_home(Home::Docked { edge, along }, self.notch.as_ref());
                self.seat_started = Some(now);
                self.sync_work();
            }
        }
        save_home(&self.home, &self.work_full, self.screen.as_ref().map(|(screen, _, _)| screen));
    }

    fn dragging(&self) -> bool {
        self.press.as_ref().is_some_and(|press| press.dragging)
    }

    /// Sigue al monitor: si se arrastra la pill a otro, la ventana se va con
    /// ella; y si el monitor cambia de resolución, escala o barra de tareas,
    /// rehace la geometría. GPUI ya escala el dibujo con el monitor (100 %,
    /// 125 %…), así que la pill se ve del mismo tamaño que el resto de
    /// Windows en cada pantalla.
    /// Con notch, hasta dónde llegan los menús de la app activa: fundida y
    /// sin molestar, los ojos van a la izquierda si no los tapan
    /// (`quiet_eyes_left`).
    fn refresh_menus(&mut self, now: Instant) {
        // Solo sirven para los ojos de «sin molestar» (`quiet_eyes_left`).
        if self.notch.is_none() || !self.tab_size.quiet {
            self.menus_seen = None;
            return;
        }
        // Leer los menús por Accesibilidad cuesta: solo al cambiar la app de
        // adelante y, por si cambian sus menús, cada tanto.
        let changes = win::app_menus_changes();
        if !menus_due(self.menus_seen, changes, now.duration_since(self.menus_checked)) {
            return;
        }
        self.menus_seen = Some(changes);
        self.menus_checked = now;
        let (Some(overlay), Some((screen, _, _))) = (self.overlay.as_ref(), self.screen.as_ref()) else {
            return;
        };
        let end = win::app_menus(screen)
            .and_then(|menus| overlay.to_logical(&menus, self.scale_factor))
            .map(|menus| menus.right());
        if end != self.menus_end {
            // Para revisar con un notch de verdad: dónde terminan los menús de
            // la app activa (`None`: no se sabe, crece desde el notch).
            match end {
                Some(end) => tracing::info!(fin = end, notch_x = self.notch.map(|n| n.x), "menús de la app activa"),
                None => tracing::info!("menús de la app activa: no se saben (sin Accesibilidad o la app no los expone)"),
            }
        }
        self.menus_end = end;
    }

    fn refresh_screen(&mut self, now: Instant, window: &Window) {
        let dragging = self.dragging();
        if !dragging && self.span.is_none() && !self.summon_pending && !self.menu_pending && now.duration_since(self.screen_checked) < SCREEN_POLL {
            return;
        }
        self.screen_checked = now;
        let Some(overlay) = self.overlay.as_ref() else {
            return;
        };
        // Con la mira (o su foto) en camino, la geometría de la ventana es de la mira:
        // moverla o estirarla desde acá se veía como si el mouse arrastrara la
        // interfaz (y desarmaba la foto congelada).
        if self.capture.is_some() || self.capture_pending {
            return;
        }
        // Estirada para la mira, la ventana no sigue al monitor; y volviendo,
        // hasta que llegue.
        match self.span {
            Some(capture::Span::Covering(_)) => return,
            // Volviendo a un monitor que ya no está (se desconectó con la mira
            // abierta): se deja de esperar.
            Some(capture::Span::Restoring(home)) if win::Screen::at_origin(home.left, home.top).is_none() => {
                self.span = None
            }
            Some(capture::Span::Restoring(home)) if !overlay.covers(&home) => return,
            Some(capture::Span::Restoring(_)) => self.span = None,
            None => {}
        }
        let Some(current) = overlay.screen() else {
            return;
        };
        // Se compara el monitor y no el área de trabajo: esa cambia sola (el
        // Dock que se esconde, la barra de menús de una app a pantalla
        // completa) y la llegada nunca se reconocía.
        let same = |a: Option<win::Screen>, b: &win::Screen| a.is_some_and(|a| a.monitor == b.monitor);
        if same(self.moving_to, &current) {
            self.moving_to = None;
        }
        if dragging {
            let target = overlay
                .screen_under_cursor()
                .filter(|s| s.monitor != current.monitor && !same(self.moving_to, s));
            if let Some(target) = target {
                overlay.move_to(&target);
                self.moving_to = Some(target);
            }
        } else if self.moving_to.is_none() && !self.summon_pending && !self.menu_mode && !self.panel_open && self.capture.is_none() {
            // Volvió a conectarse el monitor donde quedó la pill: vuelve a él.
            if let Some(saved) = saved_screen().filter(|saved| saved.monitor != current.monitor) {
                overlay.move_to(&saved);
                self.moving_to = Some(saved);
                self.restore_home = true;
                return;
            }
        }
        let scale_factor = window.scale_factor();
        let key = (current, scale_factor, overlay.origin());
        if self.screen == Some(key) {
            return;
        }
        let Some((monitor, work, dockable, notch)) = screen_geometry(overlay, scale_factor) else {
            return;
        };
        // Otra resolución en el mismo monitor: la ventana vuelve a cubrirlo.
        if !dragging && self.moving_to.is_none() {
            overlay.move_to(&current);
        }
        debug(|| format!("pantalla {current:?} escala={scale_factor} trabajo={work:?}"));
        let cursor = overlay.cursor(scale_factor);
        let old_work = self.work_full;
        // Mismo monitor y escala: solo cambió el área de trabajo. La pill se
        // queda donde está en vez de re-mapearse (saltaba unos píxeles).
        let same_place = self
            .screen
            .as_ref()
            .is_some_and(|(screen, scale, _)| screen.monitor == current.monitor && *scale == scale_factor);
        self.screen = Some(key);
        self.scale_factor = scale_factor;
        self.monitor = monitor;
        self.work_full = work;
        self.dockable = dockable;
        if notch.map(|(rect, _)| rect) != self.notch {
            log_notch(notch);
        }
        self.notch = notch.map(|(rect, _)| rect);
        self.fake_notch = notch.is_some_and(|(_, fake)| fake);

        if let (Some(press), Some(cursor)) = (self.press.as_mut().filter(|p| p.dragging), cursor) {
            // Llegó a otro monitor arrastrándose: sigue como gota bajo el
            // cursor, ya en las coordenadas de la ventana nueva.
            self.home = Home::Floating { center: cursor };
            press.cursor = cursor;
            press.anchor = cursor;
        } else if std::mem::take(&mut self.summon_pending) {
            // «Traer pill» llegó al monitor del cursor.
            if let Some(cursor) = cursor {
                self.place_disc_at(cursor);
            }
        } else if std::mem::take(&mut self.restore_home) {
            self.home = load_home(&self.work_full, &self.dockable)
                .unwrap_or_else(|| default_home(&self.work_full, self.notch.as_ref()));
        } else if same_place {
        } else {
            self.home = parse_home(&home_line(&self.home, &old_work), &self.work_full, &self.dockable)
                .unwrap_or_else(|| default_home(&self.work_full, self.notch.as_ref()));
        }
        if self.press.as_ref().is_none_or(|press| !press.dragging) {
            self.home = snap_home(self.home, self.notch.as_ref());
        }
        self.sync_work();
        self.sync_menu_spot();
    }

    /// Donde el usuario dejó la pill en este monitor, o su lugar por defecto.
    pub(crate) fn saved_home(&self) -> Home {
        let home = load_home(&self.work_full, &self.dockable)
            .unwrap_or_else(|| default_home(&self.work_full, self.notch.as_ref()));
        snap_home(home, self.notch.as_ref())
    }

    // --- Sondeo -------------------------------------------------------------

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.ticks += 1;
        // Antes de cualquier salida temprana: con la Pizarra abierta también.
        crate::release::drain(cx);
        self.take_dictation_request(cx);
        // El Pomodoro corre aunque haya una herramienta abierta.
        self.sync_pomodoro(now, cx);
        crate::freeze_watch::beat();
        self.refresh_screen(now, window);
        self.refresh_menus(now);
        self.sync_work();
        // Cada ~medio segundo: que ninguna ventana normal haya quedado encima.
        if self.ticks.is_multiple_of(30) && self.overlay.as_ref().is_some_and(|overlay| overlay.keep_topmost()) {
            debug(|| "la ventana había salido de «siempre visible»: vuelve arriba".into());
            // El vidrio quedó abajo con ella: escondido, el próximo cuadro lo
            // pone de nuevo justo debajo de la pill.
            if let Some(glass) = self.glass.as_mut() {
                glass.hide();
            }
            cx.notify();
        }
        // Con una foto por tomar la pill se recoge: el cursor quieto sobre el
        // notch no la vuelve a abrir (saldría abierta en la foto).
        let cursor = self
            .overlay
            .as_ref()
            .filter(|_| !self.capture_pending)
            .and_then(|overlay| overlay.cursor(self.scale_factor));
        let cursor = self.demo_cursor(now).or(cursor);
        let moved = cursor != self.cursor;
        self.cursor = cursor;
        self.look_around(moved, now, cx);
        self.update_quiet_eyes(now);
        #[cfg(target_os = "macos")]
        self.feed_mouse_move(moved, window, cx);

        // Los atajos globales (llegan desde su propio hilo).
        while let Ok(action) = self.hotkeys.try_recv() {
            self.run_hotkey(action, window, cx);
        }
        self.poll_screen_recording(cx);
        // La pantalla que comparte el celular, en su ventana (o el video de prueba).
        for link in phone_screen::take_incoming() {
            if let Err(error) = phone_screen::open_window(link, cx) {
                tracing::warn!(%error, "no se pudo abrir la pantalla del celular");
            }
        }
        // La cámara que comparte el celular, en su ventana (o el video de prueba).
        for link in phone_camera::take_incoming() {
            if let Err(error) = phone_camera::open_window(link, cx) {
                tracing::warn!(%error, "no se pudo abrir la cámara del celular");
            }
        }
        // Otro computador pide vincularse: su código se muestra grande en el
        // notch, en Computadores (Ajustes también lo muestra si está abierto).
        if computers::take_pair_code() {
            self.open_computers(window, cx);
        }
        // Un equipo vinculado pide ver esta pantalla: se abre Computadores
        // para responder el pedido.
        if computers::take_screen_ask() {
            self.open_computers(window, cx);
        }
        // Otro equipo quiere pasar sus datos: igual, para contestar.
        if migrate::take_ask() {
            self.open_computers(window, cx);
        }
        // Entraron datos (un traspaso o una copia): reuniones, textos y apariencia se releen.
        if migrate::take_imported() {
            self.studio.update(cx, |studio, cx| {
                studio.refresh_recent();
                cx.notify();
            });
            cx.defer(|cx| meetings::reload_if_open(cx));
            self.snippets.update(cx, |_, cx| cx.notify());
            theme::mark_changed();
            // La tira que llegó: si no, la de memoria pisaría `tools.json` al próximo cambio.
            self.show_layout(pill_tools::load(), cx);
        }
        // Llegaron archivos arrastrados al borde: se abre Computadores con la
        // entrada nueva resaltada. No interrumpe una herramienta fijada o que
        // retiene el notch (ahí basta el aviso del tab y la lista).
        if computers::take_files_received() && !self.panel_pinned(cx) {
            self.open_computers(window, cx);
        }
        // Lo que pasa otro equipo vuela hacia la pill (`file_fly.rs`): es el
        // aviso visual también para lo copiado, que no abre el notch. El
        // destino es la posición real de la marca.
        if computers::take_fly_new() {
            let dest = self.fly_dest(now);
            cx.defer(move |cx| file_fly::sync(cx, dest));
        }
        // Computadores en el tab: dónde anda el cursor y los avisos cortos.
        // Se lee en cada tick (barato): el cruce se ve en el tick en que
        // llega, sin esperar al sondeo de abajo.
        let tab = computers::tab_status();
        if tab != self.kvm_tab {
            self.kvm_tab = tab;
            cx.notify();
        }
        // El escudo del borde (macOS): con un arrastre armado en el borde, su
        // ventana recibe el soltar como copia y Finder no mueve los archivos.
        #[cfg(target_os = "macos")]
        if computers::drag_hint_now().is_some() {
            cx.defer(|cx| edge_drop::sync(cx));
        }
        if self.ticks.is_multiple_of(6) {
            // El momento del cruce: el overlay se sincroniza solo si algo cambió.
            if computers::take_cross_dirty() {
                cx.defer(|cx| cross_overlay::sync(cx));
            }
            // Cierra lo que ya terminó y, con `PILL_CROSS_DEMO=1`, repite cruces de ejemplo.
            cx.defer(|cx| cross_overlay::tick(cx));
            // El escudo del borde: se desarma con gracia o se cierra sin señales.
            #[cfg(target_os = "macos")]
            cx.defer(|cx| edge_drop::tick(cx));
            // Las teclas del atajo y lo que el sistema no deja, mientras se usa otro equipo.
            cx.defer(|cx| key_hud::tick(cx));
            // El puente del celular: refresca la distribución del teclado
            // (hilo principal, en Mac) y reconcilia su rectángulo en kvm.
            cx.defer(|_| phone_cursor::tick());
            // El vuelo del archivo recibido: cierra lo que ya aterrizó y, con
            // `PILL_FLY_DEMO=1`, repite vuelos de ejemplo con el destino real.
            cx.defer(|cx| file_fly::tick(cx));
            if std::env::var_os("PILL_FLY_DEMO").is_some() {
                let dest = self.fly_dest(now);
                cx.defer(move |cx| file_fly::demo(cx, dest));
            }
        }
        while let Ok(command) = self.phone.try_recv() {
            match command {
                phone::Command::StopRecording => self.studio.update(cx, |studio, cx| {
                    if studio.recording() {
                        studio.toggle_recording(cx);
                    }
                }),
                // Texto del celular para un agente sin consola: si es una conversación de
                // Atic Code, va a su chat.
                phone::Command::Prompt { device, session, text, images, steer } => {
                    let links = crate::code::link::chat_links(cx);
                    match crate::code::link::link_for(&links, &session).map(|link| link.key.clone()) {
                        Some(key) => {
                            crate::code::link::send_from_phone(cx, &key, &text, images, steer, phone::report_error(device, session));
                        }
                        // Con imágenes llega aquí antes de probar la consola: el
                        // texto va a ella y las imágenes se pierden.
                        None if !images.is_empty() && !text.trim().is_empty() => {
                            tracing::warn!(%session, imagenes = images.len(), "celular: imágenes para un agente sin conversación de Atic Code; va solo el texto");
                            std::thread::spawn(move || {
                                if let Err(error) = crate::agent_prompts::type_text(&session, &text) {
                                    tracing::warn!(%session, %error, "celular: el agente no tiene consola ni conversación abierta");
                                }
                            });
                        }
                        // Una conversación guardada (cerrada): se retoma en Atic Code y le llega ahí.
                        None => match phone::historic(&session) {
                            Some((workspace, title)) => {
                                self.open_code_behind(cx);
                                let done = phone::report_error(device, session.clone());
                                crate::code::link::resume_from_phone(cx, workspace, session, title, text, images, done);
                            }
                            None => {
                                tracing::warn!(%session, "celular: el agente no tiene consola ni conversación abierta");
                                phone::reply_error(&device, Some(session), crate::i18n::t("pill.phone.code.noChat").into());
                            }
                        },
                    }
                }
                phone::Command::AgentAction { session, action } => {
                    let links = crate::code::link::chat_links(cx);
                    let key = crate::code::link::link_for(&links, &session).map(|link| link.key.clone());
                    match (action, key) {
                        (atic_sync::AgentAction::Accept, _) => self.agents.update(cx, |panel, cx| panel.accept_session(&session, cx)),
                        // Como «Ver» en la bandeja: la conversación al frente.
                        (atic_sync::AgentAction::Open, Some(key)) => {
                            self.open_code(cx);
                            match self.code {
                                Some(handle) => {
                                    let _ = handle.update(cx, |view, window, cx| view.select_chat(key, window, cx));
                                }
                                // `Atic Code.app`: la conversación se abre allá.
                                None => {
                                    crate::code::link::select_remote(&key);
                                }
                            }
                        }
                        (atic_sync::AgentAction::Stop, Some(key)) => {
                            crate::code::link::interrupt(cx, &key);
                        }
                        // De consola: su terminal al frente, como «Ver» en la bandeja.
                        (atic_sync::AgentAction::Open, None) => {
                            if !self.agents.update(cx, |panel, cx| panel.focus_session_terminal(&session, cx)) {
                                tracing::warn!(%session, "celular: el agente no está en el notch");
                            }
                        }
                        // Una consola no se detiene desde aquí (el celular no lo ofrece: `chat`).
                        (atic_sync::AgentAction::Stop, None) => tracing::warn!(%session, "celular: detener un agente sin conversación de Atic Code"),
                    }
                }
                phone::Command::OpenUrl(url) => cx.open_url(&url),
                phone::Command::Code { device, request } => self.serve_phone_code(device, request, cx),
            }
        }
        while let Ok(command) = self.tray_icon.try_recv() {
            self.run_tray_command(command, window, cx);
        }
        self.menu_tick(window, cx);

        // Con la mira, la pizarra o el flip abiertos la ventana recibe todo;
        // lo demás espera.
        if self.capture.is_some() || self.board.is_some() || self.flip.is_some() || self.color.is_some() {
            self.calm = false;
            // La captura desplazable deja pasar la rueda a la página, salvo sobre su barra.
            let passthrough = self.capture_passes_mouse(cx);
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.set_passthrough(passthrough);
            }
            return;
        }

        // La presión larga sobre una ficha abre el editor de los niveles. El
        // plazo corre en cada cuadro: si la pill se movió, `hold` ya está en
        // `None` y esto no hace nada.
        if let Some((PressTarget::Tool(slot), since)) = self.hold {
            let elapsed = now.duration_since(since).as_secs_f32() * 1000.0;
            let still = self.press.as_ref().is_some_and(|press| !press.dragging);
            if elapsed >= STRIP_HOLD_MS && still {
                self.hold = None;
                self.press = None;
                debug(|| format!("presión larga → {}", slot.label()));
                self.run_slot(StripId::Customize, window, cx);
            }
        }

        self.fly(now, window, cx);
        self.sync_work();
        self.sync_face_side(now);

        // Respaldo por si GPUI no ve el `mouse up` (llegó a otra ventana).
        if (self.press.is_some()
            || self.peek_press.is_some()
            || self.tray.press.is_some()
            || self.edit_grabbing())
            && !win::left_button_down()
        {
            self.release(window, cx);
        }
        self.follow_notch_drag(cursor, now, cx);
        self.follow_resize(cursor, cx);
        // Editando el notch cerrado, nada responde al pasar el cursor: ni la
        // tira, ni los vistazos, ni la carátula. Se hace clic o se arrastra.
        let edit_cursor = cursor;
        let pointer = cursor.filter(|_| self.resizing.is_none());
        // Sin notch nada del tab responde al cursor; el panel y el estante sí.
        let cursor = pointer.filter(|_| !self.menu_mode);
        if let (Some((PeekHit::Row(row), origin)), Some(c)) = (self.peek_press, cursor) {
            if distance(c, origin) >= PEEK_DRAG {
                self.peek_press = None;
                if let Some(entry) = self.peek_entries.get(row).cloned() {
                    self.peek.set(0.0, now);
                    self.close_clipboard_page(now, cx);
                    self.start_drag(entry, cx);
                }
            }
        }

        let shortcut_down = self.dict_watch.wheel_down();
        if shortcut_down && !self.shortcut_was_down {
            if self.menu_mode {
                self.toggle_menu_panel(window, cx);
            } else {
                self.toggle_wheel(WheelOpener::Shortcut);
            }
        }
        self.shortcut_was_down = shortcut_down;

        let dragging = self.dragging();
        let docked = matches!(self.home, Home::Docked { .. });
        let over_pill = cursor.is_some_and(|c| self.over_pill(c, now, 0.0));

        // Tab acoplado: la tira se abre al pasar el cursor. Con algo sonando,
        // la carátula y la onda abren Ahora suena, y si la tira se abriera
        // encima no se podrían tocar: ahí no abre. Ya abierta, se queda
        // mientras el cursor siga en la pill.
        //
        // Se mira `over_art` y no si hay algo sonando: con la carátula aún
        // entrando, o con el reloj de grabación en su lugar, nadie más toma
        // el hover y el tab quedaba muerto salvo en la marca.
        let notch_busy = docked && self.panel_visible();
        let over_live = cursor.is_some_and(|c| self.over_art(c, now));
        let over_mark = cursor.is_some_and(|c| self.over_mark(c, now));
        // Los contadores y las filas del vistazo de la bandeja son atajos: no
        // abren la tira (que ensancharía el notch bajo el botón que se pulsa).
        let over_tray = cursor.is_some_and(|c| {
            self.tray_chip_at(c, now).is_some()
                || self.tray_over(c, now)
                || self.over_hang(c, now)
                || self.over_dict(c, now)
        });
        // Los atajos solo impiden *abrir* la tira: ya abierta, se queda. Si
        // no, bajar al aviso de la bandeja (bajo el uso de los agentes) la
        // cerraba, y con ella el vistazo de uso. La marca gana siempre: el
        // hit de los contadores (con su margen) le comía el borde.
        let may_open = self.strip.target() == 1.0 || over_mark || (!over_live && !over_tray);
        let strip_block = (docked && over_pill && self.strip.target() != 1.0)
            .then(|| {
                if dragging {
                    Some("arrastrando")
                } else if notch_busy {
                    Some("panel abierto")
                } else if !may_open && over_live {
                    Some("carátula (abre Ahora suena)")
                } else if !may_open {
                    Some("bandeja / letra / dictado")
                } else {
                    None
                }
            })
            .flatten();
        if strip_block != self.strip_block {
            self.strip_block = strip_block;
            if let Some(reason) = strip_block {
                debug(|| format!("hover en el tab sin abrir la tira: {reason}"));
            }
        }
        if docked && over_pill && !dragging && !notch_busy && may_open && self.resizing.is_none() {
            onboarding::tour(onboarding::Tour::Strip);
            self.strip.set(1.0, now);
            self.strip_leave_at = None;
        } else if self.strip.target() == 1.0 {
            let since = *self.strip_leave_at.get_or_insert(now);
            if !docked
                || dragging
                || notch_busy
                || now.duration_since(since) >= STRIP_LEAVE_GRACE
            {
                self.strip.set(0.0, now);
                self.strip_leave_at = None;
            }
        }

        // Gota flotante: la rueda se abre tras 180 ms con el cursor encima.
        // No mientras vuela ni con el notch abierto.
        let quiet = self.flight.is_none() && !self.panel_visible();
        if !docked && over_pill && !dragging && self.press.is_none() && quiet {
            let since = *self.hover_since.get_or_insert(now);
            if !self.wheel_target_open && now.duration_since(since) >= WHEEL_HOVER_DELAY {
                self.open_wheel(WheelOpener::Hover);
            }
        } else {
            self.hover_since = None;
        }

        let strip_slots = self.strip_slots();
        let strip_hovered = cursor
            .and_then(|c| self.strip_slot_at(c, now))
            .map(|(index, _)| index);
        let strip_tool = strip_hovered.and_then(|index| strip_slots[index].tool());

        // El vistazo: tras `PEEK_DELAY` sobre Clipboard; se queda mientras el
        // cursor esté en él o en la herramienta, y otra herramienta lo cierra.
        if self.peek.target() == 1.0 || strip_tool == Some(CLIPBOARD_TOOL) || self.tool_peek_owner().is_some() {
            self.peek_entries = self.panel.read(cx).recent(PEEK_COUNT);
        }
        // El Portapapeles baja ahora como página del carrusel de vistazos
        // (`peeks.rs`): este vistazo propio ya no se abre al pasar el cursor.
        let on_tool = false;
        let on_peek = cursor.is_some_and(|c| {
            self.peek_rect(now)
                .is_some_and(|rect| rect.contains(c, 4.0))
        });
        if on_tool {
            let since = *self.peek_hover_since.get_or_insert(now);
            // Con otro vistazo abierto, el relevo es rápido (`peeks.rs`).
            let wait = if self.other_peek_open(peeks::PeekKind::Clipboard) {
                peeks::SWITCH_DELAY
            } else {
                PEEK_DELAY
            };
            if now.duration_since(since) >= wait && self.peek.target() != 1.0 {
                // Si todavía se ve (volviste a mitad del cierre), las filas
                // siguen donde iban: no vuelven a entrar en cascada.
                if self.peek.value(now) <= 0.01 {
                    self.peek_shown_at = now;
                }
                self.peek.set(1.0, now);
                self.hand_off_peeks(peeks::PeekKind::Clipboard, now);
            }
        } else {
            self.peek_hover_since = None;
        }
        if self.peek.target() == 1.0 {
            // Sobre otra herramienta con vistazo se espera el relevo; sobre
            // una sin vistazo, el margen de siempre.
            let relay_to = strip_tool.is_some_and(|tool| tool != CLIPBOARD_TOOL && peeks::any_peek(tool));
            if self.panel_visible() || !docked || self.dictation_shown() {
                self.peek.set(0.0, now);
            } else if on_tool || on_peek || relay_to || self.peek_press.is_some() {
                self.peek_leave_at = None;
            } else {
                let since = *self.peek_leave_at.get_or_insert(now);
                if now.duration_since(since) >= PEEK_GRACE {
                    self.peek.set(0.0, now);
                    self.peek_leave_at = None;
                }
            }
        }
        self.update_usage_peek(now, cursor, strip_tool, docked);
        // Apretada la cara, sin vistazo.
        let on_face = self.press.is_none() && cursor.is_some_and(|c| self.over_face(c, now));
        // La rueda no avisa cuando se suelta: tras una pausa, el despliegue
        // del scroll se acomoda solo.
        // Respaldo del cierre al perder el foco: si la pill no llegó a
        // activarse (Windows no siempre se lo permite), ese aviso no llega y el
        // notch quedaba abierto. Un clic fuera de él lo cierra igual.
        let down = win::left_button_down();
        if down && !self.button_was_down && self.panel_open && !self.panel_pinned(cx) {
            let inside = pointer.is_some_and(|c| {
                self.over_pill(c, now, 0.0)
                    || self.panel_shape(now).is_some_and(|shape| shape.rect.contains(c, 0.0))
                    || (self.menu_mode && (self.over_menu_icon(c) || self.tool_peek_over(c, now)))
            });
            if !inside {
                self.close_panel(false, cx);
            }
        }
        self.button_was_down = down;
        let idle = if self.scroll_released { SCROLL_IDLE_RELEASED } else { SCROLL_IDLE };
        // Con la rueda, recién cuando el despliegue llegó a donde iba.
        if now.duration_since(self.scroll_last) > idle && self.scroll_pull == self.scroll_goal {
            self.settle_scroll(now, cx);
            self.scroll_released = false;
        }
        // El panel que llevó el scroll ya llegó a un extremo: la próxima vez
        // se abre como siempre. Recién abierto desde un vistazo va en 0 y
        // abierto: no es un extremo, todavía tiene que crecer.
        if self.panel_scrolled
            && !self.scroll_scrub
            && ((!self.panel_open && self.panel_time <= 0.0) || (self.panel_open && self.panel_time >= NOTCH_OPEN_MS))
        {
            self.panel_scrolled = false;
        }
        // La carátula del tab en reposo baja los controles de Ahora suena, y
        // la letra que cuelga también, pero solo si ya estaba ahí cuando
        // llegó el cursor: si bajó bajo un cursor quieto (al recogerse la
        // tira), abrirlo sería un salto que nadie pidió.
        let on_hang = cursor.is_some_and(|c| self.over_hang(c, now));
        match (on_hang, self.hang_entry) {
            (true, None) => self.hang_entry = Some(self.hang_amount(now) >= 0.99),
            (false, _) => self.hang_entry = None,
            _ => {}
        }
        // Toda la letra cuenta, también lo que queda fuera de la forma del tab.
        let on_art = self.press.is_none()
            && self.strip.target() != 1.0
            && (!on_hang || self.hang_entry == Some(true))
            && (on_hang || cursor.is_some_and(|c| self.over_art(c, now)));
        // Sin notch, las herramientas del inicio abierto bajan su vistazo al
        // lado de la tarjeta (`menu_mode.rs`).
        if self.menu_mode {
            let tool = self.menu_peek_tool(pointer, now, cx);
            self.update_tool_peek(now, pointer, tool, false, false, docked, cx);
        } else {
            self.update_tool_peek(now, cursor, strip_tool, on_face, on_art, docked, cx);
        }
        self.update_block(now);
        if self.demo_peek_until.is_some_and(|until| now < until) && docked {
            self.peek_entries = self.panel.read(cx).recent(PEEK_COUNT);
            self.strip.set(1.0, now);
            self.peek.set(1.0, now);
        }
        let rows = self.peek_entries.len().max(1) as f32;
        if self.peek.value(now) <= 0.01 {
            self.peek_rows.snap(rows);
        } else {
            self.peek_rows.set(rows, now);
        }
        self.peek_hovered = cursor.and_then(|c| self.peek_hit(c, now));
        self.tray_tick(now, cursor, cx);
        self.sync_update_mark(now, cx);
        let wheel_hovered = if self.wheel_fully_open() {
            cursor.and_then(|c| self.wheel_target_at(c, now)).flatten()
        } else {
            None
        };
        // La herramienta del vistazo que se ve queda encendida en la tira:
        // en el carrusel, la luz pasa de una a otra con la página.
        let peeking = self.tool_peek_owner();
        for index in 0..pill_tools::STRIP_MAX {
            let shown = peeking.is_some() && strip_slots.get(index).and_then(|slot| slot.tool()) == peeking;
            let strip_on = if strip_hovered == Some(index) || shown {
                1.0
            } else {
                0.0
            };
            let wheel_on = if wheel_hovered == Some(index) {
                1.0
            } else {
                0.0
            };
            self.strip_hover[index].set(strip_on, now);
            self.wheel_hover[index].set(wheel_on, now);
        }
        let face_on = if cursor.is_some_and(|c| self.over_face(c, now)) { 1.0 } else { 0.0 };
        self.face_hover.set(face_on, now);

        let grace = match self.wheel_opener {
            WheelOpener::Click => Some(WHEEL_CLICK_GRACE),
            WheelOpener::Hover => Some(WHEEL_HOVER_GRACE),
            WheelOpener::Shortcut => None,
        };
        if let (true, Some(grace)) = (self.wheel_target_open, grace) {
            let near = cursor.is_some_and(|c| {
                self.wheel_near(c, now) || self.over_pill(c, now, 0.0)
            });
            if near {
                self.wheel_leave_at = None;
            } else {
                let since = *self.wheel_leave_at.get_or_insert(now);
                if now.duration_since(since) >= grace {
                    self.close_wheel();
                }
            }
        }

        let over_shelf = self.shelf_tick(pointer, cx);
        let interactive = self.press.is_some()
            || over_shelf
            || self.edit_grabbing()
            || edit_cursor.is_some_and(|c| {
                self.resizing.is_some() && (self.over_pill(c, now, tab_size::HANDLE + 4.0) || self.over_edit(c, now))
            })
            || cursor.is_some_and(|c| {
                self.over_pill(c, now, 6.0)
                    // Arrastrando un archivo hacia la pill: la ventana tiene que recibirlo.
                    || (win::left_button_down() && self.over_pill(c, now, DROP_MARGIN))
                    || (self.wheel_target_open && self.wheel_near(c, now))
            })
            || pointer.is_some_and(|c| {
                (self.panel_open && self.over_panel(c, now, 6.0))
                    || (self.menu_mode && self.tool_peek_over(c, now))
                    // El cartel del tour, para que su «Saltar tutorial» se pueda tocar.
                    || onboarding::over_coach(c)
            });
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_passthrough(!interactive);
        }

        // Lo que suena: el tab se alarga con la carátula y la onda. Solo
        // acoplado arriba, con el notch cerrado.
        let track = self.media.track();
        let playing = track.as_ref().is_some_and(|t| t.playing);
        if track.is_some() {
            self.track_gone_since = None;
        } else {
            self.track_gone_since.get_or_insert(now);
        }
        let gone = self
            .track_gone_since
            .is_some_and(|at| now.duration_since(at) >= TRACK_GONE_GRACE);
        if playing || gone {
            self.paused_since = None;
        } else if track.is_some() && self.paused_since.is_none() {
            self.paused_since = Some(now);
        }
        let paused = self.paused_since.is_some_and(|at| now.duration_since(at) < PAUSED_ART_FOR);
        self.music_playing = playing;
        // Ahora suena a la vista (el panel o su vistazo): play/pausa cambia de
        // forma con resorte; si no, salta (`media::sync_play_shape`). En
        // Expressive, con el panel abierto y sonando, su onda del progreso pide
        // ~30 cuadros por segundo, como la del tab.
        let media_panel_shown = self.panel_visible() && self.notch_tool == NotchTool::Media;
        media::sync_play_shape(playing, media_panel_shown || self.tool_peek_media_amount(now) > 0.01, now);
        let media_wave = media_panel_shown && playing && !self.reduced_motion && pill_look::content_scheme().is_some();
        // En cualquier borde y flotando; no con el notch abierto ni volando.
        // Cerrándose sí: vuelve directo a la carátula, la onda y la letra, en
        // vez de pasar por el tab vacío.
        let shown = (!self.panel_visible() || self.settling_to_rest())
            && self.flight.is_none()
            && !self.dragging();
        // Sin molestar, lo que suena no sale en el tab (al pasar el cursor, la
        // tira trae Ahora suena como siempre).
        let shown = shown && !self.menu_mode && !self.tab_size.quiet && self.rest_shows(tab_size::RestItem::Music);
        self.live.set(if (playing || paused) && shown { 1.0 } else { 0.0 }, now);
        // El reloj del tab (grabar, Pomodoro, Computadores): su presencia
        // anima el ancho de su ficha y el largo del tab a la par.
        self.clock.set(if self.left_clock().is_some() { 1.0 } else { 0.0 }, now);
        self.fit.set(self.fit_length(), now);
        self.update_dictation(now, cx);
        self.update_hang(now);
        // El mismo seguimiento por tiempo con el tick de la onda (dos pasos de 16 ms).
        let follow = if self.wave_only { 0.58 } else { 0.35 };
        self.level += (self.media.level() - self.level) * follow;
        // Dictando, la onda del micrófono también pide ~30 cuadros/s. Los
        // pulsos de avisos van aparte, a ~10 (`pulse_frame_due`).
        // En pausa la carátula queda quieta (sin barras): no pide cuadros;
        // aparecer y desaparecer los pide `advance`.
        let live_on = (self.live.value(now) > 0.01 && self.bars_shown())
            || media_wave
            || self.dict.value(now) > 0.01;

        // Fuera de las animaciones basta con ~20 cuadros/s para la respiración;
        // con la onda, ~30.
        // Lo que se mueve pide sus cuadros; esto solo refresca lo que cambia
        // sin animarse (relojes, contadores). En calma, una vez por segundo.
        let refresh_every = if self.calm { 20 } else { 3 };
        let moved = moved && self.moved_matters(now);
        // Lo que trabaja fuera de la pill y la cara dice «procesando»
        // (Reuniones transcribe o resume, un agente en su turno). Al terminar,
        // si Reuniones dejó un error, sin «hecho».
        let studio_busy = self.studio.read(cx).busy();
        let work_busy = studio_busy || self.agents.read(cx).agent_working();
        if self.look.work.0 && !work_busy {
            self.look.work.1 = self.studio.read(cx).notice().is_some_and(|(_, error)| error);
        }
        let work_changed = self.look.work.0 != work_busy;
        self.look.work.0 = work_busy;
        self.look.work_agents_only = !studio_busy;
        // Procesando, la cara recorre su secuencia a 15 cuadros/s (a 10 si es
        // solo un agente, que puede durar horas). Si la pill no se ve (sesión
        // bloqueada, pantalla apagada), no pide cuadros: al volver a verse,
        // el cuadro que toca ya está atrasado y se pide solo.
        let loading = work_changed
            || (self.look.loading_due(now) && self.overlay.as_ref().is_none_or(|overlay| overlay.on_screen()));
        if moved
            || loading
            || self.ticks.is_multiple_of(refresh_every)
            || (live_on && (self.wave_only || self.ticks.is_multiple_of(2)))
            || self.pulse_frame_due(now)
            || self.lyric_sweep_due(now)
            || (onboarding::wants_ticks() && self.ticks.is_multiple_of(2))
        {
            cx.notify();
            let since = *self.unrendered.0.get_or_insert(now);
            if !self.unrendered.1
                && now.duration_since(since) >= Duration::from_secs(3)
                && self.overlay.as_ref().is_some_and(|overlay| overlay.on_screen())
            {
                self.unrendered.1 = true;
                tracing::warn!("la pill se ve pero no se dibuja hace 3 s: lo de la pantalla es un cuadro viejo");
            }
        }
        let quiet = !dragging
            && self.press.is_none()
            && self.peek_press.is_none()
            && self.tray.press.is_none()
            && self.hold.is_none()
            && self.flight.is_none()
            && self.span.is_none()
            && !self.shelf_needs_frames(now)
            && !self.panel_visible()
            && !self.wheel_target_open
            && self.wheel_time == 0.0
            && self.peek.target() == 0.0
            && self.tool_peek_amount(now) == 0.0
            && !cursor.is_some_and(|c| self.over_pill(c, now, CALM_DISTANCE));
        self.calm = !live_on && quiet;
        self.wave_only = live_on && quiet;
    }

    /// Cada cuánto sondear: rápido con el cursor cerca o algo en marcha; si
    /// no, lento, para no gastar CPU ni batería en reposo. Lento sigue
    /// alcanzando a ver un atajo apretado (dura más de 50 ms).
    /// En macOS, una ventana que dejaba pasar el cursor (`set_passthrough`) no
    /// recibe movimientos al dejar de hacerlo hasta un clic o un scroll: el
    /// hover de los paneles (portapapeles, Agentes…) no aparecía. Se le pasa a
    /// GPUI el cursor que ya se lee en cada cuadro, después de este (dentro de
    /// él la pill está prestada y sus propios oyentes no podrían tomarla).
    ///
    /// Solo mientras a GPUI no le llegan movimientos de AppKit: si llegan, los
    /// que siguen en cola son más viejos que el cursor de este cuadro, y el
    /// mouse iba y volvía unos píxeles. En el borde de un botón el hover
    /// parpadeaba (los de las miniaturas del portapapeles, de 22 px).
    #[cfg(target_os = "macos")]
    fn feed_mouse_move(&mut self, moved: bool, window: &mut Window, cx: &mut Context<Self>) {
        let seen = window.mouse_position();
        let real_moves = self.mouse_seen.replace(seen).is_some_and(|before| before != seen);
        let Some((x, y)) = self.cursor else {
            return;
        };
        // Con el botón apretado, AppKit ya manda los arrastres de verdad; uno
        // falso sin botón cancelaba el arrastre de las filas (Clipboard).
        if !moved || real_moves || self.press.is_some() || win::left_button_down() || self.overlay.as_ref().is_none_or(|overlay| overlay.passes_through()) {
            return;
        }
        let position = point(px(x), px(y));
        self.mouse_seen = Some(position);
        window.defer(cx, move |window, cx| {
            // Si AppKit ya lo mandó, no se repite.
            if window.mouse_position() != position {
                let modifiers = window.modifiers();
                window.dispatch_event(gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent { position, pressed_button: None, modifiers }), cx);
            }
        });
    }

    fn tick_every(&self) -> Duration {
        if self.calm {
            TICK_CALM
        } else if self.wave_only {
            TICK_WAVE
        } else {
            TICK_ACTIVE
        }
    }

    /// Avanza el estado dependiente del tiempo. Devuelve si hay una animación
    /// en curso que necesite el siguiente cuadro.
    fn advance(&mut self, now: Instant) -> bool {
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        let dt_ms = dt * 1000.0;

        // M3 Expressive anima con resortes; Atic, con los `Tween` de siempre.
        anim::set_reduced_motion(self.reduced_motion);
        let expressive = appearance::current().pill == appearance::PillStyle::Expressive;
        if expressive != self.motion_expressive {
            self.restyle_motion(expressive, now);
        }

        let switching = match self.tool_switch {
            Some((_, at, _)) if now.duration_since(at).as_secs_f32() * 1000.0 < SWITCH_MS && self.panel_visible() => true,
            Some(_) => {
                self.tool_switch = None;
                false
            }
            None => false,
        };

        let dragging = self.follow_drag(now);
        let look_moving = self.advance_look(now);

        let wheel_end = self.wheel_bloom + wheel_open_ms(self.wheel_slots().len());
        let wheel_moving = if self.wheel_target_open {
            self.wheel_time = (self.wheel_time + dt_ms).min(wheel_end);
            self.wheel_time < wheel_end
        } else {
            self.wheel_time = (self.wheel_time - dt_ms * CLOSE_SPEED).max(0.0);
            self.wheel_time > 0.0
        };
        // Expressive: los resortes del menú FAB, que mantienen la rueda a la
        // vista mientras se recoge (`wheel_m3.rs`).
        let wheel_moving = self.advance_wheel_m3(dt) || wheel_moving;

        // Mientras la gota vuela el notch espera: se estira recién arriba.
        let flying = self.flight.is_some() && self.panel_open;
        let panel_moving = if flying {
            self.panel_time = 0.0;
            false
        } else if self.scroll_scrub && self.panel_scrolled {
            // Lo lleva el scroll (`on_scroll`).
            false
        } else if self.notch_springs() {
            self.advance_notch_springs(now)
        } else if self.panel_open {
            self.panel_time = (self.panel_time + dt_ms).min(NOTCH_OPEN_MS);
            self.panel_time < NOTCH_OPEN_MS
        } else {
            self.panel_time = (self.panel_time - dt_ms * NOTCH_CLOSE_SPEED).max(0.0);
            self.panel_time > 0.0
        };
        // Lo lleva el tiempo de siempre (Atic, el scroll, el vuelo): los
        // resortes lo siguen sin animar, así al volver a mandar parten de ahí.
        if flying || !self.notch_springs() {
            self.notch_open.snap(self.notch_grow_by_time());
            self.notch_content.snap(self.panel_content_by_time());
        }
        // Cerrado del todo: la ficha de la que salió ya no sirve.
        if !self.panel_visible() {
            self.notch_origin = None;
        }

        if self
            .seat_started
            .is_some_and(|at| now.duration_since(at).as_secs_f32() * 1000.0 > SEAT_MS)
        {
            self.seat_started = None;
        }

        let target = self.look_target(now);
        let follow = 1.0 - (-dt * 14.0).exp();
        self.eyes.0 += (target.0 - self.eyes.0) * follow;
        self.eyes.1 += (target.1 - self.eyes.1) * follow;
        let eyes_moving =
            (target.0 - self.eyes.0).abs() > 0.01 || (target.1 - self.eyes.1).abs() > 0.01;

        if self.blink_started.is_none() && now >= self.next_blink {
            self.blink_started = Some(now);
            self.double_blink = self.rng.next() < 0.22;
            self.schedule_blink(now);
        }
        if let Some(started) = self.blink_started {
            let elapsed = now.duration_since(started).as_secs_f32() * 1000.0;
            let total = if self.double_blink {
                BLINK_MS + 160.0
            } else {
                BLINK_MS
            };
            if elapsed >= total {
                self.blink_started = None;
            }
        }
        if self
            .strip_pulse
            .is_some_and(|(_, at)| now.duration_since(at) > Duration::from_millis(260))
        {
            self.strip_pulse = None;
        }
        if self.page_switch.as_ref().is_some_and(|switch| switch.progress(now) >= 1.0) {
            self.page_switch = None;
        }
        // Cerrada del todo, la tira vuelve a su página principal: la próxima
        // vez abre con tus herramientas, no en «Más» donde quedó. Ya no se ve,
        // así que cambia sin animar.
        if self.strip.target() == 0.0 && self.strip.value(now) <= 0.01 && self.page_switch.is_none() && self.strip_page != Page::Ring {
            self.strip_page = Page::Ring;
        }

        dragging
            || look_moving
            || self.page_switch.is_some()
            || self.live.is_running(now)
            || self.fit.is_running(now)
            || self.clock.is_running(now)
            || self.hang.is_running(now)
            || self.peek_rows.is_running(now)
            || self.dict.is_running(now)
            || self.update_mark.is_running(now)
            || self.usage_peek.is_running(now)
            || self.usage_animating(now)
            || self.tool_peek_animating(now)
            || self.block_along.is_running(now)
            // La entrada del vistazo del portapapeles (letras y filas).
            || (self.peek.target() == 1.0
                && now.duration_since(self.peek_shown_at) < Duration::from_millis(1200))
            || self.flight.is_some()
            || self.press.is_some()
            || wheel_moving
            || panel_moving
            || switching
            || eyes_moving
            || self.seat_started.is_some()
            || self.blink_started.is_some()
            || self.strip_pulse.is_some()
            || self.strip.is_running(now)
            || self.quiet.is_running(now)
            || self.quiet_eyes.is_running(now)
            || self.quiet_side.is_running(now)
            || self.rest_w.is_running(now)
            || self.rest_h.is_running(now)
            || self.notch_h.is_running(now)
            || self.pair_open.is_running(now)
            || self.notch_drag.is_some()
            || self.preview.is_running(now)
            || self.peek.is_running(now)
            || self.tray_animating(now)
            || media::play_shape_moving(now)
            || self.shelf_animating(now)
            || self.strip_hover.iter().any(|t| t.is_running(now))
            || self.face_hover.is_running(now)
            || self.wheel_hover.iter().any(|t| t.is_running(now))
    }

    fn blink_amount(&self, now: Instant) -> f32 {
        let Some(started) = self.blink_started else {
            return 1.0;
        };
        let elapsed = now.duration_since(started).as_secs_f32() * 1000.0;
        let closedness = |t: f32| {
            let p = (t / BLINK_MS).clamp(0.0, 1.0);
            (p * PI).sin()
        };
        let mut amount = closedness(elapsed);
        if self.double_blink {
            amount = amount.max(closedness(elapsed - 160.0));
        }
        1.0 - amount * 0.9
    }

    // --- Cuadro -------------------------------------------------------------

    /// Cuánto contenido muestra el tab (0..1): lo más abierto entre el panel
    /// del notch y las franjas que bajan. En reposo es vidrio.
    fn content_amount(&self, pill: PillShape, now: Instant) -> f32 {
        let PillShape::Tab { .. } = pill else {
            return 0.0;
        };
        // La letra y los contadores del tab se tapan como un panel solo si así
        // se eligió en Apariencia.
        let cover_hang = appearance::current().cover_hang;
        [
            self.notch_morph(),
            self.peek.value(now),
            if cover_hang { self.tray_stretch(now).0 } else { 0.0 },
            if cover_hang { self.hang_amount(now) } else { 0.0 },
            self.dict_amount(now),
            self.usage_amount(now),
            self.tool_peek_amount(now),
        ]
        .into_iter()
        .fold(0.0, f32::max)
        .clamp(0.0, 1.0)
    }

    fn frame(&self, now: Instant) -> Frame {
        let look = appearance::current();
        let palette = Palette::dark();
        // El estilo de la pill: en Atic, las constantes de siempre.
        let tokens = pill_look::PillTokens::current();
        // Fundida con el notch es negra pura en cualquier tema y estilo, como
        // la cámara (el contenido de la pill ya es claro).
        let fused = self.fused();
        let skin = if fused.is_some() { gpui::black() } else { tokens.skin };
        let fill = if fused.is_some() { appearance::Skin::Solid { color: 0x000000 } } else { tokens.fill };

        let pill = self.shape(now);
        let open = self.strip.value(now);
        let reveal = open.clamp(0.0, 1.0);

        // Cambio de paso: cuánto salió cada ficha vieja (0..1) y cuánto entró
        // cada nueva, con el lado hacia el que se corren.
        let switch = self.page_switch.as_ref().map(|switch| (switch.progress(now), switch.dir));
        let page_in = |index: usize, count: usize| strip_geometry::page_in(switch.map(|(p, _)| p), index, count);
        let slide = switch.map_or(0.0, |(_, dir)| dir * PAGE_SLIDE);

        let media_art = self.media.track().and_then(|t| t.art);
        // La tira de este cuadro, una vez para todas sus fichas.
        let (strip_layout, strip_first) = match pill {
            PillShape::Tab { .. } if reveal > 0.02 => (self.strip_layout(false, now), self.strip_first(now)),
            _ => (Vec::new(), 0.0),
        };
        let big = self.strip_big();
        let mut strip_tools: Vec<IconDraw> = match pill {
            PillShape::Tab { edge, thick, .. } if reveal > 0.02 => {
                let slots = self.strip_slots();
                let count = slots.len();
                slots
                    .into_iter()
                    .enumerate()
                    .map(|(index, slot)| {
                        let entered = page_in(index, count);
                        let mut hover = self.strip_hover[index].value(now);
                        // Con el vistazo abierto su herramienta queda encendida.
                        if slot.tool() == Some(CLIPBOARD_TOOL) {
                            hover = hover.max(self.peek.value(now).clamp(0.0, 1.0));
                        }
                        let pulse = match self.strip_pulse {
                            Some((pulsed, at)) if pulsed == index => {
                                let t = now.duration_since(at).as_secs_f32() / 0.26;
                                1.0 - 0.18 * (t.clamp(0.0, 1.0) * PI).sin()
                            }
                            _ => 1.0,
                        };
                        let scale = (0.4 + 0.6 * open.max(0.0))
                            * (1.0 + tokens.hover_grow * hover)
                            * pulse
                            * (0.8 + 0.2 * entered);
                        // Expressive: sobre la ficha elegida, su color.
                        let chosen = tokens.chosen.map(|(_, ink)| (ink, self.look.chosen_of(index, now)));
                        IconDraw {
                            path: slot.icon(),
                            center: {
                                let along = self.strip_tool_along_in(&strip_layout, strip_first, index, now) + slide * (1.0 - entered);
                                if big {
                                    self.strip_tile(index, count, thick, along, open).icon
                                } else {
                                    edge.point(&self.work, along, thick.min(TAB_THICK) / 2.0)
                                }
                            },
                            size: if big { BIG_ICON } else { tokens.icon } * scale,
                            // Detener la grabación va en su rojo, como el
                            // reloj del tab. El rebote es solo del tamaño: el
                            // color no se pasa.
                            color: if slot == StripId::StopRecording {
                                Hsla::from(rgb(meetings::RECORD_RED)).opacity(reveal * entered)
                            } else {
                                match chosen {
                                    Some((ink, weight)) if weight > 0.0 => gpui_m3::theme::mix(
                                        ink,
                                        mix(tokens.off, tokens.on, hover.clamp(0.0, 1.0)),
                                        weight,
                                    ),
                                    _ => mix(tokens.off, tokens.on, hover.clamp(0.0, 1.0)),
                                }
                                .opacity(reveal * entered)
                            },
                            art: media_art.clone().filter(|_| slot.tool() == Some(MEDIA_TOOL)),
                            // A mitad del cambio de color, como el relleno de M3.
                            bold: chosen.is_some_and(|(_, weight)| weight > 0.5),
                        }
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        // Expressive: la tira como grupo de botones conectado. Cada ficha es un
        // segmento con su fondo tonal, su capa de estado y, la elegida,
        // rellena y redonda entera (`pill_look::group_*`). Va bajo el ícono,
        // en su mismo centro.
        // La columna de la cara, como una ficha más (mismo radio y capa de estado): es el botón de
        // la cara, de alto completo.
        let face_segment = match pill {
            PillShape::Tab { thick, .. } if reveal > 0.02 && big => self.strip_form().face_column(self.mark_center(now), thick, open.max(0.0)).and_then(|rect| {
                let hover = self.face_hover.value(now).clamp(0.0, 1.0);
                let press = if matches!(self.press, Some(Press { target: PressTarget::Mark, .. })) { 1.0 } else { 0.0 };
                let color = tokens.segment_color(hover, press, 0.0)?.opacity(reveal);
                Some(pill_look::StripSegment { rect, corners: [BIG_RADIUS.min(rect.w.min(rect.h) / 2.0); 4], color })
            }),
            _ => None,
        };
        let face_shown = face_segment.is_some();
        let strip_segments: Vec<pill_look::StripSegment> = match pill {
            // La tira grande: cada ficha su propio contenedor, redondo como la
            // piel (el radio de la piel menos el aire que las separa).
            PillShape::Tab { thick, .. } if reveal > 0.02 && tokens.segment.is_some() && big => {
                let count = self.strip_slots().len();
                let open = open.max(0.0);
                strip_layout
                    .iter()
                    .copied()
                    .enumerate()
                    .filter_map(|(index, _)| {
                        let entered = page_in(index, count);
                        let hover = self.strip_hover[index].value(now).clamp(0.0, 1.0);
                        let press = if self.look.pressed_slot == Some(index) { self.look.press.value } else { 0.0 };
                        let chosen = self.look.chosen_of(index, now);
                        let along = self.strip_tool_along_in(&strip_layout, strip_first, index, now) + slide * (1.0 - entered);
                        let tile = self.strip_tile(index, count, thick, along, open);
                        let rect = tile.rect();
                        let fit = rect.w.min(rect.h) / 2.0;
                        let radius = (lerp(lerp(BIG_RADIUS, 10.0, press), 18.0, chosen)).min(fit);
                        let color = tokens.segment_color(hover, press, chosen)?.opacity(reveal * entered);
                        Some(pill_look::StripSegment { rect, corners: [radius; 4], color })
                    })
                    .chain(face_segment)
                    .collect()
            }
            PillShape::Tab { edge, thick, .. } if reveal > 0.02 && tokens.segment.is_some() => {
                let count = self.strip_slots().len();
                let first = strip_first;
                let open = open.max(0.0);
                let side = (pill_look::group_thick() * (0.4 + 0.6 * open)).min(TAB_THICK);
                let depth = thick.min(TAB_THICK) / 2.0;
                strip_layout
                    .iter()
                    .copied()
                    .enumerate()
                    .filter_map(|(index, (start, width))| {
                        let entered = page_in(index, count);
                        let hover = self.strip_hover[index].value(now).clamp(0.0, 1.0);
                        let press = if self.look.pressed_slot == Some(index) { self.look.press.value } else { 0.0 };
                        let chosen = self.look.chosen_of(index, now);
                        let long = width * open;
                        let along = first + (start + width / 2.0) * open + slide * (1.0 - entered);
                        let center = edge.point(&self.work, along, depth);
                        let rect = if edge.is_vertical() {
                            Rect::centered(center, side, long)
                        } else {
                            Rect::centered(center, long, side)
                        };
                        let fit = rect.w.min(rect.h) / 2.0;
                        let (from, to) = pill_look::group_radii(index, count, side, chosen, press);
                        let (from, to) = (from.min(fit), to.min(fit));
                        // [arriba izq., arriba der., abajo der., abajo izq.]: a lo
                        // largo va de izquierda a derecha o de arriba abajo.
                        let corners = if edge.is_vertical() { [from, from, to, to] } else { [from, to, to, from] };
                        let color = tokens.segment_color(hover, press, chosen)?.opacity(reveal * entered);
                        Some(pill_look::StripSegment { rect, corners, color })
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        // Con la cara en solo ojos (No molestar, el notch cerrado) el contenedor
        // se apaga con la «a»: si no, su forma se salía de la franja angosta.
        let eyes_only = self.mark_look(now).1.clamp(0.0, 1.0);
        let mark_container = tokens
            .scheme
            .as_ref()
            .and_then(|scheme| self.look.mark_paint(scheme, now))
            .filter(|_| eyes_only < 0.99)
            // La columna de la cara ya es su contenedor (y su hover): uno solo.
            .filter(|_| !face_shown)
            .map(|mut paint| {
                paint.color = paint.color.opacity(1.0 - eyes_only);
                paint
            });
        let mark_ink = mark_container.as_ref().map_or(tokens.face, |paint| paint.ink);
        // Las del paso que se deja salen hacia atrás, en sus mismos lugares.
        if let (Some(switch), PillShape::Tab { edge, thick, .. }) = (&self.page_switch, pill) {
            let gone = strip_geometry::page_out(switch.progress(now));
            if gone < 1.0 && reveal > 0.02 {
                for (index, slot) in switch.from.iter().enumerate() {
                    strip_tools.push(IconDraw {
                        path: slot.icon(),
                        center: {
                            let along = self.strip_tool_along_in(&strip_layout, strip_first, index, now) - slide * gone;
                            if big {
                                self.strip_tile(index, switch.from.len(), thick, along, open).icon
                            } else {
                                edge.point(&self.work, along, thick.min(TAB_THICK) / 2.0)
                            }
                        },
                        size: if big { BIG_ICON } else { tokens.icon } * (0.4 + 0.6 * open.max(0.0)) * (1.0 - 0.2 * gone),
                        color: tokens.off.opacity(reveal * (1.0 - gone)),
                        art: None,
                        bold: false,
                    });
                }
            }
        }

        // La tira grande: el nombre bajo cada ícono, con su color y su fundido
        // (aparece al final de la apertura, cuando ya hay lugar).
        let strip_labels: Vec<StripLabel> = match pill {
            PillShape::Tab { thick, .. } if big && reveal > 0.02 => {
                let fade = segment(open, 0.6, 0.4);
                let slots = self.strip_slots();
                let count = slots.len();
                slots
                    .iter()
                    .enumerate()
                    .filter(|_| fade > 0.01)
                    .map(|(index, slot)| {
                        let along = self.strip_tool_along_in(&strip_layout, strip_first, index, now) + slide * (1.0 - page_in(index, count));
                        StripLabel {
                            text: slot.label().into(),
                            center: self.strip_tile(index, count, thick, along, open).label,
                            color: strip_tools[index].color.opacity(fade),
                            // Lo que mide la ficha a lo ancho, con 2 px de aire.
                            max_w: self.strip_cross(index, count).1 - 4.0,
                        }
                    })
                    .collect()
            }
            _ => Vec::new(),
        };

        let place = self.wheel_place(now);
        let (core, blobs, mut wheel_icons, wheel_shadow) = self.wheel_frame(&place, &palette, now);
        // Expressive: la rueda es un menú FAB (`wheel_m3.rs`); la líquida no se dibuja.
        let wheel_m3 = self.wheel_m3_frame(&place, &tokens, now).map(|(paint, icons)| {
            wheel_icons.extend(icons);
            paint
        });

        // Muro líquido: al arrastrar la gota cerca de un borde acoplable, un
        // cuello la une con el borde, como aviso de que ahí se pega.
        let mut walls = Vec::new();
        if let (PillShape::Disc { center }, true) = (pill, self.dragging()) {
            for &edge in &self.dockable {
                let gap = edge.depth_of(&self.work, center) - DISC_R;
                if gap < WALL_REACH {
                    let along = edge.along_of(center);
                    walls.push((edge.point(&self.work, along, -WALL_R), WALL_R));
                }
            }
        }

        Frame {
            skin,
            fill,
            pill,
            mark: self.mark_center(now),
            mark_size: self.mark_look(now).0,
            eyes_only: self.mark_look(now).1,
            mark_alpha: self.mark_alpha(now),
            pending_side: if self.quiet_side.value(now) > 0.5 { -1.0 } else { 1.0 },
            places: self.rest_places(now),
            pending_pulse: self.pending_pulse(now),
            eyes: self.eyes,
            blink: self.blink_amount(now),
            update: self.update_mark.value(now),
            pulse: self.update_pulse_phase(now),
            strip_tools,
            strip_labels,
            core,
            core_anchor: place.anchor,
            blobs,
            wheel_icons,
            wheel_shadow,
            wheel_m3,
            panel: self.panel_shape(now),
            preview: self.preview_shape(now),
            side_card: self.menu_mode.then(|| self.tool_peek_rect(now)).flatten(),
            walls,
            outline: match pill {
                // M3 Expressive: el panel que nace de una ficha, colgando de
                // la franja (`container_shape`).
                PillShape::Tab {
                    edge: Edge::Top,
                    rect,
                    block: Some(block),
                    ..
                } => Some(geometry::top_outline(&self.skin_rect(rect), &block, TAB_RADIUS, SIDE_JOIN_R, notch_shoulder())),
                PillShape::Tab {
                    edge,
                    rect,
                    block: Some(block),
                    ..
                } => Some(geometry::side_outline(edge, &self.work, &rect, &block, TAB_RADIUS, SIDE_JOIN_R, notch_shoulder())),
                // El de arriba lo arma `top_tab` al pintar: parte de la orilla
                // de la pantalla, no del área de trabajo.
                PillShape::Tab { edge, rect, block: None, .. } if edge != Edge::Top => Some(geometry::tab_outline(
                    edge,
                    &self.work,
                    &rect,
                    TAB_RADIUS,
                    notch_shoulder(),
                )),
                _ => None,
            },
            glass: self.glass.is_some() && glass::backdrop_available() && look.glass && fused.is_none() && !self.menu_mode,
            hidden: self.tab_hidden(now),
            tint: look.rest_tint + (look.read_tint - look.rest_tint) * self.content_amount(pill, now),
            live: self.live_shown(now),
            art: self.media.track().and_then(|t| t.art),
            art_center: self.art_center(now),
            art_hover: self.cursor.is_some_and(|c| self.over_art(c, now)),
            level: self.level,
            time: now.duration_since(self.born).as_secs_f32(),
            privacy: {
                let uses = self.privacy.uses();
                if self.resizing.is_some() {
                    None
                } else if uses.iter().any(|u| u.device == privacy::Device::Camera) {
                    Some(PRIVACY_CAM)
                } else if uses.is_empty() {
                    None
                } else {
                    Some(PRIVACY_MIC)
                }
            },
            privacy_open: self.strip.value(now).max(self.notch_morph()).clamp(0.0, 1.0),
            // Con la tira o el notch abiertos la cara se corre al extremo:
            // el punto de la grabación caería encima.
            recording: {
                let red: Hsla = rgb(meetings::RECORD_RED).into();
                let tomato: Hsla = rgb(POMODORO_RED).into();
                let clock = match (&self.rec_clock, &self.pomo_clock) {
                    (Some(clock), _) => Some((clock.clone(), red)),
                    // Pausado, el punto va apagado.
                    (None, Some(clock)) => Some((clock.clone(), if self.pomodoro.running() { tomato } else { tomato.opacity(0.4) })),
                    // Sin grabar ni Pomodoro: Computadores (dónde anda el cursor o un aviso corto).
                    _ => self.kvm_tab.as_ref().map(|(text, color)| (text.clone(), rgb(*color).into())),
                };
                clock.filter(|_| self.strip.value(now) < 0.5 && !self.panel_visible() && self.resizing.is_none())
            },
            rec_alpha: self.clock.value(now).clamp(0.0, 1.0),
            paused: !self.music_playing,
            bars: self.bars_shown(),
            fused,
            fake_notch: self.notch.filter(|_| self.fake_notch),
            strip_segments,
            mark_container,
            mark_ink,
            tokens,
            palette,
        }
    }

    /// Lleva el vidrio a la forma de la pill en este cuadro, o lo esconde.
    fn update_glass(&mut self, now: Instant, shown: bool) {
        // El vidrio se ve al tiro y la piel de GPUI un par de cuadros
        // después: mientras crece, el vidrio se adelantaba y asomaba negro
        // fuera de ella. Va con lo que tienen en común la forma de ahora y la
        // de hace `GLASS_LAG`, así nunca se sale de la piel que está a la vista.
        let pill = match (self.shape(now), self.shape(now.checked_sub(GLASS_LAG).unwrap_or(now))) {
            (
                PillShape::Tab { edge, rect, along, thick, block },
                PillShape::Tab { edge: before_edge, rect: before_rect, block: before_block, .. },
            ) if edge == before_edge => PillShape::Tab {
                edge,
                rect: overlap(&rect, &before_rect),
                along,
                thick,
                block: block.zip(before_block).map(|(now, before)| overlap(&now, &before)),
            },
            (pill, _) => pill,
        };
        // Fundida con el notch es negra pura: sin vidrio.
        let fused = self.fused().is_some();
        let (Some(glass), Some(overlay)) = (self.glass.as_mut(), self.overlay.as_ref()) else {
            return;
        };
        let Some(origin) = overlay
            .origin()
            .filter(|_| shown && !fused && glass::backdrop_available() && appearance::current().glass)
        else {
            glass.hide();
            return;
        };
        let shape = match pill {
            // Arriba, el bloque es el panel que nace de una ficha
            // (`container_shape`): dura lo que el resorte, va sin vidrio.
            PillShape::Tab {
                edge,
                rect,
                block: Some(block),
                ..
            } if edge != Edge::Top => {
                // Dos piezas: la columna y el bloque. Las esquinas de la
                // columna que el bloque tapa van vivas (si no, quedaría un
                // rincón sin vidrio bajo la piel); el rincón cóncavo de la
                // unión no lleva vidrio, casi no se nota bajo el tinte.
                let r = TAB_RADIUS.min(rect.w.min(rect.h) / 2.0);
                let mut column = tab_corners(edge, r);
                let (top, bottom) = match edge {
                    Edge::Right => (0, 3),
                    _ => (1, 2),
                };
                if block.y <= rect.y + 1.0 {
                    column[top] = 0.0;
                }
                if block.bottom() >= rect.bottom() - 1.0 {
                    column[bottom] = 0.0;
                }
                // Las esquinas del bloque junto a la columna van vivas, salvo
                // las que se asoman más allá de ella: ahí la piel las redondea
                // y un vidrio de esquina viva se veía como un cuadro negro.
                let rb = TAB_RADIUS.min(block.w.min(block.h) / 2.0);
                let mut block_corners = tab_corners(edge, rb);
                let (inner_top, inner_bottom) = match edge {
                    Edge::Right => (1, 2),
                    _ => (0, 3),
                };
                if block.y < rect.y - 1.0 {
                    block_corners[inner_top] = rb;
                }
                if block.bottom() > rect.bottom() + 1.0 {
                    block_corners[inner_bottom] = rb;
                }
                glass::Shape::Pair {
                    a: (grow_outward(&rect, edge, 1.0), column),
                    b: (block, block_corners),
                }
            }
            PillShape::Tab { edge, rect, .. } => glass::Shape::Rounded {
                rect: grow_outward(&rect, edge, 1.0),
                radii: tab_corners(edge, TAB_RADIUS.min(rect.w.min(rect.h) / 2.0)),
            },
            PillShape::Disc { center } => glass::Shape::Circle { center, r: DISC_R },
        };
        glass.place(shape, overlay.hwnd(), origin, self.scale_factor);
    }

    #[allow(clippy::type_complexity)]
    fn wheel_frame(
        &self,
        place: &WheelPlace,
        palette: &Palette,
        now: Instant,
    ) -> (
        Option<(f32, f32, f32)>,
        Vec<(f32, f32, f32)>,
        Vec<IconDraw>,
        Option<(f32, f32, f32, f32)>,
    ) {
        // En Expressive la dibuja `wheel_m3_frame`.
        if !self.wheel_visible() || wheel_m3::on() {
            return (None, Vec::new(), Vec::new(), None);
        }
        let time = self.wheel_time;

        // El núcleo gotea desde la pill hasta el centro de la rueda.
        let drop = segment(time, 0.0, CORE_DROP_MS);
        let travel = ease_back_out(drop);
        let core_x = lerp(place.source.0, place.center.0, travel);
        let core_y = lerp(place.source.1, place.center.1, travel);
        let core_r = lerp(place.source_r, WHEEL_CORE_R, ease_smooth_out(drop));

        let mut blobs = Vec::new();
        let mut icons = Vec::new();
        let mut extent = core_r;
        // La página que se va: sus gajos vuelven al núcleo y sus íconos se
        // apagan en la primera mitad.
        if let Some((page, at)) = self.wheel_leaving.filter(|(_, at)| time >= *at) {
            let old = self.wheel_slots_of(page);
            for (index, slot) in old.iter().enumerate() {
                let out = ease_smooth_out(segment(time, at + BLOB_STAGGER_MS * 0.5 * index as f32, WHEEL_LEAVE_MS));
                if out >= 1.0 {
                    continue;
                }
                let angle = wheel_angle(index, old.len());
                let reach = WHEEL_RING * (1.0 - out);
                let radius = lerp(WHEEL_BLOB_R, 12.0, out);
                let (bx, by) = (core_x + angle.cos() * reach, core_y + angle.sin() * reach);
                blobs.push((bx, by, radius));
                extent = extent.max(reach + radius);
                let shown = 1.0 - segment(out, 0.0, 0.5);
                if shown > 0.0 {
                    icons.push(IconDraw {
                        path: slot.icon(),
                        center: (bx, by),
                        size: WHEEL_ICON * lerp(1.0, 0.35, out),
                        color: palette.muted.opacity(shown),
                        art: (slot.tool() == Some(MEDIA_TOOL)).then(|| self.media.track().and_then(|t| t.art)).flatten(),
                        bold: false,
                    });
                }
            }
        }
        let slots = self.wheel_slots();
        for (index, slot) in slots.iter().enumerate() {
            let start = self.wheel_bloom + BLOB_START_MS + BLOB_STAGGER_MS * index as f32;
            let progress = segment(time, start, BLOB_MS);
            if progress <= 0.0 {
                continue;
            }
            let angle = wheel_angle(index, slots.len());
            let reach = WHEEL_RING * ease_back_out(progress);
            let radius = lerp(12.0, WHEEL_BLOB_R, ease_smooth_out(progress));
            let (bx, by) = (core_x + angle.cos() * reach, core_y + angle.sin() * reach);
            blobs.push((bx, by, radius));
            extent = extent.max(reach + radius);

            let shown = segment(time, start + ICON_DELAY_MS, ICON_MS);
            if shown > 0.0 {
                let hover = self.wheel_hover[index].value(now);
                let scale = lerp(0.35, 1.0, ease_smooth_out(shown)) * (1.0 + 0.05 * hover);
                icons.push(IconDraw {
                    path: slot.icon(),
                    center: (bx, by),
                    size: WHEEL_ICON * scale,
                    color: mix(palette.muted, palette.text, hover).opacity(shown),
                    art: (slot.tool() == Some(MEDIA_TOOL)).then(|| self.media.track().and_then(|t| t.art)).flatten(),
                    bold: false,
                });
            }
        }
        let shadow_alpha = segment(time, 0.0, 200.0);
        (
            Some((core_x, core_y, core_r)),
            blobs,
            icons,
            Some((core_x, core_y, extent, shadow_alpha)),
        )
    }
}

/// La herramienta del notch por su nombre en `PILL_OPEN` y `PILL_OPEN_SEQ`.
fn notch_tool_named(name: &str) -> Option<NotchTool> {
    Some(match name {
        "clipboard" => NotchTool::Clipboard,
        "textos" => NotchTool::Textos,
        "agentes" => NotchTool::Agentes,
        "sistema" => NotchTool::Sistema,
        "media" => NotchTool::Media,
        "celular" => NotchTool::Celular,
        // `apps`: el lanzador; `emoji`: el lanzador en su modo emoji.
        "apps" | "emoji" => NotchTool::Apps,
        "personalizar" => NotchTool::Personalizar,
        "reuniones" => NotchTool::Reuniones,
        "inicio" => NotchTool::Inicio,
        _ => return None,
    })
}

/// Mismo orden que `paste_clipboard_item` en Atic: dar el foco al destino,
/// esperar a que lo asiente, escribir el portapapeles, esperar y mandar el
/// atajo que esa app entiende.
async fn paste_into(target: Option<paste::Target>, item: ClipboardItem, cx: &mut gpui::AsyncApp) {
    if let Some(target) = target {
        paste::force_foreground(target);
    }
    // Se espera a que el destino quede adelante (las apps lentas tardan), hasta
    // un tope; después, un respiro para que su ventana tome el teclado.
    let started = Instant::now();
    while target.is_some_and(|target| !paste::is_frontmost(target)) && started.elapsed() < PASTE_FOCUS_DELAY * 3 {
        cx.background_executor().timer(Duration::from_millis(20)).await;
    }
    cx.background_executor().timer(Duration::from_millis(60)).await;
    let image_to_terminal = target.is_some_and(paste::is_terminal)
        && item.entries().iter().any(|entry| matches!(entry, gpui::ClipboardEntry::Image(_)));
    cx.update(|cx| cx.write_to_clipboard(item));
    cx.background_executor().timer(PASTE_KEY_DELAY).await;
    tracing::info!(destino = ?target, adelante = target.is_some_and(paste::is_frontmost), imagen_a_terminal = image_to_terminal, "pegar");
    // Una imagen en una terminal: el atajo con que los agentes la leen del
    // portapapeles. En Mac ⌃V (con ⌘V la terminal solo pega texto y dejaba
    // una «v»); en Windows Alt+V, el de Claude Code (Ctrl+V lo toma la
    // terminal y solo pega texto).
    if image_to_terminal {
        #[cfg(target_os = "macos")]
        paste::send_control_v();
        #[cfg(windows)]
        paste::send_alt_v();
        return;
    }
    paste::send_paste_chord(target.is_some_and(paste::needs_ctrl_shift_v));
}

/// Las imágenes se arrastran como archivo: `CF_HDROP` lo entiende casi todo.
fn write_drag_image(id: usize, bytes: &[u8]) -> std::io::Result<String> {
    let dir = std::env::temp_dir().join("atic-gpui-drag");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("atic-imagen-{id}.png"));
    std::fs::write(&path, bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

// --- Posición guardada -------------------------------------------------------
//
// Atic guarda borde y posición relativa (0..1) para sobrevivir a cambios de
// resolución (`atic.pill.home`). Aquí, `home.txt` en la carpeta de la pill.

fn home_file() -> Option<std::path::PathBuf> {
    // La de desarrollo guarda su lugar aparte: moverla no mueve la otra.
    crate::paths::file(if dev::on() { "home-dev.txt" } else { "home.txt" })
}

/// Hay que releer los menús: aún no se leen, cambió la app activa o pasó el plazo.
fn menus_due(seen: Option<u64>, changes: u64, since_check: Duration) -> bool {
    seen != Some(changes) || since_check >= MENUS_RECHECK
}

/// El monitor de la ventana en sus coordenadas lógicas: entero, sin la barra
/// de tareas, los bordes donde se puede acoplar (los exteriores sin barra) y
/// el notch de la cámara, si hay (con si es de mentira, `PILL_FAKE_NOTCH`).
fn screen_geometry(overlay: &win::Overlay, scale_factor: f32) -> Option<ScreenGeometry> {
    let screen = overlay.screen()?;
    let monitor = overlay.to_logical(&screen.monitor, scale_factor)?;
    let work = overlay.to_logical(&screen.work, scale_factor)?;
    let notch = screen
        .notch
        .and_then(|notch| overlay.to_logical(&notch, scale_factor))
        .map(|notch| (notch, screen.fake_notch));
    let outer = screen.outer_edges();
    // El sistema da el área de trabajo bajo el notch, pero el borde de arriba
    // no está reservado: la pill va pegada a la orilla como sin notch (el
    // notch solo tapa su tramo) y ahí se acopla, o se funde con él.
    let work = match notch {
        Some(_) => Rect::new(work.x, monitor.y, work.w, work.bottom() - monitor.y),
        None => work,
    };
    let dockable = geometry::dockable_edges(&monitor, &work)
        .into_iter()
        .filter(|edge| outer.contains(edge))
        .collect();
    Some((monitor, work, dockable, notch))
}

/// Monitor, área de trabajo, bordes acoplables y notch (`screen_geometry`).
type ScreenGeometry = (Rect, Rect, Vec<Edge>, Option<(Rect, bool)>);

/// `home` guardado como fracciones del área de trabajo, para que sobreviva a
/// otro monitor, otra resolución u otra escala.
fn home_line(home: &Home, work: &Rect) -> String {
    let fraction = |value: f32, start: f32, length: f32| ((value - start) / length).clamp(0.0, 1.0);
    match *home {
        Home::Docked { edge, along } => {
            let (start, end) = edge.span(work);
            format!("{edge:?} {}", fraction(along, start, end - start))
        }
        Home::Floating { center } => format!(
            "Floating {} {}",
            fraction(center.0, work.x, work.w),
            fraction(center.1, work.y, work.h)
        ),
    }
}

/// Tras el `home`, la esquina del monitor en píxeles físicos:
/// `Top 0.5 @ -1920 0`.
fn save_home(home: &Home, work: &Rect, screen: Option<&win::Screen>) {
    let Some(path) = home_file() else {
        return;
    };
    let mut line = home_line(home, work);
    if let Some(screen) = screen {
        line.push_str(&format!(" @ {} {}", screen.monitor.left, screen.monitor.top));
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = atic_core::write_atomic_str(&path, &line);
}

/// El monitor donde quedó la pill, si sigue conectado.
fn saved_screen() -> Option<win::Screen> {
    let text = std::fs::read_to_string(home_file()?).ok()?;
    let mut corner = text.split_once('@')?.1.split_whitespace();
    let x = corner.next()?.parse().ok()?;
    let y = corner.next()?.parse().ok()?;
    win::Screen::at_origin(x, y)
}

fn load_home(work: &Rect, dockable: &[Edge]) -> Option<Home> {
    parse_home(&std::fs::read_to_string(home_file()?).ok()?, work, dockable)
}

/// Arriba al centro: en el notch de la cámara si la pantalla lo tiene (la de
/// desarrollo sigue a un cuarto, para no quedar encima de la otra).
fn default_home(work: &Rect, notch: Option<&Rect>) -> Home {
    let along = match notch {
        Some(notch) if !dev::on() => notch.center().0,
        _ => work.x + work.w * dev::notch_share(),
    };
    Home::Docked { edge: Edge::Top, along }
}

/// Acoplada arriba donde el tab en reposo pisaría el notch, se imanta a él y
/// se funde (`geometry::snap_to_notch`).
fn snap_home(home: Home, notch: Option<&Rect>) -> Home {
    match home {
        Home::Docked { edge, along } => Home::Docked {
            edge,
            along: geometry::snap_to_notch(edge, along, notch, TAB_LENGTH),
        },
        home => home,
    }
}

/// Deja en el log el notch detectado, para saber con qué se funde la pill.
fn log_notch(notch: Option<(Rect, bool)>) {
    match notch {
        Some((rect, fake)) => tracing::info!(
            ancho = rect.w,
            alto = rect.h,
            x = rect.x,
            centro = rect.center().0,
            simulado = fake,
            "notch de la cámara detectado"
        ),
        None => tracing::info!("pantalla sin notch"),
    }
}

fn parse_home(text: &str, work: &Rect, dockable: &[Edge]) -> Option<Home> {
    let mut parts = text.split_whitespace();
    let kind = parts.next()?;
    let a: f32 = parts.next()?.parse().ok()?;
    if kind == "Floating" {
        let b: f32 = parts.next()?.parse().ok()?;
        return Some(Home::Floating {
            center: (work.x + a * work.w, work.y + b * work.h),
        });
    }
    let edge = match kind {
        "Top" => Edge::Top,
        "Bottom" => Edge::Bottom,
        "Left" => Edge::Left,
        "Right" => Edge::Right,
        _ => return None,
    };
    // Si ese borde ya no se puede usar (barra de tareas movida), vuelve al
    // lugar por defecto.
    if !dockable.contains(&edge) {
        return None;
    }
    let (start, end) = edge.span(work);
    Some(Home::Docked {
        edge,
        along: geometry::clamp_along(edge, work, start + a * (end - start), TAB_LENGTH),
    })
}

fn mix(from: Hsla, to: Hsla, t: f32) -> Hsla {
    Hsla {
        h: lerp(from.h, to.h, t),
        s: lerp(from.s, to.s, t),
        l: lerp(from.l, to.l, t),
        a: lerp(from.a, to.a, t),
    }
}

fn pill_shadow(alpha: f32) -> BoxShadow {
    BoxShadow {
        color: Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a: 0.38 * alpha,
        },
        offset: point(px(0.), px(10.)),
        blur_radius: px(22.),
        spread_radius: px(0.),
        inset: false,
    }
}

fn bounds_of(rect: &Rect) -> Bounds<gpui::Pixels> {
    Bounds::new(point(px(rect.x), px(rect.y)), size(px(rect.w), px(rect.h)))
}

/// Esquinas redondeadas del tab: solo las del lado que mira al escritorio.
fn tab_corners(edge: Edge, radius: f32) -> [f32; 4] {
    match edge {
        Edge::Top => [0.0, 0.0, radius, radius],
        Edge::Bottom => [radius, radius, 0.0, 0.0],
        Edge::Left => [0.0, radius, radius, 0.0],
        Edge::Right => [radius, 0.0, 0.0, radius],
    }
}

/// La parte común de dos rectángulos (vacía si no se tocan).
fn overlap(a: &Rect, b: &Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect::new(x, y, (a.right().min(b.right()) - x).max(0.0), (a.bottom().min(b.bottom()) - y).max(0.0))
}

/// El tab se extiende 1 px fuera de la pantalla para que el antialias no deje
/// una línea clara pegada al borde; la sombra, un radio entero.
fn grow_outward(rect: &Rect, edge: Edge, by: f32) -> Rect {
    match edge {
        Edge::Top => Rect::new(rect.x, rect.y - by, rect.w, rect.h + by),
        Edge::Bottom => Rect::new(rect.x, rect.y, rect.w, rect.h + by),
        Edge::Left => Rect::new(rect.x - by, rect.y, rect.w + by, rect.h),
        Edge::Right => Rect::new(rect.x, rect.y, rect.w + by, rect.h),
    }
}

impl Frame {
    /// Las sombras y la piel. Entre esto y `paint_top` va la carátula
    /// difuminada de Ahora suena (un elemento, para fundirla con opacidad).
    fn paint_base(&self, window: &mut Window) {
        // Sombras primero: así la de una gota no oscurece a su vecina. La de
        // vidrio no lleva: se vería por transparencia como una mancha.
        let shadow = self.tokens.shadow(1.0);
        match self.pill {
            _ if self.glass || self.hidden => {}
            PillShape::Tab { edge, rect, block, .. } => {
                let rect = self.fused.map_or(rect, |notch| geometry::under_notch(&rect, &notch));
                window.paint_drop_shadows(
                    bounds_of(&grow_outward(&rect, edge, TAB_RADIUS)),
                    Corners::all(px(TAB_RADIUS)),
                    &shadow,
                );
                if let Some(block) = block {
                    window.paint_drop_shadows(bounds_of(&block), Corners::all(px(TAB_RADIUS)), &shadow);
                }
            }
            PillShape::Disc { center } => window.paint_drop_shadows(
                bounds_of(&Rect::centered(center, DISC_R * 2.0, DISC_R * 2.0)),
                Corners::all(px(DISC_R)),
                &shadow,
            ),
        }
        if let Some((x, y, r, alpha)) = self.wheel_shadow {
            window.paint_drop_shadows(
                bounds_of(&Rect::centered((x, y), r * 2.0, r * 2.0)),
                Corners::all(px(r)),
                &self.tokens.shadow(alpha),
            );
        }
        if let Some(panel) = self.panel.as_ref().filter(|panel| !panel.notch) {
            window.paint_drop_shadows(
                bounds_of(&panel.rect),
                Corners::all(px(PANEL_CORNER)),
                &shadow,
            );
        }

        if let Some(card) = &self.side_card {
            window.paint_drop_shadows(bounds_of(card), Corners::all(px(PANEL_CORNER)), &shadow);
        }
        if let Some(preview) = &self.preview {
            window.paint_drop_shadows(
                bounds_of(&preview.rect),
                Corners::all(px(PANEL_CORNER)),
                &self.tokens.shadow(preview.shadow),
            );
        }

        // La pill de vidrio va en su propia silueta, translúcida; la rueda y
        // la burbuja siguen opacas porque detrás no tienen blur.
        let mut pill_skin = liquid::Silhouette::new();
        let mut skin = liquid::Silhouette::new();
        let target = if self.glass { &mut pill_skin } else { &mut skin };
        match self.pill {
            _ if self.hidden => {}
            PillShape::Tab { .. } if self.outline.is_some() => {
                target.polygon(self.outline.as_deref().unwrap_or_default());
            }
            PillShape::Tab { edge, rect, .. } => {
                // Fundida: desde la orilla de arriba, con las esquinas de
                // arriba vivas (pegadas al bisel) y las de abajo redondas.
                let rect = match self.fused {
                    Some(notch) => geometry::under_notch(&rect, &notch),
                    None => grow_outward(&rect, edge, 1.0),
                };
                let radius = TAB_RADIUS.min(rect.w.min(rect.h) / 2.0);
                if edge == Edge::Top {
                    target.top_tab(&rect, radius, notch_shoulder());
                } else {
                    target.rounded_rect_corners(&rect, tab_corners(edge, radius));
                }
            }
            PillShape::Disc { center } => {
                target.circle(center, DISC_R);
                for &(wall, wall_r) in &self.walls {
                    target.neck_within(center, DISC_R, wall, wall_r, WALL_REACH);
                }
            }
        }
        // Una piel propia clara lleva un velo para que el contenido se lea;
        // pegada al notch es negra y no lo necesita.
        let veil = if self.fused.is_some() { None } else { self.tokens.veil };
        if let Some(path) = pill_skin.build() {
            self.fill.paint(window, path, self.tint, veil);
        }
        if let Some(panel) = self.panel.as_ref().filter(|panel| !panel.notch) {
            let r = &panel.rect;
            skin.rounded_rect(r.x, r.y, r.w, r.h, PANEL_CORNER);
            // El cuello une la pill con la cara del panel y se corta cuando el
            // panel se aleja más de 12 px.
            let (anchor, anchor_r) = panel.anchor;
            let (near, near_r) = panel.near;
            skin.neck_within(anchor, anchor_r, near, near_r, PANEL_NECK_REACH);
        }
        if let Some(r) = &self.side_card {
            skin.rounded_rect(r.x, r.y, r.w, r.h, PANEL_CORNER.min(r.w / 2.0).min(r.h / 2.0));
        }
        if let Some(preview) = &self.preview {
            let r = &preview.rect;
            skin.rounded_rect(r.x, r.y, r.w, r.h, PANEL_CORNER.min(r.w / 2.0).min(r.h / 2.0));
            let (anchor, anchor_r) = preview.anchor;
            let (near, near_r) = preview.near;
            skin.neck_within(anchor, anchor_r, near, near_r, PANEL_NECK_REACH);
        }
        if let Some((x, y, r)) = self.core {
            let (anchor, anchor_r) = self.core_anchor;
            skin.neck(anchor, anchor_r, (x, y), r);
            skin.circle((x, y), r);
            for &(bx, by, br) in &self.blobs {
                skin.neck((x, y), r, (bx, by), br);
                skin.circle((bx, by), br);
            }
        }
        if let Some(path) = skin.build() {
            self.fill.paint(window, path, 1.0, veil);
        }
        // Expressive: la rueda como menú FAB, sobre la piel; sus íconos van
        // con los demás en `paint_top`.
        if let Some(wheel) = &self.wheel_m3 {
            wheel.paint(window);
        }
    }

    /// Lo que va encima de la piel: la marca, lo que suena y los íconos.
    fn paint_top(&self, window: &mut Window, cx: &mut App) {
        if self.hidden {
            return;
        }
        self.paint_mark(window);
        if self.pending_pulse > 0.01 {
            // Junto a los ojos, a la derecha.
            let r = 2.6 * self.mark_size / tab_size::QUIET_FACE;
            let center = (self.mark.0 + self.pending_side * self.mark_size * 0.3, self.mark.1);
            window.paint_quad(
                gpui::fill(bounds_of(&Rect::centered(center, r * 2.0, r * 2.0)), gpui::Hsla::from(rgb(tab_size::PENDING_DOT)).opacity(self.pending_pulse))
                    .corner_radii(Corners::all(px(r))),
            );
        }
        match &self.recording {
            Some((clock, color)) => self.paint_recording(clock, *color, self.rec_alpha, window, cx),
            None => self.paint_live(window, cx),
        }
        self.paint_privacy(window, cx);
        // Expressive: las fichas del grupo de la tira, bajo los íconos.
        for segment in &self.strip_segments {
            let [top_left, top_right, bottom_right, bottom_left] = segment.corners.map(px);
            window.paint_quad(gpui::fill(bounds_of(&segment.rect), segment.color).corner_radii(Corners {
                top_left,
                top_right,
                bottom_right,
                bottom_left,
            }));
        }
        self.paint_strip_labels(window, cx);
        let expressive = icons::expressive();
        for icon in self.strip_tools.iter().chain(&self.wheel_icons) {
            if let Some(art) = icon.art.clone() {
                // La carátula un poco más grande que un ícono (se lee como
                // imagen) y con el mismo fundido al entrar; en pausa, en gris.
                let side = icon.size * 1.3;
                let bounds = bounds_of(&Rect::centered(icon.center, side, side));
                let _ = window.paint_image(bounds, bounds, Corners::all(px(side * 0.24)), art, 0, self.paused);
                if icon.color.a < 0.99 {
                    window.paint_quad(
                        gpui::fill(bounds, self.skin.opacity(1.0 - icon.color.a))
                            .corner_radii(Corners::all(px(side * 0.24))),
                    );
                }
                continue;
            }
            // Expressive: Material Symbols, relleno el de la herramienta
            // abierta; lo que no tiene símbolo sigue en Lucide, más grueso.
            let themed = icons::styled(icon.path, expressive, icon.bold);
            let path: SharedString = match icon.path.strip_prefix("icons/") {
                Some(name) if icon.bold && themed == icon.path => format!("{BOLD_ICONS}{name}").into(),
                _ => themed.into(),
            };
            let _ = window.paint_svg(
                bounds_of(&Rect::centered(icon.center, icon.size, icon.size)),
                path,
                None,
                TransformationMatrix::unit(),
                icon.color,
                cx,
            );
        }
    }

    /// El nombre bajo cada ficha de la tira grande: 11 px medium, una línea y
    /// elipsis si no cabe.
    fn paint_strip_labels(&self, window: &mut Window, cx: &mut App) {
        let font = gpui::Font {
            family: fonts::UI.into(),
            features: gpui::FontFeatures::default(),
            fallbacks: None,
            weight: gpui::FontWeight::MEDIUM,
            style: gpui::FontStyle::Normal,
        };
        for label in &self.strip_labels {
            if label.color.a <= 0.01 {
                continue;
            }
            let shape = |window: &mut Window, text: &str| {
                let run = gpui::TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color: label.color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window.text_system().shape_line(text.to_string().into(), px(BIG_LABEL_SIZE), &[run], None)
            };
            let mut line = shape(window, &label.text);
            if f32::from(line.width) > label.max_w {
                let mut chars: Vec<char> = label.text.chars().collect();
                line = shape(window, "…");
                while chars.len() > 1 {
                    chars.pop();
                    let cut: String = chars.iter().collect();
                    let shorter = shape(window, &format!("{}…", cut.trim_end()));
                    if f32::from(shorter.width) <= label.max_w {
                        line = shorter;
                        break;
                    }
                }
            }
            let x = label.center.0 - f32::from(line.width) / 2.0;
            let _ = line.paint(point(px(x), px(label.center.1 - BIG_LABEL_H / 2.0)), px(BIG_LABEL_H), gpui::TextAlign::Left, None, window, cx);
        }
    }

    /// Carátula a la izquierda y onda a la derecha del tab, con lo que suena.
    fn paint_live(&self, window: &mut Window, cx: &mut App) {
        if self.live <= 0.02 {
            return;
        }
        let Some(center) = self.art_center else {
            return;
        };
        let disc = matches!(self.pill, PillShape::Disc { .. });
        let k = self.places.as_ref().map_or(1.0, |places| places.k);
        let base = if disc { LIVE_BADGE } else { LIVE_ART * k };
        let side = base * self.live * if self.art_hover { 1.15 } else { 1.0 };
        let bounds = bounds_of(&Rect::centered(center, side, side));
        let corner = if disc { side / 2.0 } else { 6. * self.live };
        if disc {
            // Un aro del color de la pill separa la insignia de la gota.
            window.paint_quad(
                gpui::fill(bounds_of(&Rect::centered(center, side + 4.0, side + 4.0)), self.skin)
                    .corner_radii(Corners::all(px(side / 2.0 + 2.0))),
            );
        }
        match self.art.clone() {
            Some(art) => {
                // En pausa, en gris.
                let _ = window.paint_image(bounds, bounds, Corners::all(px(corner)), art, 0, self.paused);
            }
            None => window.paint_quad(
                gpui::fill(bounds, self.palette.text.opacity(0.15 * self.live))
                    .corner_radii(Corners::all(px(corner))),
            ),
        }
        if self.paused {
            // Atenuada y con ▶: un clic la reanuda.
            window.paint_quad(
                gpui::fill(bounds, self.skin.opacity(0.45 * self.live)).corner_radii(Corners::all(px(corner))),
            );
            let icon = side * 0.6;
            let _ = window.paint_svg(
                bounds_of(&Rect::centered(center, icon, icon)),
                icons::themed("icons/play.svg").into(),
                None,
                TransformationMatrix::unit(),
                self.palette.text.opacity(self.live),
                cx,
            );
        }
        if !self.bars {
            return;
        }
        let level = (self.level * 1.6).clamp(0.08, 1.0);
        match self.pill {
            PillShape::Disc { center } => {
                // En la gota no caben barras: un aro que late con el sonido.
                let r = DISC_R + 3.0 + 5.0 * level;
                if let Some(ring) = ring_path(center.0, center.1, r, 1.5) {
                    window.paint_path(ring, self.palette.text.opacity(0.35 * self.live * level.max(0.3)));
                }
            }
            PillShape::Tab { edge, rect, .. } => {
                // Cuatro barras que siguen el nivel real, cada una con su
                // vaivén: a la derecha del tab, o abajo en los laterales.
                let privacy = if self.privacy.is_some() { 12.0 } else { 0.0 };
                let ordered = self
                    .places
                    .as_ref()
                    .and_then(|places| places.at(tab_size::RestItem::Wave));
                let (cx, cy) = if let Some(at) = ordered {
                    at
                } else if edge.is_vertical() {
                    (self.mark.0, rect.bottom() - 18.0 - privacy)
                } else {
                    (rect.right() - 26.0 - privacy, self.mark.1)
                };
                for i in 0..4 {
                    let phase = self.time * (6.0 + i as f32 * 1.7) + i as f32 * 1.3;
                    let wobble = 0.55 + 0.45 * phase.sin().abs();
                    let h = (4.0 + 14.0 * level * wobble) * self.live * k;
                    let x = cx + ((i as f32 - 1.5) * 6.0 - 1.5) * k;
                    window.paint_quad(
                        gpui::fill(
                            Bounds::new(point(px(x), px(cy - h / 2.0)), size(px(3. * k), px(h))),
                            self.palette.text.opacity(0.9 * self.live),
                        )
                        .corner_radii(Corners::all(px(1.5 * k))),
                    );
                }
            }
        }
    }

    /// El reloj de la izquierda: grabar, Pomodoro o Computadores. Un chip M3
    /// Expressive (contenedor tonal en píldora, LABEL_MEDIUM tabular): el
    /// punto y el texto van centrados en su ficha, con el mismo aire a cada
    /// lado, y el chip llena la ficha exacta (`RestItem::Clock`) para no
    /// pisar a los vecinos ni al borde del tab. Entra y sale con `alpha` (la
    /// presencia `clock`): el texto no salta de sitio a mitad de camino.
    /// En un costado o en la gota no cabe el reloj: solo el punto.
    fn paint_recording(&self, clock: &str, red: Hsla, alpha: f32, window: &mut Window, cx: &mut App) {
        let alpha = alpha.clamp(0.0, 1.0);
        if alpha <= 0.01 {
            return;
        }
        let k = self.places.as_ref().map_or(1.0, |places| places.k);
        // Expressive: el punto y el reloj van en un contenedor; el de la
        // grabación es el de error, con su punto en el color de error.
        let recording = red == Hsla::from(rgb(meetings::RECORD_RED));
        let container = if recording { self.tokens.recording } else { self.tokens.clock };
        let ink = container.map_or(self.palette.text, |(_, ink)| ink).opacity(alpha);
        let red = match (&self.tokens.scheme, recording) {
            (Some(scheme), true) => scheme.error,
            _ => red,
        }
        .opacity(alpha);
        // El chip M3: alto 22 con el punto de 8, texto de 12 y aire de 8 a
        // cada lado; entre el punto y el texto, 6.
        const CHIP_H: f32 = 22.0;
        const DOT: f32 = 8.0;
        const TEXT_GAP: f32 = 6.0;
        const EDGE_PAD: f32 = 8.0;
        let chip = |window: &mut Window, left: f32, right: f32, y: f32| {
            if let Some((bg, _)) = container {
                let h = CHIP_H * k;
                window.paint_quad(
                    gpui::fill(bounds_of(&Rect::new(left, y - h / 2.0, (right - left).max(h), h)), bg.opacity(alpha))
                        .corner_radii(Corners::all(px(h / 2.0))),
                );
            }
        };
        let dot = |window: &mut Window, center: (f32, f32)| {
            window.paint_quad(
                gpui::fill(bounds_of(&Rect::centered(center, DOT * k, DOT * k)), red).corner_radii(Corners::all(px(DOT * k / 2.0))),
            );
        };
        // Expressive: LABEL_MEDIUM con cifras tabulares (el reloj no baila);
        // Atic, mono de 11.
        let m3_clock = theme::pill_type(gpui_m3::theme::type_scale::LABEL_MEDIUM);
        let clock_size = m3_clock.map_or(11.0, |role| f32::from(role.size));
        let clock_font = m3_clock.map_or_else(|| gpui::font(crate::fonts::MONO), |role| crate::fonts::tabular(role.weight));
        // En el orden elegido: el punto y el reloj en su lugar, a escala.
        if let Some(places) = self.places.as_ref().filter(|places| places.vertical) {
            // En un costado no cabe el reloj: solo el punto.
            if let Some(at) = places.at(tab_size::RestItem::Clock) {
                let r = CHIP_H * k / 2.0;
                chip(window, at.0 - r, at.0 + r, at.1);
                dot(window, at);
            }
            return;
        }
        if let Some(places) = self.places.as_ref().filter(|places| !places.vertical) {
            if let Some(start) = places.start_of(tab_size::RestItem::Clock) {
                let y = places.cross;
                // La ficha que le toca (el tab ya creció a su medida): el
                // chip la llena entera y el contenido va centrado en ella.
                let w = places
                    .items
                    .iter()
                    .find(|(item, ..)| *item == tab_size::RestItem::Clock)
                    .map(|(_, _, w)| *w)
                    .unwrap_or(0.0);
                let size = clock_size * k;
                let run = gpui::TextRun {
                    len: clock.len(),
                    font: clock_font.clone(),
                    color: ink,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(clock.to_string().into(), px(size), &[run], None);
                let content = DOT * k + TEXT_GAP * k + f32::from(line.width);
                let content_x = start + (w - content) / 2.0;
                chip(window, start, start + w, y);
                dot(window, (content_x + DOT * k / 2.0, y));
                let height = size * 1.3;
                // Óptico: la caja de la línea trae aire bajo la base y el
                // texto se ve alto junto al punto; baja 1 px a su eje.
                let _ =
                    line.paint(point(px(content_x + DOT * k + TEXT_GAP * k), px(y - height / 2.0 + k)), px(height), gpui::TextAlign::Left, None, window, cx);
                return;
            }
        }
        match self.pill {
            PillShape::Tab { edge, rect, .. } if !edge.is_vertical() => {
                let y = self.mark.1;
                let size = clock_size * k;
                let run = gpui::TextRun {
                    len: clock.len(),
                    font: clock_font,
                    color: ink,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window
                    .text_system()
                    .shape_line(clock.to_string().into(), px(size), &[run], None);
                // Grabando, el tab toma el largo del de música (`tab_length`) y
                // el reloj va donde la carátula; si aun así no cabe antes de la
                // cara, solo el punto.
                // Fundida, en el ala derecha tras la marca (donde la carátula).
                let after = self.fused.filter(|notch| self.mark.0 > notch.right()).and(self.art_center);
                let dot_x = after.map_or(rect.x + 16.0 * k, |art| art.0 - LIVE_ART * k / 2.0 + DOT * k / 2.0);
                let text_x = dot_x + DOT * k / 2.0 + TEXT_GAP * k;
                let room = if after.is_some() { rect.right() } else { self.mark.0 - MARK_SIZE / 2.0 };
                let fits = text_x + f32::from(line.width) + EDGE_PAD * k <= room;
                if fits {
                    chip(window, dot_x - DOT * k / 2.0 - EDGE_PAD * k, text_x + f32::from(line.width) + EDGE_PAD * k, y);
                } else {
                    let r = DOT * k / 2.0 + EDGE_PAD * k;
                    chip(window, dot_x - r, dot_x + r, y);
                }
                dot(window, (dot_x, y));
                if !fits {
                    return;
                }
                let height = size * 1.3;
                let _ = line.paint(point(px(text_x), px(y - height / 2.0 + k)), px(height), gpui::TextAlign::Left, None, window, cx);
            }
            _ => {
                if let Some(center) = self.art_center {
                    let r = DOT * k / 2.0 + EDGE_PAD * k;
                    chip(window, center.0 - r, center.0 + r, center.1);
                    dot(window, center);
                }
            }
        }
    }

    /// El micrófono en uso (o el punto de la cámara), siempre junto a la cara:
    /// a su lado en el tab en reposo y, con la tira o el notch abiertos (la cara
    /// en el extremo), debajo de ella, hacia adentro del panel.
    fn paint_privacy(&self, window: &mut Window, cx: &mut App) {
        let Some(color) = self.privacy else {
            return;
        };
        let k = self.places.as_ref().map_or(1.0, |places| places.k);
        let side = tab_size::PRIVACY * k;
        let ordered = self.places.as_ref().and_then(|places| places.privacy_at());
        let center = match self.pill {
            PillShape::Tab { edge, .. } => {
                let (x, y) = self.mark;
                let reach = self.mark_size / 2.0 + tab_size::PRIVACY_GAP * k + side / 2.0;
                let beside = ordered.unwrap_or(if edge.is_vertical() { (x, y + reach) } else { (x + reach, y) });
                let below = match edge {
                    Edge::Top => (x, y + reach),
                    Edge::Bottom => (x, y - reach),
                    Edge::Left => (x + reach, y),
                    Edge::Right => (x - reach, y),
                };
                let open = self.privacy_open;
                (lerp(beside.0, below.0, open), lerp(beside.1, below.1, open))
            }
            PillShape::Disc { center } => (center.0 + DISC_R * 0.68, center.1 - DISC_R * 0.68),
        };
        if color == PRIVACY_MIC {
            let _ = window.paint_svg(
                bounds_of(&Rect::centered(center, side, side)),
                icons::styled("icons/mic.svg", true, true).into(),
                None,
                TransformationMatrix::unit(),
                gpui::Hsla::from(rgb(color)),
                cx,
            );
            return;
        }
        window.paint_quad(
            gpui::fill(bounds_of(&Rect::centered(center, 7.0 * k, 7.0 * k)), gpui::Hsla::from(rgb(color)))
                .corner_radii(Corners::all(px(3.5 * k))),
        );
    }

    /// Marca de Atic: una "a" minúscula con ojos que siguen al cursor.
    fn paint_mark(&self, window: &mut Window) {
        if self.mark_alpha <= 0.01 {
            return;
        }
        // Expressive: el contenedor de la cara, con la forma de su estado.
        if let Some(container) = &self.mark_container {
            container.paint(window, self.mark, pill_look::face_box(self.mark_size), self.mark_alpha);
        }
        let look = (self.mark, self.mark_size, self.eyes_only);
        let color = self.mark_ink.opacity(self.mark_alpha);
        paint_mark_at(window, look, self.eyes, self.blink, (self.update, self.pulse), color);
    }
}

/// La cámara de mentira (`PILL_FAKE_NOTCH`), encima de todo como la de
/// verdad, también del contenido del notch. Gris, para ver dónde termina ella
/// y dónde empieza la pill.
fn paint_fake_notch(window: &mut Window, notch: Rect) {
    let rect = Rect::new(notch.x, notch.y - 1.0, notch.w, notch.h + 1.0);
    let mut camera = liquid::Silhouette::new();
    camera.rounded_rect_corners(&rect, tab_corners(Edge::Top, 9.0f32.min(rect.h / 2.0)));
    if let Some(path) = camera.build() {
        window.paint_path(path, gpui::rgb(0x8a8a8a));
    }
}

/// Marca de Atic: una "a" minúscula con ojos que siguen al cursor.
///
/// Con `update` (cuánto y la fase del pulso) se vuelve el aviso verde de
/// actualización (`face::paint_update`).
fn paint_mark_at(
    window: &mut Window,
    (mark, size, eyes_only): ((f32, f32), f32, f32),
    eyes: (f32, f32),
    blink: f32,
    update: (f32, Option<f32>),
    color: Hsla,
) {
    if update.0 > 0.001 {
        let green = rgb(UPDATE_GREEN).into();
        face::paint_update(window, mark, size, face::pose_for(eyes, blink), update.0, update.1, color, green);
        return;
    }
    // Como cara, con todo el cuerpo (`face.rs`).
    face::paint_with_body(window, mark, size, face::pose_for(eyes, blink), color, 1.0 - eyes_only);
}

pub(crate) fn ring_path(cx: f32, cy: f32, r: f32, width: f32) -> Option<gpui::Path> {
    let mut builder = gpui::PathBuilder::stroke(px(width));
    builder.move_to(point(px(cx + r), px(cy)));
    builder.arc_to(
        point(px(r), px(r)),
        px(0.),
        false,
        true,
        point(px(cx - r), px(cy)),
    );
    builder.arc_to(
        point(px(r), px(r)),
        px(0.),
        false,
        true,
        point(px(cx + r), px(cy)),
    );
    builder.close();
    builder.build().ok()
}

impl Render for Pill {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.scale_factor = window.scale_factor();
        // Fundida con el notch o con Ahora suena sobre la carátula, el esquema
        // de la pill va oscuro aunque el tema sea claro.
        let media_shown = self.tool_peek_media_amount(Instant::now()) > 0.01
            || (self.panel_visible() && self.notch_tool == NotchTool::Media);
        let on_cover = media_shown && self.media.track().is_some_and(|t| t.backdrop.is_some());
        pill_look::set_force_dark(self.fused().is_some() || on_cover);
        if self.unrendered.1 {
            tracing::info!("la pill vuelve a dibujarse");
        }
        self.unrendered = (None, false);
        let fullscreen = self.capture.is_some()
            || self.board.is_some()
            || self.color.is_some()
            || self.flip.is_some();
        self.sync_work();
        self.sync_face_side(Instant::now());
        self.update_glass(Instant::now(), !fullscreen && !self.menu_mode);
        // La mira tapa todo, notch incluido: es lo que se está capturando.
        if let Some(view) = self.capture.clone() {
            return div().size_full().child(view).into_any_element();
        }
        if let Some(view) = self.board.clone() {
            return div().size_full().child(view).into_any_element();
        }
        if let Some(view) = self.color.clone() {
            return div().size_full().child(view).into_any_element();
        }
        if let Some(view) = self.flip.clone() {
            return div().size_full().child(view).into_any_element();
        }
        // Con la ventana todavía estirada o volviendo, la pill caería corrida.
        if self.span.is_some() {
            return div().size_full().into_any_element();
        }
        let now = Instant::now();
        // La bienvenida arma la tira con lo elegido, y la deja abierta para
        // verlas llegar.
        if let Some(layout) = onboarding::take_layout() {
            self.layout_changed(layout, cx);
        }
        if onboarding::take_landing() && matches!(self.home, Home::Docked { .. }) {
            // Se abre para mostrar la que llega y se recoge sola después.
            self.strip.set(1.0, now);
            self.strip_leave_at = Some(now + Duration::from_millis(1800));
        }
        let scrolling = self.ease_scroll(now, window, cx);
        let animating = self.advance(now) || scrolling;
        if animating {
            window.request_animation_frame();
        }
        if std::env::var_os("PILL_FPS").is_some() {
            self.fps.1 += 1;
            let gap = now.duration_since(self.fps_frames.0).as_secs_f32() * 1000.0;
            self.fps_frames.0 = now;
            // Solo cuenta entre cuadros seguidos: una pausa larga es reposo.
            if gap < 200.0 {
                self.fps_frames.1 = self.fps_frames.1.max(gap);
                self.fps_frames.2 += (gap > 20.0) as u32;
            }
            if now.duration_since(self.fps.0) >= Duration::from_secs(1) {
                let cpu = crate::code::main_thread_cpu_ms();
                eprintln!(
                    "fps {} animando={animating} rueda={:.0}ms pausa_max={:.0}ms atrasados={} cpu={:.0}ms",
                    self.fps.1, self.wheel_time, self.fps_frames.1, self.fps_frames.2, cpu - self.fps_frames.3
                );
                self.fps = (now, 0);
                self.fps_frames = (now, 0.0, 0, cpu);
            }
        }
        // Soltar el pin de la de la izquierda la saca: el notch se angosta y la
        // otra se corre a su lugar. Cerrado del todo, sin pareja.
        if let Some(pair) = self.pair {
            // Apiladas, la de arriba mide lo suyo (hasta su mitad).
            let top = if self.pair_right_leaving { self.notch_tool } else { pair };
            self.pair_top = self.tool_desired_height(top, cx).min(self.stacked_max().unwrap_or(f32::MAX));
            if self.pair_open.target() == 1.0 && self.panel_open && !self.tool_fixed(pair, cx) {
                self.pair_open.set(0.0, now);
            }
            if (self.pair_open.target() == 0.0 && self.pair_open.value(now) <= 0.001) || !self.panel_visible() {
                self.pair = None;
                self.pair_open.snap(0.0);
                self.pair_right_leaving = false;
            }
        }
        self.sync_panel_limits(cx);
        let desired = self.panel_desired_height(cx);
        if self.panel_visible() {
            self.notch_h.set(desired, now);
        } else {
            self.notch_h.snap(desired);
        }
        self.launcher_centered = self.launcher.read(cx).centered();
        // El notch siempre está arriba: la marca va a la izquierda de la franja.
        let mark_gap = true;
        if self.panel.read(cx).mark_gap != mark_gap {
            self.panel.update(cx, |panel, _| panel.mark_gap = mark_gap);
        }
        // Centrado no hay marca a su izquierda: va la lupa.
        let launcher_gap = mark_gap && !self.launcher_centered;
        // Sin notch y sin nada abierto: solo el estante de capturas y lo que se
        // esté arrastrando.
        if self.menu_mode && !self.panel_visible() && self.tab_hidden(now) {
            return div()
                .size_full()
                .relative()
                .children(self.notch_drag_element(now))
                .children(self.render_shelf(now, cx))
                .children(crate::pill_look::scope_m3(cx))
                .into_any_element();
        }
        let menu_alpha = self.menu_alpha(now);
        if self.launcher.read(cx).mark_gap != launcher_gap {
            self.launcher.update(cx, |panel, _| panel.mark_gap = launcher_gap);
        }
        if self.snippets.read(cx).mark_gap != mark_gap {
            self.snippets.update(cx, |panel, _| panel.mark_gap = mark_gap);
        }
        // La burbuja sale recién cuando el contenido del notch ya se ve.
        let content_shown = self
            .panel_shape(now)
            .is_some_and(|shape| shape.content >= 1.0);
        if self.toast.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.toast = None;
        }
        let wanted = if let Some((entry, _)) = &self.toast {
            Some(entry.clone())
        } else if self.panel_open && content_shown && self.notch_tool == NotchTool::Clipboard {
            self.panel.read(cx).preview().cloned()
        } else if !self.panel_visible() && self.peek.value(now) > 0.9 {
            match self.peek_hovered {
                Some(PeekHit::Row(row)) => self
                    .peek_entries
                    .get(row)
                    .filter(|entry| entry.worth_preview())
                    .cloned(),
                _ => None,
            }
        } else {
            None
        };
        match wanted {
            Some(entry) => {
                self.preview_entry = Some(entry);
                self.preview.set(1.0, now);
            }
            None => self.preview.set(0.0, now),
        }
        let frame = self.frame(now);
        let preview_content = frame
            .preview
            .as_ref()
            .zip(self.preview_entry.as_ref())
            .map(|(shape, entry)| render_preview(entry, shape, &frame.palette));
        let peek_content = self.peek_rect(now).map(|rect| {
            render_peek(
                &self.peek_entries,
                self.peek_hovered,
                rect,
                self.side_drawers(),
                segment(self.peek.value(now), 0.55, 0.45),
                now.duration_since(self.peek_shown_at).as_secs_f32(),
                &frame.palette,
            )
        });
        // Los contadores del tab, el vistazo de Agentes y la insignia de la tira.
        let tray_content = self.tray_elements(now, cx);
        // El contenido se monta apenas se abre (para que el buscador reciba el
        // foco) y aparece cuando el panel ya tiene su tamaño.
        let mark_on_top = self.panel_visible() && !(self.menu_mode && self.centered_launcher());
        let mark = (
            (frame.mark, frame.mark_size, frame.eyes_only),
            frame.eyes,
            frame.blink,
            (frame.update, frame.pulse),
            frame.mark_ink,
        );
        // Expressive: su contenedor va con ella también encima del panel.
        let mark_box = frame.mark_container.clone().map(|container| (container, pill_look::face_box(frame.mark_size)));
        let panel_content = frame
            .panel
            .as_ref()
            .map(|shape| (shape.rect, shape.content, shape.notch, shape.edge));
        // Con el vistazo de Ahora suena (al pasar por la carátula o al
        // deslizar), la carátula difuminada tiñe toda la forma.
        // El panel trae su propio fondo con la carátula: transformándose en
        // él, este se va mientras aquel aparece.
        // Lo que el vistazo comparte con el panel lo dibuja uno solo de los dos.
        let handoff = self.media_handoff();
        self.media_panel.update(cx, |panel, cx| panel.set_handoff(handoff, cx));
        // Fundida con el notch, el panel también ocupa la franja de la cámara
        // hasta la orilla: su fondo sube hasta ahí.
        let fused_notch = frame.fused;
        let fake_notch = frame.fake_notch;
        let lift = match (&panel_content, fused_notch) {
            (Some((rect, _, true, _)), Some(notch)) => (rect.y - geometry::under_notch(rect, &notch).y).max(0.0),
            _ => 0.0,
        };
        self.media_panel.update(cx, |panel, cx| panel.set_lift(lift, cx));
        // Flotando (sin notch o lejos de la orilla), la tarjeta es redonda arriba.
        let round = match &panel_content {
            Some((_, _, false, _)) => PANEL_CORNER,
            _ => 0.0,
        };
        self.media_panel.update(cx, |panel, cx| panel.set_round(round, cx));
        let music_fade = match self.media_peek_morph() {
            Some((fade, _)) => fade,
            None if self.panel_visible() => 0.0,
            None => 1.0,
        };
        let music_backdrop = match frame.pill {
            PillShape::Tab { rect, edge, .. } if !self.menu_mode && self.tool_peek_media_amount(now) * music_fade > 0.01 => {
                let rect = frame.fused.map_or(rect, |notch| geometry::under_notch(&rect, &notch));
                // Las esquinas del tab: en un costado, las que miran al
                // escritorio son redondas (arriba se desvanece antes de llegar).
                let radius = TAB_RADIUS.min(rect.w.min(rect.h) / 2.0);
                let corners = tab_corners(edge, radius);
                self.media
                    .track()
                    .and_then(|t| t.backdrop)
                    .map(|image| (rect, image, self.tool_peek_media_amount(now) * music_fade, corners))
            }
            _ => None,
        };
        // Mientras el notch crece, el contenido (ya a su tamaño final) se
        // recorta a la forma de este cuadro: sin esto, abriéndolo con el
        // scroll, se salía por los lados.
        let panel_clip = match frame.pill {
            // Naciendo de una ficha (`container_shape`): al largo del
            // contenedor, desde la orilla hasta su borde de abajo (todo eso
            // queda dentro de la forma).
            PillShape::Tab { edge: Edge::Top, rect, block: Some(block), .. } if self.notch_morph() < 0.999 => {
                let rect = frame.fused.map_or(rect, |notch| geometry::under_notch(&rect, &notch));
                Some(Rect::new(block.x, rect.y, block.w, block.bottom() - rect.y))
            }
            PillShape::Tab { rect, .. } if self.notch_morph() < 0.999 => {
                Some(frame.fused.map_or(rect, |notch| geometry::under_notch(&rect, &notch)))
            }
            _ => None,
        };
        let mark_dot = mark_on_top || !frame.hidden;
        let frame = std::rc::Rc::new(frame);
        let base = frame.clone();

        div()
            .size_full()
            .relative()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|pill, event: &MouseDownEvent, window, cx| {
                    pill.on_mouse_down(event, window, cx)
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|pill, _: &MouseUpEvent, window, cx| pill.release(window, cx)),
            )
            .on_scroll(cx.listener(|pill, event: &gpui::ScrollEvent, window, cx| {
                pill.on_scroll(event, window, cx)
            }))
            .child(
                div().size_full().opacity(menu_alpha).child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| base.paint_base(window),
                    )
                    .size_full(),
                ),
            )
            .children(music_backdrop.map(|(rect, image, amount, [tl, tr, br, bl])| {
                // La carátula difuminada sobre toda la forma, ya desvanecida
                // hacia abajo (no llega a las esquinas redondas), con un velo
                // que también se desvanece para que el texto claro se lea.
                let veil = gpui::linear_gradient(
                    180.,
                    gpui::linear_color_stop(gpui::black().opacity(0.3), 0.),
                    gpui::linear_color_stop(gpui::black().opacity(0.), 1.),
                );
                div()
                    .absolute()
                    .left(px(rect.x))
                    .top(px(rect.y))
                    .w(px(rect.w))
                    .h(px(rect.h))
                    .opacity(amount)
                    .rounded_tl(px(tl))
                    .rounded_tr(px(tr))
                    .rounded_br(px(br))
                    .rounded_bl(px(bl))
                    .overflow_hidden()
                    .child(media::backdrop_image(image))
                    .child(div().absolute().inset_0().bg(veil))
            }))
            .child(
                div().size_full().opacity(menu_alpha).child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, cx| frame.paint_top(window, cx),
                    )
                    .size_full(),
                ),
            )
            .when_some(panel_content, |root, (rect, alpha, notch, edge)| {
                // Cambiando de herramienta: la de antes se va primero y la
                // nueva entra después, bajando un poco hasta su sitio.
                let (switch_out, switch_in) = match self.tool_switch {
                    Some((old, at, shown)) => {
                        let t = now.duration_since(at).as_secs_f32() * 1000.0;
                        let out = shown * (1.0 - ease_smooth_out(segment(t, 0.0, SWITCH_MS * 0.45)));
                        let inn = switch_in(t);
                        // Agentes y Celular son el mismo panel: no hay otro que se vaya.
                        let other = Self::tool_entity(old) != Self::tool_entity(self.notch_tool);
                        ((other && out > 0.01).then_some((old, out)), inn)
                    }
                    None => (None, 1.0),
                };
                // El contenido queda recortado a la forma del notch: mientras
                // crece (al desplegar algo) no se sale por abajo. Las esquinas
                // redondas son las del lado que mira al escritorio, como el
                // tab (arriba, las de abajo).
                // Creciendo, la ventana es lo que ya cubre la forma; el
                // contenido va dentro en su lugar final.
                let window_rect = match panel_clip.filter(|_| notch) {
                    Some(clip) => {
                        let (x, y) = (clip.x.max(rect.x), clip.y.max(rect.y));
                        let (r, b) = ((clip.x + clip.w).min(rect.x + rect.w), (clip.y + clip.h).min(rect.y + rect.h));
                        Rect::new(x, y, (r - x).max(0.0), (b - y).max(0.0))
                    }
                    None => rect,
                };
                // Hasta la orilla, por arriba del notch: ahí sube el fondo
                // del panel (`MediaPanel::set_lift`).
                let window_rect = match fused_notch.filter(|_| notch) {
                    Some(notch) => geometry::under_notch(&window_rect, &notch),
                    None => window_rect,
                };
                let radius = TAB_RADIUS.min(window_rect.w.min(window_rect.h) / 2.0);
                let [tl, tr, br, bl] = tab_corners(edge, radius);
                // Lado a lado: la fijada a la izquierda, quieta. Abriéndose, la
                // nueva ya está en su lugar y aparece a medida que el notch se
                // ensancha; al soltar la fijada, esta se apaga y la otra se
                // corre a ocupar todo, con el mismo progreso que el ancho.
                let one = Self::panel_w(edge);
                // Las dos piezas en el lugar de cada una: (x, y, ancho, alto).
                // Arriba van lado a lado; en un costado, una sobre otra, con
                // el mismo coreografiado pero hacia abajo.
                let stacked = edge.is_vertical();
                let (pair_column, main_box, main_in) = match self.pair.filter(|_| notch) {
                    Some(pair) => {
                        let amount = self.pair_amount(now).clamp(0.0, 1.0);
                        let opening = self.pair_open.target() == 1.0;
                        let leaving_right = self.pair_right_leaving;
                        let fade = if opening { 1.0 } else { ease_smooth_out(amount) };
                        let (pair_box, main_box, shown) = if stacked {
                            let top = self.pair_top;
                            let below = top + PAIR_GAP;
                            if leaving_right {
                                // Se va la de abajo: la de arriba crece a todo.
                                let h = lerp(rect.h, top, amount);
                                ((0.0, below, rect.w, (rect.h - below).max(0.0)), (0.0, 0.0, rect.w, h), 1.0)
                            } else if opening {
                                let shown = ease_smooth_out(segment(amount, 0.35, 0.65));
                                ((0.0, 0.0, rect.w, top), (0.0, below, rect.w, (rect.h - below).max(0.0)), shown)
                            } else {
                                // Se va la de arriba: la otra sube a ocupar todo.
                                let y = below * amount;
                                ((0.0, 0.0, rect.w, top), (0.0, y, rect.w, (rect.h - y).max(0.0)), 1.0)
                            }
                        } else if leaving_right {
                            ((one + PAIR_GAP, 0.0, one, rect.h), (0.0, 0.0, one, rect.h), 1.0)
                        } else if opening {
                            ((0.0, 0.0, one, rect.h), (one + PAIR_GAP, 0.0, one, rect.h), ease_smooth_out(segment(amount, 0.35, 0.65)))
                        } else {
                            ((0.0, 0.0, one, rect.h), ((one + PAIR_GAP) * amount, 0.0, one, rect.h), 1.0)
                        };
                        let (x, y, w, h) = pair_box;
                        let column = div()
                            .absolute()
                            .left(px(x))
                            .top(px(y))
                            .w(px(w))
                            .h(px(h))
                            .overflow_hidden()
                            .opacity(fade)
                            .child(self.tool_view(pair, cx));
                        (Some(column), main_box, shown)
                    }
                    None => (None, (0.0, 0.0, rect.w, rect.h), 1.0),
                };
                let (main_x, main_y, main_w, main_h) = main_box;
                // Sin notch, las acciones rápidas al pie de la tarjeta, con
                // cualquier herramienta abierta.
                let quick_h = self.menu_quick_h();
                let main_h = (main_h - quick_h).max(0.0);
                let quick = (quick_h > 0.0).then(|| {
                    div()
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .w_full()
                        .h(px(quick_h))
                        .child(self.menu_quick(cx))
                });
                root.child(
                    div()
                        .absolute()
                        .left(px(window_rect.x))
                        .top(px(window_rect.y))
                        .w(px(window_rect.w))
                        .h(px(window_rect.h))
                        .overflow_hidden()
                        .when(notch, |el| {
                            el.rounded_tl(px(tl))
                                .rounded_tr(px(tr))
                                .rounded_br(px(br))
                                .rounded_bl(px(bl))
                        })
                        .when(!notch, |el| el.rounded(px(PANEL_CORNER)))
                        .opacity(alpha)
                        .child(
                            div()
                                .absolute()
                                .left(px(rect.x - window_rect.x))
                                .top(px(rect.y - window_rect.y))
                                .w(px(rect.w))
                                .h(px(rect.h))
                                .children(pair_column)
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(main_y))
                                        .left(px(main_x))
                                        .w(px(main_w))
                                        .h(px(main_h))
                                        .opacity(main_in)
                                        .children(switch_out.map(|(old, fade)| {
                                            div().absolute().inset_0().opacity(fade).child(self.tool_view(old, cx))
                                        }))
                                        .child(
                                            div()
                                                .absolute()
                                                .inset_0()
                                                .top(px(SWITCH_SLIDE * (1.0 - switch_in)))
                                                .opacity(switch_in)
                                                .child(self.tool_view(self.notch_tool, cx)),
                                        ),
                                )
                                .children(quick),
                        ),
                )
            })
            // La marca otra vez, encima del contenido del notch: un panel con
            // fondo (la portada de Ahora suena) la taparía.
            // Sin notch se va con la tarjeta: si no, quedaba sola al cerrarla.
            .when(mark_on_top, |root| {
                root.child(
                    div().absolute().inset_0().opacity(menu_alpha).child(
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                if let Some((container, side)) = &mark_box {
                                    container.paint(window, mark.0 .0, *side, 1.0);
                                }
                                paint_mark_at(window, mark.0, mark.1, mark.2, mark.3, mark.4)
                            },
                        )
                        .absolute()
                        .inset_0(),
                    ),
                )
            })
            .children(fake_notch.map(|notch| {
                canvas(|_, _, _| {}, move |_, _, window, _| paint_fake_notch(window, notch))
                    .absolute()
                    .inset_0()
            }))
            .children(self.drop_zone(now, cx))
            .children(peek_content)
            .children(tray_content)
            .children(self.hang_element(now))
            .children(self.dict_element(now, cx))
            .children(self.usage_element(now, cx))
            .children(self.tool_peek_element(now, cx))
            .children({
                // El tutorial calla su ejemplo mientras se usa la pill, y avisa
                // si hay algo abierto que impide el paso.
                let near = self.cursor.is_some_and(|c| self.over_pill(c, now, 70.0)) || self.press.is_some();
                // Lo que ocupa la pill ahora (el notch abierto, la tira o la
                // gota), para poner el texto del tutorial al lado y no encima.
                let taken = match (self.panel_shape(now), self.shape(now)) {
                    (Some(panel), _) => panel.rect,
                    (None, PillShape::Tab { rect, .. }) => rect,
                    (None, PillShape::Disc { center }) => Rect::centered(center, DISC_R * 2.0, DISC_R * 2.0),
                };
                let taken = (taken.x, taken.y, taken.w, taken.h);
                onboarding::pill_state(near, self.panel_visible(), self.wheel_visible(), taken, self.monitor.w, self.notch.is_some());
                // En Mac el origen de la ventana ya va en puntos; en Windows, en
                // píxeles físicos.
                let scale = if cfg!(target_os = "macos") { 1.0 } else { self.scale_factor };
                let origin = self.overlay.as_ref().and_then(|o| o.origin()).map_or((0.0, 0.0), |(x, y)| (x as f32 / scale, y as f32 / scale));
                let reduced = self.reduced_motion || gpui_m3::MotionSettings::get(cx).reduced;
                onboarding::overlay(origin, self.mark_center(now), reduced, window)
            })
            .children(self.strip_hint_element(now))
            .children(self.wheel_label_element(now))
            .children(self.resize_element(now))
            .children(preview_content)
            .children(self.notch_drag_element(now))
            .children(self.render_shelf(now, cx))
            .children((dev::on() && mark_dot).then(|| {
                // La pill de desarrollo: un punto naranjo en la esquina de la cara.
                let (x, y) = self.mark_center(now);
                let dot = 6.0;
                div()
                    .absolute()
                    .left(px(x + MARK_SIZE / 2.0 - dot / 2.0))
                    .top(px(y + MARK_SIZE / 2.0 - dot / 2.0))
                    .size(px(dot))
                    .rounded_full()
                    .bg(rgb(0xff8a3d))
            }))
            // En Expressive, gpui-m3 dibuja vistazos y paneles con el esquema de la pill.
            .children(crate::pill_look::scope_m3(cx))
            .into_any_element()
    }
}

/// Lo que se escribe en el portapapeles al pegar una entrada.
fn clipboard_item(entry: &clipboard::Entry) -> Option<ClipboardItem> {
    Some(match &entry.content {
        Content::Text(text) => ClipboardItem::new_string(text.to_string()),
        Content::Color(label, _) => ClipboardItem::new_string(label.to_string()),
        Content::Image(picture) => match picture.load() {
            Ok(image) => ClipboardItem::new_image(&image),
            Err(error) => {
                eprintln!("no se pudo leer la imagen {}: {error}", entry.key);
                return None;
            }
        },
    })
}

/// Las filas del vistazo, dentro del notch estirado bajo la franja.
fn render_peek(
    entries: &[clipboard::Entry],
    hovered: Option<PeekHit>,
    rect: Rect,
    // En el bloque angosto de un costado la ayuda junto al título no cabe.
    narrow: bool,
    alpha: f32,
    // Segundos desde que bajó: el mismo reloj que los vistazos de
    // `peeks.rs`, así las letras y las filas se toman su tiempo.
    intro: f32,
    palette: &Palette,
) -> gpui::AnyElement {
    if let Some(s) = pill_look::content_scheme() {
        return render_peek_m3(entries, hovered, rect, narrow, alpha, intro, s);
    }
    use gpui_m3::theme::type_scale;
    let now = chrono::Local::now();
    let text = palette.text;
    let rows = entries.iter().enumerate().map(|(index, entry)| {
        let leading = match &entry.content {
            Content::Image(picture) => div()
                .w(px(30.))
                .h(px(22.))
                .rounded(px(5.))
                .overflow_hidden()
                .child(crate::release::scoped(
                    SharedString::from(format!("peek-thumb-{}", entry.key)),
                    picture.view().size_full().object_fit(gpui::ObjectFit::Cover),
                ))
                .into_any_element(),
            Content::Color(_, color) => div()
                .size(px(16.))
                .mx(px(7.))
                .rounded(px(4.))
                .bg(*color)
                .into_any_element(),
            Content::Text(_) => match entry.source_icon.clone() {
                Some(icon) => div()
                    .w(px(30.))
                    .flex()
                    .justify_center()
                    .child(img(icon).size(px(16.)))
                    .into_any_element(),
                None => div()
                    .w(px(30.))
                    .flex()
                    .justify_center()
                    .child(
                        svg()
                            .path(icons::themed("icons/type.svg"))
                            .size(px(13.))
                            .text_color(palette.muted.opacity(0.7)),
                    )
                    .into_any_element(),
            },
        };
        let when = match history::day_of(entry.created_ms, now) {
            history::Day::Yesterday => i18n::tf(
                "pill.clipboard.yesterdayAt",
                &[("time", &history::short_when(entry.created_ms, now))],
            ),
            _ => history::short_when(entry.created_ms, now).to_string(),
        };
        // Las filas caen a su sitio una tras otra mientras el vistazo baja,
        // como en los de las otras herramientas (`peeks.rs`).
        let enter = anim::ease_smooth_out(segment(intro, 0.10 + index as f32 * 0.055, 0.42));
        div()
            .relative()
            .top(px(-7.0 * (1.0 - enter)))
            .opacity(enter)
            .h(px(PEEK_ROW))
            .mx(px(6.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(10.))
            .child(leading)
            .when(entry.secret, |el| {
                el.child(
                    svg()
                        .path(icons::themed("icons/lock.svg"))
                        .size(px(11.))
                        .flex_none()
                        .text_color(palette.muted),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pill_text(12., type_scale::BODY_SMALL)
                    .when(entry.looks_like_code(), |el| {
                        el.font_family(crate::fonts::MONO).text_size(px(11.))
                    })
                    .child(entry.preview.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .small_text(10.)
                    .text_color(palette.muted.opacity(0.7))
                    .child(when),
            )
            // El realce se funde (los clics los decide `peek_hit`; esto es
            // solo cómo se ve).
            .fx(("clip-peek-row-fx", index), move |el, h| {
                el.bg(h.mix(text.opacity(0.0), text.opacity(0.08)))
            })
            .lit(hovered == Some(PeekHit::Row(index)))
    });
    let faint = pill_look::ink(0x8f8f86);
    let title = div()
        .h(px(PEEK_PAD))
        .flex_none()
        .px(px(14.))
        .flex()
        .items_center()
        .gap(px(7.))
        .child(
            svg()
                .path(icons::themed("icons/clipboard.svg"))
                .size(px(13.))
                .text_color(palette.muted)
                .opacity(anim::ease_smooth_out(segment(intro, 0.10, 0.42))),
        )
        .child(
            div()
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                // Como el título de los otros vistazos (`peeks.rs`).
                .pill_text_em(12., type_scale::TITLE_MEDIUM)
                .child(peeks::falling("Portapapeles", intro)),
        )
        .child(div().flex_1())
        .when(!narrow, |el| {
            el.child(
                div()
                    .small_text(10.5)
                    .text_color(faint)
                    .opacity(anim::ease_smooth_out(segment(intro, 0.35, 0.25)))
                    .child("clic pega · arrastra a otra app"),
            )
        });
    let footer_on = hovered == Some(PeekHit::Footer);
    let footer = div()
        .h(px(PEEK_FOOTER))
        .mx(px(6.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(px(10.))
        .pill_text(11., type_scale::LABEL_LARGE)
        .opacity(anim::ease_smooth_out(segment(intro, 0.30, 0.3)))
        .fx("clip-peek-footer-fx", move |el, h| {
            let fg = h.mix(faint, text);
            el.text_color(fg)
                .child("Ver todo el portapapeles")
                .child(
                    svg()
                        .path(icons::themed("icons/arrow-up-right.svg"))
                        .size(px(11.))
                        .text_color(fg)
                        .ml(px(5. + 2.0 * h.t)),
                )
        })
        .lit(footer_on);
    div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.w))
        .h(px(rect.h))
        .overflow_hidden()
        .opacity(alpha)
        .flex()
        .flex_col()
        .font_family(crate::fonts::UI)
        .text_color(palette.text)
        .child(title)
        .when(entries.is_empty(), |el| {
            el.child(
                div()
                    .h(px(PEEK_ROW))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .pill_text(11., type_scale::BODY_SMALL)
                    .text_color(palette.muted)
                    .child("Todavía no has copiado nada"),
            )
        })
        .children(rows)
        .child(footer)
        .into_any_element()
}

/// El vistazo del portapapeles en M3 Expressive, con el lenguaje de los demás
/// (`peeks.rs`): el título con su ícono en el acento, las últimas copiadas
/// como lista agrupada (como las filas del panel, `clipboard.rs`) y «Ver todo
/// el portapapeles» como botón tonal. Solo dibuja: el clic (pega), el arrastre
/// y el pie los decide `peek_hit`, con las medidas de `peek_row_footer`.
fn render_peek_m3(
    entries: &[clipboard::Entry],
    hovered: Option<PeekHit>,
    rect: Rect,
    narrow: bool,
    alpha: f32,
    intro: f32,
    s: gpui_m3::Scheme,
) -> gpui::AnyElement {
    use gpui_m3::theme::corner;
    use gpui_m3::theme::type_scale::{self, TypeScaleExt};
    const LEAD: f32 = 32.0;
    let now = chrono::Local::now();
    // La entrada escalonada de los otros vistazos en Expressive
    // (`peeks::Motion::enter`): con el resorte de efectos, sin sobrepaso.
    let enter = move |i: usize| {
        let delay = 0.06 + i as f32 * 0.035;
        anim::spring_progress(SpringKind::Effects, Duration::from_secs_f32((intro - delay).max(0.0)))
    };
    let n = entries.len();
    let rows = entries.iter().enumerate().map(|(index, entry)| {
        let tonal = |bg: Hsla, child: gpui::AnyElement| {
            div()
                .size(px(LEAD))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(corner::M)
                .bg(bg)
                .overflow_hidden()
                .child(child)
        };
        let icon = |path: &'static str, color: Hsla| {
            svg().path(icons::themed(path)).size(px(18.)).text_color(color).into_any_element()
        };
        let leading = match &entry.content {
            Content::Image(picture) => tonal(
                s.surface_container_highest,
                crate::release::scoped(
                    SharedString::from(format!("peek-thumb-{}", entry.key)),
                    picture.view().size_full().object_fit(gpui::ObjectFit::Cover),
                )
                .into_any_element(),
            ),
            Content::Color(_, color) => tonal(*color, div().into_any_element())
                .border_1()
                .border_color(s.outline_variant),
            Content::Text(_) if entry.secret => {
                tonal(s.tertiary_container, icon("icons/lock.svg", s.on_tertiary_container))
            }
            Content::Text(_) => match entry.source_icon.clone() {
                Some(app) => tonal(s.surface_container_highest, img(app).size(px(20.)).into_any_element()),
                None => tonal(
                    s.secondary_container,
                    icon(
                        if entry.looks_like_code() { "icons/code.svg" } else { "icons/type.svg" },
                        s.on_secondary_container,
                    ),
                ),
            },
        };
        let (headline, supporting) = peek_labels_m3(entry);
        let when = match history::day_of(entry.created_ms, now) {
            history::Day::Yesterday => i18n::tf(
                "pill.clipboard.yesterdayAt",
                &[("time", &history::short_when(entry.created_ms, now))],
            ),
            _ => history::short_when(entry.created_ms, now).to_string(),
        };
        let code = entry.looks_like_code() && !entry.secret;
        let e = enter(index + 1);
        let (first, last) = (index == 0, index + 1 == n);
        div()
            .h(px(PEEK_ROW_M3))
            .px(px(PEEK_SIDE_M3))
            .pb(px(PEEK_GAP_M3))
            .relative()
            .top(px(-6.0 * (1.0 - e)))
            .opacity(e)
            .child(
                div()
                    .size_full()
                    .pl(px(6.))
                    .pr(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(leading)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .type_style(type_scale::BODY_MEDIUM)
                                    .text_color(s.on_surface)
                                    .when(code, |el| el.font_family(crate::fonts::MONO).text_size(px(12.)))
                                    .child(headline),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .type_style(type_scale::BODY_SMALL)
                                    .text_color(s.on_surface_variant)
                                    .child(supporting),
                            ),
                    )
                    .child(peeks::tabular(
                        div()
                            .flex_none()
                            .type_style(type_scale::LABEL_SMALL)
                            .text_color(s.on_surface_variant)
                            .child(when),
                    ))
                    // Esquinas grandes afuera del grupo y chicas entre filas;
                    // apretada, se cuadra. El realce lo pone `peek_hit`.
                    .fx_cx(("clip-peek-row-fx", index), move |el, h, window, cx| {
                        let (top, bottom) = hover::m3_press_radii(h, first, last, hover::M3_GROUP_RADII, window, cx);
                        el.rounded_tl(px(top))
                            .rounded_tr(px(top))
                            .rounded_bl(px(bottom))
                            .rounded_br(px(bottom))
                            .bg(hover::m3_layer(s.surface_container_high, s.on_surface, h))
                    })
                    .lit(hovered == Some(PeekHit::Row(index))),
            )
    });
    let title = div()
        .h(px(PEEK_PAD))
        .flex_none()
        .px(px(PEEK_SIDE_M3))
        .flex()
        .items_center()
        .gap(px(7.))
        .child(
            svg()
                .path(icons::themed("icons/clipboard.svg"))
                .size(px(16.))
                .text_color(s.primary)
                .opacity(enter(0)),
        )
        .child(
            div()
                .type_emphasized(type_scale::TITLE_MEDIUM)
                .text_color(s.on_surface)
                .child(peeks::falling("Portapapeles", intro)),
        )
        .child(div().flex_1())
        .when(!narrow, |el| {
            el.child(
                div()
                    .type_style(type_scale::LABEL_SMALL)
                    .text_color(s.on_surface_variant)
                    .opacity(anim::ease_smooth_out(segment(intro, 0.35, 0.4)))
                    .child("clic pega · arrastra a otra app"),
            )
        });
    // Sin nada copiado, el estado vacío de los otros vistazos, del alto de
    // una fila (lo que mide `peek_height` con la lista vacía).
    let empty = entries.is_empty().then(|| {
        let e = enter(1);
        div()
            .h(px(PEEK_ROW_M3 - PEEK_GAP_M3))
            .mx(px(PEEK_SIDE_M3))
            .mb(px(PEEK_GAP_M3))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(corner::L)
            .bg(s.surface_container_high)
            .relative()
            .top(px(-6.0 * (1.0 - e)))
            .opacity(e)
            .child(
                gpui_m3::Shape::new(gpui_m3::ShapeName::Cookie7)
                    .size(px(LEAD))
                    .color(s.secondary_container)
                    .child(
                        svg()
                            .path(icons::themed("icons/clipboard.svg"))
                            .size(px(16.))
                            .text_color(s.on_secondary_container),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .type_emphasized(type_scale::TITLE_SMALL)
                            .text_color(s.on_surface)
                            .child(i18n::t("pill.peeks.emptyClipTitle")),
                    )
                    .child(
                        div()
                            .truncate()
                            .type_style(type_scale::BODY_SMALL)
                            .text_color(s.on_surface_variant)
                            .child(i18n::t("pill.peeks.emptyClipHint")),
                    ),
            )
    });
    // «Ver todo» como el «Abrir …» de los otros vistazos: botón tonal.
    let footer = div()
        .h(px(PEEK_FOOTER_M3))
        .px(px(PEEK_SIDE_M3))
        .flex()
        .items_center()
        .opacity(anim::ease_smooth_out(segment(intro, 0.30, 0.4)))
        .child(
            div()
                .h(px(28.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .type_style(type_scale::LABEL_LARGE)
                .bg(s.secondary_container)
                .fx("clip-peek-footer-fx", move |el, h| {
                    let fg = s.on_secondary_container;
                    el.text_color(fg)
                        .bg(hover::m3_layer(s.secondary_container, fg, h))
                        .child("Ver todo el portapapeles")
                        .child(
                            svg()
                                .path(icons::themed("icons/arrow-up-right.svg"))
                                .size(px(11.))
                                .text_color(fg)
                                .ml(px(2.0 * h.t)),
                        )
                })
                .lit(hovered == Some(PeekHit::Footer)),
        );
    div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.w))
        .h(px(rect.h))
        .overflow_hidden()
        .opacity(alpha)
        .flex()
        .flex_col()
        .font_family(crate::fonts::UI)
        .text_color(s.on_surface)
        .child(title)
        .children(empty)
        .children(rows)
        .child(footer)
        .into_any_element()
}

/// Los dos renglones de una fila del vistazo en Expressive: lo copiado y,
/// debajo, qué es. De una imagen, arriba solo su medida («504×506»).
fn peek_labels_m3(entry: &clipboard::Entry) -> (SharedString, &'static str) {
    match &entry.content {
        Content::Image(_) => {
            let prefix = i18n::t("pill.clipboard.imageLabel").split('{').next().unwrap_or_default();
            let size = entry
                .preview
                .strip_prefix(prefix)
                .filter(|rest| !prefix.is_empty() && !rest.is_empty())
                .map(|rest| SharedString::from(rest.to_string()))
                .unwrap_or_else(|| entry.preview.clone());
            (size, i18n::t("pill.peeks.clipImage"))
        }
        Content::Color(..) => (entry.preview.clone(), i18n::t("pill.peeks.clipColor")),
        Content::Text(_) if entry.secret => (entry.preview.clone(), i18n::t("pill.peeks.clipSecret")),
        Content::Text(_) if entry.looks_like_code() => (entry.preview.clone(), i18n::t("pill.peeks.clipCode")),
        Content::Text(_) => (entry.preview.clone(), i18n::t("pill.peeks.clipText")),
    }
}

/// Lo de adentro de la burbuja: la imagen entera, el color o el texto
/// completo (con los secretos ocultos).
fn render_preview(
    entry: &clipboard::Entry,
    shape: &PreviewShape,
    palette: &Palette,
) -> gpui::AnyElement {
    use gpui_m3::theme::type_scale;
    let rect = shape.rect;
    let frame = div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(PREVIEW_W))
        .h(px(PREVIEW_H))
        .opacity(shape.content)
        .p(px(PREVIEW_PAD))
        .flex()
        .flex_col()
        .gap(px(8.))
        .font_family(crate::fonts::UI)
        .text_color(palette.text);
    let caption = |text: String| {
        div()
            .flex_none()
            .small_text(10.)
            .text_color(palette.muted)
            .truncate()
            .child(text)
    };
    match &entry.content {
        Content::Image(picture) => frame
            .child(
                div().flex_1().min_h_0().rounded(px(10.)).overflow_hidden().child(crate::release::scoped(
                    SharedString::from(format!("hover-thumb-{}", entry.key)),
                    picture.view().size_full().object_fit(gpui::ObjectFit::Contain),
                )),
            )
            .child(caption(entry.preview.to_string())),
        Content::Color(label, color) => frame
            .child(div().flex_1().rounded(px(10.)).bg(*color))
            .child(div().pill_text(14., type_scale::BODY_MEDIUM).child(label.clone())),
        Content::Text(_) => frame
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .pill_text(12., type_scale::BODY_SMALL)
                    .line_height(px(17.))
                    .when(entry.looks_like_code(), |el| {
                        el.font_family(crate::fonts::MONO).text_size(px(11.))
                    })
                    .child(entry.shown.clone()),
            )
            .when(entry.secret, |el| {
                el.child(caption(i18n::t("pill.clipboard.hiddenSecret").into()))
            }),
    }
    .into_any_element()
}

/// `--native` (lo pasa el instalador): la pill es la principal. Enciende
/// `native_pill` en `config.json` para que la app de Tauri deje su overlay,
/// sus atajos y lo demás en manos de la pill.
fn claim_native_pill() {
    let Ok(dirs) = atic_core::AppDirs::new() else {
        return;
    };
    let path = dirs.config_path();
    let mut cfg = atic_core::Config::load(&path);
    if cfg.native_pill {
        return;
    }
    cfg.native_pill = true;
    match cfg.save(&path) {
        Ok(()) => tracing::info!("native_pill encendido: la pill es la principal"),
        Err(error) => tracing::warn!(%error, "no se pudo encender native_pill"),
    }
}

/// Sin su ventana la app no sirve: deja el motivo en el log y sale, en vez de
/// entrar en pánico.
/// Solo Atic Code, sin la pill: `CODE_ALONE=1` o la app `Atic Code.app`.
fn code_alone() -> bool {
    // Una copia aislada nunca es la pill: no toma atajos, portapapeles ni barra.
    if isolated() {
        return true;
    }
    #[cfg(target_os = "macos")]
    if platform::is_code_app() {
        return true;
    }
    std::env::var_os("CODE_ALONE").is_some()
}

/// Una segunda copia para mirarla (`ATIC_DATA_DIR`, ver `docs/VER_LA_APP.md`): con sus datos
/// aparte y sin tocar nada de la que esté en uso.
fn isolated() -> bool {
    atic_core::paths::isolated_data_dir().is_some()
}

fn quit_on_error(what: &str, error: anyhow::Error, cx: &mut App) {
    tracing::error!(error = format!("{error:#}"), "{what}");
    cx.quit();
}

/// Lee las llaves del llavero al iniciar, en otro hilo: si macOS pide permiso,
/// lo pide ahora y no al abrir Ajustes o Reuniones después. La pill de dev de
/// Mac las copia a `secrets.dev.json` (cada build tiene otra firma y el
/// llavero volvería a preguntar).
fn preload_secrets() {
    #[cfg(all(debug_assertions, target_os = "macos"))]
    if let Ok(dirs) = atic_core::AppDirs::new() {
        atic_core::secrets::enable_dev_mirror(dirs.config_path().with_file_name("secrets.dev.json"));
    }
    let started = std::thread::Builder::new().name("secrets-preload".into()).spawn(atic_core::secrets::preload);
    if let Err(err) = started {
        tracing::warn!("llavero: no se pudo leer al iniciar: {err}");
    }
}

fn main() {
    // `PILL_SELFTEST=arranque`: la autoprueba (`selftest.rs`). Antes del log,
    // del candado y de cerrar la instalada, para correr junto a la pill abierta.
    if let Some(mode) = selftest::requested() {
        selftest::run(&mode);
    }
    // La pill de `scripts/pill-hot-mac.sh`: se relanza responsable de sí misma
    // para tener sus propios permisos (`platform/macos/hot_reload.rs`).
    #[cfg(target_os = "macos")]
    platform::hot_reload::relaunch_disclaimed();
    // Vive hasta que `main` termina: soltarlo antes pierde las últimas líneas.
    let _log_guard = init_log();
    // `CODE_ALONE=1` (o `Atic Code.app`) abre solo la ventana de Atic Code: no
    // pelea atajos ni portapapeles con la pill que ya esté corriendo.
    let alone = code_alone();
    // Atic Code sola no convive con otra (`single_instance::acquire_code`): si ya hay
    // una, se trae esa al frente. Las de capturas (`CODE_OPEN`) van con su propio
    // cliente y sin hub, y sí conviven.
    let _code_instance = if alone && !isolated() && std::env::var_os("CODE_OPEN").is_none() {
        let Some(guard) = single_instance::acquire_code().or_else(restart::acquire_code_after_restart) else {
            tracing::info!("ya hay un Atic Code abierto en esta sesión: se trae ese al frente");
            #[cfg(target_os = "macos")]
            platform::activate_other_code_app();
            return;
        };
        Some(guard)
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    if !alone && !platform::prepare_dev_start() {
        return;
    }
    // Tras `restart::now`, la nueva espera a que la vieja suelte el candado.
    // La copia aislada y Atic Code sola no toman el candado: si lo tuvieran, la pill de
    // verdad no podría abrirse (macOS reabre Atic Code al iniciar sesión, antes que la pill).
    let Some(_instance) = (!single_instance::takes_pill_lock(isolated(), alone))
        .then(single_instance::Guard::none)
        .or_else(single_instance::acquire)
        .or_else(restart::acquire_after_restart)
    else {
        tracing::info!("ya hay una pill corriendo en esta sesión");
        // Abrirla otra vez (menú Inicio) abre Atic, como en Tauri. No cuando
        // la lanza la propia app de Tauri al arrancar: ya está abriéndose.
        if !std::env::args().any(|arg| arg == "--from-atic") {
            tray_icon::wake_running();
        }
        return;
    };
    // Antes de que cualquier herramienta lea sus preferencias.
    if !isolated() {
        paths::migrate();
    }
    // El OCR del texto arma sus modelos la primera vez (~5 s). Se adelanta acá,
    // antes de que haya ventanas ni GPU trabajando: en un proceso ya cargado el
    // modo preciso de Vision falla (E5RT) y queda el rápido.
    #[cfg(target_os = "macos")]
    crate::ocr::prewarm();
    // En macOS la `.app` es la app (no hay instalador que pase `--native`):
    // guarda el portapapeles y toma los atajos, como la nativa de Windows.
    #[cfg(target_os = "macos")]
    let bundled_mac = platform::bundled() && !dev::on();
    #[cfg(not(target_os = "macos"))]
    let bundled_mac = false;
    if !alone && (std::env::args().any(|arg| arg == "--native") || bundled_mac) {
        claim_native_pill();
    }
    i18n::init();
    if !isolated() {
        preload_secrets();
    }
    #[cfg(target_os = "macos")]
    platform::startup();
    // Después del PATH del shell (macOS): las consolas y agentes lo toman sin leer el disco.
    atic_agents::exe::warm_path_cache();
    // El historial del portapapeles y la limpieza son de la pill: Atic Code sola no
    // los duplica.
    if !alone {
        clipboard_owner::start();
        paste_queue::start();
        housekeeping::spawn();
        storage_saver::start();
    }
    // El hub (acciones y delegación para `atic-mcp`) vive lo que la pill, con Atic Code abierto o no.
    // La copia aislada no atiende a nadie ni levanta agentes.
    if !isolated() {
        code::hub::start();
        // El agente de Atic Code queda corriendo antes de abrir su ventana (si ya se usó).
        code::warm_up();
    }
    config_watch::spawn();
    tweak::spawn();
    if !alone {
        system::low_disk::spawn();
    }
    if !dev::on() && !alone {
        updater::spawn();
        headcount::spawn();
    }
    gpui_platform::application().with_assets(Assets).run(|cx: &mut App| {
        cx.on_app_quit(|_| {
            code::hub::stop();
            code::app_view::stop_all();
            // Lo que se esté comprobando muere con la app, con sus procesos hijos.
            code::checks::kill_all();
            phone::stop();
            computers::stop();
            code::link::unpublish_links();
            async {}
        })
        .detach();
        text_input::bind_keys(cx);
        text_area::bind_keys(cx);
        gpui_m3::init(cx);
        // El movimiento reducido del sistema, para todas las ventanas desde el arranque.
        code::set_reduced_motion(cx);
        code::bind_keys(cx);
        clipboard::bind_keys(cx);
        capture::bind_keys(cx);
        flip::bind_keys(cx);
        flip_board::bind_keys(cx);
        board::bind_keys(cx);
        launcher::bind_keys(cx);
        home_panel::bind_keys(cx);
        agents::bind_keys(cx);
        system::bind_keys(cx);
        meetings::bind_notch_keys(cx);
        media::bind_keys(cx);
        color::bind_keys(cx);
        snippets::bind_keys(cx);
        meetings::bind_keys(cx);
        customize::bind_keys(cx);
        drop_tools::bind_keys(cx);
        // La barra de menús de macOS (salir de pantalla completa, copiar y pegar).
        app_menu::init(cx);
        app_menu::init_text_menu(cx);
        // `ATIC_SCREEN_TEST=<archivo.h264>`: la ventana de la pantalla del celular con un video de archivo.
        if let Some(link) = phone_screen::test_link() {
            let _ = phone_screen::accept(link);
        }
        // `ATIC_CAMERA_TEST=<archivo.h264>`: la ventana de la cámara del celular con un video de archivo.
        if let Some(link) = phone_camera::test_link() {
            let _ = phone_camera::accept(link);
        }
        // `MEETINGS_ALONE=1`: solo la ventana de Reuniones, sin la pill.
        if std::env::var_os("MEETINGS_ALONE").is_some() {
            if let Err(error) = meetings::open_window(cx) {
                quit_on_error("no se pudo abrir Reuniones", error, cx);
            }
            return;
        }
        // `CODE_ALONE=1` o `Atic Code.app`: solo Atic Code, sin la pill. Al cerrar
        // su ventana se cierra (como app aparte; volver a abrirla la reabre).
        if code_alone() {
            #[cfg(target_os = "macos")]
            if !isolated() {
                platform::close_installed_code_app();
            }
            // La copia aislada va como app accesoria, sin Dock ni selector de apps: con
            // `CODE_OPEN` la ventana además se abre sin tomar el foco.
            if isolated() {
                cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
            }
            if let Err(error) = code::open_window(cx) {
                quit_on_error("no se pudo abrir Atic Code", error, cx);
                return;
            }
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            #[cfg(target_os = "macos")]
            if platform::is_code_app() {
                platform::ready_code_app();
            }
            // La copia aislada no escucha a la pill ni cierra la Atic Code instalada.
            if isolated() {
                return;
            }
            // Lo que la pill le pide por archivo (el «Ver» de la bandeja), el clic en
            // uno de sus avisos, que lleva a esa conversación, y (la de desarrollo) la
            // instalada si se abre al lado: se cierra y queda esta al frente.
            cx.spawn(async move |cx| loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                cx.update(|cx| {
                    code::link::take_open_request(cx);
                    // La pill de al lado ve sus conversaciones y le pide cosas por archivos.
                    code::link::publish_links(cx);
                    code::link::take_remote_requests(cx);
                    #[cfg(target_os = "macos")]
                    if platform::close_installed_code_app() {
                        if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<code::CodeView>()) {
                            let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
                        }
                    }
                    if let Some(topic) = tray_icon::take_click_topic() {
                        if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<code::CodeView>()) {
                            let _ = handle.update(cx, |view, window, cx| {
                                crate::win::bring_to_front(window);
                                view.select_chat(topic, window, cx);
                            });
                        }
                    }
                });
            })
            .detach();
            return;
        }
        let display = cx.primary_display();
        let screen = display
            .as_ref()
            .map(|display| display.bounds())
            .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.))));
        // Una sola ventana transparente que cubre el monitor: la pill se mueve
        // dentro, como en Atic, y fuera de ella los clics la atraviesan.
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(screen)),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: display.map(|display| display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            // GPUI 0.3 baja a 30 fps las ventanas que no son la activa; la pill casi
            // nunca lo es y sus animaciones se veían a saltos. Como en 0.2: sin tope.
            inactive_frame_interval: None,
            ..Default::default()
        };
        if let Err(error) = cx.open_window_sync(options, |window, cx| cx.new(|cx| Pill::new(window, cx))) {
            return quit_on_error("no se pudo abrir la ventana de la pill", error, cx);
        }
        #[cfg(target_os = "macos")]
        platform::ready();
        // Si el hilo principal se traba: guarda dónde y, si no vuelve, reinicia.
        freeze_watch::start();
        // Lo que la vez anterior dejó a medias (se cerró o se reinició en un flip).
        flip::restore_leftovers();
        // `PILL_FREEZE_TEST=<s>`: traba el hilo principal esos segundos, 10 s
        // después de arrancar, para probar el vigía.
        if let Some(secs) = std::env::var("PILL_FREEZE_TEST").ok().and_then(|s| s.parse::<u64>().ok()) {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs(10)).await;
                tracing::warn!(secs, "PILL_FREEZE_TEST: trabando el hilo principal");
                let _ = cx.update(|_| std::thread::sleep(Duration::from_secs(secs)));
            })
            .detach();
        }
        // `PILL_FREEZE_TEST=aviso`: deja un aviso abierto 25 s; el vigía no lo tiene que tomar
        // por un congelamiento.
        #[cfg(target_os = "macos")]
        if std::env::var("PILL_FREEZE_TEST").as_deref() == Ok("aviso") {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(10));
                tracing::warn!("PILL_FREEZE_TEST: abriendo un aviso");
                let _ = platform::popup_menu::confirm_blocking("PILL_FREEZE_TEST", "Se cierra solo.", "OK", false, Duration::from_secs(25));
                tracing::warn!("PILL_FREEZE_TEST: el aviso se cerró");
            });
        }
        // La primera vez, la bienvenida (que también pide los permisos).
        let welcome = onboarding::open_if_first_run(cx);
        // Después, lo que falte de Accesibilidad, Pantalla, Micrófono…, en una sola pantalla.
        #[cfg(target_os = "macos")]
        if !welcome {
            permission_setup::open_if_needed(cx);
        }
        // Después de actualizar, lo que trae la versión nueva (`whats_new.rs`).
        whats_new::open_if_updated(welcome, cx);
        // Si se reinició para aplicar un cambio, vuelve a la ventana y pestaña de antes.
        restart::resume_if_pending(cx);
        // `PILL_OPEN=editor:<video>`: abre el editor de grabaciones (para revisarlo).
        if let Some(video) = std::env::var("PILL_OPEN").ok().and_then(|v| v.strip_prefix("editor:").map(std::path::PathBuf::from)) {
            recording_editor::open(video, cx);
        }
        // `PILL_OPEN=settings`: los Ajustes junto a la pill.
        if matches!(std::env::var("PILL_OPEN").as_deref(), Ok("settings" | "appearance")) {
            settings::open(cx);
            if phone_use::demo_on() {
                settings::open_at(settings::Section::Phone, cx);
            }
        }
        // `PILL_CLIP_DEMO=ajustes` (solo en debug): Ajustes en Portapapeles.
        if cfg!(debug_assertions) && std::env::var("PILL_CLIP_DEMO").as_deref() == Ok("ajustes") {
            settings::open_at(settings::Section::Clipboard, cx);
        }
        // `PILL_OPEN=equipos`: «Mis equipos» con el primero abierto; `equipos:ver` además
        // abre la pantalla del equipo simulado (nunca la de uno de verdad).
        if let Some(what) = std::env::var("PILL_OPEN").ok().filter(|v| v.starts_with("equipos")) {
            settings::open_at(settings::Section::Computers, cx);
            if what.ends_with(":ver") {
                cx.spawn(async move |cx| {
                    for _ in 0..60 {
                        cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                        if let Some(peer) = computers::status().peers.into_iter().find(|p| p.connected && p.name == "Equipo simulado") {
                            cx.update(|cx| computers::view_screen(&peer.id, &peer.name, false, cx));
                            break;
                        }
                    }
                })
                .detach();
            }
        }
        // `PILL_MIGRATE_DEMO` (solo en debug): el traspaso de datos con datos falsos.
        if migrate::demo().is_some() {
            settings::open_at(settings::Section::Computers, cx);
        }
        // `PILL_BACKUP_DEMO` (solo en debug): la copia en carpeta, en General.
        if backup::demo().is_some() {
            settings::open_at(settings::Section::General, cx);
        }
        // `PILL_SAVER_DEMO` (solo en debug): el ahorro de espacio, en Reuniones o en General.
        match storage_saver::demo() {
            Some(storage_saver::Demo::Settings) => settings::open_at(settings::Section::General, cx),
            Some(_) => meetings::show(cx),
            None => {}
        }
        // `PILL_OPEN=meetings`: Reuniones al arrancar, para revisarla con una captura.
        // Con `PILL_MEETINGS_IMPORT=a.wav:b.mp3` (solo en debug) además importa esos archivos.
        if std::env::var("PILL_OPEN").as_deref() == Ok("meetings") {
            meetings::show(cx);
            if let Some(files) = std::env::var_os("PILL_MEETINGS_IMPORT").filter(|_| cfg!(debug_assertions)) {
                meetings::import_audio(std::env::split_paths(&files).collect(), cx);
            }
        }
    });
}

#[cfg(test)]
mod icon_tests {
    use super::{AssetSource, Assets};
    use std::path::{Path, PathBuf};

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    /// GPUI no avisa cuando falta un ícono: deja el hueco en blanco.
    #[test]
    fn todos_los_iconos_que_se_piden_existen() {
        let mut files = Vec::new();
        rust_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let mut missing = Vec::new();
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap();
            // Lo que va antes del nombre, y si es una ruta de la app o un nombre de gpui-m3.
            for (before, is_path) in [("\"icons/", true), ("Icon::new(\"", false), (".icon(\"", false)] {
                for (at, _) in source.match_indices(before) {
                    let rest = &source[at + before.len()..];
                    let name = &rest[..rest.find('"').unwrap_or(0)];
                    let plain = |c: char| c.is_ascii_alphanumeric() || "-_/.".contains(c);
                    if name.is_empty() || !name.chars().all(plain) || (is_path && !name.ends_with(".svg")) {
                        continue;
                    }
                    let path = match (is_path, name.ends_with(".svg")) {
                        (true, _) => format!("icons/{name}"),
                        (false, true) => name.to_string(),
                        (false, false) => format!("{}{name}.svg", gpui_m3::ICON_PREFIX),
                    };
                    if !matches!(Assets.load(&path), Ok(Some(_))) {
                        missing.push(format!("{}: {path}", file.display()));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "íconos sin archivo:\n{}", missing.join("\n"));
    }
}

#[cfg(test)]
mod menus_tests {
    use super::{menus_due, Duration, MENUS_RECHECK};

    #[test]
    fn los_menus_se_releen_al_cambiar_de_app_o_cumplido_el_plazo() {
        let soon = Duration::from_millis(16);
        assert!(menus_due(None, 0, soon));
        assert!(!menus_due(Some(3), 3, soon));
        assert!(menus_due(Some(3), 4, soon));
        assert!(menus_due(Some(3), 3, MENUS_RECHECK));
    }
}
