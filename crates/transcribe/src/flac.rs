//! Codificador FLAC chico y en streaming, para las pistas de reuniones (ver
//! `track.rs`): 16 bits, mono o estéreo, bloques de 4096 cuadros con
//! predictores fijos (órdenes 0 a 4) y residuo Rice particionado, o constante o
//! verbatim cuando conviene más. En estéreo elige por bloque entre los canales
//! tal cual y las tres combinaciones con la diferencia. La memoria no depende
//! del largo de la pista.

use std::io::{self, Seek, SeekFrom, Write};

/// Cuadros por bloque; solo el último puede traer menos.
pub(crate) const BLOCK: usize = 4096;

/// Cada cuántos segundos queda un punto en la tabla para saltar.
const SEEK_SECS: u64 = 10;

/// Tope de puntos: un bloque de metadatos mide a lo más 2^24 − 1 bytes.
const MAX_SEEK_POINTS: usize = (1 << 24) / 18 - 1;

/// La frecuencia más alta que admite el formato.
pub(crate) const MAX_RATE: u32 = 655_350;

/// Particiones Rice: hasta 2^6 por bloque.
const MAX_PARTITION_ORDER: u32 = 6;

/// Con el método de 4 bits, 15 significa «sin Rice»: se usa hasta 14.
const MAX_RICE: u32 = 14;

pub(crate) struct Encoder<W: Write + Seek> {
    out: W,
    rate: u32,
    channels: usize,
    /// Cuadros que se van a entregar, según el encabezado del origen.
    total: u64,
    written: u64,
    frame_number: u64,
    min_frame: u32,
    max_frame: u32,
    /// Bytes escritos desde el primer cuadro: la tabla apunta relativo a él.
    offset: u64,
    md5: Md5,
    /// Los bloques que van a la tabla, en orden.
    targets: Vec<u64>,
    /// `(primera muestra, byte, cuadros)` de cada bloque de la tabla.
    points: Vec<(u64, u64, u16)>,
    bits: Bits,
    /// Los canales del bloque y, en estéreo, su suma media y su diferencia.
    signals: [Vec<i32>; 4],
    work: Vec<i32>,
    bytes: Vec<u8>,
}

impl<W: Write + Seek> Encoder<W> {
    /// Deja escrito el comienzo, con el lugar de los datos que se saben al final.
    pub(crate) fn new(mut out: W, rate: u32, channels: u16, total: u64) -> io::Result<Self> {
        let channels = usize::from(channels);
        if !(1..=2).contains(&channels) || rate == 0 || rate > MAX_RATE || total >= 1 << 36 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "audio que este FLAC no admite"));
        }
        let interval = (u64::from(rate) * SEEK_SECS).max(BLOCK as u64);
        let mut targets: Vec<u64> = (0..total.div_ceil(interval).min(MAX_SEEK_POINTS as u64))
            .map(|i| i * interval / BLOCK as u64)
            .collect();
        targets.dedup();
        out.write_all(b"fLaC")?;
        // STREAMINFO (tipo 0): es el último bloque si no hay tabla.
        out.write_all(&[if targets.is_empty() { 0x80 } else { 0 }, 0, 0, 34])?;
        out.write_all(&[0; 34])?;
        if !targets.is_empty() {
            let len = (targets.len() * 18) as u32;
            out.write_all(&[0x80 | 3])?;
            out.write_all(&len.to_be_bytes()[1..])?;
            out.write_all(&vec![0; len as usize])?;
        }
        Ok(Self {
            out,
            rate,
            channels,
            total,
            written: 0,
            frame_number: 0,
            min_frame: u32::MAX,
            max_frame: 0,
            offset: 0,
            md5: Md5::new(),
            points: Vec::with_capacity(targets.len()),
            targets,
            bits: Bits::default(),
            signals: Default::default(),
            work: Vec::with_capacity(BLOCK),
            bytes: Vec::with_capacity(BLOCK * 4),
        })
    }

    /// Un bloque entrelazado: [`BLOCK`] cuadros, salvo el último.
    pub(crate) fn push(&mut self, block: &[i16]) -> io::Result<()> {
        let n = block.len() / self.channels;
        if n == 0 {
            return Ok(());
        }
        debug_assert!(n <= BLOCK && self.written % BLOCK as u64 == 0);
        self.bytes.clear();
        for sample in block {
            self.bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.md5.update(&self.bytes);

        for signal in &mut self.signals {
            signal.clear();
        }
        let [left, right, mid, side] = &mut self.signals;
        if self.channels == 1 {
            left.extend(block.iter().map(|&s| i32::from(s)));
        } else {
            for frame in block.chunks_exact(2) {
                let (l, r) = (i32::from(frame[0]), i32::from(frame[1]));
                left.push(l);
                right.push(r);
                mid.push((l + r) >> 1);
                side.push(l - r);
            }
        }

        // (código de canales, primera señal, segunda) y cuánto ocupa cada una.
        let mut plans = [Subframe::default(); 4];
        let used = if self.channels == 1 { 1 } else { 4 };
        for (index, plan) in plans.iter_mut().enumerate().take(used) {
            // La diferencia necesita un bit más.
            let bps = if index == 3 { 17 } else { 16 };
            *plan = analyze(&self.signals[index], bps, &mut self.work);
        }
        let (assignment, first, second) = if self.channels == 1 {
            (0u8, 0, None)
        } else {
            [(1u8, 0, 1), (8, 0, 3), (9, 3, 1), (10, 2, 3)]
                .into_iter()
                .min_by_key(|&(_, a, b)| plans[a].cost + plans[b].cost)
                .map(|(code, a, b)| (code, a, Some(b)))
                .unwrap_or((1, 0, Some(1)))
        };

        self.bits.clear();
        self.header(n, assignment);
        for index in [Some(first), second].into_iter().flatten() {
            subframe(&mut self.bits, &self.signals[index], plans[index], &mut self.work);
        }
        self.bits.align();
        let crc = crc16(&self.bits.bytes);
        self.bits.put(u64::from(crc), 16);

        if self.targets.get(self.points.len()) == Some(&self.frame_number) {
            self.points.push((self.written, self.offset, n as u16));
        }
        self.out.write_all(&self.bits.bytes)?;
        let len = self.bits.bytes.len() as u32;
        self.min_frame = self.min_frame.min(len);
        self.max_frame = self.max_frame.max(len);
        self.offset += u64::from(len);
        self.written += n as u64;
        self.frame_number += 1;
        Ok(())
    }

    fn header(&mut self, n: usize, assignment: u8) {
        let bits = &mut self.bits;
        // Sincronía y bloques de tamaño fijo (se cuenta por número de cuadro).
        bits.put(0xFFF8, 16);
        let block_code = if n == BLOCK { 12 } else { 7 };
        let (rate_code, extra) = match self.rate {
            88_200 => (1, None),
            176_400 => (2, None),
            192_000 => (3, None),
            8_000 => (4, None),
            16_000 => (5, None),
            22_050 => (6, None),
            24_000 => (7, None),
            32_000 => (8, None),
            44_100 => (9, None),
            48_000 => (10, None),
            96_000 => (11, None),
            rate if rate <= 0xFFFF => (13, Some(rate)),
            rate if rate % 10 == 0 && rate / 10 <= 0xFFFF => (14, Some(rate / 10)),
            // Se toma del STREAMINFO.
            _ => (0, None),
        };
        bits.put(block_code, 4);
        bits.put(rate_code, 4);
        bits.put(u64::from(assignment), 4);
        // 16 bits por muestra y el bit reservado.
        bits.put(0b100, 3);
        bits.put(0, 1);
        coded_number(bits, self.frame_number);
        if block_code == 7 {
            bits.put(n as u64 - 1, 16);
        }
        if let Some(extra) = extra {
            bits.put(u64::from(extra), 16);
        }
        let crc = crc8(&bits.bytes);
        bits.put(u64::from(crc), 8);
    }

    /// Completa el STREAMINFO y la tabla. Falla si no llegó todo lo anunciado.
    pub(crate) fn finish(mut self) -> io::Result<W> {
        if self.written != self.total {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "el audio terminó antes de lo que dice"));
        }
        let mut info = Vec::with_capacity(34);
        info.extend_from_slice(&(BLOCK as u16).to_be_bytes());
        info.extend_from_slice(&(BLOCK as u16).to_be_bytes());
        let min_frame = if self.max_frame == 0 { 0 } else { self.min_frame };
        info.extend_from_slice(&min_frame.to_be_bytes()[1..]);
        info.extend_from_slice(&self.max_frame.to_be_bytes()[1..]);
        // Frecuencia (20 bits), canales − 1 (3), bits − 1 (5) y muestras (36).
        let packed = u64::from(self.rate) << 44 | (self.channels as u64 - 1) << 41 | 15 << 36 | self.total;
        info.extend_from_slice(&packed.to_be_bytes());
        info.extend_from_slice(&std::mem::replace(&mut self.md5, Md5::new()).finish());
        self.out.seek(SeekFrom::Start(8))?;
        self.out.write_all(&info)?;
        if !self.targets.is_empty() {
            // Tras el STREAMINFO y los 4 bytes del encabezado de la tabla.
            self.out.seek(SeekFrom::Start(8 + 34 + 4))?;
            for index in 0..self.targets.len() {
                // Un punto sin usar se marca como hueco.
                let (sample, offset, frames) = self.points.get(index).copied().unwrap_or((u64::MAX, 0, 0));
                self.out.write_all(&sample.to_be_bytes())?;
                self.out.write_all(&offset.to_be_bytes())?;
                self.out.write_all(&frames.to_be_bytes())?;
            }
        }
        self.out.seek(SeekFrom::End(0))?;
        self.out.flush()?;
        Ok(self.out)
    }
}

// --- Subcuadros --------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
enum Method {
    Constant,
    #[default]
    Verbatim,
    Fixed {
        order: usize,
        rice: Rice,
    },
}

#[derive(Clone, Copy, Default)]
struct Subframe {
    method: Method,
    bps: u32,
    /// Bits que ocupa (estimado por arriba en los predictores).
    cost: u64,
}

#[derive(Clone, Copy)]
struct Rice {
    partition_order: u32,
    params: [u8; 1 << MAX_PARTITION_ORDER],
}

impl Default for Rice {
    fn default() -> Self {
        Self { partition_order: 0, params: [0; 1 << MAX_PARTITION_ORDER] }
    }
}

/// Deja en `work[order..]` la diferencia de orden `order` de `signal`: el
/// residuo del predictor fijo de ese orden.
fn differences(signal: &[i32], order: usize, work: &mut Vec<i32>) {
    work.clear();
    work.extend_from_slice(signal);
    for step in 1..=order {
        for i in (step..work.len()).rev() {
            work[i] -= work[i - 1];
        }
    }
}

/// Cómo escribir `signal` en menos bits.
fn analyze(signal: &[i32], bps: u32, work: &mut Vec<i32>) -> Subframe {
    let n = signal.len();
    if signal.iter().all(|&s| s == signal[0]) {
        return Subframe { method: Method::Constant, bps, cost: 8 + u64::from(bps) };
    }
    let verbatim = Subframe { method: Method::Verbatim, bps, cost: 8 + n as u64 * u64::from(bps) };

    // El orden que deja el residuo más chico; de una pasada por cada uno.
    work.clear();
    work.extend_from_slice(signal);
    let mut best = (u64::MAX, 0);
    for order in 0..=4usize.min(n - 1) {
        if order > 0 {
            for i in (order..n).rev() {
                work[i] -= work[i - 1];
            }
        }
        // Todos sobre el mismo tramo, para compararlos parejo.
        let sum: u64 = work[4.min(n - 1)..].iter().map(|&r| u64::from(r.unsigned_abs())).sum();
        if sum < best.0 {
            best = (sum, order);
        }
    }
    let order = best.1;
    differences(signal, order, work);
    let (rice, residual_bits) = rice_plan(&work[order..], order, n);
    // Encabezado del subcuadro, muestras de arranque y método y orden Rice.
    let cost = 8 + order as u64 * u64::from(bps) + 2 + 4 + residual_bits;
    if cost < verbatim.cost {
        Subframe { method: Method::Fixed { order, rice }, bps, cost }
    } else {
        verbatim
    }
}

/// El residuo con signo llevado a naturales: 0, −1, 1, −2… → 0, 1, 2, 3…
fn folded(r: i32) -> u32 {
    ((r << 1) ^ (r >> 31)) as u32
}

/// Cuántas particiones y con qué parámetro cada una. Los bits son una cota por
/// arriba de lo que van a ocupar.
fn rice_plan(residual: &[i32], order: usize, n: usize) -> (Rice, u64) {
    // La primera partición tiene `order` residuos menos y no puede quedar vacía.
    let finest = (0..=MAX_PARTITION_ORDER)
        .rev()
        .find(|&po| n % (1 << po) == 0 && (n >> po) > order)
        .unwrap_or(0);
    let size = n >> finest;
    let mut sums = [0u64; 1 << MAX_PARTITION_ORDER];
    let mut at = 0;
    for (index, sum) in sums.iter_mut().enumerate().take(1 << finest) {
        let len = if index == 0 { size - order } else { size };
        *sum = residual[at..at + len].iter().map(|&r| u64::from(folded(r))).sum();
        at += len;
    }

    let mut best = (Rice::default(), u64::MAX);
    for po in (0..=finest).rev() {
        let parts = 1usize << po;
        if po < finest {
            for i in 0..parts {
                sums[i] = sums[2 * i] + sums[2 * i + 1];
            }
        }
        let mut rice = Rice { partition_order: po, ..Rice::default() };
        let mut total = 0u64;
        for i in 0..parts {
            let count = ((n >> po) - if i == 0 { order } else { 0 }) as u64;
            let (bits, k) = (0..=MAX_RICE)
                .map(|k| (count * u64::from(k + 1) + (sums[i] >> k), k))
                .min()
                .unwrap_or((0, 0));
            rice.params[i] = k as u8;
            total += 4 + bits;
        }
        if total < best.1 {
            best = (rice, total);
        }
    }
    best
}

fn subframe(bits: &mut Bits, signal: &[i32], plan: Subframe, work: &mut Vec<i32>) {
    let bps = plan.bps;
    match plan.method {
        Method::Constant => {
            bits.put(0b0000_0000, 8);
            bits.put(signal[0] as u64, bps);
        }
        Method::Verbatim => {
            bits.put(0b0000_0010, 8);
            for &sample in signal {
                bits.put(sample as u64, bps);
            }
        }
        Method::Fixed { order, rice } => {
            // Un 0, el tipo `001ooo` y sin bits sobrantes.
            bits.put((0b00_1000 | order as u64) << 1, 8);
            for &sample in &signal[..order] {
                bits.put(sample as u64, bps);
            }
            bits.put(0, 2);
            bits.put(u64::from(rice.partition_order), 4);
            differences(signal, order, work);
            let size = signal.len() >> rice.partition_order;
            let mut at = order;
            for i in 0..1usize << rice.partition_order {
                let k = u32::from(rice.params[i]);
                bits.put(u64::from(k), 4);
                let end = size * (i + 1);
                for &r in &work[at..end] {
                    let u = folded(r);
                    bits.unary(u >> k);
                    bits.put(u64::from(u), k);
                }
                at = end;
            }
        }
    }
}

// --- Bits y sumas de control -------------------------------------------------------

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    acc: u64,
    pending: u32,
}

impl Bits {
    fn clear(&mut self) {
        self.bytes.clear();
        self.acc = 0;
        self.pending = 0;
    }

    /// Los `count` bits bajos de `value` (hasta 32), de mayor a menor.
    fn put(&mut self, value: u64, count: u32) {
        self.acc = (self.acc << count) | (value & ((1u64 << count) - 1));
        self.pending += count;
        while self.pending >= 8 {
            self.pending -= 8;
            self.bytes.push((self.acc >> self.pending) as u8);
        }
    }

    /// `zeros` ceros y un uno.
    fn unary(&mut self, mut zeros: u32) {
        while zeros >= 32 {
            self.put(0, 32);
            zeros -= 32;
        }
        self.put(1, zeros + 1);
    }

    fn align(&mut self) {
        if self.pending > 0 {
            self.put(0, 8 - self.pending);
        }
    }
}

/// El número de cuadro, codificado como UTF-8 extendido.
fn coded_number(bits: &mut Bits, value: u64) {
    if value < 0x80 {
        bits.put(value, 8);
        return;
    }
    let len: u32 = match value {
        0..0x800 => 2,
        0x800..0x1_0000 => 3,
        0x1_0000..0x20_0000 => 4,
        0x20_0000..0x400_0000 => 5,
        _ => 6,
    };
    bits.put((0xFF << (8 - len)) | (value >> (6 * (len - 1))), 8);
    for i in (0..len - 1).rev() {
        bits.put(0x80 | ((value >> (6 * i)) & 0x3F), 8);
    }
}

const CRC8: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

const CRC16: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |crc, &b| CRC8[usize::from(crc ^ b)])
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, &b| (crc << 8) ^ CRC16[usize::from((crc >> 8) as u8 ^ b)])
}

/// MD5 (RFC 1321) del audio, como lo pide el STREAMINFO. No protege nada: solo
/// permite comprobar el decodificado con otras herramientas.
struct Md5 {
    state: [u32; 4],
    buffer: [u8; 64],
    filled: usize,
    len: u64,
}

impl Md5 {
    fn new() -> Self {
        Self { state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476], buffer: [0; 64], filled: 0, len: 0 }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.filled > 0 {
            let take = data.len().min(64 - self.filled);
            self.buffer[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled < 64 {
                return;
            }
            let block = self.buffer;
            self.compress(&block);
            self.filled = 0;
        }
        let mut blocks = data.chunks_exact(64);
        for block in &mut blocks {
            let mut fixed = [0; 64];
            fixed.copy_from_slice(block);
            self.compress(&fixed);
        }
        let rest = blocks.remainder();
        self.buffer[..rest.len()].copy_from_slice(rest);
        self.filled = rest.len();
    }

    fn finish(mut self) -> [u8; 16] {
        let bits = self.len.wrapping_mul(8);
        // Un 1, ceros hasta dejar 8 bytes libres y el largo en bits.
        let mut tail = [0u8; 72];
        tail[0] = 0x80;
        let zeros = (55usize.wrapping_sub(self.filled)) % 64;
        tail[1 + zeros..9 + zeros].copy_from_slice(&bits.to_le_bytes());
        self.update(&tail[..9 + zeros]);
        let mut out = [0; 16];
        for (chunk, word) in out.chunks_exact_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const SHIFTS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
            0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
            0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
            0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
            0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
            0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
            0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
        ];
        let mut words = [0u32; 16];
        for (word, chunk) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        let [mut a, mut b, mut c, mut d] = self.state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(words[g]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4]));
        }
        for (state, value) in self.state.iter_mut().zip([a, b, c, d]) {
            *state = state.wrapping_add(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md5(data: &[u8], step: usize) -> String {
        let mut hash = Md5::new();
        data.chunks(step.max(1)).for_each(|part| hash.update(part));
        hash.finish().iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn md5_de_los_ejemplos() {
        assert_eq!(md5(b"", 1), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5(b"abc", 1), "900150983cd24fb0d6963f7d28e17f72");
        let long = b"12345678901234567890123456789012345678901234567890123456789012345678901234567890";
        for step in [1, 7, 55, 56, 64, 80] {
            assert_eq!(md5(long, step), "57edf4a22be3c955ac49da2e2107b67a", "de a {step}");
        }
    }

    #[test]
    fn sumas_de_control_y_numeros_de_cuadro() {
        // CRC-8 (SMBus) y CRC-16 (BUYPASS) de «123456789».
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
        let coded = |value| {
            let mut bits = Bits::default();
            coded_number(&mut bits, value);
            bits.bytes
        };
        // Igual que UTF-8 hasta donde llega UTF-8.
        for value in [0u32, 0x7F, 0x80, 0x7FF, 0x800, 0xFFFF, 0x1_0000, 0x10_FFFF] {
            if let Some(c) = char::from_u32(value) {
                assert_eq!(coded(u64::from(value)), c.to_string().into_bytes(), "{value:#x}");
            }
        }
        assert_eq!(coded(0x20_0000).len(), 5);
        assert_eq!(coded(0x400_0000).len(), 6);
    }
}
