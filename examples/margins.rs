use sonicast::{dsp::Resampler, fec::INFO_BYTES, ofdm::*};
fn run(p: usize, ppm: f64, snr_db: f32) -> (usize, usize) {
    let fs = Layout::new(PROFILES[p]).frame_secs();
    let mut s = 7u32; let mut g = 12345u64;
    let mut modu = Modulator::new(vec![p]);
    let mut pcm = vec![0.0; ((8.0 / fs).ceil() * fs * SR) as usize];
    modu.render(&mut pcm, || [0u8; INFO_BYTES].map(|_| { s = s.wrapping_mul(1664525).wrapping_add(1013904223); (s >> 24) as u8 }));
    let mut y = Vec::new(); Resampler::new(SR, (SR as f64 * (1.0 + ppm * 1e-6)) as f32).process(&pcm, &mut y);
    let rms = (y.iter().map(|v| v * v).sum::<f32>() / y.len() as f32).sqrt();
    let sig = rms / 10f32.powf(snr_db / 20.0);
    let mut u = || { g ^= g << 13; g ^= g >> 7; g ^= g << 17; ((g >> 40) as f32 + 0.5) / 16777216.0 };
    for v in y.iter_mut() { *v += sig * (-2.0 * u().ln()).sqrt() * (6.2831853 * u()).cos(); }
    y.extend(std::iter::repeat_n(0.0, 48000));
    let mut d = Demod::new(); let mut out = Vec::new(); for c in y.chunks(2048) { d.push(c, &mut out); }
    let t: usize = out.iter().map(|f| f.infos.len()).sum();
    (out.iter().flat_map(|f| &f.infos).filter(|i| i.is_some()).count(), t)
}
fn main() {
    for p in 0..PROFILES.len() {
        let snr: Vec<String> = (-4..=6).step_by(2).map(|o| { let (a, t) = run(p, 0.0, PROFILES[p].req_snr + o as f32); format!("{:+}dB {a}/{t}", o) }).collect();
        let ppm: Vec<String> = [-1000.0, -300.0, 300.0, 1000.0].iter().map(|&q| { let (a, t) = run(p, q, 60.0); format!("{q}ppm {a}/{t}") }).collect();
        println!("{:7} req {:>4}: {}\n         clock: {}", PROFILES[p].name, PROFILES[p].req_snr, snr.join("  "), ppm.join("  "));
    }
}
