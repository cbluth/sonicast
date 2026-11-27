#![allow(unsafe_op_in_unsafe_fn, clippy::missing_safety_doc)]
//! Plain C-ABI exports for the browser (no wasm-bindgen).


use crate::dsp::Resampler;
use crate::link::{test_vector, Carousel, Collector};
use crate::ofdm::{payload_rate, recommend, schedule, Decoded, Demod, Modulator, BINS, PROFILES, SR};
use crate::qr::code::Level;
use crate::qr::frames::{parse_frame, Sender};
use crate::qr::rgb;
use crate::qr::scan::{luma_rgba, scan};
use crate::tar::TarWriter;

const NP: usize = PROFILES.len();
const SNR_GROUPS: usize = 64;

pub struct Tx { car: Carousel, modu: Modulator }
pub struct Rx {
    rs: Option<Resampler>,
    scratch: Vec<f32>,
    demod: Demod,
    col: Collector,
    frames: Vec<Decoded>,
    ok: [u32; NP],
    nframes: [u32; NP],
    bad: [u32; NP],
    snr: [f32; SNR_GROUPS],
}
pub struct Unpacked(Vec<(String, Vec<u8>)>);

unsafe fn bytes<'a>(p: *const u8, n: usize) -> &'a [u8] { if n == 0 { &[] } else { core::slice::from_raw_parts(p, n) } }

// ── memory ──
#[unsafe(no_mangle)] pub extern "C" fn alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    core::mem::forget(v);
    p
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn dealloc(p: *mut u8, n: usize) { drop(Vec::from_raw_parts(p, 0, n.max(1))); }
#[unsafe(no_mangle)] pub unsafe extern "C" fn buf_ptr(b: *const Vec<u8>) -> *const u8 { (*b).as_ptr() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn buf_len(b: *const Vec<u8>) -> usize { (*b).len() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn buf_free(b: *mut Vec<u8>) { drop(Box::from_raw(b)); }

// ── packer ──
#[unsafe(no_mangle)] pub extern "C" fn pack_new() -> *mut TarWriter { Box::into_raw(Box::new(TarWriter::new())) }
#[unsafe(no_mangle)] pub unsafe extern "C" fn pack_add(w: *mut TarWriter, path: *const u8, path_len: usize,
                                               data: *const u8, data_len: usize, mtime: f64) {
    (*w).add(&String::from_utf8_lossy(bytes(path, path_len)), bytes(data, data_len), mtime.max(0.0) as u64);
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn pack_finish(w: *mut TarWriter) -> *mut Vec<u8> {
    Box::into_raw(Box::new(Box::from_raw(w).finish_zstd()))
}
/// Same, without zstd: for payloads that are already compressed (media, archives).
#[unsafe(no_mangle)] pub unsafe extern "C" fn pack_finish_raw(w: *mut TarWriter) -> *mut Vec<u8> {
    Box::into_raw(Box::new(Box::from_raw(w).finish()))
}

// ── transmitter ──

/// `mask`: bit i enables PROFILES[i]; frames rotate through enabled profiles.
/// `sound` ≠ 0: calibration carousel (64 KiB test vector) over the `mask` profiles, or all of them if
/// `mask` is 0. The receiver measures SNR on every carrier those profiles use.
#[unsafe(no_mangle)] pub unsafe extern "C" fn tx_new(msg: *const u8, len: usize, mask: u32, sound: u32) -> *mut Tx {
    let (data, sched) = if sound != 0 { (test_vector(), if mask == 0 { (0..NP).collect() } else { schedule(mask) }) } else { (bytes(msg, len).to_vec(), schedule(mask)) };
    if crate::link::check_size(data.len(), crate::link::T).is_err() { return core::ptr::null_mut(); }   // receivers would drop it
    Box::into_raw(Box::new(Tx { car: Carousel::new(&data), modu: Modulator::new(sched) }))
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn tx_render(tx: *mut Tx, out: *mut f32, n: usize) {
    let Tx { car, modu } = &mut *tx;
    modu.render(core::slice::from_raw_parts_mut(out, n), || car.next_info());
}
/// Payload bytes/s at zero loss for a profile mask.
#[unsafe(no_mangle)] pub extern "C" fn tx_rate(mask: u32) -> f32 { payload_rate(&schedule(mask)) }
#[unsafe(no_mangle)] pub unsafe extern "C" fn tx_free(tx: *mut Tx) { drop(Box::from_raw(tx)); }

// ── receiver ──
#[unsafe(no_mangle)] pub extern "C" fn rx_new(in_rate: f32) -> *mut Rx {
    Box::into_raw(Box::new(Rx {
        rs: ((in_rate - SR).abs() > 1.0).then(|| Resampler::new(in_rate, SR)),
        scratch: Vec::new(), demod: Demod::new(), col: Collector::new(), frames: Vec::new(),
        ok: [0; NP], bad: [0; NP], nframes: [0; NP], snr: [0.0; SNR_GROUPS],
    }))
}

/// Returns 1 once the whole object is recovered.
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_push(rx: *mut Rx, x: *const f32, n: usize) -> u32 {
    let Rx { rs, scratch, demod, col, frames, ok, bad, nframes: nf, .. } = &mut *rx;
    let x = core::slice::from_raw_parts(x, n);
    let input: &[f32] = match rs { Some(r) => { scratch.clear(); r.process(x, scratch); &scratch[..] } None => x };
    demod.push(input, frames);
    for f in frames.drain(..) {
        nf[f.profile] += 1;
        for info in &f.infos {
            match info {
                Some(b) if col.feed(b) => ok[f.profile] += 1,
                _ => bad[f.profile] += 1,
            }
        }
    }
    col.result.is_some() as u32
}

#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_progress(rx: *const Rx) -> f32 { (*rx).col.progress() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_seen(rx: *const Rx) -> u32 { (*rx).col.seen() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_needed(rx: *const Rx) -> u32 { (*rx).col.needed }
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_ok(rx: *const Rx, p: usize) -> u32 { (*rx).ok[p.min(NP - 1)] }
/// Receiver's sender-vs-receiver clock offset estimate, ppm (0 until the first frame).
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_ppm(rx: *const Rx) -> f64 { (*rx).demod.clock_ppm() }
/// Frames whose header decoded, per profile (each frame carries `cws` blocks).
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_frames(rx: *const Rx, p: usize) -> u32 { (*rx).nframes[p.min(NP - 1)] }
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_bad(rx: *const Rx, p: usize) -> u32 { (*rx).bad[p.min(NP - 1)] }

/// 64 SNR groups spanning 0–24 kHz (≈375 Hz each), dB, NaN = unmeasured.
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_snr(rx: *mut Rx) -> *const f32 {
    let rx = &mut *rx;
    for g in 0..SNR_GROUPS {
        let (lo, hi) = (g * BINS / SNR_GROUPS, (g + 1) * BINS / SNR_GROUPS);
        let (h, e) = (lo..hi).fold((0.0f32, 0.0f32), |a, k| (a.0 + rx.demod.h2[k], a.1 + rx.demod.e2[k]));
        rx.snr[g] = if e > 0.0 { 10.0 * (h / e).log10() } else { f32::NAN };
    }
    rx.snr.as_ptr()
}

/// Fastest profile (by payload rate) whose 20th-percentile carrier SNR clears its requirement;
/// −1 = not enough data. Only profiles whose band was at least half measured are considered.
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_recommend(rx: *const Rx) -> i32 {
    recommend(&(*rx).demod).map_or(-1, |p| p as i32)
}
/// A packet from another channel (a camera-read QR frame). 1 = passed CRC; then check `rx_done`.
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_feed_packet(rx: *mut Rx, p: *const u8, n: usize) -> u32 {
    (*rx).col.feed_packet(bytes(p, n)) as u32
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_done(rx: *const Rx) -> u32 { (*rx).col.result.is_some() as u32 }
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_result_ptr(rx: *const Rx) -> *const u8 {
    (*rx).col.result.as_ref().map_or(core::ptr::null(), |v| v.as_ptr())
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_result_len(rx: *const Rx) -> usize { (*rx).col.result.as_ref().map_or(0, |v| v.len()) }
#[unsafe(no_mangle)] pub unsafe extern "C" fn rx_free(rx: *mut Rx) { drop(Box::from_raw(rx)); }

// ── unpack ──
#[unsafe(no_mangle)] pub unsafe extern "C" fn unpack(p: *const u8, n: usize) -> *mut Unpacked {
    Box::into_raw(Box::new(Unpacked(crate::tar::unpack(bytes(p, n)))))
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn unpack_count(u: *const Unpacked) -> usize { (*u).0.len() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn unpack_name_ptr(u: *const Unpacked, i: usize) -> *const u8 { (&(*u).0)[i].0.as_ptr() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn unpack_name_len(u: *const Unpacked, i: usize) -> usize { (&(*u).0)[i].0.len() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn unpack_data_ptr(u: *const Unpacked, i: usize) -> *const u8 { (&(*u).0)[i].1.as_ptr() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn unpack_data_len(u: *const Unpacked, i: usize) -> usize { (&(*u).0)[i].1.len() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn unpack_free(u: *mut Unpacked) { drop(Box::from_raw(u)); }

// ── QR: frames on a canvas, and a camera scanner ──

pub struct QrTx { tx: Sender, planes: usize, modules: Vec<u8>, size: usize }
/// QR frames of `msg`: `planes` 1 (black and white) or 3 (RGB: three packets per frame, one per colour
/// channel). With `symbol_size` > 0 every plane holds a packet that size (to mix with audio), in the
/// smallest version that fits; else the packets fill QR `version`. `skip`: see `Carousel::skip_source`.
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrtx_new(msg: *const u8, len: usize, level: u32, version: u32, symbol_size: u32, skip: u32, planes: u32) -> *mut QrTx {
    let level = Level::ALL[(level as usize).min(3)];
    let data = bytes(msg, len);
    let tx = if symbol_size > 0 { Sender::with_symbol_size(data, symbol_size as u16, level, 1) } else { Sender::new(data, level, version as usize, 1) };
    match tx {
        Ok(mut tx) => {
            if skip > 0 { tx.skip_source(skip); }
            Box::into_raw(Box::new(QrTx { tx, planes: if planes == 3 { 3 } else { 1 }, modules: Vec::new(), size: 0 }))
        }
        Err(_) => core::ptr::null_mut(),
    }
}
/// Encodes the next frame; returns size × size bytes, one per module: bit c set = colour channel c dark
/// (black and white frames use 7 for dark). Size via `qrtx_size`.
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrtx_next(q: *mut QrTx) -> *const u8 {
    let q = &mut *q;
    if q.planes == 3 {
        let p = q.tx.next_rgb();
        q.size = p[0].size;
        q.modules = rgb::mask(&p);
    } else {
        let g = q.tx.next_symbols().remove(0);
        q.size = g.size;
        q.modules = g.m.iter().map(|&d| if d { 7 } else { 0 }).collect();
    }
    q.modules.as_ptr()
}
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrtx_size(q: *const QrTx) -> usize { (*q).size }
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrtx_version(q: *const QrTx) -> usize { (*q).tx.version }
/// Frames a lossless reader needs.
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrtx_needed(q: *const QrTx) -> usize { (*q).tx.needed().div_ceil((*q).planes) }
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrtx_free(q: *mut QrTx) { drop(Box::from_raw(q)); }

/// Camera scanner state: the packets of the last scan, and whether the sender shows RGB frames (then the
/// colour channels are scanned first; a black-and-white read switches back).
pub struct QrScan { out: Vec<Vec<u8>>, rgb: bool, info: u32 }
#[unsafe(no_mangle)] pub extern "C" fn qrs_new() -> *mut QrScan { Box::into_raw(Box::new(QrScan { out: Vec::new(), rgb: false, info: 0 })) }
/// Scans an RGBA image (canvas ImageData). 2 = sonicast frames (out: 1–3 packets), 1 = any other QR code
/// (out: its content), 0 = no code in view, −1 = a code was found but couldn't be read.
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrs_scan(s: *mut QrScan, rgba: *const u8, w: usize, h: usize) -> i32 {
    let s = &mut *s;
    s.out.clear();
    s.info = 0;
    let img = bytes(rgba, w * h * 4);
    let note = |d: &crate::qr::code::Decoded| d.version as u32 | (d.level as u32) << 8;
    // RGB frames: each colour channel is a frame of its own
    let channels = |s: &mut QrScan| -> i32 {
        let mut found = false;
        for (c, r) in rgb::scan_channels(img, w, h).into_iter().enumerate() {
            match r {
                Ok(d) => if let Some(p) = parse_frame(&d.data) { s.out.push(p); s.info |= note(&d) | 1 << 10 | 1 << (11 + c); },
                Err(e) => found |= !e.not_found,
            }
        }
        // a black-and-white code reads the same in every channel: one packet, and stop scanning channels first
        if s.out.len() > 1 && s.out.iter().all(|p| *p == s.out[0]) { s.out.truncate(1); s.info &= 0xff | 3 << 8; s.rgb = false; return 2; }
        if !s.out.is_empty() { s.rgb = true; 2 } else if found { -1 } else { 0 }
    };
    // a code located in colour but unreadable (a torn or blurred frame) won't read in greyscale either
    if s.rgb { let k = channels(s); if k != 0 { return k; } }
    match scan(&luma_rgba(img), w, h) {
        Ok(d) => match parse_frame(&d.data) {
            Some(p) => { s.rgb = false; s.info = note(&d); s.out.push(p); 2 }
            None => { s.out.push(d.data); 1 }
        },
        Err(e) if e.not_found => 0,
        // an RGB frame's finders are black in every channel, so it is found in greyscale but unreadable there
        Err(_) => if s.rgb { -1 } else { channels(s) },
    }
}
/// What the last scan read: QR version (bits 0–7), level 0–3 = L M Q H (bits 8–9), RGB (bit 10), and for RGB
/// which channels gave a packet (bits 11–13: red, green, blue). 0 when nothing was read.
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrs_info(s: *const QrScan) -> u32 { (*s).info }
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrs_count(s: *const QrScan) -> usize { (*s).out.len() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrs_ptr(s: *const QrScan, i: usize) -> *const u8 { (&(*s).out)[i].as_ptr() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrs_len(s: *const QrScan, i: usize) -> usize { (&(*s).out)[i].len() }
#[unsafe(no_mangle)] pub unsafe extern "C" fn qrs_free(s: *mut QrScan) { drop(Box::from_raw(s)); }
