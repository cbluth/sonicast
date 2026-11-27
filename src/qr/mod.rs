//! QR codes: codec, terminal art, colour depth, image scanner, and sonicast's fountain frames.
//! No third-party code; built into both the CLI and the .wasm.

pub mod rs;
pub mod code;
pub mod term;
pub mod color;
pub mod rgb;
pub mod scan;
pub mod frames;
