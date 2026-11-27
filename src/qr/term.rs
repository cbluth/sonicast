//! Terminal art: a module grid as Unicode half blocks, full blocks or braille (optionally ANSI-coloured),
//! and the parser that reads any of them back. Frames in a stream are separated by a blank line.

use super::code::{decode, Decoded, Grid};
use super::color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyphs { Half, Full, Braille }

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub glyphs: Glyphs,
    /// quiet zone in modules (0 means 4)
    pub quiet: usize,
    /// dark/light as ANSI colours instead of the terminal's own foreground
    pub color: bool,
    pub inverse: bool,
}
impl Default for Style { fn default() -> Self { Style { glyphs: Glyphs::Half, quiet: 4, color: false, inverse: false } } }

fn qz(q: usize) -> usize { if q == 0 { 4 } else { q } }

/// (columns, rows) of terminal cells a symbol of `size` modules takes.
pub fn dims(size: usize, s: &Style) -> (usize, usize) {
    let d = size + 2 * qz(s.quiet);
    match s.glyphs { Glyphs::Half => (d, d.div_ceil(2)), Glyphs::Full => (2 * d, d), Glyphs::Braille => (d.div_ceil(2), d.div_ceil(4)) }
}

pub fn render(g: &Grid, s: &Style) -> String {
    let q = qz(s.quiet);
    let d = g.size + 2 * q;
    // padded lookup: beyond the code (quiet zone, and any rounding past `d`) is light, then inverse applies
    let dark = |x: usize, y: usize| (x >= q && y >= q && g.get(x - q, y - q)) ^ s.inverse;
    let mut out = String::new();
    match s.glyphs {
        Glyphs::Half => for y in (0..d).step_by(2) {
            let mut cur = (0, 0);
            for x in 0..d {
                let (t, b) = (dark(x, y), if y + 1 < d { dark(x, y + 1) } else { s.inverse });
                if s.color {
                    let c = (if t { 30 } else { 97 }, if b { 40 } else { 107 });
                    if c != cur { out += &format!("\x1b[{};{}m", c.0, c.1); cur = c; }
                    out.push('▀');
                } else {
                    out.push(match (t, b) { (true, true) => '█', (true, false) => '▀', (false, true) => '▄', _ => ' ' });
                }
            }
            if s.color { out += "\x1b[0m"; }
            out.push('\n');
        },
        Glyphs::Full => for y in 0..d {
            let mut cur = 0;
            for x in 0..d {
                let k = dark(x, y);
                if s.color {
                    let c = if k { 40 } else { 107 };
                    if c != cur { out += &format!("\x1b[{c}m"); cur = c; }
                    out += "  ";
                } else { out += if k { "██" } else { "  " }; }
            }
            if s.color { out += "\x1b[0m"; }
            out.push('\n');
        },
        Glyphs::Braille => {
            const BITS: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
            for y in (0..d).step_by(4) {
                if s.color { out += "\x1b[30;107m"; }
                for x in (0..d).step_by(2) {
                    let mut bits = 0;
                    for (dy, row) in BITS.iter().enumerate() {
                        for (dx, &b) in row.iter().enumerate() {
                            let (xx, yy) = (x + dx, y + dy);
                            if if xx < d && yy < d { dark(xx, yy) } else { s.inverse } { bits |= b; }
                        }
                    }
                    out.push(char::from_u32(0x2800 + bits).unwrap());
                }
                if s.color { out += "\x1b[0m"; }
                out.push('\n');
            }
        }
    }
    out
}

// ── parsing ──

/// A colour as SGR set it: a basic code (30–37, 90–97, 40–47, 100–107), a 256-colour index or truecolour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sgr { None, Basic(u8), Idx(u8), Rgb(u8, u8, u8) }

#[derive(Clone, Copy, Debug)]
pub struct Cell { pub ch: char, pub fg: Sgr, pub bg: Sgr }

/// One line → cells, tracking SGR colours. Other escape sequences (cursor moves, clears) are skipped.
pub fn cells(line: &str) -> Vec<Cell> {
    let (mut out, mut fg, mut bg) = (Vec::new(), Sgr::None, Sgr::None);
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\r' { continue; }
        if c != '\x1b' { out.push(Cell { ch: c, fg, bg }); continue; }
        if it.peek() != Some(&'[') { it.next(); continue; }      // two-character escape
        it.next();
        let mut params = String::new();
        let mut fin = None;
        for ch in it.by_ref() {
            if ('\x40'..='\x7e').contains(&ch) { fin = Some(ch); break; }
            params.push(ch);
        }
        if fin != Some('m') { continue; }
        let p: Vec<&str> = params.split(';').collect();
        let mut i = 0;
        while i < p.len() {
            let n: Option<u16> = if p[i].is_empty() { Some(0) } else { p[i].parse().ok() };
            match n {
                Some(0) => { fg = Sgr::None; bg = Sgr::None; }
                Some(38) | Some(48) if p.get(i + 1) == Some(&"5") => {
                    let v = Sgr::Idx(p.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(0));
                    if n == Some(38) { fg = v } else { bg = v }
                    i += 2;
                }
                Some(38) | Some(48) if p.get(i + 1) == Some(&"2") => {
                    let c = |k: usize| p.get(i + k).and_then(|s| s.parse().ok()).unwrap_or(0);
                    let v = Sgr::Rgb(c(2), c(3), c(4));
                    if n == Some(38) { fg = v } else { bg = v }
                    i += 4;
                }
                Some(c @ (30..=37 | 90..=97)) => fg = Sgr::Basic(c as u8),
                Some(c @ (40..=47 | 100..=107)) => bg = Sgr::Basic(c as u8),
                Some(39) => fg = Sgr::None,
                Some(49) => bg = Sgr::None,
                _ => {}
            }
            i += 1;
        }
    }
    out
}

/// Art → modules (quiet zone still included). None if there are no glyphs at all.
pub fn parse(text: &str) -> Option<Vec<Vec<bool>>> {
    let lines: Vec<Vec<Cell>> = text.lines().map(cells).filter(|c| !c.is_empty()).collect();
    if lines.is_empty() { return None; }
    let any = |f: &dyn Fn(char) -> bool| lines.iter().flatten().any(|c| f(c.ch));
    let width = lines.iter().map(Vec::len).max().unwrap_or(0);
    let colored = |c: &Cell| c.fg != Sgr::None || c.bg != Sgr::None;
    let mut m: Vec<Vec<bool>> = Vec::new();
    if any(&|ch| ('\u{2800}'..='\u{28ff}').contains(&ch)) {
        const BITS: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
        for l in &lines {
            let mut rows = vec![vec![false; width * 2]; 4];
            for (x, c) in l.iter().enumerate() {
                let b = (c.ch as u32).wrapping_sub(0x2800);
                if b > 0xff { continue; }
                for (dy, row) in BITS.iter().enumerate() { for (dx, &bit) in row.iter().enumerate() { rows[dy][2 * x + dx] = b & bit != 0; } }
            }
            m.extend(rows);
        }
    } else if any(&|ch| ch == '▀' || ch == '▄') {
        for l in &lines {
            let (mut top, mut bot) = (vec![false; width], vec![false; width]);
            for (x, c) in l.iter().enumerate() {
                if colored(c) { top[x] = c.fg == Sgr::Basic(30); bot[x] = c.bg == Sgr::Basic(40); }
                else { top[x] = c.ch == '█' || c.ch == '▀'; bot[x] = c.ch == '█' || c.ch == '▄'; }
            }
            m.push(top); m.push(bot);
        }
    } else {
        for l in &lines {
            m.push((0..width / 2).map(|x| l.get(2 * x).is_some_and(|c| if colored(c) { c.bg == Sgr::Basic(40) } else { c.ch == '█' })).collect());
        }
    }
    Some(m)
}

/// Modules with padding → the tight symbol: un-invert (the quiet-zone corner is light), crop to the dark bounding box.
pub fn normalize(mut m: Vec<Vec<bool>>) -> Option<Vec<Vec<bool>>> {
    if m.first().and_then(|r| r.first()).copied().unwrap_or(false) {
        for r in &mut m { for v in r.iter_mut() { *v = !*v; } }
        // inverse art pads short lines and the half-block bottom with light, which now reads dark: drop it
        let w = m.iter().map(Vec::len).max().unwrap_or(0);
        for r in &mut m { r.resize(w, false); }
    }
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (y, r) in m.iter().enumerate() {
        for (x, &d) in r.iter().enumerate() { if d { x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); } }
    }
    if x0 == usize::MAX { return None; }
    Some(m[y0..=y1].iter().map(|r| (x0..=x1).map(|x| r.get(x).copied().unwrap_or(false)).collect()).collect())
}

/// Blocks of consecutive non-blank lines (a blank line separates frames).
pub fn split_blocks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    for l in text.split('\n') {
        if l.trim_end_matches('\r').is_empty() { if !cur.is_empty() { out.push(cur.join("\n")); cur.clear(); } }
        else { cur.push(l); }
    }
    if !cur.is_empty() { out.push(cur.join("\n")); }
    out
}

/// One block of art → its symbols: one, or one per channel that decodes for RGB art (colour-depth art is
/// one symbol over its planes). Empty: no code in this block.
pub fn decode_block(text: &str) -> Result<Vec<Decoded>, String> {
    if super::rgb::is_rgb(text) { return super::rgb::decode_art(text); }
    if color::is_color(text) { return color::decode_art(text).map(|d| vec![d]); }
    let Some(m) = parse(text) else { return Ok(vec![]) };
    let Some(rows) = normalize(m) else { return Ok(vec![]) };
    Ok(vec![decode(&Grid::from_rows(&rows)?)?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qr::code::{encode, Level};

    #[test]
    fn round_trips_every_style() {
        for text in [&b"hi"[..], b"https://example.com/a/b?c=d", &[0u8, 1, 2, 255, 254][..]] {
            for l in [Level::M, Level::H] {
                let g = encode(text, l).unwrap();
                for glyphs in [Glyphs::Half, Glyphs::Full, Glyphs::Braille] {
                    for color in [false, true] {
                        for inverse in [false, true] {
                            for quiet in [1, 2, 4] {
                                let s = Style { glyphs, quiet, color, inverse };
                                let art = render(&g, &s);
                                let (w, h) = dims(g.size, &s);
                                assert_eq!(art.lines().count(), h, "{s:?}");
                                if !color { assert!(art.lines().all(|l| l.chars().count() == w), "{s:?}"); }
                                let d = decode_block(&art).unwrap().pop().unwrap_or_else(|| panic!("no code: {s:?}"));
                                assert_eq!(d.data, text, "{s:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rendered_hi_matches_spec() {   // spec §16.7
        let g = encode(b"hi", Level::M).unwrap();
        let half = render(&g, &Style { quiet: 1, ..Style::default() });
        assert_eq!(half.lines().next().unwrap(), " ▄▄▄▄▄▄▄  ▄▄▄▄ ▄▄▄▄▄▄▄ ");
        assert_eq!(half.lines().count(), 12);
        let br = render(&g, &Style { quiet: 1, glyphs: Glyphs::Braille, ..Style::default() });
        assert_eq!(br.lines().next().unwrap(), "⢰⢒⣒⢲⢀⡶⣲⢰⢒⣒⢲⠀");
        let col = render(&g, &Style { quiet: 1, color: true, ..Style::default() });
        assert_eq!(col.lines().next().unwrap(),
            "\x1b[97;107m▀\x1b[97;40m▀▀▀▀▀▀▀\x1b[97;107m▀▀\x1b[97;40m▀▀▀▀\x1b[97;107m▀\x1b[97;40m▀▀▀▀▀▀▀\x1b[97;107m▀\x1b[0m");
        let full = render(&g, &Style { quiet: 1, color: true, glyphs: Glyphs::Full, ..Style::default() });
        assert_eq!(full.lines().next().unwrap(), format!("\x1b[107m{}\x1b[0m", " ".repeat(46)));
    }

    #[test]
    fn tolerates_cursor_escapes_and_stripped_trailing_spaces() {
        let g = encode(b"playback", Level::M).unwrap();
        let art = render(&g, &Style::default());
        let mangled = format!("\x1b[H\x1b[2J{}", art.lines().map(str::trim_end).collect::<Vec<_>>().join("\n"));
        assert_eq!(decode_block(&mangled).unwrap()[0].data, b"playback");
    }

    #[test]
    fn blocks() {
        assert_eq!(split_blocks("a\nb\n\n\r\nc\n"), vec!["a\nb", "c"]);
        assert!(decode_block("frame 3/10").unwrap().is_empty());
    }
}
