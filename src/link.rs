//! Fountain layer: RaptorQ carousel → CRC32 → one 512-byte LDPC info block per packet.
//!
//! Info block = [ ver | msg_id u16 | OTI[12] | raptorq packet (4 B id + T) | crc32 | pad ]
//! LDPC (ECC) fixes bit errors; CRC32 catches the rare false decode; RaptorQ turns every
//! lost or failed block into a harmless erasure and rebuilds the object from any ≈K blocks.

use crate::fec::INFO_BYTES;
use raptorq::{Decoder, Encoder, EncodingPacket, ObjectTransmissionInformation};
use std::collections::HashSet;

pub const T: u16 = 488;                       // RaptorQ symbol size on audio (multiple of 8)
const VER: u8 = 3;
const OFF_PKT: usize = 15;                    // ver | msg_id u16 | OTI[12]
const BODY: usize = OFF_PKT + 4 + T as usize; // 507 on audio
const _: () = assert!(BODY + 4 <= INFO_BYTES);

/// The largest transfer a receiver accepts, and senders refuse to start beyond. Packets aren't authenticated
/// (the CRC only catches noise), so anyone in earshot or camera view can claim any size: this bounds the
/// memory a forged packet can make a receiver commit (a CLI, or a phone's browser tab).
pub const MAX_TRANSFER: u64 = 1 << 30;
/// The most source symbols a receiver sets up (its decoder keeps a slot per symbol up front), so a forged
/// packet can't pair an allowed size with a tiny symbol size to multiply that bookkeeping.
pub const MAX_SYMBOLS: u64 = 1 << 22;

/// RaptorQ's per-block limit (RFC 6330 K'max).
const MAX_BLOCK_SYMBOLS: u64 = 56_403;

/// Coding parameters a receiver can set up a decoder for without running out of memory or tripping one of
/// RaptorQ's assertions (a panic, which aborts the CLI and kills the browser's receive worker). Anyone can
/// send them, so they're checked against RFC 6330's partitioning rules here first.
fn plausible(oti: &ObjectTransmissionInformation) -> bool {
    let (len, t) = (oti.transfer_length(), oti.symbol_size() as u64);
    let (z, n, al) = (oti.source_blocks() as u64, oti.sub_blocks() as u64, oti.symbol_alignment() as u64);
    if len == 0 || len > MAX_TRANSFER || t < 8 || al == 0 || t % al != 0 || z == 0 || n == 0 { return false; }
    let kt = len.div_ceil(t);
    kt <= MAX_SYMBOLS && z <= kt && kt.div_ceil(z) <= MAX_BLOCK_SYMBOLS && n <= t / al
}

/// Whether receivers will accept `len` bytes sent at symbol size `t`; the reason if not.
pub fn check_size(len: usize, t: u16) -> Result<(), String> {
    if len as u64 > MAX_TRANSFER {
        return Err(format!("{len} bytes is more than receivers accept ({} MiB per transfer)", MAX_TRANSFER >> 20));
    }
    if (len as u64).div_ceil(t as u64) > MAX_SYMBOLS {
        return Err(format!("{len} bytes in {t}-byte packets is more packets than receivers accept; use larger packets (a bigger QR code size)"));
    }
    Ok(())
}

/// Bytes of one packet (header, RaptorQ packet, CRC32) at symbol size `t`. Audio pads it to an LDPC info block.
pub const fn packet_len(t: u16) -> usize { OFF_PKT + 4 + t as usize + 4 }

pub fn crc32(d: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 { c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg()); }
    }
    !c
}

/// The 64 KiB calibration payload behind "Test signal" (deterministic, incompressible).
pub fn test_vector() -> Vec<u8> {
    let mut x = 0x1234_5678u32;
    (0..64 * 1024).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect()
}

/// Source packets needed to rebuild `len` bytes (one "clean pass" of the carousel).
pub fn packets_needed(len: usize) -> usize { len.div_ceil(T as usize) }

pub struct Carousel {
    enc: Encoder,
    oti: [u8; 12],
    msg_id: u16,
    source: Vec<Vec<Vec<u8>>>,
    sent: Vec<u32>,
    next: usize,
}

impl Carousel {
    pub fn new(data: &[u8]) -> Self { Self::with_symbol_size(data, T) }

    /// `t`: RaptorQ symbol size (a multiple of 8). Everything feeding one receiver must use the same `t`.
    pub fn with_symbol_size(data: &[u8], t: u16) -> Self {
        let enc = Encoder::with_defaults(data, t);
        let oti = enc.get_config().serialize();
        let source: Vec<Vec<Vec<u8>>> = enc.get_block_encoders().iter()
            .map(|b| b.source_packets().iter().map(|p| p.serialize()).collect())
            .collect();
        let blocks = source.len();
        Self { enc, oti, msg_id: crc32(data) as u16, source, sent: vec![0; blocks], next: 0 }
    }

    /// Source packets across all blocks: what a receiver needs with no loss.
    pub fn source_count(&self) -> usize { self.source.iter().map(Vec::len).sum() }

    /// Skip the source packets and start at repair packet `offset` of every block, so a second channel
    /// (QR beside audio) never repeats a packet the first one sends.
    pub fn skip_source(&mut self, offset: u32) {
        for (s, src) in self.sent.iter_mut().zip(&self.source) { *s = src.len() as u32 + offset; }
    }

    /// Source packets of every block first (round-robin), then fresh repair packets forever.
    pub fn next_packet(&mut self) -> Vec<u8> {
        let i = self.next;
        self.next = (i + 1) % self.source.len();
        let k = self.sent[i];
        self.sent[i] += 1;
        let pkt = match self.source[i].get(k as usize) {
            Some(p) => p.clone(),
            None => self.enc.get_block_encoders()[i]
                .repair_packets(k - self.source[i].len() as u32, 1).remove(0).serialize(),
        };
        let mut out = Vec::with_capacity(OFF_PKT + pkt.len() + 4);
        out.push(VER);
        out.extend_from_slice(&self.msg_id.to_le_bytes());
        out.extend_from_slice(&self.oti);
        out.extend_from_slice(&pkt);
        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    /// One packet padded to an LDPC info block (audio; needs the default symbol size).
    pub fn next_info(&mut self) -> [u8; INFO_BYTES] {
        let p = self.next_packet();
        let mut out = [0u8; INFO_BYTES];
        out[..p.len()].copy_from_slice(&p);
        out
    }
}

pub struct Collector {
    id: Option<(u16, [u8; 12])>,
    dec: Option<Decoder>,
    seen: HashSet<u32>,
    pub needed: u32,
    pub result: Option<Vec<u8>>,
}

impl Default for Collector { fn default() -> Self { Self::new() } }

impl Collector {
    pub fn new() -> Self { Self { id: None, dec: None, seen: HashSet::new(), needed: 0, result: None } }

    pub fn seen(&self) -> u32 { self.seen.len() as u32 }
    pub fn progress(&self) -> f32 {
        if self.result.is_some() { 1.0 } else if self.needed == 0 { 0.0 }
        else { (self.seen.len() as f32 / self.needed as f32).min(0.99) }
    }

    /// Returns true if the block passed CRC (i.e. LDPC delivered it intact).
    pub fn feed(&mut self, info: &[u8; INFO_BYTES]) -> bool { self.feed_packet(info) }

    /// A packet from any channel (audio info block, QR frame…); trailing padding is ignored.
    /// Returns true if it passed CRC. A new message (id or coding parameters) restarts collection.
    pub fn feed_packet(&mut self, p: &[u8]) -> bool {
        if p.len() < OFF_PKT || p[0] != VER { return false; }
        let oti_b: [u8; 12] = p[3..15].try_into().unwrap();
        let oti = ObjectTransmissionInformation::deserialize(&oti_b);
        let t = oti.symbol_size();
        let body = OFF_PKT + 4 + t as usize;
        if t < 8 || p.len() < body + 4 { return false; }
        let crc = u32::from_le_bytes(p[body..body + 4].try_into().unwrap());
        if crc32(&p[..body]) != crc { return false; }
        // …and the packet's source block number (its first byte) must name one of them: the decoder indexes by it
        if !plausible(&oti) || p[OFF_PKT] as u64 >= oti.source_blocks() as u64 { return false; }

        let id = (u16::from_le_bytes([p[1], p[2]]), oti_b);
        if self.id != Some(id) {
            self.needed = oti.transfer_length().div_ceil(t as u64) as u32;
            self.dec = Some(Decoder::new(oti));
            self.seen.clear();
            self.result = None;
            self.id = Some(id);
        }
        if self.result.is_some() { return true; }

        let key = u32::from_be_bytes(p[OFF_PKT..OFF_PKT + 4].try_into().unwrap());
        if self.seen.insert(key) {
            let pkt = EncodingPacket::deserialize(&p[OFF_PKT..body]);
            if let Some(msg) = self.dec.as_mut().unwrap().decode(pkt) { self.result = Some(msg); }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_block_layout_unchanged() {
        let data: Vec<u8> = (0..3000u32).map(|i| (i * 7) as u8).collect();
        let info = Carousel::new(&data).next_info();
        assert_eq!(info[0], VER);
        assert_eq!(packet_len(T), BODY + 4);
        assert_eq!(u32::from_le_bytes(info[BODY..BODY + 4].try_into().unwrap()), crc32(&info[..BODY]));
        assert!(info[BODY + 4..].iter().all(|&b| b == 0));
    }

    #[test]
    fn two_channels_share_one_collector() {
        let data: Vec<u8> = (0..20_000u32).map(|i| (i * 31 ^ i >> 3) as u8).collect();
        let mut a = Carousel::new(&data);
        let mut b = Carousel::new(&data);
        b.skip_source(1 << 20);
        let need = a.source_count();
        let mut col = Collector::new();
        let mut keys = HashSet::new();
        // every other packet from each: no duplicates, and ≈K of them rebuild the data
        for i in 0..need + 4 {
            let p = if i % 2 == 0 { a.next_packet() } else { b.next_packet() };
            assert!(keys.insert(p[OFF_PKT..OFF_PKT + 4].to_vec()));
            assert!(col.feed_packet(&p));
            if col.result.is_some() { break; }
        }
        assert_eq!(col.result.as_deref(), Some(&data[..]));
    }

    #[test]
    fn small_symbols_and_restart_on_new_parameters() {
        let data = b"hello over a smaller symbol size, many packets".repeat(20);
        let mut c = Carousel::with_symbol_size(&data, 64);
        assert_eq!(c.next_packet().len(), packet_len(64));
        let mut col = Collector::new();
        // a packet of the same data at another symbol size restarts collection instead of corrupting it
        col.feed_packet(&Carousel::new(&data).next_packet());
        for _ in 0..c.source_count() + 2 { col.feed_packet(&c.next_packet()); }
        assert_eq!(col.result.as_deref(), Some(&data[..]));
        let mut bad = c.next_packet();
        bad[20] ^= 1;
        assert!(!col.feed_packet(&bad));
        assert!(!col.feed_packet(&bad[..10]));
    }

    fn forged(len: u64, t: u16, extra: (u8, u16, u8)) -> Vec<u8> {
        // raw RFC 6330 OTI bytes (what an attacker sends), not OTI::new, which asserts on bad values:
        // transfer length (40 bits) | reserved | symbol size u16 | source blocks u8 | sub-blocks u16 | alignment u8
        let mut oti = [0u8; 12];
        oti[..5].copy_from_slice(&len.to_be_bytes()[3..]);
        oti[6..8].copy_from_slice(&t.to_be_bytes());
        oti[8] = extra.0;
        oti[9..11].copy_from_slice(&extra.1.to_be_bytes());
        oti[11] = extra.2;
        let mut p = vec![VER, 1, 2];
        p.extend_from_slice(&oti);
        p.extend(std::iter::repeat_n(0u8, 4 + t as usize));
        let c = crc32(&p);
        p.extend_from_slice(&c.to_le_bytes());
        p
    }

    #[test]
    fn forged_sizes_are_refused() {
        let mut col = Collector::new();
        assert!(!col.feed_packet(&forged(MAX_TRANSFER + 1, 488, (1, 1, 8))), "over the size cap");
        assert!(!col.feed_packet(&forged(MAX_TRANSFER, 8, (1, 1, 8))), "allowed size, tiny symbols: too many");
        assert!(!col.feed_packet(&forged(0, 488, (1, 1, 8))));
        assert!(col.feed_packet(&forged(100_000, 488, (1, 1, 8))));
        assert!(check_size(MAX_TRANSFER as usize + 1, 488).is_err() && check_size(1 << 20, 8).is_ok() && check_size(64 << 20, 8).is_err());
    }

    /// Random coding parameters with a valid CRC: never a panic, never a runaway allocation (run under a
    /// memory limit in CI too, as every test here is).
    #[test]
    fn random_parameters_dont_panic() {
        let mut x = 0x9e37_79b9u32;
        let mut r = || { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x };
        let mut col = Collector::new();
        for i in 0..20_000 {
            let len = if i % 2 == 0 { (r() as u64) % (MAX_TRANSFER + 2) } else { (r() % 200_000) as u64 };
            let t = if i % 3 == 0 { r() as u16 } else { ((r() % 64) as u16 + 1) * 8 };
            let extra = if i % 4 == 0 { (r() as u8, r() as u16, r() as u8) }
                        else { ((r() % 4) as u8, (r() % 4) as u16, [1u8, 2, 4, 8][r() as usize % 4]) };
            let mut p = forged(len, t, extra);
            // a valid symbol id too, sometimes past the source block count
            p[OFF_PKT] = (r() % 4) as u8;
            let n = p.len() - 4;
            let c = crc32(&p[..n]);
            p[n..].copy_from_slice(&c.to_le_bytes());
            let _ = col.feed_packet(&p);
        }
    }

    /// One plausible transfer fed garbage symbols with valid CRCs and random symbol ids, enough to make the
    /// decoder attempt (and fail, or produce junk) solves: no panic. Junk output is what the SHA-256 manifest
    /// and AES-GCM catch above this layer.
    #[test]
    fn garbage_symbols_dont_panic() {
        let mut x = 0x2545_f491u32;
        let mut r = || { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x };
        for (len, t, z) in [(20_000u64, 64u16, 1u8), (50_000, 488, 2), (3_000, 8, 3)] {
            let mut col = Collector::new();
            for _ in 0..4000 {
                let mut p = forged(len, t, (z, 1, 8));
                p[OFF_PKT] = (r() % z as u32) as u8;
                let esi = r() % 2000;
                p[OFF_PKT + 1..OFF_PKT + 4].copy_from_slice(&esi.to_be_bytes()[1..]);
                for b in &mut p[OFF_PKT + 4..OFF_PKT + 4 + t as usize] { *b = r() as u8; }
                let n = p.len() - 4;
                let c = crc32(&p[..n]);
                p[n..].copy_from_slice(&c.to_le_bytes());
                let _ = col.feed_packet(&p);
            }
        }
    }
}
