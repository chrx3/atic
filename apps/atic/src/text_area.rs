//! Editor de texto multilínea con ajuste de línea, para el bloc. Hermano de
//! `text_input.rs` (mismo origen: el ejemplo `input.rs` de gpui 0.2), con las
//! acciones de ahí; solo añade Enter, ↑/↓ y desplazamiento vertical.

use std::ops::Range;

use gpui::{
    actions, div, fill, point, prelude::*, px, relative, size, App, Bounds, ClipboardItem, Context,
    CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, GlobalElementId, Hsla, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ScrollWheelEvent,
    SharedString, Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::text_input::{
    Backspace, Copy, Cut, Delete, End, Home, Left, Paste, Right, SelectAll, SelectLeft,
    SelectRight, Changed,
};

actions!(
    text_area,
    [
        Newline,
        Up,
        Down,
        SelectUp,
        SelectDown,
        UndoText,
        RedoText,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordLeft,
        DeleteWordRight,
        DeleteToLineStart,
        SelectHome,
        SelectEnd,
        DocStart,
        DocEnd,
        SelectDocStart,
        SelectDocEnd,
    ]
);

/// Lo escrito seguido, sin pausas más largas que esto, se deshace de una vez.
const UNDO_PAUSE: std::time::Duration = std::time::Duration::from_millis(800);
const UNDO_MAX: usize = 200;

/// Escribir una letra (no pegar, no borrar, no saltar de línea).
fn is_typing(new_text: &str) -> bool {
    new_text.chars().count() == 1 && !new_text.contains('\n')
}

/// Este cambio se suma al paso anterior de deshacer: los dos son letras
/// escritas y sin una pausa larga entre medio.
fn joins_previous(last: Option<(std::time::Instant, bool)>, typing: bool, now: std::time::Instant) -> bool {
    last.is_some_and(|(at, was_typing)| was_typing && typing && now.duration_since(at) < UNDO_PAUSE)
}

/// ¿El trozo es una palabra (o número)? Los espacios, saltos de línea y signos no lo son.
fn is_word(segment: &str) -> bool {
    segment.chars().any(char::is_alphanumeric)
}

/// El rango de la palabra que toca `offset` (doble clic): si hay una palabra a la derecha del
/// cursor, esa; si no, la de la izquierda (clic en el borde de la última letra); y si no hay
/// ninguna, el tramo de espacios o signos que lo rodea. Nunca cruza un salto de línea.
fn word_range(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len());
    let mut before = None;
    let mut after = None;
    for (start, segment) in text.split_word_bound_indices() {
        let end = start + segment.len();
        if end == offset && !segment.is_empty() {
            before = Some(start..end);
        }
        if start <= offset && offset < end {
            after = Some(start..end);
        }
    }
    let text_of = |range: &Range<usize>| &text[range.clone()];
    match (before, after) {
        (_, Some(after)) if is_word(text_of(&after)) => after,
        (Some(before), _) if is_word(text_of(&before)) => before,
        (_, Some(after)) => after,
        (Some(before), None) => before,
        (None, None) => offset..offset,
    }
}

/// Dónde empieza la palabra anterior a `offset` (Alt/Ctrl+←): salta los espacios y signos de en medio.
fn previous_word_start(text: &str, offset: usize) -> usize {
    text.split_word_bound_indices()
        .rev()
        .filter(|(start, segment)| start + segment.len() <= offset)
        .find(|(_, segment)| is_word(segment))
        .map_or(0, |(start, _)| start)
}

/// Dónde termina la palabra siguiente a `offset` (Alt/Ctrl+→): salta los espacios y signos de en medio.
fn next_word_end(text: &str, offset: usize) -> usize {
    text.split_word_bound_indices()
        .filter(|(start, segment)| start + segment.len() > offset && is_word(segment))
        .map(|(start, segment)| start + segment.len())
        .next()
        .unwrap_or(text.len())
}

pub const KEY_CONTEXT: &str = "TextArea";
/// El mismo contexto con la marca `suggesting`: las @-menciones lo usan para tomar las flechas.
const SUGGESTING_CONTEXT: &str = "TextArea suggesting";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("up", Up, context),
        KeyBinding::new("down", Down, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("shift-up", SelectUp, context),
        KeyBinding::new("shift-down", SelectDown, context),
        KeyBinding::new("enter", Newline, context),
        // Su propio deshacer: sin nada que deshacer, sube a quien lo contiene.
        KeyBinding::new(&crate::keymap::primary("ctrl-z"), UndoText, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-y"), RedoText, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-shift-z"), RedoText, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-a"), SelectAll, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-v"), Paste, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-c"), Copy, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-x"), Cut, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("shift-home", SelectHome, context),
        KeyBinding::new("shift-end", SelectEnd, context),
    ]);
    // Las mismas teclas que en cualquier campo de texto del sistema: por palabra (Opción en
    // macOS, Ctrl en Windows), por línea (⌘ en macOS, Inicio y Fin en Windows) y hasta el
    // principio o el final del texto.
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("alt-left", WordLeft, context),
            KeyBinding::new("alt-right", WordRight, context),
            KeyBinding::new("shift-alt-left", SelectWordLeft, context),
            KeyBinding::new("shift-alt-right", SelectWordRight, context),
            KeyBinding::new("alt-backspace", DeleteWordLeft, context),
            KeyBinding::new("alt-delete", DeleteWordRight, context),
            KeyBinding::new("cmd-left", Home, context),
            KeyBinding::new("cmd-right", End, context),
            KeyBinding::new("shift-cmd-left", SelectHome, context),
            KeyBinding::new("shift-cmd-right", SelectEnd, context),
            KeyBinding::new("cmd-backspace", DeleteToLineStart, context),
            KeyBinding::new("cmd-up", DocStart, context),
            KeyBinding::new("cmd-down", DocEnd, context),
            KeyBinding::new("shift-cmd-up", SelectDocStart, context),
            KeyBinding::new("shift-cmd-down", SelectDocEnd, context),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-left", WordLeft, context),
            KeyBinding::new("ctrl-right", WordRight, context),
            KeyBinding::new("shift-ctrl-left", SelectWordLeft, context),
            KeyBinding::new("shift-ctrl-right", SelectWordRight, context),
            KeyBinding::new("ctrl-backspace", DeleteWordLeft, context),
            KeyBinding::new("ctrl-delete", DeleteWordRight, context),
            KeyBinding::new("ctrl-home", DocStart, context),
            KeyBinding::new("ctrl-end", DocEnd, context),
            KeyBinding::new("shift-ctrl-home", SelectDocStart, context),
            KeyBinding::new("shift-ctrl-end", SelectDocEnd, context),
        ]);
    }
}

pub struct TextArea {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    text_color: Hsla,
    placeholder_color: Hsla,
    accent: Hsla,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    /// Una `WrappedLine` por línea lógica, con su byte inicial en `content`.
    layout: Vec<(usize, WrappedLine)>,
    bounds: Option<Bounds<Pixels>>,
    line_height: Pixels,
    scroll_y: Pixels,
    /// Mantener el cursor a la vista en el próximo cuadro (al teclear o mover).
    reveal_cursor: bool,
    /// Columna que ↑/↓ intentan conservar.
    goal_x: Option<Pixels>,
    is_selecting: bool,
    /// Filas que ocupa el texto ya distribuido, para que la caja crezca con él.
    rows: usize,
    /// Hay una lista de sugerencias abierta (@-menciones): el contexto de teclas
    /// lleva `suggesting` y la vista puede quedarse con ↑ ↓ Enter Tab Esc.
    suggesting: bool,
    /// Cómo estaba el texto antes de cada tramo de cambios, y lo deshecho.
    undo_stack: Vec<(SharedString, Range<usize>)>,
    redo_stack: Vec<(SharedString, Range<usize>)>,
    /// El último cambio y si fue escribir una letra (lo seguido se junta).
    last_edit: Option<(std::time::Instant, bool)>,
}

impl EventEmitter<Changed> for TextArea {}

/// ↑ (`up`) o ↓ con el cursor ya en la primera o la última fila: quien contiene la
/// caja puede usarlo para otra cosa (el historial de mensajes). El cursor ya se movió
/// al extremo del texto cuando llega.
pub struct Edge {
    pub up: bool,
}

impl EventEmitter<Edge> for TextArea {}

impl TextArea {
    pub fn new(
        placeholder: impl Into<SharedString>,
        text_color: Hsla,
        placeholder_color: Hsla,
        accent: Hsla,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            text_color,
            placeholder_color,
            accent,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            layout: Vec::new(),
            bounds: None,
            line_height: px(18.),
            scroll_y: px(0.),
            reveal_cursor: false,
            goal_x: None,
            is_selecting: false,
            rows: 1,
            suggesting: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_edit: None,
        }
    }

    /// Antes de un cambio: guarda cómo estaba, salvo que siga un tramo de
    /// letras escritas seguidas (eso se deshace junto).
    fn record(&mut self, new_text: &str) {
        let typing = is_typing(new_text);
        let now = std::time::Instant::now();
        if !joins_previous(self.last_edit, typing, now) {
            self.undo_stack.push((self.content.clone(), self.selected_range.clone()));
            if self.undo_stack.len() > UNDO_MAX {
                self.undo_stack.remove(0);
            }
        }
        self.redo_stack.clear();
        self.last_edit = Some((now, typing));
    }

    fn restore(&mut self, (content, selection): (SharedString, Range<usize>), cx: &mut Context<Self>) {
        self.content = content;
        let end = self.content.len();
        self.selected_range = selection.start.min(end)..selection.end.min(end);
        self.selection_reversed = false;
        self.marked_range = None;
        self.goal_x = None;
        self.reveal_cursor = true;
        self.last_edit = None;
        cx.emit(Changed);
        cx.notify();
    }

    fn undo_text(&mut self, _: &UndoText, _: &mut Window, cx: &mut Context<Self>) {
        let Some(previous) = self.undo_stack.pop() else {
            // Nada que deshacer aquí: que lo deshaga quien contiene la caja.
            cx.propagate();
            return;
        };
        self.redo_stack.push((self.content.clone(), self.selected_range.clone()));
        self.restore(previous, cx);
    }

    fn redo_text(&mut self, _: &RedoText, _: &mut Window, cx: &mut Context<Self>) {
        let Some(next) = self.redo_stack.pop() else {
            cx.propagate();
            return;
        };
        self.undo_stack.push((self.content.clone(), self.selected_range.clone()));
        self.restore(next, cx);
    }

    /// Avisa que hay una lista de sugerencias abierta para esta caja (o que se cerró).
    pub fn set_suggesting(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.suggesting != on {
            self.suggesting = on;
            cx.notify();
        }
    }

    /// Dónde está el cursor (byte del texto).
    pub fn cursor(&self) -> usize {
        self.cursor_offset()
    }

    /// Cambia el texto y deja el cursor en `cursor` (sin avisar, como `set_text`).
    pub fn set_text_at(&mut self, text: &str, cursor: usize, cx: &mut Context<Self>) {
        self.set_text(text, cx);
        let mut at = cursor.min(self.content.len());
        while !self.content.is_char_boundary(at) {
            at -= 1;
        }
        self.selected_range = at..at;
        self.reveal_cursor = true;
    }

    /// Cambia los colores (al pasar de tema claro a oscuro); sin cambios no redibuja.
    pub fn set_colors(&mut self, text_color: Hsla, placeholder_color: Hsla, accent: Hsla, cx: &mut Context<Self>) {
        if (self.text_color, self.placeholder_color, self.accent) != (text_color, placeholder_color, accent) {
            (self.text_color, self.placeholder_color, self.accent) = (text_color, placeholder_color, accent);
            cx.notify();
        }
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    pub fn placeholder(&self) -> &str {
        &self.placeholder
    }

    /// El alto del texto en el último cuadro dibujado, con un mínimo de filas.
    pub fn content_height(&self, min_rows: usize) -> Pixels {
        self.line_height * self.rows.max(min_rows) as f32
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Cambia el texto sin avisar (`Changed` es lo que escribe el usuario).
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        // Un texto puesto desde fuera empieza su propio historial.
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_edit = None;
        self.content = text.to_string().into();
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.goal_x = None;
        self.scroll_y = px(0.);
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.goal_x = None;
        self.reveal_cursor = true;
        cx.notify()
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.reveal_cursor = true;
        cx.notify()
    }

    // --- Geometría ---------------------------------------------------------

    /// Posición del byte `offset`, relativa al origen del texto.
    fn point_for(&self, offset: usize) -> Point<Pixels> {
        let mut y = px(0.);
        for (start, line) in &self.layout {
            let end = start + line.len();
            if offset >= *start && offset <= end {
                let local = line
                    .position_for_index(offset - start, self.line_height)
                    .unwrap_or_default();
                return point(local.x, y + local.y);
            }
            y += line.size(self.line_height).height;
        }
        point(px(0.), y)
    }

    /// Byte más cercano a un punto relativo al origen del texto.
    fn offset_for(&self, p: Point<Pixels>) -> usize {
        let mut y = px(0.);
        for (start, line) in &self.layout {
            let height = line.size(self.line_height).height;
            if p.y < y + height {
                let local = point(p.x, p.y - y);
                let index = match line.closest_index_for_position(local, self.line_height) {
                    Ok(index) | Err(index) => index,
                };
                return start + index.min(line.len());
            }
            y += height;
        }
        self.content.len()
    }

    fn text_height(&self) -> Pixels {
        self.layout
            .iter()
            .map(|(_, line)| line.size(self.line_height).height)
            .fold(px(0.), |a, b| a + b)
    }

    fn local(&self, position: Point<Pixels>) -> Point<Pixels> {
        let origin = self.bounds.map(|b| b.origin).unwrap_or_default();
        point(position.x - origin.x, position.y - origin.y + self.scroll_y)
    }

    // --- Acciones ----------------------------------------------------------

    fn line_bounds(&self, offset: usize) -> Range<usize> {
        let start = self.content[..offset].rfind('\n').map_or(0, |i| i + 1);
        let end = self.content[offset..]
            .find('\n')
            .map_or(self.content.len(), |i| offset + i);
        start..end
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn vertical(&self, direction: i32) -> usize {
        let cursor = self.cursor_offset();
        let here = self.point_for(cursor);
        let x = self.goal_x.unwrap_or(here.x);
        // El centro de la línea visual de destino.
        let y = here.y + self.line_height * direction as f32 + self.line_height * 0.5;
        if y < px(0.) {
            return 0;
        }
        if y > self.text_height() {
            return self.content.len();
        }
        self.offset_for(point(x, y))
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        let here = self.point_for(self.cursor_offset());
        let goal = self.goal_x.unwrap_or(here.x);
        // En la primera fila visual, ↑ no tiene adónde subir: se avisa (`Edge`).
        let at_edge = here.y < self.line_height * 0.5;
        let target = self.vertical(-1);
        self.move_to(target, cx);
        self.goal_x = Some(goal);
        if at_edge {
            cx.emit(Edge { up: true });
        }
    }

    fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        let here = self.point_for(self.cursor_offset());
        let goal = self.goal_x.unwrap_or(here.x);
        // En la última fila visual, ↓ tampoco tiene adónde bajar.
        let at_edge = here.y + self.line_height * 1.5 > self.text_height();
        let target = self.vertical(1);
        self.move_to(target, cx);
        self.goal_x = Some(goal);
        if at_edge {
            cx.emit(Edge { up: false });
        }
    }

    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.vertical(-1);
        self.select_to(target, cx);
    }

    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.vertical(1);
        self.select_to(target, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        let start = self.line_bounds(self.cursor_offset()).start;
        self.move_to(start, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        let end = self.line_bounds(self.cursor_offset()).end;
        self.move_to(end, cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        let start = self.line_bounds(self.cursor_offset()).start;
        self.select_to(start, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        let end = self.line_bounds(self.cursor_offset()).end;
        self.select_to(end, cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let target = if self.selected_range.is_empty() { previous_word_start(&self.content, self.cursor_offset()) } else { self.selected_range.start };
        self.move_to(target, cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        let target = if self.selected_range.is_empty() { next_word_end(&self.content, self.cursor_offset()) } else { self.selected_range.end };
        self.move_to(target, cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(previous_word_start(&self.content, self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(next_word_end(&self.content, self.cursor_offset()), cx);
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(previous_word_start(&self.content, self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete_word_right(&mut self, _: &DeleteWordRight, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(next_word_end(&self.content, self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    /// ⌘+Retroceso: borra hasta el principio de la línea (si ya está ahí, el salto de línea anterior).
    fn delete_to_line_start(&mut self, _: &DeleteToLineStart, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            let start = self.line_bounds(cursor).start;
            self.select_to(if start == cursor { self.previous_boundary(cursor) } else { start }, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn doc_start(&mut self, _: &DocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn doc_end(&mut self, _: &DocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_doc_start(&mut self, _: &SelectDocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_doc_end(&mut self, _: &SelectDocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_text_in_range(None, "\n", window, cx)
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.is_selecting = true;
        let offset = self.offset_for(self.local(event.position));
        if event.modifiers.shift {
            self.select_to(offset, cx);
        } else if event.click_count == 2 {
            // Doble clic: la palabra; triple clic: la línea entera.
            self.select_range(word_range(&self.content, offset), cx);
        } else if event.click_count >= 3 {
            self.select_range(self.line_bounds(offset), cx);
        } else {
            self.move_to(offset, cx)
        }
    }

    fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.selected_range = range;
        self.selection_reversed = false;
        self.goal_x = None;
        self.reveal_cursor = true;
        cx.notify()
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            let offset = self.offset_for(self.local(event.position));
            self.select_to(offset, cx);
        }
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(self.line_height).y;
        self.scroll_y -= delta;
        self.clamp_scroll();
        cx.notify();
    }

    fn clamp_scroll(&mut self) {
        let view = self.bounds.map_or(px(0.), |b| b.size.height);
        let max = (self.text_height() - view).max(px(0.));
        self.scroll_y = self.scroll_y.clamp(px(0.), max);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text.replace("\r\n", "\n"), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextArea {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        // Lo que se compone con el IME ya se guardó al empezar a componer.
        if self.marked_range.is_none() {
            self.record(new_text);
        }
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        self.marked_range.take();
        self.goal_x = None;
        self.reveal_cursor = true;
        cx.emit(Changed);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        if self.marked_range.is_none() {
            self.record(new_text);
        }
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.marked_range = if new_text.is_empty() {
            None
        } else {
            Some(range.start..range.start + new_text.len())
        };
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .map(|new_range| new_range.start + range.start..new_range.end + range.end)
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.reveal_cursor = true;
        cx.emit(Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let start = self.point_for(range.start);
        let end = self.point_for(range.end);
        Some(Bounds::from_corners(
            point(
                bounds.left() + start.x,
                bounds.top() + start.y - self.scroll_y,
            ),
            point(
                bounds.left() + end.x.max(start.x + px(1.)),
                bounds.top() + start.y - self.scroll_y + self.line_height,
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let offset = self.offset_for(self.local(position));
        Some(self.offset_to_utf16(offset))
    }
}

struct AreaElement {
    input: Entity<TextArea>,
}

struct PrepaintState {
    lines: Vec<(usize, WrappedLine)>,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
}

impl IntoElement for AreaElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl gpui::Element for AreaElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let line_height = window.line_height();
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let (content, placeholder, text_color, placeholder_color, marked, accent) = {
            let input = self.input.read(cx);
            (
                input.content.clone(),
                input.placeholder.clone(),
                input.text_color,
                input.placeholder_color,
                input.marked_range.clone(),
                input.accent,
            )
        };

        let (display, color) = if content.is_empty() {
            (placeholder, placeholder_color)
        } else {
            (content.clone(), text_color)
        };
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs: Vec<TextRun> = match marked.filter(|_| !content.is_empty()) {
            Some(marked) => vec![
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display.len() - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect(),
            None => vec![run],
        };

        let shaped = window
            .text_system()
            .shape_text(display.clone(), font_size, &runs, Some(bounds.size.width), None)
            .unwrap_or_default();
        // Cada línea lógica empieza tras el `\n` de la anterior.
        let mut start = 0;
        let lines: Vec<(usize, WrappedLine)> = shaped
            .into_iter()
            .map(|line| {
                let at = start;
                start += line.len() + 1;
                (at, line)
            })
            .collect();

        // Se guarda el diseño para ratón y teclado, y se ajusta el scroll.
        let rows = lines.iter().map(|(_, line)| line.wrap_boundaries().len() + 1).sum::<usize>().max(1);
        let (selected, cursor_offset, scroll_y, rows_changed) = self.input.update(cx, |input, _| {
            let rows_changed = input.rows != rows;
            input.rows = rows;
            if !content.is_empty() {
                input.layout = lines.clone();
            } else {
                input.layout = Vec::new();
            }
            input.bounds = Some(bounds);
            input.line_height = line_height;
            if input.reveal_cursor {
                input.reveal_cursor = false;
                let y = input.point_for(input.cursor_offset()).y;
                if y < input.scroll_y {
                    input.scroll_y = y;
                } else if y + line_height > input.scroll_y + bounds.size.height {
                    input.scroll_y = y + line_height - bounds.size.height;
                }
            }
            input.clamp_scroll();
            (
                input.selected_range.clone(),
                input.cursor_offset(),
                input.scroll_y,
                rows_changed,
            )
        });
        // La caja que la contiene toma su alto del cuadro anterior.
        if rows_changed {
            window.refresh();
        }

        let origin = point(bounds.left(), bounds.top() - scroll_y);
        let mut selection = Vec::new();
        let mut cursor = None;
        if !content.is_empty() {
            let input = self.input.read(cx);
            if selected.is_empty() {
                let p = input.point_for(cursor_offset);
                cursor = Some(fill(
                    Bounds::new(
                        point(origin.x + p.x, origin.y + p.y + px(1.)),
                        size(px(1.5), line_height - px(2.)),
                    ),
                    text_color,
                ));
            } else {
                // Un rectángulo por línea visual tocada por la selección.
                let first = input.point_for(selected.start);
                let last = input.point_for(selected.end);
                let rows = ((last.y - first.y) / line_height).round() as i32;
                for row in 0..=rows {
                    let y = first.y + line_height * row as f32;
                    let left = if row == 0 { first.x } else { px(0.) };
                    let right = if row == rows {
                        last.x
                    } else {
                        bounds.size.width
                    };
                    selection.push(fill(
                        Bounds::from_corners(
                            point(origin.x + left, origin.y + y),
                            point(origin.x + right.max(left + px(4.)), origin.y + y + line_height),
                        ),
                        accent.opacity(0.35),
                    ));
                }
            }
        } else {
            cursor = Some(fill(
                Bounds::new(
                    point(origin.x, origin.y + px(1.)),
                    size(px(1.5), line_height - px(2.)),
                ),
                text_color,
            ));
        }

        PrepaintState {
            lines,
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let line_height = window.line_height();
        let scroll_y = self.input.read(cx).scroll_y;
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for quad in prepaint.selection.drain(..) {
                window.paint_quad(quad);
            }
            let mut y = bounds.top() - scroll_y;
            for (_, line) in &prepaint.lines {
                let height = line.size(line_height).height;
                if y + height >= bounds.top() && y <= bounds.bottom() {
                    let _ = line.paint(
                        point(bounds.left(), y),
                        line_height,
                        TextAlign::Left,
                        Some(bounds),
                        window,
                        cx,
                    );
                }
                y += height;
            }
            if focus_handle.is_focused(window) {
                if let Some(cursor) = prepaint.cursor.take() {
                    window.paint_quad(cursor);
                }
            }
        });
    }
}

impl Render for TextArea {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .key_context(if self.suggesting { SUGGESTING_CONTEXT } else { KEY_CONTEXT })
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::delete_to_line_start))
            .on_action(cx.listener(Self::doc_start))
            .on_action(cx.listener(Self::doc_end))
            .on_action(cx.listener(Self::select_doc_start))
            .on_action(cx.listener(Self::select_doc_end))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::undo_text))
            .on_action(cx.listener(Self::redo_text))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .child(AreaElement { input: cx.entity() })
    }
}

impl Focusable for TextArea {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn lo_escrito_seguido_se_deshace_junto() {
        let t0 = Instant::now();
        // Una letra tras otra, sin pausa: el mismo paso.
        assert!(joins_previous(Some((t0, true)), true, t0 + Duration::from_millis(200)));
        // Tras una pausa larga, paso nuevo.
        assert!(!joins_previous(Some((t0, true)), true, t0 + Duration::from_millis(1500)));
        // Pegar, borrar o saltar de línea siempre abre un paso.
        assert!(!is_typing("hola"));
        assert!(!is_typing(""));
        assert!(!is_typing("\n"));
        assert!(is_typing("ñ"));
        assert!(!joins_previous(Some((t0, false)), true, t0));
        assert!(!joins_previous(None, true, t0));
    }

    #[test]
    fn el_doble_clic_toma_la_palabra_entera() {
        let text = "hola mundo";
        // Dentro de la palabra, en su borde izquierdo y en su borde derecho.
        assert_eq!(word_range(text, 2), 0..4);
        assert_eq!(word_range(text, 0), 0..4);
        assert_eq!(word_range(text, 4), 0..4);
        assert_eq!(word_range(text, 5), 5..10);
        assert_eq!(word_range(text, 10), 5..10);
        // Con tildes, la ñ y los números cuenta como parte de la palabra.
        assert_eq!(word_range("¿qué año 2026?", 4), 2..6);
        assert_eq!(word_range("¿qué año 2026?", 11), 7..11);
        assert_eq!(word_range("¿qué año 2026?", 14), 12..16);
        // Sobre espacios toma el tramo de espacios, y no cruza un salto de línea.
        assert_eq!(word_range("a   b", 2), 1..4);
        assert_eq!(word_range("hola\nmundo", 4), 0..4);
        assert_eq!(word_range("", 0), 0..0);
    }

    #[test]
    fn alt_flechas_saltan_de_palabra_en_palabra() {
        let text = "hola, mundo cruel";
        assert_eq!(next_word_end(text, 0), 4);
        assert_eq!(next_word_end(text, 4), 11);
        assert_eq!(next_word_end(text, 17), 17);
        assert_eq!(previous_word_start(text, 17), 12);
        assert_eq!(previous_word_start(text, 12), 6);
        // Salta la coma y el espacio que hay entre medio.
        assert_eq!(previous_word_start(text, 6), 0);
        assert_eq!(previous_word_start(text, 0), 0);
    }
}
