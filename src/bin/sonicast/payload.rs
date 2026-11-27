//! Payload format shared with the web page (www/index.html), byte for byte:
//!   tar[.zst] with optional `.sonicast-text` and a `.sonicast-manifest` JSON of SHA-256s,
//!   optionally wrapped as "SCK1" | salt[16] | iv[12] | AES-256-GCM(ciphertext+tag), AAD = "SCK1",
//!   key = PBKDF2-HMAC-SHA256(passphrase, salt, 200 000 rounds).

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use sha2::{Digest, Sha256};
use sonicast::tar::{unpack, TarWriter};

pub const TEXT_ENTRY: &str = ".sonicast-text";
pub const MANIFEST: &str = ".sonicast-manifest";
const MAGIC: &[u8; 4] = b"SCK1";
const ROUNDS: u32 = 200_000;

pub struct Entry { pub name: String, pub data: Vec<u8>, pub mtime: u64 }

pub fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}
/// First 16 hex digits in groups of 4: what the page shows for eyeballing.
pub fn short(h: &str) -> String {
    h.as_bytes()[..16].chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" ")
}

pub struct Packed { pub bytes: Vec<u8>, pub hash: String, pub items: Vec<(String, usize, String)> }

/// Entries → tar(.zst) with the manifest appended; `hash` is the transfer hash (before encryption).
pub fn pack(entries: &[Entry], compress: bool) -> Packed {
    let items: Vec<(String, usize, String)> = entries.iter().map(|e| (e.name.clone(), e.data.len(), sha256_hex(&e.data))).collect();
    let manifest = serde_json::json!({
        "v": 1,
        "files": items.iter().map(|(n, s, h)| serde_json::json!({ "name": n, "size": s, "sha256": h })).collect::<Vec<_>>(),
    }).to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut t = TarWriter::new();
    for e in entries { t.add(&e.name, &e.data, e.mtime); }
    t.add(MANIFEST, manifest.as_bytes(), now);
    let bytes = if compress { t.finish_zstd() } else { t.finish() };
    Packed { hash: sha256_hex(&bytes), bytes, items }
}

pub fn is_locked(b: &[u8]) -> bool { b.len() > 32 && &b[..4] == MAGIC }

fn cipher(pass: &str, salt: &[u8]) -> Aes256Gcm {
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(pass.as_bytes(), salt, ROUNDS, &mut key);
    Aes256Gcm::new(&key.into())
}

pub fn lock(data: &[u8], pass: &str) -> Vec<u8> {
    let mut salt_iv = [0u8; 28];
    getrandom::fill(&mut salt_iv).expect("OS random generator unavailable");
    let (salt, iv) = salt_iv.split_at(16);
    let ct = cipher(pass, salt).encrypt(Nonce::from_slice(iv), Payload { msg: data, aad: MAGIC }).expect("encrypt");
    [&MAGIC[..], salt, iv, &ct].concat()
}

/// None = wrong key (or corrupted data: GCM can't tell them apart).
pub fn unlock(b: &[u8], pass: &str) -> Option<Vec<u8>> {
    cipher(pass, &b[4..20]).decrypt(Nonce::from_slice(&b[20..32]), Payload { msg: &b[32..], aad: MAGIC }).ok()
}

pub struct Item { pub name: String, pub data: Vec<u8>, pub sha256: String, pub verified: Option<bool> }
pub struct Opened { pub hash: String, pub text: Option<Item>, pub files: Vec<Item>, pub has_manifest: bool }

/// Decrypted payload → items, each re-hashed and checked against the sender's manifest.
pub fn open(bytes: &[u8]) -> Opened {
    let hash = sha256_hex(bytes);
    let mut all = unpack(bytes);
    let manifest = all.iter().position(|(n, _)| n == MANIFEST).map(|i| all.remove(i).1);
    let expect: Option<Vec<(String, String)>> = manifest.and_then(|m| {
        let v: serde_json::Value = serde_json::from_slice(&m).ok()?;
        Some(v["files"].as_array()?.iter()
            .filter_map(|f| Some((f["name"].as_str()?.to_owned(), f["sha256"].as_str()?.to_owned()))).collect())
    });
    let (mut text, mut files) = (None, Vec::new());
    for (name, data) in all {
        let sha256 = sha256_hex(&data);
        let verified = expect.as_ref().map(|e| e.iter().any(|(n, h)| *n == name && *h == sha256));
        let item = Item { name, data, sha256, verified };
        if item.name == TEXT_ENTRY { text = Some(item) } else { files.push(item) }
    }
    Opened { hash, text, files, has_manifest: expect.is_some() }
}
