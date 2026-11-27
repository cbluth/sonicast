//! CLI end to end through WAV files (no sound card). Run with `cargo test --features cli`.
#![cfg(feature = "cli")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> Command { Command::new(env!("CARGO_BIN_EXE_sonicast")) }

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sonicast-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(c: &mut Command) -> Output {
    let o = c.output().unwrap();
    eprintln!("{}", String::from_utf8_lossy(&o.stderr));
    o
}

/// Pipe `data` into `recv --raw`. recv exits as soon as it has the payload, so a broken pipe is expected.
fn recv_raw(out: &Path, data: &[u8]) -> Output {
    use std::io::Write;
    let mut recv = bin().args(["recv", "--raw", "-o"]).arg(out)
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    let mut stdin = recv.stdin.take().unwrap();
    if let Err(e) = stdin.write_all(data) { assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}"); }
    drop(stdin);
    recv.wait_with_output().unwrap()
}

fn rand(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect()
}

#[test]
fn send_recv_folder_and_text_via_wav() {
    let d = tmp("plain");
    std::fs::create_dir_all(d.join("src/album/disc 2")).unwrap();
    std::fs::write(d.join("src/album/a.bin"), rand(30_000, 1)).unwrap();
    std::fs::write(d.join("src/album/disc 2/b.txt"), "second").unwrap();
    let wav = d.join("t.wav");
    let o = run(bin().args(["send", "-t", "héllo 🎵", "-p", "fast,robust", "--wav"]).arg(&wav).arg(d.join("src/album")));
    assert!(o.status.success());

    let o = run(bin().args(["recv", "--wav"]).arg(&wav).arg("-o").arg(d.join("in")));
    assert!(o.status.success());
    assert_eq!(String::from_utf8(o.stdout).unwrap(), "héllo 🎵");
    assert!(String::from_utf8_lossy(&o.stderr).contains("✓ all items match"));
    assert_eq!(std::fs::read(d.join("in/album/a.bin")).unwrap(), rand(30_000, 1));
    assert_eq!(std::fs::read_to_string(d.join("in/album/disc 2/b.txt")).unwrap(), "second");

    // receiving again into the same folder: every collision is listed, nothing is written, and it fails
    std::fs::write(d.join("in/album/a.bin"), "mine").unwrap();
    let o = run(bin().args(["recv", "--wav"]).arg(&wav).arg("-o").arg(d.join("in")));
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("a.bin already exists") && err.contains("b.txt already exists") && err.contains("nothing was saved"), "{err}");
    assert_eq!(std::fs::read_to_string(d.join("in/album/a.bin")).unwrap(), "mine");
    assert!(o.stdout.is_empty());
    // --force overwrites
    assert!(run(bin().args(["recv", "--force", "--wav"]).arg(&wav).arg("-o").arg(d.join("in"))).status.success());
    assert_eq!(std::fs::read(d.join("in/album/a.bin")).unwrap(), rand(30_000, 1));
}

#[test]
fn encrypted_needs_the_right_key() {
    let d = tmp("enc");
    let wav = d.join("t.wav");
    assert!(run(bin().args(["send", "-t", "top secret", "-e", "-p", "air16", "--wav"]).arg(&wav).env("SONICAST_KEY", "k1")).status.success());

    let o = run(bin().args(["recv", "--wav"]).arg(&wav).arg("-o").arg(&d).env("SONICAST_KEY", "wrong"));
    assert!(!o.status.success() && o.stdout.is_empty());

    let o = run(bin().args(["recv", "--wav"]).arg(&wav).arg("-o").arg(&d).env("SONICAST_KEY", "k1"));
    assert!(o.status.success());
    assert_eq!(o.stdout, b"top secret");
}

#[test]
fn raw_pipe_and_uncompressed() {
    let d = tmp("raw");
    std::fs::write(d.join("photo.jpg"), rand(5_000, 7)).unwrap();
    // --raw loops until Ctrl-C by default; without --passes this would buffer PCM forever and exhaust RAM
    let send = run(bin().args(["send", "--no-compress", "--raw", "--passes", "3", "-p", "narrow64"]).arg(d.join("photo.jpg")));
    assert!(send.status.success());
    assert!(recv_raw(&d.join("in"), &send.stdout).status.success());
    assert_eq!(std::fs::read(d.join("in/photo.jpg")).unwrap(), rand(5_000, 7));
}

#[test]
fn hostile_names_stay_inside_out_dir() {
    // A sender can't write outside -o: build a payload with ../ and absolute names by hand.
    use sonicast::tar::TarWriter;
    let d = tmp("names");
    let mut t = TarWriter::new();
    t.add("../../escape.txt", b"x", 0);
    t.add("/etc/abs.txt", b"y", 0);
    let payload = t.finish_zstd();
    let pcm = {
        use sonicast::link::Carousel;
        use sonicast::ofdm::Modulator;
        let mut car = Carousel::new(&payload);
        let mut m = Modulator::new(vec![0]);
        let mut x = vec![0.0f32; 48_000 * 4];
        m.render(&mut x, || car.next_info());
        x.iter().flat_map(|v| ((v * 26000.0) as i16).to_le_bytes()).collect::<Vec<u8>>()
    };
    assert!(recv_raw(&d.join("in"), &pcm).status.success());
    assert!(d.join("in/escape.txt").exists() && d.join("in/etc/abs.txt").exists());
    assert!(!Path::new(&d).join("escape.txt").exists());
}

fn pcm_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use sonicast::{link::Carousel, ofdm::Modulator, tar::TarWriter};
    let mut t = TarWriter::new();
    for (n, b) in entries { t.add(n, b, 0); }
    let payload = t.finish_zstd();
    let mut car = Carousel::new(&payload);
    let mut m = Modulator::new(vec![0]);
    let mut x = vec![0.0f32; 48_000 * 4];
    m.render(&mut x, || car.next_info());
    x.iter().flat_map(|v| ((v * 26000.0) as i16).to_le_bytes()).collect()
}

#[test]
fn hidden_names_warn_and_collisions_save_nothing() {
    let d = tmp("collide");
    // hidden names are saved (into an empty folder) but flagged
    let o = recv_raw(&d.join("a"), &pcm_of(&[(".ssh/authorized_keys", b"k"), ("ok.txt", b"1")]));
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("⚠ hidden file in the transfer: .ssh/authorized_keys"));
    // the same name twice, or a name that's both a file and a folder: refused, nothing written
    for entries in [&[("x.txt", &b"1"[..]), ("./x.txt", b"2")][..], &[("y", b"1"), ("y/z", b"2")]] {
        let out = d.join(format!("b{}", entries.len() + entries[1].0.len()));
        let o = recv_raw(&out, &pcm_of(entries));
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("nothing was saved"));
        assert!(!out.join("x.txt").exists() && !out.join("y").exists());
    }
    // an existing symlink is never written through, even with --force
    #[cfg(unix)] {
        let out = d.join("c");
        std::fs::create_dir_all(&out).unwrap();
        std::os::unix::fs::symlink(d.join("target.txt"), out.join("link.txt")).unwrap();
        let mut c = bin();
        c.args(["recv", "--raw", "--force", "-o"]).arg(&out);
        let o = {
            use std::io::Write;
            let mut ch = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
            let mut i = ch.stdin.take().unwrap();
            let _ = i.write_all(&pcm_of(&[("link.txt", b"pwned")]));
            drop(i);
            ch.wait_with_output().unwrap()
        };
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("is a symlink"));
        assert!(!d.join("target.txt").exists());
    }
}

// ── sonicast qr ──

fn qr(args: &[&str], stdin: &[u8]) -> Output {
    use std::io::Write;
    let mut c = bin().arg("qr").args(args)
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    let mut i = c.stdin.take().unwrap();
    let _ = i.write_all(stdin);
    drop(i);
    let o = c.wait_with_output().unwrap();
    eprintln!("{}", String::from_utf8_lossy(&o.stderr));
    o
}

#[test]
fn qr_round_trips_through_pipes() {
    let big = rand(20_000, 7);
    for (enc, input) in [
        (vec!["hello", "world"], &b""[..]),
        (vec![], &big[..]),                                   // frames
        (vec!["--depth", "3"], &big[..]),                     // colour-depth frames
        (vec!["-s", "sa", "-l", "L"], &big[..6000]),          // structured append
        (vec!["-c", "-i", "--color", "always"], &big[..]),    // braille, inverted, ANSI
        (vec!["--size", "20", "-l", "Q", "-b"], &big[..]),
        (vec!["--rgb"], &big[..]),                            // RGB: 3 packets per frame
        (vec!["--rgb", "-b", "--size", "8", "-q", "2"], &big[..2000]),
    ] {
        let art = qr(&enc, input);
        assert!(art.status.success(), "{enc:?}");
        let out = qr(&["decode", "-v"], &art.stdout);
        assert!(out.status.success(), "{enc:?}");
        let want = if input.is_empty() { &b"hello world"[..] } else { input };
        assert_eq!(out.stdout, want, "{enc:?}");
    }
}

#[test]
fn qr_frames_survive_losses_and_replay() {
    let data = rand(8_000, 9);
    let art = qr(&["--frames", "60"], &data).stdout;
    let text = String::from_utf8(art).unwrap();
    let kept: Vec<&str> = text.split("\n\n").enumerate().filter(|(i, _)| i % 5 != 1).map(|(_, b)| b).collect();
    assert_eq!(qr(&["decode"], kept.join("\n\n").as_bytes()).stdout, data);
    let replay = qr(&["play"], text.as_bytes());
    assert_eq!(qr(&["decode"], &replay.stdout).stdout, data);
}

#[test]
fn qr_errors_and_advice() {
    let o = qr(&["-s", "none"], &rand(5000, 3));
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("try: --split sa"));
    assert!(!qr(&["decode"], b"no art here").status.success());
    assert!(!qr(&["play"], b"").status.success());
    assert!(!qr(&["--depth", "5", "x"], b"").status.success());
    assert!(!qr(&["--rgb", "--depth", "2", "x"], b"").status.success());
    assert!(!qr(&["--rgb", "-s", "sa", "x"], b"").status.success());
    assert!(!qr(&["--fps", "0", "x"], b"").status.success());
    assert!(!qr(&["--fps", "4", "--delay", "1s", "x"], b"").status.success());
}

#[test]
fn qr_rgb_survives_a_lost_channel() {
    // RGB frames carry independent packets: blank out every green channel and the other two still rebuild it
    let data = rand(6_000, 11);
    let art = String::from_utf8(qr(&["--rgb", "--frames", "60"], &data).stdout).unwrap();
    let no_green = art.split("\x1b[").map(|seq| {
        let Some((params, rest)) = seq.split_once('m') else { return seq.to_string() };
        let mut p: Vec<String> = params.split(';').map(str::to_string).collect();
        for i in 0..p.len() { if (p[i] == "38" || p[i] == "48") && p.get(i + 1).is_some_and(|v| v == "2") { p[i + 3] = "255".into(); } }
        format!("{}m{rest}", p.join(";"))
    }).collect::<Vec<_>>().join("\x1b[");
    let out = qr(&["decode", "-v"], no_green.as_bytes());
    assert_eq!(out.stdout, data);
    assert!(String::from_utf8_lossy(&out.stderr).contains("frames read"));
}
