//! El puente entre el mouse y el teclado del PC y el celular: el celular
//! es un rectángulo más en el lienzo de «Dónde está cada equipo» (kvm lo
//! conoce como equipo virtual, [`Service::set_virtual`]), el cursor cruza
//! por el borde que toca y allá mueve el puntero del celular
//! (`feature::CURSOR_IN` de `atic-sync`, sin compartir pantalla).
//!
//! El estado de cada celular (conectado, si anuncia `CURSOR_IN`, su
//! tamaño) lo alimentan los eventos del canal (`phone.rs` llama a
//! `note_*`); [`refresh`] reconcilia ese estado con el servicio kvm:
//! cumple todas las condiciones → `set_virtual(Some)`, deja de cumplir
//! cualquiera → `set_virtual(None)`. El tick de la pill llama a [`tick`]
//! como red de seguridad (arranques en cualquier orden: este puente puede
//! enterarse del celular antes de que kvm arranque, y al revés).
//!
//! Orden de candados: el de `phone::RUNNING` y el de `computers::RUNNING`
//! jamás se toman a la vez. [`refresh`] saca una copia del `Arc` del
//! escritorio y la suelta, después una del servicio kvm y la suelta, y
//! recién ahí trabaja con las dos copias. El `sink` que kvm llama fuera de
//! todo candado solo captura el `Arc` del escritorio y el id del celular.
//!
//! La traducción de `VirtualInput` a `InputEvent` es la función pura
//! [`translate`] (con pruebas): el teclado llega como HID y el celular
//! quiere texto según la distribución ACTUAL de este PC
//! (`platform::keytext`), teclas con nombre como `PcKey`, y atajos con
//! Ctrl o Cmd como `Combo` solo si el celular anuncia `KEY_COMBOS`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_core::MutexExt;
use atic_kvm::keys;
use atic_kvm::layout::{DeviceRect, Layout3, Side};
use atic_kvm::{Button as KvmButton, EndpointId, ReturnReason, VirtualDevice, VirtualInput};
use atic_sync::desktop::Desktop;
use atic_sync::{feature, ComboKey, CursorLeft, InputEvent, KeyModifier, MouseButton, PcKey};

/// Lo que hay que hacer «en el celular» por una entrada virtual, ya
/// traducido: entrar, salir, o un `InputEvent` para `cursor_input`.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    Enter { x: f32, y: f32 },
    Leave,
    Input(InputEvent),
}

/// La cuenta del teclado de un celular: qué modificadores y teclas están
/// apretados y si Bloq Mayús quedó prendido. La repetición al mantener una
/// tecla no se genera aquí: el gancho de kvm ya manda un `down` por cada
/// repetición del sistema (el tap de macOS entrega los autorepeat como
/// `KEY_DOWN` y el gancho de Windows los `WM_KEYDOWN` repetidos), y
/// [`translate`] reemite el texto en cada uno.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Translator {
    mods: HashSet<u16>,
    keys: HashSet<u16>,
    caps: bool,
}

/// Lo que es ⌘ o la tecla Windows en el celular: en Mac, ⌘ es la de los
/// atajos (⌘C copia), que allá es Ctrl (`Primary`); la de Windows es Meta.
const META: KeyModifier = if cfg!(target_os = "macos") { KeyModifier::Primary } else { KeyModifier::Meta };

impl Translator {
    fn ctrl(&self) -> bool {
        self.mods.contains(&keys::LEFT_CTRL) || self.mods.contains(&keys::RIGHT_CTRL)
    }

    fn meta(&self) -> bool {
        self.mods.contains(&keys::LEFT_META) || self.mods.contains(&keys::RIGHT_META)
    }

    fn shift(&self) -> bool {
        self.mods.contains(&0xE1) || self.mods.contains(&0xE5)
    }

    fn alt(&self) -> bool {
        self.mods.contains(&keys::LEFT_ALT)
    }

    fn altgr(&self) -> bool {
        self.mods.contains(&keys::RIGHT_ALT)
    }

    fn combo_mods(&self) -> Vec<KeyModifier> {
        let mut mods = Vec::new();
        if self.ctrl() {
            mods.push(KeyModifier::Ctrl);
        }
        if self.alt() || self.altgr() {
            mods.push(KeyModifier::Alt);
        }
        if self.shift() {
            mods.push(KeyModifier::Shift);
        }
        if self.meta() {
            mods.push(META);
        }
        mods
    }

    fn clear(&mut self) {
        self.mods.clear();
        self.keys.clear();
    }
}

/// La tecla HID con nombre en el celular (`PcKey`), si lo tiene. Lo demás
/// (F1…, Re Pág…) el celular no lo conoce como tecla suelta.
fn named_key(hid: u16) -> Option<PcKey> {
    Some(match hid {
        // Enter, el de siempre y el del teclado numérico.
        0x28 | 0x58 => PcKey::Enter,
        0x29 => PcKey::Escape,
        0x2A => PcKey::Backspace,
        0x2B => PcKey::Tab,
        0x2C => PcKey::Space,
        0x4A => PcKey::Home,
        0x4C => PcKey::Delete,
        0x4F => PcKey::Right,
        0x50 => PcKey::Left,
        0x51 => PcKey::Down,
        0x52 => PcKey::Up,
        // F11: pantalla completa, como lo lee el lado que recibe `PcKey::Fullscreen`.
        0x45 => PcKey::Fullscreen,
        _ => return None,
    })
}

/// Traduce una entrada virtual al celular. `text` es el texto de una tecla
/// HID en la distribución actual (con mayúsculas, Alt u AltGr y Bloq
/// Mayús; `None` si no tiene texto o quedó una tecla muerta en espera) y
/// `combos` dice si el celular anunció `KEY_COMBOS`.
///
/// - `Enter`/`PointerTo` → entrar y mover el puntero.
/// - Botones: izquierdo, derecho y medio tal cual; «atrás» →
///   `PcKey::Escape` (la misma tecla con la que la ventana del celular
///   manda «atrás»); «adelante» se ignora.
/// - Rueda: en kvm `dy` positivo es hacia adelante (la página sube) y en
///   el celular `dy` positivo baja por la página: se invierte el signo.
/// - Teclado: los modificadores no viajan solos (van dentro del texto o
///   del `Combo`); con Ctrl o Cmd/Win solo sale `Combo` si el celular
///   anuncia `KEY_COMBOS`; las teclas con nombre salen como `PcKey`; lo
///   demás, como `Text` en cada bajada (incluidas las repetidas).
fn translate(
    input: VirtualInput,
    tr: &mut Translator,
    combos: bool,
    text: &dyn Fn(u16, bool, bool, bool, bool) -> Option<String>,
) -> Vec<Action> {
    match input {
        VirtualInput::Enter { x, y } => {
            tr.clear();
            vec![Action::Enter { x: x as f32, y: y as f32 }]
        }
        VirtualInput::PointerTo { x, y } => vec![Action::Input(InputEvent::PointerTo { x: x as f32, y: y as f32 })],
        VirtualInput::Leave => {
            tr.clear();
            vec![Action::Leave]
        }
        VirtualInput::Button { button, down } => {
            let plane = match button {
                KvmButton::Left => Some(InputEvent::Button { button: MouseButton::Left, down }),
                KvmButton::Right => Some(InputEvent::Button { button: MouseButton::Right, down }),
                KvmButton::Middle => Some(InputEvent::Button { button: MouseButton::Middle, down }),
                // «Atrás», al bajar: Escape es el «atrás» del celular. Al
                // soltar no hay nada que soltar (es una pulsación).
                KvmButton::Back => down.then_some(InputEvent::Key { key: PcKey::Escape }),
                KvmButton::Forward => None,
            };
            plane.map(|event| vec![Action::Input(event)]).unwrap_or_default()
        }
        VirtualInput::Wheel { dx, dy } => {
            if dx == 0.0 && dy == 0.0 {
                Vec::new()
            } else {
                vec![Action::Input(InputEvent::Scroll { dx, dy: -dy })]
            }
        }
        VirtualInput::Key { hid, down } => translate_key(hid, down, tr, combos, text),
    }
}

fn translate_key(hid: u16, down: bool, tr: &mut Translator, combos: bool, text: &dyn Fn(u16, bool, bool, bool, bool) -> Option<String>) -> Vec<Action> {
    if hid == keys::CAPS_LOCK {
        // Al mantenerla el sistema repite la bajada: cuenta una sola por
        // pulsación (apretar → soltar → apretar).
        if down && tr.keys.insert(hid) {
            tr.caps = !tr.caps;
        } else if !down {
            tr.keys.remove(&hid);
        }
        return Vec::new();
    }
    if keys::is_modifier(hid) {
        if down {
            tr.mods.insert(hid);
        } else {
            tr.mods.remove(&hid);
        }
        return Vec::new();
    }
    if !down {
        tr.keys.remove(&hid);
        return Vec::new();
    }
    tr.keys.insert(hid);
    // Alt+Tab sin Ctrl ni Cmd: el cambio de app del celular.
    let tab = 0x2B;
    if hid == tab && tr.alt() && !tr.altgr() && !tr.ctrl() && !tr.meta() {
        return vec![Action::Input(InputEvent::Key { key: PcKey::AppSwitch })];
    }
    if tr.ctrl() || tr.meta() {
        if !combos {
            return Vec::new();
        }
        let key = match named_key(hid) {
            Some(key) => Some(ComboKey::Named { key }),
            None => text(hid, tr.shift(), false, false, tr.caps)
                .and_then(|s| s.chars().next().map(|c| ComboKey::Char { ch: c.to_string() })),
        };
        return match key {
            Some(key) => vec![Action::Input(InputEvent::Combo { mods: tr.combo_mods(), key })],
            None => Vec::new(),
        };
    }
    // Se traduce también en las teclas con nombre: así una tecla muerta en
    // espera se consume aquí y no se le pega a la letra siguiente.
    let typed = text(hid, tr.shift(), tr.alt(), tr.altgr(), tr.caps);
    if let Some(key) = named_key(hid) {
        // ´ + espacio escribe el acento solo.
        if let (PcKey::Space, Some(accent)) = (key, typed.filter(|text| !text.trim().is_empty())) {
            return vec![Action::Input(InputEvent::Text { text: accent })];
        }
        return vec![Action::Input(InputEvent::Key { key })];
    }
    match typed {
        Some(text) if !text.is_empty() && text.len() <= atic_sync::MAX_INPUT_TEXT => {
            vec![Action::Input(InputEvent::Text { text })]
        }
        _ => Vec::new(),
    }
}

/// Por qué el cursor volvió del celular, en el motivo que espera kvm.
fn return_reason(reason: CursorLeft) -> ReturnReason {
    match reason {
        CursorLeft::Local => ReturnReason::LocalUse,
        CursorLeft::Locked | CursorLeft::Denied => ReturnReason::Blocked,
        CursorLeft::Other => ReturnReason::ConnectionLost,
    }
}

/// Si con todo esto el celular puede ser un virtual ahora: la opción
/// prendida aquí, conectado, anunciando `CURSOR_IN`, con tamaño conocido
/// y los dos servicios arriba.
fn eligible(enabled: bool, connected: bool, announces: bool, size: Option<(u32, u32)>, desktop: bool, service: bool) -> bool {
    enabled && connected && announces && size.is_some() && desktop && service
}

/// Estado de un celular en el puente.
#[derive(Clone, Debug, Default)]
struct PhoneState {
    name: String,
    connected: bool,
    announces_cursor: bool,
    announces_combos: bool,
    size: Option<(u32, u32)>,
    translator: Translator,
}

impl PhoneState {
    fn announce(&mut self, features: &[String]) {
        self.announces_cursor = features.iter().any(|f| f == feature::CURSOR_IN);
        self.announces_combos = features.iter().any(|f| f == feature::KEY_COMBOS);
    }
}

/// Lo ya puesto en el servicio kvm vigente: el dispositivo y qué
/// escritorio atiende su `sink` (si el canal del celular reinicia, el
/// `sink` viejo apunta a un `Desktop` muerto y hay que reponerlo).
#[derive(Clone, PartialEq)]
struct Pushed {
    device: VirtualDevice,
    desktop: usize,
}

#[derive(Default)]
struct Bridge {
    phones: HashMap<String, PhoneState>,
    pushed: HashMap<String, Pushed>,
    /// Lo que kvm no aceptó (falta el permiso…) y cuándo: se reintenta cada
    /// [`RETRY`], no en cada tick.
    failed: HashMap<String, (VirtualDevice, Instant)>,
    /// La opción prendida aquí, tal como se leyó en el último [`refresh`]
    /// (el tick la mira sin leer archivos).
    enabled: bool,
    /// Sube con cada novedad de un celular: el tick reconcilia al tiro si
    /// cambió, o cada tanto por las dudas.
    gen: u64,
    reconciled_gen: u64,
    last_reconcile: Option<Instant>,
    /// El `Arc` del servicio kvm de la última reconciliación (0 si no
    /// había): si cambió, lo puesto hay que reponerlo todo.
    service_ptr: usize,
}

/// Cada cuánto se vuelve a intentar poner un celular que kvm no aceptó.
const RETRY: Duration = Duration::from_secs(30);

/// Una reconciliación a la vez: la piden el hilo de la ventana, el del
/// celular y el que arranca kvm, y dos juntas pondrían el mismo virtual dos
/// veces (y la segunda devuelve el cursor si ya estaba allá).
static REFRESH: Mutex<()> = Mutex::new(());

static BRIDGE: LazyLock<Mutex<Bridge>> = LazyLock::new(|| Mutex::new(Bridge::default()));

/// Anota que el celular `id` se conectó y qué anuncia.
pub fn note_connected(id: &str, features: &[String]) {
    {
        let mut bridge = BRIDGE.lock_or_recover();
        let state = bridge.phones.entry(id.to_string()).or_default();
        state.connected = true;
        state.announce(features);
        state.translator.clear();
        bridge.gen += 1;
    }
    refresh();
}

/// Anota que el celular `id` se cortó: si estaba puesto, sale del lienzo.
pub fn note_disconnected(id: &str) {
    {
        let mut bridge = BRIDGE.lock_or_recover();
        if let Some(state) = bridge.phones.get_mut(id) {
            state.connected = false;
            state.announces_cursor = false;
            state.announces_combos = false;
        }
        bridge.gen += 1;
    }
    refresh();
}

/// Anota el tamaño actual de la pantalla del celular (acaba de girar): el
/// rectángulo se ajusta conservando el lado donde está pegado.
pub fn note_display(id: &str, width: u32, height: u32) {
    if width == 0 || height == 0 {
        return;
    }
    {
        let mut bridge = BRIDGE.lock_or_recover();
        let state = bridge.phones.entry(id.to_string()).or_default();
        // El celular avisa con cada cambio de su pantalla, no solo al girar.
        if state.size == Some((width, height)) {
            return;
        }
        state.size = Some((width, height));
        bridge.gen += 1;
    }
    refresh();
}

/// El celular devolvió el cursor (lo tocó su dueño, se bloqueó…): vuelve
/// por el camino de kvm, con el motivo que corresponda. Si el cursor no
/// estaba allá, `virtual_left` no hace nada.
pub fn note_cursor_left(id: &str, reason: CursorLeft) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    crate::computers::virtual_left(peer, return_reason(reason));
}

/// Olvida un celular desvinculado del todo.
pub fn forget(id: &str) {
    {
        let mut bridge = BRIDGE.lock_or_recover();
        bridge.phones.remove(id);
        bridge.gen += 1;
    }
    refresh();
}

/// Cómo está el paso del mouse a un celular, para mostrarlo (`phone_use.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Crossing {
    /// Apagado aquí, o el celular no lo deja entrar.
    #[default]
    Off,
    /// Los dos lados listos; kvm todavía lo está poniendo.
    Starting,
    /// kvm no lo aceptó: falta un permiso de este equipo.
    Blocked,
    /// Se cruza por ese lado.
    Ready(Side),
}

/// Si el mouse ya cruza a ese celular y por dónde. Lee las preferencias del disco: fuera
/// del hilo de la ventana.
pub(crate) fn crossing(id: &str) -> Crossing {
    {
        let bridge = BRIDGE.lock_or_recover();
        let open = bridge.enabled && bridge.phones.get(id).is_some_and(|s| s.connected && s.announces_cursor);
        if !open {
            return Crossing::Off;
        }
        if bridge.failed.contains_key(id) {
            return Crossing::Blocked;
        }
        if !bridge.pushed.contains_key(id) {
            return Crossing::Starting;
        }
    }
    let (doc, this_id) = crate::computers::placing_doc();
    let this = this_rect(&doc, &this_id);
    Crossing::Ready(crate::computers::phone_rects().get(id).map_or(Side::Right, |rect| side_of(&this, rect)))
}

/// Pone el celular pegado a ese lado de este equipo, sin pasar por el lienzo de
/// Computadores. `false` si ahí ya hay otro equipo (o no se conoce su pantalla).
pub(crate) fn place(id: &str, side: Side) -> bool {
    let Some((w, h)) = known_size(id) else { return false };
    let (doc, this_id) = crate::computers::placing_doc();
    let rects = crate::computers::phone_rects();
    let avoid: Vec<DeviceRect> = doc.devices.iter().chain(rects.values()).cloned().collect();
    let rect = beside(&this_rect(&doc, &this_id), id, (f64::from(w), f64::from(h)), side);
    if overlaps(&rect, &avoid) {
        return false;
    }
    crate::computers::set_phone_rect(id, rect);
    true
}

/// El tamaño conocido del celular, si llegó alguno.
pub(crate) fn known_size(id: &str) -> Option<(u32, u32)> {
    BRIDGE.lock_or_recover().phones.get(id).and_then(|state| state.size)
}

/// Si el celular consta conectado en el puente.
pub(crate) fn is_connected(id: &str) -> bool {
    BRIDGE.lock_or_recover().phones.get(id).is_some_and(|state| state.connected)
}

/// El tick de la pill: refresca la distribución del teclado (solo con la
/// opción prendida) y reconcilia si hubo novedades o pasó un rato. Corre
/// en el hilo de la ventana, que en Mac es el principal que pide TIS.
pub fn tick() {
    let due = {
        let bridge = BRIDGE.lock_or_recover();
        bridge.gen != bridge.reconciled_gen
            || (bridge.enabled && bridge.last_reconcile.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)))
    };
    if !due {
        return;
    }
    crate::platform::keytext::refresh_layout();
    refresh();
}

/// Pone el servicio kvm al día con lo que el estado pide. Se puede llamar
/// seguido y desde cualquier hilo: sin cambios, no toca nada.
///
/// Los dos servicios (`phone::RUNNING` y `computers::RUNNING`) jamás se
/// tienen tomados a la vez: primero se copia el `Arc` del escritorio,
/// después el del servicio kvm, y cada copia se suelta antes de pedir la
/// otra. Con las dos copias en la mano ya no hace falta ningún candado de
/// ellos.
pub fn refresh() {
    let _one = REFRESH.lock_or_recover();
    // 1. El lado del celular: escritorio, opción y nombres, sin tocar kvm.
    let desktop = crate::phone::desktop_handle();
    let enabled = crate::phone::cursor_enabled();
    {
        let mut bridge = BRIDGE.lock_or_recover();
        bridge.enabled = enabled;
    }
    let paired: Vec<(String, String)> = if enabled { crate::phone::paired_phones() } else { Vec::new() };
    if desktop.is_none() || paired.is_empty() {
        // Sin canal no hay celular que poner: se quita lo puesto si kvm
        // está arriba (abajo se pide su copia recién ahí).
        let mut service_ptr = 0;
        if let Some((service, runtime)) = crate::computers::service_handle() {
            let _enter = runtime.enter();
            remove_unwanted(&service, &[]);
            service_ptr = Arc::as_ptr(&service).cast::<u8>() as usize;
        }
        mark_reconciled(service_ptr);
        return;
    }
    let desktop = desktop.expect("recién mirado");
    let desktop_ptr = Arc::as_ptr(&desktop).cast::<u8>() as usize;

    // 2. Nombres de los vinculados y lo que anuncian ahora, en el estado
    // propio: el celular prende y apaga su opción con la sesión abierta, sin
    // volver a conectarse.
    let announced: Vec<Vec<String>> = paired.iter().map(|(id, _)| desktop.phone_features(id)).collect();
    {
        let mut bridge = BRIDGE.lock_or_recover();
        for ((id, name), features) in paired.iter().zip(&announced) {
            let state = bridge.phones.entry(id.clone()).or_default();
            state.name = name.clone();
            if state.connected {
                state.announce(features);
            }
        }
    }

    // 3. El lado de kvm: el servicio y el documento, sin el escritorio.
    let service = crate::computers::service_handle();
    let Some((service, runtime)) = service else {
        // Todavía no arrancó: si algún celular ya está en condiciones (le
        // falta solo el servicio), que arranque por el celular. Sin la
        // opción o en pausa, `ensure_started_for_phone` no hace nada.
        let wants = {
            let bridge = BRIDGE.lock_or_recover();
            paired.iter().any(|(id, _)| {
                bridge.phones.get(id).is_some_and(|state| state.connected && state.announces_cursor && state.size.is_some())
            })
        };
        if wants {
            crate::computers::ensure_started_for_phone();
        }
        mark_reconciled(0);
        return;
    };
    let service_ptr = Arc::as_ptr(&service).cast::<u8>() as usize;
    let (doc, this_id) = crate::computers::placing_doc();

    // 4. Lo deseado y su aplicación, con las copias ya sueltas de todo lo
    // demás. Solo queda el estado propio.
    let stored = crate::computers::phone_rects();
    let mut desired: Vec<(String, VirtualDevice, Option<DeviceRect>)> = Vec::new();
    let mut placed: Vec<DeviceRect> = doc.devices.clone();
    {
        let bridge = BRIDGE.lock_or_recover();
        for (id, _name) in &paired {
            let Some(state) = bridge.phones.get(id) else { continue };
            if !eligible(enabled, state.connected, state.announces_cursor, state.size, true, true) {
                continue;
            }
            let (w, h) = state.size.expect("recién mirado");
            let size = (f64::from(w), f64::from(h));
            let rect = effective_rect(stored.get(id), &doc, &this_id, id, size, &placed);
            placed.push(rect.clone());
            let save = (stored.get(id) != Some(&rect)).then(|| rect.clone());
            desired.push((
                id.clone(),
                VirtualDevice { name: state.name.clone(), rect, size },
                save,
            ));
        }
    }
    // Si el servicio es otro que el de la vez anterior, lo puesto se
    // repone entero (el nuevo parte sin virtuales).
    {
        let mut bridge = BRIDGE.lock_or_recover();
        if bridge.service_ptr != service_ptr {
            bridge.pushed.clear();
            bridge.failed.clear();
            bridge.service_ptr = service_ptr;
        }
    }
    for (id, _, save) in &desired {
        if let Some(rect) = save {
            crate::computers::store_phone_rect(id, rect);
        }
    }
    let wanted_ids: Vec<String> = desired.iter().map(|(id, _, _)| id.clone()).collect();
    let _enter = runtime.enter();
    remove_unwanted(&service, &wanted_ids);
    for (id, device, _) in &desired {
        let Ok(peer) = id.parse::<EndpointId>() else { continue };
        let skip = {
            let bridge = BRIDGE.lock_or_recover();
            bridge.pushed.get(id).is_some_and(|pushed| pushed.device == *device && pushed.desktop == desktop_ptr)
                || bridge.failed.get(id).is_some_and(|(failed, at)| failed == device && at.elapsed() < RETRY)
        };
        if skip {
            continue;
        }
        let sink = sink_for(desktop.clone(), id.clone());
        match service.set_virtual(peer, Some(device.clone()), Some(sink)) {
            Ok(()) => {
                let mut bridge = BRIDGE.lock_or_recover();
                bridge.failed.remove(id);
                bridge.pushed.insert(id.clone(), Pushed { device: device.clone(), desktop: desktop_ptr });
            }
            Err(error) => {
                tracing::warn!(%error, equipo = %id, "celular: no se pudo poner en el lienzo");
                BRIDGE.lock_or_recover().failed.insert(id.clone(), (device.clone(), Instant::now()));
                crate::computers::notice_permission();
            }
        }
    }
    mark_reconciled(service_ptr);
}

/// Quita del servicio todo virtual que ya no está en `wanted`.
fn remove_unwanted(service: &Arc<atic_kvm::Service>, wanted: &[String]) {
    let stale: Vec<String> = {
        let bridge = BRIDGE.lock_or_recover();
        bridge.pushed.keys().filter(|id| !wanted.contains(id)).cloned().collect()
    };
    for id in stale {
        if let Ok(peer) = id.parse::<EndpointId>() {
            let _ = service.set_virtual(peer, None, None);
        }
        BRIDGE.lock_or_recover().pushed.remove(&id);
    }
}

fn mark_reconciled(service_ptr: usize) {
    let mut bridge = BRIDGE.lock_or_recover();
    bridge.reconciled_gen = bridge.gen;
    bridge.last_reconcile = Some(Instant::now());
    if bridge.service_ptr != service_ptr {
        bridge.service_ptr = service_ptr;
        if service_ptr == 0 {
            bridge.pushed.clear();
        }
    }
}

/// El `sink` de un celular: traduce y manda por el escritorio, sin
/// bloquear (un envío por el canal de avisos y nada más). Se llama sin
/// candados de kvm tomados; aquí solo se toma el estado propio el tiempo
/// de traducir, y se suelta antes de mandar.
fn sink_for(desktop: Arc<Desktop>, device_id: String) -> Arc<dyn Fn(VirtualInput) + Send + Sync> {
    Arc::new(move |input: VirtualInput| {
        let entering = matches!(input, VirtualInput::Enter { .. });
        let actions = {
            let mut bridge = BRIDGE.lock_or_recover();
            let Some(state) = bridge.phones.get_mut(&device_id) else { return };
            if entering {
                // La cuenta parte desde el Bloq Mayús real de este PC.
                state.translator.caps = crate::platform::keytext::caps_on();
            }
            let combos = state.announces_combos;
            translate(input, &mut state.translator, combos, &|hid, shift, alt, altgr, caps| {
                crate::platform::keytext::text_for(hid, shift, alt, altgr, caps)
            })
        };
        for action in actions {
            match action {
                Action::Enter { x, y } => {
                    if !desktop.cursor_enter(&device_id, x, y) {
                        // Allá lo apagaron recién: sin esto el cursor quedaría
                        // escondido aquí. En otro hilo, porque este es el de kvm.
                        let id = device_id.clone();
                        std::thread::spawn(move || note_cursor_left(&id, CursorLeft::Denied));
                    }
                }
                Action::Leave => {
                    desktop.cursor_leave(&device_id);
                    crate::platform::keytext::reset_dead();
                }
                Action::Input(event) => {
                    desktop.cursor_input(&device_id, event);
                }
            }
        }
        if entering {
            crate::platform::keytext::reset_dead();
        }
    })
}

/// El rectángulo del celular en el lienzo: el guardado, ajustado si el
/// celular giró (mismas proporciones nuevas, conservando el lado donde
/// estaba pegado); si nunca se guardó, el de [`default_phone_rect`].
/// `rot` queda siempre en 0: el rectángulo ya va orientado como está
/// girada la pantalla, y así las fracciones de entrada calzan con el
/// tamaño sin reorientar nada.
pub(crate) fn effective_rect(
    stored: Option<&DeviceRect>,
    doc: &Layout3,
    this_id: &str,
    phone_id: &str,
    size: (f64, f64),
    avoid: &[DeviceRect],
) -> DeviceRect {
    let Some(stored) = stored else {
        return default_phone_rect(doc, this_id, phone_id, size, avoid);
    };
    let mut rect = stored.clone();
    rect.id = phone_id.to_string();
    rect.rot = 0;
    if size.0 <= 0.0 || size.1 <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
        return rect;
    }
    let stored_aspect = rect.w / rect.h;
    let aspect = size.0 / size.1;
    if (stored_aspect - aspect).abs() <= aspect * 0.02 {
        return rect;
    }
    // Giró: el lado largo conserva su largo y el borde que mira a este
    // equipo queda donde estaba.
    let (w, h) = proportional(size, rect.w.max(rect.h));
    let this = doc
        .devices
        .iter()
        .find(|d| d.id == this_id)
        .cloned()
        .unwrap_or(DeviceRect { id: this_id.to_string(), x: 0.0, y: 0.0, w: 1920.0, h: 1080.0, rot: 0 });
    let anchor = side_of(&this, &rect);
    let gap = match anchor {
        Side::Right => (rect.x - (this.x + this.w)).max(0.0),
        Side::Left => (this.x - (rect.x + rect.w)).max(0.0),
        Side::Bottom => (rect.y - (this.y + this.h)).max(0.0),
        Side::Top => (this.y - (rect.y + rect.h)).max(0.0),
    };
    let cx = rect.x + rect.w / 2.0;
    let cy = rect.y + rect.h / 2.0;
    let (x, y) = match anchor {
        Side::Right => (this.x + this.w + gap, cy - h / 2.0),
        Side::Left => (this.x - gap - w, cy - h / 2.0),
        Side::Bottom => (cx - w / 2.0, this.y + this.h + gap),
        Side::Top => (cx - w / 2.0, this.y - gap - h),
    };
    DeviceRect { id: phone_id.to_string(), x, y, w, h, rot: 0 }
}

/// El rectángulo por defecto de un celular nuevo en el lienzo: el lado
/// largo mide la mitad del alto de la pantalla de ESTE equipo, con la
/// proporción del celular, pegado a la derecha; si ese lado está ocupado,
/// el primer lado libre de este equipo (izquierda, abajo, arriba).
pub(crate) fn default_phone_rect(doc: &Layout3, this_id: &str, phone_id: &str, size: (f64, f64), avoid: &[DeviceRect]) -> DeviceRect {
    let this = this_rect(doc, this_id);
    for side in [Side::Right, Side::Left, Side::Bottom, Side::Top] {
        let rect = beside(&this, phone_id, size, side);
        if !overlaps(&rect, avoid) {
            return rect;
        }
    }
    // Los cuatro lados ocupados: a la derecha, bajo el más bajo de los
    // que ya están (nunca encimado: no se cruzaría a él).
    let mut rect = beside(&this, phone_id, size, Side::Right);
    rect.y = avoid.iter().map(|d| d.y + d.h).fold(f64::MIN, f64::max).max(this.y + this.h);
    rect
}

/// Este equipo en el documento; sin él, una pantalla común en el origen.
fn this_rect(doc: &Layout3, this_id: &str) -> DeviceRect {
    doc.devices
        .iter()
        .find(|d| d.id == this_id)
        .cloned()
        .unwrap_or(DeviceRect { id: this_id.to_string(), x: 0.0, y: 0.0, w: 1920.0, h: 1080.0, rot: 0 })
}

/// Un celular de pantalla `size` pegado a ese lado de `this`, centrado: su lado largo
/// mide la mitad del alto de este equipo.
fn beside(this: &DeviceRect, phone_id: &str, size: (f64, f64), side: Side) -> DeviceRect {
    let long = if this.h > 0.0 { this.h * 0.5 } else { 540.0 };
    let (w, h) = proportional(size, long);
    let (x, y) = match side {
        Side::Right => (this.x + this.w, this.y + this.h / 2.0 - h / 2.0),
        Side::Left => (this.x - w, this.y + this.h / 2.0 - h / 2.0),
        Side::Bottom => (this.x + this.w / 2.0 - w / 2.0, this.y + this.h),
        Side::Top => (this.x + this.w / 2.0 - w / 2.0, this.y - h),
    };
    DeviceRect { id: phone_id.to_string(), x, y, w, h, rot: 0 }
}

/// Si `rect` queda encima de otro equipo (el mismo no cuenta).
fn overlaps(rect: &DeviceRect, avoid: &[DeviceRect]) -> bool {
    avoid.iter().filter(|d| d.id != rect.id).any(|d| {
        rect.x < d.x + d.w - 0.5 && d.x < rect.x + rect.w - 0.5 && rect.y < d.y + d.h - 0.5 && d.y < rect.y + rect.h - 0.5
    })
}

/// `(w, h)` con la proporción de `size` y el lado largo en `long`.
fn proportional(size: (f64, f64), long: f64) -> (f64, f64) {
    let (w, h) = if size.0 > 0.0 && size.1 > 0.0 { size } else { (1080.0, 2400.0) };
    if w >= h {
        (long, long * h / w)
    } else {
        (long * w / h, long)
    }
}

/// De qué lado de `this` está `other` (por los centros, como `to_side`).
fn side_of(this: &DeviceRect, other: &DeviceRect) -> Side {
    let dx = (other.x + other.w / 2.0) - (this.x + this.w / 2.0);
    let dy = (other.y + other.h / 2.0) - (this.y + this.h / 2.0);
    if dx.abs() >= dy.abs() {
        if dx >= 0.0 { Side::Right } else { Side::Left }
    } else if dy >= 0.0 {
        Side::Bottom
    } else {
        Side::Top
    }
}

/// El documento del lienzo más los rectángulos de los celulares vinculados
/// (con la opción prendida), sin tocar el documento compartido: el
/// resultado es una copia local para dibujar y arrastrar. Lo usa
/// `computers::canvas_doc`.
pub(crate) fn merged_doc(base: &Layout3, _this_id: &str, phones: &[(String, DeviceRect)]) -> Layout3 {
    let mut doc = base.clone();
    for (id, rect) in phones {
        if !doc.devices.iter().any(|d| d.id == *id) {
            let mut rect = rect.clone();
            rect.id = id.clone();
            doc.devices.push(rect);
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell_text(hid: u16, shift: bool, _alt: bool, _altgr: bool, caps: bool) -> Option<String> {
        // Stub: la «a» de la fila de letras (HID 0x04), «n» (0x11) y la
        // muerta de ejemplo (0x34, sin texto la primera… aquí siempre hay).
        let base = match hid {
            0x04 => 'a',
            0x11 => 'n',
            _ => return None,
        };
        Some(if shift || caps { base.to_ascii_uppercase().to_string() } else { base.to_string() })
    }

    fn no_text(_hid: u16, _s: bool, _a: bool, _g: bool, _c: bool) -> Option<String> {
        None
    }

    #[test]
    fn el_puntero_y_los_botones_se_traducen() {
        let mut tr = Translator::default();
        assert_eq!(
            translate(VirtualInput::Enter { x: 0.25, y: 0.75 }, &mut tr, false, &cell_text),
            vec![Action::Enter { x: 0.25, y: 0.75 }]
        );
        assert_eq!(
            translate(VirtualInput::PointerTo { x: 0.5, y: 0.1 }, &mut tr, false, &cell_text),
            vec![Action::Input(InputEvent::PointerTo { x: 0.5, y: 0.1 })]
        );
        for (button, expected) in [
            (KvmButton::Left, MouseButton::Left),
            (KvmButton::Right, MouseButton::Right),
            (KvmButton::Middle, MouseButton::Middle),
        ] {
            assert_eq!(
                translate(VirtualInput::Button { button, down: true }, &mut tr, false, &no_text),
                vec![Action::Input(InputEvent::Button { button: expected, down: true })]
            );
        }
        // «Atrás» baja como Escape (el «atrás» del celular) y no vuelve
        // nada al soltar; «adelante» no existe allá.
        assert_eq!(
            translate(VirtualInput::Button { button: KvmButton::Back, down: true }, &mut tr, false, &no_text),
            vec![Action::Input(InputEvent::Key { key: PcKey::Escape })]
        );
        assert!(translate(VirtualInput::Button { button: KvmButton::Back, down: false }, &mut tr, false, &no_text).is_empty());
        assert!(translate(VirtualInput::Button { button: KvmButton::Forward, down: true }, &mut tr, false, &no_text).is_empty());
        assert_eq!(translate(VirtualInput::Leave, &mut tr, false, &no_text), vec![Action::Leave]);
    }

    #[test]
    fn la_rueda_invierte_el_signo_vertical() {
        let mut tr = Translator::default();
        // kvm: dy positivo = hacia adelante (la página sube). El celular:
        // dy positivo baja por la página. Horizontal no cambia.
        assert_eq!(
            translate(VirtualInput::Wheel { dx: 1.0, dy: 2.0 }, &mut tr, false, &no_text),
            vec![Action::Input(InputEvent::Scroll { dx: 1.0, dy: -2.0 })]
        );
        assert!(translate(VirtualInput::Wheel { dx: 0.0, dy: 0.0 }, &mut tr, false, &no_text).is_empty());
    }

    #[test]
    fn el_texto_va_con_mayus_y_se_repite_al_mantener() {
        let mut tr = Translator::default();
        // a suelta: texto.
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x04, down: true }, &mut tr, false, &cell_text),
            vec![Action::Input(InputEvent::Text { text: "a".into() })]
        );
        // La repetición (otro `down` sin soltar) vuelve a teclear.
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x04, down: true }, &mut tr, false, &cell_text),
            vec![Action::Input(InputEvent::Text { text: "a".into() })]
        );
        // Soltar no manda nada.
        assert!(translate(VirtualInput::Key { hid: 0x04, down: false }, &mut tr, false, &cell_text).is_empty());
        // Mayús: el modificador no viaja solo y la letra sale mayúscula.
        assert!(translate(VirtualInput::Key { hid: 0xE1, down: true }, &mut tr, false, &cell_text).is_empty());
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x04, down: true }, &mut tr, false, &cell_text),
            vec![Action::Input(InputEvent::Text { text: "A".into() })]
        );
        assert!(translate(VirtualInput::Key { hid: 0xE1, down: false }, &mut tr, false, &cell_text).is_empty());
        // Bloq Mayús: una pulsación (con su repetición) prende una vez.
        assert!(translate(VirtualInput::Key { hid: keys::CAPS_LOCK, down: true }, &mut tr, false, &cell_text).is_empty());
        assert!(translate(VirtualInput::Key { hid: keys::CAPS_LOCK, down: true }, &mut tr, false, &cell_text).is_empty());
        assert!(translate(VirtualInput::Key { hid: keys::CAPS_LOCK, down: false }, &mut tr, false, &cell_text).is_empty());
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x04, down: true }, &mut tr, false, &cell_text),
            vec![Action::Input(InputEvent::Text { text: "A".into() })]
        );
        // Salir limpia lo apretado: la «a» siguiente no arrastra Mayús.
        assert!(translate(VirtualInput::Key { hid: 0xE1, down: true }, &mut tr, false, &cell_text).is_empty());
        let _ = translate(VirtualInput::Leave, &mut tr, false, &cell_text);
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x04, down: true }, &mut tr, false, &cell_text),
            vec![Action::Input(InputEvent::Text { text: "A".into() })],
            "Bloq Mayús sigue prendido tras salir; Mayús no"
        );
    }

    #[test]
    fn las_teclas_con_nombre_van_como_pc_key() {
        let mut tr = Translator::default();
        for (hid, key) in [
            (0x28, PcKey::Enter),
            (0x29, PcKey::Escape),
            (0x2A, PcKey::Backspace),
            (0x2B, PcKey::Tab),
            (0x4F, PcKey::Right),
            (0x50, PcKey::Left),
            (0x52, PcKey::Up),
            (0x4A, PcKey::Home),
            (0x4C, PcKey::Delete),
        ] {
            assert_eq!(
                translate(VirtualInput::Key { hid, down: true }, &mut tr, false, &no_text),
                vec![Action::Input(InputEvent::Key { key })],
                "HID {hid:#x}"
            );
            assert!(translate(VirtualInput::Key { hid, down: false }, &mut tr, false, &no_text).is_empty());
        }
        // Alt+Tab: el cambio de app.
        let _ = translate(VirtualInput::Key { hid: keys::LEFT_ALT, down: true }, &mut tr, false, &no_text);
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x2B, down: true }, &mut tr, false, &no_text),
            vec![Action::Input(InputEvent::Key { key: PcKey::AppSwitch })]
        );
    }

    #[test]
    fn ctrl_y_cmd_solo_salen_como_combo_si_el_celular_lo_anuncia() {
        let mut tr = Translator::default();
        let _ = translate(VirtualInput::Key { hid: keys::LEFT_CTRL, down: true }, &mut tr, false, &cell_text);
        // Sin KEY_COMBOS, Ctrl+C no sale (el celular viejo cortaría la sesión).
        assert!(translate(VirtualInput::Key { hid: 0x06, down: true }, &mut tr, false, &cell_text).is_empty());
        assert!(translate(VirtualInput::Key { hid: 0x06, down: false }, &mut tr, false, &cell_text).is_empty());
        // Con KEY_COMBOS: Combo con el carácter base («c»: el stub solo
        // conoce la «a», 0x04, así que se usa esa).
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x04, down: true }, &mut tr, true, &cell_text),
            vec![Action::Input(InputEvent::Combo {
                mods: vec![KeyModifier::Ctrl],
                key: ComboKey::Char { ch: "a".into() },
            })]
        );
        // Ctrl+Enter: tecla con nombre dentro del Combo.
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x28, down: true }, &mut tr, true, &cell_text),
            vec![Action::Input(InputEvent::Combo {
                mods: vec![KeyModifier::Ctrl],
                key: ComboKey::Named { key: PcKey::Enter },
            })]
        );
        let _ = translate(VirtualInput::Key { hid: keys::LEFT_CTRL, down: false }, &mut tr, true, &cell_text);
        // Cmd en Mac es el Meta del HID: va como el modificador principal.
        let _ = translate(VirtualInput::Key { hid: keys::LEFT_META, down: true }, &mut tr, true, &cell_text);
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x04, down: true }, &mut tr, true, &cell_text),
            vec![Action::Input(InputEvent::Combo {
                mods: vec![META],
                key: ComboKey::Char { ch: "a".into() },
            })]
        );
    }

    #[test]
    fn la_tecla_muerta_se_consume_con_las_teclas_con_nombre() {
        let mut tr = Translator::default();
        let seen = std::cell::RefCell::new(Vec::new());
        let accent = |hid: u16, _: bool, _: bool, _: bool, _: bool| {
            seen.borrow_mut().push(hid);
            (hid == 0x2C).then(|| "´".to_string())
        };
        // ´ + espacio: el acento solo.
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x2C, down: true }, &mut tr, false, &accent),
            vec![Action::Input(InputEvent::Text { text: "´".into() })]
        );
        // Enter sigue siendo Enter, pero pasa por la traducción (bota la muerta).
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x58, down: true }, &mut tr, false, &accent),
            vec![Action::Input(InputEvent::Key { key: PcKey::Enter })]
        );
        assert_eq!(*seen.borrow(), vec![0x2C, 0x58]);
        // Un espacio sin muerta es la tecla de siempre.
        let space = |_: u16, _: bool, _: bool, _: bool, _: bool| Some(" ".to_string());
        assert_eq!(
            translate(VirtualInput::Key { hid: 0x2C, down: true }, &mut tr, false, &space),
            vec![Action::Input(InputEvent::Key { key: PcKey::Space })]
        );
    }

    #[test]
    fn el_celular_prende_y_apaga_su_opcion_sin_reconectar() {
        let mut state = PhoneState { connected: true, ..Default::default() };
        state.announce(&[feature::CURSOR_IN.to_string(), feature::KEY_COMBOS.to_string()]);
        assert!(state.announces_cursor && state.announces_combos);
        state.announce(&[feature::KEY_COMBOS.to_string()]);
        assert!(!state.announces_cursor && state.announces_combos);
    }

    #[test]
    fn las_condiciones_para_ser_virtual() {
        let size = Some((1080, 2400));
        assert!(eligible(true, true, true, size, true, true));
        assert!(!eligible(false, true, true, size, true, true), "opción apagada aquí");
        assert!(!eligible(true, false, true, size, true, true), "sin conexión");
        assert!(!eligible(true, true, false, size, true, true), "sin CURSOR_IN");
        assert!(!eligible(true, true, true, None, true, true), "sin tamaño");
        assert!(!eligible(true, true, true, size, false, true), "sin canal del celular");
        assert!(!eligible(true, true, true, size, true, false), "sin servicio kvm");
    }

    #[test]
    fn el_motivo_de_vuelta_se_traduce() {
        assert_eq!(return_reason(CursorLeft::Local), ReturnReason::LocalUse);
        assert_eq!(return_reason(CursorLeft::Locked), ReturnReason::Blocked);
        assert_eq!(return_reason(CursorLeft::Denied), ReturnReason::Blocked);
        assert_eq!(return_reason(CursorLeft::Other), ReturnReason::ConnectionLost);
    }

    fn dev(id: &str, x: f64, y: f64, w: f64, h: f64) -> DeviceRect {
        DeviceRect { id: id.to_string(), x, y, w, h, rot: 0 }
    }

    #[test]
    fn el_rectangulo_por_defecto_va_a_la_derecha_con_la_mitad_del_alto() {
        // Este PC de 1000×800: el lado largo del celular = 400.
        let doc = Layout3 { rev: 0, devices: vec![dev("yo", 0., 0., 1000., 800.)] };
        let rect = default_phone_rect(&doc, "yo", "cel", (1080., 2400.), &doc.devices);
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (1000., 200., 180., 400.));
        assert_eq!(rect.rot, 0);
        // Apaisado: el lado largo es el ancho.
        let rect = default_phone_rect(&doc, "yo", "cel", (2400., 1080.), &doc.devices);
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (1000., 310., 400., 180.));
    }

    #[test]
    fn el_rectangulo_por_defecto_busca_el_primer_lado_libre() {
        let doc = Layout3 { rev: 0, devices: vec![dev("yo", 0., 0., 1000., 800.), dev("otro", 1000., 200., 180., 400.)] };
        let rect = default_phone_rect(&doc, "yo", "cel", (1080., 2400.), &doc.devices);
        // La derecha está ocupada: va a la izquierda, centrada en el borde.
        assert_eq!((rect.x, rect.y), (-180., 200.));
    }

    #[test]
    fn al_girar_se_conserva_el_lado_y_el_largo() {
        let doc = Layout3 { rev: 0, devices: vec![dev("yo", 0., 0., 1000., 800.)] };
        let stored = dev("cel", 1000., 200., 180., 400.);
        // El celular gira a apaisado: 400×180 a la derecha, mismo centro vertical.
        let rect = effective_rect(Some(&stored), &doc, "yo", "cel", (2400., 1080.), &doc.devices);
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (1000., 310., 400., 180.));
        // Sin girar, el guardado queda tal cual.
        let same = effective_rect(Some(&stored), &doc, "yo", "cel", (1080., 2400.), &doc.devices);
        assert_eq!(same, stored);
        // Sin guardado, el por defecto.
        let fresh = effective_rect(None, &doc, "yo", "cel", (1080., 2400.), &doc.devices);
        assert_eq!((fresh.x, fresh.y), (1000., 200.));
    }

    #[test]
    fn el_documento_compartido_no_queda_con_el_celular() {
        // La copia del lienzo trae al celular; el documento base no cambia.
        let base = Layout3 { rev: 3, devices: vec![dev("yo", 0., 0., 1000., 800.), dev("otro", 1000., 0., 1000., 800.)] };
        let phones = vec![("cel".to_string(), dev("cel", -180., 200., 180., 400.))];
        let merged = merged_doc(&base, "yo", &phones);
        assert!(merged.devices.iter().any(|d| d.id == "cel"));
        assert!(!base.devices.iter().any(|d| d.id == "cel"));
        assert_eq!(base.devices.len(), 2);
        // Y al serializar (lo que viaja a otros equipos), el celular no va.
        let json = serde_json::to_string(&base).unwrap();
        assert!(!json.contains("cel"), "{json}");
    }
}
