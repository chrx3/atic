//! El toque del celular sobre la pantalla compartida, como máquina de estados pura:
//! entra un dedo (id, fase, posición 0..1 sobre el cuadro compartido, presión) y un
//! instante, y sale una lista de acciones para la capa del sistema.
//!
//! macOS no tiene inyección táctil pública, así que la pill emula: un dedo es el
//! puntero con el botón izquierdo; dos dedos son la rueda según el centro de los
//! dos. Para que un segundo dedo que llega enseguida no deje un clic espurio, la
//! bajada del primero espera hasta que el dedo se mueva más de un umbral, se levante
//! (entonces fue un toque completo: bajar y subir al tiro) o pasen
//! [`ESPERA_SEGUNDO_DEDO`]; [`MaquinaToque::tick`] hace ese vencimiento si el dedo
//! no se mueve. En Windows la misma máquina lleva la cuenta de contactos para
//! `InjectTouchInput`, y estas acciones quedan de respaldo si la inyección falla.
//!
//! Sin dependencias de otros módulos a propósito: se puede probar con
//! `rustc --test touch_input.rs`.

use std::time::{Duration, Instant};

/// Cuánto se espera la bajada del primer dedo por si llega un segundo.
pub const ESPERA_SEGUNDO_DEDO: Duration = Duration::from_millis(70);
/// Movimiento (en el cuadro 0..1) que ya cuenta como arrastre y baja al tiro.
pub const UMBRAL_MOVIMIENTO: f32 = 0.01;
/// Unidades de rueda (píxeles de `InputEvent::Scroll`) por cada cuadro entero que
/// recorre el centro. Salen enteras; lo que falta para una queda en `centro_previo`.
const ESCALA_RUEDA: f32 = 1000.0;
/// Dígitos que valen (el protocolo no acepta 10 ni más, ver `InputEvent::Touch`).
const MAX_DEDOS: u32 = 10;

/// En qué va un dedo (espejo de `atic_sync::TouchPhase`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaseToque {
    Down,
    Move,
    Up,
    Cancel,
}

/// Lo que la capa del sistema tiene que hacer, en orden.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AccionToque {
    /// Poner el puntero en (`x`, `y`) del cuadro compartido (con el botón abajo
    /// esto ya es arrastrar).
    MoverA { x: f32, y: f32 },
    BajarIzquierdo,
    SubirIzquierdo,
    /// Rueda en el sentido del panel táctil del celular: los dedos que suben bajan
    /// por la página (`dy` positivo), como si arrastraran el contenido.
    Rueda { dx: f32, dy: f32 },
}

/// Un dedo apoyado ahora, tal como va en una lista de contactos (Windows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactoToque {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

#[derive(Clone, Copy)]
struct Contacto {
    id: u32,
    x: f32,
    y: f32,
    /// Dónde se apoyó: ahí parte el arrastre, aunque la bajada se mande después.
    origen: (f32, f32),
    pressure: f32,
    desde: Instant,
    /// La bajada del mouse ya se mandó.
    bajado: bool,
    /// Esperando el plazo del segundo dedo (bajada todavía no mandada).
    pendiente: bool,
    /// Fue parte de un gesto de dos dedos: al quedar solo no vuelve a ser mouse,
    /// para no soltar un clic a mitad del gesto.
    fue_doble: bool,
}

impl Contacto {
    /// La bajada atrasada: aprieta donde se apoyó el dedo y sigue hasta donde va
    /// ahora, para que el arrastre tome lo que había bajo el dedo.
    fn bajar(&mut self) -> Vec<AccionToque> {
        self.pendiente = false;
        self.bajado = true;
        let (x, y) = self.origen;
        let mut acciones = vec![AccionToque::MoverA { x, y }, AccionToque::BajarIzquierdo];
        if (self.x, self.y) != self.origen {
            acciones.push(AccionToque::MoverA { x: self.x, y: self.y });
        }
        acciones
    }
}

/// La cuenta de los dedos y de qué se mandó ya. Ver el módulo.
#[derive(Default)]
pub struct MaquinaToque {
    contactos: Vec<Contacto>,
    centro_previo: Option<(f32, f32)>,
}

impl MaquinaToque {
    pub const fn new() -> Self {
        Self { contactos: Vec::new(), centro_previo: None }
    }

    /// Un evento de un dedo. `x`, `y` de 0 a 1 sobre el cuadro compartido (un
    /// margen chico por el redondeo vale y se recorta; NaN o fuera de ahí se ignora,
    /// igual que un id que no bajó, uno repetido o uno de más). Levantar o cancelar
    /// vale siempre, con la última posición buena: si no, el dedo quedaría pegado.
    pub fn evento(&mut self, id: u32, fase: FaseToque, x: f32, y: f32, pressure: f32, ahora: Instant) -> Vec<AccionToque> {
        if id >= MAX_DEDOS {
            return Vec::new();
        }
        let ultima = self.contactos.iter().find(|c| c.id == id).map(|c| (c.x, c.y));
        let (x, y) = match (en_el_cuadro(x, y), fase, ultima) {
            (Some(xy), ..) => xy,
            (None, FaseToque::Up | FaseToque::Cancel, Some(xy)) => xy,
            _ => return Vec::new(),
        };
        let termina = matches!(fase, FaseToque::Up | FaseToque::Cancel);
        if !pressure.is_finite() && !termina {
            return Vec::new();
        }
        let pressure = if pressure.is_finite() { pressure } else { 0.0 };
        let pressure = pressure.clamp(0.0, 1.0);
        match fase {
            FaseToque::Down => self.bajada(id, x, y, pressure, ahora),
            FaseToque::Move => self.movimiento(id, x, y, pressure, ahora),
            FaseToque::Up => self.levantada(id, x, y, pressure),
            FaseToque::Cancel => self.cancelada(id),
        }
    }

    /// Vence el plazo del primer dedo si sigue apoyado y solo: baja el botón.
    /// Sin nada pendiente no hace nada.
    pub fn tick(&mut self, ahora: Instant) -> Vec<AccionToque> {
        if self.contactos.len() == 1 {
            let contacto = &mut self.contactos[0];
            if contacto.pendiente && ahora.duration_since(contacto.desde) >= ESPERA_SEGUNDO_DEDO {
                return contacto.bajar();
            }
        }
        Vec::new()
    }

    /// Suelta todo y deja la máquina como nueva: al cancelar, al perderse la
    /// conexión o al terminar de compartir. Si el botón iba abajo, sale la subida.
    pub fn soltar_todo(&mut self) -> Vec<AccionToque> {
        let acciones = if self.contactos.iter().any(|c| c.bajado) {
            vec![AccionToque::SubirIzquierdo]
        } else {
            Vec::new()
        };
        self.contactos.clear();
        self.centro_previo = None;
        acciones
    }

    /// Los dedos apoyados ahora (pendiente o bajado: físicamente están).
    pub fn contactos(&self) -> Vec<ContactoToque> {
        self.contactos
            .iter()
            .map(|c| ContactoToque { id: c.id, x: c.x, y: c.y, pressure: c.pressure })
            .collect()
    }

    fn bajada(&mut self, id: u32, x: f32, y: f32, pressure: f32, ahora: Instant) -> Vec<AccionToque> {
        // Un id que ya bajó no baja dos veces: su «Down» repetido es un movimiento.
        if self.contactos.iter().any(|c| c.id == id) {
            return self.movimiento(id, x, y, pressure, ahora);
        }
        let pendiente = self.contactos.is_empty();
        self.contactos.push(Contacto {
            id,
            x,
            y,
            origen: (x, y),
            pressure,
            desde: ahora,
            bajado: false,
            pendiente,
            fue_doble: false,
        });
        if self.contactos.len() == 1 {
            return Vec::new();
        }
        // Segundo dedo: el mouse se suelta si iba abajo y nadie vuelve a bajarlo.
        let mut acciones = Vec::new();
        for contacto in &mut self.contactos {
            if contacto.bajado {
                contacto.bajado = false;
                acciones.push(AccionToque::SubirIzquierdo);
            }
            contacto.pendiente = false;
            contacto.fue_doble = true;
        }
        self.centro_previo = self.centro();
        // El puntero va al centro una sola vez, para que la rueda caiga ahí; si
        // siguiera a los dedos, se movería debajo de lo que se desplaza.
        if let Some((x, y)) = self.centro_previo {
            acciones.push(AccionToque::MoverA { x, y });
        }
        acciones
    }

    fn movimiento(&mut self, id: u32, x: f32, y: f32, pressure: f32, ahora: Instant) -> Vec<AccionToque> {
        let Some(i) = self.contactos.iter().position(|c| c.id == id) else {
            return Vec::new();
        };
        let contacto = &mut self.contactos[i];
        contacto.x = x;
        contacto.y = y;
        contacto.pressure = pressure;
        if self.contactos.len() >= 2 {
            // Dos dedos: la rueda sigue al centro, en el mismo sentido que el panel
            // táctil del celular (lo anterior menos lo de ahora).
            let centro = self.centro().unwrap_or((x, y));
            let previo = self.centro_previo.get_or_insert(centro);
            let dx = ((previo.0 - centro.0) * ESCALA_RUEDA).trunc();
            let dy = ((previo.1 - centro.1) * ESCALA_RUEDA).trunc();
            if (dx, dy) == (0.0, 0.0) {
                return Vec::new();
            }
            previo.0 -= dx / ESCALA_RUEDA;
            previo.1 -= dy / ESCALA_RUEDA;
            return vec![AccionToque::Rueda { dx, dy }];
        }
        let contacto = &mut self.contactos[i];
        if contacto.pendiente {
            let (ox, oy) = contacto.origen;
            let se_movio = (x - ox).abs().max((y - oy).abs()) > UMBRAL_MOVIMIENTO;
            let vencio = ahora.duration_since(contacto.desde) >= ESPERA_SEGUNDO_DEDO;
            if se_movio || vencio {
                return contacto.bajar();
            }
            Vec::new()
        } else if contacto.bajado {
            vec![AccionToque::MoverA { x, y }]
        } else {
            // El que quedó tras levantar el segundo dedo: no vuelve a ser mouse.
            Vec::new()
        }
    }

    fn levantada(&mut self, id: u32, x: f32, y: f32, pressure: f32) -> Vec<AccionToque> {
        let Some(i) = self.contactos.iter().position(|c| c.id == id) else {
            return Vec::new();
        };
        if self.contactos.len() >= 2 {
            self.contactos[i].pressure = pressure;
            self.quitar(i);
            return Vec::new();
        }
        let contacto = self.contactos.remove(i);
        self.centro_previo = None;
        if contacto.pendiente {
            // Toque completo y rápido: nunca bajó, así que baja y sube ahora, donde
            // se apoyó (un temblor al levantar no mueve el clic).
            let (x, y) = contacto.origen;
            vec![
                AccionToque::MoverA { x, y },
                AccionToque::BajarIzquierdo,
                AccionToque::SubirIzquierdo,
            ]
        } else if contacto.bajado {
            vec![AccionToque::MoverA { x, y }, AccionToque::SubirIzquierdo]
        } else {
            Vec::new()
        }
    }

    fn cancelada(&mut self, id: u32) -> Vec<AccionToque> {
        let Some(i) = self.contactos.iter().position(|c| c.id == id) else {
            return Vec::new();
        };
        if self.contactos.len() >= 2 {
            self.quitar(i);
            return Vec::new();
        }
        let contacto = self.contactos.remove(i);
        self.centro_previo = None;
        if contacto.bajado {
            vec![AccionToque::SubirIzquierdo]
        } else {
            Vec::new()
        }
    }

    /// Quita el contacto `i` en gesto de dos o más dedos y deja al que queda como
    /// gesto terminado (sin mouse ni clic al levantarlo).
    fn quitar(&mut self, i: usize) {
        self.contactos.remove(i);
        if self.contactos.len() == 1 {
            let restante = &mut self.contactos[0];
            restante.bajado = false;
            restante.pendiente = false;
            restante.fue_doble = true;
            self.centro_previo = Some((restante.x, restante.y));
        } else {
            self.centro_previo = self.centro();
        }
    }

    fn centro(&self) -> Option<(f32, f32)> {
        if self.contactos.is_empty() {
            return None;
        }
        let (mut sx, mut sy) = (0f32, 0f32);
        for contacto in &self.contactos {
            sx += contacto.x;
            sy += contacto.y;
        }
        let n = self.contactos.len() as f32;
        Some((sx / n, sy / n))
    }
}

/// 0..1 sobre el cuadro, con el mismo margen chico del protocolo; recorta al borde.
fn en_el_cuadro(x: f32, y: f32) -> Option<(f32, f32)> {
    const MARGEN: f32 = 0.001;
    if !(-MARGEN..=1.0 + MARGEN).contains(&x) || !(-MARGEN..=1.0 + MARGEN).contains(&y) {
        return None;
    }
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::AccionToque::*;
    use super::FaseToque::*;
    use super::*;

    fn en(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[test]
    fn toque_simple_baja_y_sube_al_levantar() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        // El Down espera el plazo: todavía no sale nada.
        assert!(m.evento(0, Down, 0.4, 0.6, 1.0, t0).is_empty());
        // Levantar dentro del plazo es un toque completo: bajar y subir al tiro.
        assert_eq!(
            m.evento(0, Up, 0.4, 0.6, 1.0, t0 + Duration::from_millis(30)),
            vec![MoverA { x: 0.4, y: 0.6 }, BajarIzquierdo, SubirIzquierdo]
        );
        assert!(m.contactos().is_empty());
    }

    #[test]
    fn el_arrastre_baja_al_moverse() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(0, Down, 0.5, 0.5, 0.8, t0);
        // Un temblor chico dentro del plazo no baja nada.
        assert!(m.evento(0, Move, 0.504, 0.5, 0.8, t0 + Duration::from_millis(10)).is_empty());
        // Pasado el umbral baja y arrastra.
        assert_eq!(
            m.evento(0, Move, 0.53, 0.5, 0.8, t0 + Duration::from_millis(20)),
            vec![MoverA { x: 0.5, y: 0.5 }, BajarIzquierdo, MoverA { x: 0.53, y: 0.5 }]
        );
        assert_eq!(
            m.evento(0, Move, 0.6, 0.55, 0.8, t0 + Duration::from_millis(30)),
            vec![MoverA { x: 0.6, y: 0.55 }]
        );
        assert_eq!(
            m.evento(0, Up, 0.6, 0.55, 0.0, t0 + Duration::from_millis(40)),
            vec![MoverA { x: 0.6, y: 0.55 }, SubirIzquierdo]
        );
    }

    #[test]
    fn el_plazo_baja_sin_movimiento() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(1, Down, 0.25, 0.75, 1.0, t0);
        assert!(m.tick(t0 + Duration::from_millis(50)).is_empty());
        assert_eq!(
            m.tick(t0 + ESPERA_SEGUNDO_DEDO),
            vec![MoverA { x: 0.25, y: 0.75 }, BajarIzquierdo]
        );
        // Vence una sola vez; el dedo quieto sigue abajo hasta levantarse.
        assert!(m.tick(t0 + Duration::from_secs(1)).is_empty());
        assert_eq!(
            m.evento(1, Up, 0.25, 0.75, 0.0, t0 + Duration::from_secs(1)),
            vec![MoverA { x: 0.25, y: 0.75 }, SubirIzquierdo]
        );
    }

    #[test]
    fn dos_dedos_rueda_y_no_hace_clic() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(0, Down, 0.4, 0.5, 1.0, t0);
        m.tick(t0 + ESPERA_SEGUNDO_DEDO);
        // Llega el segundo: el botón baja (ya iba abajo) y no vuelve.
        assert_eq!(m.evento(1, Down, 0.6, 0.5, 1.0, t0 + Duration::from_millis(80)), vec![SubirIzquierdo, MoverA { x: 0.5, y: 0.5 }]);
        // Subir un dedo sube el centro (0.5 -> 0.45): baja por la página, sin mover el puntero.
        let acciones = m.evento(1, Move, 0.6, 0.4, 1.0, t0 + Duration::from_millis(90));
        assert!(matches!(acciones[..], [Rueda { dx, dy }] if dx.abs() <= 1.0 && (dy - 50.0).abs() <= 1.0), "{acciones:?}");
        // Al levantar uno, el otro no arrastra ni hace clic al final.
        assert!(m.evento(1, Up, 0.6, 0.4, 0.0, t0 + Duration::from_millis(100)).is_empty());
        assert!(m.evento(0, Move, 0.45, 0.5, 1.0, t0 + Duration::from_millis(110)).is_empty());
        assert!(m.evento(0, Up, 0.45, 0.5, 0.0, t0 + Duration::from_millis(120)).is_empty());
    }

    #[test]
    fn segundo_dedo_inmediato_no_deja_clic_espurio() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        assert!(m.evento(0, Down, 0.5, 0.5, 1.0, t0).is_empty());
        // El segundo llega dentro del plazo: nunca bajó el botón.
        assert_eq!(m.evento(1, Down, 0.7, 0.5, 1.0, t0 + Duration::from_millis(20)), vec![MoverA { x: 0.6, y: 0.5 }]);
        assert!(m.tick(t0 + Duration::from_secs(1)).is_empty());
        assert!(m.evento(0, Up, 0.5, 0.5, 0.0, t0 + Duration::from_millis(1020)).is_empty());
        assert!(m.evento(1, Up, 0.6, 0.5, 0.0, t0 + Duration::from_millis(1030)).is_empty());
    }

    #[test]
    fn cancelar_suelta_sin_clic() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(0, Down, 0.5, 0.5, 1.0, t0);
        // Cancelar en pendiente: nada que soltar, nada que clicar.
        assert!(m.evento(0, Cancel, 0.5, 0.5, 0.0, t0 + Duration::from_millis(10)).is_empty());
        assert!(m.contactos().is_empty());
        // Cancelar ya bajado: sube el botón y no hay clic.
        m.evento(0, Down, 0.5, 0.5, 1.0, t0);
        m.tick(t0 + ESPERA_SEGUNDO_DEDO);
        assert_eq!(m.evento(0, Cancel, 0.5, 0.5, 0.0, t0 + Duration::from_millis(90)), vec![SubirIzquierdo]);
    }

    #[test]
    fn el_dedo_que_nunca_se_levanta_se_suelta_todo() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(3, Down, 0.3, 0.3, 1.0, t0);
        m.evento(3, Move, 0.4, 0.3, 1.0, t0 + Duration::from_millis(10));
        // Aun sin Up, terminar de compartir lo suelta una sola vez.
        assert_eq!(m.soltar_todo(), vec![SubirIzquierdo]);
        assert_eq!(m.soltar_todo(), Vec::<AccionToque>::new());
        assert!(m.contactos().is_empty());
        // Soltar con solo el pendiente adentro no inventa una subida.
        m.evento(3, Down, 0.3, 0.3, 1.0, t0);
        assert!(m.soltar_todo().is_empty());
    }

    #[test]
    fn ids_repetidos_y_desconocidos_no_repiten() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        // Sin Down, nada vale.
        assert!(m.evento(7, Move, 0.5, 0.5, 1.0, t0).is_empty());
        assert!(m.evento(7, Up, 0.5, 0.5, 0.0, t0).is_empty());
        assert!(m.evento(7, Cancel, 0.5, 0.5, 0.0, t0).is_empty());
        // El Down repetido del mismo id es un movimiento: una sola bajada.
        m.evento(2, Down, 0.5, 0.5, 1.0, t0);
        let repetido = m.evento(2, Down, 0.56, 0.5, 1.0, t0 + Duration::from_millis(10));
        assert_eq!(repetido, vec![MoverA { x: 0.5, y: 0.5 }, BajarIzquierdo, MoverA { x: 0.56, y: 0.5 }]);
        let otra_vez = m.evento(2, Down, 0.57, 0.5, 1.0, t0 + Duration::from_millis(15));
        assert_eq!(otra_vez, vec![MoverA { x: 0.57, y: 0.5 }]);
        // Levantar otro id no toca a este.
        assert!(m.evento(9, Up, 0.1, 0.1, 0.0, t0 + Duration::from_millis(20)).is_empty());
        assert_eq!(m.contactos().len(), 1);
    }

    #[test]
    fn fuera_del_cuadro_o_sin_numero_se_ignora() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        for (x, y) in [(f32::NAN, 0.5), (0.5, f32::INFINITY), (-0.5, 0.5), (0.5, 1.5), (2.0, 2.0)] {
            assert!(m.evento(0, Down, x, y, 1.0, t0).is_empty(), "{x}, {y}");
        }
        assert!(m.evento(0, Down, 0.5, 0.5, f32::NAN, t0).is_empty());
        assert!(m.evento(10, Down, 0.5, 0.5, 1.0, t0).is_empty());
        assert!(m.contactos().is_empty());
        // El margen chico sí vale y se recorta al borde.
        assert!(m.evento(0, Down, -0.001, 1.001, 1.0, t0).is_empty());
        assert_eq!(m.contactos(), vec![ContactoToque { id: 0, x: 0.0, y: 1.0, pressure: 1.0 }]);
        // Un Move inválido no mueve ni baja.
        assert!(m.evento(0, Move, f32::NAN, 0.5, 1.0, t0 + Duration::from_secs(1)).is_empty());
        assert_eq!(m.contactos()[0].x, 0.0);
    }

    #[test]
    fn el_desplazamiento_lento_no_pierde_el_resto() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(0, Down, 0.4, 0.5, 1.0, t0);
        m.evento(1, Down, 0.6, 0.5, 1.0, t0);
        let mut total = 0.0;
        for i in 1..=100 {
            for accion in m.evento(1, Move, 0.6, 0.5 - i as f32 * 0.001, 1.0, t0) {
                if let Rueda { dy, .. } = accion {
                    total += dy;
                }
            }
        }
        // El centro subió 0.05: 50 unidades, aunque cada paso fue de media unidad.
        assert!((total - 50.0).abs() <= 1.0, "{total}");
    }

    #[test]
    fn el_temblor_acumulado_cuenta_desde_el_origen() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(0, Down, 0.5, 0.5, 1.0, t0);
        assert!(m.evento(0, Move, 0.506, 0.5, 1.0, t0 + Duration::from_millis(5)).is_empty());
        assert_eq!(
            m.evento(0, Move, 0.512, 0.5, 1.0, t0 + Duration::from_millis(10)),
            vec![MoverA { x: 0.5, y: 0.5 }, BajarIzquierdo, MoverA { x: 0.512, y: 0.5 }]
        );
    }

    #[test]
    fn levantar_fuera_del_cuadro_suelta_igual() {
        let mut m = MaquinaToque::new();
        let t0 = en(0);
        m.evento(0, Down, 0.9, 0.5, 1.0, t0);
        m.tick(t0 + ESPERA_SEGUNDO_DEDO);
        assert_eq!(
            m.evento(0, Up, 1.4, f32::NAN, f32::NAN, t0 + Duration::from_millis(90)),
            vec![MoverA { x: 0.9, y: 0.5 }, SubirIzquierdo]
        );
        assert!(m.contactos().is_empty());
        // Sin haber bajado, un «Up» fuera del cuadro sigue sin valer nada.
        assert!(m.evento(0, Up, 1.4, 0.5, 0.0, t0).is_empty());
    }
}
