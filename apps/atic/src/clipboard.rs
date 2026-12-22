//! El Clipboard como notch: la franja del notch es el buscador, debajo va una
//! tira con las imágenes y colores, y después los textos en una línea,
//! agrupados por día. El alto se ajusta a lo que hay que mostrar.
//!
//! Lee el historial real de Atic (`history.rs`); sin él, usa entradas de
//! prueba. Con la pill nativa, favoritos y borrados van al historial
//! (`clipboard_owner`); si no, a un archivo propio (`local.json`), porque el
//! historial es de otro.
//!
//! El historial no tiene tope, así que en memoria hay solo lo que se está
//! mirando: la primera página al abrir, más páginas al desplazarse y, al
//! buscar, lo que calza en todo el historial (leído fuera del hilo de la UI).
//!
//! Las imágenes también se encuentran por el texto que tienen: lo lee el OCR
//! del sistema en segundo plano (`ocr_index`).

pub(crate) mod ocr_index;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    actions, div, img, list, prelude::*, px, rgb, svg, AnyElement, App, ClickEvent, Context,
    Entity, EventEmitter, FocusHandle, Focusable, Hsla, Image, ImageFormat, KeyBinding,
    ListAlignment, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    RenderImage, ScrollHandle, SharedString, StyledImage, Subscription, Task, Window,
};
use serde::{Deserialize, Serialize};

use crate::hover::{round_button, HoverExt};
use crate::theme::SmallText;
use gpui_m3::ShapeName;
pub use atic_clipboard::fold;
use crate::history::{self, Page, View, LIST_PAGE, STRIP_PAGE};
use crate::i18n::t;
use crate::secrets;
use crate::text_input::{self, TextInput};

/// Ancho del notch abierto: con 312 px el texto se cortaba a los 30 caracteres.
pub const PANEL_W: f32 = 440.0;
/// Alto máximo; con menos entradas el notch crece menos.
pub const PANEL_H: f32 = 460.0;
/// La franja del notch, que con el panel abierto es el buscador.
pub const BAND_H: f32 = 40.0;
/// Hueco junto al buscador donde el notch pinta su marca: a la izquierda con
/// la cara a ese lado, o a la derecha si descansa en el ala derecha de la
/// cámara (`mark_right`).
pub(crate) const MARK_GAP: f32 = 40.0;

/// ¿Va la marca arriba a la derecha del panel? Lo pone la pill en cada
/// cuadro (`Pill::sync_face_side`) según el lado donde descansa la cara; los
/// paneles lo consultan para dejar su hueco (`MarkGapExt`).
static MARK_RIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn mark_right() -> bool {
    MARK_RIGHT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn set_mark_right(right: bool) {
    MARK_RIGHT.store(right, std::sync::atomic::Ordering::Relaxed);
}

/// El hueco de la marca en la franja de un panel (`BAND_H`), del lado de la
/// cara. A la izquierda es un hijo al principio de la franja; a la derecha se
/// reserva con el relleno del final y el clic que cierra va en un hijo
/// absoluto, así lo demás de la franja (el pin, los botones) queda a su
/// izquierda sin reordenarse.
pub(crate) trait MarkGapExt: gpui::Styled + gpui::ParentElement + Sized {
    /// El hueco que también cierra el panel al tocarlo (como el clic en la
    /// marca). `side_pad` es el aire del otro lado.
    fn mark_gap(
        self,
        id: impl Into<gpui::ElementId>,
        on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
        side_pad: f32,
    ) -> Self {
        use gpui::{div, prelude::*, px};
        let gap = div().id(id).h_full().cursor_pointer().on_click(on_click);
        if mark_right() {
            self.relative()
                .pl(px(side_pad))
                .pr(px(MARK_GAP))
                .child(gap.absolute().top_0().right_0().w(px(MARK_GAP)))
        } else {
            self.pr(px(side_pad)).child(gap.w(px(MARK_GAP)).flex_none())
        }
    }

    /// Lo mismo sin clic: el hueco solo reserva el lugar.
    fn mark_space(self, side_pad: f32) -> Self {
        use gpui::{div, prelude::*, px};
        if mark_right() {
            self.pl(px(side_pad)).pr(px(MARK_GAP))
        } else {
            self.pr(px(side_pad)).child(div().w(px(MARK_GAP)).flex_none())
        }
    }
}

impl<E: gpui::Styled + gpui::ParentElement + Sized> MarkGapExt for E {}
/// Alto de las miniaturas de la tira: con el borde de 2 px quedan 52 por
/// dentro, lo justo para dos filas de acciones con aire arriba y abajo.
const STRIP_H: f32 = 56.0;
const STRIP_PAD: f32 = 10.0;
/// Un texto más largo que esto merece vista previa: en la fila no cabe.
const PREVIEW_MIN_CHARS: usize = 56;
const THUMB_W: f32 = 84.0;
const SWATCH_W: f32 = 56.0;
/// Las acciones sobre una imagen de la tira: blanco de 22 px, separados por 4.
const TILE_ACTION: f32 = 22.0;
const TILE_ACTION_GAP: f32 = 4.0;
const HEADER_H: f32 = 22.0;
const ROW_H: f32 = 30.0;
const FOOTER_H: f32 = 26.0;
const EMPTY_H: f32 = 90.0;
const SIDE_PAD: f32 = 8.0;
/// En M3 Expressive, cada fila es un ListItem en su contenedor (34 px) con
/// 2 px entre filas del mismo grupo, y el subtítulo del grupo con más aire.
const ROW_H_M3: f32 = 36.0;
const HEADER_H_M3: f32 = 28.0;
/// Lo que hay que mover el cursor con el botón apretado para que sea arrastre
/// y no clic (`ClipboardHistoryList.svelte`).
const DRAG_THRESHOLD: f32 = 6.0;
/// Cada cuánto se mira si cambió el historial (el watcher corre a 450 ms).
const RELOAD_EVERY: Duration = Duration::from_millis(1000);
/// Cuánto se espera a que se termine de escribir antes de buscar en todo.
const SEARCH_DELAY: Duration = Duration::from_millis(80);
/// A cuántas filas (o fichas) del final se pide la página siguiente.
const ROWS_AHEAD: usize = 30;
const TILES_AHEAD: usize = 10;
const TILE_GAP: f32 = 6.0;
/// Lo que se dibuja de la tira fuera de lo visible, a cada lado.
const STRIP_OVERSCAN: f32 = 200.0;

actions!(
    clipboard_panel,
    [
        SelectPrev,
        SelectNext,
        Confirm,
        Dismiss,
        ToggleFavorite,
        Remove,
        DrawImage,
        OpenImage,
        SendToCode,
        ReadText,
        Quick1,
        Quick2,
        Quick3,
        Quick4,
        Quick5,
        Quick6,
        Quick7,
        Quick8,
        Quick9
    ]
);

const KEY_CONTEXT: &str = "ClipboardPanel";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("enter", Confirm, context),
        KeyBinding::new("escape", Dismiss, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-d"), ToggleFavorite, context),
        KeyBinding::new("shift-delete", Remove, context),
        // En una MacBook no hay Supr: ⌘⌫, como en el Finder.
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-backspace" } else { "shift-delete" }, Remove, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-e"), DrawImage, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-k"), SendToCode, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-o"), OpenImage, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-t"), ReadText, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-1"), Quick1, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-2"), Quick2, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-3"), Quick3, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-4"), Quick4, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-5"), Quick5, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-6"), Quick6, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-7"), Quick7, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-8"), Quick8, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-9"), Quick9, context),
    ]);
}

#[derive(Clone)]
pub enum Content {
    Text(SharedString),
    Color(SharedString, Hsla),
    Image(Picture),
}

/// Una imagen del historial. Las de Atic se leen del disco recién al pintarlas
/// o pegarlas: pueden ser miles.
#[derive(Clone)]
pub enum Picture {
    Embedded(Arc<Image>),
    File(Arc<Path>),
}

impl Picture {
    pub fn load(&self) -> std::io::Result<Arc<Image>> {
        match self {
            Picture::Embedded(image) => Ok(image.clone()),
            Picture::File(path) => Ok(Arc::new(Image::from_bytes(
                ImageFormat::Png,
                std::fs::read(path)?,
            ))),
        }
    }

    /// Para dibujar: la miniatura si ya existe. La imagen completa solo se
    /// lee al pegarla o arrastrarla (`load`).
    pub fn view(&self) -> gpui::Img {
        match self {
            Picture::Embedded(image) => img(image.clone()),
            Picture::File(path) => match thumbnail_path(path).filter(|thumb| thumb.exists()) {
                Some(thumb) => img(Arc::<Path>::from(thumb)),
                None => img(path.clone()),
            },
        }
    }
}

impl crate::Pill {
    /// «Editar» (Ctrl+E) de una imagen del historial: el mismo editor que
    /// «Editar» del estante, la Pizarra con el panel Estilo (`edit_capture`).
    pub(crate) fn edit_entry(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let Content::Image(picture) = &entry.content else {
            return;
        };
        let Some(capture) = edit_target(picture) else {
            tracing::warn!("portapapeles: sin carpeta de capturas para editar la imagen");
            return;
        };
        let image = match picture.load() {
            Ok(image) => image,
            Err(error) => return tracing::warn!(%error, "portapapeles: no se pudo leer la imagen para editarla"),
        };
        // El editor lee PNG; lo que llegó en otro formato se pasa a PNG.
        let png = if image.format == ImageFormat::Png {
            std::borrow::Cow::Borrowed(image.bytes())
        } else {
            let mut png = Vec::new();
            let encoded = image::load_from_memory(image.bytes())
                .and_then(|decoded| decoded.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png));
            if let Err(error) = encoded {
                return tracing::warn!(%error, "portapapeles: no se pudo preparar la imagen para editarla");
            }
            std::borrow::Cow::Owned(png)
        };
        self.edit_capture(&capture, &png, window, cx);
    }
}

/// A nombre de qué captura se edita una imagen del historial: Guardar deja
/// la editada junto a ella (`photo_editor::finish`). Si ya es una captura de
/// Atic, ella misma (así vuelven sus figuras editables); si no, un nombre
/// nuevo en la carpeta de capturas, para no escribir en la del historial. El
/// archivo no tiene que existir: solo se usa su carpeta y su nombre.
fn edit_target(picture: &Picture) -> Option<PathBuf> {
    let dir = crate::paths::captures_dir()?;
    if let Picture::File(path) = picture {
        if path.parent() == Some(dir.as_path()) {
            return Some(path.to_path_buf());
        }
    }
    let name = atic_capture::naming::unique_capture_filename(&dir);
    Some(dir.join(name))
}

/// Una imagen grande mostrada en chico (las capturas de los vistazos y del
/// cajón de Flip): su miniatura, por la misma razón que el historial. La
/// primera vez que falta se hace en un hilo y, mientras, no hay nada que
/// dibujar (`None`); el resultado queda guardado para no tocar el disco en
/// cada cuadro. Si no se puede hacer, la imagen completa.
pub fn preview(full: &Path) -> Option<Arc<Path>> {
    let mut cache = CACHE.lock().ok()?;
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(found) = cache.get(full) {
        return found.clone();
    }
    if let Some(thumb) = thumbnail_path(full).filter(|thumb| thumb.exists()) {
        let thumb: Arc<Path> = Arc::from(thumb);
        cache.insert(full.to_path_buf(), Some(thumb.clone()));
        return Some(thumb);
    }
    cache.insert(full.to_path_buf(), None);
    let full = full.to_path_buf();
    let _ = std::thread::Builder::new().name("miniatura".into()).spawn(move || {
        ensure_thumbnail(&full);
        let shown: Arc<Path> = Arc::from(thumbnail_path(&full).filter(|thumb| thumb.exists()).unwrap_or_else(|| full.clone()));
        if let Ok(mut cache) = CACHE.lock() {
            cache.get_or_insert_with(HashMap::new).insert(full, Some(shown));
        }
    });
    None
}

/// Lo que [`preview`] ya resolvió, para no tocar el disco en cada cuadro.
static CACHE: std::sync::Mutex<Option<HashMap<PathBuf, Option<Arc<Path>>>>> = std::sync::Mutex::new(None);

/// Las miniaturas cambiaron de nombre o se borraron (ahorro de espacio): se
/// vuelven a buscar.
pub fn forget_previews() {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = None;
    }
}

/// Borra las miniaturas de estas imágenes, tengan el tamaño que tengan en el
/// nombre.
pub fn forget_thumbnails(images: &[&Path]) {
    if images.is_empty() {
        return;
    }
    let Some(dir) = crate::paths::data_dir().map(|dir| dir.join("thumbs")) else {
        return;
    };
    let stems: HashSet<String> = images
        .iter()
        .filter_map(|path| path.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .collect();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = name.strip_suffix(".png") else {
            continue;
        };
        if stems.contains(name) || name.rsplit_once('-').is_some_and(|(stem, _)| stems.contains(stem)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Lado máximo de una miniatura del historial, en píxeles.
const THUMB_PX: u32 = 480;

/// Dónde va la miniatura de una imagen del historial. GPUI guarda decodificada
/// cada imagen que dibuja y no la suelta: con 100 capturas de pantalla
/// completas eran cientos de MB. La miniatura pesa una fracción.
fn thumbnail_path(full: &Path) -> Option<PathBuf> {
    thumbnail_for(full, std::fs::metadata(full).ok()?.len())
}

/// La miniatura que le toca a `full` pesando `size` bytes (el ahorro de espacio
/// la renombra al achicar la imagen).
pub fn thumbnail_for(full: &Path, size: u64) -> Option<PathBuf> {
    let stem = full.file_stem()?.to_string_lossy();
    Some(crate::paths::data_dir()?.join("thumbs").join(format!("{stem}-{size}.png")))
}

/// Crea la miniatura si falta. Lenta (decodifica la imagen entera): solo en un
/// hilo de fondo, como la lectura del historial.
pub fn ensure_thumbnail(full: &Path) {
    let Some(thumb) = thumbnail_path(full) else {
        return;
    };
    if thumb.exists() {
        return;
    }
    let made = image::open(full).map(|picture| picture.thumbnail(THUMB_PX, THUMB_PX));
    match made {
        Ok(small) => {
            if let Some(dir) = thumb.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(error) = small.save_with_format(&thumb, image::ImageFormat::Png) {
                tracing::debug!(%error, "no se pudo guardar la miniatura");
            }
        }
        Err(error) => tracing::debug!(%error, path = %full.display(), "no se pudo leer la imagen para la miniatura"),
    }
}

#[derive(Clone)]
pub struct Entry {
    pub id: usize,
    /// El `id` de Atic: sobrevive a las recargas.
    pub key: SharedString,
    pub content: Content,
    /// Una línea para la fila; con los secretos ocultos.
    pub preview: SharedString,
    /// El texto completo para la vista previa; con los secretos ocultos.
    pub shown: SharedString,
    /// Tiene algo que parece una clave.
    pub secret: bool,
    /// Lo que se ve, plegado para buscar: un secreto no se encuentra por su
    /// valor.
    pub folded: String,
    pub created_ms: u64,
    pub pinned: bool,
    /// Ícono de la app que lo copió.
    pub source_icon: Option<Arc<RenderImage>>,
    /// Imágenes: la llave de su texto en `ocr_index`.
    pub ocr_key: Option<Arc<str>>,
    /// El texto de la imagen ya está en `folded`.
    pub ocr_folded: bool,
}

/// Cuánto texto entra en la vista previa.
const SHOWN_CHARS: usize = 1200;

impl Entry {
    /// Imágenes y colores siempre; un texto, si no cabe en su fila.
    pub fn worth_preview(&self) -> bool {
        match self.content {
            Content::Image(_) | Content::Color(..) => true,
            Content::Text(_) => {
                self.shown.chars().count() > PREVIEW_MIN_CHARS || self.shown.contains('\n')
            }
        }
    }

    /// Comandos, código y JSON se leen mejor en monoespaciada.
    pub fn looks_like_code(&self) -> bool {
        self.preview.contains(['{', ';', '$', '\\'])
            || ["cargo ", "pnpm ", "git ", "npm "]
                .iter()
                .any(|prefix| self.preview.starts_with(prefix))
    }

    pub fn new(id: usize, key: SharedString, content: Content, text: &str) -> Self {
        let (masked, secret) = secrets::mask(text);
        // Se busca en todo el texto, no solo en lo que se ve.
        let folded = fold(&masked);
        let shown: String = masked.chars().take(SHOWN_CHARS).collect();
        Self {
            id,
            key,
            content,
            preview: history::one_line(&shown),
            folded,
            shown: shown.into(),
            secret,
            created_ms: 0,
            pinned: false,
            source_icon: None,
            ocr_key: None,
            ocr_folded: false,
        }
    }

    /// Suma a la búsqueda el texto leído de la imagen, con los secretos
    /// ocultos como en el resto.
    pub fn add_ocr_text(&mut self, text: &str) {
        self.ocr_folded = true;
        if text.trim().is_empty() {
            return;
        }
        let (masked, _) = secrets::mask(text);
        self.folded.push('\n');
        self.folded.push_str(&fold(&masked));
    }

    /// Imágenes y colores van en la tira de arriba; el resto, en la lista.
    fn in_strip(&self) -> bool {
        matches!(self.content, Content::Image(_) | Content::Color(..))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Text,
    Images,
}

pub enum PanelEvent {
    Paste(Entry),
    Drag(Entry),
    /// Editar una imagen: la Pizarra con el panel Estilo.
    Draw(Entry),
    /// Una imagen, adjunta en la conversación abierta de Atic Code.
    ToCode(PathBuf),
    Close,
}

/// Una fila de la lista: separador de grupo o entrada.
#[derive(Clone, Copy)]
enum Row {
    Header(&'static str),
    /// Índice en `entries` y su atajo Ctrl+1..9.
    Item(usize, Option<usize>),
}

/// Lo que se puede elegir con las flechas, en orden: primero la tira, después
/// la lista.
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Strip(usize),
    /// Índice en `rows`.
    Row(usize),
}

/// Favoritos y borrados hechos en el prototipo, entre arranques.
#[derive(Default, Serialize, Deserialize)]
struct Local {
    #[serde(default)]
    pins: HashMap<String, bool>,
    #[serde(default)]
    hidden: Vec<String>,
}

fn local_file() -> Option<PathBuf> {
    crate::paths::file("local.json")
}

impl Local {
    fn load() -> Self {
        local_file().and_then(|path| atic_core::load_json(&path)).unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = local_file() else {
            return;
        };
        if let Ok(raw) = serde_json::to_string_pretty(self) {
            if let Err(error) = atic_core::write_atomic_str(&path, &raw) {
                tracing::warn!(%error, "portapapeles: no se guardó lo local");
            }
        }
    }
}

struct Colors {
    text: Hsla,
    muted: Hsla,
    faint: Hsla,
    /// El esquema de la pill en Expressive; `None` en Atic.
    m3: Option<gpui_m3::Scheme>,
}

impl Colors {
    /// Los del estilo de la pill: en Expressive, los roles de su esquema.
    fn current() -> Self {
        match crate::pill_look::content_scheme() {
            Some(s) => Self { text: s.on_surface, muted: s.on_surface_variant, faint: s.on_surface_variant, m3: Some(s) },
            None => Self {
                text: rgb(0xf0f0ea).into(),
                muted: rgb(0x9a9a90).into(),
                faint: rgb(0x6e6e66).into(),
                m3: None,
            },
        }
    }
}

pub struct ClipboardPanel {
    /// Lo que se está mirando: la primera página o la de la búsqueda o el filtro,
    /// con las que se hayan sumado al desplazarse.
    entries: Vec<Entry>,
    /// La primera página de todo: lo que se ve al abrir y en los vistazos.
    home: Vec<Entry>,
    /// Quedan más para la tira y para la lista (de `home`).
    home_more: (bool, bool),
    /// Quedan más para la tira y para la lista de lo que se está mirando.
    more_strip: bool,
    more_list: bool,
    /// Cuántas se han pedido.
    strip_limit: usize,
    list_limit: usize,
    /// La carpeta del historial; `None` con los datos de prueba.
    dir: Option<Arc<Path>>,
    /// La lectura en curso; al reemplazarla, la anterior se descarta.
    loading: Option<Task<()>>,
    pending: bool,
    /// Índices en `entries` de la tira.
    strip: Vec<usize>,
    rows: Vec<Row>,
    picks: Vec<Pick>,
    selected: usize,
    list: ListState,
    strip_scroll: ScrollHandle,
    search: Entity<TextInput>,
    filter: Filter,
    favorites_only: bool,
    pub pinned: bool,
    /// El notch pinta su marca a la izquierda del buscador.
    pub mark_gap: bool,
    /// El tope de alto del panel: en un costado, casi toda la pantalla (lo
    /// pone la pill); si no, el de siempre.
    pub max_height: Option<f32>,
    colors: Colors,
    /// Entrada apretada y dónde, hasta que se suelta o empieza el arrastre.
    press: Option<(usize, Point<Pixels>)>,
    /// El último gesto terminó en arrastre: el clic que le sigue no pega.
    dragged: bool,
    /// Un aviso en el pie («Texto copiado»), con cuándo apareció.
    note: Option<(SharedString, std::time::Instant)>,
    /// Leyendo el texto de una imagen: no se lanza otra lectura.
    reading: bool,
    local: Local,
    _search_changed: Subscription,
}

impl EventEmitter<PanelEvent> for ClipboardPanel {}

impl Focusable for ClipboardPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl ClipboardPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let colors = Colors::current();
        let search = cx.new(|cx| {
            TextInput::new(
                t("pill.clipboard.searchPlaceholder"),
                colors.text,
                colors.muted,
                colors.text,
                cx,
            )
        });
        let search_changed = cx.subscribe(&search, |panel, _, _: &text_input::Changed, cx| {
            panel.refilter(cx);
        });
        let dir: Option<Arc<Path>> = history::dir().map(Into::into);
        // El sello va antes de leer: lo que se escriba entremedio se relee.
        let seen = dir.as_deref().map(history::stamp);
        let (home, home_more) = match dir.as_deref() {
            Some(dir) => history::load(dir, &View::home(), STRIP_PAGE, LIST_PAGE)
                .map(|page| (page.entries, (page.more_strip, page.more_list)))
                .unwrap_or_default(),
            None => {
                println!("clipboard: sin carpeta de Atic, datos de prueba");
                (mock_entries(), (false, false))
            }
        };
        if let (Some(dir), Some(seen)) = (dir.clone(), seen) {
            Self::watch(dir, seen, cx);
        }
        let mut panel = Self {
            entries: Vec::new(),
            home: Vec::new(),
            home_more,
            more_strip: home_more.0,
            more_list: home_more.1,
            strip_limit: STRIP_PAGE,
            list_limit: LIST_PAGE,
            dir,
            loading: None,
            pending: false,
            strip: Vec::new(),
            rows: Vec::new(),
            picks: Vec::new(),
            selected: 0,
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            strip_scroll: ScrollHandle::new(),
            search,
            filter: Filter::All,
            favorites_only: false,
            pinned: false,
            mark_gap: true,
            max_height: None,
            colors,
            press: None,
            dragged: false,
            note: None,
            reading: false,
            local: Local::load(),
            _search_changed: search_changed,
        };
        panel.home = panel.with_local(home);
        panel.set_entries(panel.home.clone(), cx);
        panel
    }

    /// Al abrir: buscador vacío y la lista arriba, como en Atic.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.clear(cx));
        self.refilter(cx);
    }

    /// Recarga cuando cambia el historial. Mirarlo y leerlo va en otro hilo.
    fn watch(dir: Arc<Path>, mut seen: history::Stamp, cx: &mut Context<Self>) {
        let mut ocr_seen = ocr_index::generation();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(RELOAD_EVERY).await;
            let dir = dir.clone();
            let ocr_now = ocr_index::generation();
            let now = cx.background_spawn(async move { history::stamp(&dir) }).await;
            let alive = if now != seen {
                seen = now;
                this.update(cx, |panel, cx| panel.reload(cx)).is_ok()
            } else if ocr_now != ocr_seen {
                // Llegó el texto de alguna imagen: se suma sin releer.
                this.update(cx, |panel, cx| panel.collect_ocr(cx)).is_ok()
            } else {
                this.upgrade().is_some()
            };
            ocr_seen = ocr_now;
            if !alive {
                break;
            }
        })
        .detach();
    }

    /// Lo que se está buscando o filtrando.
    fn view(&self, cx: &App) -> View {
        View {
            query: fold(self.search.read(cx).text()).trim().to_string(),
            strip: self.filter != Filter::Text,
            list: self.filter != Filter::Images,
            favorites: self.favorites_only,
        }
    }

    /// ¿Se está mirando la primera página de todo, la que ya está en `home`?
    fn showing_home(&self, cx: &App) -> bool {
        self.view(cx) == View::home() && self.strip_limit == STRIP_PAGE && self.list_limit == LIST_PAGE
    }

    /// Vuelve a leer la primera página y, si se está mirando otra cosa, eso.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let page = cx
                .background_spawn(async move { history::load(&dir, &View::home(), STRIP_PAGE, LIST_PAGE) })
                .await;
            let Some(page) = page else {
                return;
            };
            let _ = this.update(cx, |panel, cx| {
                panel.home_more = (page.more_strip, page.more_list);
                panel.home = panel.with_local(page.entries);
                if panel.showing_home(cx) {
                    (panel.more_strip, panel.more_list) = panel.home_more;
                    panel.set_entries(panel.home.clone(), cx);
                    // Lo leído mientras se cargaba el historial.
                    panel.collect_ocr(cx);
                } else {
                    panel.load(Duration::ZERO, cx);
                }
            });
        })
        .detach();
    }

    /// Pide a la base lo que se está mirando, en otro hilo.
    fn load(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let view = self.view(cx);
        let (strip, list) = (self.strip_limit, self.list_limit);
        self.pending = true;
        self.loading = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let page = cx.background_spawn(async move { history::load(&dir, &view, strip, list) }).await;
            let _ = this.update(cx, |panel, cx| {
                panel.pending = false;
                if let Some(page) = page {
                    panel.show(page, cx);
                }
            });
        }));
    }

    fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.more_strip = page.more_strip;
        self.more_list = page.more_list;
        let entries = self.with_local(page.entries);
        self.set_entries(entries, cx);
        self.collect_ocr(cx);
    }

    /// La página siguiente de la tira o de la lista.
    fn load_more(&mut self, strip: bool, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        if strip && self.more_strip {
            self.strip_limit += STRIP_PAGE;
        } else if !strip && self.more_list {
            self.list_limit += LIST_PAGE;
        } else {
            return;
        }
        self.load(Duration::ZERO, cx);
    }

    /// Si se llegó cerca del final de la lista o de la tira, pide más.
    fn near_end(&mut self, pick: Pick, cx: &mut Context<Self>) {
        match pick {
            Pick::Row(row) if row + ROWS_AHEAD >= self.rows.len() => self.load_more(false, cx),
            Pick::Strip(slot) if slot + TILES_AHEAD >= self.strip.len() => self.load_more(true, cx),
            _ => {}
        }
    }

    /// Sin lo borrado aquí y con los favoritos puestos aquí (`local.json`).
    fn with_local(&self, mut entries: Vec<Entry>) -> Vec<Entry> {
        if !self.local.hidden.is_empty() {
            entries.retain(|entry| !self.local.hidden.iter().any(|key| key.as_str() == entry.key.as_ref()));
        }
        for entry in &mut entries {
            if let Some(&pinned) = self.local.pins.get(entry.key.as_ref()) {
                entry.pinned = pinned;
            }
        }
        entries
    }

    /// Cambia las entradas sin perder la elegida ni mover la lista.
    fn set_entries(&mut self, entries: Vec<Entry>, cx: &mut Context<Self>) {
        let selected_key = self.selected_entry().map(|index| self.entries[index].key.clone());
        let pressed_key = self
            .press
            .and_then(|(index, at)| self.entries.get(index).map(|entry| (entry.key.clone(), at)));
        self.entries = entries;
        self.press = pressed_key.and_then(|(key, at)| {
            self.entries.iter().position(|entry| entry.key == key).map(|index| (index, at))
        });
        let top = self.list.logical_scroll_top();
        self.rebuild(cx);
        self.list.scroll_to(top);
        self.selected = selected_key
            .and_then(|key| {
                (0..self.picks.len()).find(|&pick| {
                    self.entry_of(pick)
                        .is_some_and(|index| self.entries[index].key == key)
                })
            })
            .unwrap_or_else(|| self.first_pick());
        cx.notify();
    }

    /// Suma a la búsqueda el texto de las imágenes que ya se leyó. Si hay algo
    /// escrito en el buscador, el filtro se rehace sin perder la elegida.
    fn collect_ocr(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for entry in &mut self.entries {
            if entry.ocr_folded {
                continue;
            }
            let Some(text) = entry.ocr_key.as_deref().and_then(ocr_index::text) else {
                continue;
            };
            entry.add_ocr_text(&text);
            changed = true;
        }
        if !changed || self.search.read(cx).text().trim().is_empty() {
            return;
        }
        self.set_entries(self.entries.clone(), cx);
    }

    /// Filtro nuevo: la selección vuelve al primer texto (o a la primera
    /// imagen si solo hay imágenes). Así la vista previa de imagen no empuja la
    /// lista apenas se abre.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        (self.strip_limit, self.list_limit) = (STRIP_PAGE, LIST_PAGE);
        // Lo que ya está a mano se filtra al tiro; lo del resto del historial
        // llega después.
        self.entries = self.home.clone();
        (self.more_strip, self.more_list) = self.home_more;
        self.press = None;
        self.rebuild(cx);
        self.selected = self.first_pick();
        self.list.scroll_to_reveal_item(0);
        self.strip_scroll.set_offset(Point::default());
        if self.view(cx) == View::home() {
            self.loading = None;
            self.pending = false;
        } else {
            self.load(SEARCH_DELAY, cx);
        }
        cx.notify();
    }

    fn first_pick(&self) -> usize {
        if self.filter == Filter::Images {
            return 0;
        }
        self.picks
            .iter()
            .position(|pick| matches!(pick, Pick::Row(_)))
            .unwrap_or(0)
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = fold(self.search.read(cx).text());
        let now = chrono::Local::now();
        let matches = |entry: &Entry| {
            (!self.favorites_only || entry.pinned) && matches_query(&entry.folded, &query)
        };

        self.strip = if self.filter == Filter::Text {
            Vec::new()
        } else {
            (0..self.entries.len())
                .filter(|&index| self.entries[index].in_strip() && matches(&self.entries[index]))
                .collect()
        };

        let texts: Vec<usize> = if self.filter == Filter::Images {
            Vec::new()
        } else {
            (0..self.entries.len())
                .filter(|&index| !self.entries[index].in_strip() && matches(&self.entries[index]))
                .collect()
        };
        // Lo reciente por día y los favoritos al final: arriba quedan los que
        // se acaban de copiar (y Ctrl+1–9 los toma). Para ir directo a los
        // favoritos está el filtro de la estrella. Atic ya los guarda del más
        // nuevo al más viejo.
        let mut rows = Vec::new();
        let mut quick = 0;
        let mut push = |rows: &mut Vec<Row>, index: usize| {
            quick += 1;
            rows.push(Row::Item(index, (quick <= 9).then_some(quick)));
        };
        let favorites: Vec<usize> = texts
            .iter()
            .copied()
            .filter(|&index| self.entries[index].pinned)
            .collect();
        let mut day = None;
        for &index in &texts {
            if self.entries[index].pinned {
                continue;
            }
            let this_day = history::day_of(self.entries[index].created_ms, now);
            if day != Some(this_day) {
                rows.push(Row::Header(this_day.label()));
                day = Some(this_day);
            }
            push(&mut rows, index);
        }
        // Los favoritos van después del último texto: mientras queden páginas,
        // todavía no toca.
        if self.favorites_only || !self.more_list {
            if !favorites.is_empty() && !self.favorites_only {
                rows.push(Row::Header(t("overlay.favorites")));
            }
            for &index in &favorites {
                push(&mut rows, index);
            }
        }
        self.rows = rows;
        self.list.reset(self.rows.len());

        self.picks = (0..self.strip.len())
            .map(Pick::Strip)
            .chain(
                self.rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| matches!(row, Row::Item(..)))
                    .map(|(index, _)| Pick::Row(index)),
            )
            .collect();
    }

    /// Lo que la vista previa flotante muestra: la entrada elegida, si vale la
    /// pena verla en grande.
    pub fn preview(&self) -> Option<&Entry> {
        let entry = &self.entries[self.selected_entry()?];
        entry.worth_preview().then_some(entry)
    }

    /// Las últimas copiadas, para el vistazo.
    pub fn recent(&self, count: usize) -> Vec<Entry> {
        let mut newest: Vec<&Entry> = self.home.iter().collect();
        newest.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));
        newest.into_iter().take(count).cloned().collect()
    }

    fn row_height(&self, row: usize) -> f32 {
        let m3 = self.colors.m3.is_some();
        match self.rows[row] {
            Row::Header(_) if m3 => HEADER_H_M3,
            Row::Header(_) => HEADER_H,
            Row::Item(..) if m3 => ROW_H_M3,
            Row::Item(..) => ROW_H,
        }
    }

    /// ¿La fila `row` abre o cierra su grupo (el día, los favoritos)? En M3
    /// esas llevan las esquinas grandes de la lista agrupada.
    fn group_ends(&self, row: usize) -> (bool, bool) {
        let is_header = |r: usize| matches!(self.rows.get(r), Some(Row::Header(_)));
        let first = row == 0 || is_header(row - 1);
        let last = row + 1 >= self.rows.len() || is_header(row + 1);
        (first, last)
    }

    /// El alto que necesita el notch para mostrar lo que hay, con la franja.
    pub fn desired_height(&self) -> f32 {
        let strip = if self.strip.is_empty() {
            0.0
        } else {
            STRIP_H + STRIP_PAD
        };
        let list: f32 = (0..self.rows.len()).map(|row| self.row_height(row)).sum();
        let m3 = self.colors.m3.is_some();
        let body = if self.picks.is_empty() {
            if m3 { crate::hover::M3_EMPTY_H } else { EMPTY_H }
        } else {
            strip + list
        };
        // En M3 los filtros van en una fila de chips bajo el buscador.
        let chips = if m3 { crate::hover::M3_CHIPS_H } else { 0.0 };
        (BAND_H + chips + body + FOOTER_H + SIDE_PAD).min(self.max_height.unwrap_or(PANEL_H))
    }

    fn entry_of(&self, pick: usize) -> Option<usize> {
        match *self.picks.get(pick)? {
            Pick::Strip(slot) => self.strip.get(slot).copied(),
            Pick::Row(row) => match self.rows[row] {
                Row::Item(index, _) => Some(index),
                Row::Header(_) => None,
            },
        }
    }

    fn selected_entry(&self) -> Option<usize> {
        self.entry_of(self.selected)
    }

    fn select(&mut self, pick: usize, cx: &mut Context<Self>) {
        self.select_with(pick, true, cx);
    }

    /// Con el cursor no se desplaza la lista: lo que está bajo el cursor ya se
    /// ve, y moverla haría saltar la fila.
    fn select_with(&mut self, pick: usize, reveal: bool, cx: &mut Context<Self>) {
        let pick = pick.min(self.picks.len().saturating_sub(1));
        if pick == self.selected {
            return;
        }
        self.selected = pick;
        if reveal {
            match self.picks.get(pick).copied() {
                Some(Pick::Row(row)) => self.list.scroll_to_reveal_item(row),
                Some(Pick::Strip(slot)) => self.reveal_strip(slot),
                None => {}
            }
            if let Some(&at) = self.picks.get(pick) {
                self.near_end(at, cx);
            }
        }
        cx.notify();
    }

    fn tile_width(&self, slot: usize) -> f32 {
        match self.entries[self.strip[slot]].content {
            Content::Color(..) => SWATCH_W,
            _ => THUMB_W,
        }
    }

    /// Dónde empieza cada ficha de la tira, contando desde el relleno izquierdo.
    fn strip_edges(&self) -> Vec<f32> {
        let mut x = 0.0;
        (0..self.strip.len())
            .map(|slot| {
                let at = x;
                x += self.tile_width(slot) + TILE_GAP;
                at
            })
            .collect()
    }

    /// Lo que se ve de la tira: desde dónde y cuánto.
    fn strip_viewport(&self) -> (f32, f32) {
        let scrolled = (-f32::from(self.strip_scroll.offset().x)).max(0.0);
        let width = f32::from(self.strip_scroll.bounds().size.width);
        (scrolled, if width > 0.0 { width } else { PANEL_W })
    }

    /// Las fichas que se dibujan: las visibles y un poco más a cada lado. Con
    /// miles de imágenes, dibujarlas todas las decodificaría todas.
    fn strip_window(&self, edges: &[f32]) -> std::ops::Range<usize> {
        let (scrolled, width) = self.strip_viewport();
        let from = scrolled - STRIP_OVERSCAN - THUMB_W - SIDE_PAD;
        let to = scrolled + width + STRIP_OVERSCAN - SIDE_PAD;
        let first = edges.partition_point(|&x| x < from).min(edges.len().saturating_sub(1));
        let end = edges.partition_point(|&x| x <= to).max(first);
        first..end
    }

    /// Desplaza la tira lo justo para que se vea la ficha `slot`.
    fn reveal_strip(&self, slot: usize) {
        let Some(&at) = self.strip_edges().get(slot) else {
            return;
        };
        let (scrolled, width) = self.strip_viewport();
        let (left, right) = (at, at + self.tile_width(slot) + SIDE_PAD * 2.);
        let to = if left < scrolled {
            left
        } else if right > scrolled + width {
            right - width
        } else {
            return;
        };
        let offset = self.strip_scroll.offset();
        self.strip_scroll.set_offset(gpui::point(px(-to.max(0.0)), offset.y));
    }

    fn hover_pick(&mut self, target: Pick, cx: &mut Context<Self>) {
        if let Some(pick) = self.picks.iter().position(|p| *p == target) {
            self.select_with(pick, false, cx);
        }
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.saturating_sub(1), cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected + 1, cx);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_entry() {
            self.paste(index, cx);
        }
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        if !self.pinned {
            cx.emit(PanelEvent::Close);
        }
    }

    fn toggle_selected(&mut self, _: &ToggleFavorite, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_entry() {
            self.toggle_favorite(index, cx);
        }
    }

    /// Ctrl+E: la imagen elegida, a la pizarra.
    fn draw_selected(&mut self, _: &DrawImage, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_entry() {
            self.draw(index, cx);
        }
    }

    /// Ctrl+K: la imagen elegida, a la conversación abierta de Atic Code.
    fn to_code_selected(&mut self, _: &SendToCode, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_entry() {
            self.to_code(index, cx);
        }
    }

    /// Ctrl+O: la imagen elegida, en el visor de imágenes del sistema.
    fn open_selected(&mut self, _: &OpenImage, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_entry() {
            self.open_image(index, cx);
        }
    }

    fn open_image(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Content::Image(Picture::File(path))) = self.entries.get(index).map(|e| &e.content) else {
            return;
        };
        // `explorer <archivo>` lo abre con la app predeterminada.
        if let Err(error) = crate::paths::open(path.as_ref()) {
            eprintln!("portapapeles: no se pudo abrir la imagen: {error}");
            self.show_note(t("pill.clipboard.openImageFailed"), cx);
        }
    }

    /// La imagen al celular conectado (`phone.send_file`, por el registro de
    /// acciones). Las que no están en disco se guardan antes en un PNG temporal.
    fn send_to_phone(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(path) = self.image_file(index, cx) else {
            return;
        };
        self.send_in_background(
            move || crate::phone_share::send_file("clipboard", &path),
            t("pill.clipboard.sendingToPhone"),
            cx,
        );
    }

    /// El texto de una fila al portapapeles del celular (`phone.send_text`).
    fn send_text_to_phone(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Content::Text(text)) = self.entries.get(index).map(|e| e.content.clone()) else {
            return;
        };
        self.send_in_background(
            move || crate::phone_share::send_text("clipboard", &text, t("pill.phoneShare.fileTitle")),
            t("pill.phoneShare.sentText"),
            cx,
        );
    }

    /// Corre un envío al celular fuera del hilo de la UI y avisa en el pie: primero
    /// que va, después `done` o el motivo si falló.
    fn send_in_background(&mut self, send: impl FnOnce() -> Result<(), String> + Send + 'static, done: &'static str, cx: &mut Context<Self>) {
        self.show_note(t("pill.clipboard.sendingToPhone"), cx);
        cx.spawn(async move |this, cx| {
            let sent = cx.background_spawn(async move { send() }).await;
            let _ = this.update(cx, |panel, cx| match sent {
                Ok(()) => panel.show_note(done, cx),
                Err(error) => panel.show_note(error, cx),
            });
        })
        .detach();
    }

    /// La imagen adjunta en la conversación abierta de Atic Code, lista para escribirle.
    fn to_code(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(path) = self.image_file(index, cx) {
            cx.emit(PanelEvent::ToCode(path));
        }
    }

    /// El archivo de una imagen del historial. Las que no están en disco se guardan antes en
    /// un PNG temporal.
    fn image_file(&mut self, index: usize, cx: &mut Context<Self>) -> Option<PathBuf> {
        let Some(Content::Image(picture)) = self.entries.get(index).map(|e| e.content.clone()) else {
            return None;
        };
        match picture {
            Picture::File(path) => Some(path.to_path_buf()),
            Picture::Embedded(image) => {
                let path = std::env::temp_dir().join(format!("atic-{}.png", self.entries[index].id));
                if std::fs::write(&path, image.bytes()).is_err() {
                    self.show_note(t("pill.clipboard.prepImageFailed"), cx);
                    return None;
                }
                Some(path)
            }
        }
    }

    /// Un enlace copiado, abierto en el navegador del celular (`phone::open_on_phone`).
    fn open_on_phone(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Content::Text(text)) = self.entries.get(index).map(|e| e.content.clone()) else {
            return;
        };
        let note = if crate::phone::open_on_phone(&text) { t("pill.clipboard.openingOnPhone") } else { t("pill.clipboard.cantOpenOnPhone") };
        self.show_note(note, cx);
    }

    /// Ctrl+T: el texto de la imagen elegida, al portapapeles.
    fn read_selected(&mut self, _: &ReadText, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_entry() {
            self.read_text(index, cx);
        }
    }

    fn read_text(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Content::Image(picture)) = self.entries.get(index).map(|e| e.content.clone()) else {
            return;
        };
        let ocr_key = self.entries[index].ocr_key.clone();
        // Ya leída en segundo plano: al instante.
        if let Some(text) = ocr_key.as_deref().and_then(ocr_index::text) {
            if text.trim().is_empty() {
                self.show_note(t("pill.clipboard.noTextInImage"), cx);
            } else {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.show_note(t("toast.textCopied"), cx);
            }
            return;
        }
        if self.reading {
            return;
        }
        self.reading = true;
        self.show_note(t("pill.clipboard.readingText"), cx);
        cx.spawn(async move |this, cx| {
            let text = cx
                .background_spawn(async move {
                    let image = picture.load().map_err(|error| error.to_string())?;
                    let mut bgra = image::load_from_memory(&image.bytes)
                        .map_err(|error| error.to_string())?
                        .to_rgba8();
                    let (width, height) = bgra.dimensions();
                    for pixel in bgra.chunks_exact_mut(4) {
                        pixel.swap(0, 2);
                    }
                    crate::ocr::recognize(width, height, &bgra)
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.reading = false;
                if let (Ok(text), Some(key)) = (&text, &ocr_key) {
                    ocr_index::store(key, text);
                }
                match text {
                    Ok(text) if !text.trim().is_empty() => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        panel.show_note(t("toast.textCopied"), cx);
                    }
                    Ok(_) => panel.show_note(t("pill.clipboard.noTextInImage"), cx),
                    Err(error) => {
                        eprintln!("portapapeles: OCR: {error}");
                        panel.show_note(t("pill.clipboard.readFailed"), cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Un aviso en el pie por unos segundos.
    fn show_note(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        const NOTE_FOR: std::time::Duration = std::time::Duration::from_secs(3);
        self.note = Some((text.into(), std::time::Instant::now()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE_FOR).await;
            let _ = this.update(cx, |panel, cx| {
                if panel.note.as_ref().is_some_and(|(_, at)| at.elapsed() >= NOTE_FOR) {
                    panel.note = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Editar la imagen: la pill la abre en el editor con el panel Estilo
    /// (`Pill::edit_entry`).
    fn draw(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get(index).filter(|e| matches!(e.content, Content::Image(_))) {
            cx.emit(PanelEvent::Draw(entry.clone()));
        }
    }

    fn remove_selected(&mut self, _: &Remove, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_entry() {
            let keep = self.selected;
            self.remove(index, cx);
            self.select(keep, cx);
        }
    }

    /// Ctrl+N pega el N-ésimo texto de la lista.
    fn quick(&mut self, number: usize, cx: &mut Context<Self>) {
        let index = self.rows.iter().find_map(|row| match *row {
            Row::Item(index, Some(n)) if n == number => Some(index),
            _ => None,
        });
        if let Some(index) = index {
            self.paste(index, cx);
        }
    }

    fn paste(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get(index) {
            cx.emit(PanelEvent::Paste(entry.clone()));
        }
    }

    fn maybe_start_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((index, origin)) = self.press else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.press = None;
            return;
        }
        let delta = event.position - origin;
        let distance = f32::from(delta.x).hypot(f32::from(delta.y));
        if distance < DRAG_THRESHOLD {
            return;
        }
        self.press = None;
        self.dragged = true;
        if let Some(entry) = self.entries.get(index) {
            cx.emit(PanelEvent::Drag(entry.clone()));
        }
    }

    fn toggle_favorite(&mut self, index: usize, cx: &mut Context<Self>) {
        let selected_key = self.entries[index].key.clone();
        let entry = &mut self.entries[index];
        entry.pinned = !entry.pinned;
        let pinned = entry.pinned;
        if !crate::clipboard_owner::set_pinned(&entry.key, pinned) {
            self.local
                .pins
                .insert(entry.key.to_string(), pinned);
            self.local.save();
        }
        for entry in self.home.iter_mut().filter(|entry| entry.key == selected_key) {
            entry.pinned = pinned;
        }
        // La entrada cambia de grupo: la selección la sigue.
        self.rebuild(cx);
        if let Some(pick) = (0..self.picks.len()).find(|&pick| {
            self.entry_of(pick)
                .is_some_and(|i| self.entries[i].key == selected_key)
        }) {
            self.select(pick, cx);
        }
        cx.notify();
    }

    /// Cuántas entradas se borraron aquí (siguen en el historial).
    pub fn hidden_count(&self) -> usize {
        self.local.hidden.len()
    }

    /// Vuelve a mostrar lo borrado aquí, releyendo el historial de Atic.
    pub fn unhide_all(&mut self, cx: &mut Context<Self>) {
        self.local.hidden.clear();
        self.local.save();
        self.reload(cx);
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        let entry = self.entries.remove(index);
        self.home.retain(|other| other.key != entry.key);
        if !crate::clipboard_owner::delete(&entry.key) {
            self.local.hidden.push(entry.key.to_string());
            self.local.save();
        }
        self.rebuild(cx);
        cx.notify();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        // Un segundo clic en el filtro activo lo apaga.
        self.filter = if self.filter == filter {
            Filter::All
        } else {
            filter
        };
        self.refilter(cx);
    }

    fn icon_button(
        &self,
        id: &'static str,
        icon: &'static str,
        tip: &'static str,
        active: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = &self.colors;
        let (text, faint) = (colors.text, colors.faint);
        if let Some(s) = colors.m3 {
            // Los filtros como botones de alternar de M3.
            let on_click = cx.listener(move |panel, _: &ClickEvent, _, cx| on_click(panel, cx));
            return crate::hover::round_button_m3(id, icon, tip, active, id == "clip-pin", s, on_click);
        }
        round_button(
            id,
            icon,
            tip,
            active,
            text,
            faint,
            cx.listener(move |panel, _: &ClickEvent, _, cx| on_click(panel, cx)),
        )
    }

    /// Mouse sobre una entrada: apretar arma el arrastre, soltar sin moverse
    /// pega.
    fn pressable<E: InteractiveElement + StatefulInteractiveElement>(
        &self,
        element: E,
        index: usize,
        cx: &mut Context<Self>,
    ) -> E {
        element
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |panel, event: &MouseDownEvent, _, _| {
                    panel.press = Some((index, event.position));
                    panel.dragged = false;
                }),
            )
            .on_mouse_move(cx.listener(|panel, event: &MouseMoveEvent, _, cx| {
                panel.maybe_start_drag(event, cx)
            }))
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                panel.press = None;
                if !panel.dragged {
                    panel.paste(index, cx)
                }
            }))
    }

    fn render_band(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(s) = self.colors.m3 {
            return self.render_band_m3(s, cx);
        }
        div()
            .h(px(BAND_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            // El hueco de la marca también cierra, como clic en la marca.
            .when(self.mark_gap, |el| {
                el.mark_gap("clip-mark", cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(PanelEvent::Close)), SIDE_PAD)
            })
            .when(!self.mark_gap, |el| {
                el.pr(px(SIDE_PAD)).pl(px(14.)).child(
                    svg()
                        .path(crate::icons::themed("icons/search.svg"))
                        .size(px(13.))
                        .flex_none()
                        .mr(px(6.))
                        .text_color(self.colors.faint),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .child(self.search.clone()),
            )
            .child(self.icon_button(
                "clip-text",
                "icons/type.svg",
                t("pill.clipboard.onlyText"),
                self.filter == Filter::Text,
                |panel, cx| panel.set_filter(Filter::Text, cx),
                cx,
            ))
            .child(self.icon_button(
                "clip-images",
                "icons/image.svg",
                t("pill.clipboard.onlyImages"),
                self.filter == Filter::Images,
                |panel, cx| panel.set_filter(Filter::Images, cx),
                cx,
            ))
            .child(self.icon_button(
                "clip-favorites",
                "icons/star.svg",
                t("overlay.favorites"),
                self.favorites_only,
                |panel, cx| {
                    panel.favorites_only = !panel.favorites_only;
                    panel.refilter(cx);
                },
                cx,
            ))
            .child(self.icon_button(
                "clip-pin",
                "icons/pin.svg",
                if self.pinned { t("pill.clipboard.unpin") } else { t("pill.clipboard.pin") },
                self.pinned,
                |panel, cx| {
                    panel.pinned = !panel.pinned;
                    cx.notify();
                },
                cx,
            ))
            .into_any_element()
    }

    /// La franja en M3 Expressive: el buscador como SearchBar (píldora con la
    /// lupa) y el pin; los filtros bajan a la fila de chips (`render_chips_m3`).
    fn render_band_m3(&self, s: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .h(px(BAND_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.))
            .when(self.mark_gap, |el| {
                el.mark_gap("clip-mark", cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(PanelEvent::Close)), SIDE_PAD)
            })
            .when(!self.mark_gap, |el| el.px(px(SIDE_PAD)))
            .child(crate::hover::m3_search_bar(&s, self.search.clone()))
            .child(self.icon_button(
                "clip-pin",
                "icons/pin.svg",
                if self.pinned { t("pill.clipboard.unpin") } else { t("pill.clipboard.pin") },
                self.pinned,
                |panel, cx| {
                    panel.pinned = !panel.pinned;
                    cx.notify();
                },
                cx,
            ))
            .into_any_element()
    }

    /// Los filtros como chips de filtro de M3: un segundo clic en el elegido
    /// lo apaga (`set_filter`).
    fn render_chips_m3(&self, s: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        use crate::hover::m3_filter_chip;
        div()
            .h(px(crate::hover::M3_CHIPS_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(SIDE_PAD + 4.))
            .pb(px(6.))
            .child(m3_filter_chip(
                "clip-chip-text",
                "icons/type.svg",
                t("pill.clipboard.chipText"),
                self.filter == Filter::Text,
                s,
                cx.listener(|panel, _: &ClickEvent, _, cx| panel.set_filter(Filter::Text, cx)),
            ))
            .child(m3_filter_chip(
                "clip-chip-images",
                "icons/image.svg",
                t("pill.clipboard.chipImages"),
                self.filter == Filter::Images,
                s,
                cx.listener(|panel, _: &ClickEvent, _, cx| panel.set_filter(Filter::Images, cx)),
            ))
            .child(m3_filter_chip(
                "clip-chip-favorites",
                "icons/star.svg",
                t("overlay.favorites"),
                self.favorites_only,
                s,
                cx.listener(|panel, _: &ClickEvent, _, cx| {
                    panel.favorites_only = !panel.favorites_only;
                    panel.refilter(cx);
                }),
            ))
            .into_any_element()
    }

    fn render_strip(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.strip.is_empty() {
            return None;
        }
        let colors = &self.colors;
        let (text, faint) = (colors.text, colors.faint);
        // En Expressive, la elegida se marca en el acento.
        let ring = colors.m3.map_or(text, |s| s.primary);
        let selected = self.picks.get(self.selected).copied();
        let phone_links = crate::phone::can_open_links();
        // Solo lo visible; lo demás lo ocupan dos espacios del mismo ancho.
        let edges = self.strip_edges();
        let drawn = self.strip_window(&edges);
        let total = edges.last().map_or(0.0, |&x| x + self.tile_width(edges.len() - 1));
        let spacer = |width: f32| div().flex_none().w(px(width.max(0.0))).h(px(STRIP_H));
        let before = (drawn.start > 0).then(|| spacer(edges[drawn.start] - TILE_GAP));
        let after = (drawn.end < edges.len()).then(|| spacer(total - edges[drawn.end]));
        let tiles = drawn
            .map(|slot| {
                let index = self.strip[slot];
                let entry = &self.entries[index];
                let is_selected = selected == Some(Pick::Strip(slot));
                let tile = div()
                    .id(("clip-tile", entry.id))
                    .h(px(STRIP_H))
                    .flex_none()
                    // En M3, esquinas M como las tarjetas chicas.
                    .rounded(px(if colors.m3.is_some() { 12. } else { 8. }))
                    .overflow_hidden()
                    .cursor_pointer()
                    .border_2()
                    // Pasar el cursor la elige: la vista previa la sigue.
                    .on_hover(cx.listener(move |panel, hovered: &bool, _, cx| {
                        if *hovered {
                            panel.hover_pick(Pick::Strip(slot), cx);
                        }
                    }));
                let is_image = matches!(entry.content, Content::Image(_));
                let tile = match &entry.content {
                    Content::Image(picture) => tile.w(px(THUMB_W)).bg(text.opacity(0.06)).child(crate::release::scoped(
                        SharedString::from(format!("clip-thumb-{}", entry.key)),
                        picture
                            .view()
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover)
                            // Un PNG grande tarda en decodificarse; uno borrado
                            // no llega nunca.
                            .with_loading(move || div().size_full().into_any_element())
                            .with_fallback(move || {
                                div()
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        svg().path(crate::icons::themed("icons/image.svg")).size(px(14.)).text_color(faint),
                                    )
                                    .into_any_element()
                            }),
                    )),
                    Content::Color(_, color) => tile.w(px(SWATCH_W)).bg(*color),
                    Content::Text(_) => tile,
                };
                // Un enlace o un color: a lo más dos botones, en sus esquinas.
                let button = |id: &'static str, icon: &'static str, tip: &'static str, action: fn(&mut Self, usize, &mut Context<Self>)| {
                    div()
                        .id((id, entry.id))
                        .absolute()
                        .size(px(TILE_ACTION))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(TILE_ACTION / 2.))
                        .bg(gpui::black().opacity(0.6))
                        .hover(|style| style.bg(gpui::black().opacity(0.85)))
                        .tooltip(crate::hover::tip(tip))
                        .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            action(panel, index, cx)
                        }))
                        .child(svg().path(crate::icons::themed(icon)).size(px(12.)).text_color(gpui::white()))
                };
                // Una imagen: con el cursor encima se oscurece entera (los íconos
                // se leen sobre una foto clara o una oscura) y las acciones van en
                // una grilla centrada de 3 + 2, con el mismo blanco y el mismo aire
                // entre todas. Antes iban sueltas en las esquinas y al centro, con
                // posiciones a mano que no contaban el borde: quedaban corridas y
                // se pisaban.
                let action = |id: &'static str, icon: &'static str, tip: &'static str, key: Option<&'static str>, on: bool, action: fn(&mut Self, usize, &mut Context<Self>)| {
                    div()
                        .id((id, entry.id))
                        .size(px(TILE_ACTION))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(TILE_ACTION / 2.))
                        // Encendida (la favorita), rellena como un botón de alternar de M3.
                        .when(on, |el| el.bg(gpui::white().opacity(0.92)))
                        .hover(move |style| style.bg(if on { gpui::white() } else { gpui::white().opacity(0.22) }))
                        .tooltip(crate::hover::tip_keyed(tip, key.map(crate::keymap::hint)))
                        .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            action(panel, index, cx)
                        }))
                        .child(
                            svg()
                                .path(crate::icons::styled(icon, crate::icons::expressive(), on))
                                .size(px(13.))
                                .text_color(if on { gpui::black() } else { gpui::white() }),
                        )
                };
                let pinned = entry.pinned;
                let favorite_tip = if pinned { t("pill.clipboard.tileUnfavorite") } else { t("pill.clipboard.tileFavorite") };
                let overlay = is_image.then(|| {
                    let corner = if crate::phone::can_send_files() {
                        action("clip-phone", "icons/smartphone.svg", t("pill.clipboard.tileToPhone"), None, false, Self::send_to_phone)
                    } else {
                        action("clip-open", "icons/external-link.svg", t("pill.clipboard.tileOpen"), Some("Ctrl+O"), false, Self::open_image)
                    };
                    let row = || div().flex().gap(px(TILE_ACTION_GAP));
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(TILE_ACTION_GAP))
                        .bg(gpui::black().opacity(0.5))
                        .child(
                            row()
                                .child(action("clip-text", "icons/scan-text.svg", t("pill.clipboard.tileReadText"), Some("Ctrl+T"), false, Self::read_text))
                                .child(action("clip-draw", "icons/pencil.svg", t("pill.clipboard.tileEdit"), Some("Ctrl+E"), false, Self::draw))
                                .child(action("clip-code", "icons/code.svg", t("pill.clipboard.tileToCode"), Some("Ctrl+K"), false, Self::to_code)),
                        )
                        .child(
                            row()
                                .child(corner)
                                .child(action("clip-tile-star", "icons/star.svg", favorite_tip, Some("Ctrl+D"), pinned, Self::toggle_favorite)),
                        )
                });
                // Un enlace, con un celular que sabe abrirlos: al navegador de él.
                let link = phone_links && matches!(&entry.content, Content::Text(text) if atic_sync::is_web_url(text.trim()));
                let link_button = (!is_image && link).then(|| {
                    button("clip-link-phone", "icons/smartphone.svg", t("pill.clipboard.tileLinkToPhone"), Self::open_on_phone)
                        .top(px(4.))
                        .right(px(4.))
                });
                // Una favorita deja la estrella siempre a la vista (en una imagen,
                // hasta que el cursor muestra la grilla, que ya la trae).
                let star = button("clip-tile-star", "icons/star.svg", favorite_tip, Self::toggle_favorite).bottom(px(4.)).left(px(4.));
                let tile = tile.relative();
                // Los botones siguen el mismo hover que el borde (`fx`): el
                // `group_hover` de GPUI no veía el cursor dentro de él.
                self.pressable(tile, index, cx)
                    .fx(("clip-tile-fx", entry.id), move |el, h| {
                        let show = h.over;
                        let hovering = show > 0.01;
                        // Elegida, borde lleno; con el cursor encima, a medias.
                        el.border_color(if is_selected { ring.opacity(0.9) } else { text.opacity(0.35 * show) })
                            .when_some(overlay.filter(|_| hovering), |el, overlay| el.child(overlay.opacity(show)))
                            .when_some(link_button.filter(|_| hovering), |el, b| el.child(b.opacity(show)))
                            .when(if is_image { pinned && !hovering } else { pinned || hovering }, |el| {
                                el.child(star.opacity(if pinned { 1.0 } else { show }))
                            })
                    })
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        // La rueda del mouse avanza la tira de lado: GPUI la pasa al eje x
        // cuando solo ese tiene scroll.
        Some(
            div()
                .id("clip-strip")
                .flex_none()
                .flex()
                .gap(px(TILE_GAP))
                .px(px(SIDE_PAD))
                .mb(px(STRIP_PAD))
                .overflow_x_scroll()
                .track_scroll(&self.strip_scroll)
                .children(before)
                .children(tiles)
                .children(after),
        )
    }

    fn render_row(&self, row: usize, now: chrono::DateTime<chrono::Local>, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.colors;
        let (text, muted, faint) = (colors.text, colors.muted, colors.faint);
        let (index, quick) = match (self.rows[row], colors.m3) {
            (Row::Header(label), Some(s)) => {
                // El subtítulo de la lista de M3: en el acento, con aire arriba.
                return div()
                    .w_full()
                    .h(px(HEADER_H_M3))
                    .px(px(SIDE_PAD + 12.))
                    .flex()
                    .items_end()
                    .pb(px(6.))
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(s.primary)
                    .child(label)
                    .into_any_element();
            }
            (Row::Header(label), None) => {
                return div()
                    .w_full()
                    .h(px(HEADER_H))
                    .px(px(SIDE_PAD + 8.))
                    .flex()
                    .items_end()
                    .pb(px(4.))
                    .text_size(px(10.))
                    .text_color(colors.muted)
                    // En Expressive, el subtítulo de lista de M3: en el acento.
                    .when_some(colors.m3, |el, s| el.text_color(s.primary).font_weight(gpui::FontWeight::MEDIUM))
                    .child(label)
                    .into_any_element()
            }
            (Row::Item(index, quick), _) => (index, quick),
        };
        if let Some(s) = colors.m3 {
            return self.render_row_m3(row, index, quick, s, now, cx);
        }
        let entry = &self.entries[index];
        let selected = self.picks.get(self.selected) == Some(&Pick::Row(row));
        let secret = entry.secret;
        let pinned = entry.pinned;
        let looks_like_code = entry.looks_like_code();

        let actions = div()
            .absolute()
            .right(px(0.))
            .top(px(0.))
            .h_full()
            .flex()
            .items_center()
            .child(
                div()
                    .id(("clip-star", entry.id))
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(11.))
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        panel.toggle_favorite(index, cx)
                    }))
                    .child(
                        svg()
                            .path(crate::icons::themed("icons/star.svg"))
                            .size(px(12.))
                            .text_color(if pinned { text } else { muted }),
                    )
                    .hover_bg(("clip-star-fx", entry.id), text.opacity(0.0), text.opacity(0.1)),
            )
            .child(
                div()
                    .id(("clip-remove", entry.id))
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(11.))
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        panel.remove(index, cx)
                    }))
                    .child(svg().path(crate::icons::themed("icons/x.svg")).size(px(12.)).text_color(muted))
                    .hover_bg(("clip-remove-fx", entry.id), text.opacity(0.0), text.opacity(0.1)),
            );

        let row_el = div()
            .id(("clip-row", entry.id))
            .w_full()
            .h(px(ROW_H))
            .px(px(8.))
            .flex()
            .items_center()
            .on_hover(cx.listener(move |panel, hovered: &bool, _, cx| {
                if *hovered {
                    panel.hover_pick(Pick::Row(row), cx);
                }
            }))
            .gap(px(8.))
            .rounded(px(10.))
            .cursor_pointer()
            .child(
                div()
                    .w(px(10.))
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(faint)
                    .children(quick.map(|n| n.to_string())),
            )
            // De dónde vino: el ícono de la app, o el de texto si Atic no lo
            // registró (entradas anteriores a `sourceApp`).
            .child(match entry.source_icon.clone() {
                Some(icon) => img(icon).size(px(14.)).flex_none().into_any_element(),
                None => svg()
                    .path(crate::icons::themed("icons/type.svg"))
                    .size(px(12.))
                    .mx(px(1.))
                    .flex_none()
                    .text_color(faint)
                    .into_any_element(),
            })
            .when(secret, |el| {
                el.child(
                    svg()
                        .path(crate::icons::themed("icons/lock.svg"))
                        .size(px(11.))
                        .flex_none()
                        .text_color(muted),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .when(looks_like_code, |el| {
                        el.font_family(crate::fonts::MONO).text_size(px(11.))
                    })
                    .truncate()
                    .child(entry.preview.clone()),
            );
        let when = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(px(10.))
            .text_color(faint)
            .when(pinned, |el| el.child(svg().path(crate::icons::themed("icons/star.svg")).size(px(10.)).text_color(muted)))
            .child(history::short_when(entry.created_ms, now));
        // `list` mide cada fila por su contenido: sin `w_full` la fila queda
        // del ancho de su texto y la hora flota al medio.
        div()
            .w_full()
            .px(px(SIDE_PAD))
            .child(
                self.pressable(row_el, index, cx)
                    .fx(("clip-row-fx", entry.id), move |el, h| {
                        // La hora se va y las acciones llegan cruzándose,
                        // como `.clip-quick` en la web.
                        el.bg(h.mix(text.opacity(0.0), text.opacity(0.08))).child(
                            div()
                                .relative()
                                .w(px(48.))
                                .h_full()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_end()
                                .child(when.opacity(1.0 - h.over))
                                .child(
                                    actions
                                        .opacity(h.over)
                                        .when(h.over < 0.05, |el| el.invisible()),
                                ),
                        )
                    })
                    .lit(selected),
            )
            .into_any_element()
    }

    /// Una entrada como ListItem de M3: su contenedor tonal dentro del grupo
    /// del día (esquinas grandes afuera, chicas entre filas, que se cuadran al
    /// apretar), la app de origen en una forma a la cabeza y la hora o las
    /// acciones al final. La elegida (con el cursor o las flechas) pasa al
    /// contenedor secundario.
    fn render_row_m3(
        &self,
        row: usize,
        index: usize,
        quick: Option<usize>,
        s: gpui_m3::Scheme,
        now: chrono::DateTime<chrono::Local>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &self.entries[index];
        let selected = self.picks.get(self.selected) == Some(&Pick::Row(row));
        let (first, last) = self.group_ends(row);
        let pinned = entry.pinned;
        let looks_like_code = entry.looks_like_code();

        let action = |id: &'static str, icon: &'static str, color: Hsla| {
            div()
                .id((id, entry.id))
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .child(svg().path(crate::icons::themed(icon)).size(px(13.)).text_color(color))
                .fx((id, entry.id), move |el, h| el.bg(color.opacity(crate::pill_look::PillTokens::layer_alpha(h.t, h.press))))
        };
        let star_color = if pinned { s.primary } else { s.on_surface_variant };
        // Un texto con secretos no se ofrece para mandarlo al celular.
        let phone_text = crate::phone::can_send_files() && matches!(entry.content, Content::Text(_)) && !entry.secret;
        let to_phone = phone_text.then(|| {
            div()
                .id(("clip-phone-m3", entry.id))
                .tooltip(crate::hover::tip(t("pill.phoneShare.action")))
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    panel.send_text_to_phone(index, cx)
                }))
                .child(action("clip-phone-fx", "icons/smartphone.svg", s.on_surface_variant))
        });
        let actions = div()
            .absolute()
            .right(px(0.))
            .top(px(0.))
            .h_full()
            .flex()
            .items_center()
            .children(to_phone)
            .child(
                div()
                    .id(("clip-star-m3", entry.id))
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        panel.toggle_favorite(index, cx)
                    }))
                    .child(action("clip-star-fx", "icons/star.svg", star_color)),
            )
            .child(
                div()
                    .id(("clip-remove-m3", entry.id))
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        panel.remove(index, cx)
                    }))
                    .child(action("clip-remove-fx", "icons/x.svg", s.on_surface_variant)),
            );
        let when = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(px(11.))
            .text_color(s.on_surface_variant)
            .when(pinned, |el| el.child(svg().path(crate::icons::themed("icons/star.svg")).size(px(11.)).text_color(s.primary)))
            .child(history::short_when(entry.created_ms, now));
        let leading = match entry.source_icon.clone() {
            Some(icon) => img(icon).size(px(16.)).into_any_element(),
            None => svg().path(crate::icons::themed("icons/type.svg")).size(px(13.)).text_color(s.on_surface_variant).into_any_element(),
        };
        let row_el = div()
            .id(("clip-row", entry.id))
            .w_full()
            .h(px(ROW_H_M3 - 2.))
            .pl(px(6.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .on_hover(cx.listener(move |panel, hovered: &bool, _, cx| {
                if *hovered {
                    panel.hover_pick(Pick::Row(row), cx);
                }
            }))
            .child(crate::hover::m3_leading(&s, 26., 13., leading))
            .when(entry.secret, |el| {
                el.child(svg().path(crate::icons::themed("icons/lock.svg")).size(px(11.)).flex_none().text_color(s.on_surface_variant))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .when(looks_like_code, |el| el.font_family(crate::fonts::MONO).text_size(px(11.)))
                    .truncate()
                    .child(entry.preview.clone()),
            )
            .children(quick.map(|n| {
                div()
                    .flex_none()
                    .small_text(10.)
                    .text_color(s.on_surface_variant)
                    .child(n.to_string())
            }));
        div()
            .w_full()
            .px(px(SIDE_PAD))
            .pb(px(2.))
            .child(
                self.pressable(row_el, index, cx)
                    .fx_cx(("clip-row-fx", entry.id), move |el, h, window, cx| {
                        let (top, bottom) =
                            crate::hover::m3_press_radii(h, first, last, crate::hover::M3_GROUP_RADII, window, cx);
                        // Del contenedor de la lista al secundario con el cursor
                        // o las flechas; apretada, la capa de estado encima.
                        let bg = gpui_m3::theme::mix(s.secondary_container, s.surface_container_high, h.t);
                        let fg = gpui_m3::theme::mix(s.on_secondary_container, s.on_surface, h.t);
                        let press = crate::hover::Hover { t: 0.0, ..h };
                        el.rounded_tl(px(top))
                            .rounded_tr(px(top))
                            .rounded_bl(px(bottom))
                            .rounded_br(px(bottom))
                            .bg(crate::hover::m3_layer(bg, fg, press))
                            .text_color(fg)
                            .child(
                                div()
                                    .relative()
                                    .w(px(if phone_text { 82. } else { 56. }))
                                    .h_full()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .child(when.opacity(1.0 - h.over))
                                    .child(actions.opacity(h.over).when(h.over < 0.05, |el| el.invisible())),
                            )
                    })
                    .lit(selected),
            )
            .into_any_element()
    }

    fn empty_message(&self) -> &'static str {
        if self.home.is_empty() {
            t("pill.clipboard.emptyHistory")
        } else if self.favorites_only && !self.entries.iter().chain(&self.home).any(|entry| entry.pinned) {
            crate::keymap::hint(t("pill.clipboard.noFavorites"))
        } else {
            t("pill.clipboard.noMatch")
        }
    }
}

impl Render for ClipboardPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // El estilo de la pill puede cambiar con el panel ya creado.
        self.colors = Colors::current();
        // Cerca del final de la tira (al desplazarla), la página siguiente.
        if self.more_strip && !self.strip.is_empty() {
            let drawn = self.strip_window(&self.strip_edges());
            self.near_end(Pick::Strip(drawn.end.saturating_sub(1)), cx);
        }
        let (text, muted) = (self.colors.text, self.colors.muted);
        self.search.update(cx, |input, cx| input.set_colors(text, muted, text, cx));
        let colors = &self.colors;
        let text = colors.text;
        let m3 = colors.m3;

        let body = if let (true, Some(s)) = (self.picks.is_empty(), m3) {
            // El estado vacío de M3: una forma grande con el portapapeles.
            let shape = if self.home.is_empty() { ShapeName::Cookie9 } else { ShapeName::Clover4 };
            let icon = if self.home.is_empty() { "icons/clipboard.svg" } else { "icons/search.svg" };
            crate::hover::m3_empty_state(&s, shape, icon, self.empty_message())
                .h(px(crate::hover::M3_EMPTY_H))
                .flex_none()
                .into_any_element()
        } else if self.picks.is_empty() {
            div()
                .h(px(EMPTY_H))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .text_color(colors.muted)
                .child(self.empty_message())
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .children(self.render_strip(cx))
                .when(!self.rows.is_empty(), |el| {
                    // En el notch, la barra aparece solo mientras te desplazas.
                    el.child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(
                                list(
                                    self.list.clone(),
                                    cx.processor(|panel, row: usize, _, cx| {
                                        panel.near_end(Pick::Row(row), cx);
                                        panel.render_row(row, chrono::Local::now(), cx)
                                    }),
                                )
                                .w_full()
                                .flex_1(),
                            )
                            .child(gpui_m3::Scrollbar::new("clipboard-bar", self.list.clone()).mode(gpui_m3::ScrollbarMode::Transient)),
                    )
                })
                .into_any_element()
        };

        let footer = div()
            .h(px(FOOTER_H))
            .flex_none()
            .flex()
            .items_center()
            .px(px(SIDE_PAD + 8.))
            .small_text(10.)
            .text_color(colors.muted)
            .when(m3.is_some(), |el| el.truncate())
            .child(match &self.note {
                Some((note, _)) => note.clone(),
                None if self
                    .selected_entry()
                    .is_some_and(|index| matches!(self.entries[index].content, Content::Image(_))) =>
                {
                    crate::keymap::hint(t("pill.clipboard.hintImage")).into()
                }
                None => crate::keymap::hint(t("pill.clipboard.hintText")).into(),
            });

        let root = div()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::toggle_selected))
            .on_action(cx.listener(Self::draw_selected))
            .on_action(cx.listener(Self::open_selected))
            .on_action(cx.listener(Self::to_code_selected))
            .on_action(cx.listener(Self::read_selected))
            .on_action(cx.listener(Self::remove_selected))
            .on_action(cx.listener(|panel, _: &Quick1, _, cx| panel.quick(1, cx)))
            .on_action(cx.listener(|panel, _: &Quick2, _, cx| panel.quick(2, cx)))
            .on_action(cx.listener(|panel, _: &Quick3, _, cx| panel.quick(3, cx)))
            .on_action(cx.listener(|panel, _: &Quick4, _, cx| panel.quick(4, cx)))
            .on_action(cx.listener(|panel, _: &Quick5, _, cx| panel.quick(5, cx)))
            .on_action(cx.listener(|panel, _: &Quick6, _, cx| panel.quick(6, cx)))
            .on_action(cx.listener(|panel, _: &Quick7, _, cx| panel.quick(7, cx)))
            .on_action(cx.listener(|panel, _: &Quick8, _, cx| panel.quick(8, cx)))
            .on_action(cx.listener(|panel, _: &Quick9, _, cx| panel.quick(9, cx)))
            .size_full()
            .flex()
            .flex_col()
            .pb(px(SIDE_PAD))
            .font_family(crate::fonts::UI)
            .text_color(text)
            .child(self.render_band(cx));
        match m3 {
            Some(s) => {
                // En M3 el contenido entra escalonado y corto (EFFECTS): los
                // chips, la lista y el pie, uno tras otro.
                let chips = crate::hover::m3_enter("clip-enter-chips", 0, window, cx);
                let list = crate::hover::m3_enter("clip-enter-body", 1, window, cx);
                let foot = crate::hover::m3_enter("clip-enter-foot", 2, window, cx);
                root.child(div().flex_none().opacity(chips).child(self.render_chips_m3(s, cx)))
                    .child(div().flex_1().min_h_0().flex().flex_col().opacity(list).child(body))
                    .child(footer.opacity(foot))
            }
            None => root.child(body).child(footer),
        }
    }
}

/// ¿Lo plegado de una entrada (su texto y, en una imagen, lo que dice)
/// coincide con la búsqueda ya plegada? La frase entera o todas sus palabras,
/// en cualquier orden.
pub fn matches_query(folded: &str, query: &str) -> bool {
    folded.contains(query.trim()) || query.split_whitespace().all(|token| folded.contains(token))
}

/// 100 entradas para probar sin la carpeta de Atic.
fn mock_entries() -> Vec<Entry> {
    let texts = [
        "Reunión con el equipo de plataforma el jueves a las 10:30",
        "https://github.com/zed-industries/zed/tree/main/crates/gpui",
        "SELECT id, nombre, db_name FROM mantenedor.cliente WHERE activo = 1;",
        "pnpm --dir apps/desktop exec vitest run src/lib/clipboardSearch.test.ts",
        "Gracias por el envío, lo reviso mañana temprano y te confirmo.",
        "cargo test --locked -p atic-core historial",
        "Dirección: Av. Providencia 1234, oficina 56, Santiago",
        "fn main() { println!(\"hola desde la pill\"); }",
        "El informe trimestral quedó en la carpeta compartida de Operaciones",
        "calcantara@ejemplo.cl",
        "https://claude.ai/code",
        "Pendiente: revisar la animación de la rueda en monitores 150 %",
        "TODO(pill): mover la isla cuando hay notch",
        "Contraseña del wifi de invitados: pídela en recepción",
        "{ \"tema\": \"atic\", \"modo\": \"oscuro\", \"rueda\": 9 }",
        "Número de seguimiento: 7AB3-55Q2-910Z",
    ];
    let colors = ["#e85a52", "#6faf88", "rgb(212, 168, 75)", "#8fa9b8", "#1a1a18"];
    let images = [
        (
            "Captura · gráfico de ventas",
            history::embedded(include_bytes!("../assets/mock/grafico.png")),
        ),
        (
            "Captura · ventana de la app",
            history::embedded(include_bytes!("../assets/mock/ventana.png")),
        ),
        (
            "atardecer.png",
            history::embedded(include_bytes!("../assets/mock/atardecer.png")),
        ),
        (
            "Ícono de Atic",
            history::embedded(include_bytes!("../assets/mock/icono.png")),
        ),
    ];

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();
    (0..100)
        .map(|id| {
            let (content, preview): (Content, SharedString) = match id % 9 {
                4 => {
                    let label = colors[id % colors.len()];
                    let color = history::parse_color(label).unwrap_or_default();
                    (Content::Color(label.into(), color), label.into())
                }
                7 => {
                    let (name, picture) = &images[id % images.len()];
                    (Content::Image(picture.clone()), (*name).into())
                }
                _ => {
                    let text: SharedString = texts[id % texts.len()].into();
                    (Content::Text(text.clone()), text)
                }
            };
            Entry {
                // Cada entrada, unos 37 minutos antes que la anterior.
                created_ms: now_ms.saturating_sub(id as u64 * 37 * 60_000),
                pinned: id % 13 == 2,
                ..Entry::new(id, format!("mock-{id}").into(), content, &preview)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_entry() -> Entry {
        Entry::new(0, "img".into(), Content::Text("Imagen 800×600".into()), "Imagen 800×600")
    }

    #[test]
    fn la_busqueda_encuentra_el_texto_de_la_imagen() {
        let mut entry = image_entry();
        assert!(!matches_query(&entry.folded, &fold("factura")));
        entry.add_ocr_text("Factura N° 1234\nTotal a pagar: $45.990\nDirección: Av. Providencia");
        assert!(entry.ocr_folded);
        assert!(matches_query(&entry.folded, &fold("Factura")));
        // Palabras en cualquier orden, sin tildes, mezclando la etiqueta.
        assert!(matches_query(&entry.folded, &fold("pagar total")));
        assert!(matches_query(&entry.folded, &fold("direccion")));
        assert!(matches_query(&entry.folded, &fold("imagen 1234")));
        assert!(!matches_query(&entry.folded, &fold("boleta")));
    }

    #[test]
    fn una_imagen_sin_texto_queda_leida_y_sin_cambios() {
        let mut entry = image_entry();
        let before = entry.folded.clone();
        entry.add_ocr_text("  \n ");
        assert!(entry.ocr_folded);
        assert_eq!(entry.folded, before);
    }

    #[test]
    fn un_secreto_en_la_imagen_no_se_encuentra_por_su_valor() {
        let mut entry = image_entry();
        entry.add_ocr_text("API_KEY=Xk29fj2Lq0");
        assert!(matches_query(&entry.folded, &fold("api_key")));
        assert!(!matches_query(&entry.folded, &fold("xk29fj2lq0")));
    }

    #[test]
    fn la_busqueda_vacia_muestra_todo() {
        assert!(matches_query("lo que sea", ""));
        assert!(matches_query("lo que sea", "   "));
    }
}
