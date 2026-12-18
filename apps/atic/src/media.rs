//! Ahora suena: lo que reproduce cualquier app que se lo cuenta a Windows
//! (Spotify, el navegador con YouTube…), con carátula y controles.
//!
//! Un hilo lee la sesión de medios del sistema
//! (`GlobalSystemMediaTransportControlsSessionManager`, la misma de las
//! teclas multimedia) y el nivel real de la salida de audio
//! (`IAudioMeterInformation`) para la onda de la pill. La pill solo mira el
//! estado compartido: no espera a Windows en ningún cuadro.
//!
//! El panel es la «Portada» del diseño (Claude Design, «Ahora suena · notch
//! de Atic»): la carátula grande y nítida arriba, que se funde hacia abajo
//! en su propio difuminado, con el título encima; debajo la barra de
//! progreso que se arrastra, ±10 s, y el volumen y la salida de audio (que
//! despliega la lista de parlantes y audífonos).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    actions, AnyElement, canvas, div, img, relative, linear_color_stop, linear_gradient, prelude::*, px, rgb, svg, App,
    Bounds, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, HighlightStyle, Hsla, KeyBinding,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, RenderImage,
    SharedString, StyledText, Window,
};

use gpui::ElementId;
use gpui_m3::interaction::{interactive, state_layer, use_interaction};
use gpui_m3::motion::animate_f32;
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use gpui_m3::Spring;

use crate::clipboard::MarkGapExt;
use crate::anim::{SpringKind, SpringTrack};
use crate::hover::HoverExt;
use crate::theme::SmallText;
use crate::clipboard::BAND_H;

pub mod lyric_wave;
pub mod lyrics;
use crate::system::os::{AppAudio, Backend, Cmd, Snapshot, Want};

/// Lo que suena ahora.
#[derive(Clone, Default)]
pub struct Track {
    /// Qué sesión de Windows es (su AppUserModelID, con `#2`, `#3`… si una
    /// app abre varias).
    pub id: String,
    pub title: String,
    pub artist: String,
    /// El disco, si la app lo informa (para elegir la letra de esa edición).
    pub album: String,
    /// La app que reproduce (su AppUserModelID, para el nombre).
    pub source: String,
    pub playing: bool,
    pub art: Option<Arc<RenderImage>>,
    /// La carátula chica y difuminada, para el fondo del panel.
    pub backdrop: Option<Arc<RenderImage>>,
    /// La carátula grande, nítida y desvanecida hacia abajo: la portada.
    pub hero: Option<Arc<RenderImage>>,
    /// Posición y duración en segundos, si la app las informa.
    pub position: Option<(f32, f32)>,
    /// Cuándo se leyó la posición: entre lecturas se adelanta sola.
    pub read_at: Option<Instant>,
}

impl Track {
    /// La posición ahora, contando lo que pasó desde la última lectura.
    pub fn position_now(&self) -> Option<(f32, f32)> {
        let (pos, end) = self.position?;
        let elapsed = if self.playing {
            self.read_at.map_or(0.0, |at| at.elapsed().as_secs_f32())
        } else {
            0.0
        };
        Some(((pos + elapsed).min(end), end))
    }
}

#[derive(Clone, Copy)]
pub enum Control {
    Toggle,
    Next,
    Previous,
    /// Ir a un segundo de la canción.
    Seek(f32),
    /// Adelantar o retroceder tantos segundos.
    Jump(f32),
    /// Detener (las apps que no saben detenerse, se pausan).
    Stop,
    /// Nada: solo despierta la consulta (al elegir otra fuente).
    Refresh,
    /// Windows avisó un cambio: despierta la consulta, sin la prisa de un
    /// control del usuario.
    Changed,
}

/// El estado que comparte el hilo con la pill.
#[derive(Clone)]
pub struct Media {
    /// La fuente principal: la de la portada, el tab y la letra.
    track: Arc<Mutex<Option<Track>>>,
    /// Las demás fuentes que tiene Windows (otra app sonando o en pausa), y
    /// el orden de todas, como las lista Windows.
    others: Arc<Mutex<(Vec<String>, Vec<Track>)>>,
    /// La carátula chica de cada fuente que no es la principal.
    minis: Arc<Mutex<std::collections::HashMap<String, Arc<RenderImage>>>>,
    /// La fuente que eligió el usuario y cuándo. Manda hasta que otra
    /// empiece a sonar después.
    pin: Arc<Mutex<Option<(String, Instant)>>>,
    /// Sube cada vez que cambia la pista o su estado.
    version: Arc<AtomicU64>,
    /// Nivel pico de la salida (0..1), como bits de `f32`.
    level: Arc<AtomicU32>,
    /// Después de mover la canción: a dónde se fue y cuándo. Muchas apps
    /// tardan en informar la posición nueva; mientras tanto manda esta.
    hold: Arc<Mutex<Option<(f32, Instant)>>>,
    /// Después de pausar o seguir: el estado que ya se mostró y cuándo. Una
    /// lectura vieja que llega antes de que la app obedezca no lo deshace.
    toggled: Arc<Mutex<Option<(bool, Instant)>>>,
    /// La carátula ya preparada. Va aparte de la pista: se decodifica en su
    /// propio hilo y llega cuando está lista, sin frenar la lectura.
    art: Arc<Mutex<ArtSet>>,
    /// La escala de la pantalla del panel (bits de `f32`): la portada se
    /// arma a pixeles reales para que GPUI no la estire.
    scale: Arc<AtomicU32>,
    /// La letra sincronizada de la pista, cuando llega (`lyrics.rs`).
    lyrics: Arc<Mutex<lyrics::Slot>>,
    /// Pide la letra de cada pista nueva; `None` sin red (`PILL_MEDIA_ONLINE=0`).
    lyrics_tx: Option<mpsc::Sender<lyrics::Ask>>,
    /// La última pista cuya letra se pidió.
    asked: Arc<Mutex<String>>,
    /// Mostrar la letra, en el notch y en el panel (se elige en Ahora suena y
    /// se guarda en `<datos de Atic>\pill\media.txt`).
    show_lyrics: Arc<std::sync::atomic::AtomicBool>,
    tx: mpsc::Sender<(Option<String>, Control)>,
    /// Lo que suena en el celular vinculado (`phone.rs`): una fuente más, y
    /// la del tab si en el PC no suena nada.
    phone: Arc<Mutex<Option<Track>>>,
}

/// El id de la fuente del celular.
pub const PHONE_SOURCE: &str = "atic-phone";

/// Una carátula chica para una fila de fuentes (la del celular): cuadrada,
/// 96 px, en BGRA.
pub(crate) fn mini_art(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let side = decoded.width().min(decoded.height());
    let square = decoded.crop_imm((decoded.width() - side) / 2, (decoded.height() - side) / 2, side, side);
    let mut rgba = square.resize_exact(96, 96, image::imageops::FilterType::Triangle).to_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

/// Carátula chica (para la pill), fondo difuminado y portada.
#[derive(Clone, Default)]
struct ArtSet {
    art: Option<Arc<RenderImage>>,
    backdrop: Option<Arc<RenderImage>>,
    hero: Option<Arc<RenderImage>>,
}

impl ArtSet {
    /// Suelta las texturas de una portada que ya no se muestra (la chica, si
    /// no es la de la lista de fuentes, que se sigue viendo).
    fn release(self, media: &Media) {
        let shared = |art: &Arc<RenderImage>| media.minis.lock().is_ok_and(|minis| minis.values().any(|m| Arc::ptr_eq(m, art)));
        if let Some(art) = self.art.filter(|art| !shared(art)) {
            crate::release::image(art);
        }
        crate::release::maybe(self.backdrop);
        crate::release::maybe(self.hero);
    }
}

/// Lo que dura el salto «a la espera» antes de creerle a la app.
const HOLD_FOR: Duration = Duration::from_secs(3);
/// Lo mismo para pausar o seguir.
const TOGGLE_FOR: Duration = Duration::from_millis(2000);

impl Media {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        let media = Self {
            track: Default::default(),
            others: Default::default(),
            minis: Default::default(),
            pin: Default::default(),
            version: Default::default(),
            level: Default::default(),
            hold: Default::default(),
            toggled: Default::default(),
            art: Default::default(),
            scale: Arc::new(AtomicU32::new(1f32.to_bits())),
            phone: Default::default(),
            lyrics: Default::default(),
            lyrics_tx: None,
            asked: Default::default(),
            show_lyrics: Arc::new(std::sync::atomic::AtomicBool::new(load_show_lyrics())),
            tx,
        };
        let mut media = media;
        if itunes::enabled() && std::env::var_os("PILL_MEDIA_DEMO").is_none() {
            let version = media.version.clone();
            media.lyrics_tx = Some(lyrics::spawn(media.lyrics.clone(), move || {
                version.fetch_add(1, Ordering::Relaxed);
            }));
        }
        // `PILL_MEDIA_DEMO=1`: una pista inventada sonando, para ver el tab y la
        // bandeja con música sin tocar el reproductor de verdad.
        if std::env::var_os("PILL_MEDIA_DEMO").is_some() {
            media.publish(Some(Track {
                id: "Spotify.exe".into(),
                title: "Luz de neón".into(),
                artist: "Marea Alta".into(),
                source: "Spotify".into(),
                playing: true,
                position: Some((84.0, 222.0)),
                read_at: Some(Instant::now()),
                ..Default::default()
            }));
            // Una letra inventada que avanza con la pista, para ver los versos.
            let demo: String = (0..60)
                .map(|i| {
                    let at = 70.0 + i as f32 * 4.0;
                    let text = if i % 6 == 5 { "" } else { DEMO_VERSES[i % DEMO_VERSES.len()] };
                    format!("[{:02}:{:05.2}]{text}\n", (at / 60.0) as u32, at % 60.0)
                })
                .collect();
            if let Ok(mut slot) = media.lyrics.lock() {
                *slot = lyrics::Slot { key: "Luz de neón\u{1}Marea Alta".into(), lines: Some(Arc::new(lyrics::parse(&demo))) };
            }
            // Y otras dos fuentes, para ver la lista: un video en pausa y un podcast.
            let others = vec![
                Track {
                    id: "F0DC299D809B9700".into(),
                    title: "Cómo se hace un sintetizador desde cero".into(),
                    artist: "Taller Analógico".into(),
                    source: "F0DC299D809B9700".into(),
                    position: Some((431.0, 1260.0)),
                    read_at: Some(Instant::now()),
                    ..Default::default()
                },
                Track {
                    id: "Chrome".into(),
                    title: "Episodio 112: la ciudad de noche".into(),
                    artist: "Radio Ruido".into(),
                    source: "Chrome".into(),
                    playing: true,
                    ..Default::default()
                },
            ];
            let order = vec!["Spotify.exe".into(), "F0DC299D809B9700".into(), "Chrome".into()];
            media.publish_others(order, others);
            return media;
        }
        let shared = media.clone();
        std::thread::Builder::new()
            .name("medios".into())
            .spawn(move || imp::run(shared, rx))
            .expect("hilo de medios");
        media
    }

    /// La fuente principal: la del PC o, si no suena nada ahí, la del celular.
    pub fn track(&self) -> Option<Track> {
        self.pc_track().or_else(|| self.phone_track())
    }

    fn phone_track(&self) -> Option<Track> {
        self.phone.lock().ok()?.clone()
    }

    /// Lo que suena en el celular, o `None`. Lo fija `phone.rs`.
    pub fn set_phone(&self, track: Option<Track>) {
        if let Ok(mut slot) = self.phone.lock() {
            *slot = track;
        }
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    /// Solo lo del PC (lo que se le cuenta al celular, que no debe volver).
    pub fn pc_track(&self) -> Option<Track> {
        let mut track = self.track.lock().ok()?.clone()?;
        if let Ok(set) = self.art.lock() {
            track.art = set.art.clone();
            track.backdrop = set.backdrop.clone();
            track.hero = set.hero.clone();
        }
        Some(track)
    }

    /// Todas las fuentes, en el orden de Windows: la principal con su
    /// carátula, las demás con la chica.
    pub fn sources(&self) -> Vec<Track> {
        let primary = self.track();
        let Ok(others) = self.others.lock() else {
            return primary.into_iter().collect();
        };
        let minis = self.minis.lock().ok();
        let (order, list) = &*others;
        let mut out: Vec<Track> = order
            .iter()
            .filter_map(|id| {
                if primary.as_ref().is_some_and(|p| &p.id == id) {
                    return primary.clone();
                }
                let mut track = list.iter().find(|t| &t.id == id)?.clone();
                track.art = minis.as_ref().and_then(|m| m.get(id).cloned());
                Some(track)
            })
            .collect();
        // La principal recién elegida puede no estar todavía en el orden.
        if let Some(p) = primary.filter(|p| !out.iter().any(|t| t.id == p.id)) {
            out.insert(0, p);
        }
        if let Some(phone) = self.phone_track().filter(|t| !out.iter().any(|o| o.id == t.id)) {
            out.push(phone);
        }
        out
    }

    /// Mostrar esta fuente en la portada. Se ve al tiro: la pista pasa a ser
    /// la principal mientras Windows confirma.
    pub fn focus(&self, id: &str) {
        // El celular ya es la principal cuando el PC calla; si no, no compite.
        if id == PHONE_SOURCE {
            return;
        }
        if let Ok(mut pin) = self.pin.lock() {
            *pin = Some((id.to_string(), Instant::now()));
        }
        {
            let (Ok(mut slot), Ok(mut others)) = (self.track.lock(), self.others.lock()) else {
                return;
            };
            if slot.as_ref().is_some_and(|t| t.id == id) {
                return;
            }
            let Some(i) = others.1.iter().position(|t| t.id == id) else {
                return;
            };
            let chosen = others.1.remove(i);
            if let Some(old) = slot.replace(chosen) {
                others.1.push(old);
            }
        }
        // La portada vieja no le corresponde: queda la chica hasta que llegue la suya.
        let old = match (self.art.lock(), self.minis.lock()) {
            (Ok(mut set), Ok(minis)) => Some(std::mem::replace(&mut *set, ArtSet { art: minis.get(id).cloned(), ..Default::default() })),
            _ => None,
        };
        if let Some(old) = old {
            old.release(self);
        }
        self.version.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send((None, Control::Refresh));
    }

    /// El panel avisa la escala de su pantalla; si cambia, la portada se rehace.
    pub fn set_scale(&self, scale: f32) {
        self.scale.store(scale.clamp(1.0, 4.0).to_bits(), Ordering::Relaxed);
    }

    fn scale(&self) -> f32 {
        f32::from_bits(self.scale.load(Ordering::Relaxed))
    }

    /// Si se muestra la letra.
    pub fn show_lyrics(&self) -> bool {
        self.show_lyrics.load(Ordering::Relaxed)
    }

    pub fn set_show_lyrics(&self, on: bool) {
        self.show_lyrics.store(on, Ordering::Relaxed);
        save_show_lyrics(on);
    }

    /// La letra de la pista que suena, si ya llegó y es de esta pista.
    /// Apagada (botón «Letra» de Ahora suena) no hay: ni en el notch ni en el panel.
    pub fn lyrics(&self) -> Option<lyrics::Lines> {
        if !self.show_lyrics() {
            return None;
        }
        let key = self.track.lock().ok()?.as_ref().map(track_key)?;
        let slot = self.lyrics.lock().ok()?;
        (slot.key == key).then(|| slot.lines.clone()).flatten()
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    pub fn control(&self, control: Control) {
        self.control_on(None, control);
    }

    /// Un control para una fuente; `None` es la principal.
    pub fn control_on(&self, id: Option<&str>, control: Control) {
        // El celular: la orden viaja por el canal, Windows no lo conoce.
        let to_phone = match id {
            Some(id) => id == PHONE_SOURCE,
            None => self.pc_track().is_none() && self.phone_track().is_some(),
        };
        if to_phone {
            crate::phone::media_control(control);
            return;
        }
        let primary = self.track.lock().ok().and_then(|t| t.as_ref().map(|t| t.id.clone()));
        if let Some(id) = id.filter(|id| primary.as_deref() != Some(*id)) {
            if let (Control::Toggle | Control::Stop, Ok(mut others)) = (&control, self.others.lock()) {
                if let Some(track) = others.1.iter_mut().find(|t| t.id == id) {
                    track.playing = matches!(control, Control::Toggle) && !track.playing;
                }
            }
            self.version.fetch_add(1, Ordering::Relaxed);
            let _ = self.tx.send((Some(id.to_string()), control));
            return;
        }
        // Que se vea al tiro: la posición cambia antes de que Windows confirme.
        if let Ok(mut slot) = self.track.lock() {
            if let Some(track) = slot.as_mut() {
                let now = track.position_now();
                let target = match (&control, now) {
                    (Control::Seek(to), Some((_, end))) => Some((to.clamp(0.0, end), end)),
                    (Control::Jump(by), Some((pos, end))) => Some(((pos + by).clamp(0.0, end), end)),
                    _ => None,
                };
                if let Some((to, end)) = target {
                    track.position = Some((to, end));
                    track.read_at = Some(Instant::now());
                    if let Ok(mut hold) = self.hold.lock() {
                        *hold = Some((to, Instant::now()));
                    }
                }
                match (&control, now) {
                    (Control::Toggle | Control::Stop, _) => {
                        track.position = now;
                        track.read_at = Some(Instant::now());
                        track.playing = matches!(control, Control::Toggle) && !track.playing;
                        if let Ok(mut toggled) = self.toggled.lock() {
                            *toggled = Some((track.playing, Instant::now()));
                        }
                    }
                    _ => {}
                }
            }
        }
        let _ = self.tx.send((None, control));
    }

    /// Las demás fuentes y el orden de todas.
    fn publish_others(&self, order: Vec<String>, others: Vec<Track>) {
        if let Ok(mut minis) = self.minis.lock() {
            minis.retain(|id, art| {
                let keep = order.contains(id);
                if !keep {
                    crate::release::image(art.clone());
                }
                keep
            });
        }
        if let Ok(mut slot) = self.others.lock() {
            *slot = (order, others);
        }
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    fn pinned(&self) -> Option<(String, Instant)> {
        self.pin.lock().ok()?.clone()
    }

    fn publish(&self, mut track: Option<Track>) {
        // Recién movida la canción, una lectura que todavía trae la posición
        // vieja no la devuelve atrás.
        if let (Some(t), Ok(mut hold)) = (track.as_mut(), self.hold.lock()) {
            if let (Some((to, at)), Some((pos, end))) = (*hold, t.position) {
                let expected = to + if t.playing { at.elapsed().as_secs_f32() } else { 0.0 };
                if at.elapsed() < HOLD_FOR && (pos - expected).abs() > 1.5 {
                    t.position = Some((expected.min(end), end));
                    t.read_at = Some(Instant::now());
                } else {
                    *hold = None;
                }
            }
        }
        // Recién pausada o seguida, una lectura que todavía trae el estado
        // anterior no lo devuelve; la que lo confirma suelta la espera.
        if let (Some(t), Ok(mut toggled)) = (track.as_mut(), self.toggled.lock()) {
            if let Some((playing, at)) = *toggled {
                if at.elapsed() < TOGGLE_FOR && t.playing != playing {
                    t.playing = playing;
                    t.read_at = Some(Instant::now());
                } else {
                    *toggled = None;
                }
            }
        }
        // Pista nueva: se pide su letra (una vez por pista).
        if let (Some(t), Some(tx)) = (track.as_ref(), self.lyrics_tx.as_ref()) {
            let key = track_key(t);
            if let Ok(mut asked) = self.asked.lock() {
                if *asked != key {
                    *asked = key.clone();
                    let _ = tx.send(lyrics::Ask {
                        key,
                        title: t.title.clone(),
                        artist: t.artist.clone(),
                        album: t.album.clone(),
                        duration: t.position.map(|(_, end)| end),
                    });
                }
            }
        }
        if let Ok(mut slot) = self.track.lock() {
            *slot = track;
        }
        self.version.fetch_add(1, Ordering::Relaxed);
    }
}

fn media_file() -> Option<std::path::PathBuf> {
    crate::paths::file("media.txt")
}

/// Por omisión hay letra; `letra=no` la apaga (en el notch y en el panel).
fn load_show_lyrics() -> bool {
    let text = media_file().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    !text.lines().any(|l| l.trim() == "letra=no")
}

fn save_show_lyrics(on: bool) {
    let Some(path) = media_file() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, if on { "letra=si\n" } else { "letra=no\n" });
}

/// La fuente principal: la última que empezó a sonar, salvo que el usuario
/// haya elegido otra (`pin`) después. Con dos que empezaron juntas (al
/// abrir), la primera de la lista. `None` si nada suena ni hay elegida.
fn choose(states: &[(String, Option<Instant>)], pin: Option<(String, Instant)>) -> Option<String> {
    let mut newest: Option<(&String, Instant)> = None;
    for (id, since) in states {
        if let Some(since) = *since {
            if newest.is_none_or(|(_, n)| since > n) {
                newest = Some((id, since));
            }
        }
    }
    match (pin, newest) {
        (Some((pinned, at)), Some((id, since))) => Some(if since > at { id.clone() } else { pinned }),
        (Some((pinned, _)), None) => Some(pinned),
        (None, Some((id, _))) => Some(id.clone()),
        (None, None) => None,
    }
}

/// Qué pista es: título y artista.
fn track_key(track: &Track) -> String {
    format!("{}\u{1}{}", track.title, track.artist)
}

const DEMO_VERSES: [&str; 5] = [
    "Las luces de la ciudad se apagan una a una",
    "y yo sigo acá, contando los semáforos",
    "Neón en el vidrio",
    "un reflejo que no es mío pero se le parece mucho a lo que fui",
    "Luz de neón",
];

/// El nombre de la app que reproduce, de su AppUserModelID.
pub fn source_name(aumid: &str) -> String {
    let lower = aumid.to_lowercase();
    // Algunas apps (Zen, por ejemplo) se presentan con un código: mejor nada.
    if lower.len() >= 12 && lower.chars().all(|c| c.is_ascii_hexdigit()) {
        return String::new();
    }
    let known = [
        // Atic-play (`Ciat.AticPlay`; antes de fijar su id, `atic-play.exe`).
        ("aticplay", "Atic-play"),
        ("atic-play", "Atic-play"),
        ("spotify", "Spotify"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("firefox", "Firefox"),
        ("zen", "Zen"),
        ("vlc", "VLC"),
        ("zunemusic", "Reproductor multimedia"),
        ("music", "Música"),
    ];
    if let Some((_, name)) = known.iter().find(|(key, _)| lower.contains(key)) {
        return (*name).into();
    }
    // `Empresa.App_xxxx!App` o `app.exe`: lo legible es el nombre del medio.
    let base = aumid.split('!').next().unwrap_or(aumid);
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base);
    let base = base.split('_').next().unwrap_or(base);
    let base = base.trim_end_matches(".exe");
    base.rsplit('.').next().unwrap_or(base).to_string()
}

/// El nombre para mostrar: el de `source_name` o, si la app se presenta con
/// un código (Zen, Firefox), el de su carpeta.
pub fn source_label(aumid: &str) -> String {
    let name = source_name(aumid);
    if !name.is_empty() {
        return name;
    }
    app_dir(aumid)
        .and_then(|dir| std::path::Path::new(&dir).file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// La carpeta de una app que se presenta con un código. Firefox y sus
/// derivados (Zen) lo sacan de su carpeta y lo anotan en el registro
/// (`Software\Mozilla\Firefox\TaskBarIDs`: carpeta → código).
pub fn app_dir(aumid: &str) -> Option<String> {
    static CACHE: Mutex<Option<std::collections::HashMap<String, Option<String>>>> = Mutex::new(None);
    let lower = aumid.to_lowercase();
    if lower.len() < 12 || !lower.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut cache = CACHE.lock().ok()?;
    cache
        .get_or_insert_with(Default::default)
        .entry(aumid.to_string())
        .or_insert_with(|| imp::taskbar_dir(aumid))
        .clone()
}

/// Si el proceso `path` es de la app que reproduce `aumid` (`dir`: su
/// carpeta, si se sabe). Así se encuentra su volumen en el mezclador.
pub fn same_app(aumid: &str, dir: Option<&str>, path: &str) -> bool {
    let path = path.to_lowercase().replace('/', "\\");
    if let Some(dir) = dir {
        let dir = dir.to_lowercase();
        return path.starts_with(&format!("{}\\", dir.trim_end_matches('\\')));
    }
    let exe = path.rsplit('\\').next().unwrap_or(&path).trim_end_matches(".exe").to_string();
    let lower = aumid.to_lowercase();
    let known = [
        ("aticplay", "atic-play"),
        ("atic-play", "atic-play"),
        ("spotify", "spotify"),
        ("msedge", "msedge"),
        ("chrome", "chrome"),
        ("firefox", "firefox"),
        ("zen", "zen"),
        ("vlc", "vlc"),
        ("zunemusic", "microsoft.media.player"),
        ("brave", "brave"),
        ("opera", "opera"),
    ];
    if let Some((_, stem)) = known.iter().find(|(key, _)| lower.contains(key)) {
        return exe == *stem;
    }
    let base = lower.split('!').next().unwrap_or(&lower);
    // Una app de la Tienda: `Empresa.App_xxxx!App` vive en `WindowsApps\Empresa.App_…`.
    if let Some((family, _)) = base.split_once('_') {
        return path.contains(&format!("\\windowsapps\\{family}_"));
    }
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base).trim_end_matches(".exe");
    !base.is_empty() && exe == base
}

/// Trae al frente la app que suena: la ventana cuyo título nombra la canción (un navegador
/// lleva el de la pestaña activa) o, si ninguna, la de más arriba. `false` si no tiene
/// ventana a la vista.
#[cfg(windows)]
pub fn focus_source(track: &Track) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowTextW, IsIconic, ShowWindow, SW_RESTORE};
    let running = crate::running::scan();
    let dir = app_dir(&track.source);
    let windows: Vec<isize> = running
        .windows
        .iter()
        .filter(|(exe, _)| same_app(&track.source, dir.as_deref(), exe))
        .flat_map(|(_, list)| list.iter().copied())
        .collect();
    let title_of = |hwnd: isize| {
        let mut buffer = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd as _, buffer.as_mut_ptr(), buffer.len() as i32) };
        String::from_utf16_lossy(&buffer[..len.max(0) as usize]).to_lowercase()
    };
    let song = track.title.trim().to_lowercase();
    let pick = windows
        .iter()
        .copied()
        .find(|&hwnd| !song.is_empty() && title_of(hwnd).contains(&song))
        .or_else(|| windows.first().copied());
    let Some(hwnd) = pick else {
        return false;
    };
    unsafe {
        if IsIconic(hwnd as _) != 0 {
            ShowWindow(hwnd as _, SW_RESTORE);
        }
    }
    crate::paste::force_foreground(hwnd);
    true
}

/// En macOS la fuente es el identificador de la app (`raw.bundle`).
#[cfg(target_os = "macos")]
pub fn focus_source(track: &Track) -> bool {
    crate::platform::paste::focus_bundle(&track.source)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn focus_source(_: &Track) -> bool {
    false
}

/// Lado del fondo difuminado, en pixeles, sin el borde repetido.
const BACKDROP_PX: u32 = 36;
/// El borde repetido alrededor del fondo (ver `backdrop_image`).
const BACKDROP_PAD: u32 = 1;

/// Agranda la imagen repitiendo `pad` pixeles de su borde por cada lado.
fn pad_edges(image: &image::RgbaImage, pad: u32) -> image::RgbaImage {
    let (w, h) = image.dimensions();
    image::RgbaImage::from_fn(w + 2 * pad, h + 2 * pad, |x, y| {
        *image.get_pixel(x.saturating_sub(pad).min(w - 1), y.saturating_sub(pad).min(h - 1))
    })
}

/// El fondo difuminado estirado sobre su padre, que tiene que recortar
/// (`overflow_hidden`). Es una imagen chica muy agrandada y GPUI la toma del
/// atlas sin margen y con filtro lineal: el pixel del borde se mezcla con la
/// imagen vecina del atlas y, agrandado, se veía como una franja oscura que
/// se salía de las esquinas redondas. El borde repetido queda afuera del
/// recorte y se lleva esa mezcla.
pub(crate) fn backdrop_image(image: Arc<RenderImage>) -> gpui::Img {
    let edge = BACKDROP_PAD as f32 / BACKDROP_PX as f32;
    img(image)
        .absolute()
        .left(relative(-edge))
        .top(relative(-edge))
        .w(relative(1.0 + 2.0 * edge))
        .h(relative(1.0 + 2.0 * edge))
        .object_fit(ObjectFit::Fill)
}

/// El hilo de carátulas, el mismo en Windows y en macOS: recibe la carátula
/// que da el sistema y deja lista la de la pill, el fondo y la portada.
#[cfg(any(windows, target_os = "macos"))]
mod art {
    use super::*;

    /// Cuánto tapa el fondo arriba, donde es más fuerte.
    const BACKDROP_ALPHA: f32 = 0.9;
    /// La portada en puntos: el ancho del notch por el alto de la portada.
    const HERO_PT: (f32, f32) = (440.0, HERO_H);

    /// Lo que recibe el hilo de imágenes.
    pub(super) enum ArtJob {
        /// La carátula que da Windows (o `None`: la pista no trae).
        Thumb { key: String, title: String, artist: String, bytes: Option<Vec<u8>> },
        /// Una versión grande hallada en línea para la pista `key`.
        HiRes { key: String, bytes: Vec<u8> },
        /// La carátula de una fuente secundaria, para su fila.
        Mini { id: String, bytes: Option<Vec<u8>> },
    }

    /// Bajo este lado (en px) la carátula de Windows se busca más grande en
    /// línea: Zen y Firefox la entregan de 60×60.
    const SMALL_ART: u32 = 240;

    /// Cuánto se espera la carátula grande antes de mostrar la chica: así
    /// no se ve primero borrosa y después nítida.
    const HIRES_WAIT: Duration = Duration::from_millis(1500);

    /// El hilo de imágenes: recibe las carátulas y deja lista la versión para
    /// la pill, el fondo y la portada. Si la de Windows es chica, pide una
    /// grande a iTunes y mientras tanto deja la anterior; si la grande no
    /// llega a tiempo, muestra la chica. Las grandes quedan guardadas por
    /// pista: una consulta repetida no vuelve a la chica. Si cambia la
    /// escala del panel, rehace la portada.
    pub(super) fn spawn_art(media: Media) -> mpsc::Sender<ArtJob> {
        let (tx, rx) = mpsc::channel::<ArtJob>();
        let lookups = tx.clone();
        std::thread::Builder::new()
            .name("caratulas".into())
            .spawn(move || {
                let mut key = String::new();
                let mut bytes: Option<Vec<u8>> = None;
                let mut hires = false;
                let mut used_scale = 0.0f32;
                let mut searched = std::collections::HashSet::<String>::new();
                let mut found = std::collections::HashMap::<String, Vec<u8>>::new();
                // La chica de la pista actual, mientras se espera la grande.
                let mut waiting: Option<(Instant, Option<Vec<u8>>)> = None;
                loop {
                    let timeout = if waiting.is_some() { 100 } else { 400 };
                    let first = match rx.recv_timeout(Duration::from_millis(timeout)) {
                        Ok(job) => Some(job),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let mut changed = false;
                    // Si llegaron varias seguidas se aplican todas y se dibuja una vez.
                    for job in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
                        match job {
                            ArtJob::Thumb { key: k, title, artist, bytes: b } => {
                                // Con la grande ya puesta, la chica de la misma pista sobra.
                                if k == key && hires {
                                    continue;
                                }
                                if k == key {
                                    if let Some((_, pending)) = waiting.as_mut() {
                                        *pending = b;
                                        continue;
                                    }
                                }
                                if let Some(big) = found.get(&k) {
                                    (key, bytes, hires, waiting) = (k, Some(big.clone()), true, None);
                                    changed = true;
                                    continue;
                                }
                                let small = b.as_deref().map_or(true, |b| {
                                    image::ImageReader::new(std::io::Cursor::new(b))
                                        .with_guessed_format()
                                        .ok()
                                        .and_then(|r| r.into_dimensions().ok())
                                        .is_none_or(|(w, h)| w.min(h) < SMALL_ART)
                                });
                                hires = false;
                                key = k.clone();
                                if small && itunes::enabled() && searched.insert(k.clone()) {
                                    itunes::spawn_lookup(k, title, artist, lookups.clone());
                                    waiting = Some((Instant::now(), b));
                                } else {
                                    waiting = None;
                                    bytes = b;
                                    changed = true;
                                }
                            }
                            ArtJob::Mini { id, bytes: b } => {
                                let art = b.as_deref().and_then(mini_art);
                                if let Ok(mut minis) = media.minis.lock() {
                                    match art {
                                        Some(art) => crate::release::maybe(minis.insert(id, art)),
                                        None => crate::release::maybe(minis.remove(&id)),
                                    };
                                }
                                media.version.fetch_add(1, Ordering::Relaxed);
                            }
                            ArtJob::HiRes { key: k, bytes: b } => {
                                if found.len() > 40 {
                                    found.clear();
                                }
                                found.insert(k.clone(), b.clone());
                                if k == key {
                                    (bytes, hires, waiting) = (Some(b), true, None);
                                    changed = true;
                                }
                            }
                        }
                    }
                    // La grande no llegó (o iTunes no la tiene): la chica.
                    if waiting.as_ref().is_some_and(|(since, _)| since.elapsed() > HIRES_WAIT) {
                        bytes = waiting.take().and_then(|(_, b)| b);
                        changed = true;
                    }
                    let scale = media.scale();
                    if !changed && (bytes.is_none() || scale == used_scale) {
                        continue;
                    }
                    used_scale = scale;
                    let set = bytes.as_deref().map(|b| thumbnail(b, scale)).unwrap_or_default();
                    if let Ok(mut slot) = media.art.lock() {
                        let old = std::mem::replace(&mut *slot, set);
                        drop(slot);
                        old.release(&media);
                    }
                    media.version.fetch_add(1, Ordering::Relaxed);
                }
            })
            .expect("hilo de carátulas");
        tx
    }

    /// La carátula (cuadrada, 160 px) y su versión difuminada para el fondo,
    /// en BGRA, que es lo que GPUI dibuja directo. El fondo se difumina
    /// chico (40 px) y GPUI lo estira: queda suave sin costo.
    fn thumbnail(bytes: &[u8], scale: f32) -> ArtSet {
        let Ok(decoded) = image::load_from_memory(bytes) else {
            return ArtSet::default();
        };
        if std::env::var_os("PILL_DEBUG").is_some() {
            eprintln!("[medios] carátula {}×{} (escala {scale})", decoded.width(), decoded.height());
        }
        let side = decoded.width().min(decoded.height());
        let square = decoded.crop_imm(
            (decoded.width() - side) / 2,
            (decoded.height() - side) / 2,
            side,
            side,
        );
        let to_render = |mut rgba: image::RgbaImage| {
            for pixel in rgba.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            Arc::new(RenderImage::new([image::Frame::new(rgba)]))
        };
        let art = square
            .resize_exact(160, 160, image::imageops::FilterType::Triangle)
            .to_rgba8();
        // El difuminado oscurece los bordes (mezcla con lo de afuera): se
        // difumina más grande y se queda con el centro. Después se desvanece
        // hacia abajo en la imagen misma: así nunca llega a las esquinas del
        // notch (GPUI no recorta en redondo) y al crecer el notch no hay un
        // borde que se corte.
        let small = square
            .resize_exact(60, 60, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let blurred = image::imageops::blur(&small, 4.0);
        let mut backdrop = image::imageops::crop_imm(&blurred, 12, 12, BACKDROP_PX, BACKDROP_PX).to_image();
        let h = backdrop.height() as f32;
        for (_, y, pixel) in backdrop.enumerate_pixels_mut() {
            let t = y as f32 / (h - 1.0);
            let fade = (1.0 - t).powf(1.4);
            pixel.0[3] = (pixel.0[3] as f32 * fade * BACKDROP_ALPHA) as u8;
        }
        let backdrop = pad_edges(&backdrop, BACKDROP_PAD);
        // La portada: el ancho del notch por el alto de la portada, a
        // pixeles reales de la pantalla (GPUI la dibuja 1:1, sin estirar),
        // desvanecida en su último tramo para fundirse con el difuminado.
        // Se oscurece un poco hacia abajo para que el título se lea encima.
        let (w, h) = ((HERO_PT.0 * scale).round() as u32, (HERO_PT.1 * scale).round() as u32);
        // Se recorta la imagen original a la proporción de la portada (no al
        // cuadrado y después otra vez): una miniatura 16:9 de YouTube se usa
        // casi entera en vez de una franja angosta agrandada.
        let (sw, sh) = (decoded.width(), decoded.height());
        let (cw, ch) = if sw as f32 / sh as f32 > w as f32 / h as f32 {
            (((sh as f32 * w as f32 / h as f32).round() as u32).clamp(1, sw), sh)
        } else {
            (sw, ((sw as f32 * h as f32 / w as f32).round() as u32).clamp(1, sh))
        };
        let cropped = decoded.crop_imm((sw - cw) / 2, (sh - ch) / 2, cw, ch);
        let mut hero = cropped
            .resize_exact(w, h, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        // Las carátulas llegan chicas (y en JPEG): agrandadas mucho se ven los
        // bloques de la compresión. Un difuminado leve, según cuánto se
        // agrandó, los esconde sin que se note borrosa.
        let grow = w as f32 / cw as f32;
        if grow > 1.4 {
            hero = image::imageops::blur(&hero, (grow - 1.0) * 0.45);
        }
        for (_, y, pixel) in hero.enumerate_pixels_mut() {
            let t = y as f32 / (h - 1) as f32;
            let fade = if t < 0.55 { 1.0 } else { 1.0 - ((t - 0.55) / 0.45).powf(1.3) };
            let shade = 1.0 - 0.5 * t * t;
            for c in 0..3 {
                pixel.0[c] = (pixel.0[c] as f32 * shade) as u8;
            }
            pixel.0[3] = (pixel.0[3] as f32 * fade.clamp(0.0, 1.0)) as u8;
        }
        ArtSet {
            art: Some(to_render(art)),
            backdrop: Some(to_render(backdrop)),
            hero: Some(to_render(hero)),
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    pub(super) use super::art::ArtJob;
    use super::art::spawn_art;
    use windows_core::Interface;
    use windows_future::{AsyncStatus, IAsyncOperation};
    use std::sync::atomic::AtomicBool;
    use windows::Foundation::TypedEventHandler;
    use windows::Media::Control::{
        CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status, MediaPropertiesChangedEventArgs,
        PlaybackInfoChangedEventArgs, SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
    };
    use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    /// El nivel de la salida se mide a ~30 veces por segundo.
    const TICK: Duration = Duration::from_millis(33);
    /// Cada cuánto se consulta la sesión mientras se asienta una pista nueva.
    const POLL: Duration = Duration::from_millis(250);
    /// Cada cuánto se consulta si nadie apura. Lo normal es que despierte
    /// antes: por un control o por un aviso de Windows (`wake`). Esto queda
    /// por si una app no avisa o un aviso se pierde.
    const IDLE_POLL: Duration = Duration::from_secs(2);
    /// Tras un aviso se espera un instante a que lleguen los que vienen
    /// juntos (un cambio de pista avisa título, estado y posición).
    const COALESCE: Duration = Duration::from_millis(40);
    /// Tras cambiar de pista la carátula se sigue releyendo un rato (una
    /// vez por segundo): el navegador cambia el título primero y la imagen
    /// después.
    const ART_SETTLE: Duration = Duration::from_secs(8);
    /// Lo más que se espera una consulta. Si no vuelve (la sesión de una
    /// pista que ya terminó puede quedarse sin contestar), se la abandona
    /// y la siguiente sale igual, en otro hilo.
    const QUERY_LIMIT: Duration = Duration::from_millis(1200);
    /// Lo más que se espera una operación asíncrona de Windows o de la app.
    const ASYNC_LIMIT: Duration = Duration::from_millis(1000);

    /// En qué llamada va una consulta: si no vuelve, el log dice dónde.
    const STAGES: [&str; 11] = [
        "pedir el administrador",
        "listar sesiones",
        "estado de una sesión",
        "sesión actual",
        "mandar un control",
        "datos de la pista",
        "estado de reproducción",
        "carátula",
        "posición",
        "app de origen",
        "suscribirse a los avisos",
    ];
    const MANAGER: u32 = 0;
    const SESSIONS: u32 = 1;
    const SESSION_STATUS: u32 = 2;
    const CURRENT: u32 = 3;
    const CONTROL: u32 = 4;
    const PROPERTIES: u32 = 5;
    const PLAYBACK: u32 = 6;
    const THUMBNAIL: u32 = 7;
    const TIMELINE: u32 = 8;
    const SOURCE: u32 = 9;
    const WATCH: u32 = 10;

    /// Espera una operación asíncrona de WinRT con límite de tiempo; si no
    /// termina, la cancela.
    fn wait<T: windows_core::RuntimeType + 'static>(op: windows_core::Result<IAsyncOperation<T>>) -> Option<T> {
        let op = op.ok()?;
        let start = Instant::now();
        loop {
            match op.Status().ok()? {
                AsyncStatus::Completed => return op.GetResults().ok(),
                AsyncStatus::Started => {}
                _ => return None,
            }
            if start.elapsed() > ASYNC_LIMIT {
                let _ = op.Cancel();
                return None;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    /// Lo último leído de una pista, para saber cuándo releer la carátula.
    #[derive(Clone, Default)]
    struct ArtSeen {
        key: String,
        changed_at: Option<Instant>,
        /// Huella de los bytes de la carátula enviada al hilo de imágenes.
        art: Option<u64>,
        /// Consultas desde la última vez que se miró la carátula.
        since_art: u32,
    }

    impl ArtSeen {
        /// Si toca releer la carátula de esta pista, y si la pista es nueva.
        fn due(&mut self, key: &str) -> (bool, bool) {
            let new_track = self.key != key;
            if new_track {
                self.key = key.to_string();
                self.changed_at = Some(Instant::now());
            }
            self.since_art += 1;
            let settling = self.changed_at.is_some_and(|at| at.elapsed() < ART_SETTLE) && self.since_art >= 4;
            if new_track || settling {
                self.since_art = 0;
            }
            (new_track || settling, new_track)
        }
    }

    /// Lo que la consulta recuerda entre vueltas.
    #[derive(Clone, Default)]
    struct Seen {
        /// La carátula de la fuente principal.
        art: ArtSeen,
        /// Desde cuándo suena cada fuente: la última que empezó es la principal.
        since: std::collections::HashMap<String, Instant>,
    }

    /// Lo que devuelve una consulta, por partes: la principal primero, así
    /// una fuente secundaria que no contesta no frena la portada.
    enum Part {
        /// `None` si la lectura falló (se queda lo último).
        Primary(Option<Option<Track>>, Seen, Vec<String>),
        Others(Vec<Track>),
    }

    /// Las demás fuentes se esperan menos: si no vuelven, quedan las de antes.
    const OTHERS_LIMIT: Duration = Duration::from_millis(700);

    fn open_meter() -> Option<IAudioMeterInformation> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok()
        }
    }

    /// Mide el nivel de la salida para la onda de la pill. La sesión se
    /// consulta en otro hilo (`poll`), que nunca toca a Windows directo.
    pub fn run(media: Media, rx: mpsc::Receiver<(Option<String>, Control)>) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let art_tx = spawn_art(media.clone());
        let shared = media.clone();
        std::thread::Builder::new()
            .name("medios-sondeo".into())
            .spawn(move || poll(shared, rx, art_tx))
            .expect("hilo de sondeo");
        let mut meter = open_meter();
        let mut tick = 0u32;
        loop {
            tick += 1;
            if tick % 15 == 0 {
                // La salida por omisión puede haber cambiado (audífonos).
                meter = open_meter().or(meter);
            }
            let level = meter
                .as_ref()
                .and_then(|m| unsafe { m.GetPeakValue().ok() })
                .unwrap_or(0.0);
            media.level.store(level.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
            std::thread::sleep(TICK);
        }
    }

    /// El administrador de sesiones, pedido una sola vez. Pedir uno nuevo en
    /// cada consulta (cuatro por segundo) dejaba al servicio de Windows que
    /// los atiende (`NPSMSvc`) consumiendo CPU sin parar.
    static CACHED_MANAGER: Mutex<Option<Manager>> = Mutex::new(None);

    fn manager() -> Option<Manager> {
        if let Some(manager) = CACHED_MANAGER.lock().ok()?.as_ref() {
            return Some(manager.clone());
        }
        // Sin tomar el candado mientras se espera: la consulta puede colgarse.
        let manager = wait(Manager::RequestAsync())?;
        let _ = manager.SessionsChanged(&TypedEventHandler::<Manager, SessionsChangedEventArgs>::new(|_, _| {
            SESSIONS_CHANGED.store(true, Ordering::Relaxed);
            wake();
            Ok(())
        }));
        let _ = manager.CurrentSessionChanged(&TypedEventHandler::<Manager, CurrentSessionChangedEventArgs>::new(
            |_, _| {
                wake();
                Ok(())
            },
        ));
        *CACHED_MANAGER.lock().ok()? = Some(manager.clone());
        Some(manager)
    }

    /// Por dónde los avisos de Windows despiertan a `poll`.
    static WAKE: Mutex<Option<mpsc::Sender<(Option<String>, Control)>>> = Mutex::new(None);
    /// Windows avisó que se abrió o cerró una sesión: hay que suscribirse de nuevo.
    static SESSIONS_CHANGED: AtomicBool = AtomicBool::new(false);

    fn wake() {
        if let Some(tx) = WAKE.lock().ok().as_ref().and_then(|tx| tx.as_ref()) {
            let _ = tx.send((None, Control::Changed));
        }
    }

    /// Las sesiones a cuyos avisos se está suscrito, para soltarlos cuando
    /// cambian.
    struct Watched {
        manager: Manager,
        ids: Vec<String>,
        /// Cada sesión con sus fichas: datos de la pista, estado y posición.
        sessions: Vec<(Session, [Option<i64>; 3])>,
    }

    static WATCHED: Mutex<Option<Watched>> = Mutex::new(None);

    /// Se suscribe a los avisos de cada sesión, solo si cambiaron las sesiones.
    fn watch(manager: &Manager, listed: &[(String, Session, bool)]) {
        // Otra consulta (quizá colgada) lo está haciendo: le toca a la próxima.
        let Ok(mut watched) = WATCHED.try_lock() else {
            return;
        };
        let ids: Vec<String> = listed.iter().map(|(id, ..)| id.clone()).collect();
        let changed = SESSIONS_CHANGED.swap(false, Ordering::Relaxed);
        if !changed && watched.as_ref().is_some_and(|w| &w.manager == manager && w.ids == ids) {
            return;
        }
        if let Some(old) = watched.take() {
            for (session, [props, playback, timeline]) in old.sessions {
                if let Some(token) = props {
                    let _ = session.RemoveMediaPropertiesChanged(token);
                }
                if let Some(token) = playback {
                    let _ = session.RemovePlaybackInfoChanged(token);
                }
                if let Some(token) = timeline {
                    let _ = session.RemoveTimelinePropertiesChanged(token);
                }
            }
        }
        let sessions = listed
            .iter()
            .map(|(_, session, _)| {
                let props = session
                    .MediaPropertiesChanged(&TypedEventHandler::<Session, MediaPropertiesChangedEventArgs>::new(
                        |_, _| {
                            wake();
                            Ok(())
                        },
                    ))
                    .ok();
                let playback = session
                    .PlaybackInfoChanged(&TypedEventHandler::<Session, PlaybackInfoChangedEventArgs>::new(|_, _| {
                        wake();
                        Ok(())
                    }))
                    .ok();
                let timeline = session
                    .TimelinePropertiesChanged(&TypedEventHandler::<Session, TimelinePropertiesChangedEventArgs>::new(
                        |_, _| {
                            wake();
                            Ok(())
                        },
                    ))
                    .ok();
                (session.clone(), [props, playback, timeline])
            })
            .collect();
        *watched = Some(Watched { manager: manager.clone(), ids, sessions });
    }

    /// Descarta el administrador guardado (p. ej. si el servicio se reinició
    /// y quedó desconectado): la próxima consulta pide uno nuevo.
    fn forget_manager() {
        if let Ok(mut cached) = CACHED_MANAGER.lock() {
            *cached = None;
        }
    }

    /// Lanza una consulta cada vez que Windows avisa un cambio, el usuario
    /// toca un control o pasa `IDLE_POLL` sin nada: cada una en un hilo
    /// propio, con las sesiones pedidas de nuevo (una sesión vieja puede no
    /// contestar más). Si una no vuelve a tiempo se abandona: queda colgada
    /// sola y la siguiente ya trae la pista nueva.
    fn poll(media: Media, rx: mpsc::Receiver<(Option<String>, Control)>, art_tx: mpsc::Sender<ArtJob>) {
        if let Ok(mut wake) = WAKE.lock() {
            *wake = Some(media.tx.clone());
        }
        let mut seen = Seen::default();
        // La carátula chica de cada fuente secundaria. Se toca un instante
        // por fuente: una consulta colgada no la deja tomada.
        let minis = Arc::new(Mutex::new(std::collections::HashMap::<String, ArtSeen>::new()));
        let mut pending: Vec<(Option<String>, Control)> = Vec::new();
        loop {
            let controls = std::mem::take(&mut pending);
            let controlled = !controls.is_empty();
            let stage = Arc::new(AtomicU32::new(MANAGER));
            let (done_tx, done_rx) = mpsc::channel();
            let (art, probe, job_minis) = (art_tx.clone(), stage.clone(), minis.clone());
            let mut job_seen = std::mem::take(&mut seen);
            let pin = media.pinned();
            let spawned = std::thread::Builder::new().name("medios-consulta".into()).spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                query(controls, &mut job_seen, pin, &job_minis, &art, &probe, &done_tx);
            });
            if spawned.is_err() {
                std::thread::sleep(POLL);
                continue;
            }
            match done_rx.recv_timeout(QUERY_LIMIT) {
                // Una lectura fallida no es «nada suena»: se queda lo último.
                // Si no, el tab con música parpadea y la letra se recoge.
                Ok(Part::Primary(track, back, order)) => {
                    seen = back;
                    if let Some(track) = track {
                        let none = track.is_none();
                        media.publish(track);
                        if none {
                            media.publish_others(Vec::new(), Vec::new());
                        }
                    }
                    if let Ok(Part::Others(others)) = done_rx.recv_timeout(OTHERS_LIMIT) {
                        media.publish_others(order, others);
                    }
                }
                Ok(Part::Others(_)) => {}
                Err(_) => {
                    // Lo visto se perdió con la consulta: la próxima vuelve a
                    // mirar la carátula (se descarta si es la misma).
                    // Colgada en el administrador mismo: se pide otro.
                    if stage.load(Ordering::Relaxed) <= SESSIONS {
                        forget_manager();
                    }
                    if std::env::var_os("PILL_DEBUG").is_some() {
                        let at = STAGES.get(stage.load(Ordering::Relaxed) as usize).unwrap_or(&"?");
                        eprintln!("[medios] una consulta no volvió (en «{at}»); sigue otra");
                    }
                }
            }
            // Después de un control, otra consulta pronto para ver el efecto.
            // Con una pista nueva, seguido mientras se asienta la carátula.
            let settling = seen.art.changed_at.is_some_and(|at| at.elapsed() < ART_SETTLE);
            let wait_for = if controlled {
                Duration::from_millis(150)
            } else if settling {
                POLL
            } else {
                IDLE_POLL
            };
            if let Ok(first) = rx.recv_timeout(wait_for) {
                if matches!(first.1, Control::Changed) {
                    std::thread::sleep(COALESCE);
                }
                pending.push(first);
                pending.extend(std::iter::from_fn(|| rx.try_recv().ok()));
                // Los avisos solo despiertan: no son controles que aplicar.
                pending.retain(|(_, control)| !matches!(control, Control::Changed));
            }
        }
    }

    /// Una consulta: las sesiones, los controles pendientes y las pistas.
    /// Manda primero la principal (`Part::Primary`) y después las demás.
    fn query(
        controls: Vec<(Option<String>, Control)>,
        seen: &mut Seen,
        pin: Option<(String, Instant)>,
        minis: &Mutex<std::collections::HashMap<String, ArtSeen>>,
        art_tx: &mpsc::Sender<ArtJob>,
        probe: &AtomicU32,
        out: &mpsc::Sender<Part>,
    ) {
        let at = |stage: u32| probe.store(stage, Ordering::Relaxed);
        at(MANAGER);
        let Some(manager) = manager() else {
            let _ = out.send(Part::Primary(None, seen.clone(), Vec::new()));
            return;
        };
        let listed = list(&manager, &at);
        at(WATCH);
        watch(&manager, &listed);
        let order: Vec<String> = listed.iter().map(|(id, ..)| id.clone()).collect();
        let Some(primary) = pick(&manager, &listed, seen, pin, &at) else {
            let _ = out.send(Part::Primary(Some(None), seen.clone(), order));
            return;
        };
        let session_of = |id: &str| listed.iter().find(|(i, ..)| i == id).map(|(_, s, _)| s);
        let controlled = !controls.is_empty();
        for (target, control) in controls {
            let Some(session) = session_of(target.as_deref().unwrap_or(&primary)) else {
                continue;
            };
            at(CONTROL);
            apply(session, control);
        }
        if controlled {
            // Darle un respiro a la app antes de leer.
            std::thread::sleep(Duration::from_millis(120));
        }
        let track = session_of(&primary).and_then(|session| {
            let (track, props) = read(session, primary.clone(), &at)?;
            let Some(mut track) = track else {
                return Some(None);
            };
            if let Some(props) = props {
                let key = track_key(&track);
                let (due, new_track) = seen.art.due(&key);
                if due {
                    at(THUMBNAIL);
                    if let Some(bytes) = thumb_if_changed(&props, &mut seen.art, new_track) {
                        let _ = art_tx.send(ArtJob::Thumb {
                            key,
                            title: track.title.clone(),
                            artist: track.artist.clone(),
                            bytes,
                        });
                    }
                }
            }
            track.id = primary.clone();
            Some(Some(track))
        });
        let _ = out.send(Part::Primary(track, seen.clone(), order.clone()));

        // Las demás, con su carátula chica.
        let mut others = Vec::new();
        for (id, session, _) in listed.iter().filter(|(id, ..)| *id != primary) {
            let Some((Some(track), props)) = read(session, id.clone(), &at) else {
                continue;
            };
            if let Some(props) = props {
                let key = track_key(&track);
                let mut state = minis.lock().ok().and_then(|m| m.get(id).cloned()).unwrap_or_default();
                let (due, new_track) = state.due(&key);
                if due {
                    at(THUMBNAIL);
                    if let Some(bytes) = thumb_if_changed(&props, &mut state, new_track) {
                        let _ = art_tx.send(ArtJob::Mini { id: id.clone(), bytes });
                    }
                }
                if let Ok(mut m) = minis.lock() {
                    m.retain(|k, _| order.contains(k));
                    m.insert(id.clone(), state);
                }
            }
            others.push(track);
        }
        let _ = out.send(Part::Others(others));
    }

    /// Manda un control a una sesión.
    fn apply(session: &Session, control: Control) {
        // La línea de tiempo puede no empezar en cero: las posiciones
        // son relativas a su inicio, igual que las que se leen.
        let timeline = || session.GetTimelineProperties().ok();
        let start = || timeline().and_then(|t| t.StartTime().ok()).map_or(0, |t| t.Duration);
        let op = match control {
            Control::Refresh | Control::Changed => return,
            Control::Toggle => session.TryTogglePlayPauseAsync(),
            Control::Next => session.TrySkipNextAsync(),
            Control::Previous => session.TrySkipPreviousAsync(),
            // Muchas apps (los navegadores) no saben detenerse: se pausan.
            Control::Stop => {
                let can_stop = session
                    .GetPlaybackInfo()
                    .and_then(|info| info.Controls())
                    .and_then(|c| c.IsStopEnabled())
                    .unwrap_or(false);
                if can_stop {
                    session.TryStopAsync()
                } else {
                    session.TryPauseAsync()
                }
            }
            Control::Seek(to) => session.TryChangePlaybackPositionAsync(start() + ticks(to)),
            Control::Jump(by) => {
                let t = timeline();
                let start = t.as_ref().and_then(|t| t.StartTime().ok()).map_or(0, |t| t.Duration);
                let now = t.and_then(|t| t.Position().ok()).map_or(start, |p| p.Duration);
                session.TryChangePlaybackPositionAsync((now + ticks(by.abs()) * by.signum() as i64).max(start))
            }
        };
        let _ = wait(op);
    }

    fn ticks(seconds: f32) -> i64 {
        (seconds.max(0.0) as f64 * 1e7) as i64
    }

    /// Todas las sesiones con su identificador y si suenan. El identificador
    /// es el AppUserModelID; si una app abre varias, `#2`, `#3`…
    fn list(manager: &Manager, at: &dyn Fn(u32)) -> Vec<(String, Session, bool)> {
        at(SESSIONS);
        let Ok(sessions) = manager.GetSessions() else {
            forget_manager();
            return Vec::new();
        };
        let count = sessions.Size().unwrap_or(0);
        let mut out: Vec<(String, Session, bool)> = Vec::new();
        for session in (0..count).filter_map(|i| sessions.GetAt(i).ok()) {
            at(SESSION_STATUS);
            let playing = session
                .GetPlaybackInfo()
                .and_then(|info| info.PlaybackStatus())
                .is_ok_and(|status| status == Status::Playing);
            let aumid = session.SourceAppUserModelId().map(|a| a.to_string()).unwrap_or_default();
            let repeats = out.iter().filter(|(id, ..)| id.split('#').next() == Some(aumid.as_str())).count();
            let id = if repeats == 0 { aumid } else { format!("{aumid}#{}", repeats + 1) };
            out.push((id, session, playing));
        }
        if std::env::var_os("PILL_DEBUG").is_some() {
            static LAST: Mutex<String> = Mutex::new(String::new());
            let names: Vec<String> =
                out.iter().map(|(id, _, on)| format!("{id}{}", if *on { " (suena)" } else { "" })).collect();
            // Solo cuando cambia: si no, llena el log.
            let names = format!("{names:?}");
            if let Ok(mut last) = LAST.lock() {
                if *last != names {
                    eprintln!("[medios] sesiones: {names}");
                    *last = names;
                }
            }
        }
        out
    }

    /// La fuente principal (la de la portada). Windows llama «actual» a la
    /// última que tomó el control, que puede ser una pestaña en pausa
    /// mientras la música suena en otra app; por eso manda la última que
    /// empezó a sonar, salvo que el usuario haya elegido otra después.
    fn pick(
        manager: &Manager,
        listed: &[(String, Session, bool)],
        seen: &mut Seen,
        pin: Option<(String, Instant)>,
        at: &dyn Fn(u32),
    ) -> Option<String> {
        let now = Instant::now();
        seen.since.retain(|id, _| listed.iter().any(|(i, _, on)| i == id && *on));
        for (id, _, on) in listed {
            if *on {
                seen.since.entry(id.clone()).or_insert(now);
            }
        }
        let states: Vec<(String, Option<Instant>)> =
            listed.iter().map(|(id, ..)| (id.clone(), seen.since.get(id).copied())).collect();
        let pin = pin.filter(|(id, _)| listed.iter().any(|(i, ..)| i == id));
        if let Some(id) = choose(&states, pin) {
            return Some(id);
        }
        at(CURRENT);
        let current = manager.GetCurrentSession().ok()?.SourceAppUserModelId().ok()?.to_string();
        listed
            .iter()
            .find(|(id, ..)| id.split('#').next() == Some(current.as_str()))
            .or(listed.first())
            .map(|(id, ..)| id.clone())
    }

    /// Lee una sesión: la pista (`None` si no informa título) y sus
    /// propiedades, para la carátula. `None` si la lectura falló.
    fn read(
        session: &Session,
        id: String,
        at: &dyn Fn(u32),
    ) -> Option<(Option<Track>, Option<windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties>)>
    {
        at(PROPERTIES);
        let props = wait(session.TryGetMediaPropertiesAsync())?;
        let title = props.Title().map(|t| t.to_string()).unwrap_or_default();
        let artist = props.Artist().map(|a| a.to_string()).unwrap_or_default();
        let album = props.AlbumTitle().map(|a| a.to_string()).unwrap_or_default();
        if title.is_empty() {
            return Some((None, None));
        }
        at(PLAYBACK);
        let playing = session
            .GetPlaybackInfo()
            .and_then(|info| info.PlaybackStatus())
            .is_ok_and(|status| status == Status::Playing);
        // La app informa la posición de cuando la midió (`LastUpdatedTime`),
        // que puede ser hace varios segundos: se adelanta hasta ahora. Todo
        // relativo al inicio de la línea de tiempo, que no siempre es cero.
        at(TIMELINE);
        let position = session.GetTimelineProperties().ok().and_then(|t| {
            let start = t.StartTime().map_or(0, |s| s.Duration);
            let mut pos = (t.Position().ok()?.Duration - start) as f32 / 1e7;
            let end = (t.EndTime().ok()?.Duration - start) as f32 / 1e7;
            if playing {
                if let Ok(updated) = t.LastUpdatedTime() {
                    let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
                    let now = (now.dwHighDateTime as i64) << 32 | now.dwLowDateTime as i64;
                    let ago = (now - updated.UniversalTime) as f32 / 1e7;
                    if (0.0..3600.0).contains(&ago) {
                        pos += ago;
                    }
                }
            }
            // `then`, no `then_some`: algunas apps dan un fin negativo y el
            // `clamp` entra en pánico si se evalúa antes de revisarlo.
            (end > 1.0).then(|| (pos.clamp(0.0, end), end))
        });
        at(SOURCE);
        let source = session.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default();
        let track = Track {
            id,
            title,
            artist,
            album,
            source,
            playing,
            position,
            read_at: Some(Instant::now()),
            ..Default::default()
        };
        Some((Some(track), Some(props)))
    }

    /// Los bytes de la carátula si cambiaron desde la última vez
    /// (`Some(None)`: la pista nueva no trae). La carátula se relee al cambiar
    /// de pista y, una vez por segundo, durante unos segundos después: muchas
    /// apps (el navegador) mandan el título nuevo antes que la imagen.
    fn thumb_if_changed(
        props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
        seen: &mut ArtSeen,
        new_track: bool,
    ) -> Option<Option<Vec<u8>>> {
        let bytes = props.Thumbnail().ok().and_then(|thumb| read_all(&thumb));
        let hash = bytes.as_ref().map(|b| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            b.hash(&mut h);
            h.finish()
        });
        // Sin imagen en una pista nueva se borra la anterior; una lectura
        // fallida a medio camino no borra la que ya hay.
        (hash != seen.art && (hash.is_some() || new_track)).then(|| {
            seen.art = hash;
            bytes
        })
    }

    /// La carpeta anotada para `aumid` en `TaskBarIDs` (usuario o equipo).
    pub fn taskbar_dir(aumid: &str) -> Option<String> {
        use windows::core::{HSTRING, PWSTR};
        use windows::Win32::System::Registry::{
            RegCloseKey, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
        };
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            unsafe {
                let mut key = HKEY::default();
                let path = HSTRING::from("Software\\Mozilla\\Firefox\\TaskBarIDs");
                if RegOpenKeyExW(root, &path, Some(0), KEY_READ, &mut key).is_err() {
                    continue;
                }
                let mut found = None;
                for index in 0.. {
                    let mut name = [0u16; 1024];
                    let mut name_len = name.len() as u32;
                    let mut data = [0u8; 256];
                    let mut data_len = data.len() as u32;
                    let status = RegEnumValueW(
                        key,
                        index,
                        Some(PWSTR(name.as_mut_ptr())),
                        &mut name_len,
                        None,
                        None,
                        Some(data.as_mut_ptr()),
                        Some(&mut data_len),
                    );
                    if status.is_err() {
                        break;
                    }
                    let wide: Vec<u16> = data[..data_len as usize]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .take_while(|&c| c != 0)
                        .collect();
                    if String::from_utf16_lossy(&wide).eq_ignore_ascii_case(aumid) {
                        found = Some(String::from_utf16_lossy(&name[..name_len as usize]));
                        break;
                    }
                }
                let _ = RegCloseKey(key);
                if found.is_some() {
                    return found;
                }
            }
        }
        None
    }

    fn read_all(reference: &IRandomAccessStreamReference) -> Option<Vec<u8>> {
        let stream = wait(reference.OpenReadAsync())?;
        let size = stream.Size().ok()? as u32;
        if size == 0 {
            return None;
        }
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
        wait(reader.LoadAsync(size).and_then(|op| op.cast::<IAsyncOperation<u32>>()))?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        Some(bytes)
    }
}

/// Carátulas grandes de la API pública de búsqueda de iTunes, para las apps
/// que le dan a Windows una miniatura diminuta (Zen y Firefox: 60×60).
///
/// Manda a Apple el título y el artista de lo que suena. Se apaga con
/// `PILL_MEDIA_ONLINE=0`. Sin dependencias nuevas: usa el `curl.exe` que
/// trae Windows. Solo acepta un resultado cuyo título y artista coincidan;
/// si no, se queda con la miniatura.
mod itunes {
    use std::process::Command;
    use std::sync::mpsc;

    use super::art::ArtJob;

    /// Lado de la carátula que se pide (iTunes la escala en su servidor).
    const SIZE: &str = "1000x1000bb";

    pub fn enabled() -> bool {
        std::env::var("PILL_MEDIA_ONLINE").map_or(true, |v| v != "0")
    }

    pub fn spawn_lookup(key: String, title: String, artist: String, tx: mpsc::Sender<ArtJob>) {
        let _ = std::thread::Builder::new().name("itunes".into()).spawn(move || {
            let found = lookup(&title, &artist);
            if std::env::var_os("PILL_DEBUG").is_some() {
                let result = if found.is_some() { "sí" } else { "no" };
                eprintln!("[medios] iTunes «{title}» / «{artist}»: {result}");
            }
            if let Some(bytes) = found {
                let _ = tx.send(ArtJob::HiRes { key, bytes });
            }
        });
    }

    /// Primero iTunes; si no la tiene (pasa con lanzamientos chicos), Deezer,
    /// que también da la carátula de 1000 px sin clave.
    fn lookup(title: &str, artist: &str) -> Option<Vec<u8>> {
        let exact = normalize(title);
        let found = candidates(title, artist);
        let services: [(&str, &str, [&str; 2], fn(&str) -> String); 2] = [
            (
                "https://itunes.apple.com/search?media=music&entity=song&limit=10&term=",
                "results",
                ["trackName", "artistName"],
                |r| r.replace("100x100bb", SIZE),
            ),
            ("https://api.deezer.com/search?limit=10&q=", "data", ["title", "artist"], str::to_string),
        ];
        for (base, list, [name_at, by_at], big) in services {
            for (title, artists) in &found {
                let first = artists.first().map(String::as_str).unwrap_or("");
                let url = format!("{base}{}", encode(format!("{first} {title}").trim()));
                let Some(json) = fetch(&url).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                else {
                    continue;
                };
                let results = json.get(list).and_then(|r| r.as_array()).cloned().unwrap_or_default();
                let text = |r: &serde_json::Value, at: &str| {
                    let v = r.get(at);
                    // En Deezer el artista es un objeto con `name`.
                    v.and_then(|v| v.as_str().or_else(|| v.get("name").and_then(|n| n.as_str())))
                        .unwrap_or("")
                        .to_string()
                };
                let fits: Vec<_> =
                    results.iter().filter(|r| matches(title, artists, &text(r, name_at), &text(r, by_at))).collect();
                // Entre las versiones («SLOWED», «NIGHTCORE»…), la del título exacto.
                let hit = fits.iter().find(|r| normalize(&text(r, name_at)) == exact).or(fits.first());
                let art = hit.and_then(|r| {
                    r.get("artworkUrl100")
                        .or_else(|| r.get("album").and_then(|a| a.get("cover_xl")))
                        .and_then(|v| v.as_str())
                });
                if let Some(art) = art {
                    return fetch(&big(art));
                }
            }
        }
        None
    }

    pub(super) fn fetch(url: &str) -> Option<Vec<u8>> {
        let mut cmd = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
        cmd.args(["-sSfL", "--max-time", "8", "-A", "Atic-pill-gpui", url]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let out = cmd.output().ok()?;
        (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
    }

    /// Como [`fetch`], pero con el código HTTP (para los servicios que dicen
    /// «no lo tengo» con un 404) y un plazo propio, en segundos. `None` si no
    /// hubo respuesta.
    pub(super) fn fetch_status(url: &str, max_time: u32) -> Option<(u16, Vec<u8>)> {
        let mut cmd = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
        let max_time = max_time.to_string();
        cmd.args(["-sSL", "--max-time", &max_time, "-A", "Atic-pill-gpui", "-w", "%{http_code}", url]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut out = cmd.output().ok()?.stdout;
        // `-w` deja el código (tres cifras) al final del cuerpo.
        let code_at = out.len().checked_sub(3)?;
        let code: u16 = std::str::from_utf8(&out[code_at..]).ok()?.parse().ok()?;
        out.truncate(code_at);
        (code != 0).then_some((code, out))
    }

    pub(super) fn encode(text: &str) -> String {
        text.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                b' ' => "+".into(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    /// Minúsculas, sin tildes ni signos, palabras separadas por un espacio.
    pub(super) fn normalize(text: &str) -> String {
        let plain: String = text
            .to_lowercase()
            .chars()
            .map(|c| match c {
                'á' | 'à' | 'ä' | 'â' => 'a',
                'é' | 'è' | 'ë' | 'ê' => 'e',
                'í' | 'ì' | 'ï' | 'î' => 'i',
                'ó' | 'ò' | 'ö' | 'ô' => 'o',
                'ú' | 'ù' | 'ü' | 'û' => 'u',
                'ñ' => 'n',
                c if c.is_alphanumeric() => c,
                _ => ' ',
            })
            .collect();
        plain.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// El título sin lo que agregan los videos: «(Official Video)»,
    /// «[Lyrics]», «(ULTRASLOWED)», « | …», «ft. …».
    pub(super) fn clean_title(title: &str) -> String {
        let mut out = String::new();
        let mut depth = 0i32;
        for c in title.split(" | ").next().unwrap_or(title).chars() {
            match c {
                '(' | '[' | '【' => depth += 1,
                ')' | ']' | '】' => depth = (depth - 1).max(0),
                _ if depth == 0 => out.push(c),
                _ => {}
            }
        }
        let lower = out.to_lowercase();
        let cut = [" ft.", " feat.", " feat ", " ft "]
            .iter()
            .filter_map(|k| lower.find(k))
            .min()
            .unwrap_or(out.len());
        normalize(&out[..cut])
    }

    /// Los artistas por separado: «A, B & C» → [a, b, c]. Sin «- Topic» ni «VEVO».
    pub(super) fn split_artists(artist: &str) -> Vec<String> {
        let artist = artist.replace(" - Topic", "").replace("VEVO", "");
        let mut parts = vec![artist];
        for sep in [",", "&", " feat. ", " feat ", " ft. ", " x ", " X ", " and "] {
            parts = parts.iter().flat_map(|p| p.split(sep).map(str::to_string).collect::<Vec<_>>()).collect();
        }
        parts.iter().map(|p| normalize(p)).filter(|p| !p.is_empty()).collect()
    }

    /// Qué buscar: si el título es «Artista - Canción» (lo típico en
    /// YouTube, donde el «artista» es el canal), primero partido así; después
    /// tal cual.
    pub(super) fn candidates(title: &str, artist: &str) -> Vec<(String, Vec<String>)> {
        let mut out = Vec::new();
        if let Some((left, right)) = title.split_once(" - ") {
            let t = clean_title(right);
            let a = split_artists(left);
            if !t.is_empty() && !a.is_empty() {
                out.push((t, a));
            }
        }
        let t = clean_title(title);
        let a = split_artists(artist);
        if !t.is_empty() && !a.is_empty() {
            out.push((t, a));
        }
        out
    }

    /// El resultado sirve si el nombre coincide con el título y comparte un
    /// artista con lo que suena.
    pub(super) fn matches(title: &str, artists: &[String], name: &str, by: &str) -> bool {
        let name = clean_title(name);
        let by = normalize(by);
        let same_title =
            !name.is_empty() && (name == title || name.starts_with(title) || title.starts_with(name.as_str()));
        let same_artist = artists
            .iter()
            .any(|a| a.len() >= 2 && (by.contains(a.as_str()) || a.contains(by.as_str())));
        same_title && same_artist
    }
}

/// macOS: «lo que suena» de MediaRemote (lo mismo que el Centro de
/// control: Spotify, Música, el navegador…) y los controles como teclas
/// multimedia, que el sistema entrega a quien suena.
///
/// Desde macOS 15.4 MediaRemote no le contesta a apps de terceros, pero sí a
/// los binarios de Apple: se le pregunta desde un `osascript` (JXA) que queda
/// corriendo y escribe una línea JSON cada vez que algo cambia. La carátula
/// solo viaja cuando cambia la pista. Los controles van por otro `osascript`
/// que también queda abierto (`REMOTE`): arrancar uno por botón tardaba
/// entre 150 y 600 ms, y después de cada orden lee seguido hasta ver el
/// cambio, sin esperar la vuelta del lector.
#[cfg(target_os = "macos")]
mod imp {
    use super::art::{spawn_art, ArtJob};
    use super::*;
    use std::io::BufRead;
    use std::process::{Command, Stdio};

    /// `snapshot(lastKeys)`: lo que tiene cada app, como `{active, items}`.
    /// `MRNowPlayingRequest` solo da la app que macOS considera actual, que
    /// puede ser un video en pausa en el navegador mientras la música suena
    /// en otra app; por eso se abre un `MRNowPlayingController` por app (sí
    /// contesta a `osascript`). `active` es la actual de macOS, para desempatar.
    /// La carátula de cada una viaja solo hasta que se manda (`lastKeys`, por
    /// id). La usan el lector y los controles.
    const READ: &str = r#"
ObjC.import('Foundation');
ObjC.import('AppKit');
$.NSBundle.bundleWithPath('/System/Library/PrivateFrameworks/MediaRemote.framework/').load;
const MR = (name) => $.NSClassFromString(name);
const players = {};
const names = {};
function unwrap(v) { return v && !v.isNil() ? ObjC.unwrap(v) : ''; }
function controller(pid, bundle) {
  const client = MR('MRClient').alloc.initWithProcessIdentifierBundleIdentifier(pid, bundle);
  const path = MR('MRPlayerPath').alloc.initWithOriginClientPlayer(MR('MROrigin').localOrigin, client, $());
  const cfg = MR('MRNowPlayingControllerConfiguration').alloc.initWithDestination(MR('MRDestination').alloc.initWithPlayerPath(path));
  cfg.requestPlaybackState = true;
  cfg.requestPlaybackQueue = true;
  const req = cfg.playbackQueueRequest;
  if (req && !req.isNil()) {
    req.artworkWidth = 600; req.artworkHeight = 600; req.hasArtworkWidth = true; req.hasArtworkHeight = true;
    cfg.playbackQueueRequest = req;
  }
  const ctrl = MR('MRNowPlayingController').alloc.initWithConfiguration(cfg);
  ctrl.beginLoadingUpdates;
  return { bundle: bundle, ctrl: ctrl, made: Date.now() };
}
// El de esa app. Una app que no tenía medios al abrirlo queda con error
// para siempre: se rehace cada 5 s por si empezó a sonar.
function player(pid, bundle) {
  const p = players[pid];
  if (p && p.bundle === bundle) {
    const resp = p.ctrl.response;
    const err = p.ctrl.lastError;
    if (!(err && !err.isNil() && (!resp || resp.isNil())) || Date.now() - p.made < 5000) return p;
    p.ctrl.endLoadingUpdates;
  }
  return (players[pid] = controller(pid, bundle));
}
function appName(bundle) {
  if (bundle in names) return names[bundle];
  let name = '';
  const url = $.NSWorkspace.sharedWorkspace.URLForApplicationWithBundleIdentifier(bundle);
  if (url && !url.isNil()) name = unwrap($.NSFileManager.defaultManager.displayNameAtPath(url.path)).replace(/\.app$/, '');
  return (names[bundle] = name);
}
// La app actual de macOS (puede ser un proceso de fondo, como las pestañas de Safari).
function active() {
  const path = MR('MRNowPlayingRequest').localNowPlayingPlayerPath;
  if (!path || path.isNil() || path.client.isNil()) return null;
  return { pid: Number(path.client.processIdentifier), bundle: unwrap(path.client.bundleIdentifier) };
}
function sync() {
  const alive = {};
  const apps = $.NSWorkspace.sharedWorkspace.runningApplications;
  for (let i = 0; i < Number(apps.count); i++) {
    const a = apps.objectAtIndex(i);
    if (Number(a.activationPolicy) !== 0) continue;
    const bundle = unwrap(a.bundleIdentifier);
    if (bundle) alive[Number(a.processIdentifier)] = bundle;
  }
  const now = active();
  if (now && now.pid > 0 && now.bundle) alive[now.pid] = now.bundle;
  for (const pid in players) {
    if (alive[pid] !== players[pid].bundle) { players[pid].ctrl.endLoadingUpdates; delete players[pid]; }
  }
  for (const pid in alive) player(Number(pid), alive[pid]);
  return now;
}
function itemOf(pid, p, lastKeys, ids) {
  const resp = p.ctrl.response;
  if (!resp || resp.isNil()) return null;
  const queue = resp.playbackQueue;
  if (!queue || queue.isNil()) return null;
  const items = queue.contentItems;
  if (!items || items.isNil() || Number(items.count) === 0) return null;
  const info = items.objectAtIndex(0).nowPlayingInfo;
  if (!info || info.isNil()) return null;
  const get = (k) => { const v = info.objectForKey('kMRMediaRemoteNowPlayingInfo' + k); return v && !v.isNil() ? v : null; };
  const txt = (k) => { const v = get(k); return v ? ObjC.unwrap(v) : ''; };
  const num = (k) => { const v = get(k); return v ? Number(ObjC.unwrap(v)) : null; };
  const title = txt('Title');
  if (!title) return null;
  const bundle = p.bundle;
  const id = ids[bundle] ? bundle + '#' + pid : bundle;
  ids[bundle] = true;
  const key = title + '|' + txt('Artist');
  let art = '';
  if (lastKeys[id] !== key) {
    const data = get('ArtworkData');
    if (data) { art = ObjC.unwrap(data.base64EncodedStringWithOptions(0)); lastKeys[id] = key; }
  }
  const stamp = get('Timestamp');
  return {
    id: id, pid: pid, playing: Number(resp.playbackState) === 1, title: title, artist: txt('Artist'), album: txt('Album'),
    app: appName(bundle), bundle: bundle, duration: num('Duration'), elapsed: num('ElapsedTime'),
    stamp: stamp ? stamp.timeIntervalSince1970 : null, key: key, art: art,
  };
}
function snapshot(lastKeys) {
  const now = sync();
  const items = [];
  const ids = {};
  for (const pid in players) {
    let item = null;
    try { item = itemOf(Number(pid), players[pid], lastKeys, ids); } catch (e) {}
    if (item) items.push(item);
  }
  const current = now ? items.find((i) => i.pid === now.pid) : null;
  return { active: current ? current.id : '', items: items };
}
"#;

    /// El lector: una línea cada vez que algo cambia.
    const WATCH: &str = r#"
function run() {
  const out = $.NSFileHandle.fileHandleWithStandardOutput;
  const lastKeys = {};
  let last = '';
  let quiet = 0;
  while (true) {
    let now;
    try { now = snapshot(lastKeys); } catch (e) { now = { active: '', items: [] }; }
    const line = JSON.stringify(now);
    // Sin cambios no se escribe, salvo un latido cada tanto: la pill sabe
    // que el lector sigue vivo y, si los controles dejaron otra cosa (ver
    // `REMOTE`), vuelve a lo que de verdad suena.
    const plain = JSON.stringify(now.items.map((i) => Object.assign({}, i, { art: '' })));
    const art = now.items.some((i) => i.art);
    if (plain !== last || art || ++quiet >= 4) {
      last = plain;
      quiet = 0;
      out.writeData($(line + '\n').dataUsingEncoding($.NSUTF8StringEncoding));
    }
    delay(now.items.some((i) => i.playing) ? 0.5 : 1.0);
  }
}
"#;

    /// Una línea del lector: lo que tiene cada app.
    #[derive(serde::Deserialize, Default, Clone)]
    #[serde(default)]
    struct Snapshot {
        /// La app actual de macOS (su `id`), si tiene pista.
        active: String,
        items: Vec<Raw>,
    }

    #[derive(serde::Deserialize, Default, Clone)]
    #[serde(default)]
    struct Raw {
        /// El bundle de la app, con `#pid` si hay dos de la misma.
        id: String,
        pid: i32,
        playing: bool,
        title: String,
        artist: String,
        album: String,
        app: String,
        bundle: String,
        duration: Option<f64>,
        elapsed: Option<f64>,
        stamp: Option<f64>,
        key: String,
        art: String,
    }

    /// La línea del lector como pista, con la posición llevada a «ahora».
    fn track_of(raw: &Raw) -> Option<Track> {
        if raw.title.is_empty() {
            return None;
        }
        let duration = raw.duration.filter(|d| *d > 0.0);
        let position = match (raw.elapsed, duration) {
            (Some(elapsed), Some(duration)) => {
                let since = raw
                    .stamp
                    .filter(|_| raw.playing)
                    .and_then(|stamp| {
                        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
                        Some((now - stamp).max(0.0))
                    })
                    .unwrap_or(0.0);
                Some(((elapsed + since).clamp(0.0, duration) as f32, duration as f32))
            }
            _ => None,
        };
        let id = [&raw.id, &raw.bundle].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_else(|| "mac".into());
        Some(Track {
            id: id.clone(),
            title: raw.title.clone(),
            artist: raw.artist.clone(),
            album: raw.album.clone(),
            source: if raw.app.is_empty() { id } else { raw.bundle.clone() },
            playing: raw.playing,
            position,
            read_at: Some(Instant::now()),
            ..Default::default()
        })
    }

    pub fn run(media: Media, rx: mpsc::Receiver<(Option<String>, Control)>) {
        let sink = Sink { media: media.clone(), art_tx: spawn_art(media.clone()), seen: Arc::default() };
        {
            let sink = sink.clone();
            let _ = std::thread::Builder::new().name("medios-lector".into()).spawn(move || reader(sink));
        }
        let mut remote = Controls { sink, child: None, pending: Arc::default() };
        // La onda de la pill: el nivel real de lo que suena con un tap de
        // Core Audio (`audio_tap::Meter`), si está el permiso «Grabación de
        // audio del sistema». Sin él (o si el tap no entrega audio), un
        // vaivén suave mientras suena.
        {
            let media = media.clone();
            let _ = std::thread::Builder::new().name("medios-onda".into()).spawn(move || {
                use crate::platform::audio_tap::Meter;
                use crate::platform::permissions::{self, Permission, State};
                let started = Instant::now();
                let mut meter: Option<Meter> = None;
                let mut last_cycles = 0u64;
                // Desde cuándo no corren ciclos de IO mientras suena.
                let mut quiet_since: Option<Instant> = None;
                let mut paused_at: Option<Instant> = None;
                let mut retry_at = Instant::now();
                let mut tick = 0u32;
                loop {
                    tick = tick.wrapping_add(1);
                    let playing = media.track.lock().ok().and_then(|t| t.as_ref().map(|t| t.playing)).unwrap_or(false);
                    // Solo mientras suena: el tap gasta batería.
                    if playing {
                        paused_at = None;
                        if meter.is_none()
                            && Instant::now() >= retry_at
                            && permissions::state(Permission::SystemAudio) == State::Granted
                        {
                            match crate::platform::pooled(Meter::start) {
                                Ok(started_meter) => {
                                    meter = Some(started_meter);
                                    last_cycles = 0;
                                    quiet_since = Some(Instant::now());
                                }
                                Err(error) => {
                                    tracing::warn!(?error, "medios: sin tap de audio");
                                    retry_at = Instant::now() + Duration::from_secs(60);
                                }
                            }
                        } else if meter.is_none() {
                            // Sin permiso: se vuelve a mirar cada tanto.
                            retry_at = retry_at.max(Instant::now() + Duration::from_secs(5));
                        }
                    } else if meter.is_some() {
                        let at = *paused_at.get_or_insert_with(Instant::now);
                        if at.elapsed() > Duration::from_secs(5) {
                            meter = None;
                        }
                    }
                    // Cambió la salida por omisión: se rehace el agregado.
                    if tick % 15 == 0 && meter.as_ref().is_some_and(|m| m.stale()) {
                        meter = None;
                        retry_at = Instant::now();
                    }
                    // Sin ciclos de IO mientras suena: sin permiso o el
                    // dispositivo se cayó. Vaivén y se reintenta al minuto.
                    if let Some(m) = &meter {
                        let cycles = m.cycles();
                        if cycles != last_cycles {
                            last_cycles = cycles;
                            quiet_since = None;
                        } else if playing && quiet_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(1500) {
                            meter = None;
                            retry_at = Instant::now() + Duration::from_secs(60);
                        }
                    }
                    let t = started.elapsed().as_secs_f32();
                    let level = match &meter {
                        Some(m) if quiet_since.is_none() => m.take_peak(),
                        _ if playing => 0.35 + 0.2 * (t * 5.3).sin().abs() + 0.1 * (t * 13.1).sin().abs(),
                        _ => 0.0,
                    };
                    media.level.store(level.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                    // Sin nada sonando no hay onda que mover: despierta 4 veces por
                    // segundo en vez de 30.
                    let idle = !playing && meter.is_none();
                    std::thread::sleep(Duration::from_millis(if idle { 250 } else { 33 }));
                }
            });
        }
        while let Ok((id, control)) = rx.recv() {
            if matches!(control, Control::Refresh) {
                remote.sink.choose();
                continue;
            }
            // Sin fuente conocida va a la actual de macOS.
            let target = remote.sink.target(id.as_deref()).unwrap_or_default();
            let track = match id {
                Some(id) => media.others.lock().ok().and_then(|o| o.1.iter().find(|t| t.id == id).cloned()),
                None => media.track.lock().ok().and_then(|t| t.clone()),
            };
            let playing = track.as_ref().is_some_and(|t| t.playing);
            // `control_on` ya movió la posición de la principal a donde va: un
            // salto (±10 s) es ir a esa posición.
            let position = track.and_then(|t| t.position).map(|(at, _)| at);
            match control {
                Control::Toggle => remote.send(Remote::Toggle, &target),
                Control::Stop if playing => remote.send(Remote::Toggle, &target),
                Control::Next => remote.send(Remote::Next, &target),
                Control::Previous => remote.send(Remote::Previous, &target),
                Control::Seek(to) => remote.send(Remote::Seek(to), &target),
                Control::Jump(by) => remote.send(Remote::Seek(position.unwrap_or(by.max(0.0))), &target),
                _ => {}
            }
        }
    }

    /// La app a la que va un control: su proceso y su bundle.
    #[derive(Clone, Default)]
    struct Target {
        pid: i32,
        bundle: String,
    }

    /// Lo que el `Sink` recuerda entre lecturas.
    #[derive(Default)]
    struct Seen {
        /// La última lectura, para volver a elegir al cambiar de fuente.
        last: Snapshot,
        /// Desde cuándo suena cada fuente.
        since: std::collections::HashMap<String, Instant>,
        /// La carátula de cada fuente y de qué pista es.
        art: std::collections::HashMap<String, (String, Option<Vec<u8>>)>,
        /// La carátula que ya se mandó: la de la portada y las chicas.
        sent: Option<(String, String)>,
        sent_minis: std::collections::HashMap<String, String>,
        /// La principal y a dónde van los controles de cada fuente.
        primary: Option<String>,
        targets: std::collections::HashMap<String, Target>,
    }

    /// La fuente principal: la última que empezó a sonar (o la elegida
    /// después, `pin`); si nada suena, la actual de macOS.
    fn pick(snapshot: &Snapshot, since: &mut std::collections::HashMap<String, Instant>, pin: Option<(String, Instant)>) -> Option<String> {
        let now = Instant::now();
        since.retain(|id, _| snapshot.items.iter().any(|r| &r.id == id && r.playing));
        for raw in snapshot.items.iter().filter(|r| r.playing) {
            since.entry(raw.id.clone()).or_insert(now);
        }
        // Con dos que empezaron juntas (al abrir), gana la actual de macOS.
        let mut states: Vec<(String, Option<Instant>)> =
            snapshot.items.iter().map(|r| (r.id.clone(), since.get(&r.id).copied())).collect();
        states.sort_by_key(|(id, _)| *id != snapshot.active);
        let pin = pin.filter(|(id, _)| snapshot.items.iter().any(|r| &r.id == id));
        choose(&states, pin)
            .or_else(|| (!snapshot.active.is_empty()).then(|| snapshot.active.clone()))
            .or_else(|| snapshot.items.first().map(|r| r.id.clone()))
    }

    /// Lo que comparten el lector y los controles al recibir una lectura.
    #[derive(Clone)]
    struct Sink {
        media: Media,
        art_tx: mpsc::Sender<ArtJob>,
        seen: Arc<Mutex<Seen>>,
    }

    impl Sink {
        fn take(&self, snapshot: Snapshot) {
            use base64::Engine;
            if let Ok(mut seen) = self.seen.lock() {
                for raw in snapshot.items.iter().filter(|r| !r.art.is_empty()) {
                    let bytes = base64::engine::general_purpose::STANDARD.decode(&raw.art).ok();
                    seen.art.insert(raw.id.clone(), (raw.key.clone(), bytes));
                }
                seen.last = snapshot;
            }
            self.choose();
        }

        /// Elige la principal de la última lectura y la publica con las demás.
        fn choose(&self) {
            let Ok(mut seen) = self.seen.lock() else {
                return;
            };
            let seen = &mut *seen;
            let primary = pick(&seen.last, &mut seen.since, self.media.pinned());
            seen.targets = seen.last.items.iter().map(|r| (r.id.clone(), Target { pid: r.pid, bundle: r.bundle.clone() })).collect();
            seen.primary = primary.clone();
            // Solo la carátula de esa pista: la de la anterior no le corresponde.
            let art_of = |seen: &Seen, raw: &Raw| {
                seen.art.get(&raw.id).filter(|(key, _)| *key == raw.key).and_then(|(_, bytes)| bytes.clone())
            };
            let mut main = None;
            let mut others = Vec::new();
            for raw in &seen.last.items {
                let Some(track) = track_of(raw) else {
                    continue;
                };
                let art = art_of(seen, raw);
                // Se manda al cambiar de pista o al llegar su carátula.
                let stamp = format!("{}\u{1}{}", raw.key, art.is_some());
                if primary.as_ref() == Some(&raw.id) {
                    let sent = (raw.id.clone(), stamp);
                    if seen.sent.as_ref() != Some(&sent) {
                        seen.sent = Some(sent);
                        let _ = self.art_tx.send(ArtJob::Thumb {
                            key: track_key(&track),
                            title: track.title.clone(),
                            artist: track.artist.clone(),
                            bytes: art,
                        });
                    }
                    main = Some(track);
                } else {
                    if seen.sent_minis.get(&raw.id) != Some(&stamp) {
                        seen.sent_minis.insert(raw.id.clone(), stamp);
                        let _ = self.art_tx.send(ArtJob::Mini { id: raw.id.clone(), bytes: art });
                    }
                    others.push(track);
                }
            }
            seen.sent_minis.retain(|id, _| others.iter().any(|t| &t.id == id));
            let order = seen.last.items.iter().map(|r| r.id.clone()).collect();
            self.media.publish_others(order, others);
            self.media.publish(main);
        }

        /// A dónde va un control para esa fuente (`None`: la principal).
        fn target(&self, id: Option<&str>) -> Option<Target> {
            let seen = self.seen.lock().ok()?;
            let id = id.map(str::to_string).or_else(|| seen.primary.clone())?;
            seen.targets.get(&id).cloned()
        }
    }

    fn reader(sink: Sink) {
        let script = format!("{READ}{WATCH}");
        loop {
            let child = Command::new("osascript")
                .args(["-l", "JavaScript", "-e", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            let mut child = match child {
                Ok(child) => child,
                Err(error) => {
                    tracing::warn!(%error, "medios: no arrancó osascript");
                    std::thread::sleep(Duration::from_secs(10));
                    continue;
                }
            };
            let Some(stdout) = child.stdout.take() else {
                continue;
            };
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else {
                    break;
                };
                if let Ok(snapshot) = serde_json::from_str::<Snapshot>(&line) {
                    sink.take(snapshot);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            // El lector se cayó (o no hay MediaRemote): se reintenta.
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    // `NX_KEYTYPE_*`.
    const KEY_PLAY: i64 = 16;
    const KEY_NEXT: i64 = 17;
    const KEY_PREVIOUS: i64 = 18;

    /// Una tecla multimedia, igual que las del teclado: el sistema la entrega
    /// a quien suena, sea app o pestaña del navegador. Pide Accesibilidad.
    fn media_key(key: i64) {
        use objc2::runtime::AnyObject;
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventPost(tap: u32, event: *mut std::ffi::c_void);
        }
        objc2::rc::autoreleasepool(|_| unsafe {
            for (flags, state) in [(0xa00usize, 0xa_i64), (0xb00, 0xb)] {
                let event: *mut AnyObject = objc2::msg_send![
                    objc2::class!(NSEvent),
                    otherEventWithType: 14usize,
                    location: objc2_foundation::NSPoint::new(0.0, 0.0),
                    modifierFlags: flags,
                    timestamp: 0.0f64,
                    windowNumber: 0isize,
                    context: std::ptr::null_mut::<AnyObject>(),
                    subtype: 8i16,
                    data1: ((key << 16) | (state << 8)) as isize,
                    data2: -1isize
                ];
                if event.is_null() {
                    return;
                }
                let cg: *mut crate::platform::cg::CGEvent = objc2::msg_send![event, CGEvent];
                if !cg.is_null() {
                    CGEventPost(0, cg.cast());
                }
            }
        });
    }

    /// Un control para lo que suena.
    #[derive(Clone, Copy)]
    enum Remote {
        Toggle,
        Next,
        Previous,
        /// Ir a ese segundo.
        Seek(f32),
    }

    /// El `osascript` de los controles, abierto mientras dure la pill.
    struct Controls {
        sink: Sink,
        child: Option<(std::process::Child, std::process::ChildStdin)>,
        /// Las órdenes que esperan respuesta, en orden, con su app.
        pending: Arc<Mutex<std::collections::VecDeque<(Remote, Target)>>>,
    }

    impl Controls {
        /// Manda el control por MediaRemote desde `osascript` (JXA, que sí
        /// tiene permiso: ver `READ`) a esa app, sea cual sea la actual de
        /// macOS; mover la canción funciona en todas. Si MediaRemote no
        /// contesta, las teclas multimedia o AppleScript de Spotify y Música.
        fn send(&mut self, control: Remote, target: &Target) {
            use std::io::Write;
            let (what, at) = match control {
                Remote::Toggle => ("toggle", 0.0),
                Remote::Next => ("next", 0.0),
                Remote::Previous => ("previous", 0.0),
                Remote::Seek(to) => ("seek", to.max(0.0)),
            };
            let line = format!("{what} {at} {} {}", target.pid, target.bundle);
            // Si se cayó, se rearma una vez.
            for _ in 0..2 {
                if self.child.is_none() {
                    self.child = self.spawn();
                }
                let Some((_, stdin)) = self.child.as_mut() else {
                    break;
                };
                if let Ok(mut pending) = self.pending.lock() {
                    pending.push_back((control, target.clone()));
                }
                if writeln!(stdin, "{line}").and_then(|_| stdin.flush()).is_ok() {
                    return;
                }
                if let Ok(mut pending) = self.pending.lock() {
                    pending.pop_back();
                }
                if let Some((mut child, _)) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            tracing::warn!("medios: sin osascript para los controles; respaldo");
            fallback(control, &target.bundle);
        }

        fn spawn(&self) -> Option<(std::process::Child, std::process::ChildStdin)> {
            let mut child = Command::new("osascript")
                .args(["-l", "JavaScript", "-e", &format!("{READ}{REMOTE}")])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .inspect_err(|error| tracing::warn!(%error, "medios: no arrancó osascript de controles"))
                .ok()?;
            let stdin = child.stdin.take()?;
            let stdout = child.stdout.take()?;
            if let Ok(mut pending) = self.pending.lock() {
                pending.clear();
            }
            let (sink, pending) = (self.sink.clone(), self.pending.clone());
            let _ = std::thread::Builder::new().name("medios-control".into()).spawn(move || {
                for line in std::io::BufReader::new(stdout).lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    if let Ok(Ack { ack }) = serde_json::from_str::<Ack>(&line) {
                        let next = pending.lock().ok().and_then(|mut p| p.pop_front());
                        if let (false, Some((control, target))) = (ack, next) {
                            tracing::warn!("medios: MediaRemote no tomó el control; respaldo");
                            fallback(control, &target.bundle);
                        }
                    } else if let Ok(snapshot) = serde_json::from_str::<Snapshot>(&line) {
                        // Justo al cambiar de pista MediaRemote puede decir que
                        // no suena nada: eso lo decide el lector, que no lo
                        // repetiría (para él nada cambió) y el tab quedaría
                        // vacío hasta su próximo latido.
                        if !snapshot.items.is_empty() {
                            sink.take(snapshot);
                        }
                    }
                }
                // Se cerró: lo que quedó sin respuesta va por el respaldo.
                let left: Vec<_> = pending.lock().map(|mut p| p.drain(..).collect()).unwrap_or_default();
                for (control, target) in left {
                    fallback(control, &target.bundle);
                }
            });
            Some((child, stdin))
        }
    }

    impl Drop for Controls {
        fn drop(&mut self) {
            if let Some((mut child, _)) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// La respuesta de `REMOTE` a cada orden.
    #[derive(serde::Deserialize)]
    struct Ack {
        ack: bool,
    }

    /// Cuando MediaRemote no toma el control.
    fn fallback(control: Remote, bundle: &str) {
        match control {
            Remote::Toggle => media_key(KEY_PLAY),
            Remote::Next => media_key(KEY_NEXT),
            Remote::Previous => media_key(KEY_PREVIOUS),
            Remote::Seek(to) => seek(bundle, Position::To(to)),
        }
    }

    /// Una orden por línea en stdin: qué (`toggle`, `next`, `previous`,
    /// `seek`), el segundo y la app (pid y bundle; pid 0 es la actual de
    /// macOS). Contesta `{"ack":…}` y, si la tomó, lee cada 0,1 s hasta ver
    /// el cambio (o 1,5 s) y escribe cada lectura nueva. Comandos de
    /// MediaRemote: 2 alternar, 4 siguiente, 5 anterior, 24 ir al segundo.
    const REMOTE: &str = r#"
ObjC.bindFunction('MRMediaRemoteSendCommand', ['bool', ['int', 'id']]);
ObjC.bindFunction('MRMediaRemoteSetElapsedTime', ['void', ['double']]);
function run() {
  const input = $.NSFileHandle.fileHandleWithStandardInput;
  const out = $.NSFileHandle.fileHandleWithStandardOutput;
  const say = (o) => out.writeData($(JSON.stringify(o) + '\n').dataUsingEncoding($.NSUTF8StringEncoding));
  const lastKeys = {};
  const safe = () => { try { return snapshot(lastKeys); } catch (e) { return { active: '', items: [] }; } };
  const plain = (o) => JSON.stringify(o.items.map((i) => Object.assign({}, i, { art: '', stamp: null, elapsed: null })));
  const codes = { toggle: 2, next: 4, previous: 5, seek: 24 };
  let pending = '';
  while (true) {
    const data = input.availableData;
    // Sin datos: la pill se cerró.
    if (!data || data.isNil() || Number(data.length) === 0) return;
    pending += ObjC.unwrap($.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding));
    const lines = pending.split('\n');
    pending = lines.pop();
    for (const line of lines) {
      const parts = line.trim().split(' ');
      const what = parts[0];
      if (!what) continue;
      if (!(what in codes)) { say({ ack: false }); continue; }
      const at = Number(parts[1]) || 0;
      const pid = Number(parts[2]) || 0;
      const bundle = parts.slice(3).join(' ');
      const before = safe();
      let sent = true;
      if (pid > 0 && bundle) {
        const fresh = !players[pid];
        const p = player(pid, bundle);
        // Recién abierto todavía no conoce la app.
        if (fresh) delay(0.3);
        const opts = what === 'seek' ? $.NSDictionary.dictionaryWithObjectForKey($(at), 'kMRMediaRemoteOptionPlaybackPosition') : $();
        p.ctrl.sendCommandOptionsCompletion(codes[what], opts, $());
      } else if (what === 'seek') $.MRMediaRemoteSetElapsedTime(at);
      else sent = !!$.MRMediaRemoteSendCommand(codes[what], $());
      say({ ack: sent });
      if (!sent) continue;
      // Mover la canción solo cambia la posición: basta con una lectura.
      let last = what === 'seek' ? '' : plain(before);
      let seen = false;
      for (let i = 0; i < 15; i++) {
        delay(0.1);
        const now = safe();
        const p = plain(now);
        if (p !== last) { last = p; say(now); seen = true; }
        else if (seen) break;
      }
    }
  }
}
"#;

    enum Position {
        To(f32),
    }

    /// Respaldo para mover la canción: AppleScript en Spotify o Música (pide
    /// permiso de Automatización la primera vez). Ya corre en un hilo aparte.
    fn seek(bundle: &str, position: Position) {
        let app = match bundle {
            "com.spotify.client" => "Spotify",
            "com.apple.Music" => "Music",
            _ => return,
        };
        let Position::To(to) = position;
        let script = format!("tell application \"{app}\" to set player position to {to}");
        let _ = Command::new("osascript").args(["-e", &script]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }

    pub fn taskbar_dir(_: &str) -> Option<String> {
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn la_pista_de_mediaremote() {
            let raw: Raw = serde_json::from_str(
                r#"{"id":"com.spotify.client","pid":7,"playing":false,"title":"Luz","artist":"Marea","app":"Spotify","bundle":"com.spotify.client","duration":200,"elapsed":30,"stamp":1,"key":"k","art":""}"#,
            )
            .unwrap();
            let track = track_of(&raw).unwrap();
            assert_eq!(track.id, "com.spotify.client");
            assert_eq!(track.position, Some((30.0, 200.0)));
            assert_eq!(source_label(&track.source), "Spotify");
            assert!(track_of(&Raw::default()).is_none());
        }

        fn item(id: &str, playing: bool) -> Raw {
            Raw { id: id.into(), bundle: id.into(), title: "t".into(), playing, ..Default::default() }
        }

        #[test]
        fn la_musica_que_suena_gana_al_video_en_pausa_del_navegador() {
            let snapshot = Snapshot {
                active: "app.zen-browser.zen".into(),
                items: vec![item("app.zen-browser.zen", false), item("com.google.Chrome", true)],
            };
            let mut since = Default::default();
            assert_eq!(pick(&snapshot, &mut since, None).as_deref(), Some("com.google.Chrome"));
        }

        #[test]
        fn sin_nada_sonando_queda_la_actual_de_macos() {
            let snapshot = Snapshot {
                active: "com.spotify.client".into(),
                items: vec![item("app.zen-browser.zen", false), item("com.spotify.client", false)],
            };
            let mut since = Default::default();
            assert_eq!(pick(&snapshot, &mut since, None).as_deref(), Some("com.spotify.client"));
        }

        #[test]
        fn con_dos_sonando_al_abrir_gana_la_actual_y_despues_la_ultima_que_empezo() {
            let mut snapshot = Snapshot {
                active: "com.spotify.client".into(),
                items: vec![item("app.zen-browser.zen", true), item("com.spotify.client", true)],
            };
            let mut since = Default::default();
            assert_eq!(pick(&snapshot, &mut since, None).as_deref(), Some("com.spotify.client"));
            snapshot.items[0].playing = false;
            pick(&snapshot, &mut since, None);
            std::thread::sleep(Duration::from_millis(5));
            snapshot.items[0].playing = true;
            assert_eq!(pick(&snapshot, &mut since, None).as_deref(), Some("app.zen-browser.zen"));
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod art {
    pub(super) enum ArtJob {
        HiRes { key: String, bytes: Vec<u8> },
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;
    pub fn run(_: Media, _: mpsc::Receiver<(Option<String>, Control)>) {}
    pub fn taskbar_dir(_: &str) -> Option<String> {
        None
    }
}

// --- Panel ------------------------------------------------------------------

actions!(media_panel, [Dismiss, TogglePlay, NextTrack, PreviousTrack, Back10, Forward10]);

const KEY_CONTEXT: &str = "MediaPanel";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, context),
        KeyBinding::new("space", TogglePlay, context),
        KeyBinding::new("right", Forward10, context),
        KeyBinding::new("left", Back10, context),
        KeyBinding::new("shift-right", NextTrack, context),
        KeyBinding::new("shift-left", PreviousTrack, context),
    ]);
}

pub enum MediaEvent {
    Close,
}

pub(crate) const SIDE: f32 = 16.0;
const PROGRESS_H: f32 = 26.0;
const CONTROLS_H: f32 = 50.0;
const BOTTOM_H: f32 = 34.0;
/// Sin nada sonando: el aviso bajo la franja.
const EMPTY_H: f32 = 52.0;
/// El slider de volumen, como los de Sistema: un relleno que crece desde la
/// izquierda con el ícono adentro.
const VOLUME_H: f32 = 34.0;
const OUTPUT_ROW_H: f32 = 32.0;
pub(crate) const JUMP: f32 = 10.0;
/// Alto del fondo con la carátula difuminada: se desvanece antes de llegar
/// abajo, así nunca toca las esquinas del notch (GPUI no recorta en redondo).
const BACKDROP_H: f32 = 400.0;
/// Alto de la portada, nítida, detrás del título.
const HERO_H: f32 = 260.0;
/// Espacio entre la franja y el título, que queda sobre la portada.
const HERO_SPACER: f32 = 148.0;
const TITLE_H: f32 = 46.0;
/// Los versos: el anterior, el actual (hasta dos renglones) y el siguiente.
/// Alto fijo: la caja no salta entre versos cortos y largos.
const LYRIC_SIDE_H: f32 = 18.0;
pub(crate) const LYRIC_NOW_H: f32 = 46.0;
/// Los versos del panel: el que suena y el siguiente, como la letra que
/// cuelga y el vistazo (sin el que ya pasó: al transformarse uno en otro
/// aparecía de golpe).
const LYRICS_H: f32 = LYRIC_SIDE_H + LYRIC_NOW_H + 12.0;
/// La lista de fuentes (con dos o más): el título y una fila por fuente.
const SOURCES_HEAD_H: f32 = 26.0;
const SOURCE_ROW_H: f32 = 50.0;
const SOURCE_GAP: f32 = 4.0;
const SOURCE_ART: f32 = 36.0;
/// Las filas que caben; las demás fuentes no se listan.
const MAX_SOURCES: usize = 5;
/// El volumen de cada fuente: un slider chico como el de abajo.
const APP_VOLUME_W: f32 = 84.0;
const APP_VOLUME_H: f32 = 26.0;

/// Qué barra se arrastra.
#[derive(Clone, PartialEq)]
enum Drag {
    /// La canción: la fracción donde va el dedo (se aplica al soltar).
    Seek(f32),
    Volume,
    /// El volumen de la app de una fuente (su `source`).
    App(String),
}

pub struct MediaPanel {
    focus: FocusHandle,
    pub media: Media,
    backend: Backend,
    /// Volumen y salidas, del hilo del sistema.
    sound: Option<Snapshot>,
    /// Se relee el sonido mientras el notch muestra Ahora suena.
    pub active: bool,
    outputs_open: bool,
    drag: Option<Drag>,
    progress_bounds: Rc<Cell<Bounds<Pixels>>>,
    volume_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Dónde quedó el slider de volumen de cada fuente (por su `source`).
    app_bounds: Rc<std::cell::RefCell<std::collections::HashMap<String, Bounds<Pixels>>>>,
    pub pinned: bool,
    seen: u64,
    /// Abriéndose con el scroll desde el vistazo, cuánto se ven el título y
    /// los controles, y cuánto la letra: mientras tanto los lleva el vistazo
    /// (`Pill::media_handoff`), para que no se vean dos veces.
    handoff: (f32, f32),
    /// Cuánto sube el fondo sobre el panel: fundida con el notch, la franja
    /// de la cámara hasta la orilla (`set_lift`).
    lift: f32,
    /// El radio de las esquinas de arriba: en una tarjeta que flota, las del
    /// panel; pegado a la orilla, ninguno (`set_round`).
    round: f32,
    /// La ola de la letra: el frente del verso que se canta, que no vuelve
    /// atrás mientras canta (`lyric_wave::Fill`).
    wave_fill: lyric_wave::Fill,
    /// De qué letra es `wave_fill` (la dirección de su `Arc`): con otra
    /// letra parte de cero.
    wave_source: Option<usize>,
    /// Ya hay un repintado de la ola encargado: no se encarga otro.
    wave_ticking: bool,
}

impl EventEmitter<MediaEvent> for MediaPanel {}

impl Focusable for MediaPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Blanco a `alpha`; en Expressive, el texto del esquema de la pill (que
/// puede ser claro u oscuro).
fn white(alpha: f32) -> Hsla {
    crate::pill_look::ink(0xffffff).opacity(alpha)
}

/// La ventana de canto del verso `index` (dónde parte y dónde termina su
/// barrido), `None` si está vacío o no trae tiempos por palabra. El último
/// ataque, con lo que dura cantarlo a la tasa de la canción, marca el fin;
/// la línea siguiente recorta la ventana.
pub(crate) fn wave_window(lines: &[lyrics::Line], index: usize) -> Option<(f32, f32)> {
    let line = lines.get(index)?;
    // La ola avanza solo con tiempos reales por palabra (como en el
    // celular): sin ellos el verso se pinta entero al llegar su tiempo.
    if !lyrics::has_word_timing(line) {
        return None;
    }
    let limit = lines.iter().map(|line| line.at).find(|&at| at > line.at).unwrap_or(f32::INFINITY);
    let last_word = line.words.last().map(|word| word.start);
    let rate = lyric_wave::SingRate::of(lines);
    Some((line.at, lyric_wave::sing_window(line.at, &line.text, last_word, limit, rate)))
}

/// El verso que suena pintado letra por letra (`StyledText` con un
/// resaltado por letra): lo cantado en el blanco del panel, lo que
/// falta en su tenue, con el frente fundido. `None` con «reducir
/// movimiento» (línea activa en blanco, sin ola) o si el verso está
/// vacío (el «♪» lo pone el carrusel). Lo pintan el panel Ahora suena, su
/// vistazo y la letra que cuelga del notch: cada uno lleva su propio `fill`.
pub(crate) fn wave_text(
    fill: &mut lyric_wave::Fill,
    lines: &[lyrics::Line],
    active: Option<usize>,
    position: f32,
    look: &crate::hang::VerseLook,
) -> Option<AnyElement> {
    if crate::anim::reduced_motion() {
        return None;
    }
    let index = active?;
    let line = lines.get(index)?;
    let (start, end) = wave_window(lines, index)?;
    // El barrido crudo, monótono mientras canta: en pausa se congela y
    // un salto lo ajusta de golpe. Parte en la primera letra aunque el
    // primer cuadro llegue tarde, y alcanza a la voz acelerando.
    let target = lyric_wave::sing_progress(start, end, position);
    let fill = fill.update(active, position, target, position - start, end - start);
    let edge = lyric_wave::wave_edge(&line.text);
    let starts: Vec<f32> = line.words.iter().map(|word| word.start).collect();
    let words = lyric_wave::line_words(&line.text, &starts, start, end);
    // El color base de la línea es el blanco del panel, fijo: gpui mezcla un
    // resalte semitransparente con el color base y se queda con el alfa de
    // la base, y la base de la fila la anima el carrusel de tenue a blanco,
    // así que las letras que faltan subían a blanco con ella y el frente no
    // se veía. Con `fade_out` cada letra baja solo su alfa, del tenue al
    // blanco, y el borde se funde de verdad.
    let next_alpha = look.next_color.a;
    let highlights = lyric_wave::split_chars(&line.text, &words)
        .iter()
        .map(|letter| {
            let bright = lyric_wave::char_fill(letter.at, fill, edge);
            // Lo cantado va siempre del todo encendido: no espera el
            // fundido de entrada de la línea, o la ola correría invisible
            // bajo la animación y aparecería ya a medio camino.
            let level = lyric_wave::letter_level(1.0, bright);
            // `letter_level` mezcla el tenue (0,45) con el blanco; acá
            // los extremos son los colores del panel.
            let t = ((level - lyric_wave::NEXT_OPACITY) / (1.0 - lyric_wave::NEXT_OPACITY)).clamp(0.0, 1.0);
            let alpha = next_alpha + (look.now_color.a - next_alpha) * t;
            (
                letter.bytes.clone(),
                HighlightStyle { fade_out: Some(1.0 - alpha / look.now_color.a.max(f32::EPSILON)), ..Default::default() },
            )
        })
        .collect::<Vec<_>>();
    let text = StyledText::new(SharedString::from(line.text.clone())).with_highlights(highlights);
    Some(div().w_full().text_color(look.now_color).child(text).into_any_element())
}

impl MediaPanel {
    pub fn new(media: Media, backend: Backend, cx: &mut Context<Self>) -> Self {
        // Un cambio (pista, pausa, carátula lista) se pinta en ≤100 ms; la
        // barra de progreso avanza sola con dos repintados por segundo. Con el
        // panel cerrado no hay nada que pintar: se mira cada medio segundo.
        let mut ticks = 0u32;
        cx.spawn(async move |this, cx| {
            let mut wait = Duration::from_millis(100);
            loop {
                cx.background_executor().timer(wait).await;
                ticks = ticks.wrapping_add(1);
                let Ok(active) = this.update(cx, |panel, cx| {
                    if !panel.active {
                        return false;
                    }
                    let version = panel.media.version();
                    let advance = ticks % 5 == 0 && panel.media.track().is_some_and(|t| t.playing);
                    if version != panel.seen || advance {
                        panel.seen = version;
                        cx.notify();
                    }
                    true
                }) else {
                    break;
                };
                wait = Duration::from_millis(if active { 100 } else { 500 });
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            media,
            backend,
            sound: None,
            active: false,
            outputs_open: false,
            drag: None,
            progress_bounds: Default::default(),
            volume_bounds: Default::default(),
            app_bounds: Default::default(),
            pinned: false,
            seen: 0,
            handoff: (1.0, 1.0),
            lift: 0.0,
            round: 0.0,
            wave_fill: lyric_wave::Fill::default(),
            wave_source: None,
            wave_ticking: false,
        }
    }

    /// Lo que el vistazo todavía le muestra al panel (`Pill::media_handoff`).
    pub fn set_handoff(&mut self, handoff: Option<(bool, f32)>, cx: &mut Context<Self>) {
        let next = handoff.map_or((1.0, 1.0), |(landed, lyric)| (if landed { 1.0 } else { 0.0 }, lyric));
        if next != self.handoff {
            self.handoff = next;
            cx.notify();
        }
    }

    /// Fundida con el notch, el fondo sube `lift` sobre el panel hasta la
    /// orilla de la pantalla: si no, quedaba una franja negra arriba.
    pub fn set_lift(&mut self, lift: f32, cx: &mut Context<Self>) {
        if lift != self.lift {
            self.lift = lift;
            cx.notify();
        }
    }

    /// GPUI no recorta en redondo: el fondo y la portada llevan sus propias
    /// esquinas para no asomar sobre las del panel.
    pub fn set_round(&mut self, round: f32, cx: &mut Context<Self>) {
        if round != self.round {
            self.round = round;
            cx.notify();
        }
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        let first = !self.active;
        self.active = true;
        // `PILL_MEDIA_OUTPUTS=1`: la lista de salidas abierta, para revisar
        // el diseño con una captura.
        self.outputs_open = std::env::var_os("PILL_MEDIA_OUTPUTS").is_some();
        self.refresh(cx);
        if first {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(1500)).await;
                let go = this
                    .update(cx, |panel, cx| {
                        if panel.active && panel.drag.is_none() {
                            panel.refresh(cx);
                        }
                        panel.active
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        // Con las apps que suenan: el volumen de cada fuente.
        let reply = self.backend.read(Want { audio: true, ..Want::default() });
        cx.spawn(async move |this, cx| {
            if let Ok(snapshot) = reply.await {
                let _ = this.update(cx, |panel, cx| {
                    if !matches!(panel.drag, Some(Drag::Volume | Drag::App(_))) {
                        panel.sound = Some(snapshot);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn desired_height(&self) -> f32 {
        // Sin nada sonando, solo la franja y el aviso: no el alto del
        // reproductor entero, que quedaba como un recuadro negro vacío.
        if self.media.track().is_none() {
            return BAND_H + EMPTY_H;
        }
        let outputs = if self.outputs_open {
            8.0 + self.sound.as_ref().map_or(0, |s| s.outputs.len()) as f32 * OUTPUT_ROW_H
        } else {
            0.0
        };
        // Sin posición (YouTube en el navegador no la informa) no hay barra.
        let progress = if self.timeline() { PROGRESS_H + 6.0 } else { 0.0 };
        let lyrics = if self.lyric().is_some() { LYRICS_H } else { 0.0 };
        let sources = Self::sources_height(self.media.sources().len());
        BAND_H + HERO_SPACER + TITLE_H + 12.0 + progress + CONTROLS_H + lyrics + sources + 10.0 + BOTTOM_H + outputs + 14.0
    }

    /// Dónde quedan, desde arriba del panel, el título, los controles y el
    /// centro del verso que suena: el vistazo de Ahora suena se corre hasta
    /// ahí mientras se transforma en el panel (`peeks.rs`).
    pub fn morph_targets(timeline: bool) -> (f32, f32, f32) {
        let title = BAND_H + HERO_SPACER;
        let progress = if timeline { PROGRESS_H + 6.0 } else { 0.0 };
        let controls = title + TITLE_H + 12.0 + progress;
        let verse = controls + CONTROLS_H + 6.0 + LYRIC_NOW_H / 2.0;
        (title, controls, verse)
    }

    /// El alto de la lista de fuentes: nada con una sola.
    fn sources_height(count: usize) -> f32 {
        if count < 2 {
            return 0.0;
        }
        let rows = count.min(MAX_SOURCES) as f32;
        8.0 + SOURCES_HEAD_H + rows * SOURCE_ROW_H + (rows - 1.0) * SOURCE_GAP
    }

    /// Las sesiones del mezclador que son de la app de esta fuente.
    fn app_audio(&self, source: &str) -> Vec<AppAudio> {
        let Some(sound) = self.sound.as_ref() else {
            return Vec::new();
        };
        let dir = app_dir(source);
        sound
            .audio
            .iter()
            .filter(|a| a.path.as_ref().is_some_and(|p| same_app(source, dir.as_deref(), &p.to_string_lossy())))
            .cloned()
            .collect()
    }

    /// Cambia el volumen de la app de una fuente: todas sus sesiones (un
    /// navegador tiene varias).
    fn set_app_volume(&mut self, source: &str, value: f32, cx: &mut Context<Self>) {
        let pids: Vec<u32> = self.app_audio(source).iter().map(|a| a.pid).collect();
        if let Some(sound) = self.sound.as_mut() {
            for app in sound.audio.iter_mut().filter(|a| pids.contains(&a.pid)) {
                app.volume = value;
            }
        }
        for pid in pids {
            self.backend.send(Cmd::AppVolume(pid, value));
        }
        cx.notify();
    }

    /// Del cursor al valor de un slider con punta redonda de `knob` px.
    fn slider_value(bounds: Bounds<Pixels>, knob: f32, x: Pixels) -> f32 {
        let w = f32::from(bounds.size.width).max(knob + 1.0);
        ((f32::from(x - bounds.origin.x) - knob / 2.0) / (w - knob)).clamp(0.0, 1.0)
    }

    /// Todas las fuentes que tiene Windows, una fila cada una: la principal
    /// (la de la portada) con un relleno más claro. Un clic en la fila la
    /// lleva a la portada; a la derecha, su volumen, pausa y detener.
    fn render_sources(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let sources = self.media.sources();
        if sources.len() < 2 {
            return None;
        }
        let primary = self.media.track().map(|t| t.id);
        let muted = crate::pill_look::ink(0xb8b8ae);
        let text = crate::pill_look::ink(0xf0f0ea);
        let ink = crate::pill_look::ink(0x1a1a18);
        let playing = sources.iter().filter(|t| t.playing).count();
        let head = div()
            .h(px(SOURCES_HEAD_H))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(11.))
            .text_color(muted)
            .child("Fuentes")
            .child(div().flex_1())
            .when(playing > 1, |el| el.child(format!("{playing} suenan a la vez")));
        let rows = sources.into_iter().take(MAX_SOURCES).enumerate().map(|(i, track)| {
            let is_primary = primary.as_deref() == Some(track.id.as_str());
            let id = track.id.clone();
            let app = source_label(&track.source);
            let by = [app.as_str(), track.artist.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            let art = div()
                .size(px(SOURCE_ART))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(10.))
                .bg(white(0.08))
                .child(match track.art.clone() {
                    Some(image) => img(image)
                        .size(px(SOURCE_ART))
                        .rounded(px(10.))
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => svg()
                        .path(crate::icons::themed(if track.position.is_some_and(|(_, end)| end > 600.0) {
                            "icons/video.svg"
                        } else {
                            "icons/audio-lines.svg"
                        }))
                        .size(px(16.))
                        .text_color(white(0.45))
                        .into_any_element(),
                });
            // El volumen de su app, si está en el mezclador.
            let apps = self.app_audio(&track.source);
            let volume = (!apps.is_empty()).then(|| {
                let value = apps.iter().map(|a| a.volume).fold(0.0f32, f32::max).clamp(0.0, 1.0);
                let source = track.source.clone();
                let bounds = self.app_bounds.clone();
                let key = track.source.clone();
                let width = self.app_bounds.borrow().get(&key).map_or(APP_VOLUME_W, |b| f32::from(b.size.width));
                let fill = APP_VOLUME_H + (width - APP_VOLUME_H).max(0.0) * value;
                let dragging = self.drag.as_ref() == Some(&Drag::App(source.clone()));
                let icon = if value <= 0.001 {
                    "icons/volume-x.svg"
                } else if value < 0.5 {
                    "icons/volume-1.svg"
                } else {
                    "icons/volume-2.svg"
                };
                div()
                    .id(SharedString::from(format!("media-src-vol-{i}")))
                    .relative()
                    .w(px(APP_VOLUME_W))
                    .h(px(APP_VOLUME_H))
                    .flex_none()
                    .rounded(px(APP_VOLUME_H / 2.0))
                    .bg(white(0.10))
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        canvas(
                            move |b, _, _| {
                                bounds.borrow_mut().insert(key.clone(), b);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .w(px(fill))
                            .rounded(px(APP_VOLUME_H / 2.0))
                            .bg(if dragging { crate::pill_look::ink(0xffffff) } else { crate::pill_look::ink(0xe8e8e0) }),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size(px(APP_VOLUME_H))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(svg().path(crate::icons::themed(icon)).size(px(12.)).text_color(ink)),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(9.))
                            .top_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .small_text(9.5)
                            .text_color(if value > 0.8 { ink } else { muted })
                            .child(format!("{:.0}", value * 100.0)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let Some(b) = panel.app_bounds.borrow().get(&source).copied() else {
                                return;
                            };
                            panel.drag = Some(Drag::App(source.clone()));
                            let value = Self::slider_value(b, APP_VOLUME_H, event.position.x);
                            panel.set_app_volume(&source, value, cx);
                        }),
                    )
            });
            let small_button = |name: &str, icon: &'static str, size: f32, control: fn() -> Control, cx: &mut Context<Self>| {
                let id = track.id.clone();
                div()
                    .id(SharedString::from(format!("media-src-{name}-{i}")))
                    .size(px(size))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(size / 2.0))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        panel.media.control_on(Some(&id), control());
                        cx.notify();
                    }))
                    .fx(SharedString::from(format!("media-src-{name}-{i}-fx")), move |el, h| {
                        el.bg(h.mix(white(0.0), white(0.14 + 0.06 * h.press)))
                            .child(svg().path(crate::icons::themed(icon)).size(px(size * (0.5 - 0.04 * h.press))).text_color(text))
                    })
            };
            let toggle = small_button(
                "toggle",
                if track.playing { "icons/pause.svg" } else { "icons/play.svg" },
                30.0,
                || Control::Toggle,
                cx,
            );
            let stop = small_button("stop", "icons/square.svg", 26.0, || Control::Stop, cx);
            div()
                .id(SharedString::from(format!("media-src-{i}")))
                .h(px(SOURCE_ROW_H))
                .flex_none()
                .pl(px(7.))
                .pr(px(6.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(14.))
                .when(!is_primary, |el| el.cursor_pointer())
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.media.focus(&id);
                    cx.notify();
                }))
                .child(art)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                // Un punto chico y plano: suena.
                                .when(track.playing, |el| {
                                    el.child(div().size(px(6.)).flex_none().rounded(px(3.)).bg(rgb(0x7ed69a)))
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(SharedString::from(track.title.clone())),
                                ),
                        )
                        .child(
                            div()
                                .truncate()
                                .small_text(10.5)
                                .text_color(muted)
                                .child(SharedString::from(by)),
                        ),
                )
                .children(volume)
                .child(toggle)
                .child(stop)
                .fx(SharedString::from(format!("media-src-{i}-fx")), move |el, h| {
                    if is_primary {
                        el.bg(white(0.10))
                    } else {
                        el.bg(h.mix(white(0.0), white(0.06)))
                    }
                })
        });
        Some(
            div()
                .mt(px(8.))
                .px(px(SIDE - 6.))
                .flex()
                .flex_col()
                .gap(px(SOURCE_GAP))
                .child(head)
                .children(rows),
        )
    }

    /// El verso que suena y sus vecinos, si la pista tiene letra
    /// sincronizada. Antes del primer verso el actual va vacío.
    fn lyric(&self) -> Option<crate::hang::Verses> {
        let lines = self.media.lyrics()?;
        let (position, _) = self.media.track()?.position_now()?;
        Some(crate::hang::verses(&lines, position))
    }

    /// A lo Apple Music: el verso actual grande y blanco, el siguiente chico
    /// y apagado; al cambiar suben como un carrusel (`hang::verse_carousel`).
    /// El actual además se pinta letra por letra como una ola sincronizada
    /// con la música, igual que Atic Play (`lyric_wave`).
    fn render_lyrics(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let lines = self.media.lyrics()?;
        let track = self.media.track()?;
        let (position, _) = track.position_now()?;
        let playing = track.playing;
        let reduced = crate::anim::reduced_motion();
        // La ola pertenece a esta letra: con otra, parte de cero.
        let key = Arc::as_ptr(&lines) as usize;
        if self.wave_source != Some(key) {
            self.wave_source = Some(key);
            self.wave_fill = lyric_wave::Fill::default();
        }
        // Lo que pinta la posición cambia en pasos de 1/60 s, que es lo más
        // rápido que se ve.
        let position = lyric_wave::quantize_time(position, lyric_wave::PAINT_HZ);
        let active = lyrics::index(&lines, position);
        let verses = crate::hang::verses(&lines, position);
        let look = crate::hang::VerseLook {
            now_size: 17.,
            now_line: 21.,
            now_h: LYRIC_NOW_H,
            now_color: crate::pill_look::ink(0xf0f0ea),
            next_size: 12.5,
            next_h: LYRIC_SIDE_H,
            next_color: white(0.32),
            clamp: 2,
        };
        let wave = wave_text(&mut self.wave_fill, &lines, active, position, &look);
        if playing && !reduced {
            // Mientras el verso barre, un paso de 1/60 s; ya todo encendido,
            // justo cuando parte la fila siguiente para que el barrido
            // arranque desde la primera letra y no a medio camino.
            let busy = active
                .and_then(|index| wave_window(&lines, index))
                .is_some_and(|(start, end)| lyric_wave::sing_progress(start, end, position) < 1.);
            let wait = if busy {
                Some(lyric_wave::until_next_step(position, lyric_wave::PAINT_HZ))
            } else {
                lyric_wave::until_next_row(&lines, position)
            };
            if let Some(wait) = wait {
                self.wave_repaint(wait, cx);
            }
        }
        let carousel = match wave {
            Some(now) => crate::hang::verse_carousel_wave("media", &verses, look, now),
            None => crate::hang::verse_carousel("media", &verses, look),
        };
        // Como la letra de Atic Play: Inter (el carrusel ya la trae;
        // acá queda explícito para el bloque del panel).
        Some(div().h(px(LYRICS_H)).px(px(SIDE + 8.)).py(px(6.)).font_family(gpui_m3::theme::FONT_FAMILY).child(carousel))
    }

    /// Vuelve a pintar la ola en `wait` segundos (un temporizador a la vez).
    fn wave_repaint(&mut self, wait: f32, cx: &mut Context<Self>) {
        if self.wave_ticking {
            return;
        }
        self.wave_ticking = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs_f32(wait)).await;
            let _ = this.update(cx, |panel, cx| {
                panel.wave_ticking = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Encender o apagar la letra: la que cuelga del notch y los versos del panel.
    fn render_hang_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.media.show_lyrics();
        let fg: Hsla = if on { rgb(0xf0f0ea).into() } else { rgb(0x8a8a82).into() };
        div()
            .id("media-hang-toggle")
            .h(px(24.))
            .px(px(9.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(px(12.))
            .cursor_pointer()
            .text_size(px(11.))
            .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                let on = !panel.media.show_lyrics();
                panel.media.set_show_lyrics(on);
                cx.notify();
            }))
            .fx("media-hang-toggle-fx", move |el, h| {
                let fg = if on { fg } else { h.mix(fg, rgb(0xf0f0ea).into()) };
                el.bg(h.mix(white(if on { 0.16 } else { 0.06 }), white(0.22)))
                    .text_color(fg)
                    .child(svg().path(crate::icons::themed("icons/mic-vocal.svg")).size(px(13.)).text_color(fg))
                    .child(if on { "Letra" } else { "Sin letra" })
            })
    }

    /// La app informa posición y duración: se puede mover la canción.
    fn timeline(&self) -> bool {
        self.media.track().is_some_and(|t| t.position.is_some())
    }

    fn fraction(bounds: &Rc<Cell<Bounds<Pixels>>>, x: Pixels) -> f32 {
        let b = bounds.get();
        let w = f32::from(b.size.width).max(1.0);
        (f32::from(x - b.origin.x) / w).clamp(0.0, 1.0)
    }

    fn set_volume(&mut self, value: f32, cx: &mut Context<Self>) {
        if let Some(sound) = self.sound.as_mut() {
            sound.volume = value;
            if sound.muted {
                sound.muted = false;
                self.backend.send(Cmd::Mute(false));
            }
        }
        self.backend.send(Cmd::Volume(value));
        cx.notify();
    }

    /// El nombre de la app que suena: un botón que lleva a su ventana (y cierra el panel
    /// para dejarla a la vista).
    fn render_source_link(&self, source: &str, muted: Hsla, cx: &mut Context<Self>) -> AnyElement {
        // Un nombre de app largo se corta: no empuja «Letra» fuera de la franja.
        let label = div().min_w_0().truncate().text_size(px(11.)).child(SharedString::from(source.to_string()));
        if !cfg!(any(windows, target_os = "macos")) {
            return label.text_color(muted).into_any_element();
        }
        let text = crate::pill_look::ink(0xf0f0ea);
        let tip = crate::i18n::tf("pill.media.goToApp", &[("app", &source)]);
        div()
            .id("media-source")
            .min_w_0()
            .h(px(24.))
            .pl(px(8.))
            .pr(px(6.))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(12.))
            .cursor_pointer()
            .child(label)
            .child(svg().path(crate::icons::themed("icons/arrow-up-right.svg")).size(px(12.)).flex_none().text_color(muted))
            .tooltip(crate::hover::tip_text(tip.into()))
            .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                if panel.media.track().is_some_and(|track| focus_source(&track)) {
                    cx.emit(MediaEvent::Close);
                }
            }))
            .fx("media-source", move |el, h| el.text_color(h.mix(muted, text)).bg(text.opacity(0.1 * h.t)))
            .into_any_element()
    }

    fn round_button(
        &self,
        id: &'static str,
        icon: &'static str,
        badge: Option<&'static str>,
        big: bool,
        control: fn() -> Control,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let size = if big { CONTROLS_H } else { 38.0 };
        let fg: Hsla = if big { rgb(0x1a1a18).into() } else { rgb(0xf0f0ea).into() };
        div()
            .id(id)
            .relative()
            .size(px(size))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(size / 2.0))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                panel.media.control(control());
                cx.notify();
            }))
            .when_some(
                match id {
                    "media-back" => Some("Atrás 10 s"),
                    "media-forward" => Some("Adelante 10 s"),
                    "media-prev" => Some("Anterior"),
                    "media-next" => Some("Siguiente"),
                    _ => None,
                },
                |el, label| el.tooltip(crate::hover::tip(label)),
            )
            .children(badge.map(|text| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .pt(px(1.))
                    .text_size(px(7.5))
                    .text_color(fg)
                    .child(text)
            }))
            .fx(SharedString::from(format!("{id}-fx")), move |el, h| {
                // Como `.mp-btn` en la web: fondo al pasar y se hunde al
                // apretar (el ícono se achica un poco).
                let cream: Hsla = rgb(0xf0f0ea).into();
                let bg = if big {
                    h.mix(cream, cream.opacity(0.85))
                } else {
                    h.mix(white(0.0), white(0.12 + 0.06 * h.press))
                };
                let icon_size = if big { 22. } else { 19. } * (1.0 - 0.08 * h.press);
                el.bg(bg).child(svg().path(crate::icons::themed(icon)).size(px(icon_size)).text_color(fg))
            })
    }

    fn render_progress(&self, track: &Track, cx: &mut Context<Self>) -> impl IntoElement {
        let muted: Hsla = rgb(0xb8b8ae).into();
        let store = self.progress_bounds.clone();
        let (pos, end) = track.position_now().unwrap_or((0.0, 0.0));
        let known = end > 0.0;
        let fraction = match self.drag {
            Some(Drag::Seek(f)) => f,
            _ if known => (pos / end).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let shown_pos = if known { fraction * end } else { 0.0 };
        let dragging = matches!(self.drag, Some(Drag::Seek(_)));
        let bar_h = if dragging { 7.0 } else { 5.0 };
        div()
            .h(px(PROGRESS_H))
            .px(px(SIDE))
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(px(10.))
            .text_color(muted)
            .child(div().w(px(32.)).child(if known { clock(shown_pos) } else { String::new() }))
            .child(
                div()
                    .id("media-progress")
                    .flex_1()
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .when(known, |el| el.cursor_pointer())
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(bar_h))
                            .rounded(px(bar_h / 2.0))
                            .bg(white(0.18))
                            .child(
                                canvas(move |bounds, _, _| store.set(bounds), |_, _, _, _| {})
                                    .absolute()
                                    .size_full(),
                            )
                            .child(
                                div()
                                    .h_full()
                                    .rounded(px(bar_h / 2.0))
                                    .bg(white(if dragging { 1.0 } else { 0.9 }))
                                    .w(gpui::relative(fraction)),
                            ),
                    )
                    .when(known, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|panel, event: &MouseDownEvent, _, cx| {
                                let f = Self::fraction(&panel.progress_bounds, event.position.x);
                                panel.drag = Some(Drag::Seek(f));
                                cx.notify();
                            }),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(32.))
                    .flex()
                    .justify_end()
                    .child(if known { format!("-{}", clock(end - shown_pos)) } else { String::new() }),
            )
    }

    /// Del cursor al volumen: el centro de la punta redonda queda bajo el
    /// cursor, como en los sliders de Sistema.
    fn volume_at(&self, x: Pixels) -> f32 {
        let b = self.volume_bounds.get();
        // En Expressive, el centro del pulgar (`render_bottom_m3`).
        if crate::pill_look::content_scheme().is_some() {
            let w = f32::from(b.size.width).max(M3_VOLUME_HANDLE + 1.0);
            return ((f32::from(x - b.origin.x) - M3_VOLUME_HANDLE / 2.0) / (w - M3_VOLUME_HANDLE)).clamp(0.0, 1.0);
        }
        let w = f32::from(b.size.width).max(VOLUME_H + 1.0);
        ((f32::from(x - b.origin.x) - VOLUME_H / 2.0) / (w - VOLUME_H)).clamp(0.0, 1.0)
    }

    fn render_bottom(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted: Hsla = rgb(0xb8b8ae).into();
        let ink: Hsla = rgb(0x1a1a18).into();
        let sound = self.sound.clone().unwrap_or_default();
        let volume = if sound.muted { 0.0 } else { sound.volume.clamp(0.0, 1.0) };
        let store = self.volume_bounds.clone();
        let width = f32::from(store.get().size.width);
        let fill = if width > VOLUME_H {
            px(VOLUME_H + (width - VOLUME_H) * volume)
        } else {
            px(VOLUME_H)
        };
        let dragging = self.drag == Some(Drag::Volume);
        let icon = if volume <= 0.001 {
            "icons/volume-x.svg"
        } else if volume < 0.5 {
            "icons/volume-1.svg"
        } else {
            "icons/volume-2.svg"
        };
        let output = sound
            .outputs
            .iter()
            .find(|o| o.default)
            .map(|o| o.name.split(" (").next().unwrap_or(&o.name).chars().take(22).collect::<String>())
            .unwrap_or_else(|| "Salida".into());
        let lower = output.to_lowercase();
        let open = self.outputs_open;
        let headphones = ["auricular", "headphone", "headset", "airpods", "buds"]
            .iter()
            .any(|k| lower.contains(k));
        div()
            .h(px(BOTTOM_H))
            .px(px(SIDE))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .id("media-volume")
                    .relative()
                    .flex_1()
                    .h(px(VOLUME_H))
                    .rounded(px(VOLUME_H / 2.0))
                    .bg(white(0.12))
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        canvas(move |bounds, _, _| store.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .w(fill)
                            .rounded(px(VOLUME_H / 2.0))
                            .bg(if dragging { gpui::white() } else { rgb(0xe8e8e0).into() }),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .size(px(VOLUME_H))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(svg().path(crate::icons::themed(icon)).size(px(15.)).text_color(ink)),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(12.))
                            .top_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .text_size(px(10.))
                            .text_color(if volume > 0.85 { ink } else { muted })
                            .child(format!("{:.0} %", volume * 100.0)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, event: &MouseDownEvent, _, cx| {
                            panel.drag = Some(Drag::Volume);
                            let value = panel.volume_at(event.position.x);
                            panel.set_volume(value, cx);
                        }),
                    ),
            )
            .child(
                div()
                    .id("media-output")
                    .h(px(VOLUME_H))
                    .px(px(12.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(VOLUME_H / 2.0))
                    .cursor_pointer()
                    .text_size(px(11.))
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                        panel.outputs_open = !panel.outputs_open;
                        panel.refresh(cx);
                        cx.notify();
                    }))
                    .child(
                        svg()
                            .path(crate::icons::themed(if headphones { "icons/headphones.svg" } else { "icons/speaker.svg" }))
                            .size(px(14.))
                            .text_color(rgb(0xf0f0ea)),
                    )
                    .child(output)
                    .child(
                        svg()
                            .path(crate::icons::themed(if self.outputs_open { "icons/chevron-up.svg" } else { "icons/chevron-down.svg" }))
                            .size(px(12.))
                            .text_color(muted),
                    )
                    .fx("media-output-fx", move |el, h| {
                        el.bg(h.mix(white(if open { 0.2 } else { 0.12 }), white(0.2 + 0.04 * h.press)))
                    }),
            )
    }

    fn render_outputs(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.outputs_open {
            return None;
        }
        let outputs = self.sound.as_ref()?.outputs.clone();
        // En Expressive, la elegida en el contenedor secundario.
        let m3 = crate::pill_look::content_scheme();
        let muted: Hsla = m3.map_or(rgb(0xb8b8ae).into(), |s| s.on_surface_variant);
        Some(
            div()
                .mt(px(8.))
                .px(px(SIDE - 6.))
                .flex()
                .flex_col()
                .children(outputs.into_iter().map(|output| {
                    let (short, card) = match output.name.split_once(" (") {
                        Some((short, rest)) => (short.to_string(), rest.trim_end_matches(')').to_string()),
                        None => (output.name.clone(), String::new()),
                    };
                    let id = output.id.clone();
                    let key = output.id.clone();
                    let chosen = m3.filter(|_| output.default);
                    let check: Hsla = chosen.map_or(rgb(0xf0f0ea).into(), |s| s.on_secondary_container);
                    let (rest, over) = match (m3, chosen) {
                        (_, Some(s)) => (s.secondary_container, gpui_m3::theme::mix(s.on_secondary_container, s.secondary_container, 0.08)),
                        (Some(s), None) => (s.on_surface.opacity(0.0), s.on_surface.opacity(0.08)),
                        (None, None) => (white(0.0), white(0.1)),
                    };
                    div()
                        .id(SharedString::from(format!("media-out-{}", output.id)))
                        .h(px(OUTPUT_ROW_H))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(px(if m3.is_some() { 12. } else { 10. }))
                        .cursor_pointer()
                        .when_some(chosen, |el, s| el.text_color(s.on_secondary_container))
                        .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                            if let Some(sound) = panel.sound.as_mut() {
                                for o in &mut sound.outputs {
                                    o.default = o.id == id;
                                }
                            }
                            panel.backend.send(Cmd::Output(id.clone()));
                            panel.outputs_open = false;
                            panel.refresh(cx);
                            cx.notify();
                        }))
                        .child(svg().path(crate::icons::themed("icons/speaker.svg")).size(px(14.)).text_color(muted))
                        .child(div().text_size(px(12.)).child(short))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .small_text(10.)
                                .text_color(muted)
                                .child(card),
                        )
                        .when(output.default, |el| {
                            el.child(
                                svg()
                                    .path(crate::icons::themed("icons/circle-check.svg"))
                                    .size(px(14.))
                                    .text_color(check),
                            )
                        })
                        .hover_bg(SharedString::from(format!("media-out-{key}-fx")), rest, over)
                })),
        )
    }
}

/// El slider de volumen en M3 Expressive: la pista (más baja que la fila),
/// el pulgar como pastilla vertical y un hueco a cada lado de él.
const M3_VOLUME_TRACK: f32 = 26.0;
const M3_VOLUME_HANDLE: f32 = 4.0;
const M3_VOLUME_GAP: f32 = 6.0;

/// Ahora suena en M3 Expressive (con `content_scheme`); en Atic no se usa nada
/// de esto.
impl MediaPanel {
    /// «Letra» como botón de alternar de M3: elegido va en el contenedor
    /// secundario y más cuadrado; sin elegir, solo el borde y redondo.
    fn render_hang_toggle_m3(&self, s: gpui_m3::Scheme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.media.show_lyrics();
        let radius = animate_f32("media-hang-radius", Spring::SPATIAL_FAST, if on { 8. } else { 14. }, window, cx).max(0.0);
        let (bg, fg) = if on {
            (s.secondary_container, s.on_secondary_container)
        } else {
            (s.secondary_container.opacity(0.0), s.on_surface_variant)
        };
        div()
            .id("media-hang-toggle")
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(radius))
            .when(!on, |el| el.border_1().border_color(s.outline_variant))
            .cursor_pointer()
            .type_style(type_scale::LABEL_LARGE)
            .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                let on = !panel.media.show_lyrics();
                panel.media.set_show_lyrics(on);
                cx.notify();
            }))
            .fx("media-hang-toggle-fx", move |el, h| {
                let layer = crate::pill_look::PillTokens::layer_alpha(h.t, h.press);
                el.bg(if on { gpui_m3::theme::mix(fg, bg, layer) } else { fg.opacity(layer) })
                    .text_color(fg)
                    .child(svg().path(crate::icons::themed("icons/mic-vocal.svg")).size(px(16.)).text_color(fg))
                    .child(crate::i18n::t("pill.media.lyrics"))
            })
    }

    /// La barra de la canción con la onda de M3 Expressive (`paint_wave_progress`):
    /// ondula solo mientras suena, se aplana en pausa con el mismo resorte que
    /// play/pausa, y queda recta con movimiento reducido. Los tiempos van con
    /// cifras tabulares.
    fn render_progress_m3(&self, track: &Track, s: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        let store = self.progress_bounds.clone();
        let (pos, end) = track.position_now().unwrap_or((0.0, 0.0));
        let known = end > 0.0;
        let fraction = match self.drag {
            Some(Drag::Seek(f)) => f,
            _ if known => (pos / end).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let shown_pos = if known { fraction * end } else { 0.0 };
        let dragging = matches!(self.drag, Some(Drag::Seek(_)));
        let now = Instant::now();
        let amplitude = if crate::anim::reduced_motion() {
            0.0
        } else {
            WAVE_AMPLITUDE * play_shape(track.playing, now).clamp(0.0, 1.0)
        };
        let phase = wave_phase(now);
        let shown = known.then_some(fraction);
        let label = type_scale::LABEL_MEDIUM;
        div()
            .h(px(PROGRESS_H))
            .px(px(SIDE))
            .flex()
            .items_center()
            .gap(px(10.))
            .font(crate::fonts::tabular(label.weight))
            .text_size(label.size)
            .text_color(s.on_surface_variant)
            .child(div().w(px(38.)).child(if known { clock(shown_pos) } else { String::new() }))
            .child(
                div()
                    .id("media-progress")
                    .flex_1()
                    .h(px(20.))
                    .when(known, |el| el.cursor_pointer())
                    .child(
                        canvas(
                            move |bounds, _, _| store.set(bounds),
                            move |bounds, _, window, _| paint_wave_progress(bounds, shown, amplitude, phase, dragging, &s, window),
                        )
                        .size_full(),
                    )
                    .when(known, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|panel, event: &MouseDownEvent, _, cx| {
                                let f = Self::fraction(&panel.progress_bounds, event.position.x);
                                panel.drag = Some(Drag::Seek(f));
                                cx.notify();
                            }),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(38.))
                    .flex()
                    .justify_end()
                    .child(if known { format!("-{}", clock(end - shown_pos)) } else { String::new() }),
            )
            .into_any_element()
    }

    /// El volumen como slider de M3 Expressive (pista activa en `primary`, la
    /// que falta en `secondary_container`, el pulgar en pastilla y el ícono
    /// adentro) y la salida como botón tonal que despliega la lista; abierta,
    /// más cuadrado.
    fn render_bottom_m3(&self, s: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        let sound = self.sound.clone().unwrap_or_default();
        let volume = if sound.muted { 0.0 } else { sound.volume.clamp(0.0, 1.0) };
        let store = self.volume_bounds.clone();
        let width = f32::from(store.get().size.width);
        let dragging = self.drag == Some(Drag::Volume);
        let handle_w = if dragging { 2.0 } else { M3_VOLUME_HANDLE };
        let hx = M3_VOLUME_HANDLE / 2.0 + (width - M3_VOLUME_HANDLE).max(0.0) * volume;
        let active_w = (hx - handle_w / 2.0 - M3_VOLUME_GAP).max(0.0);
        let rest_x = hx + handle_w / 2.0 + M3_VOLUME_GAP;
        let rest_w = (width - rest_x).max(0.0);
        let track_top = (VOLUME_H - M3_VOLUME_TRACK) / 2.0;
        let round = M3_VOLUME_TRACK / 2.0;
        let icon = if volume <= 0.001 {
            "icons/volume-x.svg"
        } else if volume < 0.5 {
            "icons/volume-1.svg"
        } else {
            "icons/volume-2.svg"
        };
        // El ícono va adentro de lo activo si cabe; si no, al principio de lo
        // que falta. El porcentaje, al final de lo que falta, o de lo activo
        // con el volumen alto.
        let icon_inside = active_w >= 34.0;
        let (icon_x, icon_ink) = if icon_inside { (8.0, s.on_primary) } else { (rest_x + 8.0, s.on_secondary_container) };
        let percent_inside = rest_w < 52.0;
        let label = type_scale::LABEL_MEDIUM;
        let output = sound
            .outputs
            .iter()
            .find(|o| o.default)
            .map(|o| o.name.split(" (").next().unwrap_or(&o.name).chars().take(22).collect::<String>())
            .unwrap_or_else(|| "Salida".into());
        let lower = output.to_lowercase();
        let open = self.outputs_open;
        let headphones = ["auricular", "headphone", "headset", "airpods", "buds"]
            .iter()
            .any(|k| lower.contains(k));
        let (bg, fg) = (s.secondary_container, s.on_secondary_container);
        div()
            .h(px(BOTTOM_H))
            .px(px(SIDE))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .id("media-volume")
                    .relative()
                    .flex_1()
                    .h(px(VOLUME_H))
                    .cursor_pointer()
                    .font(crate::fonts::tabular(label.weight))
                    .text_size(label.size)
                    .child(
                        canvas(move |bounds, _, _| store.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .when(active_w > 0.5, |el| {
                        el.child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(track_top))
                                .w(px(active_w))
                                .h(px(M3_VOLUME_TRACK))
                                .rounded_tl(px(round))
                                .rounded_bl(px(round))
                                .rounded_tr(px(4.))
                                .rounded_br(px(4.))
                                .bg(s.primary),
                        )
                    })
                    .when(rest_w > 0.5, |el| {
                        el.child(
                            div()
                                .absolute()
                                .left(px(rest_x))
                                .top(px(track_top))
                                .w(px(rest_w))
                                .h(px(M3_VOLUME_TRACK))
                                .rounded_tl(px(4.))
                                .rounded_bl(px(4.))
                                .rounded_tr(px(round))
                                .rounded_br(px(round))
                                .bg(bg),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .left(px(hx - handle_w / 2.0))
                            .top_0()
                            .w(px(handle_w))
                            .h(px(VOLUME_H))
                            .rounded(px(handle_w / 2.0))
                            .bg(s.primary),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(icon_x))
                            .top_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .child(svg().path(crate::icons::themed(icon)).size(px(16.)).text_color(icon_ink)),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(if percent_inside { (width - active_w + 10.0).max(10.0) } else { 12.0 }))
                            .top_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .text_color(if percent_inside { s.on_primary } else { fg })
                            .child(format!("{:.0} %", volume * 100.0)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, event: &MouseDownEvent, _, cx| {
                            panel.drag = Some(Drag::Volume);
                            let value = panel.volume_at(event.position.x);
                            panel.set_volume(value, cx);
                        }),
                    ),
            )
            .child(
                div()
                    .id("media-output")
                    .h(px(VOLUME_H))
                    .px(px(14.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(if open { 12. } else { VOLUME_H / 2.0 }))
                    .cursor_pointer()
                    .type_style(type_scale::LABEL_LARGE)
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                        panel.outputs_open = !panel.outputs_open;
                        panel.refresh(cx);
                        cx.notify();
                    }))
                    .fx("media-output-fx", move |el, h| {
                        let layer = crate::pill_look::PillTokens::layer_alpha(h.t, h.press);
                        el.bg(gpui_m3::theme::mix(fg, bg, layer))
                            .text_color(fg)
                            .child(
                                svg()
                                    .path(crate::icons::themed(if headphones { "icons/headphones.svg" } else { "icons/speaker.svg" }))
                                    .size(px(16.))
                                    .text_color(fg),
                            )
                            .child(output)
                            .child(
                                svg()
                                    .path(crate::icons::themed(if open { "icons/chevron-up.svg" } else { "icons/chevron-down.svg" }))
                                    .size(px(14.))
                                    .text_color(fg),
                            )
                    }),
            )
            .into_any_element()
    }
}

fn clock(seconds: f32) -> String {
    let s = seconds.max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

impl Render for MediaPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.media.set_scale(window.scale_factor());
        // M3 Expressive: los roles del esquema de la pill (`content_scheme`);
        // en Atic, los colores de siempre.
        let m3 = crate::pill_look::content_scheme();
        let text: Hsla = m3.map_or(rgb(0xf0f0ea).into(), |s| s.on_surface);
        let muted: Hsla = m3.map_or(rgb(0xb8b8ae).into(), |s| s.on_surface_variant);
        let track = self.media.track();
        let source = track.as_ref().map(|t| source_label(&t.source)).unwrap_or_default();

        // Fondo: la carátula difuminada, y encima un degradado que oscurece
        // hacia abajo para que los controles se lean sobre cualquier imagen.
        // Fondo: la carátula difuminada (tamaño fijo, ya desvanecida hacia
        // abajo) y encima la portada nítida, que se funde en ella. Un velo
        // suave arriba deja leer la franja sobre carátulas claras.
        let lift = self.lift;
        let round = self.round;
        let backdrop = track.as_ref().map(|t| {
            div()
                .absolute()
                .top(px(-lift))
                .left_0()
                .right_0()
                .h(px(BACKDROP_H + lift))
                .overflow_hidden()
                .children(t.backdrop.clone().map(|image| {
                    // Con esquinas, a la medida justa: el borde de más que se
                    // corre afuera dejaba las esquinas rectas.
                    if round > 0.0 {
                        img(image).absolute().inset_0().object_fit(ObjectFit::Fill).rounded_t(px(round))
                    } else {
                        backdrop_image(image)
                    }
                }))
                .children(t.hero.clone().map(|image| {
                    img(image)
                        .absolute()
                        .top(px(lift))
                        .left_0()
                        .w_full()
                        .h(px(HERO_H))
                        .object_fit(ObjectFit::Fill)
                        .rounded_t(px(round))
                }))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(110.))
                        .rounded_t(px(round))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(gpui::black().opacity(0.72), 0.0),
                            linear_color_stop(gpui::black().opacity(0.0), 1.0),
                        )),
                )
        });

        let band = div()
            .h(px(BAND_H))
            .flex()
            .items_center()
            .gap(px(8.))
            .mark_gap("media-mark", cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(MediaEvent::Close)), SIDE)
            .child(
                div()
                    .text_size(px(12.))
                    .when(m3.is_some(), |el| el.type_style(type_scale::LABEL_LARGE))
                    .child("Ahora suena"),
            )
            .child(div().flex_1())
            .when(!source.is_empty(), |el| el.child(self.render_source_link(&source, muted, cx)))
            .when(track.is_some(), |el| match m3 {
                Some(s) => el.child(self.render_hang_toggle_m3(s, window, cx)),
                None => el.child(self.render_hang_toggle(cx)),
            });

        let Some(t) = track.as_ref() else {
            return div()
                .key_context(KEY_CONTEXT)
                .track_focus(&self.focus)
                .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(MediaEvent::Close)))
                .size_full()
                .flex()
                .flex_col()
                .font_family(crate::fonts::UI)
                .text_color(text)
                .child(band)
                .child(
                    div()
                        .px(px(SIDE))
                        .pt(px(16.))
                        .text_size(px(12.))
                        .text_color(muted)
                        .child(crate::i18n::t("pill.media.nothingPlaying")),
                )
                .into_any_element();
        };

        let playing = t.playing;
        // Sin carátula, un ícono grande ocupa el lugar de la portada.
        let placeholder = (t.hero.is_none()).then(|| {
            div()
                .absolute()
                .top(px(BAND_H))
                .left_0()
                .right_0()
                .h(px(HERO_SPACER))
                .flex()
                .items_center()
                .justify_center()
                .child(svg().path(crate::icons::themed("icons/audio-lines.svg")).size(px(48.)).text_color(white(0.25)))
        });
        let header = div()
            .h(px(TITLE_H))
            .px(px(SIDE))
            .flex()
            .flex_col()
            .justify_end()
            .gap(px(2.))
            .map(|el| match m3 {
                Some(s) => el.children(m3_title(t.title.clone(), t.artist.clone(), &s)),
                None => el
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .truncate()
                            .child(SharedString::from(t.title.clone())),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(white(0.8))
                            .truncate()
                            .child(SharedString::from(t.artist.clone())),
                    ),
            });
        let timeline = t.position.is_some();
        let controls = if let Some(s) = m3 {
            let media = self.media.clone();
            let panel = cx.entity().downgrade();
            div().h(px(CONTROLS_H)).flex().items_center().justify_center().child(MediaControls::new(
                "media",
                playing,
                timeline,
                s,
                false,
                move |control, _, cx| {
                    media.control(control);
                    let _ = panel.update(cx, |_, cx| cx.notify());
                },
            ))
        } else {
            div()
                .h(px(CONTROLS_H))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(14.))
                .when(timeline, |el| {
                    el.child(self.round_button("media-back", "icons/rotate-ccw.svg", Some("10"), false, || Control::Jump(-JUMP), cx))
                })
                .child(self.round_button("media-prev", "icons/skip-back.svg", None, false, || Control::Previous, cx))
                .child(self.round_button(
                    "media-toggle",
                    if playing { "icons/pause.svg" } else { "icons/play.svg" },
                    None,
                    true,
                    || Control::Toggle,
                    cx,
                ))
                .child(self.round_button("media-next", "icons/skip-forward.svg", None, false, || Control::Next, cx))
                .when(timeline, |el| {
                    el.child(self.round_button("media-forward", "icons/rotate-cw.svg", Some("10"), false, || Control::Jump(JUMP), cx))
                })
        };

        let progress = timeline.then(|| match m3 {
            Some(s) => self.render_progress_m3(t, s, cx),
            None => self.render_progress(t, cx).into_any_element(),
        });
        let (shared, lyric_shown) = self.handoff;
        let header = header.opacity(shared);
        let controls = controls.opacity(shared);
        let lyrics_block = self.render_lyrics(cx).map(|block| div().opacity(lyric_shown).child(block));
        let sources = self.render_sources(cx);
        let bottom = match m3 {
            Some(s) => self.render_bottom_m3(s, cx),
            None => self.render_bottom(cx).into_any_element(),
        };
        let outputs = self.render_outputs(cx);

        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(MediaEvent::Close)))
            .on_action(cx.listener(|panel, _: &TogglePlay, _, cx| {
                panel.media.control(Control::Toggle);
                cx.notify();
            }))
            .on_action(cx.listener(|panel, _: &NextTrack, _, _| panel.media.control(Control::Next)))
            .on_action(cx.listener(|panel, _: &PreviousTrack, _, _| panel.media.control(Control::Previous)))
            .on_action(cx.listener(|panel, _: &Back10, _, cx| {
                panel.media.control(Control::Jump(-JUMP));
                cx.notify();
            }))
            .on_action(cx.listener(|panel, _: &Forward10, _, cx| {
                panel.media.control(Control::Jump(JUMP));
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|panel, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                match panel.drag.clone() {
                    Some(Drag::Seek(_)) => {
                        let f = Self::fraction(&panel.progress_bounds, event.position.x);
                        panel.drag = Some(Drag::Seek(f));
                        cx.notify();
                    }
                    Some(Drag::Volume) => {
                        let value = panel.volume_at(event.position.x);
                        panel.set_volume(value, cx);
                    }
                    Some(Drag::App(source)) => {
                        let bounds = panel.app_bounds.borrow().get(&source).copied();
                        if let Some(b) = bounds {
                            let value = Self::slider_value(b, APP_VOLUME_H, event.position.x);
                            panel.set_app_volume(&source, value, cx);
                        }
                    }
                    None => {}
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|panel, _: &MouseUpEvent, _, cx| {
                    // La canción se mueve al soltar: arrastrando no se manda
                    // un salto por cada píxel.
                    if let Some(Drag::Seek(f)) = panel.drag.clone() {
                        if let Some((_, end)) = panel.media.track().and_then(|t| t.position_now()) {
                            panel.media.control(Control::Seek(f * end));
                        }
                    }
                    panel.drag = None;
                    cx.notify();
                }),
            )
            .relative()
            .size_full()
            .font_family(crate::fonts::UI)
            .text_color(text)
            .children(backdrop)
            .children(placeholder)
            .child(
                // El alto final desde el principio: mientras el notch crece
                // (al desplegar las salidas) nada se encoge ni se empuja;
                // el notch solo va destapando lo nuevo. Los controles fijos
                // (volumen y salida) van sobre lo variable (letra y fuentes):
                // el panel abre hacia abajo y lo que cambia de alto queda
                // entre los controles y el borde libre.
                div()
                    .relative()
                    .w_full()
                    .h(px(self.desired_height()))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .child(band)
                    .child(div().h(px(HERO_SPACER)).flex_none())
                    .child(header)
                    .child(div().h(px(12.)).flex_none())
                    .children(progress.map(|p| div().pb(px(6.)).child(p)))
                    .child(controls)
                    .child(div().h(px(10.)))
                    .child(bottom)
                    .children(outputs)
                    .children(lyrics_block)
                    .children(sources),
            )
            .into_any_element()
    }
}

// --- M3 Expressive ------------------------------------------------------------

/// Play/pausa en M3 Expressive: 0 en pausa, 1 sonando, con el resorte espacial
/// rápido (se pasa un poco y vuelve). De ahí salen la forma del botón de play
/// (`MediaControls`), el giro de su ícono y la altura de la onda del progreso.
///
/// Es un estado del dominio con su propio reloj, no de cuándo se dibujó: el
/// panel y su vistazo leen el mismo valor, así el relevo entre los dos calza
/// (transiciones-fluidas, reglas 2 y 3). Lo pone al día `Pill::tick`
/// (`sync_play_shape`): sin Ahora suena a la vista cambia sin animar, y al
/// abrirlo aparece en su estado.
struct PlayShape {
    playing: bool,
    track: SpringTrack,
}

static PLAY_SHAPE: Mutex<Option<PlayShape>> = Mutex::new(None);

/// `shown`: el panel o el vistazo de Ahora suena se ven (si no, salta).
pub(crate) fn sync_play_shape(playing: bool, shown: bool, now: Instant) {
    let target = if playing { 1.0 } else { 0.0 };
    let Ok(mut slot) = PLAY_SHAPE.lock() else {
        return;
    };
    let state = slot.get_or_insert_with(|| PlayShape { playing, track: SpringTrack::new(target, SpringKind::SpatialFast) });
    if state.playing == playing {
        return;
    }
    state.playing = playing;
    if shown {
        state.track.set(target, now);
    } else {
        state.track.snap(target);
    }
}

/// Lo que se ve de `PlayShape` a `now` (`playing` si todavía no hay estado).
pub(crate) fn play_shape(playing: bool, now: Instant) -> f32 {
    PLAY_SHAPE
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|state| state.track.value(now)))
        .unwrap_or(if playing { 1.0 } else { 0.0 })
}

/// Play/pausa todavía cambia de forma: la pill pide cuadros (`Pill::advance`).
pub(crate) fn play_shape_moving(now: Instant) -> bool {
    PLAY_SHAPE
        .lock()
        .ok()
        .is_some_and(|slot| slot.as_ref().is_some_and(|state| state.track.is_running(now)))
}

/// La onda del progreso: largo de onda, alto (sonando) y grosor, como el
/// `WavyProgress` de gpui-m3; avanza un largo de onda por segundo.
const WAVE_LENGTH: f32 = 20.0;
const WAVE_AMPLITUDE: f32 = 3.0;
const WAVE_STROKE: f32 = 4.0;

/// Dónde va la onda a `now`. Corre siempre; quieta en pausa porque ahí no
/// tiene alto (`play_shape`). Los cuadros los pide `Pill::tick` (~30 por
/// segundo) solo con el panel abierto y sonando.
fn wave_phase(now: Instant) -> f32 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let t = now.saturating_duration_since(*EPOCH.get_or_init(Instant::now)).as_secs_f32();
    t.fract() * WAVE_LENGTH
}

fn paint_dot(window: &mut Window, center: (f32, f32), r: f32, color: Hsla) {
    let bounds = Bounds::new(gpui::point(px(center.0 - r), px(center.1 - r)), gpui::size(px(2.0 * r), px(2.0 * r)));
    window.paint_quad(gpui::fill(bounds, color).corner_radii(gpui::Corners::all(px(r))));
}

/// Una línea de puntas redondas.
fn paint_line(window: &mut Window, points: &[(f32, f32)], width: f32, color: Hsla) {
    let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
        return;
    };
    if points.len() < 2 {
        return;
    }
    let mut path = gpui::PathBuilder::stroke(px(width));
    path.move_to(gpui::point(px(first.0), px(first.1)));
    for &(x, y) in &points[1..] {
        path.line_to(gpui::point(px(x), px(y)));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
    paint_dot(window, first, width / 2.0, color);
    paint_dot(window, last, width / 2.0, color);
}

/// La barra de la canción en M3 Expressive: lo escuchado es una onda de
/// `amplitude` px (0 la deja recta) corrida `phase`; después un hueco, el
/// pulgar (una pastilla vertical, como el de los sliders de M3, más delgado
/// mientras se arrastra), otro hueco, la pista que falta y su punto final.
/// Sin duración (`fraction` `None`), solo la pista.
fn paint_wave_progress(
    bounds: Bounds<Pixels>,
    fraction: Option<f32>,
    amplitude: f32,
    phase: f32,
    dragging: bool,
    s: &gpui_m3::Scheme,
    window: &mut Window,
) {
    const GAP: f32 = 4.0;
    const HANDLE_H: f32 = 20.0;
    let stroke = WAVE_STROKE;
    let x0 = f32::from(bounds.origin.x);
    let w = f32::from(bounds.size.width);
    let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
    let end = x0 + w - stroke / 2.0;
    let Some(fraction) = fraction else {
        paint_line(window, &[(x0 + stroke / 2.0, cy), (end, cy)], stroke, s.secondary_container);
        return;
    };
    let handle_w = if dragging { 2.0 } else { 4.0 };
    let hx = x0 + 2.0 + (w - 4.0).max(0.0) * fraction.clamp(0.0, 1.0);
    let rest_from = hx + handle_w / 2.0 + GAP + stroke / 2.0;
    if end - rest_from > 0.5 {
        paint_line(window, &[(rest_from, cy), (end, cy)], stroke, s.secondary_container);
        paint_dot(window, (end, cy), stroke / 2.0, s.primary);
    }
    let from = x0 + stroke / 2.0;
    let to = hx - handle_w / 2.0 - GAP - stroke / 2.0;
    if to - from > 0.5 {
        // La onda se achica en un tramo corto: al empezar la canción no se enrosca.
        let amplitude = amplitude.min((to - from) / 6.0).max(0.0);
        if amplitude < 0.05 {
            paint_line(window, &[(from, cy), (to, cy)], stroke, s.primary);
        } else {
            let steps = ((to - from) / 1.5).ceil().max(2.0) as usize;
            let points: Vec<(f32, f32)> = (0..=steps)
                .map(|i| {
                    let x = from + (to - from) * i as f32 / steps as f32;
                    (x, cy - amplitude * ((x - x0 - phase) / WAVE_LENGTH * std::f32::consts::TAU).sin())
                })
                .collect();
            paint_line(window, &points, stroke, s.primary);
        }
    }
    let handle = Bounds::new(gpui::point(px(hx - handle_w / 2.0), px(cy - HANDLE_H / 2.0)), gpui::size(px(handle_w), px(HANDLE_H)));
    window.paint_quad(gpui::fill(handle, s.primary).corner_radii(gpui::Corners::all(px(handle_w / 2.0))));
}

/// Título y artista de Ahora suena en Expressive, iguales en el panel y en su
/// vistazo (el relevo los cambia de dueño): el título como titular enfatizado,
/// el artista en `on_surface_variant`. Caben en el alto de siempre
/// (`TITLE_H`: 26 + 2 + 18).
pub(crate) fn m3_title(title: impl Into<SharedString>, artist: impl Into<SharedString>, s: &gpui_m3::Scheme) -> [gpui::Div; 2] {
    let head = type_scale::HEADLINE_SMALL;
    [
        div()
            .truncate()
            .text_size(head.size)
            .line_height(px(26.))
            .font_weight(head.emphasized)
            .text_color(s.on_surface)
            .child(title.into()),
        div()
            .truncate()
            .type_style(type_scale::BODY_MEDIUM)
            .line_height(px(18.))
            .text_color(s.on_surface_variant)
            .child(artist.into()),
    ]
}

/// Los anchos del grupo anterior · play · siguiente, y los ±10 s.
const M3_SIDE_W: f32 = 52.0;
const M3_PLAY_W: f32 = 76.0;
const M3_JUMP: f32 = 40.0;
const M3_GROUP_GAP: f32 = 3.0;
/// Esquinas: donde se tocan dos botones del grupo, apretado y play en pausa.
const M3_INNER: f32 = 8.0;
const M3_PRESSED: f32 = 12.0;
const M3_PAUSED: f32 = 16.0;
/// Lo que se ensancha el botón apretado (sus vecinos lo ceden).
const M3_GROW: f32 = 10.0;

/// Cuánto cambia el ancho de anterior, play y siguiente con el botón `pressed`
/// apretado: crece `M3_GROW` y sus vecinos ceden lo mismo entre ellos, así el
/// grupo no cambia de largo (como el `ButtonGroup` estándar de gpui-m3).
fn group_deltas(pressed: Option<usize>) -> [f32; 3] {
    match pressed {
        Some(0) => [M3_GROW, -M3_GROW, 0.0],
        Some(1) => [-M3_GROW / 2.0, M3_GROW, -M3_GROW / 2.0],
        Some(2) => [0.0, -M3_GROW, M3_GROW],
        _ => [0.0; 3],
    }
}

/// Las esquinas [arriba izq., arriba der., abajo der., abajo izq.] del botón
/// `index` del grupo de alto `h`: redondas hacia afuera y chicas donde se
/// tocan; play, cuadrado redondeado en pausa y píldora sonando (`shape`, de
/// `play_shape`). Apretado (`press`), más cuadrado.
fn group_corners(index: usize, h: f32, shape: f32, press: f32) -> [f32; 4] {
    let full = h / 2.0;
    if index == 1 {
        let rest = crate::anim::lerp(M3_PAUSED, full, shape).clamp(M3_INNER, full);
        let r = crate::anim::lerp(rest, M3_PRESSED, press).clamp(0.0, full);
        return [r; 4];
    }
    let outer = crate::anim::lerp(full, M3_PRESSED, press).clamp(0.0, full);
    if index == 0 {
        [outer, M3_INNER, M3_INNER, outer]
    } else {
        [M3_INNER, outer, outer, M3_INNER]
    }
}

/// El ícono de play/pausa: con `shape` (`play_shape`) el que sale gira un
/// cuarto de vuelta y se achica mientras el otro llega girando y creciendo,
/// con el mismo resorte que la forma del botón (y su pequeño rebote).
fn play_icon(shape: f32, color: Hsla) -> impl IntoElement {
    let quarter = std::f32::consts::FRAC_PI_2;
    let icon = move |path: &'static str, scale: f32, turn: f32| {
        (scale > 0.01).then(|| {
            svg()
                .path(crate::icons::themed(path))
                .absolute()
                .top_0()
                .left_0()
                .size(px(26.))
                .text_color(color)
                .with_transformation(
                    gpui::Transformation::rotate(gpui::radians(turn)).with_scaling(gpui::size(scale, scale)),
                )
        })
    };
    div()
        .relative()
        .size(px(26.))
        .children(icon("icons/play.svg", 1.0 - shape, shape * quarter))
        .children(icon("icons/pause.svg", shape, (shape - 1.0) * quarter))
}

/// Un botón de ícono de ±10 s: transparente con capa de estado, redondo y más
/// cuadrado al apretarlo.
fn jump_button(id: ElementId, icon: &'static str, s: &gpui_m3::Scheme, window: &mut Window, cx: &mut App) -> gpui::Stateful<gpui::Div> {
    let state = use_interaction(&id, window, cx);
    let pressed = state.read(cx).pressed;
    let r = animate_f32(
        gpui_m3::motion::key(&id, "radius"),
        Spring::SPATIAL_FAST,
        if pressed { M3_PRESSED } else { M3_JUMP / 2.0 },
        window,
        cx,
    )
    .clamp(0.0, M3_JUMP / 2.0);
    let layer = state_layer(&id, &state, gpui::Corners::all(px(r)), s.on_surface, window, cx);
    let ink = s.on_surface_variant;
    interactive(div().id(id), &state, true, true)
        .relative()
        .size(px(M3_JUMP))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(r))
        .child(layer)
        .child(svg().path(crate::icons::themed(icon)).size(px(20.)).text_color(ink))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .pt(px(1.))
                .text_size(px(7.5))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(ink)
                .child("10"),
        )
}

/// Los controles de Ahora suena en M3 Expressive, los mismos en el panel y en
/// su vistazo (el relevo de `Pill::media_handoff` pide dos copias idénticas):
/// −10 s y +10 s como botones de ícono a los lados, y anterior · play ·
/// siguiente como un grupo conectado de botones tonales, con play más ancho en
/// `primary_container`. El botón apretado se ensancha y su vecino cede lo
/// mismo; play cambia de forma con el estado (`play_shape`) y su ícono gira de
/// play a pausa con el mismo resorte. Lo que se mueve son resortes que se
/// detienen solos: nada en bucle.
#[derive(IntoElement)]
pub(crate) struct MediaControls {
    /// Prefijo de los ids (`media` en el panel, `peek-media` en el vistazo).
    id: &'static str,
    playing: bool,
    /// La app informa la posición: van los ±10 s.
    timeline: bool,
    scheme: gpui_m3::Scheme,
    /// El vistazo toma el clic al apretar (como el resto de la pill); el
    /// panel, al soltar, y con globito de ayuda.
    on_press: bool,
    act: Rc<dyn Fn(Control, &mut Window, &mut App)>,
}

impl MediaControls {
    pub(crate) fn new(
        id: &'static str,
        playing: bool,
        timeline: bool,
        scheme: gpui_m3::Scheme,
        on_press: bool,
        act: impl Fn(Control, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self { id, playing, timeline, scheme, on_press, act: Rc::new(act) }
    }
}

impl RenderOnce for MediaControls {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let s = self.scheme;
        let h = CONTROLS_H;
        let shape = play_shape(self.playing, Instant::now());
        let (on_press, act) = (self.on_press, self.act.clone());
        let wire = move |el: gpui::Stateful<gpui::Div>, control: Control, tip: &'static str| {
            let act = act.clone();
            if on_press {
                el.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    act(control, window, cx);
                })
                .into_any_element()
            } else {
                el.on_click(move |_, window, cx| act(control, window, cx))
                    .tooltip(crate::hover::tip(tip))
                    .into_any_element()
            }
        };
        let name = |part: &str| ElementId::Name(SharedString::from(format!("{}-{part}", self.id)));

        let toggle_tip = crate::i18n::t(if self.playing { "pill.media.pause" } else { "pill.media.play" });
        let group = [
            ("prev", "icons/skip-back.svg", Control::Previous, crate::i18n::t("pill.media.previous")),
            ("toggle", "", Control::Toggle, toggle_tip),
            ("next", "icons/skip-forward.svg", Control::Next, crate::i18n::t("pill.media.next")),
        ];
        let ids: Vec<ElementId> = group.iter().map(|&(part, ..)| name(part)).collect();
        let states: Vec<_> = ids.iter().map(|id| use_interaction(id, window, cx)).collect();
        let pressed = states.iter().position(|state| state.read(cx).pressed);
        let deltas = group_deltas(pressed);
        let mut buttons = Vec::with_capacity(group.len());
        for (index, (_, icon, control, tip)) in group.into_iter().enumerate() {
            let id = ids[index].clone();
            let base = if index == 1 { M3_PLAY_W } else { M3_SIDE_W };
            let width = animate_f32(gpui_m3::motion::key(&id, "width"), Spring::SPATIAL, base + deltas[index], window, cx);
            let press = animate_f32(
                gpui_m3::motion::key(&id, "press"),
                Spring::SPATIAL_FAST,
                if pressed == Some(index) { 1.0 } else { 0.0 },
                window,
                cx,
            );
            let [tl, tr, br, bl] = group_corners(index, h, shape, press);
            let radii = gpui::Corners { top_left: px(tl), top_right: px(tr), bottom_right: px(br), bottom_left: px(bl) };
            let (bg, fg) = if index == 1 {
                (s.primary_container, s.on_primary_container)
            } else {
                (s.secondary_container, s.on_secondary_container)
            };
            let layer = state_layer(&id, &states[index], radii, fg, window, cx);
            let content = if index == 1 {
                play_icon(shape, fg).into_any_element()
            } else {
                svg().path(crate::icons::themed(icon)).size(px(22.)).text_color(fg).into_any_element()
            };
            let el = interactive(div().id(id), &states[index], true, true)
                .relative()
                .w(px(width.max(0.0)))
                .h(px(h))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_tl(px(tl))
                .rounded_tr(px(tr))
                .rounded_br(px(br))
                .rounded_bl(px(bl))
                .bg(bg)
                .child(layer)
                .child(content);
            buttons.push(wire(el, control, tip));
        }

        let jumps = self.timeline.then(|| {
            let back = jump_button(name("back"), "icons/rotate-ccw.svg", &s, window, cx);
            let forward = jump_button(name("forward"), "icons/rotate-cw.svg", &s, window, cx);
            (
                wire(back, Control::Jump(-JUMP), crate::i18n::t("pill.media.back10")),
                wire(forward, Control::Jump(JUMP), crate::i18n::t("pill.media.forward10")),
            )
        });
        let (back, forward) = jumps.map_or((None, None), |(back, forward)| (Some(back), Some(forward)));
        div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .children(back)
            .child(div().flex().items_center().gap(px(M3_GROUP_GAP)).children(buttons))
            .children(forward)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_fondo_repite_su_borde() {
        // Lo que GPUI mezcla con la imagen vecina del atlas tiene que ser
        // una copia del borde, no el borde mismo.
        let image = image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        let padded = pad_edges(&image, 1);
        assert_eq!(padded.dimensions(), (5, 4));
        assert_eq!(padded.get_pixel(0, 0), image.get_pixel(0, 0));
        assert_eq!(padded.get_pixel(4, 3), image.get_pixel(2, 1));
        assert_eq!(padded.get_pixel(0, 2), image.get_pixel(0, 1));
        assert_eq!(padded.get_pixel(2, 1), image.get_pixel(1, 0));
    }

    #[test]
    fn nombres_de_apps() {
        assert_eq!(source_name("Spotify.exe"), "Spotify");
        assert_eq!(source_name("F0DC299D809B9700"), "");
        assert_eq!(source_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(source_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Reproductor multimedia");
        assert_eq!(source_name("Ciat.AticPlay"), "Atic-play");
        assert_eq!(source_name(r"C:\Users\x\.cargo-target\debug\atic-play.exe"), "Atic-play");
    }

    #[test]
    fn la_posicion_avanza_sola_mientras_suena() {
        let track = Track {
            playing: true,
            position: Some((10.0, 200.0)),
            read_at: Some(Instant::now() - Duration::from_secs(5)),
            ..Track::default()
        };
        let (pos, end) = track.position_now().unwrap();
        assert!((14.9..15.5).contains(&pos));
        assert_eq!(end, 200.0);
        let paused = Track { playing: false, ..track };
        assert_eq!(paused.position_now().unwrap().0, 10.0);
    }
    #[test]
    fn la_principal_es_la_ultima_que_empezo_salvo_que_se_elija_otra() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let music = ("Spotify.exe".to_string(), Some(at(1)));
        let video = ("Zen".to_string(), Some(at(5)));
        let paused = ("Chrome".to_string(), None);
        let states = vec![music.clone(), video.clone(), paused.clone()];
        // El video empezó después de la música: va a la portada.
        assert_eq!(choose(&states, None).as_deref(), Some("Zen"));
        // El usuario eligió la música después: manda la música…
        assert_eq!(choose(&states, Some(("Spotify.exe".into(), at(6)))).as_deref(), Some("Spotify.exe"));
        // …hasta que algo empiece a sonar después de elegir.
        let later = vec![music, ("Zen".to_string(), Some(at(9)))];
        assert_eq!(choose(&later, Some(("Spotify.exe".into(), at(6)))).as_deref(), Some("Zen"));
        // Elegida una en pausa y nada sonando: se queda la elegida.
        assert_eq!(choose(&[paused.clone()], Some(("Chrome".into(), at(2)))).as_deref(), Some("Chrome"));
        assert_eq!(choose(&[paused], None), None);
        // Dos que empezaron juntas (al abrir): la primera de la lista.
        let same = vec![("A".to_string(), Some(at(1))), ("B".to_string(), Some(at(1)))];
        assert_eq!(choose(&same, None).as_deref(), Some("A"));
    }

    #[test]
    fn cada_fuente_encuentra_su_app_en_el_mezclador() {
        let zen = Some(r"C:\Program Files\Zen Browser");
        assert!(same_app("F0DC299D809B9700", zen, r"C:\Program Files\Zen Browser\zen.exe"));
        assert!(!same_app("F0DC299D809B9700", zen, r"C:\Program Files\Zen Browser Beta\zen.exe"));
        assert!(same_app("Spotify.exe", None, r"C:\Users\x\AppData\Roaming\Spotify\Spotify.exe"));
        assert!(same_app(
            "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify",
            None,
            r"C:\Program Files\WindowsApps\SpotifyAB.SpotifyMusic_1.2.3.0_x64__zpdnekdrzrea0\Spotify.exe"
        ));
        assert!(same_app("Chrome", None, r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(!same_app("Chrome", None, r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"));
        assert!(same_app("MSEdge", None, r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"));
        assert!(same_app(r"C:\Apps\foobar2000\foobar2000.exe", None, r"C:\Apps\foobar2000\foobar2000.exe"));
        assert!(!same_app("foobar2000.exe", None, r"C:\Apps\otro\otro.exe"));
        assert!(same_app("Ciat.AticPlay", None, r"C:\Users\x\.cargo-target\debug\atic-play.exe"));
        assert!(!same_app("Ciat.AticPlay", None, r"C:\Users\x\AppData\Local\Atic\atic-pill.exe"));
    }

    #[test]
    fn titulos_y_artistas_para_buscar_en_itunes() {
        use itunes::*;
        assert_eq!(clean_title("VOCALOID FUNK (ULTRASLOWED)"), "vocaloid funk");
        assert_eq!(clean_title("Canción [Official Video] | Sello"), "cancion");
        assert_eq!(clean_title("Tema ft. Otro"), "tema");
        assert_eq!(split_artists("FXRCE, Scythermane, & Lurk"), vec!["fxrce", "scythermane", "lurk"]);
        assert_eq!(split_artists("Daft Punk - Topic"), vec!["daft punk"]);
        let c = candidates("Daft Punk - One More Time (Official Video)", "DaftPunkVEVO");
        assert_eq!(c[0], ("one more time".to_string(), vec!["daft punk".to_string()]));
        let artists = split_artists("FXRCE, Scythermane, & Lurk");
        assert!(matches("vocaloid funk", &artists, "VOCALOID FUNK (Slowed)", "FXRCE & Scythermane"));
        assert!(!matches("vocaloid funk", &artists, "Otra Canción", "FXRCE"));
        assert!(!matches("vocaloid funk", &artists, "Vocaloid Funk", "Alguien Más"));
    }

    #[test]
    fn el_grupo_de_controles_no_cambia_de_largo() {
        for pressed in [None, Some(0), Some(1), Some(2)] {
            let deltas = group_deltas(pressed);
            assert!(deltas.iter().sum::<f32>().abs() < 1e-6, "{pressed:?}");
            if let Some(index) = pressed {
                assert!(deltas[index] > 0.0);
            }
        }
    }

    #[test]
    fn play_es_cuadrado_en_pausa_y_pildora_sonando() {
        let h = CONTROLS_H;
        assert_eq!(group_corners(1, h, 0.0, 0.0), [M3_PAUSED; 4]);
        assert_eq!(group_corners(1, h, 1.0, 0.0), [h / 2.0; 4]);
        // Apretado, más cuadrado.
        assert_eq!(group_corners(1, h, 1.0, 1.0), [M3_PRESSED; 4]);
        // Los de los lados: redondos hacia afuera, chicos donde tocan a play.
        assert_eq!(group_corners(0, h, 0.0, 0.0), [h / 2.0, M3_INNER, M3_INNER, h / 2.0]);
        assert_eq!(group_corners(2, h, 1.0, 0.0), [M3_INNER, h / 2.0, h / 2.0, M3_INNER]);
    }
}
