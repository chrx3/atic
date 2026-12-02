//! La ola de la letra que suena: la línea activa se pinta letra por letra,
//! lo cantado en blanco y lo que falta tenue, con un borde difuso de unas
//! dos letras que avanza con la voz. Las demás líneas quedan tenues.
//!
//! Porte de la lógica pura de Atic Play (`lyrics_view.rs`): tiempos en
//! segundos, sin nada de GPUI, para poder probarla. Allá la pinta
//! `player.rs` con `StyledText::with_highlights`; acá, el panel Ahora suena
//! (`MediaPanel::render_lyrics`).
//!
//! Tres reglas que costaron caras allá y no se repiten:
//! - Lo cantado se ve blanco desde el primer cuadro: no depende de la
//!   animación de entrada de la línea (`letter_level`).
//! - El borde se acota al progreso (`char_fill` con `edge.min(at)`), para que
//!   las primeras letras no arranquen medio encendidas.
//! - Si el primer cuadro llega tarde, el frente parte en cero y alcanza a la
//!   voz acelerando (`Fill` con `LATE_START`/`CATCH_UP`), salvo que sea un
//!   salto grande (ahí se ajusta de golpe).

use std::ops::Range;

use crate::media::lyrics;

/// A cuántas letras por segundo se canta: el pop en español anda entre 12 y
/// 16; 14 deja el barrido a la altura de la voz en la mitad de los versos.
/// Es solo la ventana en que cabe el barrido (ver [`sing_window`]), no una
/// promesa: revisa con canciones rápidas y lentas a mano.
pub const SING_CPS: f32 = 14.;
/// Lo menos que dura el barrido de un verso: un grito corto igual barre en
/// vez de prender de golpe.
pub const SING_MIN: f32 = 1.2;
/// Lo más que dura: pasado esto la línea ya está encendida y los silencios
/// largos son de los puntos.
pub const SING_MAX: f32 = 9.;
/// Después del último ataque con tiempo real, cuánto se deja para cantarlo.
pub const WORD_TAIL: f32 = 0.6;

/// Cuándo termina de cantarse la línea que empieza en `start`: lo estimado
/// por su largo (o por su última palabra con tiempo, lo que sea más largo),
/// nunca pasado `limit` (la marca de pausa o la línea siguiente). Con
/// espacio de sobra la línea termina antes y respira; cuando la siguiente
/// llega pronto, el barrido termina justo donde ella empieza.
pub fn sing_window(start: f32, text: &str, last_word: Option<f32>, limit: f32) -> f32 {
    let mut want = (text.chars().count() as f32 / SING_CPS).clamp(SING_MIN, SING_MAX);
    if let Some(last) = last_word {
        want = want.max((last - start).max(0.) + WORD_TAIL);
    }
    let room = (limit - start).max(0.);
    start + want.min(room)
}

/// Una palabra de la línea, con la parte del tiempo de ella que se canta
/// (0 a 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    /// Dónde está la palabra en el texto, en bytes.
    pub bytes: Range<usize>,
    pub from: f32,
    pub to: f32,
}

/// Reparte el tiempo de la línea entre sus palabras según lo que cada una
/// mide (el espacio que sigue cuenta, como el aire antes de la próxima). Las
/// partes suman 1.
pub fn split_words(text: &str) -> Vec<Word> {
    let ranges = word_ranges(text);
    let count = ranges.len();
    let mut total = 0.;
    let mut weights = Vec::with_capacity(count);
    for (position, range) in ranges.iter().enumerate() {
        let chars = text[range.clone()].chars().count().max(1) as f32;
        // La última palabra no trae espacio después.
        let weight = chars + if position + 1 < count { 1. } else { 0. };
        weights.push(weight);
        total += weight;
    }
    let mut done = 0.;
    ranges
        .into_iter()
        .zip(weights)
        .map(|(bytes, weight)| {
            let from = done / total;
            done += weight;
            Word {
                bytes,
                from,
                to: done / total,
            }
        })
        .collect()
}

/// Dónde están las palabras de `text` separadas por espacios, en bytes y en
/// orden.
fn word_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = None;
    for (index, ch) in text.char_indices() {
        match (ch.is_whitespace(), start) {
            (false, None) => start = Some(index),
            (true, Some(from)) => {
                ranges.push(from..index);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        ranges.push(from..text.len());
    }
    ranges
}

/// Reparte la ventana de canto de la línea (`start` a `end`, en segundos)
/// entre sus palabras según sus ataques reales: cada palabra es dueña desde
/// su ataque hasta la siguiente, la última hasta el fin de la ventana.
/// Monótona y continua por construcción; los ataques fuera de la ventana (o
/// desordenados, de una etiqueta chueca) se apelotonan en sus bordes en vez
/// de irse para atrás.
fn timed_words(ranges: Vec<Range<usize>>, starts: &[f32], start: f32, end: f32) -> Vec<Word> {
    let len = (end - start).max(f32::EPSILON);
    let mut from: Vec<f32> = starts.iter().map(|at| ((at - start) / len).clamp(0., 1.)).collect();
    for i in 1..from.len() {
        from[i] = from[i].max(from[i - 1]);
    }
    from.iter()
        .enumerate()
        .map(|(i, &f)| {
            let to = from.get(i + 1).copied().unwrap_or(1.).max(f);
            Word {
                bytes: ranges[i].clone(),
                from: f,
                to,
            }
        })
        .collect()
}

/// Las palabras de la línea con su parte del tiempo: con tiempos reales por
/// palabra (LRC extendido) cada una es dueña desde su ataque; si no calzan
/// con el texto (una traducción pegada, una etiqueta suelta), se reparte por
/// largo. `starts` trae cuándo empieza cada palabra, en segundos.
pub fn line_words(text: &str, starts: &[f32], start: f32, end: f32) -> Vec<Word> {
    let ranges = word_ranges(text);
    if !starts.is_empty() && starts.len() == ranges.len() {
        timed_words(ranges, starts, start, end)
    } else {
        split_words(text)
    }
}

/// El ancho del frente de la ola, en letras: el borde se funde en unas
/// dos letras, para que el barrido se lea como ola y no como un interruptor
/// letra por letra.
pub const WAVE_EDGE_CHARS: f32 = 2.;

/// Una letra de la línea que se canta, con el momento en que se termina de
/// cantar (0 a 1 de la línea).
#[derive(Clone, Debug, PartialEq)]
pub struct SungChar {
    /// Dónde está la letra en el texto, en bytes.
    pub bytes: Range<usize>,
    /// Cuándo la letra queda del todo cantada: el borde de salida de su
    /// parte de la palabra.
    pub at: f32,
}

/// Reparte las palabras de la línea entre sus letras, en orden. El barrido
/// sigue a las letras, cada renglón visual se lleva lo que sus letras le
/// ganan. Los espacios viajan con la palabra de antes.
pub fn split_chars(text: &str, words: &[Word]) -> Vec<SungChar> {
    let mut chars = Vec::new();
    for word in words {
        let span = &text[word.bytes.clone()];
        let count = span.chars().count().max(1) as f32;
        let mut byte = word.bytes.start;
        let mut done = 0;
        for ch in span.chars() {
            done += 1;
            chars.push(SungChar {
                bytes: byte..byte + ch.len_utf8(),
                at: word.from + (word.to - word.from) * (done as f32 / count),
            });
            byte += ch.len_utf8();
        }
    }
    chars
}

/// El brillo de una letra: 0 lo que falta, 1 cantado. `edge` es el ancho del
/// frente de la ola en las mismas unidades de 0 a 1: lo que el frente ya
/// pasó brilla, lo que no, no, y lo que cubre se funde entre los dos
/// (smoothstep, sin corte duro y el frente se mueve hasta entre dos letras).
pub fn char_fill(at: f32, progress: f32, edge: f32) -> f32 {
    // El frente nunca parte antes que la línea: una letra cantada dentro del
    // primer `edge` se funde en `0..at` en vez de en una ventana que empezó
    // antes, así al partir la línea nada está encendido y las primeras
    // letras se llenan desde cero, no desde la mitad.
    let edge = edge.min(at).max(f32::EPSILON);
    let t = ((progress - at) / edge + 1.).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// El brillo de una letra de la línea que se canta, de 0 a 1. Lo cantado va
/// siempre del todo encendido: no debe esperar el fundido de entrada de la
/// línea (el carrusel mientras sube a su lugar), o la ola correría invisible
/// bajo la animación y aparecería ya a medio camino cuando ella termina. Lo
/// que falta conserva el nivel propio de la línea.
pub fn letter_level(row_opacity: f32, bright: f32) -> f32 {
    let unsung = row_opacity.min(NEXT_OPACITY);
    unsung + (1. - unsung) * bright
}

/// El nivel de lo que falta por cantar, en unidades de `letter_level`: el de
/// la línea siguiente.
pub const NEXT_OPACITY: f32 = 0.45;

/// El ancho del frente de la ola para una línea: [`WAVE_EDGE_CHARS`] letras
/// en unidades de 0 a 1 de la línea.
pub fn wave_edge(text: &str) -> f32 {
    WAVE_EDGE_CHARS / text.chars().count().max(1) as f32
}

/// Qué tanto de su canto lleva la línea a `position`, de 0 a 1: el barrido,
/// que termina antes que la línea y después queda encendido hasta que la
/// canción sigue.
pub fn sing_progress(start: f32, sing_end: f32, position: f32) -> f32 {
    if sing_end <= start {
        return 1.;
    }
    ((position - start) / (sing_end - start)).clamp(0., 1.)
}

/// Un salto hacia atrás ajusta el frente en vez de arrastrarlo: pasado este
/// tiempo es la mano saltando, no el reloj tiritando.
const SEEK_SNAP: f32 = 0.3;

/// El relleno de la línea que se canta, monótono mientras canta. La posición
/// se lee del reloj unas diez veces por segundo y se lleva entre lecturas,
/// así que un mapeo crudo podría tiritar un cuadro para atrás; en pausa se
/// congela (la posición no se mueve); y un salto hacia atrás lo ajusta a
/// donde está la canción en vez de arrastrar la ola para atrás.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fill {
    row: Option<usize>,
    value: f32,
    seen: f32,
    /// La línea se dibujó un poco después de partir: el frente partió en
    /// cero y todavía va alcanzando a la voz.
    easing: bool,
}

/// Una línea dibujada hasta este tiempo después de partir (o menos) igual
/// barre desde su primera letra; más tarde es que se saltó a la mitad de
/// ella y el frente se ajusta de golpe.
pub const LATE_START: f32 = 0.6;
/// Cuánto más rápido que la voz se mueve el frente mientras alcanza un
/// arranque tardío.
pub const CATCH_UP: f32 = 2.5;

impl Fill {
    /// El relleno a pintar para la línea `row` en `position`, cuyo barrido
    /// crudo es `target` (0 a 1). `since_start` es hace cuánto partió la
    /// línea y `window` lo que dura su barrido, en segundos. El primer cuadro
    /// de una línea puede llegar un poco tarde (el reloj se lee a saltos, un
    /// cuadro se puede trancar): en vez de mostrar un pedazo ya pintado, el
    /// frente parte en la primera letra y corre [`CATCH_UP`] veces más rápido
    /// que la voz hasta alcanzarla.
    pub fn update(
        &mut self,
        row: Option<usize>,
        position: f32,
        target: f32,
        since_start: f32,
        window: f32,
    ) -> f32 {
        if self.row == row && row.is_some() && position >= self.seen - SEEK_SNAP {
            let following = if self.easing {
                let step = CATCH_UP * (position - self.seen).max(0.) / window.max(f32::EPSILON);
                (self.value + step).min(target)
            } else {
                target
            };
            self.value = self.value.max(following);
            if self.value >= target {
                self.easing = false;
            }
        } else {
            self.row = row;
            self.easing = row.is_some() && target > 0. && (0. ..=LATE_START).contains(&since_start);
            self.value = if self.easing { 0. } else { target };
        }
        self.seen = position;
        self.value
    }
}

/// A cuántas pintadas por segundo cambia lo que pinta la posición (el
/// barrido de las palabras): lo más rápido que se ve.
pub const PAINT_HZ: f32 = 60.;

/// Una posición en segundos, bajada al último paso de `hz` pasos por
/// segundo.
pub fn quantize_time(position: f32, hz: f32) -> f32 {
    (position * hz).floor() / hz
}

/// Segundos hasta el próximo paso de `hz` pasos por segundo, nunca menos
/// que unos milisegundos para que un temporizador puesto con esto caiga
/// siempre en el paso siguiente.
pub fn until_next_step(position: f32, hz: f32) -> f32 {
    let step = 1. / hz;
    (step - (position - quantize_time(position, hz))).clamp(0.004, step)
}

/// Segundos hasta que parte la próxima línea, `None` cuando no queda ninguna
/// después de `position`. Mientras una línea ya está toda encendida nada se
/// pinta solo; acá es cuando hay que despertar para que el barrido siguiente
/// parta desde la primera letra y no desde donde lo encuentre la próxima
/// lectura del reloj, ya a medio camino.
pub fn until_next_row(lines: &[lyrics::Line], position: f32) -> Option<f32> {
    lines
        .iter()
        .map(|line| line.at)
        .find(|&start| start > position)
        .map(|start| (start - position).max(0.004))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words_at(starts: &[f32]) -> Vec<f32> {
        starts.to_vec()
    }

    #[test]
    fn al_empezar_la_linea_nada_esta_encendido() {
        // La primera letra cae dentro del ancho del frente: sin acotar el
        // borde al progreso, arrancaría medio encendida.
        let text = "Hola mundo cruel";
        let edge = wave_edge(text);
        for letter in split_chars(text, &split_words(text)) {
            assert_eq!(char_fill(letter.at, 0., edge), 0., "letra en {} prendida en 0", letter.at);
        }
        // ...y la primera igual se llena monótona hasta el tope en su momento.
        let at = split_chars(text, &split_words(text))[0].at;
        let (temprano, tarde) = (char_fill(at, at * 0.4, edge), char_fill(at, at * 0.8, edge));
        assert!(temprano > 0. && temprano < tarde && tarde < 1., "{temprano} {tarde}");
        assert_eq!(char_fill(at, at, edge), 1.);
    }

    #[test]
    fn la_ola_avanza_letra_a_letra_y_se_funde_en_el_frente() {
        // Atrás del frente: brilla; adelante: no; debajo: entremedio, suave.
        assert_eq!(char_fill(0.5, 0.5, 0.1), 1.);
        assert_eq!(char_fill(0.5, 0.3, 0.1), 0.);
        let medio = char_fill(0.5, 0.47, 0.1);
        assert!(medio > 0. && medio < 1., "{medio}");
        // Se mueve hasta entre dos letras: un empujón del progreso es un
        // empujón del brillo.
        let (a, b) = (char_fill(0.5, 0.44, 0.1), char_fill(0.5, 0.46, 0.1));
        assert!(b > a && b - a < 0.5, "{a} {b}");
        // Monótona en el progreso para cada letra.
        let text = "go home now";
        let edge = wave_edge(text);
        for letter in split_chars(text, &split_words(text)) {
            let mut antes = 0.;
            for paso in 0..=20 {
                let ahora = char_fill(letter.at, paso as f32 / 20., edge);
                assert!(ahora >= antes, "retrocede en {}", letter.at);
                antes = ahora;
            }
        }
    }

    #[test]
    fn lo_cantado_se_ve_blanco_aunque_la_linea_entre() {
        // La línea nueva parte tenue y se enciende con el carrusel: la ola
        // igual ya muestra en blanco por donde pasó, desde el primer cuadro.
        let a_medio_fundido = 0.5;
        assert_eq!(letter_level(a_medio_fundido, 1.), 1., "lo cantado va en blanco al tiro");
        assert_eq!(letter_level(a_medio_fundido, 0.), a_medio_fundido.min(NEXT_OPACITY));
        let medio = letter_level(a_medio_fundido, 0.5);
        assert!(medio > NEXT_OPACITY && medio < 1.);
        // La línea ya puesta no cambia lo cantado.
        assert_eq!(letter_level(1., 1.), 1.);
        // Y una línea más tenue que el nivel siguiente conserva su tenue.
        assert_eq!(letter_level(0.3, 0.), 0.3);
    }

    #[test]
    fn la_ventana_de_canto_viene_del_largo_de_la_linea() {
        // 28 letras a 14 por segundo: dos segundos, terminando con espacio
        // antes de la línea siguiente.
        let fin = sing_window(10., &"a".repeat(28), None, 20.);
        assert!((fin - 12.).abs() < 1e-6);
        // Una línea muy corta igual barre en vez de prender de golpe.
        assert_eq!(sing_window(10., "oh", None, 20.), 10. + SING_MIN);
        // Una muy larga se acota: los silencios largos son de los puntos.
        assert_eq!(sing_window(10., &"a".repeat(300), None, 60.), 10. + SING_MAX);
        // Cuando la siguiente llega pronto, el barrido termina justo donde
        // ella empieza.
        assert_eq!(sing_window(10., &"a".repeat(28), None, 11.), 11.);
        // Sin espacio (dos líneas al mismo tiempo), la línea prende al tiro
        // y nunca para atrás.
        assert_eq!(sing_window(10., "oh", None, 10.), 10.);
    }

    #[test]
    fn los_tiempos_por_palabra_estiran_la_ventana() {
        // 14 letras adivinan menos de un segundo, pero la voz tarda tres.
        let fin = sing_window(10., &"a".repeat(14), Some(13.), 20.);
        assert!(fin > 11., "{fin}");
        assert!((fin - (13. + WORD_TAIL)).abs() < 1e-6);
        // ...salvo que la línea siguiente ya esté ahí.
        assert_eq!(sing_window(10., &"a".repeat(14), Some(13.), 12.), 12.);
    }

    #[test]
    fn las_palabras_con_tiempo_real_son_duenas_hasta_la_siguiente() {
        let texto = "ve a casa ya";
        let rangos = word_ranges(texto);
        // Ataques al segundo 10, 11 y 13 de una ventana de 10 a 14.
        let palabras = timed_words(rangos, &[10., 11., 13.], 10., 14.);
        assert_eq!(palabras.len(), 3);
        assert_eq!(palabras[0].from, 0.);
        assert!((palabras[1].from - 0.25).abs() < 1e-6);
        assert!((palabras[2].from - 0.75).abs() < 1e-6);
        assert_eq!(palabras[2].to, 1.);
        // Cada una parte donde la anterior termina: continuo, sin saltos.
        assert_eq!(palabras[0].to, palabras[1].from);
        assert_eq!(palabras[1].to, palabras[2].from);
    }

    #[test]
    fn los_tiempos_chuecos_igual_avanzan() {
        // Dos ataques al mismo tiempo y uno antes de la línea: ninguna
        // palabra va para atrás.
        let texto = "a b c";
        let rangos = word_ranges(texto);
        let palabras = timed_words(rangos, &[10., 10., 9.], 10., 14.);
        assert_eq!(palabras.len(), 3);
        assert!(palabras[0].to <= palabras[1].from + 1e-6);
        assert!(palabras[1].to <= palabras[2].from + 1e-6);
        assert!(palabras.iter().all(|palabra| (0. ..=1.).contains(&palabra.from)));
    }

    #[test]
    fn sin_tiempos_que_calcen_se_reparte_por_largo() {
        let texto = "una dos tres";
        // Sin tiempos, o con otra cuenta que el texto: por largo.
        assert_eq!(line_words(texto, &[], 0., 4.), split_words(texto));
        assert_eq!(line_words(texto, &words_at(&[0., 1.]), 0., 4.), split_words(texto));
        // Con los que calzan, por ataques.
        let rangos = word_ranges(texto);
        assert_eq!(
            line_words(texto, &words_at(&[0., 1., 2.]), 0., 3.),
            timed_words(rangos, &[0., 1., 2.], 0., 3.)
        );
    }

    #[test]
    fn el_barrido_sigue_a_las_letras_en_orden() {
        let texto = "go home";
        let letras = split_chars(texto, &split_words(texto));
        // El espacio entre palabras no tiene tinta.
        assert_eq!(letras.len(), 6);
        assert_eq!(&texto[letras[0].bytes.clone()], "g");
        assert_eq!(&texto[letras[5].bytes.clone()], "e");
        // Los tiempos avanzan con el texto...
        for par in letras.windows(2) {
            assert!(par[0].at <= par[1].at + 1e-6);
        }
        assert!(letras.first().unwrap().at > 0.);
        assert_eq!(letras.last().unwrap().at, 1.);
        // ...y cada letra cantada queda cubierta, en orden.
        let cantado: String = letras.iter().map(|letra| &texto[letra.bytes.clone()]).collect();
        assert_eq!(cantado, "gohome");
        // Los multibyte conservan sus bordes.
        let palabras = split_words("sí tú");
        let juntas: String = split_chars("sí tú", &palabras).iter().map(|letra| &"sí tú"[letra.bytes.clone()]).collect();
        assert_eq!(juntas, "sítú");
    }

    #[test]
    fn el_barrido_queda_encendido_hasta_que_la_cancion_sigue() {
        assert_eq!(sing_progress(10., 12., 9.), 0.);
        let mitad = sing_progress(10., 12., 11.);
        assert!(mitad > 0. && mitad < 1.);
        assert_eq!(sing_progress(10., 12., 12.), 1.);
        assert_eq!(sing_progress(10., 12., 17.), 1., "hasta que la canción sigue");
        // Una línea sin espacio canta al tiro, nunca para atrás.
        assert_eq!(sing_progress(10., 10., 10.), 1.);
    }

    #[test]
    fn un_primer_cuadro_tardio_parte_en_cero_y_alcanza() {
        let mut relleno = Fill::default();
        // El primer cuadro llega 0,3 s después de partir (crudo 0,1 de un
        // barrido de 3 s): muestra 0, no el pedazo.
        assert_eq!(relleno.update(Some(4), 23.3, 0.1, 0.3, 3.), 0.);
        // Después corre más rápido que la voz pero nunca pasado ella.
        let mut antes = 0.;
        for cuadro in 1..=40 {
            let posicion = 23.3 + cuadro as f32 / 60.;
            let crudo = 0.1 + cuadro as f32 / 60. / 3.;
            let pintado = relleno.update(Some(4), posicion, crudo, posicion - 23., 3.);
            assert!(pintado >= antes && pintado <= crudo + 1e-6, "{pintado} vs {crudo}");
            // Nunca un salto: a lo más CATCH_UP veces el paso de la voz.
            assert!(pintado - antes <= CATCH_UP / 60. / 3. + 1e-4, "salta {}", pintado - antes);
            antes = pintado;
        }
        assert!((antes - (0.1 + 40. / 60. / 3.)).abs() < 1e-4, "alcanza: {antes}");
        // Caer a mitad de línea (un salto) se ajusta de golpe, como antes.
        let mut salto = Fill::default();
        assert_eq!(salto.update(Some(4), 25., 0.6, 2., 3.), 0.6);
        // Igual una línea que no avanzó nada.
        let mut exacto = Fill::default();
        assert_eq!(exacto.update(Some(4), 23., 0., 0., 3.), 0.);
    }

    #[test]
    fn el_relleno_no_vuelve_atras_mientras_la_linea_canta() {
        let mut relleno = Fill::default();
        // El reloj tirita un cuadro para atrás: el frente se queda.
        assert_eq!(relleno.update(Some(0), 10.0, 0.5, 5., 10.), 0.5);
        assert_eq!(relleno.update(Some(0), 10.1, 0.55, 5., 10.), 0.55);
        assert_eq!(relleno.update(Some(0), 10.08, 0.54, 5., 10.), 0.55, "una tiritada no es un paso atrás");
        // En pausa se congela donde iba.
        assert_eq!(relleno.update(Some(0), 10.08, 0.55, 5., 10.), 0.55);
        // La canción sigue: una línea nueva parte su propio barrido.
        assert_eq!(relleno.update(Some(1), 12.0, 0.05, 5., 10.), 0.05);
        // Un salto para atrás ajusta a donde está la canción.
        assert_eq!(relleno.update(Some(1), 12.5, 0.4, 5., 10.), 0.4);
        assert_eq!(relleno.update(Some(1), 11.0, 0.1, 5., 10.), 0.1, "la mano saltó para atrás");
    }

    #[test]
    fn despierta_justo_cuando_parte_la_fila_siguiente() {
        let lineas = vec![
            lyrics::Line { at: 5., text: "una".into(), words: Vec::new() },
            lyrics::Line { at: 10., text: "dos".into(), words: Vec::new() },
        ];
        let espera = until_next_row(&lineas, 5.01).expect("viene una línea");
        assert!((espera - (10. - 5.01)).abs() < 1e-3, "{espera}");
        // Nunca cero (un temporizador puesto con esto cae después del
        // inicio), y nada después de la última.
        assert!(until_next_row(&lineas, 10. - 0.0001).unwrap() >= 0.004);
        assert_eq!(until_next_row(&lineas, 10.), None);
        assert_eq!(until_next_row(&[], 3.), None);
    }

    #[test]
    fn los_pasos_de_pintura_son_de_un_sesentavo() {
        assert_eq!(quantize_time(1.0, 60.), 1.0);
        assert!((quantize_time(1.02, 60.) - 61. / 60.).abs() < 1e-5, "queda dentro del paso");
        let espera = until_next_step(1.02, 60.);
        assert!(espera > 0.004 && espera <= 1. / 60.);
        // Un temporizador puesto con ella cae en el paso siguiente.
        assert!(quantize_time(1.02 + espera + 0.0005, 60.) > quantize_time(1.02, 60.));
        // Al borde espera un paso entero (y nunca un cero que gire en falso).
        assert!(until_next_step(1.0, 60.) > 0.015);
        assert!(until_next_step(1. + 1. / 60. - 1e-6, 60.) >= 0.004);
    }
}
