//! QR Model 2 codec, versions 1–40, levels L/M/Q/H (ISO/IEC 18004), plus Structured Append.
//! One data segment per symbol in the tightest mode covering the whole input (numeric, alphanumeric
//! or byte; no ECI, no Kanji). The decoder takes a module grid; images go through `scan`.

use super::rs;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level { L, M, Q, H }

impl Level {
    pub const ALL: [Level; 4] = [Level::L, Level::M, Level::Q, Level::H];
    pub fn idx(self) -> usize { self as usize }
    pub fn letter(self) -> char { ['L', 'M', 'Q', 'H'][self.idx()] }
    pub fn parse(s: &str) -> Result<Level, String> {
        match s.trim().to_ascii_uppercase().as_str() {
            "L" => Ok(Level::L), "M" => Ok(Level::M), "Q" => Ok(Level::Q), "H" => Ok(Level::H),
            _ => Err(format!("invalid level {s:?}: want L, M, Q or H")),
        }
    }
}
impl fmt::Display for Level { fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { write!(f, "{}", self.letter()) } }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Numeric, Alnum, Byte }

impl Mode {
    pub fn name(self) -> &'static str { ["numeric", "alphanumeric", "byte"][self as usize] }
}

/// Per version: alignment-pattern sequence (4, apos, apos+astride, …), total codewords,
/// version-information word, and (blocks, check bytes per block) for L, M, Q, H.
struct V { apos: usize, astride: usize, total: usize, pattern: u32, ec: [(usize, usize); 4] }

#[rustfmt::skip]
const VERSIONS: [V; 40] = [
    V { apos: 100, astride: 100, total: 26, pattern: 0x0, ec: [(1, 7), (1, 10), (1, 13), (1, 17)] }, // 1
    V { apos: 16, astride: 100, total: 44, pattern: 0x0, ec: [(1, 10), (1, 16), (1, 22), (1, 28)] }, // 2
    V { apos: 20, astride: 100, total: 70, pattern: 0x0, ec: [(1, 15), (1, 26), (2, 18), (2, 22)] }, // 3
    V { apos: 24, astride: 100, total: 100, pattern: 0x0, ec: [(1, 20), (2, 18), (2, 26), (4, 16)] }, // 4
    V { apos: 28, astride: 100, total: 134, pattern: 0x0, ec: [(1, 26), (2, 24), (4, 18), (4, 22)] }, // 5
    V { apos: 32, astride: 100, total: 172, pattern: 0x0, ec: [(2, 18), (4, 16), (4, 24), (4, 28)] }, // 6
    V { apos: 20, astride: 16, total: 196, pattern: 0x7c94, ec: [(2, 20), (4, 18), (6, 18), (5, 26)] }, // 7
    V { apos: 22, astride: 18, total: 242, pattern: 0x85bc, ec: [(2, 24), (4, 22), (6, 22), (6, 26)] }, // 8
    V { apos: 24, astride: 20, total: 292, pattern: 0x9a99, ec: [(2, 30), (5, 22), (8, 20), (8, 24)] }, // 9
    V { apos: 26, astride: 22, total: 346, pattern: 0xa4d3, ec: [(4, 18), (5, 26), (8, 24), (8, 28)] }, // 10
    V { apos: 28, astride: 24, total: 404, pattern: 0xbbf6, ec: [(4, 20), (5, 30), (8, 28), (11, 24)] }, // 11
    V { apos: 30, astride: 26, total: 466, pattern: 0xc762, ec: [(4, 24), (8, 22), (10, 26), (11, 28)] }, // 12
    V { apos: 32, astride: 28, total: 532, pattern: 0xd847, ec: [(4, 26), (9, 22), (12, 24), (16, 22)] }, // 13
    V { apos: 24, astride: 20, total: 581, pattern: 0xe60d, ec: [(4, 30), (9, 24), (16, 20), (16, 24)] }, // 14
    V { apos: 24, astride: 22, total: 655, pattern: 0xf928, ec: [(6, 22), (10, 24), (12, 30), (18, 24)] }, // 15
    V { apos: 24, astride: 24, total: 733, pattern: 0x10b78, ec: [(6, 24), (10, 28), (17, 24), (16, 30)] }, // 16
    V { apos: 28, astride: 24, total: 815, pattern: 0x1145d, ec: [(6, 28), (11, 28), (16, 28), (19, 28)] }, // 17
    V { apos: 28, astride: 26, total: 901, pattern: 0x12a17, ec: [(6, 30), (13, 26), (18, 28), (21, 28)] }, // 18
    V { apos: 28, astride: 28, total: 991, pattern: 0x13532, ec: [(7, 28), (14, 26), (21, 26), (25, 26)] }, // 19
    V { apos: 32, astride: 28, total: 1085, pattern: 0x149a6, ec: [(8, 28), (16, 26), (20, 30), (25, 28)] }, // 20
    V { apos: 26, astride: 22, total: 1156, pattern: 0x15683, ec: [(8, 28), (17, 26), (23, 28), (25, 30)] }, // 21
    V { apos: 24, astride: 24, total: 1258, pattern: 0x168c9, ec: [(9, 28), (17, 28), (23, 30), (34, 24)] }, // 22
    V { apos: 28, astride: 24, total: 1364, pattern: 0x177ec, ec: [(9, 30), (18, 28), (25, 30), (30, 30)] }, // 23
    V { apos: 26, astride: 26, total: 1474, pattern: 0x18ec4, ec: [(10, 30), (20, 28), (27, 30), (32, 30)] }, // 24
    V { apos: 30, astride: 26, total: 1588, pattern: 0x191e1, ec: [(12, 26), (21, 28), (29, 30), (35, 30)] }, // 25
    V { apos: 28, astride: 28, total: 1706, pattern: 0x1afab, ec: [(12, 28), (23, 28), (34, 28), (37, 30)] }, // 26
    V { apos: 32, astride: 28, total: 1828, pattern: 0x1b08e, ec: [(12, 30), (25, 28), (34, 30), (40, 30)] }, // 27
    V { apos: 24, astride: 24, total: 1921, pattern: 0x1cc1a, ec: [(13, 30), (26, 28), (35, 30), (42, 30)] }, // 28
    V { apos: 28, astride: 24, total: 2051, pattern: 0x1d33f, ec: [(14, 30), (28, 28), (38, 30), (45, 30)] }, // 29
    V { apos: 24, astride: 26, total: 2185, pattern: 0x1ed75, ec: [(15, 30), (29, 28), (40, 30), (48, 30)] }, // 30
    V { apos: 28, astride: 26, total: 2323, pattern: 0x1f250, ec: [(16, 30), (31, 28), (43, 30), (51, 30)] }, // 31
    V { apos: 32, astride: 26, total: 2465, pattern: 0x209d5, ec: [(17, 30), (33, 28), (45, 30), (54, 30)] }, // 32
    V { apos: 28, astride: 28, total: 2611, pattern: 0x216f0, ec: [(18, 30), (35, 28), (48, 30), (57, 30)] }, // 33
    V { apos: 32, astride: 28, total: 2761, pattern: 0x228ba, ec: [(19, 30), (37, 28), (51, 30), (60, 30)] }, // 34
    V { apos: 28, astride: 24, total: 2876, pattern: 0x2379f, ec: [(19, 30), (38, 28), (53, 30), (63, 30)] }, // 35
    V { apos: 22, astride: 26, total: 3034, pattern: 0x24b0b, ec: [(20, 30), (40, 28), (56, 30), (66, 30)] }, // 36
    V { apos: 26, astride: 26, total: 3196, pattern: 0x2542e, ec: [(21, 30), (43, 28), (59, 30), (70, 30)] }, // 37
    V { apos: 30, astride: 26, total: 3362, pattern: 0x26a64, ec: [(22, 30), (45, 28), (62, 30), (74, 30)] }, // 38
    V { apos: 24, astride: 28, total: 3532, pattern: 0x27541, ec: [(24, 30), (47, 28), (65, 30), (77, 30)] }, // 39
    V { apos: 28, astride: 28, total: 3706, pattern: 0x28c69, ec: [(25, 30), (49, 28), (68, 30), (81, 30)] }, // 40
];

pub fn size_of(v: usize) -> usize { 17 + 4 * v }

/// Data codewords of version `v` at `level` (0 if `v` is out of range).
pub fn data_bytes(v: usize, level: Level) -> usize {
    if !(1..=40).contains(&v) { return 0; }
    let t = &VERSIONS[v - 1];
    let (nb, ec) = t.ec[level.idx()];
    t.total - nb * ec
}

// ── errors ──

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrError {
    /// The input doesn't fit: `max` is what `symbols` symbol(s) at `level` hold.
    Capacity { bytes: usize, max: usize, level: Level, symbols: usize },
    Other(String),
}
impl fmt::Display for QrError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            QrError::Capacity { bytes, max, level, symbols: 1 } => write!(f, "input is {bytes} bytes but one QR symbol at level {level} holds {max}"),
            QrError::Capacity { bytes, max, level, symbols } => write!(f, "input is {bytes} bytes but {symbols} QR symbols at level {level} hold {max}"),
            QrError::Other(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for QrError {}

// ── grid ──

/// A symbol's modules, row-major, `true` = dark. No quiet zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grid { pub size: usize, pub m: Vec<bool> }

impl Grid {
    fn blank(size: usize) -> Self { Grid { size, m: vec![false; size * size] } }
    /// Outside the grid reads as light.
    #[inline] pub fn get(&self, x: usize, y: usize) -> bool { x < self.size && y < self.size && self.m[y * self.size + x] }
    #[inline] fn set(&mut self, x: usize, y: usize, d: bool) { self.m[y * self.size + x] = d; }
    pub fn version(&self) -> usize { (self.size - 17) / 4 }

    /// From rows of modules (`rows[y][x]`); the size must be a QR size and the rows square.
    pub fn from_rows(rows: &[Vec<bool>]) -> Result<Grid, String> {
        let n = rows.len();
        if !(21..=177).contains(&n) || (n - 17) % 4 != 0 { return Err(format!("{n} modules per side is not a valid QR size")); }
        if let Some((y, r)) = rows.iter().enumerate().find(|(_, r)| r.len() != n) {
            return Err(format!("module grid is not square (row {y} has {} of {n} columns)", r.len()));
        }
        Ok(Grid { size: n, m: rows.concat() })
    }
    pub fn rows(&self) -> Vec<Vec<bool>> { self.m.chunks(self.size).map(|r| r.to_vec()).collect() }
}

// ── segments ──

const ALNUM: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

fn alnum_val(c: u8) -> Option<u32> { ALNUM.iter().position(|&a| a == c).map(|p| p as u32) }

pub fn mode_of(data: &[u8]) -> Mode {
    if data.iter().all(u8::is_ascii_digit) { Mode::Numeric }
    else if data.iter().all(|&c| alnum_val(c).is_some()) { Mode::Alnum }
    else { Mode::Byte }
}

fn cc_bits(mode: Mode, v: usize) -> usize {
    let class = if v <= 9 { 0 } else if v <= 26 { 1 } else { 2 };
    match mode { Mode::Numeric => [10, 12, 14][class], Mode::Alnum => [9, 11, 13][class], Mode::Byte => [8, 16, 16][class] }
}

/// Bits of one segment holding `n` characters (header included).
pub fn segment_bits(mode: Mode, n: usize, v: usize) -> usize {
    4 + cc_bits(mode, v) + match mode { Mode::Numeric => (10 * n + 2) / 3, Mode::Alnum => (11 * n + 1) / 2, Mode::Byte => 8 * n }
}

/// Characters of `mode` that fit one symbol of version `v` at `level` (with `extra` header bits).
pub fn capacity(mode: Mode, v: usize, level: Level, extra: usize) -> usize {
    let bits = data_bytes(v, level) * 8;
    let max_cc = (1usize << cc_bits(mode, v)) - 1;
    let (mut lo, mut hi) = (0usize, max_cc);
    if extra + segment_bits(mode, 0, v) > bits { return 0; }
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if extra + segment_bits(mode, mid, v) <= bits { lo = mid } else { hi = mid - 1 }
    }
    lo
}

struct Bits { v: Vec<u8>, n: usize }
impl Bits {
    fn new() -> Self { Bits { v: Vec::new(), n: 0 } }
    fn push(&mut self, val: u32, len: usize) {
        for i in (0..len).rev() {
            if self.n % 8 == 0 { self.v.push(0); }
            if (val >> i) & 1 != 0 { *self.v.last_mut().unwrap() |= 0x80 >> (self.n % 8); }
            self.n += 1;
        }
    }
}

fn write_segment(b: &mut Bits, data: &[u8], mode: Mode, v: usize) {
    let cc = cc_bits(mode, v);
    match mode {
        Mode::Numeric => {
            b.push(0b0001, 4); b.push(data.len() as u32, cc);
            for ch in data.chunks(3) {
                let val = ch.iter().fold(0u32, |a, &c| a * 10 + (c - b'0') as u32);
                b.push(val, [0, 4, 7, 10][ch.len()]);
            }
        }
        Mode::Alnum => {
            b.push(0b0010, 4); b.push(data.len() as u32, cc);
            for ch in data.chunks(2) {
                let a = alnum_val(ch[0]).unwrap();
                if ch.len() == 2 { b.push(a * 45 + alnum_val(ch[1]).unwrap(), 11) } else { b.push(a, 6) }
            }
        }
        Mode::Byte => {
            b.push(0b0100, 4); b.push(data.len() as u32, cc);
            for &c in data { b.push(c as u32, 8); }
        }
    }
}

/// Structured Append header: this symbol's index, the group size and the XOR of the whole message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sa { pub index: u8, pub total: u8, pub parity: u8 }

// ── layout ──

struct Blocks { nb: usize, ec: usize, base: usize, extra: usize, data: usize }
impl Blocks {
    fn new(v: usize, level: Level) -> Self {
        let (nb, ec) = VERSIONS[v - 1].ec[level.idx()];
        let data = data_bytes(v, level);
        Blocks { nb, ec, base: data / nb, extra: data % nb, data }
    }
    /// The last `extra` blocks hold one more data byte.
    fn len(&self, b: usize) -> usize { self.base + (b >= self.nb - self.extra) as usize }
    fn offset(&self, b: usize) -> usize { (0..b).map(|i| self.len(i)).sum() }
    /// For each interleaved codeword position, its index in the block-order stream (all data, then each block's checks).
    fn interleave(&self) -> Vec<usize> {
        let offs: Vec<usize> = (0..self.nb).map(|b| self.offset(b)).collect();
        let mut o = Vec::with_capacity(self.data + self.nb * self.ec);
        for i in 0..=self.base { for b in 0..self.nb { if i < self.len(b) { o.push(offs[b] + i); } } }
        for i in 0..self.ec { for b in 0..self.nb { o.push(self.data + b * self.ec + i); } }
        o
    }
}

pub(crate) fn alignment_coords(v: usize) -> Vec<usize> {
    let (size, t) = (size_of(v), &VERSIONS[v - 1]);
    let mut c = vec![4];
    let mut p = t.apos;
    while p + 5 < size { c.push(p); p += t.astride; }
    c
}

fn format_positions(size: usize) -> [[(usize, usize); 15]; 2] {
    let mut a = [(0, 0); 15];
    let mut b = [(0, 0); 15];
    for i in 0..15 {
        a[i] = match i { 0..=5 => (8, i), 6..=7 => (8, i + 1), 8 => (7, 8), _ => (14 - i, 8) };
        b[i] = if i < 8 { (size - 1 - i, 8) } else { (8, size - 15 + i) };
    }
    [a, b]
}

fn bch_format(d: u32) -> u32 {
    let mut r = d << 10;
    for i in (10..15).rev() { if (r >> i) & 1 != 0 { r ^= 0x537 << (i - 10); } }
    (d << 10) | r
}
/// The masked 15-bit format word for (level, mask).
pub fn format_word(level: Level, mask: u8) -> u32 { bch_format(((level.idx() as u32 ^ 1) << 3) | mask as u32) ^ 0x5412 }

/// Function patterns drawn, and the data-module positions in placement order.
struct Template { grid: Grid, order: Vec<usize> }

fn template(v: usize) -> Template {
    let size = size_of(v);
    let mut g = Grid::blank(size);
    let mut func = vec![false; size * size];
    let mut put = |g: &mut Grid, x: usize, y: usize, d: bool| { g.set(x, y, d); func[y * size + x] = true; };
    for i in 0..size { put(&mut g, 6, i, i % 2 == 0); put(&mut g, i, 6, i % 2 == 0); }
    for (fx, fy) in [(0, 0), (size - 7, 0), (0, size - 7)] {
        for dy in -1i32..=7 {
            for dx in -1i32..=7 {
                let (x, y) = (fx as i32 + dx, fy as i32 + dy);
                if x < 0 || y < 0 || x >= size as i32 || y >= size as i32 { continue; }
                let dist = (dx - 3).abs().max((dy - 3).abs());
                put(&mut g, x as usize, y as usize, dist != 2 && dist != 4);
            }
        }
    }
    let ac = alignment_coords(v);
    for &ay in &ac {
        for &ax in &ac {
            if (ax < 7 && ay < 7) || (ax < 7 && ay + 5 >= size - 7) || (ax + 5 >= size - 7 && ay < 7) { continue; }
            for dy in 0..5i32 { for dx in 0..5i32 {
                put(&mut g, ax + dx as usize, ay + dy as usize, (dx - 2).abs().max((dy - 2).abs()) != 1);
            } }
        }
    }
    if v >= 7 {
        let p = VERSIONS[v - 1].pattern;
        for k in 0..18 {
            let d = (p >> k) & 1 != 0;
            let (a, b) = (k / 3, size - 11 + k % 3);
            put(&mut g, a, b, d);
            put(&mut g, b, a, d);
        }
    }
    for copy in format_positions(size) { for (x, y) in copy { put(&mut g, x, y, false); } }   // reserved; drawn per mask
    put(&mut g, 8, size - 8, true);                                                          // the dark module

    let mut order = Vec::new();
    let (mut right, mut up) = (size as i32 - 1, true);
    while right >= 1 {
        if right == 6 { right = 5; }
        for k in 0..size {
            let y = if up { size - 1 - k } else { k };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                if !func[y * size + x] { order.push(y * size + x); }
            }
        }
        up = !up;
        right -= 2;
    }
    Template { grid: g, order }
}

#[inline] fn mask_at(m: u8, x: usize, y: usize) -> bool {
    let (i, j) = (y, x);
    match m {
        0 => (i + j) % 2 == 0,
        1 => i % 2 == 0,
        2 => j % 3 == 0,
        3 => (i + j) % 3 == 0,
        4 => (i / 2 + j / 3) % 2 == 0,
        5 => (i * j) % 2 + (i * j) % 3 == 0,
        6 => ((i * j) % 2 + (i * j) % 3) % 2 == 0,
        _ => ((i * j) % 3 + (i + j) % 2) % 2 == 0,
    }
}

fn draw_format(g: &mut Grid, level: Level, mask: u8) {
    let w = format_word(level, mask);
    for copy in format_positions(g.size) {
        for (i, (x, y)) in copy.into_iter().enumerate() { g.set(x, y, (w >> i) & 1 != 0); }
    }
}

/// Mask penalty over the whole symbol (spec §2.8 rules 1–4).
pub fn penalty(g: &Grid) -> u32 {
    let n = g.size;
    let mut score = 0u32;
    let line = |k: usize, i: usize, row: bool| if row { g.get(i, k) } else { g.get(k, i) };
    const A: [bool; 11] = [true, false, true, true, true, false, true, false, false, false, false];
    const B: [bool; 11] = [false, false, false, false, true, false, true, true, true, false, true];
    for row in [true, false] {
        for k in 0..n {
            let mut run = 1;
            for i in 1..=n {
                if i < n && line(k, i, row) == line(k, i - 1, row) { run += 1; continue; }
                if run >= 5 { score += 3 + (run - 5) as u32; }
                run = 1;
            }
            for s in 0..=n.saturating_sub(11) {
                let m = |p: &[bool; 11]| (0..11).all(|t| line(k, s + t, row) == p[t]);
                if m(&A) || m(&B) { score += 40; }
            }
        }
    }
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let c = g.get(x, y);
            if g.get(x + 1, y) == c && g.get(x, y + 1) == c && g.get(x + 1, y + 1) == c { score += 3; }
        }
    }
    let dark = g.m.iter().filter(|&&d| d).count();
    let p = dark * 100 / (n * n);
    let low = p / 5 * 5;
    let high = low + 5;
    score + (low.abs_diff(50) / 5).min(high.abs_diff(50) / 5) as u32 * 10
}

/// Lays out a bit stream already holding the segment(s): terminator, padding, blocks, RS, placement, mask.
fn finish(mut b: Bits, v: usize, level: Level, mask: Option<u8>) -> Grid {
    let bl = Blocks::new(v, level);
    let cap = bl.data * 8;
    let n = cap - b.n;
    if n <= 4 { b.push(0, n) } else {
        b.push(0, 4);
        let pad = (8 - b.n % 8) % 8;
        b.push(0, pad);
        let mut alt = [0xEC, 0x11].into_iter().cycle();
        while b.n < cap { b.push(alt.next().unwrap(), 8); }
    }
    let data = b.v;
    let mut stream = data.clone();
    for blk in 0..bl.nb {
        let o = bl.offset(blk);
        stream.extend(rs::encode(&data[o..o + bl.len(blk)], bl.ec));
    }
    let inter: Vec<u8> = bl.interleave().into_iter().map(|i| stream[i]).collect();
    let t = template(v);
    let nbits = inter.len() * 8;
    let build = |m: u8| {
        let mut g = t.grid.clone();
        for (i, &pos) in t.order.iter().enumerate() {
            let bit = i < nbits && (inter[i / 8] >> (7 - i % 8)) & 1 != 0;
            g.m[pos] = bit ^ mask_at(m, pos % g.size, pos / g.size);
        }
        draw_format(&mut g, level, m);
        g
    };
    match mask {
        Some(m) => build(m),
        None => {
            let mut best: Option<(u32, Grid)> = None;
            for m in 0..8 {
                let g = build(m);
                let s = penalty(&g);
                if best.as_ref().is_none_or(|(bs, _)| s < *bs) { best = Some((s, g)); }
            }
            best.unwrap().1
        }
    }
}

fn bits_for(data: &[u8], mode: Mode, v: usize, sa: Option<Sa>) -> Bits {
    let mut b = Bits::new();
    if let Some(s) = sa { b.push(0b0011, 4); b.push(s.index as u32, 4); b.push(s.total as u32 - 1, 4); b.push(s.parity as u32, 8); }
    write_segment(&mut b, data, mode, v);
    b
}

fn fits(data: &[u8], mode: Mode, v: usize, level: Level, sa: bool) -> bool {
    (if sa { 20 } else { 0 }) + segment_bits(mode, data.len(), v) <= data_bytes(v, level) * 8
        && data.len() < (1 << cc_bits(mode, v))
}

/// The smallest version that holds `data` in one symbol.
pub fn min_version(data: &[u8], level: Level) -> Option<usize> {
    let mode = mode_of(data);
    (1..=40).find(|&v| fits(data, mode, v, level, false))
}

/// Largest prefix of `data` that fits one symbol (each prefix in its own tightest mode).
pub fn max_payload(data: &[u8], level: Level) -> usize {
    let (mut lo, mut hi) = (0usize, data.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if min_version(&data[..mid], level).is_some() { lo = mid } else { hi = mid - 1 }
    }
    lo
}

/// One symbol, smallest version, best mask.
pub fn encode(data: &[u8], level: Level) -> Result<Grid, QrError> {
    let v = min_version(data, level)
        .ok_or(QrError::Capacity { bytes: data.len(), max: max_payload(data, level), level, symbols: 1 })?;
    Ok(finish(bits_for(data, mode_of(data), v, None), v, level, None))
}

/// One symbol at a forced version (and optionally a forced mask).
pub fn encode_version(data: &[u8], level: Level, v: usize, mask: Option<u8>) -> Result<Grid, QrError> {
    if !(1..=40).contains(&v) { return Err(QrError::Other(format!("QR version {v} out of range"))); }
    let mode = mode_of(data);
    if !fits(data, mode, v, level, false) { return Err(QrError::Other(format!("input does not fit QR version {v} at level {level}"))); }
    Ok(finish(bits_for(data, mode, v, None), v, level, mask))
}

/// Structured Append: one plain symbol if it fits, else 2–16 symbols of one version.
pub fn encode_structured(data: &[u8], level: Level) -> Result<Vec<Grid>, QrError> {
    if let Ok(g) = encode(data, level) { return Ok(vec![g]); }
    let mode = mode_of(data);
    let parity = data.iter().fold(0u8, |a, &b| a ^ b);
    for n in 2..=16usize {
        let chunks = split_even(data, n);
        if let Some(v) = (1..=40).find(|&v| chunks.iter().all(|c| fits(c, mode, v, level, true))) {
            return Ok(chunks.iter().enumerate().map(|(i, c)| {
                let sa = Sa { index: i as u8, total: n as u8, parity };
                finish(bits_for(c, mode, v, Some(sa)), v, level, None)
            }).collect());
        }
    }
    // the largest prefix whose even 16-way split fits, under the whole input's mode
    let ok = |len: usize| split_even(&data[..len], 16).iter().all(|c| fits(c, mode, 40, level, true));
    let (mut lo, mut hi) = (0, data.len());
    while lo < hi { let mid = (lo + hi).div_ceil(2); if ok(mid) { lo = mid } else { hi = mid - 1 } }
    Err(QrError::Capacity { bytes: data.len(), max: lo, level, symbols: 16 })
}

/// `n` contiguous chunks whose lengths differ by at most one, the first `len % n` one longer.
pub fn split_even(data: &[u8], n: usize) -> Vec<&[u8]> {
    let (base, extra) = (data.len() / n, data.len() % n);
    let mut out = Vec::with_capacity(n);
    let mut p = 0;
    for i in 0..n { let l = base + (i < extra) as usize; out.push(&data[p..p + l]); p += l; }
    out
}

// ── decode ──

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub data: Vec<u8>,
    pub version: usize,
    pub level: Level,
    pub mask: u8,
    /// "numeric", "alphanumeric", "byte", "mixed", or "" with no segments
    pub mode: &'static str,
    pub sa: Option<Sa>,
}

struct Reader<'a> { d: &'a [u8], pos: usize }
impl Reader<'_> {
    fn left(&self) -> usize { self.d.len() * 8 - self.pos }
    fn read(&mut self, n: usize) -> Result<u32, String> {
        if self.left() < n { return Err("truncated QR data stream".into()); }
        let mut v = 0;
        for _ in 0..n { v = (v << 1) | ((self.d[self.pos / 8] >> (7 - self.pos % 8)) & 1) as u32; self.pos += 1; }
        Ok(v)
    }
}

/// (level, mask) from the two format copies; None if neither is within distance 3 of a valid word.
fn read_format(g: &Grid) -> Option<(Level, u8)> {
    let mut best: Option<(u32, u32)> = None;
    for copy in format_positions(g.size) {
        let w = copy.iter().enumerate().fold(0u32, |a, (i, &(x, y))| a | ((g.get(x, y) as u32) << i));
        let (mut bd, mut bdist) = (0, u32::MAX);
        for d in 0..32 {
            let dist = ((bch_format(d) ^ 0x5412) ^ w).count_ones();
            if dist < bdist { bd = d; bdist = dist; }
        }
        if best.is_none_or(|(_, b)| bdist < b) { best = Some((bd, bdist)); }
    }
    let (d, dist) = best?;
    (dist <= 3).then(|| (Level::ALL[((d >> 3) ^ 1) as usize], (d & 7) as u8))
}

pub fn decode(g: &Grid) -> Result<Decoded, String> {
    let v = g.version();
    if size_of(v) != g.size || !(1..=40).contains(&v) { return Err(format!("{} modules per side is not a valid QR size", g.size)); }
    let (level, mask) = read_format(g).ok_or("unreadable QR format information")?;
    let t = template(v);
    let bl = Blocks::new(v, level);
    let inter = bl.interleave();
    let mut stream = vec![0u8; inter.len()];
    for (i, &pos) in t.order.iter().enumerate().take(inter.len() * 8) {
        if g.m[pos] ^ mask_at(mask, pos % g.size, pos / g.size) { stream[inter[i / 8]] |= 0x80 >> (i % 8); }
    }
    let mut data = Vec::with_capacity(bl.data);
    for b in 0..bl.nb {
        let (o, l) = (bl.offset(b), bl.len(b));
        let mut blk: Vec<u8> = stream[o..o + l].to_vec();
        blk.extend_from_slice(&stream[bl.data + b * bl.ec..bl.data + (b + 1) * bl.ec]);
        rs::correct(&mut blk, bl.ec).map_err(|e| format!("block {b}: {e}"))?;
        data.extend_from_slice(&blk[..l]);
    }

    let mut r = Reader { d: &data, pos: 0 };
    let (mut out, mut modes, mut sa) = (Vec::new(), Vec::<&'static str>::new(), None);
    while r.left() >= 4 {
        let m = r.read(4)?;
        match m {
            0 => break,
            3 => { let i = r.read(4)? as u8; let t = r.read(4)? as u8 + 1; let p = r.read(8)? as u8; sa = Some(Sa { index: i, total: t, parity: p }); }
            1 => {
                let mut n = r.read(cc_bits(Mode::Numeric, v))? as usize;
                let digits = |out: &mut Vec<u8>, val: u32, k: usize| for i in (0..k).rev() { out.push(b'0' + (val / 10u32.pow(i as u32) % 10) as u8) };
                while n >= 3 { let x = r.read(10)?; if x > 999 { return Err("malformed QR data segment".into()); } digits(&mut out, x, 3); n -= 3; }
                if n == 2 { let x = r.read(7)?; if x > 99 { return Err("malformed QR data segment".into()); } digits(&mut out, x, 2); }
                if n == 1 { let x = r.read(4)?; if x > 9 { return Err("malformed QR data segment".into()); } digits(&mut out, x, 1); }
                modes.push("numeric");
            }
            2 => {
                let mut n = r.read(cc_bits(Mode::Alnum, v))? as usize;
                while n >= 2 {
                    let x = r.read(11)?;
                    if x >= 45 * 45 { return Err("malformed QR data segment".into()); }
                    out.push(ALNUM[(x / 45) as usize]); out.push(ALNUM[(x % 45) as usize]); n -= 2;
                }
                if n == 1 { let x = r.read(6)?; if x >= 45 { return Err("malformed QR data segment".into()); } out.push(ALNUM[x as usize]); }
                modes.push("alphanumeric");
            }
            4 => {
                let n = r.read(cc_bits(Mode::Byte, v))? as usize;
                for _ in 0..n { out.push(r.read(8)? as u8); }
                modes.push("byte");
            }
            m => return Err(format!("unsupported QR segment mode {m}")),
        }
    }
    let mode = match modes.first() { None => "", Some(f) if modes.iter().all(|m| m == f) => f, _ => "mixed" };
    Ok(Decoded { data: out, version: v, level, mask, mode, sa })
}

/// Structured Append parts, in any order → the message.
pub fn reassemble(parts: &[Decoded]) -> Result<Vec<u8>, String> {
    let first = parts.first().ok_or("no QR symbols to reassemble")?;
    let f = first.sa.ok_or("symbols are not part of a Structured Append group")?;
    let mut slots: Vec<Option<&[u8]>> = vec![None; f.total as usize];
    for p in parts {
        let s = p.sa.ok_or("mixed structured and plain symbols")?;
        if s.total != f.total { return Err("symbols disagree on group size".into()); }
        let slot = slots.get_mut(s.index as usize).ok_or(format!("symbol index {} out of range", s.index))?;
        if slot.is_some() { return Err(format!("duplicate symbol {}", s.index + 1)); }
        *slot = Some(&p.data);
    }
    let mut out = Vec::new();
    for (i, s) in slots.iter().enumerate() { out.extend_from_slice(s.ok_or(format!("missing symbol {} of {}", i + 1, f.total))?); }
    if out.iter().fold(0u8, |a, &b| a ^ b) != f.parity { return Err("structured-append parity mismatch".into()); }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid_from(s: &str) -> Grid {
        Grid::from_rows(&s.lines().map(|l| l.bytes().map(|b| b == b'#').collect()).collect::<Vec<_>>()).unwrap()
    }

    const HELLO_M: &str = "\
#######..##...#######
#.....#.##....#.....#
#.###.#..#.##.#.###.#
#.###.#...##..#.###.#
#.###.#.##..#.#.###.#
#.....#.....#.#.....#
#######.#.#.#.#######
..........###........
#.#.#.#..#.#....#..#.
..#.##....#...#....##
.#.#..#.###.#...#####
##..#.........#....#.
.##.#.##..#.#.#.#....
........####.#.#..###
#######...##.###..###
#.....#...####.##....
#.###.#.#.##.###...##
#.###.#..#....##..##.
#.###.#.###.#...#.#.#
#.....#..#....#.#..#.
#######.###.#.##...##";

    #[test]
    fn golden_hello_m() {
        assert_eq!(encode(b"hello", Level::M).unwrap(), grid_from(HELLO_M));
        assert_eq!(encode_version(b"hello", Level::M, 1, Some(0)).unwrap(), grid_from(HELLO_M));
    }

    #[test]
    fn mask_penalties() {   // spec §16.1
        for (text, level, want) in [
            (&b"hello"[..], Level::M, [288, 390, 290, 440, 540, 370, 397, 359]),
            (b"HELLO WORLD", Level::Q, [347, 470, 506, 441, 539, 516, 314, 558]),
            (b"01234567", Level::M, [297, 533, 397, 452, 570, 637, 419, 406]),
        ] {
            let got: Vec<u32> = (0..8).map(|m| penalty(&encode_version(text, level, 1, Some(m)).unwrap())).collect();
            assert_eq!(got, want, "{}", String::from_utf8_lossy(text));
        }
    }

    #[test]
    fn format_words() {   // spec §16.3
        let want = [0x5412, 0x5125, 0x5e7c, 0x5b4b, 0x45f9, 0x40ce, 0x4f97, 0x4aa0, 0x77c4, 0x72f3, 0x7daa, 0x789d, 0x662f, 0x6318, 0x6c41, 0x6976,
                    0x1689, 0x13be, 0x1ce7, 0x19d0, 0x0762, 0x0255, 0x0d0c, 0x083b, 0x355f, 0x3068, 0x3f31, 0x3a06, 0x24b4, 0x2183, 0x2eda, 0x2bed];
        for d in 0..32u32 { assert_eq!(bch_format(d) ^ 0x5412, want[d as usize]); }
    }

    #[test]
    fn capacities() {   // spec §16.2
        for (l, byte, alnum, num, v12) in [(Level::L, 2953, 4296, 7089, 370), (Level::M, 2331, 3391, 5596, 290),
                                           (Level::Q, 1663, 2420, 3993, 206), (Level::H, 1273, 1852, 3057, 158)] {
            assert_eq!(capacity(Mode::Byte, 40, l, 0), byte);
            assert_eq!(capacity(Mode::Alnum, 40, l, 0), alnum);
            assert_eq!(capacity(Mode::Numeric, 40, l, 0), num);
            assert_eq!(data_bytes(12, l), v12);
            assert_eq!(max_payload(&vec![b'z'; 5000], l), byte);
        }
    }

    #[test]
    fn round_trips_every_version_and_level() {
        let mut x = 99u32;
        for v in 1..=40 {
            for l in Level::ALL {
                let n = capacity(Mode::Byte, v, l, 0);
                let data: Vec<u8> = (0..n).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect();
                let g = encode_version(&data, l, v, Some((v % 8) as u8)).unwrap();
                let d = decode(&g).unwrap();
                assert_eq!((d.data, d.version, d.level, d.mask), (data, v, l, (v % 8) as u8), "v{v} {l}");
            }
        }
        for s in [&b""[..], b"0", b"12345678901", b"HELLO WORLD $%*+-./:", b"mixed Case \x00\xff"] {
            let d = decode(&encode(s, Level::Q).unwrap()).unwrap();
            assert_eq!(d.data, s);
        }
    }

    #[test]
    fn corrects_flipped_modules() {
        let g = encode(b"the quick brown fox jumps over the lazy dog", Level::H).unwrap();
        let t = template(g.version());
        let mut bad = g.clone();
        for (k, &pos) in t.order.iter().enumerate() { if k % 56 == 0 { bad.m[pos] = !bad.m[pos]; } }   // one bit in every 7th codeword
        assert_ne!(bad, g);
        assert_eq!(decode(&bad).unwrap().data, b"the quick brown fox jumps over the lazy dog");
    }

    #[test]
    fn structured_append() {
        let data: Vec<u8> = (0..5000).map(|i| (i * 7 % 251) as u8).collect();
        let parts = encode_structured(&data, Level::M).unwrap();
        assert!(parts.len() > 1 && parts.len() <= 16);
        let mut dec: Vec<Decoded> = parts.iter().map(|g| decode(g).unwrap()).collect();
        dec.reverse();
        assert_eq!(reassemble(&dec).unwrap(), data);
        assert_eq!(encode_structured(b"small", Level::M).unwrap().len(), 1);
        assert!(reassemble(&dec[1..]).unwrap_err().starts_with("missing symbol"));
        let mut dup = dec.clone(); dup.push(dec[0].clone());
        assert!(reassemble(&dup).unwrap_err().starts_with("duplicate symbol"));
        match encode_structured(&vec![b'z'; 60_000], Level::M) {
            Err(QrError::Capacity { max, symbols: 16, .. }) => assert_eq!(max, 37264),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn rejects_bad_sizes() {
        assert!(Grid::from_rows(&vec![vec![false; 22]; 22]).is_err());
        assert!(Grid::from_rows(&vec![vec![false; 21]; 20]).is_err());
    }
}
