//! `sonicast qr`: QR codes in the terminal. Encode text or stdin (one code, Structured Append, or an endless
//! stream of fountain frames), decode any of it back from text, and replay saved frames.

use clap::{Args, Subcommand};
use sonicast::qr::code::{Grid, Level, QrError};
use sonicast::qr::frames::{decode_art, encode_split, Sender, Split};
use sonicast::qr::term::{dims, render, split_blocks, Glyphs, Style};
use sonicast::qr::{color, rgb};
use std::io::{self, IsTerminal, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

type Res<T> = Result<T, String>;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true,
          after_help = "Examples:\n  sonicast qr https://example.com\n  sonicast qr < notes.txt             # big input: frames play in place\n  sonicast qr < photo.jpg > frames.txt # not a terminal: frames are written once\n  sonicast qr decode frames.txt > photo.jpg\n  sonicast qr play --delay 150ms frames.txt\n  tar c dir | sonicast qr --depth 4 | sonicast qr decode | tar x\n  sonicast qr --rgb --size 18 < photo.jpg  # 3 packets per frame: up close, for a camera (the web receiver)")]
pub struct Qr {
    #[command(subcommand)]
    cmd: Option<QrCmd>,
    #[command(flatten)]
    enc: Encode,
}

#[derive(Subcommand)]
enum QrCmd {
    /// Encode text (or stdin, byte for byte) as QR codes (the default)
    Encode(Encode),
    /// Decode QR terminal art (any style, colour depth, frames) back to the original bytes
    Decode(Decode),
    /// Replay saved frames in place, at any speed
    Play(Play),
}

#[derive(Args)]
pub struct Encode {
    /// Text to encode (joined with spaces); without it, stdin is read verbatim
    text: Vec<String>,
    /// Error correction: L, M, Q or H
    #[arg(short, long, default_value = "L")]
    level: String,
    /// Quiet zone in modules (default 4)
    #[arg(short, long)]
    quiet: Option<usize>,
    /// Full blocks: two cells per module (larger, very legible)
    #[arg(short = 'b', long)]
    full: bool,
    /// Braille: 2×4 modules per glyph (compact; for terminals, not cameras)
    #[arg(short = 'c', long, conflicts_with = "full")]
    braille: bool,
    /// Swap dark and light
    #[arg(short, long)]
    inverse: bool,
    /// ANSI black-on-white: auto (on a terminal), always or never
    #[arg(long, default_value = "auto")]
    color: String,
    /// auto (one code if it fits, else frames), none, sa (structured append, ≤16 codes) or frames
    #[arg(short, long, default_value = "auto")]
    split: String,
    /// QR version of each frame, 1–40 (bigger = more per frame, harder to scan)
    #[arg(long, default_value_t = 15)]
    size: usize,
    /// Colour depth: 1 = plain QR; 2–4 overlay that many codes in 256 colours (denser, terminal only)
    #[arg(long, default_value_t = 1)]
    depth: usize,
    /// RGB frames: three packets per frame, one per colour channel (truecolour; made for cameras)
    #[arg(long, conflicts_with_all = ["braille", "depth"])]
    rgb: bool,
    /// Frames per second when playing (default 10)
    #[arg(long, conflicts_with = "delay")]
    fps: Option<f64>,
    /// Time per frame when playing instead, e.g. 250ms, 1s
    #[arg(long, value_parser = parse_duration)]
    delay: Option<Duration>,
    /// Frames to write (default when not a terminal: enough to decode plus a quarter; on a terminal: until Ctrl-C)
    #[arg(long)]
    frames: Option<usize>,
}

#[derive(Args)]
pub struct Decode {
    /// File with QR art (default: stdin)
    file: Option<String>,
    /// Print what was decoded to stderr
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Args)]
pub struct Play {
    /// Saved frames (default: stdin)
    file: Option<String>,
    /// Frames per second (default 10)
    #[arg(long, conflicts_with = "delay")]
    fps: Option<f64>,
    /// Time per frame instead, e.g. 250ms
    #[arg(long, value_parser = parse_duration)]
    delay: Option<Duration>,
    /// Cycles through the frames; 0 = until Ctrl-C
    #[arg(long, default_value_t = 0)]
    loops: usize,
}

fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (num, mul) = if let Some(n) = s.strip_suffix("ms") { (n, 0.001) } else if let Some(n) = s.strip_suffix('s') { (n, 1.0) }
        else if let Some(n) = s.strip_suffix('m') { (n, 60.0) } else { (s, 1.0) };
    let v: f64 = num.trim().parse().map_err(|_| format!("invalid duration {s:?} (e.g. 250ms, 1.5s)"))?;
    if !(v * mul).is_finite() || v < 0.0 { return Err(format!("invalid duration {s:?}")); }
    Ok(Duration::from_secs_f64(v * mul))
}

/// --fps / --delay → time per frame (10 fps by default, as on the web page).
fn frame_time(fps: Option<f64>, delay: Option<Duration>) -> Res<Duration> {
    match (fps, delay) {
        (_, Some(d)) => Ok(d),
        (Some(f), _) if !(f > 0.0 && f <= 1000.0) => Err(format!("invalid --fps {f}: want a rate above 0")),
        (f, _) => Ok(Duration::from_secs_f64(1.0 / f.unwrap_or(10.0))),
    }
}

pub fn run(q: Qr) -> Res<u8> {
    match q.cmd {
        Some(QrCmd::Encode(e)) => encode(e),
        Some(QrCmd::Decode(d)) => decode(d),
        Some(QrCmd::Play(p)) => play(p),
        None => encode(q.enc),
    }
}

// ── terminal ──

fn term_size() -> Option<(usize, usize)> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    (unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0).then(|| (ws.ws_col as usize, ws.ws_row as usize))
}

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn on_sigint(_: libc::c_int) { STOP.store(true, Ordering::SeqCst); }

/// Hides the cursor and catches Ctrl-C for the life of the playback; restores both after.
struct Playback;
impl Playback {
    fn start() -> Self {
        STOP.store(false, Ordering::SeqCst);
        unsafe { libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t); }
        print!("\x1b[?25l\x1b[2J");
        Playback
    }
    /// Draws a frame over the previous one (no clear, so no flicker); false once Ctrl-C was pressed.
    fn show(&self, art: &str, footer: &str, delay: Duration) -> bool {
        let mut out = io::stdout().lock();
        let _ = write!(out, "\x1b[H{}\n{footer}\x1b[K\n\x1b[J", art.replace('\n', "\x1b[K\n"));
        let _ = out.flush();
        let end = std::time::Instant::now() + delay;
        while std::time::Instant::now() < end { if STOP.load(Ordering::SeqCst) { return false; } std::thread::sleep(Duration::from_millis(10)); }
        !STOP.load(Ordering::SeqCst)
    }
}
impl Drop for Playback {
    fn drop(&mut self) {
        print!("\x1b[?25h");
        let _ = io::stdout().flush();
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL); }
    }
}

/// Shrinks the layout to fit the terminal unless the user pinned it (-b, -c or -q); warns when it can't.
fn fit(size: usize, style: Style, pinned: bool, reserve: usize, quiet_note: bool, braille_ok: bool) -> Style {
    let Some((cols, rows)) = io::stdout().is_terminal().then(term_size).flatten() else { return style };
    let rows = rows.saturating_sub(reserve);
    let ok = |s: &Style| { let (w, h) = dims(size, s); w <= cols && h <= rows };
    if pinned {
        if !ok(&style) { clip_warning(size, &style, cols, rows); }
        return style;
    }
    for glyphs in if braille_ok { &[Glyphs::Half, Glyphs::Braille][..] } else { &[Glyphs::Half][..] } {
        let glyphs = *glyphs;
        for quiet in [4, 3, 2, 1] {
            let s = Style { glyphs, quiet, ..style };
            if ok(&s) {
                if (s.glyphs, s.quiet) != (style.glyphs, style.quiet) && !quiet_note {
                    eprintln!("sonicast: compacted to {} (quiet zone {quiet}) to fit the terminal; it may scan less reliably",
                              if glyphs == Glyphs::Half { "half blocks" } else { "braille" });
                }
                return s;
            }
        }
    }
    let s = Style { glyphs: if braille_ok { Glyphs::Braille } else { Glyphs::Half }, quiet: 1, ..style };
    clip_warning(size, &s, cols, rows);
    s
}

fn clip_warning(size: usize, s: &Style, cols: usize, rows: usize) {
    let (w, h) = dims(size, s);
    eprintln!("sonicast: the code needs {w}×{h} characters but the terminal has {cols}×{rows}; it will be clipped and may not scan.\n    try: shorter input, -l L, a smaller --size, or a smaller font");
}

fn draw(planes: &[Grid], s: &Style) -> String {
    if planes.len() > 1 { color::render(planes, s.quiet, s.glyphs == Glyphs::Full) } else { render(&planes[0], s) }
}

fn read_input(file: Option<&str>, what: &str) -> Res<Vec<u8>> {
    match file {
        Some(f) if f != "-" => std::fs::read(f).map_err(|e| format!("{f}: {e}")),
        _ => {
            if io::stdin().is_terminal() { return Err(format!("no input: {what}")); }
            let mut b = Vec::new();
            io::stdin().read_to_end(&mut b).map_err(|e| format!("reading stdin: {e}"))?;
            Ok(b)
        }
    }
}

// ── encode ──

fn advice(e: QrError, split: Split, depth: usize, level: Level) -> String {
    let QrError::Capacity { .. } = e else { return e.to_string() };
    let mut tips = Vec::new();
    if split == Split::Plain && depth == 1 { tips.push("--split sa (up to 16 codes)"); }
    if matches!(split, Split::Plain | Split::Sa) { tips.push("--split frames (any size)"); }
    if depth < 4 && split != Split::Sa { tips.push("--depth 4 (4× denser, terminal only)"); }
    if level != Level::L { tips.push("-l L (more room, weaker error correction)"); }
    if tips.is_empty() { e.to_string() } else { format!("{e}\n    try: {}", tips.join(", ")) }
}

fn encode(a: Encode) -> Res<u8> {
    let level = Level::parse(&a.level)?;
    let split = Split::parse(&a.split)?;
    let color = match a.color.trim().to_ascii_lowercase().as_str() {
        "auto" | "" => io::stdout().is_terminal(),
        "always" | "on" | "force" => true,
        "never" | "off" | "none" => false,
        c => return Err(format!("invalid color mode {c:?}: want auto, always or never")),
    };
    if !(1..=4).contains(&a.depth) { return Err(format!("invalid --depth {}: want 1 (plain) or 2-4", a.depth)); }
    if !(1..=40).contains(&a.size) { return Err(format!("invalid --size {}: want a QR version 1-40", a.size)); }
    let delay = frame_time(a.fps, a.delay)?;
    if a.rgb && matches!(split, Split::Plain | Split::Sa) { return Err("--rgb sends fountain frames: use --split auto or frames".into()); }
    let data = if a.text.is_empty() {
        let d = read_input(None, "pass text as arguments or pipe data on stdin")?;
        if d.is_empty() { return Err("no input to encode".into()); }
        d
    } else { a.text.join(" ").into_bytes() };

    let style = Style {
        glyphs: if a.braille { Glyphs::Braille } else if a.full { Glyphs::Full } else { Glyphs::Half },
        quiet: a.quiet.unwrap_or(4), color, inverse: a.inverse,
    };
    let pinned = a.quiet.is_some() || a.full || a.braille;
    let tty = io::stdout().is_terminal();
    if a.rgb { return encode_rgb(&data, level, a.size, style, pinned, tty, delay, a.frames); }

    // on a terminal, frames are an endless fountain: any ≈K of them, from any point, rebuild the data
    if tty && matches!(split, Split::Auto | Split::Frames) {
        let plain = if split == Split::Auto { encode_split(&data, level, Split::Plain, a.size, a.depth, None).ok() } else { None };
        if plain.is_none() {
            let mut tx = Sender::new(&data, level, a.size, a.depth).map_err(|e| e.to_string())?;
            let first = tx.next_symbols();
            let s = fit(first[0].size, style, pinned, 2, false, true);
            let pb = Playback::start();
            let mut frame = first;
            for n in 1.. {
                let footer = format!("frame {n} · any ≈{} rebuild {} bytes · QR v{}-{}{} · Ctrl-C to stop",
                                     tx.needed(), data.len(), tx.version, level, if a.depth > 1 { format!(" ×{}", a.depth) } else { String::new() });
                if !pb.show(&draw(&frame, &s), &footer, delay) || a.frames.is_some_and(|f| n >= f) { break; }
                frame = tx.next_symbols();
            }
            return Ok(0);
        }
    }

    let (symbols, used) = encode_split(&data, level, split, a.size, a.depth, a.frames).map_err(|e| advice(e, split, a.depth, level))?;
    if symbols.len() > 1 {
        eprintln!("sonicast: {} {} written once (output is not a terminal); `sonicast qr decode` rebuilds the data, `sonicast qr play` replays them",
                  symbols.len(), if used == Split::Sa { "structured-append codes" } else { "frames" });
    }
    let s = fit(symbols[0][0].size, style, pinned, 0, false, true);
    let mut out = io::stdout().lock();
    for (i, sym) in symbols.iter().enumerate() {
        if i > 0 { out.write_all(b"\n").map_err(|e| e.to_string())?; }
        if let Err(e) = out.write_all(draw(sym, &s).as_bytes()) {
            if e.kind() == io::ErrorKind::BrokenPipe { break; }   // the reader has what it needs
            return Err(e.to_string());
        }
    }
    let _ = out.flush();
    Ok(0)
}

/// RGB: three fountain packets per frame, one per colour channel; endless on a terminal, else enough frames
/// for a lossless reader plus a quarter.
#[allow(clippy::too_many_arguments)]
fn encode_rgb(data: &[u8], level: Level, size: usize, style: Style, pinned: bool, tty: bool, delay: Duration, frames: Option<usize>) -> Res<u8> {
    let mut tx = Sender::new(data, level, size, 1).map_err(|e| e.to_string())?;
    let needed = tx.needed().div_ceil(3);
    let full = style.glyphs == Glyphs::Full;
    let mut frame = tx.next_rgb();
    if tty {
        let s = fit(frame[0].size, style, pinned, 2, false, false);
        let pb = Playback::start();
        for n in 1.. {
            let footer = format!("frame {n} · any ≈{needed} rebuild {} bytes · QR v{}-{level} RGB · Ctrl-C to stop", data.len(), tx.version);
            if !pb.show(&rgb::render(&frame, s.quiet, full), &footer, delay) || frames.is_some_and(|f| n >= f) { break; }
            frame = tx.next_rgb();
        }
        return Ok(0);
    }
    let n = frames.unwrap_or(needed + needed.div_ceil(4));
    eprintln!("sonicast: {n} RGB frames written once (output is not a terminal); `sonicast qr decode` rebuilds the data, `sonicast qr play` replays them");
    let mut out = io::stdout().lock();
    for i in 0..n {
        if i > 0 { frame = tx.next_rgb(); if out.write_all(b"\n").is_err() { break; } }
        if let Err(e) = out.write_all(rgb::render(&frame, style.quiet, full).as_bytes()) {
            if e.kind() == io::ErrorKind::BrokenPipe { break; }
            return Err(e.to_string());
        }
    }
    let _ = out.flush();
    Ok(0)
}

// ── decode / play ──

fn decode(a: Decode) -> Res<u8> {
    let text = read_input(a.file.as_deref(), "pipe QR art on stdin or pass a file")?;
    let (data, r, bad) = decode_art(&String::from_utf8_lossy(&text))?;
    if a.verbose {
        if r.frames > 0 {
            let (have, want) = (r.col.seen(), r.col.needed);
            eprintln!("sonicast: {} frames read, {have} distinct packets of ≈{want} needed, {} bytes{}", r.frames, data.len(),
                      if bad > 0 { format!(", {bad} unreadable block(s) skipped") } else { String::new() });
        } else if let Some((v, l, m, mode)) = r.last {
            eprintln!("sonicast: {} symbol(s), version {v}, level {l}, mask {m}, {mode}, {} bytes", r.symbols, data.len());
        }
    }
    let mut out = io::stdout().lock();
    out.write_all(&data).map_err(|e| e.to_string())?;
    if io::stdout().is_terminal() && !data.ends_with(b"\n") { let _ = out.write_all(b"\n"); }
    Ok(0)
}

fn play(a: Play) -> Res<u8> {
    let text = read_input(a.file.as_deref(), "pass a saved frames file or pipe it on stdin")?;
    let blocks = split_blocks(&String::from_utf8_lossy(&text));
    if blocks.is_empty() { return Err("no QR frames found in the input".into()); }
    if blocks.len() == 1 || !io::stdout().is_terminal() {
        let mut out = io::stdout().lock();
        for (i, b) in blocks.iter().enumerate() {
            let sep = if i > 0 { "\n" } else { "" };
            if write!(out, "{sep}{b}\n").is_err() { break; }
        }
        return Ok(0);
    }
    let delay = frame_time(a.fps, a.delay)?;
    let pb = Playback::start();
    let n = blocks.len();
    for cycle in 0.. {
        if a.loops > 0 && cycle >= a.loops { break; }
        for (i, b) in blocks.iter().enumerate() {
            if !pb.show(&format!("{b}\n"), &format!("frame {}/{n} · Ctrl-C to stop", i + 1), delay) { return Ok(0); }
        }
    }
    Ok(0)
}
