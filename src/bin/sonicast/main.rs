//! sonicast CLI: send / receive files and text over sound, compatible with the web page.

mod audio;
mod payload;
mod qr;

use audio::{Sink, Source};
use clap::{Args, Parser, Subcommand};
use payload::{short, Entry, TEXT_ENTRY};
use sonicast::fec::INFO_BYTES;
use sonicast::link::{packets_needed, test_vector, Carousel, Collector};
use sonicast::ofdm::{payload_rate, recommend, Demod, Modulator, PROFILES, SR};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "sonicast", version, about = "Send files and text over sound (speaker → mic, or an audio cable).",
          after_help = "Examples:\n  sonicast send report.pdf photos/ -t 'hello'\n  echo secret | sonicast send -t - --encrypt -p robust,air16\n  sonicast recv -o inbox/\n  sonicast test -p cable   # then `sonicast recv --calibrate` on the other side\n  sonicast qr < notes.txt  # QR frames in the terminal (see `sonicast qr --help`)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Transmit files and/or text (loops until stopped, or for --passes / --duration)
    Send(Send),
    /// Listen, rebuild, verify and save what was sent
    Recv(Recv),
    /// Transmit the calibration signal (receiver: `recv --calibrate`)
    Test(Test),
    /// List the modem profiles
    Profiles,
    /// QR codes in the terminal: encode text or stdin, decode art back to bytes, play saved frames
    Qr(qr::Qr),
}

#[derive(Args)]
struct Out {
    /// Volume 0–1 (cables want ~0.02–0.1, speakers 0.3–1)
    #[arg(short, long, default_value_t = 0.8)]
    volume: f32,
    /// Profiles that take turns, comma-separated (see `sonicast profiles`)
    #[arg(short, long, value_delimiter = ',', default_value = "robust,air16")]
    profiles: Vec<String>,
    /// Stop after this many seconds
    #[arg(long)]
    duration: Option<f32>,
    #[command(flatten)]
    io: Io,
}

#[derive(Args)]
struct Io {
    /// Write/read a WAV file instead of the sound card
    #[arg(long, value_name = "FILE", conflicts_with = "raw")]
    wav: Option<String>,
    /// Raw 48 kHz mono s16le on stdout (send) / stdin (recv)
    #[arg(long)]
    raw: bool,
    /// Audio tool: pw, alsa, sox or vlc (default: first one installed, in that order)
    #[arg(long)]
    audio: Option<String>,
    /// Device / target for the audio tool (vlc: the capture MRL when receiving, e.g. alsa://hw:1)
    #[arg(long)]
    device: Option<String>,
}

#[derive(Args)]
struct Send {
    /// Files or folders (folders are sent recursively)
    paths: Vec<PathBuf>,
    /// Text to send; `-` reads it from stdin
    #[arg(short, long)]
    text: Option<String>,
    /// Don't zstd-compress (for jpg, mp4, zip…)
    #[arg(long)]
    no_compress: bool,
    /// Encrypt with a secret key (from --key, $SONICAST_KEY, or a prompt)
    #[arg(short, long)]
    encrypt: bool,
    /// Secret key (implies --encrypt; visible in shell history, prefer the prompt or $SONICAST_KEY)
    #[arg(long)]
    key: Option<String>,
    /// Stop after sending every packet this many times over (default: loop until Ctrl-C; 3 with --wav)
    #[arg(long)]
    passes: Option<f32>,
    #[command(flatten)]
    out: Out,
}

#[derive(Args)]
struct Test {
    #[command(flatten)]
    out: Out,
}

#[derive(Args)]
struct Recv {
    /// Folder to save files into
    #[arg(short, long, default_value = ".")]
    out_dir: PathBuf,
    /// Secret key if the sender encrypted (else $SONICAST_KEY, else a prompt)
    #[arg(long)]
    key: Option<String>,
    /// Overwrite existing files (otherwise any name collision saves nothing and fails)
    #[arg(long)]
    force: bool,
    /// Keep listening and report per-profile results and a recommendation (pair with `sonicast test`)
    #[arg(long)]
    calibrate: bool,
    /// Give up after this many seconds
    #[arg(long)]
    timeout: Option<f32>,
    #[command(flatten)]
    io: Io,
}

type Res<T> = Result<T, String>;

fn main() -> ExitCode {
    let r = match Cli::parse().cmd {
        Cmd::Send(a) => send(a),
        Cmd::Test(a) => test(a),
        Cmd::Recv(a) => recv(a),
        Cmd::Profiles => { profiles(); Ok(0) }
        Cmd::Qr(q) => qr::run(q),
    };
    match r {
        Ok(code) => ExitCode::from(code),
        Err(e) => { eprintln!("sonicast: {e}"); ExitCode::from(1) }
    }
}

fn profiles() {
    println!("{:<9} {:>4} {:>6} {:>13} {:>9}", "profile", "bits", "code", "band (kHz)", "kbps");
    for p in &PROFILES {
        let khz = |b: usize| b as f32 * SR / 2048.0 / 1000.0;
        let code = ["1/2", "2/3", "4/5"][p.rate as usize];
        println!("{:<9} {:>4} {:>6} {:>6.1}–{:<6.1} {:>9.1}{}", p.name, p.bpc, code, khz(p.lo), khz(p.hi),
                 payload_rate(&[p.id as usize]) * 8.0 / 1000.0, if p.cp > 512 { "  (long guard)" } else { "" });
    }
}

fn schedule(names: &[String]) -> Res<Vec<usize>> {
    names.iter().map(|n| PROFILES.iter().position(|p| p.name == n.trim())
        .ok_or_else(|| format!("unknown profile {n:?} (see `sonicast profiles`)"))).collect()
}

fn read_key(given: Option<String>, confirm: bool) -> Res<String> {
    if let Some(k) = given.or_else(|| std::env::var("SONICAST_KEY").ok()).filter(|k| !k.is_empty()) { return Ok(k); }
    if !io::stdin().is_terminal() && !io::stderr().is_terminal() { return Err("secret key needed: pass --key or set SONICAST_KEY".into()); }
    let k = rpassword::prompt_password("secret key: ").map_err(|e| e.to_string())?;
    if k.is_empty() { return Err("empty secret key".into()); }
    if confirm && rpassword::prompt_password("again: ").map_err(|e| e.to_string())? != k { return Err("keys don't match".into()); }
    Ok(k)
}

/// Folders recursively; names relative to the folder's parent, like the page's folder picker.
fn collect(path: &Path, base: &Path, out: &mut Vec<Entry>) -> Res<()> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.is_dir() {
        let mut kids: Vec<_> = std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?
            .filter_map(|d| d.ok().map(|d| d.path())).collect();
        kids.sort();
        for k in kids { collect(&k, base, out)?; }
    } else {
        let name = path.strip_prefix(base).unwrap_or(path).components()
            .filter_map(|c| match c { std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()), _ => None })
            .collect::<Vec<_>>().join("/");
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        out.push(Entry { name, data, mtime });
    }
    Ok(())
}

fn sink(io: &Io) -> Res<Sink> {
    if let Some(w) = &io.wav { return Sink::wav(w).map_err(|e| format!("{w}: {e}")); }
    if io.raw { return Ok(Sink::raw()); }
    let b = audio::backend(io.audio.as_deref()).map_err(|e| e.to_string())?;
    Sink::player(b, io.device.as_deref()).map_err(|e| e.to_string())
}

/// Shared transmit loop. `stop_packets`: stop once this many packets went out.
fn transmit(data: &[u8], out: &Out, stop_packets: Option<usize>, label: &str) -> Res<()> {
    let sched = schedule(&out.profiles)?;
    let rate = payload_rate(&sched);
    let need = packets_needed(data.len());
    eprintln!("{label}: {} B · {} · {:.1} kbps → one clean pass ≈ {:.0} s",
              data.len(), sched.iter().map(|&i| PROFILES[i].name).collect::<Vec<_>>().join(" + "), rate * 8.0 / 1000.0,
              data.len() as f32 / rate);
    let mut sink = sink(&out.io)?;
    let mut car = Carousel::new(data);
    let mut modu = Modulator::new(sched);
    let mut buf = vec![0.0f32; 4800];
    let (mut sent, mut samples, mut last) = (0usize, 0usize, Instant::now() - Duration::from_secs(1));
    let tty = io::stderr().is_terminal();
    loop {
        modu.render(&mut buf, || { sent += 1; car.next_info() });
        if let Err(e) = sink.write(&buf, out.volume) {
            if e.kind() == io::ErrorKind::BrokenPipe { break; }   // player went away (Ctrl-C)
            return Err(e.to_string());
        }
        samples += buf.len();
        let secs = samples as f32 / SR;
        if tty && last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            eprint!("\r  {secs:6.1} s · {sent} packets · pass {:.2}   ", sent as f32 / need as f32);
        }
        if out.duration.is_some_and(|d| secs >= d) || stop_packets.is_some_and(|p| sent >= p) {
            // finish the frame in flight (a cut frame is lost), then a short silence so players drain
            let mut tail = vec![0.0f32; modu.remaining_in_frame()];
            modu.render(&mut tail, || car.next_info());
            tail.extend(std::iter::repeat_n(0.0, (SR * 0.3) as usize));
            sink.write(&tail, out.volume).map_err(|e| e.to_string())?;
            break;
        }
    }
    if tty { eprintln!(); }
    sink.finish().map_err(|e| e.to_string())
}

fn send(a: Send) -> Res<u8> {
    let mut entries = Vec::new();
    if let Some(t) = &a.text {
        let text = if t == "-" { let mut s = String::new(); io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?; s } else { t.clone() };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        entries.push(Entry { name: TEXT_ENTRY.into(), data: text.into_bytes(), mtime: now });
    }
    for p in &a.paths {
        let base = p.parent().unwrap_or(Path::new(""));
        collect(p, base, &mut entries)?;
    }
    if entries.is_empty() { return Err("nothing to send: give files/folders and/or --text".into()); }

    let packed = payload::pack(&entries, !a.no_compress);
    let raw: usize = entries.iter().map(|e| e.data.len()).sum();
    eprintln!("packed {} item(s), {raw} B → {} B{}", entries.len(), packed.bytes.len(), if a.no_compress { " (uncompressed)" } else { "" });
    eprintln!("transfer {}  (should match the receiver's)", short(&packed.hash));
    for (n, s, h) in &packed.items { eprintln!("  {}  {}  {s} B", short(h), if n == TEXT_ENTRY { "(text)" } else { n }); }

    let data = if a.encrypt || a.key.is_some() {
        let k = read_key(a.key.clone(), true)?;
        let d = payload::lock(&packed.bytes, &k);
        eprintln!("🔒 encrypted → {} B", d.len());
        d
    } else { packed.bytes };
    sonicast::link::check_size(data.len(), sonicast::link::T)?;

    let passes = a.passes.or(a.out.io.wav.is_some().then_some(3.0).filter(|_| a.out.duration.is_none()));
    let stop = passes.map(|p| (p * packets_needed(data.len()) as f32).ceil() as usize);
    if stop.is_none() && a.out.duration.is_none() { eprintln!("sending until Ctrl-C (receivers can join any time)"); }
    transmit(&data, &a.out, stop, "sending")?;
    Ok(0)
}

fn test(a: Test) -> Res<u8> {
    if a.out.duration.is_none() && a.out.io.wav.is_none() { eprintln!("test signal until Ctrl-C"); }
    let mut out = a.out;
    if out.io.wav.is_some() && out.duration.is_none() { out.duration = Some(20.0); }
    transmit(&test_vector(), &out, None, "test signal")?;
    Ok(0)
}

// ── receive ──

struct Stats { frames: Vec<u32>, ok: Vec<u32>, bad: Vec<u32>, peak: f32, clips: u32 }

impl Stats {
    fn line(&self, col: &Collector, demod: &Demod) -> String {
        let mut s = if col.needed > 0 {
            format!("{}/≈{} packets {:3.0}%", col.seen(), col.needed, col.progress() * 100.0)
        } else { "listening…".into() };
        if self.frames.iter().any(|&f| f > 0) { s += &format!(" · clock {:+.0} ppm", demod.clock_ppm()); }
        s += &format!(" · peak {:.0} dBFS{}", 20.0 * (self.peak + 1e-9).log10(), if self.clips > 0 { " CLIPPING" } else { "" });
        for (i, p) in PROFILES.iter().enumerate() {
            let t = self.ok[i] + self.bad[i];
            if self.frames[i] > 0 { s += &format!(" · {} {:.0}%", p.name, if t > 0 { self.ok[i] as f32 * 100.0 / t as f32 } else { 0.0 }); }
        }
        s
    }
}

fn recv(a: Recv) -> Res<u8> {
    let mut src = if let Some(w) = &a.io.wav { Source::wav(w).map_err(|e| format!("{w}: {e}"))? }
        else if a.io.raw { Source::raw() }
        else {
            let b = audio::backend(a.io.audio.as_deref()).map_err(|e| e.to_string())?;
            eprintln!("listening via {b:?}{}… (Ctrl-C to stop)", a.io.device.as_deref().map(|d| format!(" on {d}")).unwrap_or_default());
            Source::recorder(b, a.io.device.as_deref()).map_err(|e| e.to_string())?
        };
    let np = PROFILES.len();
    let mut st = Stats { frames: vec![0; np], ok: vec![0; np], bad: vec![0; np], peak: 0.0, clips: 0 };
    let (mut demod, mut col) = (Demod::new(), Collector::new());
    let (mut buf, mut frames) = (Vec::new(), Vec::new());
    let tty = io::stderr().is_terminal();
    let (start, mut last, mut samples) = (Instant::now(), Instant::now(), 0usize);
    let mut flushed = false;
    let payload = loop {
        let more = src.read(4800, &mut buf).map_err(|e| e.to_string())?;
        if !more {
            if flushed { break None; }
            flushed = true;
            buf = vec![0.0; 48_000];                         // flush the last frame out of the demodulator
        }
        samples += buf.len();
        for &v in &buf { let m = v.abs(); st.peak = st.peak.max(m); if m > 0.98 { st.clips += 1; } }
        demod.push(&buf, &mut frames);
        for f in frames.drain(..) {
            st.frames[f.profile] += 1;
            for info in &f.infos {
                match info { Some(b) if col.feed(b) => st.ok[f.profile] += 1, _ => st.bad[f.profile] += 1 }
            }
        }
        if last.elapsed() > Duration::from_millis(500) {
            last = Instant::now();
            let mut line = st.line(&col, &demod);
            if a.calibrate {
                line += &match recommend(&demod) { Some(p) => format!(" → use {}", PROFILES[p].name), None => " → measuring…".into() };
            }
            if tty { eprint!("\r\x1b[2K{line}"); } else if a.calibrate { eprintln!("{line}"); }
            st.peak = 0.0; st.clips = 0;
        }
        if !a.calibrate && col.result.is_some() { break col.result.take(); }
        let secs = if a.io.wav.is_some() || a.io.raw { samples as f32 / SR } else { start.elapsed().as_secs_f32() };
        if a.timeout.is_some_and(|t| secs >= t) { break None; }
    };
    src.stop();
    if tty { eprintln!(); }
    if a.calibrate {
        eprintln!("{}", st.line(&col, &demod));
        match recommend(&demod) {
            Some(p) => eprintln!("recommended profile: {}", PROFILES[p].name),
            None => eprintln!("not enough signal measured for a recommendation"),
        }
        return Ok(0);
    }
    let Some(mut bytes) = payload else {
        return Err(format!("incomplete: {} of ≈{} packets received", col.seen(), col.needed));
    };

    if payload::is_locked(&bytes) {
        eprintln!("🔒 payload is encrypted");
        let mut key = a.key.clone();
        loop {
            let k = read_key(key.take(), false)?;
            match payload::unlock(&bytes, &k) {
                Some(d) => { bytes = d; eprintln!("🔓 decrypted"); break; }
                None if io::stdin().is_terminal() && a.key.is_none() && std::env::var("SONICAST_KEY").is_err() => eprintln!("wrong key, try again"),
                None => return Err("wrong secret key".into()),
            }
        }
    }

    let opened = payload::open(&bytes);
    eprintln!("transfer {}  (should match the sender's)", short(&opened.hash));
    let items = opened.text.iter().chain(&opened.files);
    let bad = items.clone().filter(|i| i.verified == Some(false)).count();
    for i in items {
        let mark = match i.verified { Some(true) => "✓", Some(false) => "✗", None => " " };
        eprintln!("  {}  {mark} {}  {} B", short(&i.sha256), if i.name == TEXT_ENTRY { "(text)" } else { &i.name }, i.data.len());
    }
    if opened.has_manifest {
        if bad > 0 { eprintln!("✗ {bad} item(s) don't match the sender's hashes"); } else { eprintln!("✓ all items match the sender's hashes"); }
    }

    // every destination is checked before anything is written: a collision saves nothing
    let targets: Vec<PathBuf> = opened.files.iter().map(|f| target(&a.out_dir, &f.name)).collect::<Res<_>>()?;
    check_targets(&a.out_dir, &targets, a.force)?;
    for (f, path) in opened.files.iter().zip(&targets) {
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?; }
        std::fs::write(path, &f.data).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!("saved {}", path.display());
    }
    if let Some(t) = &opened.text {
        let mut out = io::stdout().lock();
        out.write_all(&t.data).and_then(|_| out.flush()).map_err(|e| e.to_string())?;
        if io::stdout().is_terminal() && !t.data.ends_with(b"\n") { println!(); }
    }
    Ok(if bad > 0 { 2 } else { 0 })
}

/// Where a sender-supplied name lands: under `dir` only (absolute paths, `.` and `..` are dropped).
fn target(dir: &Path, name: &str) -> Res<PathBuf> {
    let parts: Vec<&str> = name.split(['/', '\\']).filter(|p| !p.is_empty() && *p != "." && *p != "..").collect();
    if parts.is_empty() { return Err(format!("refusing to save unnamed entry {name:?}")); }
    let mut path = dir.to_path_buf();
    for p in &parts { path.push(p); }
    Ok(path)
}

/// Refuses, before anything is written, every name that would replace an existing file (unless `force`),
/// land on or under one of the payload's other files, or pass through a symlink; warns about hidden names
/// (`.ssh/…`, `.bashrc`), which a stranger within earshot could otherwise plant unnoticed.
fn check_targets(dir: &Path, targets: &[PathBuf], force: bool) -> Res<()> {
    let mut problems = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for t in targets {
        let rel = t.strip_prefix(dir).unwrap_or(t);
        if rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
            eprintln!("⚠ hidden file in the transfer: {}", rel.display());
        }
        if !seen.insert(t.clone()) { problems.push(format!("{} appears twice in the transfer", rel.display())); continue; }
        // walk down from `dir`: no symlinks on the way, and nothing but folders above the file itself
        let mut p = dir.to_path_buf();
        let comps: Vec<_> = rel.components().collect();
        for (k, c) in comps.iter().enumerate() {
            p.push(c);
            let Ok(m) = std::fs::symlink_metadata(&p) else { break };   // doesn't exist yet: fine from here down
            let last = k + 1 == comps.len();
            if m.file_type().is_symlink() { problems.push(format!("{} is a symlink", p.display())); break; }
            if !last && !m.is_dir() { problems.push(format!("{} exists and is not a folder", p.display())); break; }
            if last && m.is_dir() { problems.push(format!("{} exists as a folder", p.display())); break; }
            if last && !force { problems.push(format!("{} already exists", p.display())); }
        }
    }
    // one of the payload's files being another's folder ("a" and "a/b")
    for t in targets {
        if targets.iter().any(|o| o != t && o.starts_with(t)) { problems.push(format!("{} is both a file and a folder in the transfer", t.strip_prefix(dir).unwrap_or(t).display())); }
    }
    if problems.is_empty() { return Ok(()); }
    for p in &problems { eprintln!("✗ {p}"); }
    Err(format!("{} name collision(s) in {}: nothing was saved. Receive into an empty folder (-o){}",
                problems.len(), dir.display(), if force { "" } else { ", or pass --force to overwrite existing files" }))
}

#[allow(dead_code)]
const _: () = assert!(INFO_BYTES == 512);
