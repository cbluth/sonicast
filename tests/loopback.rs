//! End-to-end checks without a speaker: each layer alone, then TX PCM straight into RX.

use sonicast::fec::{self, Qam, INFO_BYTES};
use sonicast::link::{Carousel, Collector};
use sonicast::ofdm::{Decoded, Demod, Modulator, PROFILES, SR};
use sonicast::tar::{unpack, TarWriter};

/// Deterministic xorshift + Box–Muller, so failures reproduce.
struct Rng(u64);
impl Rng {
    fn u(&mut self) -> f32 {
        self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn gauss(&mut self) -> f32 { (-2.0 * self.u().ln()).sqrt() * (2.0 * std::f32::consts::PI * self.u()).cos() }
    fn bytes(&mut self, n: usize) -> Vec<u8> { (0..n).map(|_| (self.u() * 256.0) as u8).collect() }
}

#[test]
fn ldpc_roundtrip_with_noise() {
    let mut rng = Rng(1);
    for rate in 0..3u8 {
        let code = fec::code(rate);
        let mut dec = fec::Decoder::new(code);
        let info: [u8; INFO_BYTES] = rng.bytes(INFO_BYTES).try_into().unwrap();
        let cw = fec::encode(code, &info);
        assert_eq!(&cw[..INFO_BYTES], &info[..], "systematic code: info first");
        // BPSK over AWGN at a comfortable Eb/N0; LLR = 2y/σ².
        let sigma = [0.75, 0.6, 0.5][rate as usize];     // ≈1 dB above each code's waterfall
        let llrs: Vec<f32> = (0..code.n()).map(|i| {
            let x = if (cw[i / 8] >> (7 - i % 8)) & 1 == 0 { 1.0 } else { -1.0 };
            2.0 * (x + sigma * rng.gauss()) / (sigma * sigma)
        }).collect();
        let raw_errs = llrs.iter().enumerate().filter(|(i, l)| ((**l < 0.0) as u8) != (cw[i / 8] >> (7 - i % 8)) & 1).count();
        assert!(raw_errs > 0, "test should actually exercise correction");
        assert_eq!(dec.decode(&llrs), Some(info), "rate {rate}: {raw_errs} raw bit errors not corrected");
    }
}

#[test]
fn qam_llrs_agree_with_mapping() {
    for bpc in [2, 4, 6] {
        let q = Qam::new(bpc);
        let m = bpc / 2;
        let mut out = vec![0.0; m];
        for v in 0..1u32 << m {
            let (i, _) = q.map(v, 0);
            q.llrs(i, 1.0, &mut out);
            let got = out.iter().fold(0u32, |a, &l| (a << 1) | (l < 0.0) as u32);
            assert_eq!(got, v, "bpc {bpc}");
        }
        // unit average energy
        let e: f32 = (0..1u32 << m).map(|v| { let (i, q2) = q.map(v, v); i * i + q2 * q2 }).sum::<f32>() / (1u32 << m) as f32;
        assert!((e - 1.0).abs() < 1e-3, "bpc {bpc}: energy {e}");
    }
}

#[test]
fn tar_zstd_roundtrip() {
    let mut rng = Rng(2);
    let a = rng.bytes(3000);
    let long = format!("{}/file.bin", "deep/".repeat(40));
    let mut t = TarWriter::new();
    t.add("hello.txt", b"hi there", 0);
    t.add(&long, &a, 0);
    let files = unpack(&t.finish_zstd());
    assert_eq!(files.len(), 2);
    assert_eq!(files[0], ("hello.txt".into(), b"hi there".to_vec()));
    assert_eq!(files[1], (long, a));
}

#[test]
fn tar_uncompressed_roundtrip() {
    let mut t = TarWriter::new();
    t.add("photo.jpg", &[0xFF, 0xD8, 1, 2, 3], 0);
    let files = unpack(&t.finish());
    assert_eq!(files, vec![("photo.jpg".into(), vec![0xFF, 0xD8, 1, 2, 3])]);
}

#[test]
fn fountain_survives_heavy_loss() {
    let mut rng = Rng(3);
    let data = rng.bytes(40_000);
    let mut car = Carousel::new(&data);
    let mut col = Collector::new();
    let mut fed = 0;
    for _ in 0..10_000 {
        let info = car.next_info();
        if rng.u() < 0.5 { continue; }                       // drop half, including source packets
        let mut corrupt = info;
        if rng.u() < 0.1 { corrupt[100] ^= 1; assert!(!col.feed(&corrupt)); continue; }
        assert!(col.feed(&info));
        fed += 1;
        if col.result.is_some() { break; }
    }
    assert_eq!(col.result.as_deref(), Some(&data[..]));
    assert!(fed <= col.needed + 5, "fed {fed}, needed {}", col.needed);
}

/// Modulate `secs` of one profile, run it through `chan`, demodulate.
fn loopback(profile: usize, secs: f32, mut chan: impl FnMut(&[f32]) -> Vec<f32>) -> (Vec<Decoded>, usize) {
    let mut rng = Rng(10 + profile as u64);
    let mut sent = 0;
    let mut modu = Modulator::new(vec![profile]);
    let fs = sonicast::ofdm::Layout::new(PROFILES[profile]).frame_secs();
    let mut pcm = vec![0.0; ((secs / fs).ceil() * fs * SR) as usize];   // whole frames only
    modu.render(&mut pcm, || { sent += 1; rng.bytes(INFO_BYTES).try_into().unwrap() });
    let mut rx = chan(&pcm);
    rx.extend(std::iter::repeat_n(0.0, 48_000));             // flush the last frame
    let mut demod = Demod::new();
    let mut out = Vec::new();
    for chunk in rx.chunks(128) { demod.push(chunk, &mut out); } // worklet-sized pushes
    (out, sent)
}

fn ok_blocks(d: &[Decoded]) -> (usize, usize) {
    let total = d.iter().map(|f| f.infos.len()).sum();
    (d.iter().flat_map(|f| &f.infos).filter(|i| i.is_some()).count(), total)
}

#[test]
fn loopback_clean_every_profile() {
    for p in 0..PROFILES.len() {
        let (frames, sent) = loopback(p, 4.0, |x| {
            let mut y = vec![0.0; 3_137];                    // arbitrary lead-in silence
            y.extend(x.iter().map(|v| v * 0.5));             // and a gain change
            y
        });
        let (ok, total) = ok_blocks(&frames);
        assert!(frames.iter().all(|f| f.profile == p), "{}: wrong profile id", PROFILES[p].name);
        assert!(total + PROFILES[p].cws >= sent - PROFILES[p].cws, "{}: decoded {total} of {sent} blocks", PROFILES[p].name);
        assert_eq!(ok, total, "{}: {ok}/{total} blocks decoded", PROFILES[p].name);
    }
}

#[test]
fn loopback_noise_and_echo() {
    // Additive noise at ~req_snr + 6 dB and a 3 ms echo (well inside the cyclic prefix).
    for p in 0..PROFILES.len() {
        let snr_db = PROFILES[p].req_snr + 6.0;
        let mut rng = Rng(99);
        let (frames, _) = loopback(p, 4.0, |x| {
            let rms = (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
            let sigma = rms / 10f32.powf(snr_db / 20.0);
            let echo = 144;
            let mut y = vec![0.0; 1_000];
            y.extend((0..x.len()).map(|i| x[i] + if i >= echo { 0.4 * x[i - echo] } else { 0.0 } + sigma * rng.gauss()));
            y
        });
        let (ok, total) = ok_blocks(&frames);
        assert!(total > 0, "{}: no frames found", PROFILES[p].name);
        assert!(ok * 10 >= total * 9, "{} @ {snr_db} dB: {ok}/{total} blocks decoded", PROFILES[p].name);
    }
}

#[test]
fn loopback_clock_offset() {
    // Sender and receiver sound clocks disagree. The receiver locks within a couple of frames,
    // after which every profile must decode.
    use sonicast::dsp::Resampler;
    for ppm in [-1000.0f32, -300.0, 300.0, 1000.0] {
        for p in 0..PROFILES.len() {
            let (frames, _) = loopback(p, 12.0, |x| {
                let mut y = Vec::new();
                Resampler::new(SR, SR * (1.0 + ppm * 1e-6)).process(x, &mut y);
                y
            });
            let late = &frames[frames.len().min(3)..];
            let (ok, total) = ok_blocks(late);
            assert!(total > 0 && ok == total, "{} @ {ppm} ppm: {ok}/{total} blocks after lock", PROFILES[p].name);
        }
    }
}

#[test]
fn level_tracking_rides_out_agc() {
    // ±3 dB gain swing at 0.5 Hz, like a phone AGC breathing; 64-QAM needs per-symbol level tracking.
    for p in 0..PROFILES.len() {
        let (frames, _) = loopback(p, 6.0, |x| x.iter().enumerate()
            .map(|(i, v)| v * 10f32.powf(3.0 / 20.0 * (i as f32 * 0.5 * std::f32::consts::TAU / SR).sin())).collect());
        let (ok, total) = ok_blocks(&frames);
        assert_eq!(ok, total, "{}: {ok}/{total} under AGC swing", PROFILES[p].name);
    }
}

#[test]
fn room16_survives_reverb_air16_does_not() {
    // Echoes at 5, 12 and 20 ms: past the 10.7 ms guard interval, inside room16's 21 ms.
    let reverb = |x: &[f32]| {
        let mut y = x.to_vec();
        for (d, g) in [(240usize, 0.6f32), (576, 0.45), (960, 0.35)] { for i in d..x.len() { y[i] += g * x[i - d]; } }
        y
    };
    let name = |n: &str| PROFILES.iter().position(|p| p.name == n).unwrap();
    let (ok, total) = ok_blocks(&loopback(name("room16"), 6.0, reverb).0);
    assert!(total > 0 && ok == total, "room16: {ok}/{total}");
    let (ok, total) = ok_blocks(&loopback(name("air16"), 6.0, reverb).0);
    assert!(ok * 2 < total, "air16 unexpectedly fine in reverb: {ok}/{total}");
}

#[test]
fn end_to_end_files() {
    let mut rng = Rng(5);
    let mut t = TarWriter::new();
    t.add("a.txt", b"sonicast", 0);
    t.add("b.bin", &rng.bytes(20_000), 0);
    let payload = t.finish_zstd();

    let mut car = Carousel::new(&payload);
    let mut modu = Modulator::new(vec![3, 0]);               // fast + robust rotation
    let mut demod = Demod::new();
    let mut col = Collector::new();
    let mut out = Vec::new();
    let mut buf = vec![0.0; 4096];
    for _ in 0..(60.0 * SR / 4096.0) as usize {
        modu.render(&mut buf, || car.next_info());
        demod.push(&buf, &mut out);
        for f in out.drain(..) { for i in f.infos.iter().flatten() { col.feed(i); } }
        if col.result.is_some() { break; }
    }
    let files = unpack(col.result.as_deref().expect("payload not rebuilt within 60 s of audio"));
    assert_eq!(files[0], ("a.txt".into(), b"sonicast".to_vec()));
    assert_eq!(files[1].1.len(), 20_000);
}

#[test]
fn voice_grade_input_needs_narrow_profiles() {
    // USB-C / headset mic paths often run at 16 kHz: everything above ≈7.5 kHz is gone.
    use sonicast::dsp::Resampler;
    let through_16k = |x: &[f32]| {
        let (mut lo, mut back) = (Vec::new(), Vec::new());
        Resampler::new(SR, 16_000.0).process(x, &mut lo);
        Resampler::new(16_000.0, SR).process(&lo, &mut back);
        back
    };
    let name = |n: &str| PROFILES.iter().position(|p| p.name == n).unwrap();
    for (p, should_work) in [(name("robust"), true), (name("narrow16"), true), (name("narrow64"), true), (name("air"), false)] {
        let (frames, _) = loopback(p, 6.0, through_16k);
        let (ok, total) = ok_blocks(&frames);
        if should_work {
            assert!(total > 0 && ok * 10 >= total * 9, "{}: {ok}/{total} through a 16 kHz input", PROFILES[p].name);
        } else {
            assert!(ok * 2 < total.max(1), "{}: unexpectedly survived a 16 kHz input ({ok}/{total})", PROFILES[p].name);
        }
    }
}
