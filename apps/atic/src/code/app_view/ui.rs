//! Lo de «ver la app» que pasa por la ventana: el pedido del hub, la aprobación de la persona y
//! las miniaturas en el hilo y en la tarjeta del subagente. Aquí nada toca disco ni git: eso va
//! en otros hilos.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, SharedString};
use gpui_m3::Button;
use serde_json::Value;

use super::config::{self, AppFile, Build, Project};
use super::{shot, Asker};
use crate::code::chat::{self, ToolCall};
use crate::code::hub::{Caller, HubFault, HubReply};
use crate::code::style::t;
use crate::code::CodeView;
use crate::i18n::{t as tr, tf};

/// Cuántas miniaturas se guardan en memoria antes de empezar de nuevo.
const MAX_THUMBS: usize = 80;

/// Lo que espera la aprobación de la persona.
#[derive(Clone)]
struct Pending {
    key: String,
    parent: Option<String>,
    title: String,
    project: Project,
    file: AppFile,
    fingerprint: u64,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
/// Las miniaturas ya leídas (`None`: se está leyendo o no se pudo).
static THUMBS: Mutex<Option<HashMap<PathBuf, Option<Arc<gpui::Image>>>>> = Mutex::new(None);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Anota que `asker` necesita la aprobación; una por conversación, la última.
pub(super) fn ask_approval(asker: &Asker, project: Project, file: AppFile, fingerprint: u64) {
    let mut pending = locked(&PENDING);
    pending.retain(|item| item.key != asker.key);
    pending.push(Pending { key: asker.key.clone(), parent: asker.parent.clone(), title: asker.title.clone(), project, file, fingerprint });
}

/// Olvida lo que pedía una conversación que se cerró.
pub(super) fn forget(key: &str) {
    locked(&PENDING).retain(|item| item.key != key);
}

/// Lo pendiente que se muestra en la conversación `key`: lo suyo y lo de sus subagentes.
fn pending_for(key: &str) -> Vec<Pending> {
    locked(&PENDING).iter().filter(|item| item.key == key || item.parent.as_deref() == Some(key)).cloned().collect()
}

/// Todo lo que correría con el archivo, para que la persona lo lea entero antes de aprobar.
fn summary(file: &AppFile) -> Vec<String> {
    let words = |line: &config::Line| config::split(line).map(|words| words.join(" ")).unwrap_or_default();
    let vars = |env: &std::collections::BTreeMap<String, String>| env.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join(" ");
    let mut lines = Vec::new();
    if let Some(build) = &file.build {
        let line = match build {
            Build::Line(line) => line,
            Build::Full(full) => &full.run,
        };
        lines.push(format!("build: {}", words(line)));
    }
    lines.push(format!("run: {}", words(&file.run)));
    if let Some(cwd) = &file.cwd {
        lines.push(format!("cwd: {cwd}"));
    }
    if !file.env.is_empty() {
        lines.push(format!("env: {}", vars(&file.env)));
    }
    for variant in &file.variants {
        let extra = [vars(&variant.env), variant.args.join(" ")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        if !extra.is_empty() {
            lines.push(format!("{}: {extra}", variant.name));
        }
    }
    if let Some(url) = &file.url {
        lines.push(format!("url: {url}"));
    }
    if file.external {
        lines.push("external: true".to_string());
    }
    lines
}

/// Los archivos de captura que nombra el resultado de una llamada a `atic_app`.
fn captures_in(result: &str) -> Vec<PathBuf> {
    let Some(start) = result.find('{') else {
        return Vec::new();
    };
    let value = serde_json::Deserializer::from_str(&result[start..]).into_iter::<Value>().next().and_then(Result::ok);
    let path = value.as_ref().and_then(|value| value.get("capture")).and_then(Value::as_str).map(PathBuf::from);
    path.into_iter().filter(|path| shot::is_capture(path)).collect()
}

/// ¿Es una llamada a `atic_app`, con el nombre como lo escriba cada agente?
fn is_app_tool(name: &str) -> bool {
    ["__", " · ", "/", ".", ":"].iter().fold(name.trim(), |acc, sep| acc.rsplit(sep).next().unwrap_or(acc)).trim() == "atic_app"
}

impl CodeView {
    /// `/v1/app`: lo que pide `atic_app`. Quién pide sale del token; la carpeta, de su
    /// conversación. El trabajo (git, compilar, capturar) va en un hilo propio.
    pub(in crate::code) fn hub_app(&mut self, body: Value, caller: &Caller, reply: std::sync::mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let asker = match self.app_asker(caller) {
            Ok(asker) => asker,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let (done, finished) = futures::channel::oneshot::channel();
        let key = asker.key.clone();
        let spawned = std::thread::Builder::new().name("atic-app-call".into()).spawn(move || {
            let answer = super::serve(&asker, body);
            // La respuesta sale de aquí mismo: la ventana solo se redibuja.
            let waiting = matches!(&answer, Err(fault) if fault.code == "needs_user");
            let _ = reply.send(answer);
            let _ = done.send(waiting);
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "atic_app: no se pudo lanzar el hilo");
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(waiting) = finished.await else { return };
            let _ = this.update(cx, |view, cx| {
                if waiting {
                    let title = pending_for(&key).into_iter().next().map(|item| item.title).unwrap_or_default();
                    view.show_toast(tf("pill.code.appView.needsApproval", &[("chat", &title)]), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn app_asker(&self, caller: &Caller) -> Result<Asker, HubFault> {
        let Caller::Session(key) = caller else {
            return Err(HubFault::new("bad_request", "atic_app solo sirve desde una conversación de Atic Code"));
        };
        let chat = self.chats.iter().find(|c| &c.key == key).ok_or_else(|| HubFault::new("not_found", "tu conversación ya no está abierta en Atic Code"))?;
        let delegation = chat.delegation.as_ref();
        Ok(Asker {
            key: chat.key.clone(),
            parent: delegation.map(|d| d.parent.clone()),
            title: chat.title.clone(),
            cwd: chat.cwd.clone(),
            worktree: delegation.and_then(|d| d.worktree.as_ref()).map(|work| (work.repo_root.clone(), work.path.clone())),
        })
    }

    /// El botón «Aprobar»: la única puerta a [`config::trust`]. Vuelve a leer el archivo y, si
    /// cambió desde que se mostró, no aprueba nada y muestra lo nuevo.
    fn approve_app(&mut self, key: String, shown: u64, cx: &mut Context<Self>) {
        let Some(item) = locked(&PENDING).iter().find(|item| item.key == key && item.fingerprint == shown).cloned() else {
            return;
        };
        let task = cx.background_executor().spawn(async move {
            let file = config::load(&item.project)?;
            if file.fingerprint() != shown {
                if let Some(pending) = locked(&PENDING).iter_mut().find(|pending| pending.key == item.key) {
                    pending.fingerprint = file.fingerprint();
                    pending.file = file;
                }
                return Ok(false);
            }
            config::trust(&item.project.repo, shown).map_err(|error| error.to_string())?;
            // Lo mismo pedido por otras conversaciones del repo queda aprobado.
            locked(&PENDING).retain(|pending| !(pending.fingerprint == shown && pending.project.repo == item.project.repo));
            Ok::<bool, String>(true)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                let text = match result {
                    Ok(true) => tr("pill.code.appView.approved").to_string(),
                    Ok(false) => tr("pill.code.appView.changed").to_string(),
                    Err(error) => tf("pill.code.appView.approveFailed", &[("error", &error)]),
                };
                view.show_toast_for(text, 6000, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Lo que espera aprobación en la conversación `key` (o en sus subagentes), sobre la caja
    /// de texto: los comandos completos y los botones.
    pub(in crate::code) fn app_view_banners(&self, key: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tokens = t();
        pending_for(key)
            .into_iter()
            .map(|item| {
                let id = format!("app-approve-{}", item.key);
                let (approve_key, shown) = (item.key.clone(), item.fingerprint);
                let approve = cx.listener(move |view, _: &ClickEvent, _, cx| view.approve_app(approve_key.clone(), shown, cx));
                let skip_key = item.key.clone();
                let skip = cx.listener(move |_, _: &ClickEvent, _, cx| {
                    forget(&skip_key);
                    cx.notify();
                });
                let config_path = item.project.config_path();
                let view_file = config_path.clone().map(|path| {
                    let open = cx.listener(move |view, _: &ClickEvent, _, cx| view.open_doc(path.clone(), false, cx));
                    Button::new(SharedString::from(format!("{id}-file")), tr("pill.code.appView.viewFile")).text().on_click(open)
                });
                let title = if item.parent.as_deref() == Some(key) {
                    tf("pill.code.appView.askChild", &[("chat", &item.title)])
                } else {
                    tr("pill.code.appView.ask").to_string()
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(tokens.r_btn.min(16.)))
                    .bg(tokens.warn.opacity(0.12))
                    .px(px(12.))
                    .py(px(10.))
                    .text_size(px(12.5))
                    .child(div().font_weight(gpui::FontWeight::BOLD).child(title))
                    .child(
                        div()
                            .text_color(tokens.muted)
                            .child(tf("pill.code.appView.askText", &[("path", &config_path.map(|p| p.display().to_string()).unwrap_or_default())])),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{id}-commands")))
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .font_family(tokens.mono)
                            .text_size(px(11.5))
                            .children(summary(&item.file).into_iter().map(|line| div().child(line))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .child(Button::new(SharedString::from(format!("{id}-yes")), tr("pill.code.appView.approve")).filled().on_click(approve))
                            .children(view_file)
                            .child(Button::new(SharedString::from(format!("{id}-no")), tr("pill.code.appView.notNow")).text().on_click(skip)),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// La fila de herramienta de siempre y, si es de `atic_app`, su captura debajo.
    pub(in crate::code) fn tool_with_capture(&self, tool: &ToolCall, cx: &mut Context<Self>) -> AnyElement {
        let row = self.tool_m3(tool, cx);
        if !is_app_tool(&tool.name) {
            return row;
        }
        let paths = tool.result.as_deref().map(captures_in).unwrap_or_default();
        if paths.is_empty() {
            return row;
        }
        div().flex().flex_col().gap(px(6.)).child(row).child(self.capture_strip(&format!("app-tool-{}", tool.id), &paths, 220., cx)).into_any_element()
    }

    /// Las capturas de un subagente, para su tarjeta. `None` si no tiene.
    pub(in crate::code) fn child_captures(&self, key: &str, prefix: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let paths = super::captures(key);
        (!paths.is_empty()).then(|| self.capture_strip(&format!("{prefix}-app"), &paths, 96., cx))
    }

    /// Miniaturas con el nombre de su variante; al tocarlas se abren en el visor.
    fn capture_strip(&self, prefix: &str, paths: &[PathBuf], side: f32, cx: &mut Context<Self>) -> AnyElement {
        let tokens = t();
        let mut strip = div().flex().flex_wrap().items_end().gap(px(8.));
        for (n, path) in paths.iter().enumerate() {
            let Some(image) = self.capture_thumb(path, cx) else {
                continue;
            };
            let open_path = path.clone();
            let open = cx.listener(move |view, _: &ClickEvent, _, cx| view.open_image_viewer(open_path.clone(), cx));
            let mut thumb = gpui_m3::ImageThumb::new(SharedString::from(format!("{prefix}-{n}")), image.clone()).size(px(side)).on_click(open);
            if let Some((width, height)) = chat::image_size(&image) {
                thumb = thumb.aspect(width, height);
            }
            let variant = shot::variant_of(path);
            strip = strip.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(thumb)
                    .when(!variant.is_empty(), |el| el.child(div().text_size(px(11.)).text_color(tokens.muted).child(variant))),
            );
        }
        strip.into_any_element()
    }

    /// La miniatura de una captura: se lee y achica en segundo plano la primera vez.
    fn capture_thumb(&self, path: &PathBuf, cx: &mut Context<Self>) -> Option<Arc<gpui::Image>> {
        {
            let mut thumbs = locked(&THUMBS);
            let thumbs = thumbs.get_or_insert_with(HashMap::new);
            if let Some(known) = thumbs.get(path) {
                return known.clone();
            }
            if thumbs.len() >= MAX_THUMBS {
                thumbs.clear();
            }
            thumbs.insert(path.clone(), None);
        }
        let path = path.clone();
        let task = cx.background_executor().spawn(async move {
            let media = if path.extension().is_some_and(|ext| ext == "png") { "image/png" } else { "image/jpeg" };
            let image = std::fs::read(&path).ok().and_then(|bytes| chat::image_from(media, bytes));
            if let Some(image) = image {
                locked(&THUMBS).get_or_insert_with(HashMap::new).insert(path, Some(image));
            }
        });
        cx.spawn(async move |this, cx| {
            task.await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_se_leen_capturas_nuestras_del_resultado() {
        let ours = shot::root().unwrap().join("c1").join("1-claro.png");
        let result = format!("{}\nclaro · 10×10", serde_json::json!({ "status": "ready", "capture": ours }));
        assert_eq!(captures_in(&result), [ours]);
        assert!(captures_in(r#"{"capture": "/etc/x.png"}"#).is_empty());
        assert!(captures_in("sin json").is_empty());
        assert!(is_app_tool("mcp__atic__atic_app") && is_app_tool("atic · atic_app") && !is_app_tool("mcp__atic__atic_apply"));
    }

    #[test]
    fn el_resumen_muestra_todo_lo_que_corre() {
        let file = config::parse(
            r#"{"kind": "web", "build": "make", "run": "serve 'a b'", "cwd": "web", "env": {"A": "1"}, "external": true,
                "url": "http://127.0.0.1:${PORT}/x", "variants": [{"name": "v", "env": {"B": "2"}, "args": ["--c"]}]}"#,
        )
        .unwrap();
        assert_eq!(summary(&file), ["build: make", "run: serve a b", "cwd: web", "env: A=1", "v: B=2 · --c", "url: http://127.0.0.1:${PORT}/x", "external: true"]);
    }
}
