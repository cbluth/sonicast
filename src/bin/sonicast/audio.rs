//! Audio I/O without native deps: 48 kHz mono s16le PCM piped through whatever is installed
//! (PipeWire `pw-cat`, ALSA `aplay`/`arecord`, SoX `play`/`rec`, or VLC `cvlc`), or WAV / raw files.

use sonicast::dsp::Resampler;
use sonicast::ofdm::SR;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

#[derive(Clone, Copy, Debug)]
pub enum Backend { Pw, Alsa, Sox, Vlc }

fn on_path(cmd: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

pub fn backend(choice: Option<&str>) -> io::Result<Backend> {
    let b = match choice {
        Some("pw" | "pipewire") => Backend::Pw,
        Some("alsa") => Backend::Alsa,
        Some("sox") => Backend::Sox,
        Some("vlc" | "cvlc") => Backend::Vlc,
        Some(other) => return Err(io::Error::other(format!("unknown --audio {other:?} (pw, alsa, sox, vlc)"))),
        None if on_path("pw-cat") => Backend::Pw,
        None if on_path("aplay") && on_path("arecord") => Backend::Alsa,
        None if on_path("play") && on_path("rec") => Backend::Sox,
        None if on_path("cvlc") => Backend::Vlc,
        None => return Err(io::Error::other(
            "no audio tool found: install PipeWire (pw-cat), alsa-utils (aplay/arecord), SoX (play/rec) or VLC (cvlc), or use --wav / --raw")),
    };
    Ok(b)
}

fn command(b: Backend, record: bool, device: Option<&str>) -> Command {
    let mut c;
    match b {
        Backend::Pw => {
            c = Command::new("pw-cat");
            c.args([if record { "--record" } else { "--playback" }, "--raw", "--format", "s16", "--rate", "48000", "--channels", "1"]);
            if let Some(d) = device { c.args(["--target", d]); }
        }
        Backend::Alsa => {
            c = Command::new(if record { "arecord" } else { "aplay" });
            c.args(["-q", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "1"]);
            if let Some(d) = device { c.args(["-D", d]); }
        }
        Backend::Sox => {
            c = Command::new(if record { "rec" } else { "play" });
            c.args(["-q", "-t", "raw", "-r", "48000", "-e", "signed", "-b", "16", "-c", "1"]);
            if let Some(d) = device { c.env("AUDIODEV", d); }
        }
        Backend::Vlc => {
            c = Command::new("cvlc");
            c.args(["-q", "-I", "dummy"]);
            if record {
                // capture MRL: --device (e.g. alsa://hw:1, pulse://<source>), else the default PulseAudio/PipeWire source
                let mrl = device.map_or(if cfg!(target_os = "macos") { "avcapture://" } else { "pulse://" }.to_owned(), str::to_owned);
                c.args([mrl.as_str(), "--sout", "#transcode{acodec=s16l,channels=1,samplerate=48000}:std{access=file,mux=raw,dst=-}"]);
                return c;
            }
            c.args(["--play-and-exit", "--demux", "rawaud", "--rawaud-channels", "1", "--rawaud-samplerate", "48000", "--rawaud-fourcc", "s16l"]);
        }
    }
    c.arg("-");
    c
}

fn spawn(mut c: Command) -> io::Result<Child> {
    let name = c.get_program().to_string_lossy().into_owned();
    c.spawn().map_err(|e| io::Error::other(format!("couldn't start {name}: {e}")))
}

// ── output ──

pub enum Sink {
    Player(Child, BufWriter<ChildStdin>),
    Wav(hound::WavWriter<BufWriter<std::fs::File>>),
    Raw(BufWriter<io::Stdout>),
}

impl Sink {
    pub fn player(b: Backend, device: Option<&str>) -> io::Result<Self> {
        let mut c = command(b, false, device);
        c.stdin(Stdio::piped());
        let mut child = spawn(c)?;
        let stdin = BufWriter::new(child.stdin.take().unwrap());
        Ok(Sink::Player(child, stdin))
    }
    pub fn wav(path: &str) -> io::Result<Self> {
        let spec = hound::WavSpec { channels: 1, sample_rate: SR as u32, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        hound::WavWriter::create(path, spec).map(Sink::Wav).map_err(io::Error::other)
    }
    pub fn raw() -> Self { Sink::Raw(BufWriter::new(io::stdout())) }

    pub fn write(&mut self, x: &[f32], gain: f32) -> io::Result<()> {
        let s16 = x.iter().map(|v| (v * gain * 32767.0).round().clamp(-32768.0, 32767.0) as i16);
        match self {
            Sink::Player(_, w) => { for s in s16 { w.write_all(&s.to_le_bytes())?; } Ok(()) }
            Sink::Raw(w) => { for s in s16 { w.write_all(&s.to_le_bytes())?; } Ok(()) }
            Sink::Wav(w) => { for s in s16 { w.write_sample(s).map_err(io::Error::other)?; } Ok(()) }
        }
    }
    pub fn finish(self) -> io::Result<()> {
        match self {
            Sink::Player(mut child, mut w) => {
                let flushed = w.flush();
                drop(w);
                let st = child.wait()?;
                if !st.success() { return Err(io::Error::other(format!("audio player exited ({st}); see its message above"))); }
                flushed
            }
            Sink::Raw(mut w) => w.flush(),
            Sink::Wav(w) => w.finalize().map_err(io::Error::other),
        }
    }
}

// ── input ──

pub enum Source {
    Recorder(Child, BufReader<ChildStdout>),
    Wav(Vec<f32>, usize),
    Raw(BufReader<io::Stdin>),
}

impl Source {
    pub fn recorder(b: Backend, device: Option<&str>) -> io::Result<Self> {
        let mut c = command(b, true, device);
        c.stdout(Stdio::piped());
        let mut child = spawn(c)?;
        let out = BufReader::new(child.stdout.take().unwrap());
        Ok(Source::Recorder(child, out))
    }
    /// Any WAV (int or float, any rate, first channel), resampled to 48 kHz.
    pub fn wav(path: &str) -> io::Result<Self> {
        let mut r = hound::WavReader::open(path).map_err(io::Error::other)?;
        let spec = r.spec();
        let ch = spec.channels as usize;
        let all: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>().map_err(io::Error::other)?,
            hound::SampleFormat::Int => {
                let scale = 1.0 / (1u32 << (spec.bits_per_sample - 1)) as f32;
                r.samples::<i32>().map(|s| s.map(|v| v as f32 * scale)).collect::<Result<_, _>>().map_err(io::Error::other)?
            }
        };
        let mono: Vec<f32> = all.chunks(ch).map(|f| f[0]).collect();
        let x = if spec.sample_rate as f32 == SR { mono } else {
            let mut o = Vec::new();
            Resampler::new(spec.sample_rate as f32, SR).process(&mono, &mut o);
            o
        };
        Ok(Source::Wav(x, 0))
    }
    pub fn raw() -> Self { Source::Raw(BufReader::new(io::stdin())) }

    /// Fills `out` with up to `n` samples; returns false at end of input.
    /// A recorder that quits on its own is an error (bad device, missing permission, …).
    pub fn read(&mut self, n: usize, out: &mut Vec<f32>) -> io::Result<bool> {
        let more = self.read_inner(n, out)?;
        if let (false, Source::Recorder(child, _)) = (more, &mut *self) {
            let st = child.wait()?;
            return Err(io::Error::other(format!("audio recorder exited ({st}); see its message above")));
        }
        Ok(more)
    }
    fn read_inner(&mut self, n: usize, out: &mut Vec<f32>) -> io::Result<bool> {
        out.clear();
        let mut pcm = |r: &mut dyn Read| -> io::Result<bool> {
            let mut buf = vec![0u8; n * 2];
            let mut got = 0;
            while got < buf.len() {
                match r.read(&mut buf[got..])? { 0 => break, k => got += k }
            }
            out.extend(buf[..got & !1].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0));
            Ok(got > 0)
        };
        match self {
            Source::Recorder(_, r) => pcm(r),
            Source::Raw(r) => pcm(r),
            Source::Wav(x, pos) => {
                let end = (*pos + n).min(x.len());
                out.extend_from_slice(&x[*pos..end]);
                *pos = end;
                Ok(!out.is_empty())
            }
        }
    }
    pub fn stop(self) {
        if let Source::Recorder(mut child, _) = self { let _ = child.kill(); let _ = child.wait(); }
    }
}
