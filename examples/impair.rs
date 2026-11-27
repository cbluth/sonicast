//! Which impairment reproduces a field result? Prints % blocks ok per profile.
use sonicast::{dsp::Resampler, fec::INFO_BYTES, ofdm::*};
fn run(p: usize, chan: &dyn Fn(Vec<f32>) -> Vec<f32>) -> f32 {
    let fs = Layout::new(PROFILES[p]).frame_secs();
    let mut s = 7u32;
    let mut modu = Modulator::new(vec![p]);
    let mut pcm = vec![0.0; ((8.0 / fs).ceil() * fs * SR) as usize];
    modu.render(&mut pcm, || [0u8; INFO_BYTES].map(|_| { s = s.wrapping_mul(1664525).wrapping_add(1013904223); (s >> 24) as u8 }));
    let mut y = chan(pcm);
    y.extend(std::iter::repeat_n(0.0, 48000));
    let mut d = Demod::new(); let mut out = Vec::new(); for c in y.chunks(2048) { d.push(c, &mut out); }
    let t: usize = out.iter().map(|f| f.infos.len()).sum();
    100.0 * out.iter().flat_map(|f| &f.infos).filter(|i| i.is_some()).count() as f32 / t.max(1) as f32
}
fn noise(mut y: Vec<f32>, db: f32) -> Vec<f32> {
    let rms = (y.iter().map(|v| v * v).sum::<f32>() / y.len() as f32).sqrt();
    let sig = rms / 10f32.powf(db / 20.0); let mut g = 99u64;
    let mut u = || { g ^= g << 13; g ^= g >> 7; g ^= g << 17; ((g >> 40) as f32 + 0.5) / 16777216.0 };
    for v in y.iter_mut() { *v += sig * (-2.0 * u().ln()).sqrt() * (6.2831853 * u()).cos(); } y
}
fn echo(y: Vec<f32>, taps: &[(usize, f32)]) -> Vec<f32> {
    let mut o = noise(y.clone(), 30.0);
    for &(d, g) in taps { for i in d..y.len() { o[i] += g * y[i - d]; } }
    o
}
fn main() {
    let order = ["robust", "air", "room16", "air16", "fast", "cable", "narrow16", "narrow64"];
    let cases: Vec<(&str, Box<dyn Fn(Vec<f32>) -> Vec<f32>>)> = vec![
        ("clean", Box::new(|y| y)),
        ("white noise 12 dB", Box::new(|y| noise(y, 12.0))),
        ("clip at 1.5x rms", Box::new(|y| { let r = 0.15 * 1.5; y.iter().map(|v| v.clamp(-r, r)).collect() })),
        ("clip at 2.5x rms", Box::new(|y| { let r = 0.15 * 2.5; y.iter().map(|v| v.clamp(-r, r)).collect() })),
        ("gain wobble ±1.5dB 2Hz", Box::new(|y| y.iter().enumerate().map(|(i, v)| v * 10f32.powf(1.5 / 20.0 * (i as f32 * 2.0 * 6.2831853 / 48000.0).sin())).collect())),
        ("gain wobble ±3dB 0.5Hz", Box::new(|y| y.iter().enumerate().map(|(i, v)| v * 10f32.powf(3.0 / 20.0 * (i as f32 * 0.5 * 6.2831853 / 48000.0).sin())).collect())),
        ("echo 15ms -6dB", Box::new(|y| echo(y, &[(720, 0.5)]))),
        ("reverb 5/12/20ms", Box::new(|y| echo(y, &[(240, 0.6), (576, 0.45), (960, 0.35)]))),
        ("clock 500 ppm", Box::new(|y| { let mut o = Vec::new(); Resampler::new(SR, SR * 1.0005).process(&y, &mut o); o })),
    ];
    print!("{:24}", ""); for n in order { print!("{:>9}", n); } println!();
    for (name, f) in &cases {
        print!("{name:24}");
        for n in order { let p = PROFILES.iter().position(|q| q.name == n).unwrap(); print!("{:>9.0}", run(p, f.as_ref())); }
        println!();
    }
}
