# sonicast

Send files and text over sound and/or QR codes — browser to browser, terminal to terminal, or between the two. A Rust → WebAssembly modem: tar(.zst) → optional AES-GCM → RaptorQ fountain → LDPC → QAM-OFDM, plus a visual channel of fountain packets in QR frames. Receivers can join any time and miss stretches; any ≈K packets rebuild the payload, from the mic, the camera or both.

## Run

```sh
rustup target add wasm32-unknown-unknown
make serve-https    # prints the https:// URL to open on each device
```

Phones need HTTPS for the mic and camera (accept the self-signed cert once). `make serve` is fine for localhost only.

1. **Send as** Sound and/or QR frames; **Receive with** Microphone and/or Camera. Each toggle opens its own options.
2. **Receive:** Calibrate. **Send:** Test (the audio test signal and/or QR test frames; pick a generated test file, 512 B–10 MB, to measure throughput).
3. Compare profiles in the receiver's table (and the camera panel's read rate and KB/s), tick the best, pick files, **Send**. Receiver: **Listen**.
4. Results are logged in **History** (with link type, notes and camera stats) and export as CSV/JSON.

Works on phones too (responsive layout).

## Features

- **Files, folders and text.** Pick files or whole folders, and/or type or paste text; the receiver saves the files and shows the text.
- **SHA-256 verification.** The sender adds a manifest (`.sonicast-manifest`) with the SHA-256 of every item. The receiver re-hashes everything and marks each item as matching or not. Both sides show a short *transfer hash* (`xxxx xxxx xxxx xxxx`) of the whole payload so you can compare by eye.
- **Encryption (optional).** Tick *Encrypt* and set a secret key; the receiver ticks *Encrypted* and enters the same key. AES-256-GCM, key from PBKDF2-HMAC-SHA256 (200 000 rounds, random salt). A wrong key fails cleanly instead of producing garbage.
- **Compression (optional).** zstd by default; turn it off for jpg, mp4, zip and other already-compressed files.
- **Join any time.** RaptorQ fountain coding: the sender loops, receivers can start late or miss stretches, and any ≈K packets rebuild the payload.
- **Visual channel (QR).** The same fountain packets as `SC1:` + base45 QR frames on a canvas or in the terminal; the receiver's camera reads them with a built-in scanner (no third-party code) and feeds the same decoder as the mic, so sound and QR add up. **RGB** mode puts three independent codes in the colour channels (3× per frame, best up close). Defaults: black and white, version 15, level L, 10 fps, quiet zone 4.

Payload format (identical in the page and the CLI): `tar[.zst]` with optional `.sonicast-text` and `.sonicast-manifest` entries, optionally wrapped as `"SCK1" | salt[16] | iv[12] | AES-GCM(ciphertext+tag)`.

## CLI

```sh
make cli        # target/release/sonicast   (or: cargo install --path . --features cli)
```

Interoperates with the web page. Plays and records through PipeWire (`pw-cat`), ALSA (`aplay`/`arecord`), SoX (`play`/`rec`) or VLC (`cvlc`), whichever is installed first; pick one with `--audio` and a device with `--device`.

```sh
sonicast send report.pdf photos/ -t 'hello'          # loops until Ctrl-C
echo secret | sonicast send -t - --encrypt -p robust,air16
sonicast recv -o inbox/                              # saves files, prints text to stdout
sonicast test -p cable                               # other side: sonicast recv --calibrate
sonicast profiles
```

- `send`: `-p` profiles (comma-separated), `-v` volume (cables ≈ 0.02–0.1), `--no-compress`, `-e/--encrypt` (key from `--key`, `$SONICAST_KEY` or a prompt), `--passes N` / `--duration S` to stop on its own.
- `recv`: `-o` output folder, `--timeout S`, `--force` to overwrite (otherwise any existing name stops the receive and nothing is saved; hidden names like `.ssh/…` are flagged), `--calibrate` for per-profile stats and a recommendation. Prints both hash lists and exits 2 if any item fails verification. Sender-supplied names can't escape the output folder.
- `--wav FILE` or `--raw` (48 kHz mono s16le on stdout/stdin) instead of a sound card, e.g. `sonicast send x --raw | sonicast recv --raw`.

QR codes in the terminal, with the web page's options (`-l`, `--size`, `--fps`, `-q`, `--rgb`) plus terminal-only ones (`-b` full blocks, `-c` braille, `--depth 2-4` 256-colour planes, `-s sa` structured append):

```sh
sonicast qr https://example.com          # one code
sonicast qr < photo.jpg                  # fountain frames playing in place; point the web receiver's camera at it
sonicast qr --rgb --size 18 < photo.jpg  # RGB: 3 packets per frame
sonicast qr < photo.jpg > frames.txt     # not a terminal: frames written once
sonicast qr decode frames.txt > photo.jpg
tar c dir | sonicast qr | sonicast qr decode | tar x
```

## Profiles

| Profile  | Modulation | Band         | Rate      | For                        |
|----------|------------|--------------|-----------|----------------------------|
| robust   | QPSK r½    | 0.7–8 kHz    | 3.9 kbps  | weak links, fallback       |
| air      | QPSK r⅔    | 0.7–15 kHz   | 10.8 kbps | speakers                   |
| air16    | 16-QAM r⅔  | 0.7–15 kHz   | 21.7 kbps | speakers, quiet room       |
| room16   | 16-QAM r⅔  | 0.7–15 kHz   | 18.3 kbps | reverberant rooms (21 ms guard) |
| fast     | 16-QAM r⅘  | 0.4–19 kHz   | 32.5 kbps | good speakers, close range |
| cable    | 64-QAM r⅘  | 0.2–21.5 kHz | 55.8 kbps | audio cable                |
| narrow16 | 16-QAM r⅔  | 0.3–7.3 kHz  | 10.8 kbps | voice-grade inputs (USB-C adapters, headset jacks) |
| narrow64 | 64-QAM r⅘  | 0.3–7.3 kHz  | 19.5 kbps | voice-grade inputs, cable  |

Ticked profiles alternate frame by frame; each frame names its profile, so receivers need no settings. The receiver tracks clock offset (±1000 ppm) and level changes (AGC).

## Test

```sh
make test       # Rust tests, the CLI end to end (WAV files, pipes, QR art), and the built wasm driven from Node
make test-cli   # just the CLI
make margins    # per-profile SNR / clock-offset margins
cargo run --release --example impair   # % decoded under clipping, AGC, echo, reverb, clock offset
```

Status: passes simulated channels; over-the-air testing in progress.
