//! La pantalla de una consola como la ve el celular: cada fila son tramos (`runs`) de texto con
//! el mismo color y estilo. Todo aquí es puro, sobre celdas de `alacritty_terminal`.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use serde::{Serialize, Serializer};

use crate::kit::console::Console;

/// Cuántos caracteres combinados se mandan por celda: el emulador no pone tope y un texto
/// armado para eso haría crecer la pantalla sin fin.
const MAX_COMBINING: usize = 8;
/// El título lo pone el programa (OSC 0/2), sin tope: uno gigante no dejaría pasar la pantalla.
const MAX_TITLE: usize = 200;

/// El título de la consola, acotado.
pub fn title_of(console: &Console) -> Option<String> {
    console.title().map(|title| title.chars().take(MAX_TITLE).collect())
}

/// Un color de celda: de la paleta, o exacto.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    Index(u8),
    Rgb(u8, u8, u8),
}

impl Serialize for Paint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Paint::Index(index) => serializer.serialize_u8(index),
            Paint::Rgb(r, g, b) => serializer.serialize_str(&format!("#{r:02x}{g:02x}{b:02x}")),
        }
    }
}

const BOLD: u8 = 1;
const DIM: u8 = 2;
const ITALIC: u8 = 4;
const UNDERLINE: u8 = 8;
const STRIKE: u8 = 16;
const INVERSE: u8 = 32;

/// Los estilos de un tramo, con las letras del contrato.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style(u8);

impl Style {
    fn is_empty(&self) -> bool {
        self.0 == 0
    }
    /// Con esto, un espacio se ve aunque no tenga fondo.
    fn marks_spaces(&self) -> bool {
        self.0 & (UNDERLINE | STRIKE | INVERSE) != 0
    }
    fn letters(&self) -> String {
        [(BOLD, 'b'), (DIM, 'd'), (ITALIC, 'i'), (UNDERLINE, 'u'), (STRIKE, 'x'), (INVERSE, 'r')]
            .iter()
            .filter(|(bit, _)| self.0 & bit != 0)
            .map(|(_, letter)| *letter)
            .collect()
    }
}

impl Serialize for Style {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.letters())
    }
}

/// Un tramo de una fila: desde la columna `c`, con los mismos colores y estilo.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Run {
    pub c: usize,
    pub t: String,
    /// 2 si son caracteres de ancho doble.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f: Option<Paint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<Paint>,
    #[serde(skip_serializing_if = "Style::is_empty")]
    pub s: Style,
    /// Cuántas columnas ocupa (no se manda: los combinados no ocupan y el texto no lo dice).
    #[serde(skip)]
    cells: usize,
}

pub type Row = Vec<Run>;

/// Cuánto detalle lleva la pantalla: se baja cuando no cabe en un mensaje. El texto no se pierde.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    Full,
    /// Los colores exactos pasan a la paleta de 256.
    Palette,
    /// Sin colores.
    Plain,
    /// Solo el texto.
    Text,
}

pub const DETAILS: [Detail; 4] = [Detail::Full, Detail::Palette, Detail::Plain, Detail::Text];

/// Suma `piece` (que ocupa `cells` columnas desde `run.c`) al último tramo si es la
/// continuación con el mismo aspecto, o abre uno nuevo.
fn push(row: &mut Row, piece: Run) {
    match row.last_mut() {
        Some(last) if last.c + last.cells == piece.c && (last.w, last.f, last.b, last.s) == (piece.w, piece.f, piece.b, piece.s) => {
            last.t.push_str(&piece.t);
            last.cells += piece.cells;
        }
        _ => row.push(piece),
    }
}

/// Los espacios sin fondo ni marca del principio y del final de un tramo no se ven: lo que
/// falta de la fila son espacios.
fn trim(mut row: Row) -> Row {
    row.retain_mut(|run| {
        if run.b.is_some() || run.s.marks_spaces() || run.w.is_some() {
            return true;
        }
        let end = run.t.trim_end_matches(' ').len();
        run.cells -= run.t.len() - end;
        run.t.truncate(end);
        let lead = run.t.len() - run.t.trim_start_matches(' ').len();
        run.t.drain(..lead);
        run.c += lead;
        run.cells -= lead;
        !run.t.is_empty()
    });
    row
}

/// El color de una celda, o `None` si es el del tema. Lo que el programa redefinió (OSC 4, 10,
/// 11) va exacto: la paleta del celular no lo tiene.
fn paint(color: Color, colors: &Colors) -> Option<Paint> {
    let exact = |rgb: alacritty_terminal::vte::ansi::Rgb| Paint::Rgb(rgb.r, rgb.g, rgb.b);
    match color {
        Color::Spec(rgb) => Some(exact(rgb)),
        Color::Indexed(index) => Some(colors[index as usize].map_or(Paint::Index(index), exact)),
        Color::Named(named) => {
            if let Some(rgb) = colors[named] {
                return Some(exact(rgb));
            }
            let index = named as usize;
            if index < 16 {
                return Some(Paint::Index(index as u8));
            }
            // Los apagados (`DimBlack`…) son el normal más el estilo `d`.
            let dim = NamedColor::DimBlack as usize;
            (dim..dim + 8).contains(&index).then(|| Paint::Index((index - dim) as u8))
        }
    }
}

fn style(flags: Flags) -> Style {
    let underlines = Flags::UNDERLINE | Flags::DOUBLE_UNDERLINE | Flags::UNDERCURL | Flags::DOTTED_UNDERLINE | Flags::DASHED_UNDERLINE;
    let mut bits = 0;
    for (flag, bit) in [(Flags::BOLD, BOLD), (Flags::DIM, DIM), (Flags::ITALIC, ITALIC), (Flags::STRIKEOUT, STRIKE), (Flags::INVERSE, INVERSE)] {
        if flags.contains(flag) {
            bits |= bit;
        }
    }
    if flags.intersects(underlines) {
        bits |= UNDERLINE;
    }
    Style(bits)
}

/// Una fila de celdas como tramos.
pub fn runs<'a>(cells: impl IntoIterator<Item = &'a Cell>, colors: &Colors) -> Row {
    let mut row = Row::new();
    for (col, cell) in cells.into_iter().enumerate() {
        // La segunda mitad de un ancho doble ya va con la primera.
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let wide = cell.flags.contains(Flags::WIDE_CHAR);
        let (f, b, s) = (paint(cell.fg, colors), paint(cell.bg, colors), style(cell.flags));
        let mut text = String::new();
        // Lo escondido (SGR 8, una clave que se teclea) no sale: van espacios en su lugar.
        if cell.flags.contains(Flags::HIDDEN) {
            let cells = if wide { 2 } else { 1 };
            text.extend(std::iter::repeat_n(' ', cells));
            push(&mut row, Run { c: col, t: text, w: None, f, b, s, cells });
            continue;
        }
        // Un tabulador queda guardado en la celda donde empezó.
        text.push(if cell.c.is_control() { ' ' } else { cell.c });
        text.extend(cell.zerowidth().into_iter().flatten().take(MAX_COMBINING));
        push(&mut row, Run { c: col, t: text, w: wide.then_some(2), f, b, s, cells: if wide { 2 } else { 1 } });
    }
    trim(row)
}

/// Un color exacto como el más parecido de la paleta de 256 (cubo 6×6×6 y grises).
fn nearest(paint: Paint) -> Paint {
    let Paint::Rgb(r, g, b) = paint else {
        return paint;
    };
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let level = |v: u8| (0..6).min_by_key(|&i| LEVELS[i].abs_diff(v)).unwrap_or(0);
    let distance = |x: u8, y: u8, z: u8| [(x, r), (y, g), (z, b)].iter().map(|&(a, c)| u32::from(a.abs_diff(c)).pow(2)).sum::<u32>();
    let (cr, cg, cb) = (level(r), level(g), level(b));
    let average = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let gray = (average.saturating_sub(3) / 10).min(23) as u8;
    let shade = 8 + gray * 10;
    if distance(shade, shade, shade) < distance(LEVELS[cr], LEVELS[cg], LEVELS[cb]) {
        Paint::Index(232 + gray)
    } else {
        Paint::Index((16 + 36 * cr + 6 * cg + cb) as u8)
    }
}

/// La misma fila con menos detalle, juntando lo que quedó igual.
pub fn degrade(row: &[Run], detail: Detail) -> Row {
    if detail == Detail::Full {
        return row.to_vec();
    }
    let mut out = Row::new();
    for run in row {
        let mut run = run.clone();
        match detail {
            Detail::Full => {}
            Detail::Palette => (run.f, run.b) = (run.f.map(nearest), run.b.map(nearest)),
            Detail::Plain => (run.f, run.b) = (None, None),
            Detail::Text => (run.f, run.b, run.s) = (None, None, Style::default()),
        }
        push(&mut out, run);
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub visible: bool,
}

/// Una foto de la consola, con todo el detalle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Screen {
    pub cols: usize,
    pub rows: Vec<Row>,
    pub cursor: Cursor,
    /// Cuántas líneas hay sobre la pantalla.
    pub history: usize,
    pub alt: bool,
    pub title: Option<String>,
    pub running: bool,
    pub exit_code: Option<i32>,
}

impl Screen {
    /// Lo que hay en la pantalla ahora. No mueve la vista: nadie la sube en estas consolas.
    pub fn read(console: &Console) -> Self {
        let running = !console.exited();
        let title = title_of(console);
        let exit_code = console.exit_code();
        let term = console.term.lock();
        let grid = term.grid();
        let cols = grid.columns();
        let rows = (0..grid.screen_lines())
            .map(|line| runs((0..cols).map(|col| &grid[Line(line as i32)][Column(col)]), term.colors()))
            .collect();
        let point = grid.cursor.point;
        Self {
            cols,
            rows,
            cursor: Cursor { row: point.line.0.max(0) as usize, col: point.column.0, visible: term.mode().contains(TermMode::SHOW_CURSOR) },
            history: grid.history_size(),
            alt: term.mode().contains(TermMode::ALT_SCREEN),
            title,
            running,
            exit_code,
        }
    }

    /// Las filas distintas de las de `before`.
    pub fn changed_rows(&self, before: &Screen) -> Vec<usize> {
        (0..self.rows.len()).filter(|&row| before.rows.get(row) != Some(&self.rows[row])).collect()
    }

    /// Si cambió algo fuera de las filas (el cursor, el título, que terminó…).
    pub fn meta_changed(&self, before: &Screen) -> bool {
        (self.cursor, self.history, self.alt, &self.title, self.running, self.exit_code)
            != (before.cursor, before.history, before.alt, &before.title, before.running, before.exit_code)
    }
}

#[derive(Debug, Serialize)]
pub struct HistoryLine {
    pub row: usize,
    pub runs: Row,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Patch<'a> {
    id: &'a str,
    epoch: u64,
    rev: u64,
    reset: bool,
    cols: usize,
    rows: usize,
    cursor: Cursor,
    lines: Vec<HistoryLine>,
    history: usize,
    alt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
}

/// La pantalla (o sus filas `rows`) como va al celular, con el detalle que quepa en `limit` bytes.
pub fn patch(screen: &Screen, id: &str, epoch: u64, rev: u64, reset: bool, rows: &[usize], limit: usize) -> String {
    let mut body = String::new();
    for detail in DETAILS {
        let patch = Patch {
            id,
            epoch,
            rev,
            reset,
            cols: screen.cols,
            rows: screen.rows.len(),
            cursor: screen.cursor,
            lines: rows.iter().map(|&row| HistoryLine { row, runs: degrade(&screen.rows[row], detail) }).collect(),
            history: screen.history,
            alt: screen.alt,
            title: screen.title.as_deref(),
            running: screen.running,
            exit_code: screen.exit_code,
        };
        // Los campos son números, texto y listas: no puede fallar.
        body = serde_json::to_string(&patch).unwrap_or_default();
        if body.len() <= limit {
            break;
        }
    }
    body
}

/// Una página de la historia: desde la línea que está sobre `before`, hacia arriba (1 es la que
/// está justo sobre la pantalla). Devuelve las líneas y el `before` de la que sigue.
pub fn history(console: &Console, before: usize, limit: usize, budget: usize) -> (Vec<HistoryLine>, Option<usize>) {
    let term = console.term.lock();
    let grid = term.grid();
    let (cols, history) = (grid.columns(), grid.history_size());
    let mut lines: Vec<HistoryLine> = Vec::new();
    let mut size = 0;
    let mut row = before;
    while lines.len() < limit && row < history {
        let cells = (0..cols).map(|col| &grid[Line(-(row as i32) - 1)][Column(col)]);
        let full = runs(cells, term.colors());
        // Una sola línea cabe de sobra con todo el detalle; el total se corta por página.
        let bytes = serde_json::to_string(&full).map_or(0, |json| json.len() + 24);
        if size + bytes > budget && !lines.is_empty() {
            break;
        }
        size += bytes;
        row += 1;
        lines.push(HistoryLine { row, runs: full });
    }
    let next = (row < history && !lines.is_empty()).then_some(row);
    (lines, next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::Rgb;

    fn cell(c: char) -> Cell {
        Cell { c, ..Cell::default() }
    }

    fn line(text: &str, cols: usize) -> Vec<Cell> {
        text.chars().chain(std::iter::repeat(' ')).take(cols).map(cell).collect()
    }

    fn json(row: &Row) -> String {
        serde_json::to_string(row).unwrap()
    }

    #[test]
    fn las_filas_van_sin_los_espacios_que_no_se_ven() {
        let colors = Colors::default();
        assert_eq!(json(&runs(&line("", 10), &colors)), "[]");
        assert_eq!(json(&runs(&line("  hola mundo", 30), &colors)), r#"[{"c":2,"t":"hola mundo"}]"#);
        // Un fondo de color se ve aunque sean espacios.
        let mut cells = line("a", 4);
        cells[2].bg = Color::Named(NamedColor::Red);
        assert_eq!(json(&runs(&cells, &colors)), r#"[{"c":0,"t":"a"},{"c":2,"t":" ","b":1}]"#);
    }

    #[test]
    fn los_colores_y_estilos_parten_tramos() {
        let colors = Colors::default();
        let mut cells = line("abcdef", 6);
        cells[1].fg = Color::Named(NamedColor::BrightGreen);
        cells[2].fg = Color::Named(NamedColor::BrightGreen);
        cells[3].fg = Color::Indexed(200);
        cells[4].fg = Color::Spec(Rgb { r: 1, g: 2, b: 255 });
        cells[4].flags = Flags::BOLD | Flags::UNDERCURL;
        cells[5].fg = Color::Named(NamedColor::DimRed);
        cells[5].flags = Flags::DIM | Flags::INVERSE | Flags::STRIKEOUT | Flags::ITALIC;
        assert_eq!(
            json(&runs(&cells, &colors)),
            r##"[{"c":0,"t":"a"},{"c":1,"t":"bc","f":10},{"c":3,"t":"d","f":200},{"c":4,"t":"e","f":"#0102ff","s":"bu"},{"c":5,"t":"f","f":1,"s":"dixr"}]"##
        );
    }

    #[test]
    fn lo_que_redefinio_el_programa_va_exacto() {
        let mut colors = Colors::default();
        colors[NamedColor::Red] = Some(Rgb { r: 10, g: 20, b: 30 });
        colors[NamedColor::Foreground] = Some(Rgb { r: 255, g: 0, b: 0 });
        colors[200] = Some(Rgb { r: 0, g: 255, b: 0 });
        let mut cells = line("abc", 3);
        cells[1].fg = Color::Named(NamedColor::Red);
        cells[2].fg = Color::Indexed(200);
        assert_eq!(
            json(&runs(&cells, &colors)),
            r##"[{"c":0,"t":"a","f":"#ff0000"},{"c":1,"t":"b","f":"#0a141e"},{"c":2,"t":"c","f":"#00ff00"}]"##
        );
    }

    #[test]
    fn anchos_dobles_combinados_y_escondidos() {
        let colors = Colors::default();
        let mut cells = line("", 10);
        for (col, c) in [(0, '漢'), (2, '字')] {
            cells[col] = cell(c);
            cells[col].flags = Flags::WIDE_CHAR;
            cells[col + 1].flags = Flags::WIDE_CHAR_SPACER;
        }
        cells[4] = cell('e');
        cells[4].push_zerowidth('\u{301}');
        cells[5] = cell('s');
        cells[5].flags = Flags::HIDDEN;
        cells[6] = cell('\t');
        cells[7] = cell('z');
        let row = runs(&cells, &colors);
        assert_eq!(json(&row), "[{\"c\":0,\"t\":\"漢字\",\"w\":2},{\"c\":4,\"t\":\"e\u{301}  z\"}]");
        // Un ancho doble escondido son dos espacios: lo que sigue queda en su columna.
        let mut cells = line("", 4);
        cells[0] = cell('漢');
        cells[0].flags = Flags::WIDE_CHAR | Flags::HIDDEN;
        cells[1].flags = Flags::WIDE_CHAR_SPACER;
        cells[2] = cell('x');
        assert_eq!(json(&runs(&cells, &colors)), r#"[{"c":2,"t":"x"}]"#);
    }

    #[test]
    fn con_menos_detalle_se_juntan_tramos_y_no_se_pierde_texto() {
        let colors = Colors::default();
        let mut cells = line("abcd", 4);
        for (i, cell) in cells.iter_mut().enumerate() {
            cell.fg = Color::Spec(Rgb { r: 250 + i as u8, g: 0, b: 0 });
        }
        cells[3].flags = Flags::BOLD;
        let full = runs(&cells, &colors);
        assert_eq!(full.len(), 4);
        assert_eq!(json(&degrade(&full, Detail::Palette)), r#"[{"c":0,"t":"abc","f":196},{"c":3,"t":"d","f":196,"s":"b"}]"#);
        assert_eq!(json(&degrade(&full, Detail::Plain)), r#"[{"c":0,"t":"abc"},{"c":3,"t":"d","s":"b"}]"#);
        assert_eq!(json(&degrade(&full, Detail::Text)), r#"[{"c":0,"t":"abcd"}]"#);
        assert_eq!(nearest(Paint::Rgb(128, 128, 128)), Paint::Index(244));
    }

    #[test]
    fn la_pantalla_mas_grande_a_todo_color_cabe_en_un_mensaje() {
        let colors = Colors::default();
        let rows: Vec<Row> = (0..200)
            .map(|row| {
                let cells: Vec<Cell> = (0..400usize)
                    .map(|col| {
                        let mut c = cell('x');
                        c.fg = Color::Spec(Rgb { r: row as u8, g: col as u8, b: 1 });
                        c.bg = Color::Spec(Rgb { r: col as u8, g: row as u8, b: 200 });
                        c.flags = if col % 2 == 0 { Flags::BOLD | Flags::UNDERLINE } else { Flags::ITALIC };
                        c
                    })
                    .collect();
                runs(&cells, &colors)
            })
            .collect();
        let screen = Screen { cols: 400, rows, ..Screen::default() };
        let all: Vec<usize> = (0..200).collect();
        let body = patch(&screen, "t1", 1, 1, true, &all, atic_sync::MAX_CODE_RESULT);
        assert!(body.len() <= atic_sync::MAX_CODE_RESULT, "{}", body.len());
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let text: usize = value["lines"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|line| line["runs"].as_array().unwrap())
            .map(|run| run["t"].as_str().unwrap().len())
            .sum();
        assert_eq!(text, 400 * 200);
    }

    #[test]
    fn la_diferencia_trae_solo_las_filas_que_cambiaron() {
        let colors = Colors::default();
        let row = |text: &str| runs(&line(text, 10), &colors);
        let before = Screen { cols: 10, rows: vec![row("uno"), row("dos"), row("")], ..Screen::default() };
        let mut now = before.clone();
        assert!(now.changed_rows(&before).is_empty() && !now.meta_changed(&before));
        now.rows[1] = row("DOS");
        assert_eq!(now.changed_rows(&before), vec![1]);
        assert!(!now.meta_changed(&before));
        now.cursor.col = 3;
        assert!(now.meta_changed(&before));
        // Una fila que se vacía también viaja.
        now.rows[0] = Row::new();
        assert_eq!(now.changed_rows(&before), vec![0, 1]);
    }
}
