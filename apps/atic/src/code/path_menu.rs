//! El menú del clic derecho sobre un enlace o una ruta del chat: abrirlo, mostrarlo
//! en su carpeta y copiarlo. Dibuja el `Menu` de gpui-m3 anclado donde se tocó,
//! como el de la terminal (en macOS también, para no mezclarlo con el `NSMenu`
//! del panel Archivos).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{anchored, deferred, div, point, prelude::*, px, AnyElement, App, ClickEvent, ClipboardItem, Context, Anchor, MouseButton, Pixels, Point, Window};
use gpui_m3::{Menu, MenuItem};

use super::file_menu;
use super::{CodeView, LOOSE};
use crate::i18n::{t, tf};

/// Lo ya comprobado del chat: (espacio, texto) → ruta si existe. Vive en la vista y
/// se comparte por `Rc`: el markdown lo lee al dibujar (un `metadata` por texto nuevo)
/// y nunca en el hilo de UI más que eso.
pub(super) type PathCache = Rc<RefCell<HashMap<(u64, String), Option<PathBuf>>>>;

/// Lo que el markdown necesita para volver clicables las rutas: las raíces contra
/// las que se leen, el espacio y la caché. `None` mientras el mensaje aún llega.
pub(super) struct PathLookup {
    pub roots: Vec<PathBuf>,
    pub space: u64,
    pub cache: PathCache,
}

/// Lo tocado con el clic derecho: el enlace o la ruta y dónde abrir el menú.
#[derive(Clone)]
pub(super) struct ChatTarget {
    pub kind: ChatTargetKind,
    pub at: Point<Pixels>,
}

/// Un enlace web o una ruta ya resuelta al abrir el menú.
#[derive(Clone)]
pub(super) enum ChatTargetKind {
    Link { url: String },
    Path { text: String, resolved: Option<PathBuf>, dir: bool, line: Option<u32> },
}

/// El clic derecho sobre un enlace o una ruta del chat (`set_target_menu`): lo deja
/// pendiente y el menú sale al dibujar. `true` siempre que Atic Code siga abierto
/// (si se cerró, sale el menú genérico de copiar).
pub(super) fn open_chat_target(request: gpui_m3::TargetMenuRequest, _window: &mut Window, cx: &mut App) -> bool {
    let Some(handle) = super::link::handle(cx) else {
        return false;
    };
    handle
        .update(cx, |view, _, cx| {
            view.open_chat_target(request, cx);
            cx.notify();
        })
        .is_ok()
}

impl CodeView {
    /// Lo que el markdown necesita para las rutas clicables (`None` en streaming:
    /// comprobar disco por cada token saldría caro y el texto aún cambia).
    pub(super) fn path_lookup(&self, streaming: bool) -> Option<PathLookup> {
        (!streaming).then(|| PathLookup {
            roots: self.ref_roots(),
            space: self.active_workspace().unwrap_or(LOOSE),
            cache: self.path_cache.clone(),
        })
    }

    /// Guarda lo tocado con el clic derecho: un enlace web tal cual; una ruta (o un
    /// enlace local: `[x](/ruta/y.md)`, `file://…`) resuelta contra el espacio ahora
    /// (en el clic, no al dibujar).
    fn open_chat_target(&mut self, request: gpui_m3::TargetMenuRequest, cx: &mut Context<Self>) {
        let kind = match request.target {
            gpui_m3::BlockTarget::Link(url) if super::files::is_safe_link(&url) => ChatTargetKind::Link { url },
            gpui_m3::BlockTarget::Link(url) => self.path_target(&super::files::local_link_path(&url).to_string()),
            gpui_m3::BlockTarget::Path(text) => self.path_target(&text),
        };
        self.chat_target = Some(ChatTarget { kind, at: request.at });
        cx.notify();
    }

    /// La ruta del menú ya resuelta (carpeta o archivo) y su línea, si trae.
    fn path_target(&self, text: &str) -> ChatTargetKind {
        // Se copia a `String`: `split_path_col` presta de `text` y `cx` se usa mutable después.
        let (path, line, _) = super::files::split_path_col(text.trim());
        let path = path.to_string();
        let resolved = super::files::resolve_path(&path, &self.ref_roots());
        let dir = resolved.as_ref().is_some_and(|path| path.is_dir());
        ChatTargetKind::Path { text: path, resolved, dir, line }
    }

    /// El menú anclado donde se tocó, sobre el chat.
    pub(super) fn chat_target_layer(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.chat_target_last.show("chat-target-presence", self.chat_target.clone(), window, cx)?;
        let ChatTarget { kind, at } = shown.value.clone();
        let leaving = shown.leaving;
        let item = |id: &'static str, label: &'static str, icon: &'static str, run: Box<dyn Fn(&mut CodeView, &mut Window, &mut Context<CodeView>)>| {
            MenuItem::new(id, label).icon(icon).on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.chat_target = None;
                run(view, window, cx);
                cx.notify();
            }))
        };
        let mut menu = Menu::new("chat-target-menu").width(250.).origin(Anchor::TopLeft);
        match kind {
            ChatTargetKind::Link { url } => {
                let open = url.clone();
                menu = menu.item(item(
                    "chat-link-open",
                    t("pill.code.preview.openBrowser"),
                    "export",
                    Box::new(move |_, _, cx| cx.open_url(&open)),
                ));
                let copy = url.clone();
                menu = menu.item(item(
                    "chat-link-copy",
                    t("pill.code.view.copyLink"),
                    "copy",
                    Box::new(move |view, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        view.show_toast(t("pill.code.view.copied").to_string(), cx);
                    }),
                ));
            }
            ChatTargetKind::Path { text, resolved, dir, line: _ } => {
                if let Some(path) = resolved.clone() {
                    let open = text.clone();
                    menu = menu.item(item(
                        "chat-path-open",
                        t("pill.code.fileMenu.open"),
                        "file",
                        Box::new(move |view, _, cx| view.open_ref(&open, cx)),
                    ));
                    // Solo lo que el visor muestra tiene «Abrir con…» aparte.
                    if !dir && (super::editor::is_image(&path) || super::editor::read_text(&path).is_ok()) {
                        let system = path.clone();
                        menu = menu.item(item(
                            "chat-path-system",
                            t("pill.code.fileMenu.openDefault"),
                            "export",
                            Box::new(move |view, _, cx| {
                                if let Err(error) = crate::paths::open(&system) {
                                    view.show_toast(tf("pill.code.fileMenu.openFailed", &[("error", &error)]), cx);
                                }
                            }),
                        ));
                    }
                    let shown_in = path.clone();
                    menu = menu.item(item(
                        "chat-path-reveal",
                        match (dir, cfg!(target_os = "macos")) {
                            (true, true) => t("pill.code.fileMenu.openFolderFinder"),
                            (false, true) => t("pill.code.fileMenu.showFinder"),
                            (true, false) => t("pill.code.fileMenu.openFolderExplorer"),
                            (false, false) => t("pill.code.fileMenu.showExplorer"),
                        },
                        "folder",
                        Box::new(move |view, _, cx| {
                            if let Err(error) = file_menu::reveal(&shown_in, dir) {
                                let app = if cfg!(target_os = "macos") { t("pill.code.fileMenu.appFinder") } else { t("pill.code.fileMenu.appExplorer") };
                                view.show_toast(tf("pill.code.fileMenu.openAppFailed", &[("app", &app), ("error", &error)]), cx);
                            }
                        }),
                    ));
                    let full = path.clone();
                    menu = menu.separator();
                    menu = menu.item(item(
                        "chat-path-copy",
                        t("pill.code.fileMenu.copyPath"),
                        "copy",
                        Box::new(move |view, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(full.display().to_string()));
                            view.show_toast(t("pill.code.fileMenu.pathCopied").to_string(), cx);
                        }),
                    ));
                    let relative = path.clone();
                    menu = menu.item(item(
                        "chat-path-relative",
                        t("pill.code.fileMenu.copyRelative"),
                        "copy",
                        Box::new(move |view, _, cx| {
                            let roots: Vec<PathBuf> = view.workspaces.active().map(|w| w.folders.clone()).unwrap_or_default();
                            cx.write_to_clipboard(ClipboardItem::new_string(super::relative_to(&relative, &roots)));
                            view.show_toast(t("pill.code.fileMenu.relativeCopied").to_string(), cx);
                        }),
                    ));
                } else {
                    // Se borró entre el dibujo y el clic: al menos se copia el texto.
                    let raw = text.clone();
                    menu = menu.item(item(
                        "chat-path-copy",
                        t("pill.code.fileMenu.copyPath"),
                        "copy",
                        Box::new(move |view, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
                            view.show_toast(t("pill.code.fileMenu.pathCopied").to_string(), cx);
                        }),
                    ));
                }
            }
        }
        Some(
            deferred(
                div()
                    .absolute()
                    .occlude()
                    .inset_0()
                    .when(!leaving, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _, cx| {
                                view.chat_target = None;
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|view, _, _, cx| {
                                view.chat_target = None;
                                cx.notify();
                            }),
                        )
                    })
                    .child(
                        anchored().position(point(at.x, at.y)).anchor(Anchor::TopLeft).snap_to_window_with_margin(px(8.)).child(
                            div()
                                .id("chat-target-menu-card")
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                                .child(shown.shrink(Anchor::TopLeft, menu)),
                        ),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}
