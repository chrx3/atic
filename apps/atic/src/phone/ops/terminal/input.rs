//! Lo que se teclea en el celular: en orden por `seq` y con los bytes que esperaría xterm.

use std::collections::BTreeMap;

use gpui::{Keystroke, Modifiers};

use crate::kit::console::key_bytes;

/// Con tantas entradas esperando una que falta, se sigue sin ella.
const MAX_WAITING: usize = 512;

/// Una tecla con nombre (o un carácter) y sus modificadores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub name: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// Caracteres tal cual.
    Text(String),
    /// Va entre marcas de pegado si el programa las pidió.
    Paste(String),
    Key(Key),
}

/// Las teclas con nombre que se entienden, además de un carácter suelto.
const NAMED: [&str; 26] = [
    "enter", "tab", "escape", "backspace", "delete", "up", "down", "left", "right", "home", "end", "pageup", "pagedown", "space", "f1", "f2",
    "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12",
];

/// Los bytes de una tecla, según si el programa puso las flechas en modo aplicación. `None` si
/// no se conoce.
pub fn key_input(key: &Key, app_cursor: bool) -> Option<Vec<u8>> {
    let modifiers = Modifiers { control: key.ctrl, alt: key.alt, shift: key.shift, ..Modifiers::default() };
    if NAMED.contains(&key.name.as_str()) {
        if key.name == "space" && !key.ctrl && !key.alt {
            return Some(b" ".to_vec());
        }
        return key_bytes(&Keystroke { modifiers, key: key.name.clone(), key_char: None }, app_cursor);
    }
    let mut chars = key.name.chars();
    let (c, None) = (chars.next()?, chars.next()) else {
        return None;
    };
    let mut bytes = if key.alt { vec![0x1b] } else { Vec::new() };
    if key.ctrl {
        bytes.push(match c.to_ascii_lowercase() {
            letter @ 'a'..='z' => letter as u8 - b'a' + 1,
            ' ' | '@' | '2' => 0,
            '[' | '3' => 27,
            '\\' | '4' => 28,
            ']' | '5' => 29,
            '^' | '6' => 30,
            '_' | '-' | '/' | '7' => 31,
            '?' | '8' => 127,
            _ => return None,
        });
    } else if key.shift {
        bytes.extend(c.to_uppercase().collect::<String>().into_bytes());
    } else {
        bytes.extend(c.to_string().into_bytes());
    }
    Some(bytes)
}

/// El orden de lo que llega de una consola: las operaciones se atienden a la vez y pueden
/// llegar cruzadas o repetidas.
#[derive(Debug)]
pub struct Queue {
    /// El `seq` que toca escribir.
    next: u64,
    waiting: BTreeMap<u64, Input>,
    /// El celular volvió a pedir la lista o se cortó: puede haber partido de nuevo desde 1.
    pub fresh: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self { next: 1, waiting: BTreeMap::new(), fresh: false }
    }
}

impl Queue {
    /// Suma una entrada y devuelve lo que ya se puede escribir, en orden.
    pub fn push(&mut self, seq: u64, input: Input) -> Vec<Input> {
        // La app se cerró y volvió a contar desde 1: sin esto, todo lo nuevo se botaría por
        // repetido. Con 1 o 2 escritas puede ser un reintento, y no se escribe dos veces.
        if std::mem::take(&mut self.fresh) && seq == 1 && self.next > 2 {
            self.next = 1;
            self.waiting.clear();
        }
        if seq >= self.next {
            self.waiting.entry(seq).or_insert(input);
        }
        let mut ready = self.drain();
        if self.waiting.len() > MAX_WAITING {
            ready.extend(self.skip(self.next));
        }
        ready
    }

    /// El `seq` que se espera, si hay entradas detenidas por él.
    pub fn missing(&self) -> Option<u64> {
        (!self.waiting.is_empty()).then_some(self.next)
    }

    /// Se sigue sin `expected` si todavía es el que falta.
    pub fn skip(&mut self, expected: u64) -> Vec<Input> {
        match self.waiting.keys().next() {
            Some(&first) if self.next == expected => {
                self.next = first;
                self.drain()
            }
            _ => Vec::new(),
        }
    }

    fn drain(&mut self) -> Vec<Input> {
        let mut ready = Vec::new();
        while let Some(input) = self.waiting.remove(&self.next) {
            ready.push(input);
            self.next = self.next.saturating_add(1);
        }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Input {
        Input::Text(t.into())
    }

    fn key(name: &str, ctrl: bool, alt: bool, shift: bool) -> Key {
        Key { name: name.into(), ctrl, alt, shift }
    }

    #[test]
    fn las_teclas_salen_como_en_xterm() {
        let bytes = |k: Key, app: bool| key_input(&k, app);
        assert_eq!(bytes(key("enter", false, false, false), false), Some(b"\r".to_vec()));
        assert_eq!(bytes(key("up", false, false, false), false), Some(b"\x1b[A".to_vec()));
        assert_eq!(bytes(key("up", false, false, false), true), Some(b"\x1bOA".to_vec()));
        assert_eq!(bytes(key("right", true, false, false), false), Some(b"\x1b[1;5C".to_vec()));
        assert_eq!(bytes(key("tab", false, false, true), false), Some(b"\x1b[Z".to_vec()));
        assert_eq!(bytes(key("space", false, false, false), false), Some(b" ".to_vec()));
        assert_eq!(bytes(key("f12", false, false, false), false), Some(b"\x1b[24~".to_vec()));
        assert_eq!(bytes(key("c", true, false, false), false), Some(vec![3]));
        assert_eq!(bytes(key("C", true, true, false), false), Some(vec![0x1b, 3]));
        assert_eq!(bytes(key("b", false, true, false), false), Some(b"\x1bb".to_vec()));
        assert_eq!(bytes(key("ñ", false, false, true), false), Some("Ñ".as_bytes().to_vec()));
        assert_eq!(bytes(key("-", true, false, false), false), Some(vec![31]));
        assert_eq!(bytes(key("borrar todo", false, false, false), false), None);
        assert_eq!(bytes(key("", false, false, false), false), None);
        assert_eq!(bytes(key("ñ", true, false, false), false), None);
    }

    #[test]
    fn lo_cruzado_espera_y_lo_repetido_se_bota() {
        let mut queue = Queue::default();
        assert!(queue.push(2, text("b")).is_empty());
        assert_eq!(queue.missing(), Some(1));
        assert_eq!(queue.push(1, text("a")), vec![text("a"), text("b")]);
        assert_eq!(queue.missing(), None);
        assert!(queue.push(1, text("a")).is_empty());
        assert!(queue.push(2, text("b")).is_empty());
        assert_eq!(queue.push(3, text("c")), vec![text("c")]);
    }

    #[test]
    fn lo_que_no_llega_se_salta() {
        let mut queue = Queue::default();
        assert!(queue.push(3, text("c")).is_empty());
        assert!(queue.push(5, text("e")).is_empty());
        assert_eq!(queue.skip(1), vec![text("c")]);
        assert_eq!(queue.missing(), Some(4));
        // El aviso viejo ya no vale: se avanzó desde entonces.
        assert!(queue.skip(1).is_empty());
        // Lo que se saltó y llega tarde no se escribe.
        assert!(queue.push(2, text("b")).is_empty());
        assert_eq!(queue.skip(4), vec![text("e")]);
    }

    #[test]
    fn si_la_app_parte_de_nuevo_se_vuelve_a_contar() {
        let mut queue = Queue::default();
        for seq in 1..=5 {
            queue.push(seq, text("x"));
        }
        // Sin haber vuelto a pedir la lista, un 1 es un repetido.
        assert!(queue.push(1, text("a")).is_empty());
        queue.fresh = true;
        assert_eq!(queue.push(1, text("a")), vec![text("a")]);
        assert_eq!(queue.push(2, text("b")), vec![text("b")]);
        // La que sigue contando desde donde iba no se ve afectada.
        queue.fresh = true;
        assert_eq!(queue.push(3, text("c")), vec![text("c")]);
    }
}
