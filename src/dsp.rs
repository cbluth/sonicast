//! DSP primitives: radix-2 FFT, Butterworth band-pass, PN, CRC-8, fractional resampler.

use core::f32::consts::PI;

pub struct Fft { n: usize, rev: Vec<usize>, cos: Vec<f32>, sin: Vec<f32> }

impl Fft {
    pub fn new(n: usize) -> Self {
        assert!(n.is_power_of_two());
        let bits = n.trailing_zeros();
        let rev = (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        let (cos, sin) = (0..n / 2).map(|m| {
            let a = 2.0 * core::f64::consts::PI * m as f64 / n as f64;
            (a.cos() as f32, a.sin() as f32)
        }).unzip();
        Self { n, rev, cos, sin }
    }

    /// In place. Forward uses e^{-jθ}; inverse uses e^{+jθ} and is NOT scaled by 1/n.
    pub fn run(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.n;
        for i in 0..n {
            let j = self.rev[i];
            if i < j { re.swap(i, j); im.swap(i, j); }
        }
        let mut len = 2;
        while len <= n {
            let (half, step) = (len / 2, n / len);
            for start in (0..n).step_by(len) {
                for k in 0..half {
                    let c = self.cos[k * step];
                    let s = if inverse { self.sin[k * step] } else { -self.sin[k * step] };
                    let (a, b) = (start + k, start + k + half);
                    let tr = re[b] * c - im[b] * s;
                    let ti = re[b] * s + im[b] * c;
                    re[b] = re[a] - tr; im[b] = im[a] - ti;
                    re[a] += tr; im[a] += ti;
                }
            }
            len <<= 1;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad { b0: f32, b1: f32, b2: f32, a1: f32, a2: f32, z1: f32, z2: f32 }

impl Biquad {
    fn new(b: [f32; 3], a: [f32; 3]) -> Self {
        Self { b0: b[0] / a[0], b1: b[1] / a[0], b2: b[2] / a[0], a1: a[1] / a[0], a2: a[2] / a[0], z1: 0.0, z2: 0.0 }
    }
    fn lowpass(fs: f32, f0: f32, q: f32) -> Self {
        let (s, c) = (2.0 * PI * f0 / fs).sin_cos();
        let al = s / (2.0 * q);
        Self::new([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + al, -2.0 * c, 1.0 - al])
    }
    fn highpass(fs: f32, f0: f32, q: f32) -> Self {
        let (s, c) = (2.0 * PI * f0 / fs).sin_cos();
        let al = s / (2.0 * q);
        Self::new([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + al, -2.0 * c, 1.0 - al])
    }
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// 4th-order Butterworth high-pass ∘ low-pass.
#[derive(Clone, Copy)]
pub struct BandPass([Biquad; 4]);
const Q1: f32 = 0.541_196_1;
const Q2: f32 = 1.306_563;

impl BandPass {
    pub fn new(fs: f32, lo: f32, hi: f32) -> Self {
        Self([Biquad::highpass(fs, lo, Q1), Biquad::highpass(fs, lo, Q2), Biquad::lowpass(fs, hi, Q1), Biquad::lowpass(fs, hi, Q2)])
    }
    #[inline] pub fn run(&mut self, x: f32) -> f32 { self.0.iter_mut().fold(x, |v, b| b.run(v)) }
}

/// Deterministic ±1 from (seed, index), shared by TX and RX.
pub fn pn(seed: u32, i: usize) -> f32 {
    let mut x = seed.wrapping_mul(0x85eb_ca6b) ^ (i as u32).wrapping_mul(0x9E37_79B9);
    x ^= x >> 16; x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15; x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    if x & 1 == 0 { 1.0 } else { -1.0 }
}

pub fn crc8(d: &[u8]) -> u8 {
    d.iter().fold(0u8, |mut c, &b| {
        c ^= b;
        for _ in 0..8 { c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 }; }
        c
    })
}

/// Arbitrary-ratio windowed-sinc resampler (32 taps): mic contexts that aren't 48 kHz, and
/// the receiver's clock-offset correction (ratio adjustable on the fly).
pub struct Resampler { step: f64, t: f64, hist: Vec<f32>, fc: f32 }
const HALF: usize = 16;

impl Resampler {
    pub fn new(in_rate: f32, out_rate: f32) -> Self {
        Self { step: in_rate as f64 / out_rate as f64, t: HALF as f64, hist: vec![0.0; HALF],
               fc: (out_rate / in_rate).min(1.0) * 0.95 }
    }
    /// Input samples consumed per output sample.
    pub fn step(&self) -> f64 { self.step }
    pub fn set_step(&mut self, step: f64) { self.step = step; }
    pub fn process(&mut self, x: &[f32], out: &mut Vec<f32>) {
        self.hist.extend_from_slice(x);
        while self.t + (HALF as f64) < self.hist.len() as f64 {
            let i = self.t.floor() as usize;
            let frac = (self.t - i as f64) as f32;
            let mut acc = 0.0;
            for k in 0..2 * HALF {
                let off = k as isize - HALF as isize + 1;
                acc += self.hist[(i as isize + off) as usize] * kernel(off as f32 - frac, self.fc);
            }
            out.push(acc);
            self.t += self.step;
        }
        let drop = (self.t.floor() as usize).saturating_sub(HALF);
        self.hist.drain(..drop);
        self.t -= drop as f64;
    }
}

fn kernel(d: f32, fc: f32) -> f32 {
    let x = PI * d * fc;
    let s = if d.abs() < 1e-6 { 1.0 } else { x.sin() / x };
    fc * s * (0.5 + 0.5 * (PI * d / HALF as f32).cos())
}
