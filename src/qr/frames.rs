//! sonicast over QR: each frame is one fountain packet (the same packets the audio channel carries),
//! as `SC1:` + base45 text. Base45 uses exactly the QR alphanumeric alphabet, so the frame is printable
//! (camera apps and BarcodeDetector return it intact) at ~3% over binary. Any ≈K distinct frames rebuild
//! the payload, in any order, mixed freely with audio packets; there is no "last missing frame".

use super::code::{capacity, decode, encode, encode_version, min_version, reassemble, split_even, Decoded, Grid, Level, Mode, QrError};
use crate::link::{packet_len, Carousel, Collector};

pub const MAGIC: &str = "SC1:";

const B45: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

/// RFC 9285.
pub fn base45(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len().div_ceil(2) * 3);
    for ch in data.chunks(2) {
        let mut n = if ch.len() == 2 { ch[0] as u32 * 256 + ch[1] as u32 } else { ch[0] as u32 };
        let k = if ch.len() == 2 { 3 } else { 2 };
        for _ in 0..k { s.push(B45[(n % 45) as usize] as char); n /= 45; }
    }
    s
}

pub fn unbase45(s: &[u8]) -> Option<Vec<u8>> {
    let val = |c: u8| B45.iter().position(|&b| b == c).map(|p| p as u32);
    let mut out = Vec::with_capacity(s.len() / 3 * 2 + 1);
    for ch in s.chunks(3) {
        match ch.len() {
            3 => { let n = val(ch[0])? + val(ch[1])? * 45 + val(ch[2])? * 2025; if n > 0xffff { return None; } out.push((n >> 8) as u8); out.push(n as u8); }
            2 => { let n = val(ch[0])? + val(ch[1])? * 45; if n > 0xff { return None; } out.push(n as u8); }
            _ => return None,
        }
    }
    Some(out)
}

pub fn b45_len(n: usize) -> usize { n / 2 * 3 + (n % 2) * 2 }

pub fn frame_text(packet: &[u8]) -> String { format!("{MAGIC}{}", base45(packet)) }

/// The packet inside a frame's text, or None if this isn't a sonicast frame.
pub fn parse_frame(payload: &[u8]) -> Option<Vec<u8>> {
    unbase45(payload.strip_prefix(MAGIC.as_bytes())?)
}

fn frame_chars(t: u16) -> usize { MAGIC.len() + b45_len(packet_len(t)) }

/// Smallest QR version whose `depth` planes hold one frame at symbol size `t`.
pub fn frame_version(t: u16, level: Level, depth: usize) -> Option<usize> {
    let per_plane = frame_chars(t).div_ceil(depth);
    (1..=40).find(|&v| capacity(Mode::Alnum, v, level, 0) >= per_plane)
}

/// The largest symbol size (multiple of 8) whose frame fits `depth` planes of version `v`.
pub fn symbol_size_for(v: usize, level: Level, depth: usize) -> Option<u16> {
    let cap = capacity(Mode::Alnum, v, level, 0) * depth;
    let mut t: u16 = 8;
    if frame_chars(t) > cap { return None; }
    while t < 8192 && frame_chars(t + 8) <= cap { t += 8; }
    Some(t)
}

/// A frame's text → its symbols: one plain QR, or `depth` colour planes of a common version.
pub fn frame_symbols(text: &str, level: Level, v: usize, depth: usize) -> Result<Vec<Grid>, QrError> {
    if depth <= 1 { return Ok(vec![encode_version(text.as_bytes(), level, v, None)?]); }
    split_even(text.as_bytes(), depth).iter().map(|c| encode_version(c, level, v, None)).collect()
}

/// Endless frames of one payload.
pub struct Sender {
    car: Carousel,
    pub level: Level,
    pub version: usize,
    pub depth: usize,
    pub symbol_size: u16,
}

impl Sender {
    /// Frames sized to QR version `v` (`depth` colour planes each, 1 = plain QR).
    pub fn new(data: &[u8], level: Level, v: usize, depth: usize) -> Result<Self, QrError> {
        let t = symbol_size_for(v, level, depth)
            .ok_or_else(|| QrError::Other(format!("QR version {v} at level {level} is too small for a frame; try a larger version")))?;
        crate::link::check_size(data.len(), t).map_err(QrError::Other)?;
        Ok(Self { car: Carousel::with_symbol_size(data, t), level, version: v, depth, symbol_size: t })
    }

    /// Frames at symbol size `t` (to share a receiver with audio, `t` = link::T), in the smallest version that fits.
    pub fn with_symbol_size(data: &[u8], t: u16, level: Level, depth: usize) -> Result<Self, QrError> {
        let v = frame_version(t, level, depth).ok_or_else(|| QrError::Other(format!("a {t}-byte frame doesn't fit any QR version at level {level}")))?;
        crate::link::check_size(data.len(), t).map_err(QrError::Other)?;
        Ok(Self { car: Carousel::with_symbol_size(data, t), level, version: v, depth, symbol_size: t })
    }

    /// See `Carousel::skip_source`.
    pub fn skip_source(&mut self, offset: u32) { self.car.skip_source(offset); }

    /// Frames a lossless reader needs.
    pub fn needed(&self) -> usize { self.car.source_count() }

    pub fn next_text(&mut self) -> String { frame_text(&self.car.next_packet()) }

    /// Three independent frames (three packets) for the red, green and blue channels: see `rgb`.
    pub fn next_rgb(&mut self) -> [Grid; 3] {
        [(); 3].map(|_| frame_symbols(&self.next_text(), self.level, self.version, 1).expect("frame sized to fit").remove(0))
    }

    pub fn next_symbols(&mut self) -> Vec<Grid> {
        let t = self.next_text();
        frame_symbols(&t, self.level, self.version, self.depth).expect("frame sized to fit")
    }
}

/// How a payload went out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split { Auto, Plain, Sa, Frames }

impl Split {
    pub fn parse(s: &str) -> Result<Split, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Split::Auto),
            "none" | "off" | "one" | "single" | "plain" => Ok(Split::Plain),
            "sa" | "append" | "structured" => Ok(Split::Sa),
            "frames" | "animated" | "anim" | "camera" | "cam" | "scan" | "fountain" => Ok(Split::Frames),
            _ => Err(format!("invalid split mode {s:?}: want auto, none, sa or frames")),
        }
    }
}

/// Collects symbols from any source (terminal art, camera, scanner text) until the payload is whole:
/// one plain symbol, a Structured Append group, or enough fountain frames.
#[derive(Default)]
pub struct Receiver {
    pub col: Collector,
    sa: Vec<Decoded>,
    pub result: Option<Vec<u8>>,
    /// frames that carried a valid packet (repeats included)
    pub frames: u32,
    /// symbols decoded, and the last one's (version, level, mask, mode)
    pub symbols: u32,
    pub last: Option<(usize, Level, u8, &'static str)>,
}

impl Receiver {
    pub fn new() -> Self { Self::default() }

    pub fn done(&self) -> bool { self.result.is_some() }

    /// (have, want): distinct packets vs ≈needed, or SA symbols vs group size; (0, 0) before anything arrived.
    pub fn progress(&self) -> (u32, u32) {
        if let Some(s) = self.sa.first().and_then(|d| d.sa) { return (self.sa.len() as u32, s.total as u32); }
        if self.result.is_some() && self.col.needed == 0 { return (1, 1); }
        (self.col.seen(), self.col.needed)
    }

    /// A decoded symbol. Returns whether the payload is complete.
    pub fn add(&mut self, d: Decoded) -> Result<bool, String> {
        if self.done() { return Ok(true); }
        self.symbols += 1;
        self.last = Some((d.version, d.level, d.mask, d.mode));
        if let Some(s) = d.sa {
            if self.sa.first().and_then(|f| f.sa).is_some_and(|f| f.total != s.total || f.parity != s.parity) { self.sa.clear(); }
            if self.sa.iter().any(|p| p.sa.unwrap().index == s.index) { return Ok(false); }
            self.sa.push(d);
            if self.sa.len() == s.total as usize { self.result = Some(reassemble(&self.sa)?); }
            return Ok(self.done());
        }
        Ok(self.add_payload(&d.data))
    }

    /// A symbol's content only (e.g. from a scanner that returns text). A plain symbol completes the
    /// receive unless frames are already being collected (then it's someone else's code in view).
    pub fn add_payload(&mut self, p: &[u8]) -> bool {
        if self.done() { return true; }
        if p.starts_with(MAGIC.as_bytes()) {   // ours, even if damaged: never mistaken for a plain payload
            if parse_frame(p).is_some_and(|pkt| self.col.feed_packet(&pkt)) {
                self.frames += 1;
                if let Some(r) = self.col.result.take() { self.result = Some(r); }
            }
            return self.done();
        }
        if self.col.needed == 0 && self.sa.is_empty() { self.result = Some(p.to_vec()); }
        self.done()
    }
}

/// Symbols for `data` under a split mode, and the mode used. Frames are `frames` long (default: enough
/// for a lossless reader plus a quarter more, so a camera can miss some).
pub fn encode_split(data: &[u8], level: Level, split: Split, frame_version: usize, depth: usize, frames: Option<usize>)
    -> Result<(Vec<Vec<Grid>>, Split), QrError>
{
    let single = |g: Grid| vec![vec![g]];
    match split {
        Split::Plain if depth > 1 => Ok((vec![super::color::encode(data, level, depth, None)?], Split::Plain)),
        Split::Plain => Ok((single(encode(data, level)?), Split::Plain)),
        Split::Sa => {
            if depth > 1 { return Err(QrError::Other("colour depth works with frames, not structured append (that is for standard scanners)".into())); }
            let parts = super::code::encode_structured(data, level)?;
            let mode = if parts.len() == 1 { Split::Plain } else { Split::Sa };
            Ok((parts.into_iter().map(|g| vec![g]).collect(), mode))
        }
        Split::Auto => {
            let plain = if depth > 1 { super::color::encode(data, level, depth, None).ok() } else { min_version(data, level).and_then(|_| encode(data, level).ok()).map(|g| vec![g]) };
            match plain {
                Some(p) => Ok((vec![p], Split::Plain)),
                None => encode_split(data, level, Split::Frames, frame_version, depth, frames),
            }
        }
        Split::Frames => {
            if data.is_empty() { return Err(QrError::Other("nothing to encode".into())); }
            let mut s = Sender::new(data, level, frame_version, depth)?;
            let n = frames.unwrap_or_else(|| s.needed() + s.needed().div_ceil(4));
            Ok(((0..n).map(|_| s.next_symbols()).collect(), Split::Frames))
        }
    }
}

/// Decodes a stream of terminal art (blocks separated by blank lines) into the payload.
/// Blocks that fail to decode are skipped and counted, since the fountain doesn't need them.
pub fn decode_art(text: &str) -> Result<(Vec<u8>, Receiver, usize), String> {
    let mut r = Receiver::new();
    let (mut bad, mut first_err) = (0, None);
    for block in super::term::split_blocks(text) {
        match super::term::decode_block(&block) {
            Ok(ds) => { let mut done = false; for d in ds { if r.add(d)? { done = true; break; } } if done { break; } }
            Err(e) => { bad += 1; first_err.get_or_insert(e); }
        }
    }
    match r.result.take() {
        Some(data) => Ok((data, r, bad)),
        None => {
            let (have, want) = r.progress();
            Err(match (want, first_err) {
                (0, Some(e)) => e,
                (0, None) => "no QR code found in input".into(),
                _ => format!("incomplete: have {have} of ≈{want} packets{}", if bad > 0 { format!(" ({bad} unreadable block(s))") } else { String::new() }),
            })
        }
    }
}

/// Decodes one plain symbol's grid (for callers holding grids instead of art).
pub fn decode_grid(g: &Grid) -> Result<Decoded, String> { decode(g) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qr::term::{render, Glyphs, Style};

    #[test]
    fn base45_rfc_vectors() {
        assert_eq!(base45(b"AB"), "BB8");
        assert_eq!(base45(b"Hello!!"), "%69 VD92EX0");
        assert_eq!(base45(b"base-45"), "UJCLQE7W581");
        assert_eq!(unbase45(b"QED8WEX0").unwrap(), b"ietf!");
        assert!(unbase45(b"GGW").is_none());   // 65536+
        for n in 0..40 { let d: Vec<u8> = (0..n).map(|i| (i * 37) as u8).collect(); assert_eq!(unbase45(base45(&d).as_bytes()).unwrap(), d); }
    }

    #[test]
    fn frame_sizes() {
        assert_eq!(symbol_size_for(12, Level::M, 1), Some(248));
        let t = symbol_size_for(16, Level::L, 1).unwrap();
        assert!(t >= crate::link::T, "v16-L holds an audio-sized frame ({t})");
        assert_eq!(frame_version(crate::link::T, Level::L, 1), Some(16));
        assert_eq!(frame_version(crate::link::T, Level::M, 1), Some(18));
        assert!(symbol_size_for(12, Level::M, 4).unwrap() > 4 * 248);
        assert!(symbol_size_for(1, Level::H, 1).is_none());
    }

    #[test]
    fn art_round_trip_frames_out_of_order_with_repeats_and_losses() {
        let data: Vec<u8> = (0..7000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let (frames, mode) = encode_split(&data, Level::M, Split::Auto, 12, 1, None).unwrap();
        assert_eq!(mode, Split::Frames);
        let style = Style { glyphs: Glyphs::Half, quiet: 2, ..Style::default() };
        let mut blocks: Vec<String> = frames.iter().map(|f| render(&f[0], &style)).collect();
        blocks.reverse();
        blocks.remove(3);                          // lose two frames, repeat one
        blocks.remove(7);
        blocks.insert(5, blocks[0].clone());
        let (out, r, bad) = decode_art(&blocks.join("\n")).unwrap();
        assert_eq!((out, bad), (data, 0));
        assert!(r.frames >= 1);
    }

    #[test]
    fn colour_depth_frames_and_plain_and_sa() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7 + i / 3) as u8).collect();
        for k in 2..=4 {
            let (frames, mode) = encode_split(&data, Level::M, Split::Frames, 12, k, None).unwrap();
            assert_eq!(mode, Split::Frames);
            let art: Vec<String> = frames.iter().map(|f| crate::qr::color::render(f, 1, false)).collect();
            assert_eq!(decode_art(&art.join("\n")).unwrap().0, data, "depth {k}");
        }
        let (p, mode) = encode_split(b"https://example.com", Level::M, Split::Auto, 12, 1, None).unwrap();
        assert_eq!((p.len(), mode), (1, Split::Plain));
        assert_eq!(decode_art(&render(&p[0][0], &Style::default())).unwrap().0, b"https://example.com");
        let (sa, mode) = encode_split(&data, Level::M, Split::Sa, 12, 1, None).unwrap();
        assert_eq!(mode, Split::Sa);
        let art: Vec<String> = sa.iter().rev().map(|f| render(&f[0], &Style::default())).collect();
        assert_eq!(decode_art(&art.join("\n")).unwrap().0, data);
    }

    #[test]
    fn receiver_restarts_and_ignores_strangers() {
        let a = b"first payload, long enough for a few frames ".repeat(30);
        let b = b"second payload, also several frames long... ".repeat(30);
        let mut sa = Sender::new(&a, Level::M, 8, 1).unwrap();
        let mut sb = Sender::new(&b, Level::M, 8, 1).unwrap();
        let mut r = Receiver::new();
        for _ in 0..3 { r.add_payload(sa.next_text().as_bytes()); }
        assert!(!r.add_payload(b"https://some.other/qr"), "a stranger's QR mid-transfer is ignored");
        for _ in 0..3 { r.add_payload(sb.next_text().as_bytes()); }   // sender switched: restart on b
        for _ in 0..sa.needed() + 4 { if r.add_payload(sa.next_text().as_bytes()) { break; } }   // and back to a: still completes
        assert_eq!(r.result.as_deref(), Some(&a[..]));
    }
}
