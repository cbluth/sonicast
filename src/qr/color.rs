//! Colour depth: K = 2–4 standard QR symbols ("planes") overlaid, each module's colour carrying K bits,
//! drawn with 256-colour ANSI. K× the data per cell, but only for terminal text: it doesn't survive a camera.

use super::code::{decode, encode_version, max_payload, min_version, split_even, Decoded, Grid, Level, QrError};
use super::term::{cells, Sgr};

/// Palette index (bit k = plane k dark) → ANSI 256-colour code. Index 0 (all light, the quiet zone) is white.
pub const PALETTE: [u8; 16] = [15, 196, 46, 21, 226, 201, 51, 0, 208, 93, 118, 27, 199, 244, 130, 87];

fn index_of(code: u8) -> u8 { PALETTE.iter().position(|&c| c == code).unwrap_or(0) as u8 }

/// `data` split evenly over `k` planes of one common version (`version` forces it).
pub fn encode(data: &[u8], level: Level, k: usize, version: Option<usize>) -> Result<Vec<Grid>, QrError> {
    if !(2..=4).contains(&k) { return Err(QrError::Other("colour depth must be 2-4".into())); }
    let chunks = split_even(data, k);
    let v = match version {
        Some(v) => v,
        None => {
            let mut v = 1;
            for c in &chunks {
                v = v.max(min_version(c, level).ok_or_else(|| QrError::Capacity { bytes: data.len(), max: max_payload(c, level) * k, level, symbols: 1 })?);
            }
            v
        }
    };
    chunks.iter().map(|c| encode_version(c, level, v, None)).collect()
}

pub fn render(planes: &[Grid], quiet: usize, full: bool) -> String {
    let q = if quiet == 0 { 4 } else { quiet };
    let size = planes[0].size;
    let d = size + 2 * q;
    let idx = |x: usize, y: usize| -> u8 {
        if x < q || y < q { return 0; }
        planes.iter().enumerate().fold(0, |a, (k, p)| a | ((p.get(x - q, y - q) as u8) << k))
    };
    let mut out = String::new();
    if full {
        for y in 0..d {
            let mut cur = None;
            for x in 0..d {
                let c = PALETTE[idx(x, y) as usize];
                if cur != Some(c) { out += &format!("\x1b[48;5;{c}m"); cur = Some(c); }
                out += "  ";
            }
            out += "\x1b[0m\n";
        }
    } else {
        for y in (0..d).step_by(2) {
            let mut cur = None;
            for x in 0..d {
                let c = (PALETTE[idx(x, y) as usize], PALETTE[if y + 1 < d { idx(x, y + 1) } else { 0 } as usize]);
                if cur != Some(c) { out += &format!("\x1b[38;5;{};48;5;{}m", c.0, c.1); cur = Some(c); }
                out.push('▀');
            }
            out += "\x1b[0m\n";
        }
    }
    out
}

pub fn is_color(text: &str) -> bool { text.contains("38;5;") || text.contains("48;5;") }

pub fn decode_art(text: &str) -> Result<Decoded, String> {
    let lines: Vec<_> = text.lines().map(cells).filter(|c| !c.is_empty()).collect();
    if lines.is_empty() { return Err("no colour QR found in input".into()); }
    let ix = |s: Sgr| if let Sgr::Idx(c) = s { index_of(c) } else { 0 };
    let half = lines.iter().flatten().any(|c| c.ch == '▀');
    let mut m: Vec<Vec<u8>> = Vec::new();
    for l in &lines {
        if half {
            m.push(l.iter().map(|c| ix(c.fg)).collect());
            m.push(l.iter().map(|c| ix(c.bg)).collect());
        } else {
            m.push(l.iter().step_by(2).map(|c| ix(c.bg)).collect());
        }
    }
    let (mut x0, mut y0, mut x1, mut y1, mut or) = (usize::MAX, usize::MAX, 0, 0, 0u8);
    for (y, r) in m.iter().enumerate() {
        for (x, &v) in r.iter().enumerate() {
            if v != 0 { x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); or |= v; }
        }
    }
    if x0 == usize::MAX { return Err("no colour modules found".into()); }
    let k = 8 - or.leading_zeros() as usize;
    if !(2..=4).contains(&k) || or as usize != (1 << k) - 1 { return Err(format!("not a recognisable colour-depth code (depth {k})")); }
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
    if w != h { return Err(format!("colour code is not square ({w}×{h})")); }
    let planes: Vec<Grid> = (0..k).map(|b| Grid::from_rows(&(y0..=y1)
        .map(|y| (x0..=x1).map(|x| m[y].get(x).is_some_and(|&v| v >> b & 1 != 0)).collect()).collect::<Vec<_>>()))
        .collect::<Result<_, _>>()?;
    let mut out: Option<Decoded> = None;
    for (b, p) in planes.iter().enumerate() {
        let d = decode(p).map_err(|e| format!("plane {b}: {e}"))?;
        match &mut out { None => out = Some(d), Some(o) => o.data.extend(d.data) }
    }
    Ok(out.unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qr::code::encode;
    use crate::qr::term::decode_block;

    #[test]
    fn round_trips_and_is_denser() {
        let data: Vec<u8> = (0..1500u32).map(|i| (i * 31 % 256) as u8).collect();
        let mono = encode(&data, Level::M).unwrap().size;
        for k in 2..=4 {
            let planes = super::encode(&data, Level::M, k, None).unwrap();
            assert!(planes[0].size < mono, "k={k}");
            for full in [false, true] {
                let art = render(&planes, 2, full);
                assert!(is_color(&art));
                assert_eq!(decode_block(&art).unwrap()[0].data, data, "k={k} full={full}");
            }
        }
        assert!(super::encode(&data, Level::M, 5, None).is_err());
    }

    #[test]
    fn first_line_matches_spec() {   // spec §16.8
        let art = render(&super::encode(b"hello color", Level::M, 2, None).unwrap(), 1, false);
        let e = "\x1b[";
        assert_eq!(art.lines().next().unwrap(), format!(
            "{e}38;5;15;48;5;15m▀{e}38;5;15;48;5;21m▀▀▀▀▀▀▀{e}38;5;15;48;5;15m▀{e}38;5;15;48;5;46m▀{e}38;5;15;48;5;15m▀{e}38;5;15;48;5;46m▀{e}38;5;15;48;5;196m▀{e}38;5;15;48;5;15m▀▀{e}38;5;15;48;5;21m▀▀▀▀▀▀▀{e}38;5;15;48;5;15m▀{e}0m"));
    }
}
