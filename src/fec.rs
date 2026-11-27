//! ECC layer: CCSDS LDPC (soft min-sum), Gray square-QAM soft demapper, bit interleaver.

use labrador_ldpc::LDPCCode;

pub const INFO_BYTES: usize = 512;                 // k = 4096 for every TM code used here

/// 0 = r1/2 (n 8192), 1 = r2/3 (n 6144), 2 = r4/5 (n 5120)
pub fn code(rate: u8) -> LDPCCode {
    match rate { 0 => LDPCCode::TM8192, 1 => LDPCCode::TM6144, _ => LDPCCode::TM5120 }
}

pub fn encode(c: LDPCCode, info: &[u8; INFO_BYTES]) -> Vec<u8> {
    let mut cw = vec![0u8; c.n() / 8];
    c.copy_encode(info, &mut cw);
    cw
}

pub struct Decoder { code: LDPCCode, work: Vec<f32>, work_u8: Vec<u8>, out: Vec<u8> }

impl Decoder {
    pub fn new(code: LDPCCode) -> Self {
        Self { code, work: vec![0.0; code.decode_ms_working_len()], work_u8: vec![0; code.decode_ms_working_u8_len()],
               out: vec![0; code.output_len()] }
    }
    /// `llrs`: n values, positive = bit 0 more likely (labrador convention).
    pub fn decode(&mut self, llrs: &[f32]) -> Option<[u8; INFO_BYTES]> {
        let (ok, _iters) = self.code.decode_ms(llrs, &mut self.out, &mut self.work, &mut self.work_u8, 25);
        ok.then(|| self.out[..INFO_BYTES].try_into().unwrap())
    }
}

/// Square QAM, Gray-mapped per dimension, unit average energy.
pub struct Qam { m: usize, levels: Vec<f32> }

impl Qam {
    pub fn new(bits_per_carrier: usize) -> Self {
        let m = bits_per_carrier / 2;
        let l = 1usize << m;
        let scale = (3.0 / (2.0 * ((l * l) as f32 - 1.0))).sqrt();
        Self { m, levels: (0..l).map(|i| ((2 * i) as f32 - (l - 1) as f32) * scale).collect() }
    }
    fn level(&self, gray: u32) -> f32 {
        let (mut i, mut s) = (gray, gray >> 1);
        while s != 0 { i ^= s; s >>= 1; }
        self.levels[i as usize]
    }
    pub fn map(&self, bits_i: u32, bits_q: u32) -> (f32, f32) { (self.level(bits_i), self.level(bits_q)) }

    /// Max-log LLRs for one dimension, MSB first. `gain` = |H|²/σ² of the carrier.
    pub fn llrs(&self, y: f32, gain: f32, out: &mut [f32]) {
        for t in 0..self.m {
            let (mut d0, mut d1) = (f32::INFINITY, f32::INFINITY);
            for (i, &lv) in self.levels.iter().enumerate() {
                let g = i ^ (i >> 1);
                let d = (y - lv) * (y - lv);
                if (g >> (self.m - 1 - t)) & 1 == 0 { d0 = d0.min(d) } else { d1 = d1.min(d) }
            }
            out[t] = (d1 - d0) * gain;
        }
    }
    pub fn hard(&self, y: f32) -> f32 {
        *self.levels.iter().min_by(|a, b| (y - **a).abs().total_cmp(&(y - **b).abs())).unwrap()
    }
}

/// pos(g) = g·p mod s, gcd(p, s) = 1: spreads every codeword across all carriers and symbols.
pub struct Interleaver { s: u64, p: u64 }

impl Interleaver {
    pub fn new(s: usize) -> Self {
        let s = s.max(2) as u64;
        let mut p = ((s as f64 * 0.618_034) as u64) | 1;
        while gcd(p, s) != 1 { p += 2; }
        Self { s, p }
    }
    #[inline] pub fn pos(&self, g: usize) -> usize { ((g as u64 * self.p) % self.s) as usize }
}

fn gcd(mut a: u64, mut b: u64) -> u64 { while b != 0 { (a, b) = (b, a % b); } a }
