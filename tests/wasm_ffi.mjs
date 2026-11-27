// Drives www/sonicast.wasm exactly as index.html does: pack → tx_render → rx_push → unpack.
// Run: node tests/wasm_ffi.mjs  (after building and copying the wasm into www/)
import { readFileSync } from 'node:fs';
const m = await WebAssembly.compile(readFileSync(new URL('../www/sonicast.wasm', import.meta.url)));
if (WebAssembly.Module.imports(m).length) throw new Error('unexpected wasm imports');
const w = (await WebAssembly.instantiate(m, {})).exports;
const enc = new TextEncoder(), dec = new TextDecoder();
const put = bytes => { const p = w.alloc(bytes.length); new Uint8Array(w.memory.buffer, p, bytes.length).set(bytes); return p; };

const files = { 'notes/a.txt': enc.encode('hello over the air'), 'b.bin': (() => { let x = 2463534242; return Uint8Array.from({ length: 30000 }, () => (x ^= x << 13, x ^= x >>> 17, x ^= x << 5, x & 255)); })() };
const tw = w.pack_new();
for (const [name, data] of Object.entries(files)) {
  const n = enc.encode(name), pp = put(n), dp = put(data);
  w.pack_add(tw, pp, n.length, dp, data.length, 0);
  w.dealloc(pp, n.length); w.dealloc(dp, data.length);
}
const b = w.pack_finish(tw);
const msg = new Uint8Array(w.memory.buffer, w.buf_ptr(b), w.buf_len(b)).slice();
w.buf_free(b);

let failures = 0;
for (const [label, mask, rate] of [['fast+robust @48k', 0b01001, 48000], ['air16 @44.1k', 0b00100, 44100]]) {
  const mp = put(msg), tx = w.tx_new(mp, msg.length, mask, 0); w.dealloc(mp, msg.length);
  const rx = w.rx_new(rate);
  const CH = 4800, tb = w.alloc(CH * 4);
  // crude linear resample 48k → rate, to imitate a mic running at another rate
  const ratio = 48000 / rate; let phase = 0, prev = 0, secs = 0, done = false;
  const out = new Float32Array(Math.ceil(CH / ratio) + 2), rb = w.alloc(out.length * 4);
  while (!done && secs < 90) {
    w.tx_render(tx, tb, CH);
    const pcm = new Float32Array(w.memory.buffer, tb, CH);
    let n = 0;
    for (; phase < CH; phase += ratio) { const i = Math.floor(phase), f = phase - i; out[n++] = (i ? pcm[i - 1] : prev) * (1 - f) + pcm[i] * f; }
    phase -= CH; prev = pcm[CH - 1];
    new Float32Array(w.memory.buffer, rb, n).set(out.subarray(0, n));
    done = w.rx_push(rx, rb, n) === 1;
    secs += CH / 48000;
  }
  const rec = w.rx_recommend(rx), snr = new Float32Array(w.memory.buffer, w.rx_snr(rx), 64);
  if (!done) { console.log(`FAIL ${label}: not recovered in 90 s (seen ${w.rx_seen(rx)}/${w.rx_needed(rx)})`); failures++; continue; }
  const u = w.unpack(w.rx_result_ptr(rx), w.rx_result_len(rx)), got = {};
  for (let i = 0; i < w.unpack_count(u); i++)
    got[dec.decode(new Uint8Array(w.memory.buffer, w.unpack_name_ptr(u, i), w.unpack_name_len(u, i)))] =
      new Uint8Array(w.memory.buffer, w.unpack_data_ptr(u, i), w.unpack_data_len(u, i)).slice();
  w.unpack_free(u);
  const ok = Object.entries(files).every(([k, v]) => got[k] && got[k].length === v.length && got[k].every((x, i) => x === v[i]));
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${label}: ${secs.toFixed(1)} s of audio, ${(msg.length / 1024).toFixed(1)} KiB payload, rate ${(w.tx_rate(mask) * 8 / 1000).toFixed(1)} kbps, recommend ${rec}, snr[10] ${snr[10].toFixed(0)} dB`);
  if (!ok) failures++;
  w.rx_free(rx); w.tx_free(tx);
}
// QR frames as the page draws them (RGB with 3 packets per frame, then black and white) → camera scanner →
// receiver. One scanner for both, as when a sender switches mode: black and white must not read 3× over.
const sc = w.qrs_new();
for (const [label, planes] of [['QR RGB', 3], ['QR black and white', 1]]) {
  const mp = put(msg), tx = w.qrtx_new(mp, msg.length, 1, 12, 0, 0, planes); w.dealloc(mp, msg.length);
  const rx = w.rx_new(48000), PX = 4, Q = 4;
  let frames = 0, packets = 0, done = false, img = 0, cap = 0;
  while (!done && frames < 400) {
    const ptr = w.qrtx_next(tx), n = w.qrtx_size(tx), d = (n + 2 * Q) * PX;
    const mods = new Uint8Array(w.memory.buffer, ptr, n * n).slice();
    if (d * d * 4 > cap) { if (cap) w.dealloc(img, cap); cap = d * d * 4; img = w.alloc(cap); }
    const px = new Uint8Array(w.memory.buffer, img, d * d * 4);
    px.fill(255);
    for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) {
      const m = mods[y * n + x]; if (!m) continue;
      for (let dy = 0; dy < PX; dy++) for (let dx = 0; dx < PX; dx++) {
        const i = (((y + Q) * PX + dy) * d + (x + Q) * PX + dx) * 4;
        px[i] = m & 1 ? 0 : 255; px[i + 1] = m & 2 ? 0 : 255; px[i + 2] = m & 4 ? 0 : 255;
      }
    }
    frames++;
    if (w.qrs_scan(sc, img, d, d) !== 2) continue;
    for (let i = 0; i < w.qrs_count(sc) && !done; i++) {
      const len = w.qrs_len(sc, i), pp = w.alloc(len);
      new Uint8Array(w.memory.buffer, pp, len).set(new Uint8Array(w.memory.buffer, w.qrs_ptr(sc, i), len));
      packets += w.rx_feed_packet(rx, pp, len); w.dealloc(pp, len);
      done = w.rx_done(rx) === 1;
    }
  }
  const got = done && new Uint8Array(w.memory.buffer, w.rx_result_ptr(rx), w.rx_result_len(rx));
  const ok = done && got.length === msg.length && got.every((x, i) => x === msg[i]) && packets <= frames * planes;
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${label}: ${frames} frames (≈${w.qrtx_needed(tx)} needed), ${packets} packets, v${w.qrtx_version(tx)}`);
  if (!ok) failures++;
  w.rx_free(rx); w.qrtx_free(tx);
}
w.qrs_free(sc);
process.exit(failures ? 1 : 0);
