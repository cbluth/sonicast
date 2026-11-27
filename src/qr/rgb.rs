//! RGB frames: three independent QR symbols in the red, green and blue channels of one picture, drawn with
//! the 8 colours of full-on/full-off channels. Each channel is a plain QR on its own (dark = that channel
//! off), so a camera reads it by scanning each colour channel as greyscale, and a channel it misses costs
//! only that symbol. Unlike the 256-colour depth (`color`), this is made to survive a camera.

use super::code::{decode, Decoded, Grid};
use super::scan::{scan, ScanError};
use super::term::{cells, Sgr};

/// Channel values of the module at (x, y) of a quiet-zoned picture: 0 where that plane is dark, else 255.
fn rgb_at(planes: &[Grid; 3], q: usize, x: usize, y: usize) -> [u8; 3] {
    let n = planes[0].size;
    let dark = |p: &Grid| x >= q && y >= q && x - q < n && y - q < n && p.get(x - q, y - q);
    [0, 1, 2].map(|c| if dark(&planes[c]) { 0 } else { 255 })
}

/// Module bitmask per pixel (bit c set = channel c dark), quiet zone excluded: what the web page draws.
pub fn mask(planes: &[Grid; 3]) -> Vec<u8> {
    let n = planes[0].size;
    let mut m = vec![0u8; n * n];
    for (c, p) in planes.iter().enumerate() { for y in 0..n { for x in 0..n { if p.get(x, y) { m[y * n + x] |= 1 << c; } } } }
    m
}

/// Truecolour terminal art: half blocks (two module rows per line), or `full` (two cells per module).
pub fn render(planes: &[Grid; 3], quiet: usize, full: bool) -> String {
    let q = if quiet == 0 { 4 } else { quiet };
    let d = planes[0].size + 2 * q;
    let mut out = String::new();
    if full {
        for y in 0..d {
            let mut cur = None;
            for x in 0..d {
                let c = rgb_at(planes, q, x, y);
                if cur != Some(c) { out += &format!("\x1b[48;2;{};{};{}m", c[0], c[1], c[2]); cur = Some(c); }
                out += "  ";
            }
            out += "\x1b[0m\n";
        }
    } else {
        for y in (0..d).step_by(2) {
            let mut cur = None;
            for x in 0..d {
                let c = (rgb_at(planes, q, x, y), rgb_at(planes, q, x, y + 1));
                if cur != Some(c) {
                    out += &format!("\x1b[38;2;{};{};{};48;2;{};{};{}m", c.0[0], c.0[1], c.0[2], c.1[0], c.1[1], c.1[2]);
                    cur = Some(c);
                }
                out.push('▀');
            }
            out += "\x1b[0m\n";
        }
    }
    out
}

pub fn is_rgb(text: &str) -> bool { text.contains("38;2;") || text.contains("48;2;") }

/// RGB art → the symbols of whichever channels decode (an error only if none do).
pub fn decode_art(text: &str) -> Result<Vec<Decoded>, String> {
    let lines: Vec<_> = text.lines().map(cells).filter(|c| !c.is_empty()).collect();
    if lines.is_empty() { return Err("no RGB QR found in input".into()); }
    // a cell's colour → per-channel darkness bits; uncoloured cells are light
    let bits = |s: Sgr| if let Sgr::Rgb(r, g, b) = s { (r < 128) as u8 | ((g < 128) as u8) << 1 | ((b < 128) as u8) << 2 } else { 0 };
    let half = lines.iter().flatten().any(|c| c.ch == '▀');
    let mut m: Vec<Vec<u8>> = Vec::new();
    for l in &lines {
        if half {
            m.push(l.iter().map(|c| bits(c.fg)).collect());
            m.push(l.iter().map(|c| bits(c.bg)).collect());
        } else {
            m.push(l.iter().step_by(2).map(|c| bits(c.bg)).collect());
        }
    }
    let mut out = Vec::new();
    let mut first_err = None;
    for c in 0..3 {
        let rows: Vec<Vec<bool>> = m.iter().map(|r| r.iter().map(|&v| v >> c & 1 != 0).collect()).collect();
        let res = super::term::normalize(rows).ok_or_else(|| "no modules".to_string())
            .and_then(|r| Grid::from_rows(&r)).and_then(|g| decode(&g));
        match res { Ok(d) => out.push(d), Err(e) => { first_err.get_or_insert(format!("{} channel: {e}", ["red", "green", "blue"][c])); } }
    }
    if out.is_empty() { Err(first_err.unwrap_or_else(|| "no RGB QR found".into())) } else { Ok(out) }
}

/// One colour channel of an RGBA image.
pub fn channel(rgba: &[u8], c: usize) -> Vec<u8> { rgba.chunks_exact(4).map(|p| p[c]).collect() }

/// Scans the three channels of an RGBA image; one result per channel.
pub fn scan_channels(rgba: &[u8], w: usize, h: usize) -> [Result<Decoded, ScanError>; 3] {
    [0, 1, 2].map(|c| scan(&channel(rgba, c), w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qr::code::{encode_version, Level};
    use crate::qr::term::split_blocks;

    fn planes() -> [Grid; 3] {
        [b"red plane".as_slice(), b"green plane", b"blue plane"].map(|t| encode_version(t, Level::M, 5, None).unwrap())
    }

    #[test]
    fn art_round_trips() {
        for full in [false, true] {
            let art = render(&planes(), 2, full);
            assert!(is_rgb(&art) && split_blocks(&art).len() == 1);
            let got: Vec<_> = decode_art(&art).unwrap().into_iter().map(|d| d.data).collect();
            assert_eq!(got, [b"red plane".to_vec(), b"green plane".to_vec(), b"blue plane".to_vec()], "full={full}");
        }
    }

    /// Picture → camera-ish RGBA with 20% crosstalk between channels and noise, then per-channel scans.
    #[test]
    fn camera_scan_with_crosstalk() {
        let p = planes();
        let (px, q) = (6usize, 4usize);
        let d = (p[0].size + 2 * q) * px;
        let w = d + 60;
        let mut rgba = vec![0u8; w * w * 4];
        let mut s = 12345u32;
        for y in 0..w { for x in 0..w {
            let (mx, my) = ((x as i64 - 30) / px as i64, (y as i64 - 30) / px as i64);
            let c = if mx < 0 || my < 0 || mx as usize >= d / px || my as usize >= d / px { [255; 3] } else { rgb_at(&p, q, mx as usize, my as usize) };
            let c = [c[0] as f64, c[1] as f64, c[2] as f64];
            let mix = [0.7 * c[0] + 0.2 * c[1] + 0.1 * c[2], 0.15 * c[0] + 0.7 * c[1] + 0.15 * c[2], 0.1 * c[0] + 0.2 * c[1] + 0.7 * c[2]];
            for k in 0..3 {
                s ^= s << 13; s ^= s >> 17; s ^= s << 5;
                rgba[(y * w + x) * 4 + k] = (mix[k] * 0.8 + 20.0 + (s % 30) as f64).min(255.0) as u8;
            }
            rgba[(y * w + x) * 4 + 3] = 255;
        } }
        let got: Vec<_> = scan_channels(&rgba, w, w).into_iter().map(|r| r.map(|d| d.data)).collect();
        assert_eq!(got, [Ok(b"red plane".to_vec()), Ok(b"green plane".to_vec()), Ok(b"blue plane".to_vec())]);
    }
}
