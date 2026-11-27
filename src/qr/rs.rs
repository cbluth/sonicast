//! Reed–Solomon over GF(256), polynomial 0x11D, generator α = 2, first root α⁰ (the QR convention).
//! Codewords are highest-order coefficient first. Corrects up to ⌊ec/2⌋ byte errors per block.

const fn tables() -> ([u8; 512], [u8; 256]) {
    let (mut exp, mut log) = ([0u8; 512], [0u8; 256]);
    let (mut x, mut i) = (1u16, 0);
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 { x ^= 0x11D; }
        i += 1;
    }
    while i < 512 { exp[i] = exp[i - 255]; i += 1; }
    (exp, log)
}
const TABLES: ([u8; 512], [u8; 256]) = tables();
const EXP: [u8; 512] = TABLES.0;
const LOG: [u8; 256] = TABLES.1;

#[inline] pub fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 { 0 } else { EXP[LOG[a as usize] as usize + LOG[b as usize] as usize] }
}
#[inline] fn div(a: u8, b: u8) -> u8 {
    if a == 0 { 0 } else { EXP[(LOG[a as usize] as usize + 255 - LOG[b as usize] as usize) % 255] }
}
/// α^i for any i ≥ 0.
#[inline] fn alpha(i: usize) -> u8 { EXP[i % 255] }

/// ∏ (x − αⁱ) for i in 0..ec, highest coefficient first (length ec + 1, leading 1).
pub fn generator(ec: usize) -> Vec<u8> {
    let mut g = vec![1u8];
    for i in 0..ec {
        let r = alpha(i);
        let mut n = vec![0u8; g.len() + 1];
        for (j, &c) in g.iter().enumerate() {
            n[j] ^= c;                 // c·x
            n[j + 1] ^= mul(c, r);     // c·αⁱ
        }
        g = n;
    }
    g
}

/// The `ec` check bytes for `data`: the remainder of data(x)·x^ec ÷ g(x).
pub fn encode(data: &[u8], ec: usize) -> Vec<u8> {
    let g = generator(ec);
    let mut rem = vec![0u8; ec];
    for &d in data {
        let f = d ^ rem[0];
        rem.rotate_left(1);
        rem[ec - 1] = 0;
        if f != 0 { for j in 0..ec { rem[j] ^= mul(g[j + 1], f); } }
    }
    rem
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RsError { TooMany, Uncorrectable }

impl std::fmt::Display for RsError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self { RsError::TooMany => "too many errors to correct", RsError::Uncorrectable => "uncorrectable codeword" })
    }
}

fn syndromes(buf: &[u8], ec: usize) -> Vec<u8> {
    (0..ec).map(|i| { let a = alpha(i); buf.iter().fold(0u8, |s, &b| mul(s, a) ^ b) }).collect()
}

/// Corrects `buf` (data followed by `ec` check bytes) in place; returns the number of bytes fixed.
pub fn correct(buf: &mut [u8], ec: usize) -> Result<usize, RsError> {
    let s = syndromes(buf, ec);
    if s.iter().all(|&x| x == 0) { return Ok(0); }

    // Berlekamp–Massey → error locator Λ (ascending, Λ₀ = 1)
    let (mut lam, mut b) = (vec![1u8], vec![1u8]);
    let (mut l, mut m, mut bb) = (0usize, 1usize, 1u8);
    for n in 0..ec {
        let mut d = s[n];
        for i in 1..=l.min(lam.len() - 1) { d ^= mul(lam[i], s[n - i]); }
        if d == 0 { m += 1; continue; }
        let coef = div(d, bb);
        let t = lam.clone();
        if lam.len() < b.len() + m { lam.resize(b.len() + m, 0); }
        for (i, &bi) in b.iter().enumerate() { lam[i + m] ^= mul(coef, bi); }
        if 2 * l <= n { l = n + 1 - l; b = t; bb = d; m = 1; } else { m += 1; }
    }
    while lam.len() > 1 && *lam.last().unwrap() == 0 { lam.pop(); }
    let deg = lam.len() - 1;
    if deg == 0 || deg > ec / 2 { return Err(RsError::TooMany); }

    // Chien search: position p (coefficient of x^p, i.e. buf[len-1-p]) is an error if Λ(α^-p) = 0
    let n = buf.len();
    let eval = |poly: &[u8], x: u8| poly.iter().rev().fold(0u8, |acc, &c| mul(acc, x) ^ c);
    let roots: Vec<usize> = (0..n).filter(|&p| eval(&lam, alpha(255 - p % 255)) == 0).collect();
    if roots.len() != deg { return Err(RsError::TooMany); }

    // Forney: Ω = S·Λ mod x^ec; e = X·Ω(X⁻¹)/Λ'(X⁻¹)
    let mut omega = vec![0u8; ec];
    for (i, &si) in s.iter().enumerate() {
        for (j, &lj) in lam.iter().enumerate() { if i + j < ec { omega[i + j] ^= mul(si, lj); } }
    }
    let dlam: Vec<u8> = (1..lam.len()).map(|i| if i % 2 == 1 { lam[i] } else { 0 }).collect();
    for &p in &roots {
        let (x, xinv) = (alpha(p), alpha(255 - p % 255));
        let den = eval(&dlam, xinv);
        if den == 0 { return Err(RsError::Uncorrectable); }
        buf[n - 1 - p] ^= mul(x, div(eval(&omega, xinv), den));
    }
    if syndromes(buf, ec).iter().any(|&x| x != 0) { return Err(RsError::Uncorrectable); }
    Ok(deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xs(seed: &mut u32) -> u32 { *seed ^= *seed << 13; *seed ^= *seed >> 17; *seed ^= *seed << 5; *seed }

    #[test]
    fn vectors() {   // spec §16.1
        let d = [0x40, 0x56, 0x86, 0x56, 0xc6, 0xc6, 0xf0, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec, 0x11, 0xec];
        assert_eq!(encode(&d, 10), [0x16, 0x4f, 0xdf, 0xd4, 0x8c, 0x11, 0xd1, 0x5c, 0x2f, 0xb7]);
        let d = [0x20, 0x5b, 0x0b, 0x78, 0xd1, 0x72, 0xdc, 0x4d, 0x43, 0x40, 0xec, 0x11, 0xec];
        assert_eq!(encode(&d, 13), [0xa8, 0x48, 0x16, 0x52, 0xd9, 0x36, 0x9c, 0x00, 0x2e, 0x0f, 0xb4, 0x7a, 0x10]);
    }

    #[test]
    fn corrects_up_to_half_ec_and_rejects_beyond() {
        let mut seed = 7u32;
        for &(k, ec) in &[(19usize, 7usize), (16, 10), (116, 30), (24, 22)] {
            for trial in 0..60 {
                let data: Vec<u8> = (0..k).map(|_| xs(&mut seed) as u8).collect();
                let mut cw = data.clone();
                cw.extend(encode(&data, ec));
                let clean = cw.clone();
                let nerr = if trial % 3 == 0 { ec / 2 + 1 } else { 1 + xs(&mut seed) as usize % (ec / 2) };
                let mut pos: Vec<usize> = (0..cw.len()).collect();
                for i in 0..nerr { let j = i + xs(&mut seed) as usize % (cw.len() - i); pos.swap(i, j); }
                for &p in &pos[..nerr] { cw[p] ^= 1 + (xs(&mut seed) % 255) as u8; }
                match correct(&mut cw, ec) {
                    // beyond ⌊ec/2⌋ a decoder may land on a different codeword: never the original
                    Ok(_) if nerr > ec / 2 => assert_ne!(cw, clean),
                    Ok(n) => { assert_eq!(n, nerr); assert_eq!(cw, clean); }
                    Err(_) => assert!(nerr > ec / 2, "failed on {nerr} ≤ {} errors", ec / 2),
                }
            }
        }
    }
}
