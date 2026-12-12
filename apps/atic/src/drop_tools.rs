//! Lo que se suelta sobre la pill o el notch: una hoja con lo que se puede hacer con
//! esos archivos (mandarlos al teléfono o a otro equipo, editarlos, transcribirlos,
//! adjuntarlos al chat) y, debajo, «Convertir a» con los formatos que `convert` ofrece.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    actions, div, prelude::*, px, size, App, Bounds, Context, EventEmitter, FocusHandle, Focusable, FontWeight, KeyBinding,
    SharedString, Window, WindowBounds, WindowKind, WindowOptions,
};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use crate::convert::{self, TargetFormat};
use crate::i18n::{t, tf};
use crate::kit::chrome;
use crate::settings::{hsla, MUTED, TEXT};

const TOP_H: f32 = 40.0;
const WINDOW_W: f32 = 480.0;

const VIDEO: [&str; 5] = ["mp4", "mov", "m4v", "mkv", "webm"];
const IMAGE: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropAction {
    Phone,
    Peer { id: String, name: String },
    EditVideo,
    EditImage,
    Transcribe,
    AttachToCode,
}

fn has_ext(path: &Path, list: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| list.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Qué se puede hacer con estos archivos. `peers` son `(id, nombre)` de los equipos conectados.
pub fn actions_for(paths: &[PathBuf], phone_ok: bool, peers: &[(String, String)]) -> Vec<DropAction> {
    if paths.is_empty() {
        return Vec::new();
    }
    let mut actions = Vec::new();
    if phone_ok {
        actions.push(DropAction::Phone);
    }
    actions.extend(peers.iter().map(|(id, name)| DropAction::Peer { id: id.clone(), name: name.clone() }));
    if let [only] = paths {
        if has_ext(only, &VIDEO) {
            actions.push(DropAction::EditVideo);
        }
        if has_ext(only, &IMAGE) {
            actions.push(DropAction::EditImage);
        }
    }
    if paths.iter().all(|p| crate::meetings::is_audio_file(p)) {
        actions.push(DropAction::Transcribe);
    }
    actions.push(DropAction::AttachToCode);
    actions
}

impl DropAction {
    fn icon(&self) -> &'static str {
        match self {
            Self::Phone => "icons/smartphone.svg",
            Self::Peer { .. } => "icons/monitor.svg",
            Self::EditVideo => "icons/video.svg",
            Self::EditImage => "icons/image.svg",
            Self::Transcribe => "icons/mic.svg",
            Self::AttachToCode => "icons/file.svg",
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Phone => t("pill.drop.phone").into(),
            Self::Peer { name, .. } => tf("pill.drop.peer", &[("name", name)]),
            Self::EditVideo => t("pill.drop.editVideo").into(),
            Self::EditImage => t("pill.drop.editImage").into(),
            Self::Transcribe => t("pill.drop.transcribe").into(),
            Self::AttachToCode => t("pill.drop.attach").into(),
        }
    }
}

/// Cómo adjuntar al chat del notch: lo pone quien abre la hoja, que conoce el panel.
pub type AttachFn = Rc<dyn Fn(Vec<PathBuf>, &mut App)>;

fn run(action: &DropAction, paths: Vec<PathBuf>, attach: &AttachFn, cx: &mut App) {
    match action {
        DropAction::Phone => {
            let sent = paths.into_iter().filter(|p| p.is_file()).fold(0, |n, path| n + usize::from(crate::phone::send_file(path)));
            let key = if sent > 0 { "pill.phoneSetup.sending" } else { "pill.phoneSetup.sendNoPhone" };
            crate::platform::tray_icon::notify("Atic", t(key), sent == 0, None);
        }
        DropAction::Peer { id, .. } => {
            crate::computers::send_files(id, paths);
        }
        DropAction::EditVideo => {
            if let Some(path) = paths.into_iter().next() {
                crate::recording_editor::open(path, cx);
            }
        }
        // No hay editor de imágenes para archivos sueltos: se abre en la app del sistema.
        DropAction::EditImage => {
            if let Some(path) = paths.first() {
                let _ = crate::paths::open(path);
            }
        }
        DropAction::Transcribe => crate::meetings::import_audio(paths, cx),
        DropAction::AttachToCode => attach(paths, cx),
    }
}

/// Abre la hoja con lo que se puede hacer con `paths`. Sin acciones ni conversiones, no abre nada.
pub fn open(paths: Vec<PathBuf>, attach: AttachFn, cx: &mut App) {
    let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
    if paths.is_empty() {
        return;
    }
    let peers: Vec<(String, String)> =
        crate::computers::status().peers.into_iter().filter(|p| p.connected).map(|p| (p.id, p.name)).collect();
    let actions = actions_for(&paths, crate::phone::can_send_files(), &peers);
    let targets = convert::available_targets(&paths);

    let rows = 1 + usize::from(!targets.is_empty());
    let height = TOP_H + 150.0 + 70.0 * rows as f32;
    let options = WindowOptions {
        titlebar: Some(chrome::titlebar(t("pill.drop.windowTitle"), TOP_H)),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(WINDOW_W), px(height)), cx))),
        focus: crate::win::FOCUS_ON_OPEN,
        show: true,
        kind: WindowKind::Normal,
        is_resizable: false,
        is_minimizable: false,
        // Sin el tope de 30 fps de GPUI 0.3 para ventanas inactivas (ver main.rs).
        inactive_frame_interval: None,
        ..Default::default()
    };
    let opened = cx.open_window_sync(options, |window, cx| {
        chrome::setup(window);
        cx.new(|_| DropSheet { paths, actions, targets, attach, backdrop: None })
    });
    match opened {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
        }
        Err(error) => tracing::warn!(%error, "soltar archivos: no se pudo abrir la hoja"),
    }
}


actions!(drop_panel, [Dismiss]);

const KEY_CONTEXT: &str = "DropPanel";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", Dismiss, Some(KEY_CONTEXT))]);
}

pub enum DropPanelEvent {
    Close,
}

enum Mode {
    /// Archivos encima del notch, sin soltar: «suelta aquí».
    Hover { count: usize },
    /// Ya soltados: lo que se puede hacer con ellos.
    Options,
}

/// El contenido del notch para archivos: primero la invitación a soltar y, al soltar, las
/// opciones en el mismo lugar (la pill solo cambia de alto).
pub struct DropPanel {
    focus: FocusHandle,
    mode: Mode,
    paths: Vec<PathBuf>,
    actions: Vec<DropAction>,
    targets: Vec<TargetFormat>,
    attach: Option<AttachFn>,
    pub width: f32,
    pub max_height: Option<f32>,
}

impl EventEmitter<DropPanelEvent> for DropPanel {}

impl Focusable for DropPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

const HEAD_H: f32 = 44.0;
const ACTION_H: f32 = 40.0;
const GAP: f32 = 8.0;
const PAD: f32 = 16.0;
const HOVER_BODY_H: f32 = 92.0;

impl DropPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            mode: Mode::Hover { count: 0 },
            paths: Vec::new(),
            actions: Vec::new(),
            targets: Vec::new(),
            attach: None,
            width: crate::CUSTOMIZE_W,
            max_height: None,
        }
    }

    /// Archivos encima del notch: muestra la invitación a soltar.
    pub fn show_hover(&mut self, count: usize, cx: &mut Context<Self>) {
        if !matches!(self.mode, Mode::Hover { count: shown } if shown == count) {
            self.mode = Mode::Hover { count };
            cx.notify();
        }
    }

    pub fn is_hover(&self) -> bool {
        matches!(self.mode, Mode::Hover { .. })
    }

    /// Archivos soltados: arma las acciones y los formatos. Devuelve si hay algo que mostrar.
    pub fn show_options(&mut self, paths: Vec<PathBuf>, attach: AttachFn, cx: &mut Context<Self>) -> bool {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
        if paths.is_empty() {
            return false;
        }
        let peers: Vec<(String, String)> =
            crate::computers::status().peers.into_iter().filter(|p| p.connected).map(|p| (p.id, p.name)).collect();
        self.actions = actions_for(&paths, crate::phone::can_send_files(), &peers);
        self.targets = convert::available_targets(&paths);
        self.paths = paths;
        self.attach = Some(attach);
        self.mode = Mode::Options;
        cx.notify();
        true
    }

    fn per_line(&self, chip_w: f32) -> usize {
        (((self.width - PAD * 2.0 + GAP) / (chip_w + GAP)).floor() as usize).max(1)
    }

    pub fn desired_height(&self) -> f32 {
        let body = match self.mode {
            Mode::Hover { .. } => HOVER_BODY_H,
            Mode::Options => {
                let action_lines = self.actions.len().div_ceil(self.per_line(150.0)).max(1) as f32;
                let mut h = HEAD_H + action_lines * (ACTION_H + GAP);
                if !self.targets.is_empty() {
                    let lines = self.targets.len().div_ceil(self.per_line(64.0)).max(1) as f32;
                    h += 22.0 + lines * (32.0 + GAP);
                }
                h + PAD
            }
        };
        (crate::clipboard::BAND_H + body).min(self.max_height.unwrap_or(f32::MAX))
    }

    fn title(&self) -> SharedString {
        match self.paths.as_slice() {
            [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
            many => tf("pill.drop.files", &[("count", &many.len())]).into(),
        }
    }

    fn file_icon(&self) -> &'static str {
        match self.paths.as_slice() {
            [one] if has_ext(one, &VIDEO) => "icons/video.svg",
            [one] if has_ext(one, &IMAGE) => "icons/image.svg",
            _ => "icons/file.svg",
        }
    }

    fn hover_card(&self, count: usize, cx: &Context<Self>) -> gpui::AnyElement {
        let theme = gpui_m3::Theme::of(cx);
        let subtitle: SharedString = if count > 1 {
            tf("pill.drop.hoverCount", &[("count", &count)]).into()
        } else {
            t("pill.drop.hoverHint").into()
        };
        div()
            .size_full()
            .px(px(PAD))
            .pb(px(PAD * 0.75))
            .child(
                div()
                    .size_full()
                    .rounded(px(20.))
                    .border_1()
                    .border_color(theme.primary.opacity(0.7))
                    .bg(theme.secondary_container.opacity(0.55))
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .px(px(16.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(48.))
                            .rounded_full()
                            .bg(theme.primary)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(gpui::svg().path("icons/download.svg").size(px(24.)).text_color(theme.on_primary)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.on_secondary_container)
                                    .type_style(type_scale::TITLE_MEDIUM)
                                    .child(t("pill.drop.hoverTitle")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.on_secondary_container.opacity(0.75))
                                    .type_style(type_scale::BODY_SMALL)
                                    .child(subtitle),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn options(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = gpui_m3::Theme::of(cx);
        let head = div()
            .h(px(HEAD_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .size(px(32.))
                    .rounded_full()
                    .bg(theme.secondary_container)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(gpui::svg().path(self.file_icon()).size(px(18.)).text_color(theme.on_secondary_container)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.on_surface)
                    .type_style(type_scale::TITLE_MEDIUM)
                    .child(self.title()),
            )
            .child(
                gpui_m3::Button::new("drop-close", "")
                    .icon("icons/x.svg")
                    .text()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DropPanelEvent::Close))),
            );

        let chips = self.actions.iter().enumerate().map(|(index, action)| {
            let (action, paths, attach) = (action.clone(), self.paths.clone(), self.attach.clone());
            gpui_m3::Chip::new(("drop-action", index), action.label())
                .icon(action.icon())
                .on_click(cx.listener(move |_, _, _, cx| {
                    if let Some(attach) = &attach {
                        run(&action, paths.clone(), attach, cx);
                    }
                    cx.emit(DropPanelEvent::Close);
                }))
        });

        let convert_row = (!self.targets.is_empty()).then(|| {
            let chips = self.targets.iter().enumerate().map(|(index, target)| {
                let (target, paths) = (*target, self.paths.clone());
                gpui_m3::Chip::new(("drop-convert", index), target.label())
                    .size(gpui_m3::ChipSize::Small)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        convert::convert_in_background(paths.clone(), target);
                        cx.emit(DropPanelEvent::Close);
                    }))
            });
            div()
                .flex()
                .flex_col()
                .gap(px(GAP))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.on_surface_variant)
                        .type_style(type_scale::LABEL_LARGE)
                        .child(t("pill.drop.convertTo")),
                )
                .child(div().flex().flex_wrap().gap(px(GAP)).children(chips))
        });

        div()
            .size_full()
            .px(px(PAD))
            .pb(px(PAD))
            .flex()
            .flex_col()
            .gap(px(GAP))
            .child(head)
            .child(div().flex().flex_wrap().gap(px(GAP)).children(chips))
            .children(convert_row)
            .into_any_element()
    }
}

impl Render for DropPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.mode {
            Mode::Hover { count } => self.hover_card(count, cx),
            Mode::Options => self.options(cx),
        };
        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(DropPanelEvent::Close)))
            .size_full()
            .flex()
            .flex_col()
            .font_family(crate::theme::font())
            .child(div().h(px(crate::clipboard::BAND_H)).flex_none())
            .child(div().flex_1().min_h_0().child(body))
    }
}

pub struct DropSheet {
    paths: Vec<PathBuf>,
    actions: Vec<DropAction>,
    targets: Vec<TargetFormat>,
    attach: AttachFn,
    backdrop: Option<bool>,
}

impl DropSheet {
    fn title(&self) -> SharedString {
        match self.paths.as_slice() {
            [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
            many => tf("pill.drop.files", &[("count", &many.len())]).into(),
        }
    }
}

impl Render for DropSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::theme::sync_backdrop(window, &mut self.backdrop);
        let m3_scope = crate::theme::scope_m3(cx);
        let expressive = crate::theme::expressive().is_some();

        let top = div()
            .h(px(TOP_H))
            .flex_none()
            .pl(px(16.))
            .flex()
            .items_center()
            .child(chrome::lights())
            .child(chrome::drag(TOP_H))
            .child(chrome::controls(false, TOP_H));

        let actions = self.actions.iter().enumerate().map(|(index, action)| {
            let (action, paths, attach) = (action.clone(), self.paths.clone(), self.attach.clone());
            gpui_m3::Chip::new(("drop-action", index), action.label())
                .icon(action.icon())
                .on_click(move |_, window, cx| {
                    run(&action, paths.clone(), &attach, cx);
                    window.remove_window();
                })
        });

        let convert_row = (!self.targets.is_empty()).then(|| {
            let chips = self.targets.iter().enumerate().map(|(index, target)| {
                let (target, paths) = (*target, self.paths.clone());
                gpui_m3::Chip::new(("drop-convert", index), target.label())
                    .size(gpui_m3::ChipSize::Small)
                    .on_click(move |_, window, _| {
                        convert::convert_in_background(paths.clone(), target);
                        window.remove_window();
                    })
            });
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(hsla(MUTED))
                        .when(expressive, |el| el.type_style(type_scale::LABEL_LARGE))
                        .child(t("pill.drop.convertTo")),
                )
                .child(div().flex().flex_wrap().gap(px(8.)).children(chips))
        });

        let body = div()
            .flex_1()
            .min_h_0()
            .px(px(24.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .truncate()
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(expressive, |el| el.type_style(type_scale::TITLE_LARGE))
                    .child(self.title()),
            )
            .child(div().flex().flex_wrap().gap(px(8.)).children(actions))
            .children(convert_row);

        let footer = div().flex_none().px(px(24.)).py(px(16.)).flex().justify_end().child(
            gpui_m3::Button::new("drop-cancel", t("pill.drop.cancel")).text().on_click(|_, window, _| window.remove_window()),
        );

        div()
            .size_full()
            .flex()
            .flex_col()
            .map(|el| crate::theme::window_frame(el, window))
            .bg(crate::theme::window_bg())
            .font_family(crate::theme::font())
            .text_color(hsla(TEXT))
            .child(top)
            .child(body)
            .child(footer)
            .children(m3_scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn un_video_se_edita_y_se_adjunta() {
        let actions = actions_for(&paths(&["/a/clip.MP4"]), false, &[]);
        assert_eq!(actions, [DropAction::EditVideo, DropAction::Transcribe, DropAction::AttachToCode]);
    }

    #[test]
    fn el_telefono_y_los_equipos_van_primero() {
        let peers = vec![("id1".to_string(), "Mac de la oficina".to_string())];
        let actions = actions_for(&paths(&["/a/foto.png"]), true, &peers);
        assert_eq!(
            actions,
            [
                DropAction::Phone,
                DropAction::Peer { id: "id1".into(), name: "Mac de la oficina".into() },
                DropAction::EditImage,
                DropAction::AttachToCode,
            ]
        );
    }

    #[test]
    fn editar_pide_un_solo_archivo() {
        let actions = actions_for(&paths(&["/a/1.png", "/a/2.png"]), false, &[]);
        assert_eq!(actions, [DropAction::AttachToCode]);
    }

    #[test]
    fn transcribir_pide_que_todos_sean_audio() {
        assert!(actions_for(&paths(&["/a/1.mp3", "/a/2.wav"]), false, &[]).contains(&DropAction::Transcribe));
        assert!(!actions_for(&paths(&["/a/1.mp3", "/a/2.png"]), false, &[]).contains(&DropAction::Transcribe));
    }

    #[test]
    fn sin_archivos_no_hay_acciones() {
        assert!(actions_for(&[], true, &[]).is_empty());
    }
}
