//! Full-band coherent OFDM, built for throughput.
//!
//! Frame: [preamble][header][training][data × layout.syms]
//!   preamble – base band (0.7–8 kHz), even bins only → Schmidl–Cox sync; also the header's channel ref
//!   header   – base band, even bins, BPSK, 24 bits (profile id, flags, CRC-8) repeated ≈6× → self-describing
//!   training – every bin of the profile band, known QPSK → per-carrier channel estimate H_k
//!   data     – Gray QAM on data bins; comb pilots every 8th bin track common phase + timing drift
//! The receiver doesn't need to know the profile in advance; the sender can rotate profiles
//! (fast + robust) so strong and weak receivers both make progress through the same fountain.

use crate::dsp::{crc8, pn, BandPass, Fft, Resampler};
use crate::fec::{self, Interleaver, Qam, INFO_BYTES};
use core::f32::consts::{FRAC_1_SQRT_2, PI, SQRT_2};
use labrador_ldpc::LDPCCode;

pub const SR: f32 = 48_000.0;
pub const N: usize = 2048;                 // 23.4375 Hz bins
pub const CP: usize = 512;                 // 10.7 ms of echo tolerance
pub const SYMLEN: usize = N + CP;          // 53.3 ms
pub const BINS: usize = N / 2;
const PILOT_EVERY: usize = 8;
const B_LO: usize = 30;                    // base band 703 Hz …
const B_HI: usize = 341;                   // … 7992 Hz
const HDR_BITS: usize = 24;
const TARGET_RMS: f32 = 0.15;              // ≈ −16.5 dBFS; OFDM peaks ≈ 4× RMS stay under 1.0
const SYNC_TH: f64 = 0.7;
const STAT_ALPHA: f32 = 0.02;

#[derive(Clone, Copy)]
pub struct Profile {
    pub id: u8,
    pub name: &'static str,
    pub lo: usize, pub hi: usize,          // bin range
    pub bpc: usize,                        // bits per carrier: 2 QPSK, 4 16-QAM, 6 64-QAM
    pub rate: u8,                          // LDPC: 0 r1/2, 1 r2/3, 2 r4/5
    pub cws: usize,                        // LDPC codewords per frame
    pub req_snr: f32,                      // rough dB needed on most carriers
    pub cp: usize,                         // cyclic prefix of training + data symbols (echo tolerance)
}

pub const PROFILES: [Profile; 8] = [
    Profile { id: 0, name: "robust", lo: 30, hi: 341, bpc: 2, rate: 0, cws: 1,  req_snr: 4.0, cp: CP },   // 0.7–8 kHz
    Profile { id: 1, name: "air",    lo: 30, hi: 640, bpc: 2, rate: 1, cws: 4,  req_snr: 7.0, cp: CP },   // 0.7–15 kHz
    Profile { id: 2, name: "air16",  lo: 30, hi: 640, bpc: 4, rate: 1, cws: 8,  req_snr: 14.0, cp: CP },
    Profile { id: 3, name: "fast",   lo: 17, hi: 810, bpc: 4, rate: 2, cws: 8,  req_snr: 17.0, cp: CP },  // 0.4–19 kHz
    Profile { id: 4, name: "cable",  lo: 9,  hi: 917, bpc: 6, rate: 2, cws: 16, req_snr: 24.0, cp: CP },  // 0.2–21.5 kHz
    // Narrow band for voice-grade inputs (USB-C/headset mic paths sampled at 16 kHz or low-passed ≈ 8 kHz)
    Profile { id: 5, name: "narrow16", lo: 13, hi: 310, bpc: 4, rate: 1, cws: 4, req_snr: 14.0, cp: CP },  // 0.3–7.3 kHz
    Profile { id: 6, name: "narrow64", lo: 13, hi: 310, bpc: 6, rate: 2, cws: 8, req_snr: 24.0, cp: CP },
    // `air16` with a 21 ms guard interval: 16-QAM that survives room reverb (QPSK profiles already do)
    Profile { id: 7, name: "room16", lo: 30, hi: 640, bpc: 4, rate: 1, cws: 8,  req_snr: 14.0, cp: 2 * CP },
];

pub struct Layout {
    pub p: Profile,
    pub data: Vec<usize>,
    pub pilots: Vec<usize>,
    pub code: LDPCCode,
    pub n: usize,
    pub syms: usize,
    pub il: Interleaver,
    pub qam: Qam,
    pub amp: f32,
}

impl Layout {
    pub fn new(p: Profile) -> Self {
        let (pilots, data): (Vec<usize>, Vec<usize>) = (p.lo..=p.hi).partition(|k| (k - p.lo) % PILOT_EVERY == 0);
        let code = fec::code(p.rate);
        let n = code.n();
        let per_sym = data.len() * p.bpc;
        let syms = (p.cws * n).div_ceil(per_sym);
        Self { il: Interleaver::new(syms * per_sym), qam: Qam::new(p.bpc), amp: TARGET_RMS * (2.0 / (p.hi - p.lo + 1) as f32).sqrt(),
               p, data, pilots, code, n, syms }
    }
    /// Offset of symbol `i`'s FFT window from the preamble's (0 preamble, 1 header, 2 training, 3.. data).
    /// Preamble and header always use the base CP; training and data use the profile's.
    pub fn win(&self, i: usize) -> usize {
        if i < 2 { i * SYMLEN } else { 2 * SYMLEN + (self.p.cp - CP) + (i - 2) * (N + self.p.cp) }
    }
    pub fn frame_len(&self) -> usize { 2 * SYMLEN + (1 + self.syms) * (N + self.p.cp) }
    pub fn frame_secs(&self) -> f32 { self.frame_len() as f32 / SR }
}

pub fn layouts() -> Vec<Layout> { PROFILES.iter().map(|&p| Layout::new(p)).collect() }

type Iq = (f32, f32);
#[inline] fn mul_conj(a: Iq, b: Iq) -> Iq { (a.0 * b.0 + a.1 * b.1, a.1 * b.0 - a.0 * b.1) }
#[inline] fn cmul(a: Iq, b: Iq) -> Iq { (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0) }
#[inline] fn rot(z: Iq, th: f32) -> Iq { let (s, c) = th.sin_cos(); (z.0 * c - z.1 * s, z.0 * s + z.1 * c) }
#[inline] fn wrap(x: f32) -> f32 { x - 2.0 * PI * (x / (2.0 * PI)).round() }
fn evens() -> impl Iterator<Item = usize> { (B_LO..=B_HI).filter(|k| k % 2 == 0) }
fn base_amp() -> f32 { TARGET_RMS * (2.0 / (B_HI - B_LO + 1) as f32).sqrt() }
fn training(k: usize) -> Iq { (pn(6, k) * FRAC_1_SQRT_2, pn(7, k) * FRAC_1_SQRT_2) }
fn pilot(j: usize, k: usize) -> f32 { pn(8 + j as u32, k) }
fn hdr_bits(id: u8) -> [u8; HDR_BITS] {
    let b = [id, 0, crc8(&[id, 0])];
    core::array::from_fn(|i| (b[i / 8] >> (7 - i % 8)) & 1)
}
fn bits_val(s: &[u8]) -> u32 { s.iter().fold(0, |a, &b| (a << 1) | b as u32) }

// ───────────────────────────── TX ─────────────────────────────

pub struct Modulator { fft: Fft, layouts: Vec<Layout>, schedule: Vec<usize>, next: usize, buf: Vec<f32>, pos: usize }

impl Modulator {
    pub fn new(schedule: Vec<usize>) -> Self {
        Self { fft: Fft::new(N), layouts: layouts(), schedule, next: 0, buf: Vec::new(), pos: 0 }
    }

    pub fn render(&mut self, out: &mut [f32], mut next_info: impl FnMut() -> [u8; INFO_BYTES]) {
        for o in out.iter_mut() {
            if self.pos >= self.buf.len() { self.build(&mut next_info); }
            *o = self.buf[self.pos];
            self.pos += 1;
        }
    }

    /// Samples left in the frame being played (0 at a frame boundary).
    pub fn remaining_in_frame(&self) -> usize { self.buf.len() - self.pos }

    fn build(&mut self, next_info: &mut impl FnMut() -> [u8; INFO_BYTES]) {
        let li = self.schedule[self.next];
        self.next = (self.next + 1) % self.schedule.len();
        let Self { fft, layouts, buf, pos, .. } = self;
        let lay = &layouts[li];
        buf.clear();
        *pos = 0;
        let (mut re, mut im) = (vec![0.0f32; N], vec![0.0f32; N]);
        let mut emit = |re: &mut Vec<f32>, im: &mut Vec<f32>, cp: usize| {
            fft.run(re, im, true);                         // x[n] = Re Σ X_k e^{+j2πkn/N}
            buf.extend_from_slice(&re[N - cp..]);
            buf.extend_from_slice(&re[..]);
            re.fill(0.0);
            im.fill(0.0);
        };
        let ab = base_amp() * SQRT_2;

        for k in evens() { re[k] = ab * pn(1, k); }                                  // preamble
        emit(&mut re, &mut im, CP);

        let hb = hdr_bits(lay.p.id);                                                 // header
        for (i, k) in evens().enumerate() { re[k] = ab * pn(5, k) * (1.0 - 2.0 * hb[i % HDR_BITS] as f32); }
        emit(&mut re, &mut im, CP);

        for k in lay.p.lo..=lay.p.hi { let t = training(k); re[k] = lay.amp * t.0; im[k] = lay.amp * t.1; }   // training
        emit(&mut re, &mut im, lay.p.cp);

        let (bpc, dc, cws, n) = (lay.p.bpc, lay.data.len(), lay.p.cws, lay.n);       // data
        let total = lay.syms * dc * bpc;
        let mut slots = vec![0u8; total];
        for c in 0..cws {
            let cw = fec::encode(lay.code, &next_info());
            for b in 0..n { slots[lay.il.pos(b * cws + c)] = (cw[b / 8] >> (7 - b % 8)) & 1; }
        }
        for g in cws * n..total { slots[lay.il.pos(g)] = (pn(9, g) < 0.0) as u8; }  // padding
        let m = bpc / 2;
        for j in 0..lay.syms {
            for &k in &lay.pilots { re[k] = lay.amp * pilot(j, k); }
            for (d, &k) in lay.data.iter().enumerate() {
                let base = (j * dc + d) * bpc;
                let (i, q) = lay.qam.map(bits_val(&slots[base..base + m]), bits_val(&slots[base + m..base + bpc]));
                re[k] = lay.amp * i;
                im[k] = lay.amp * q;
            }
            emit(&mut re, &mut im, lay.p.cp);
        }
        for v in buf.iter_mut() { *v = v.clamp(-1.0, 1.0); }
    }
}

// ───────────────────────────── RX ─────────────────────────────

pub struct Decoded {
    pub profile: usize,
    pub infos: Vec<Option<[u8; INFO_BYTES]>>,
    /// Residual clock offset measured over this frame (sender vs receiver, ppm); None if unreliable.
    pub drift_ppm: Option<f64>,
}

pub struct Demod {
    fft: Fft,
    layouts: Vec<Layout>,
    decs: Vec<fec::Decoder>,
    sync_filt: BandPass,
    raw: Vec<f32>,
    filt: Vec<f32>,
    d: usize,
    p: f64, r: f64,
    fresh: bool,
    steps: u32,
    plat: Option<(usize, usize)>,
    pending: Option<(usize, Option<usize>)>,
    clk: Resampler,                // clock-offset correction in front of everything
    clk_buf: Vec<f32>,
    clk_locked: bool,
    base: usize,                   // samples drained from `raw` so far (absolute time = base + index)
    last_frame: Option<(usize, usize)>,   // (absolute start, length) of the previous frame
    pub h2: Vec<f32>,              // EMA |H_k|²
    pub e2: Vec<f32>,              // EMA decision error² per bin (calibration)
}

fn spectrum(fft: &Fft, raw: &[f32], s: usize) -> (Vec<f32>, Vec<f32>) {
    let mut re = raw[s..s + N].to_vec();
    let mut im = vec![0.0; N];
    fft.run(&mut re, &mut im, false);
    (re, im)
}

impl Demod {
    pub fn new() -> Self {
        Self { fft: Fft::new(N), layouts: layouts(), decs: (0..3).map(|r| fec::Decoder::new(fec::code(r))).collect(),
               sync_filt: BandPass::new(SR, 600.0, 8_200.0), raw: Vec::new(), filt: Vec::new(),
               d: 0, p: 0.0, r: 0.0, fresh: true, steps: 0, plat: None, pending: None,
               clk: Resampler::new(SR, SR), clk_buf: Vec::new(), clk_locked: false, base: 0, last_frame: None,
               h2: vec![0.0; BINS], e2: vec![0.0; BINS] }
    }

    pub fn push(&mut self, x: &[f32], out: &mut Vec<Decoded>) {
        const L: usize = N / 2;
        self.clk_buf.clear();
        self.clk.process(x, &mut self.clk_buf);
        for &v in &self.clk_buf { self.raw.push(v); let y = self.sync_filt.run(v); self.filt.push(y); }

        loop {
            if let Some((s, prof)) = self.pending {
                match prof {
                    None => {
                        if self.raw.len() < s + 2 * SYMLEN + N { break; }
                        let s = self.fine_timing(s);
                        self.pending = self.header(s).map(|li| (s, Some(li)));
                        if self.pending.is_none() { self.fresh = true; }
                    }
                    Some(li) => {
                        let end = s + self.layouts[li].win(2 + self.layouts[li].syms) + N;
                        if self.raw.len() < end { break; }
                        // Pass 1 without the coarse pilot-slope step (it adds noise at low SNR); pass 2
                        // with it, only if something failed (large clock drift). Keep the better of each.
                        let mut f = self.frame(s, li, false);
                        if f.infos.iter().any(Option::is_none) {
                            let g = self.frame(s, li, true);
                            if g.infos.iter().filter(|i| i.is_some()).count() > f.infos.iter().filter(|i| i.is_some()).count() {
                                f.drift_ppm = g.drift_ppm;
                            }
                            for (a, b) in f.infos.iter_mut().zip(g.infos) { if a.is_none() { *a = b; } }
                        }
                        // Coarse drift from frame spacing (immune to the carrier smearing that big offsets
                        // cause); the pilot estimate is finer, so it wins once the residual is small.
                        let (abs, len) = (self.base + s, self.layouts[li].frame_len());
                        let coarse = self.last_frame.and_then(|(a0, l0)| {
                            let gap = abs as f64 - a0 as f64 - l0 as f64;
                            (gap.abs() < 0.005 * l0 as f64).then(|| gap / l0 as f64 * 1e6)
                        });
                        self.last_frame = Some((abs, len));
                        match (coarse, f.drift_ppm) {
                            (Some(c), fine) if c.abs() > 150.0 || fine.is_none() => {
                                self.track_clock(c);
                                self.last_frame = None;     // next gap straddles the step change
                            }
                            (_, Some(fine)) => self.track_clock(fine),
                            _ => {}
                        }
                        out.push(f);
                        self.pending = None;
                        self.d = self.d.max(end);
                        self.fresh = true;
                    }
                }
                continue;
            }
            if self.d + N >= self.filt.len() { break; }

            let d = self.d;
            if self.fresh || self.steps >= 8192 {
                let b = &self.filt;
                self.p = (0..L).map(|m| (b[d + m] * b[d + m + L]) as f64).sum();
                self.r = (0..L).map(|m| (b[d + m + L] * b[d + m + L]) as f64).sum();
                self.fresh = false;
                self.steps = 0;
            }
            let metric = if self.r > 1e-9 { self.p / self.r } else { 0.0 };
            if metric > SYNC_TH {
                self.plat = Some(match self.plat { None => (d, d), Some((a, _)) => (a, d) });
            } else if let Some((a, b)) = self.plat.take() {
                if b - a >= CP / 4 { self.pending = Some(((a + b) / 2 + CP / 4, None)); continue; }
            }
            let b = &self.filt;
            self.p += (b[d + L] * b[d + N] - b[d] * b[d + L]) as f64;
            self.r += (b[d + N] * b[d + N] - b[d + L] * b[d + L]) as f64;
            self.d += 1;
            self.steps += 1;
        }

        if self.pending.is_none() && self.plat.is_none() && self.d > 1 << 17 {
            self.raw.drain(..self.d);
            self.filt.drain(..self.d);
            self.base += self.d;
            self.d = 0;
        }
    }

    /// Steer the correction resampler by the drift measured on the already-corrected stream.
    fn track_clock(&mut self, residual_ppm: f64) {
        let gain = if self.clk_locked { 0.5 } else { 0.9 };
        self.clk_locked = true;
        let step = (self.clk.step() * (1.0 + gain * residual_ppm * 1e-6)).clamp(1.0 - 3e-3, 1.0 + 3e-3);
        self.clk.set_step(step);
    }
    /// Current clock-offset estimate in ppm (positive: receiver clock runs fast).
    pub fn clock_ppm(&self) -> f64 { (self.clk.step() - 1.0) * 1e6 }

    /// Coarse sync lands somewhere in a ±CP/2 neighbourhood. The preamble is known, so its
    /// channel estimate → IFFT is the impulse response (period N/2: only even bins are used).
    /// Put the window CP/8 before the earliest strong path; the rest of the CP absorbs echoes.
    fn fine_timing(&self, s: usize) -> usize {
        let (pr, pi) = spectrum(&self.fft, &self.raw, s);
        let (mut re, mut im) = (vec![0.0f32; N], vec![0.0f32; N]);
        for k in evens() { re[k] = pr[k] * pn(1, k); im[k] = pi[k] * pn(1, k); }
        self.fft.run(&mut re, &mut im, true);
        const P: usize = N / 2;
        let mag: Vec<f32> = (0..P).map(|n| re[n] * re[n] + im[n] * im[n]).collect();
        let peak = (0..P).max_by(|&a, &b| mag[a].total_cmp(&mag[b])).unwrap();
        // earliest tap within CP/2 before the peak that carries ≥ 1/8 of its power
        let first = (0..CP / 2).rev().map(|back| (peak + P - back) % P)
            .find(|&n| mag[n] >= mag[peak] / 8.0).unwrap_or(peak);
        let tau = if first >= P / 2 { first as isize - P as isize } else { first as isize };
        (s as isize + tau - (CP / 8) as isize).max(0) as usize
    }

    /// Header: equalize even base bins against the preamble, soft-combine the ≈6 repeats per bit.
    fn header(&self, s: usize) -> Option<usize> {
        let (pr, pi) = spectrum(&self.fft, &self.raw, s);
        let (hr, hi) = spectrum(&self.fft, &self.raw, s + SYMLEN);
        let zs: Vec<(usize, Iq)> = evens().map(|k| {
            let h = (pr[k] * pn(1, k), pi[k] * pn(1, k));               // ∝ H_k (preamble value is ±√2)
            let z = mul_conj((hr[k], hi[k]), h);
            (k, (z.0 * pn(5, k), z.1 * pn(5, k)))
        }).collect();
        // Plain decode first: best at low SNR, and fine unless the clock offset is large.
        let mut soft = [0.0f32; HDR_BITS];
        for (i, &(_, z)) in zs.iter().enumerate() { soft[i % HDR_BITS] += z.0; }
        if let Some(li) = Self::hdr_ok(&soft) { return Some(li); }
        // Clock drift between preamble and header rotates z_k by a slope in k. Squaring removes the
        // BPSK data; neighbours' squared phase difference then gives 2× the slope per 2 bins.
        let sq = |z: Iq| cmul(z, z);
        let c = zs.windows(2).fold((0.0f32, 0.0f32), |acc, w| { let z = mul_conj(sq(w[1].1), sq(w[0].1)); (acc.0 + z.0, acc.1 + z.1) });
        let slope = c.1.atan2(c.0) / 4.0;                                // rad per bin
        let kc = (B_LO + B_HI) as f32 / 2.0;
        let c0 = zs.iter().fold((0.0f32, 0.0f32), |acc, &(k, z)| { let z = sq(rot(z, -slope * (k as f32 - kc))); (acc.0 + z.0, acc.1 + z.1) });
        let phase = c0.1.atan2(c0.0) / 2.0;                              // ±π ambiguity: the CRC rejects the wrong one
        soft = [0.0f32; HDR_BITS];
        for (i, &(k, z)) in zs.iter().enumerate() {
            soft[i % HDR_BITS] += rot(z, -(phase + slope * (k as f32 - kc))).0;
        }
        // squaring can't tell +1 from −1 overall: if the plain decode fails, try the flipped one
        if Self::hdr_ok(&soft).is_none() { for v in soft.iter_mut() { *v = -*v; } }
        Self::hdr_ok(&soft)
    }
    fn hdr_ok(soft: &[f32; HDR_BITS]) -> Option<usize> {
        let mut b = [0u8; 3];
        for (i, &v) in soft.iter().enumerate() { if v < 0.0 { b[i / 8] |= 0x80 >> (i % 8); } }
        (crc8(&b[..2]) == b[2] && (b[0] as usize) < PROFILES.len()).then_some(b[0] as usize)
    }

    fn frame(&mut self, s: usize, li: usize, coarse: bool) -> Decoded {
        let Self { fft, layouts, decs, raw, h2, e2, .. } = self;
        let lay = &layouts[li];
        let p = lay.p;

        // channel estimate from the training symbol, 3-tap smoothed across frequency
        let (tr, ti) = spectrum(fft, raw, s + lay.win(2));
        let mut h = vec![(0.0f32, 0.0f32); BINS];
        for k in p.lo..=p.hi { h[k] = mul_conj((tr[k], ti[k]), training(k)); }
        // Timing offset inside the CP shows up as a linear phase ramp; remove it before
        // smoothing (else neighbours partly cancel) and put it back after.
        let ramp = (p.lo..p.hi).fold((0.0f32, 0.0f32), |acc, k| { let z = mul_conj(h[k + 1], h[k]); (acc.0 + z.0, acc.1 + z.1) });
        let dphi = ramp.1.atan2(ramp.0);
        for k in p.lo..=p.hi { h[k] = rot(h[k], -dphi * (k - p.lo) as f32); }
        let hs: Vec<Iq> = (0..BINS).map(|k| {
            if k < p.lo || k > p.hi { return (0.0, 0.0); }
            // Long-CP profiles exist for long echoes, whose ripple across frequency is too fast to
            // average over neighbours: use the raw per-bin estimate there.
            let w = if p.cp > CP { 0 } else { 1 };
            let (lo, hi) = (k.saturating_sub(w).max(p.lo), (k + w).min(p.hi));
            let n = (hi - lo + 1) as f32;
            let (a, b) = h[lo..=hi].iter().fold((0.0, 0.0), |acc, z| (acc.0 + z.0, acc.1 + z.1));
            rot((a / n, b / n), dphi * (k - p.lo) as f32)
        }).collect();

        let kc = (p.lo + p.hi) as f32 / 2.0;
        let (mut a, mut b) = (0.0f32, 0.0f32);       // residual phase = a + b·(k − kc)
        let (dc, bpc) = (lay.data.len(), p.bpc);
        let m = bpc / 2;
        let mut llr = vec![0.0f32; lay.syms * dc * bpc];
        // Per-bin stats are committed only if the known pilots show a real frame (≥ 3 dB), so a
        // false sync or cut-off frame can't poison calibration; decoding success isn't required.
        let (mut sh2, mut se2) = (vec![0.0f32; BINS], vec![0.0f32; BINS]);
        let (mut psig, mut pnoise) = (0.0f32, 0.0f32);
        let mut bs = Vec::with_capacity(lay.syms);   // pilot phase slope after each symbol → clock drift

        for j in 0..lay.syms {
            let (yr, yi) = spectrum(fft, raw, s + lay.win(3 + j));

            // coarse step: neighbouring pilots' phase difference gives the slope unambiguously even
            // when clock drift moves edge pilots by more than π per symbol; then the common phase
            let zs: Vec<Iq> = lay.pilots.iter().map(|&k| {
                let hk = (hs[k].0 * pilot(j, k), hs[k].1 * pilot(j, k));
                rot(mul_conj((yr[k], yi[k]), hk), -(a + b * (k as f32 - kc)))
            }).collect();
            let c = zs.windows(2).fold((0.0f32, 0.0f32), |acc, w| { let z = mul_conj(w[1], w[0]); (acc.0 + z.0, acc.1 + z.1) });
            let db0 = c.1.atan2(c.0) / PILOT_EVERY as f32;
            let c0 = lay.pilots.iter().zip(&zs).fold((0.0f32, 0.0f32), |acc, (&k, &z)| {
                let z = rot(z, -db0 * (k as f32 - kc)); (acc.0 + z.0, acc.1 + z.1)
            });
            if coarse { a += c0.1.atan2(c0.0); b += db0; }

            // weighted LS fit of pilot phase residuals → common phase + timing-drift slope
            let (mut sw, mut swx, mut swxx, mut swr, mut swxr) = (0.0f32, 0.0, 0.0, 0.0, 0.0);
            for &k in &lay.pilots {
                let hk = (hs[k].0 * pilot(j, k), hs[k].1 * pilot(j, k));
                let z = mul_conj((yr[k], yi[k]), hk);
                let (w, x) = (hk.0 * hk.0 + hk.1 * hk.1, k as f32 - kc);
                let r = wrap(z.1.atan2(z.0) - (a + b * x));
                sw += w; swx += w * x; swxx += w * x * x; swr += w * r; swxr += w * x * r;
            }
            let den = sw * swxx - swx * swx;
            if sw > 0.0 && den.abs() > 1e-20 {
                let db = (sw * swxr - swx * swr) / den;
                a += (swr - db * swx) / sw;
                b += db;
            }

            bs.push(b);

            // common level from the phase-corrected pilots: AGC / limiter gain changes within the frame
            let (mut num, mut den2) = (0.0f32, 0.0f32);
            for &k in &lay.pilots {
                let y = rot((yr[k], yi[k]), -(a + b * (k as f32 - kc)));
                let hk = (hs[k].0 * pilot(j, k), hs[k].1 * pilot(j, k));
                num += mul_conj(y, hk).0;
                den2 += hk.0 * hk.0 + hk.1 * hk.1;
            }
            let g = if den2 > 1e-20 { (num / den2).clamp(0.25, 4.0) } else { 1.0 };

            // noise power from corrected pilots
            let mut n2 = 0.0;
            for &k in &lay.pilots {
                let y = rot((yr[k], yi[k]), -(a + b * (k as f32 - kc)));
                let (er, ei) = (y.0 - g * hs[k].0 * pilot(j, k), y.1 - g * hs[k].1 * pilot(j, k));
                n2 += er * er + ei * ei;
            }
            let n2 = (n2 / lay.pilots.len() as f32).max(1e-12);
            psig += g * g * lay.pilots.iter().map(|&k| hs[k].0 * hs[k].0 + hs[k].1 * hs[k].1).sum::<f32>() / lay.pilots.len() as f32;
            pnoise += n2;

            for (d, &k) in lay.data.iter().enumerate() {
                let hk = (g * hs[k].0, g * hs[k].1);
                let hh = hk.0 * hk.0 + hk.1 * hk.1;
                if hh < 1e-20 { continue; }
                let y = rot((yr[k], yi[k]), -(a + b * (k as f32 - kc)));
                let z = mul_conj(y, hk);
                let sh = (z.0 / hh, z.1 / hh);                           // y / H
                let base = (j * dc + d) * bpc;
                lay.qam.llrs(sh.0, hh / n2, &mut llr[base..base + m]);
                lay.qam.llrs(sh.1, hh / n2, &mut llr[base + m..base + bpc]);

                let hd = cmul(hk, (lay.qam.hard(sh.0), lay.qam.hard(sh.1)));
                let (er, ei) = (y.0 - hd.0, y.1 - hd.1);
                sh2[k] += hh;
                se2[k] += er * er + ei * ei;
            }
        }

        let (n, cws) = (lay.n, p.cws);
        let dec = &mut decs[p.rate as usize];
        let infos: Vec<_> = (0..cws).map(|c| {
            let l: Vec<f32> = (0..n).map(|bi| llr[lay.il.pos(bi * cws + c)]).collect();
            dec.decode(&l)
        }).collect();
        if psig > 2.0 * pnoise {
            // one EMA step per frame, from the frame's mean
            let a = 1.0 - (1.0 - STAT_ALPHA).powi(lay.syms as i32);
            let inv = 1.0 / lay.syms as f32;
            for &k in &lay.data { h2[k] += (sh2[k] * inv - h2[k]) * a; e2[k] += (se2[k] * inv - e2[k]) * a; }
        }
        // Clock drift: timing slips δ samples/symbol ⇒ pilot phase slope falls 2πδ/N per bin per symbol.
        let drift_ppm = (psig > 2.0 * pnoise && bs.len() >= 4).then(|| {
            let m = bs.len() as f64;
            let (sx, sy) = ((m - 1.0) * m / 2.0, bs.iter().map(|&v| v as f64).sum::<f64>());
            let sxx = (0..bs.len()).map(|j| (j * j) as f64).sum::<f64>();
            let sxy = bs.iter().enumerate().map(|(j, &v)| j as f64 * v as f64).sum::<f64>();
            let slope = (m * sxy - sx * sy) / (m * sxx - sx * sx);
            -slope * N as f64 / (2.0 * std::f64::consts::PI) / (N + p.cp) as f64 * 1e6
        });
        Decoded { profile: li, infos, drift_ppm }
    }

    /// Per-bin SNR in dB (NaN where nothing has been measured yet).
    pub fn snr_db(&self, k: usize) -> f32 {
        if self.e2[k] <= 0.0 { f32::NAN } else { 10.0 * (self.h2[k] / self.e2[k]).log10() }
    }
}

// ───────────────────────────── shared helpers (page + CLI) ─────────────────────────────

/// Profile indices for a bit mask (bit i = PROFILES[i]); `robust` if the mask is empty.
pub fn schedule(mask: u32) -> Vec<usize> {
    let s: Vec<usize> = (0..PROFILES.len()).filter(|i| mask & (1 << i) != 0).collect();
    if s.is_empty() { vec![0] } else { s }
}

/// Payload bytes/s at zero loss when the given profiles take turns.
pub fn payload_rate(sched: &[usize]) -> f32 {
    let lays = layouts();
    let bytes: f32 = sched.iter().map(|&i| (lays[i].p.cws * crate::link::T as usize) as f32).sum();
    let secs: f32 = sched.iter().map(|&i| lays[i].frame_secs()).sum();
    bytes / secs
}

/// Fastest profile (by payload rate) whose 20th-percentile carrier SNR clears its requirement.
/// None = not enough measured yet; Some(0) = measured, but only `robust` is advisable.
pub fn recommend(d: &Demod) -> Option<usize> {
    let mut best: Option<(f32, usize)> = None;
    let mut any = false;
    for p in PROFILES.iter() {
        let mut v: Vec<f32> = (p.lo..=p.hi).map(|k| d.snr_db(k)).filter(|s| !s.is_nan()).collect();
        if v.len() * 2 < p.hi - p.lo + 1 { continue; }
        any = true;
        v.sort_by(f32::total_cmp);
        let rate = payload_rate(&[p.id as usize]);
        if v[v.len() / 5] >= p.req_snr && best.is_none_or(|(r, _)| rate > r) { best = Some((rate, p.id as usize)); }
    }
    best.map(|b| b.1).or(any.then_some(0))
}
