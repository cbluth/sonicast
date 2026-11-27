//! High-throughput, broadcast-only data over audio. One .wasm, three roles:
//!   packer      (main thread)  folder → tar.zst
//!   transmitter (Worker)       RaptorQ → CRC → LDPC → QAM-OFDM PCM, pulled by a player worklet
//!   receiver    (Worker)       mic → resample → sync → channel est → soft LDPC → RaptorQ → unpack
//! Plain C-ABI exports, no wasm-bindgen.

pub mod dsp;
pub mod fec;
pub mod ofdm;
pub mod link;
pub mod tar;
pub mod qr;
pub mod ffi;
