//! Minimal ustar/PAX writer + reader and zstd wrap/unwrap (ruzstd, pure Rust).

use ruzstd::encoding::{compress_to_vec, CompressionLevel};

pub struct TarWriter { buf: Vec<u8> }

impl TarWriter {
    pub fn new() -> Self { Self { buf: Vec::new() } }

    pub fn add(&mut self, path: &str, data: &[u8], mtime: u64) {
        let p = path.trim_start_matches('/').as_bytes();
        match split_ustar(p) {
            Some((name, prefix)) => self.header(name, prefix, data.len() as u64, mtime, b'0'),
            None => {
                let rec = pax_record("path", p);
                self.header(b"././@PaxHeader", b"", rec.len() as u64, mtime, b'x');
                self.buf.extend_from_slice(&rec);
                self.pad();
                self.header(&p[p.len() - 100..], b"", data.len() as u64, mtime, b'0');
            }
        }
        self.buf.extend_from_slice(data);
        self.pad();
    }

    /// tar → zstd (ruzstd currently implements Fastest ≈ level 1 on the encode side).
    pub fn finish_zstd(self) -> Vec<u8> {
        compress_to_vec(&self.finish()[..], CompressionLevel::Fastest)
    }
    /// Plain tar. `unpack` tells it from zstd by the magic bytes, so receivers need no setting.
    pub fn finish(mut self) -> Vec<u8> {
        self.buf.extend_from_slice(&[0u8; 1024]);
        self.buf
    }

    fn pad(&mut self) { let r = self.buf.len() % 512; if r != 0 { self.buf.resize(self.buf.len() + 512 - r, 0); } }

    fn header(&mut self, name: &[u8], prefix: &[u8], size: u64, mtime: u64, kind: u8) {
        let mut h = [0u8; 512];
        put(&mut h, 0, name, 100);
        put(&mut h, 100, b"0000644\0", 8);
        put(&mut h, 108, b"0000000\0", 8);
        put(&mut h, 116, b"0000000\0", 8);
        put(&mut h, 124, format!("{size:011o}\0").as_bytes(), 12);
        put(&mut h, 136, format!("{mtime:011o}\0").as_bytes(), 12);
        h[148..156].fill(b' ');
        h[156] = kind;
        put(&mut h, 257, b"ustar\0", 6);
        put(&mut h, 263, b"00", 2);
        put(&mut h, 345, prefix, 155);
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        put(&mut h, 148, format!("{sum:06o}\0 ").as_bytes(), 8);
        self.buf.extend_from_slice(&h);
    }
}

fn put(h: &mut [u8; 512], off: usize, s: &[u8], n: usize) { let l = s.len().min(n); h[off..off + l].copy_from_slice(&s[..l]); }

/// name ≤ 100, or prefix ≤ 155 + '/' + name ≤ 100.
fn split_ustar(p: &[u8]) -> Option<(&[u8], &[u8])> {
    if p.len() <= 100 { return Some((p, &p[..0])); }
    p.iter().enumerate().rev()
        .find(|&(i, &ch)| ch == b'/' && i <= 155 && p.len() - i - 1 <= 100 && i + 1 < p.len())
        .map(|(i, _)| (&p[i + 1..], &p[..i]))
}

/// "<len> key=value\n" where len counts itself.
fn pax_record(key: &str, val: &[u8]) -> Vec<u8> {
    let base = key.len() + val.len() + 3;
    let mut total = base + 1;
    loop { let t = base + total.to_string().len(); if t == total { break; } total = t; }
    let mut r = format!("{total} {key}=").into_bytes();
    r.extend_from_slice(val);
    r.push(b'\n');
    r
}

/// Received message → files. zstd and tar are detected by magic; anything else is one blob.
pub fn unpack(msg: &[u8]) -> Vec<(String, Vec<u8>)> {
    let data = if msg.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) { zstd_decode(msg).unwrap_or_else(|| msg.to_vec()) }
               else { msg.to_vec() };
    if data.len() >= 512 && &data[257..262] == b"ustar" {
        if let Some(v) = untar(&data) { if !v.is_empty() { return v; } }
    }
    vec![("message.bin".into(), data)]
}

/// The most a received payload may decompress to: a few KB of zstd can claim gigabytes.
pub const MAX_UNPACKED: usize = 1 << 30;

/// None if it isn't valid zstd or would decompress past `MAX_UNPACKED` (then the receiver keeps the
/// compressed bytes as one blob instead).
fn zstd_decode(src: &[u8]) -> Option<Vec<u8>> { zstd_decode_max(src, MAX_UNPACKED) }

fn zstd_decode_max(src: &[u8], max: usize) -> Option<Vec<u8>> {
    use ruzstd::decoding::StreamingDecoder;
    use ruzstd::io::Read;
    let mut s = src;
    let mut dec = StreamingDecoder::new(&mut s).ok()?;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = dec.read(&mut buf).ok()?;
        if n == 0 { return Some(out); }
        if out.len() + n > max { return None; }
        out.extend_from_slice(&buf[..n]);
    }
}

fn cstr(f: &[u8]) -> &[u8] { &f[..f.iter().position(|&b| b == 0).unwrap_or(f.len())] }

fn untar(d: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut o = 0;
    let mut pax_path: Option<String> = None;
    while o + 512 <= d.len() {
        let h = &d[o..o + 512];
        if h.iter().all(|&b| b == 0) { break; }
        let size = usize::from_str_radix(core::str::from_utf8(cstr(&h[124..136])).ok()?.trim(), 8).ok()?;
        let kind = h[156];
        o += 512;
        let body = d.get(o..o + size)?;
        match kind {
            b'x' => pax_path = parse_pax_path(body),
            b'0' | 0 => {
                let name = pax_path.take().unwrap_or_else(|| {
                    let mut s = String::from_utf8_lossy(cstr(&h[345..500])).into_owned();
                    if !s.is_empty() { s.push('/'); }
                    s + &String::from_utf8_lossy(cstr(&h[0..100]))
                });
                out.push((name, body.to_vec()));
            }
            _ => pax_path = None,
        }
        o += size.div_ceil(512) * 512;
    }
    Some(out)
}

fn parse_pax_path(b: &[u8]) -> Option<String> {
    core::str::from_utf8(b).ok()?.split_inclusive('\n')
        .filter_map(|rec| rec.split_once(' ').map(|(_, kv)| kv))
        .find_map(|kv| kv.strip_prefix("path=").map(|v| v.trim_end_matches('\n').to_string()))
}

#[cfg(test)]
mod bomb_tests {
    use super::*;

    #[test]
    fn decompression_is_capped() {
        let z = compress_to_vec(&vec![0u8; 4 << 20][..], CompressionLevel::Fastest);   // 4 MiB of zeros: a few KB
        assert!(z.len() < 64 << 10);
        assert_eq!(zstd_decode_max(&z, 8 << 20).map(|d| d.len()), Some(4 << 20));
        assert!(zstd_decode_max(&z, 1 << 20).is_none());   // past the cap: refused, not expanded
    }
}
