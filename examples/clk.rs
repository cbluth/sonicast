use sonicast::{dsp::Resampler, fec::INFO_BYTES, ofdm::*};
fn main() {
    let ppm: f64 = std::env::args().nth(1).map_or(300.0, |a| a.parse().unwrap());
    let p: usize = std::env::args().nth(2).map_or(0, |a| a.parse().unwrap());
    let mut s = 7u32;
    let mut modu = Modulator::new(vec![p]);
    let mut pcm = vec![0.0; (10.0 * SR) as usize];
    modu.render(&mut pcm, || [0u8; INFO_BYTES].map(|_| { s = s.wrapping_mul(1664525).wrapping_add(1013904223); (s >> 24) as u8 }));
    let mut y = Vec::new(); Resampler::new(SR, (SR as f64 * (1.0 + ppm * 1e-6)) as f32).process(&pcm, &mut y);
    let mut d = Demod::new(); let mut out = Vec::new();
    for c in y.chunks(4800) {
        d.push(c, &mut out);
        for f in out.drain(..) {
            println!("{} ok {}/{} drift {:?} est {:.1}", PROFILES[f.profile].name, f.infos.iter().filter(|i| i.is_some()).count(), f.infos.len(), f.drift_ppm.map(|v| v.round()), d.clock_ppm());
        }
    }
}
