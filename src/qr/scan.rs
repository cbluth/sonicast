//! Image → QR symbol: adaptive threshold, finder-pattern search (1:1:3:1:1 runs, cross-checked vertically
//! and diagonally), corner choice, perspective sampling with the bottom-right alignment pattern as the
//! fourth anchor. Handles rotation, mild perspective, uneven light and some noise.

use super::code::{alignment_coords, decode, Decoded, Grid};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanError { pub not_found: bool, pub msg: String }
impl std::fmt::Display for ScanError { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str(&self.msg) } }
fn not_found(detail: &str) -> ScanError { ScanError { not_found: true, msg: format!("no QR code found ({detail})") } }

/// RGBA (canvas ImageData layout) → luma.
pub fn luma_rgba(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).map(|p| ((299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32) / 1000) as u8).collect()
}

struct Bitmap { w: usize, h: usize, d: Vec<bool> }
impl Bitmap {
    #[inline] fn at(&self, x: i64, y: i64) -> bool {
        x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h && self.d[y as usize * self.w + x as usize]
    }
}

/// Bradley–Roth at 85% over a window of min(w,h)/8, then a despeckle pass (a dark pixel with ≤ 1 dark
/// neighbour turns light, a light one with ≥ 7 turns dark). Flat loops: this is most of a scan's time.
fn binarize(y: &[u8], w: usize, h: usize) -> Bitmap {
    let ww = w + 1;
    let mut ii = vec![0u32; ww * (h + 1)];     // ≤ 255·w·h fits u32 for any camera frame
    for r in 0..h {
        let mut row = 0u32;
        let (above, here) = ii.split_at_mut((r + 1) * ww);
        let above = &above[r * ww..];
        for c in 0..w { row += y[r * w + c] as u32; here[c + 1] = above[c + 1] + row; }
    }
    let half = (w.min(h) / 8).max(16) / 2;
    // padded by one pixel on every side so the despeckle needs no bounds checks
    let pw = w + 2;
    let mut pad = vec![0u8; pw * (h + 2)];
    for r in 0..h {
        let (y0, y1) = (r.saturating_sub(half), (r + half + 1).min(h));
        let (top, bot) = (&ii[y0 * ww..(y0 + 1) * ww], &ii[y1 * ww..(y1 + 1) * ww]);
        let dy = (y1 - y0) as u64;
        let out = &mut pad[(r + 1) * pw + 1..(r + 1) * pw + 1 + w];
        let src = &y[r * w..(r + 1) * w];
        for c in 0..w {
            let (x0, x1) = (c.saturating_sub(half), (c + half + 1).min(w));
            let sum = bot[x1].wrapping_sub(bot[x0]).wrapping_sub(top[x1]).wrapping_add(top[x0]) as u64;
            out[c] = ((src[c] as u64) * (x1 - x0) as u64 * dy * 100 < sum * 85) as u8;
        }
    }
    let mut d = vec![false; w * h];
    for r in 0..h {
        let (a, b, c) = (&pad[r * pw..(r + 1) * pw], &pad[(r + 1) * pw..(r + 2) * pw], &pad[(r + 2) * pw..(r + 3) * pw]);
        for x in 0..w {
            let n = a[x] + a[x + 1] + a[x + 2] + b[x] + b[x + 2] + c[x] + c[x + 1] + c[x + 2];
            let me = b[x + 1] == 1;
            d[r * w + x] = if me { n > 1 } else { n >= 7 };
        }
    }
    Bitmap { w, h, d }
}

fn ratio_match(r: &[i64; 5]) -> bool {
    let total: i64 = r.iter().sum();
    if total < 7 { return false; }
    let u = total as f64 / 7.0;
    let t = u / 2.0;
    let f = |i: usize| r[i] as f64;
    (f(0) - u).abs() < t && (f(1) - u).abs() < t && (f(2) - 3.0 * u).abs() < 3.0 * t && (f(3) - u).abs() < t && (f(4) - u).abs() < t
}

/// Runs along a direction from (x, y): the dark run through it (both ways), then two more runs each way.
fn runs(b: &Bitmap, x: i64, y: i64, dx: i64, dy: i64) -> Option<([i64; 5], i64)> {
    if !b.at(x, y) { return None; }
    let inb = |x: i64, y: i64| x >= 0 && y >= 0 && x < b.w as i64 && y < b.h as i64;
    let mut r = [0i64; 5];
    let (mut cx, mut cy, mut k) = (x, y, 0i64);
    while inb(cx, cy) && b.at(cx, cy) { r[2] += 1; cx -= dx; cy -= dy; k += 1; }
    for slot in [1, 0] {
        if !inb(cx, cy) { break; }
        let c = b.at(cx, cy);
        while inb(cx, cy) && b.at(cx, cy) == c { r[slot] += 1; cx -= dx; cy -= dy; k += 1; }
    }
    let back = k;   // steps taken backwards
    let (mut cx, mut cy) = (x + dx, y + dy);
    while inb(cx, cy) && b.at(cx, cy) { r[2] += 1; cx += dx; cy += dy; }
    for slot in [3, 4] {
        if !inb(cx, cy) { break; }
        let c = b.at(cx, cy);
        while inb(cx, cy) && b.at(cx, cy) == c { r[slot] += 1; cx += dx; cy += dy; }
    }
    Some((r, back))
}

#[derive(Clone, Copy, Debug)]
struct Cand { x: f64, y: f64, unit: f64, hits: u32 }

fn finders(b: &Bitmap) -> Vec<Cand> {
    let mut cands: Vec<Cand> = Vec::new();
    let mut lens = Vec::new();
    let mut starts = Vec::new();
    for y in 0..b.h {
        lens.clear(); starts.clear();
        let row = &b.d[y * b.w..(y + 1) * b.w];
        let mut s = 0;
        for x in 1..=b.w { if x == b.w || row[x] != row[s] { starts.push(s); lens.push((x - s) as i64); s = x; } }
        let first = if row[0] { 0 } else { 1 };
        let mut i = first;
        while i + 5 <= lens.len() {
            let r: [i64; 5] = lens[i..i + 5].try_into().unwrap();
            if ratio_match(&r) {
                let cx = starts[i + 2] as f64 + r[2] as f64 / 2.0;
                let unit = r.iter().sum::<i64>() as f64 / 7.0;
                if let Some((v, back)) = runs(b, cx as i64, y as i64, 0, 1).filter(|(v, _)| ratio_match(v)) {
                    let vunit = v.iter().sum::<i64>() as f64 / 7.0;
                    if vunit <= 2.0 * unit && unit <= 2.0 * vunit {
                        let top = y as f64 - back as f64 + 1.0;
                        let cy = top + (v[0] + v[1]) as f64 + v[2] as f64 / 2.0;
                        if runs(b, cx as i64, cy as i64, 1, 1).is_some_and(|(d, _)| ratio_match(&d)) {
                            let c = Cand { x: cx, y: cy, unit: (unit + vunit) / 2.0, hits: 1 };
                            match cands.iter_mut().find(|e| (e.x - c.x).abs() < 3.0 * e.unit && (e.y - c.y).abs() < 3.0 * e.unit) {
                                Some(e) => {
                                    let n = e.hits as f64;
                                    e.x = (e.x * n + c.x) / (n + 1.0); e.y = (e.y * n + c.y) / (n + 1.0); e.unit = (e.unit * n + c.unit) / (n + 1.0);
                                    e.hits += 1;
                                }
                                None => cands.push(c),
                            }
                        }
                    }
                }
            }
            i += 2;
        }
    }
    cands
}

type P = (f64, f64);
fn dist(a: P, b: P) -> f64 { ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt() }

/// (score, TL, TR, BL) if the three centres look like a QR's finder layout.
fn as_corners(a: Cand, b: Cand, c: Cand) -> Option<(f64, Cand, Cand, Cand)> {
    let (pa, pb, pc) = ((a.x, a.y), (b.x, b.y), (c.x, c.y));
    let (ab, bc, ca) = (dist(pa, pb), dist(pb, pc), dist(pc, pa));
    let (tl, mut tr, mut bl, hyp, l1, l2) =
        if ab >= bc && ab >= ca { (c, a, b, ab, ca, bc) } else if bc >= ca { (a, b, c, bc, ab, ca) } else { (b, c, a, ca, bc, ab) };
    if l1 < 1.0 || l2 < 1.0 { return None; }
    let leg = (l1 - l2).abs() / l1.max(l2);
    let hr = (hyp - std::f64::consts::SQRT_2 * (l1 + l2) / 2.0).abs() / hyp;
    let units = [a.unit, b.unit, c.unit];
    let ur = units.iter().cloned().fold(f64::MIN, f64::max) / units.iter().cloned().fold(f64::MAX, f64::min);
    if leg > 0.35 || hr > 0.35 || ur > 2.5 { return None; }
    if (tr.x - tl.x) * (bl.y - tl.y) - (tr.y - tl.y) * (bl.x - tl.x) < 0.0 { std::mem::swap(&mut tr, &mut bl); }
    Some((leg + hr, tl, tr, bl))
}

/// 3×3 projective map: (x, y) → (m·[x y 1]) with the homogeneous divide.
#[derive(Clone, Copy)]
struct Persp([[f64; 3]; 3]);
impl Persp {
    fn apply(&self, x: f64, y: f64) -> P {
        let m = &self.0;
        let d = m[2][0] * x + m[2][1] * y + m[2][2];
        ((m[0][0] * x + m[0][1] * y + m[0][2]) / d, (m[1][0] * x + m[1][1] * y + m[1][2]) / d)
    }
    /// The unit square (0,0) (1,0) (1,1) (0,1) → q0..q3.
    fn square_to_quad(q: [P; 4]) -> Persp {
        let [(x0, y0), (x1, y1), (x2, y2), (x3, y3)] = q;
        let (dx3, dy3) = (x0 - x1 + x2 - x3, y0 - y1 + y2 - y3);
        if dx3 == 0.0 && dy3 == 0.0 {
            return Persp([[x1 - x0, x2 - x1, x0], [y1 - y0, y2 - y1, y0], [0.0, 0.0, 1.0]]);
        }
        let (dx1, dx2, dy1, dy2) = (x1 - x2, x3 - x2, y1 - y2, y3 - y2);
        let den = dx1 * dy2 - dx2 * dy1;
        let a13 = (dx3 * dy2 - dx2 * dy3) / den;
        let a23 = (dx1 * dy3 - dx3 * dy1) / den;
        Persp([[x1 - x0 + a13 * x1, x3 - x0 + a23 * x3, x0], [y1 - y0 + a13 * y1, y3 - y0 + a23 * y3, y0], [a13, a23, 1.0]])
    }
    fn adjugate(&self) -> Persp {
        let m = &self.0;
        let c = |r0: usize, r1: usize, c0: usize, c1: usize| m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0];
        Persp([
            [c(1, 2, 1, 2), -c(0, 2, 1, 2), c(0, 1, 1, 2)],
            [-c(1, 2, 0, 2), c(0, 2, 0, 2), -c(0, 1, 0, 2)],
            [c(1, 2, 0, 1), -c(0, 2, 0, 1), c(0, 1, 0, 1)],
        ])
    }
    fn times(&self, o: &Persp) -> Persp {
        let mut r = [[0.0; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() { for (j, v) in row.iter_mut().enumerate() { *v = (0..3).map(|k| self.0[i][k] * o.0[k][j]).sum(); } }
        Persp(r)
    }
    fn quad_to_quad(src: [P; 4], dst: [P; 4]) -> Persp { Persp::square_to_quad(dst).times(&Persp::square_to_quad(src).adjugate()) }
}

fn round(v: f64) -> i64 { v.round() as i64 }   // half away from zero

fn sample(b: &Bitmap, tl: Cand, tr: Cand, bl: Cand, dim: usize, refine: bool) -> Result<Decoded, String> {
    let t = locate(b, tl, tr, bl, dim, refine);
    const TAPS: [P; 5] = [(0.5, 0.5), (0.3, 0.5), (0.7, 0.5), (0.5, 0.3), (0.5, 0.7)];
    let mut g = Grid { size: dim, m: vec![false; dim * dim] };
    for y in 0..dim {
        for x in 0..dim {
            let dark = TAPS.iter().filter(|&&(ox, oy)| { let (px, py) = t.apply(x as f64 + ox, y as f64 + oy); b.at(round(px), round(py)) }).count();
            g.m[y * dim + x] = dark >= 3;
        }
    }
    decode(&g)
}

/// An alignment pattern near `est`: the pixel within ±`radius` modules where the 5×5 template (dark ring,
/// light ring, dark centre), sampled along the local module axes `ux`/`uy`, matches best (≥ 24 of 25).
fn find_alignment(b: &Bitmap, est: P, ux: P, uy: P, radius: f64) -> Option<P> {
    let ms = ((ux.0.hypot(ux.1)) + (uy.0.hypot(uy.1))) / 2.0;
    // a degenerate fit can predict absurd module sizes or positions: bail before searching an enormous window
    let lim = (b.w.max(b.h) / 21) as f64;
    if !(ms.is_finite() && est.0.is_finite() && est.1.is_finite()) || ms < 0.5 || ms > lim
        || est.0 < -(b.w as f64) || est.0 > 2.0 * b.w as f64 || est.1 < -(b.h as f64) || est.1 > 2.0 * b.h as f64 { return None; }
    let r = (radius * ms).ceil() as i64;
    let (ex, ey) = (est.0.round() as i64, est.1.round() as i64);
    let (mut best, mut hits) = (0usize, Vec::new());
    for cy in ey - r..=ey + r {
        for cx in ex - r..=ex + r {
            let mut score = 0;
            for j in -2i32..=2 {
                for i in -2i32..=2 {
                    let want = i.abs().max(j.abs()) != 1;
                    let (px, py) = (cx as f64 + i as f64 * ux.0 + j as f64 * uy.0, cy as f64 + i as f64 * ux.1 + j as f64 * uy.1);
                    if b.at(round(px), round(py)) == want { score += 1; }
                }
            }
            if score > best { best = score; hits.clear(); }
            if score == best { hits.push((cx, cy)); }
        }
    }
    if best < 24 { return None; }
    // the centre of the best-matching pixels nearest the estimate (a module-wide plateau of ties)
    let (nx, ny) = *hits.iter().min_by_key(|&&(x, y)| (x - ex).pow(2) + (y - ey).pow(2))?;
    let near: Vec<_> = hits.iter().filter(|&&(x, y)| ((x - nx).pow(2) + (y - ny).pow(2)) as f64 <= ms * ms).collect();
    let n = near.len() as f64;
    Some((near.iter().map(|p| p.0 as f64).sum::<f64>() / n + 0.5, near.iter().map(|p| p.1 as f64).sum::<f64>() / n + 0.5))
}

/// Least-squares perspective map from ≥ 4 point pairs (normalised DLT, h33 = 1).
fn fit(src: &[P], dst: &[P]) -> Option<Persp> {
    let norm = |pts: &[P]| {
        let n = pts.len() as f64;
        let (mx, my) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
        let s = (pts.iter().map(|p| (p.0 - mx).hypot(p.1 - my)).sum::<f64>() / n).max(1e-9) / std::f64::consts::SQRT_2;
        (mx, my, s)
    };
    let (sx, sy, ss) = norm(src);
    let (dx, dy, ds) = norm(dst);
    let mut ata = [[0.0f64; 8]; 8];
    let mut atb = [0.0f64; 8];
    for (p, q) in src.iter().zip(dst) {
        let (x, y) = ((p.0 - sx) / ss, (p.1 - sy) / ss);
        let (u, v) = ((q.0 - dx) / ds, (q.1 - dy) / ds);
        for (row, rhs) in [([x, y, 1.0, 0.0, 0.0, 0.0, -x * u, -y * u], u), ([0.0, 0.0, 0.0, x, y, 1.0, -x * v, -y * v], v)] {
            for i in 0..8 { atb[i] += row[i] * rhs; for j in 0..8 { ata[i][j] += row[i] * row[j]; } }
        }
    }
    // Gaussian elimination with partial pivoting
    for c in 0..8 {
        let piv = (c..8).max_by(|&a, &b| ata[a][c].abs().total_cmp(&ata[b][c].abs()))?;
        if ata[piv][c].abs() < 1e-12 { return None; }
        ata.swap(c, piv); atb.swap(c, piv);
        for r in 0..8 {
            if r == c { continue; }
            let f = ata[r][c] / ata[c][c];
            for k in c..8 { ata[r][k] -= f * ata[c][k]; }
            atb[r] -= f * atb[c];
        }
    }
    let h: Vec<f64> = (0..8).map(|i| atb[i] / ata[i][i]).collect();
    let hn = Persp([[h[0], h[1], h[2]], [h[3], h[4], h[5]], [h[6], h[7], 1.0]]);
    let tsrc = Persp([[1.0 / ss, 0.0, -sx / ss], [0.0, 1.0 / ss, -sy / ss], [0.0, 0.0, 1.0]]);
    let tdst_inv = Persp([[ds, 0.0, dx], [0.0, ds, dy], [0.0, 0.0, 1.0]]);
    Some(tdst_inv.times(&hn).times(&tsrc))
}

/// Module space → image: the three finders, then every alignment pattern the version has (nearest the
/// top-left first, each predicted by the fit so far), refitted by least squares as they're found. Strong
/// perspective bends a big code well away from what three corners predict; its alignment grid pins it.
fn locate(b: &Bitmap, tl: Cand, tr: Cand, bl: Cand, dim: usize, refine: bool) -> Persp {
    let d = dim as f64;
    let mut src = vec![(3.5, 3.5), (d - 3.5, 3.5), (3.5, d - 3.5)];
    let mut dst = vec![(tl.x, tl.y), (tr.x, tr.y), (bl.x, bl.y)];
    let mut t = Persp::quad_to_quad([src[0], src[1], (d - 3.5, d - 3.5), src[2]],
                                    [dst[0], dst[1], (tr.x + bl.x - tl.x, tr.y + bl.y - tl.y), dst[2]]);
    if !refine || dim <= 21 { return t; }
    let size = dim;
    let ac = alignment_coords((dim - 17) / 4);
    let mut centers: Vec<P> = Vec::new();
    for &ay in &ac { for &ax in &ac {
        if (ax < 7 && ay < 7) || (ax < 7 && ay + 5 >= size - 7) || (ax + 5 >= size - 7 && ay < 7) { continue; }
        centers.push((ax as f64 + 2.5, ay as f64 + 2.5));
    } }
    centers.sort_by(|a, b| (a.0 + a.1).total_cmp(&(b.0 + b.1)));
    for (mx, my) in centers {
        let p = t.apply(mx, my);
        let (px, py) = (t.apply(mx + 1.0, my), t.apply(mx, my + 1.0));
        if let Some(q) = find_alignment(b, p, (px.0 - p.0, px.1 - p.1), (py.0 - p.0, py.1 - p.1), 4.0) {
            src.push((mx, my)); dst.push(q);
            if src.len() >= 4 { if let Some(f) = fit(&src, &dst) { t = f; } }
        }
    }
    // drop alignment matches more than a module off the final fit (a lookalike in the data), refit
    if src.len() > 4 {
        let ms = ((t.apply(1.0, 0.0).0 - t.apply(0.0, 0.0).0).hypot(t.apply(1.0, 0.0).1 - t.apply(0.0, 0.0).1)).max(1.0);
        let keep: Vec<usize> = (0..src.len()).filter(|&i| i < 3 || dist(t.apply(src[i].0, src[i].1), dst[i]) <= ms).collect();
        if keep.len() >= 4 && keep.len() < src.len() {
            let (s2, d2): (Vec<P>, Vec<P>) = keep.iter().map(|&i| (src[i], dst[i])).unzip();
            if let Some(f) = fit(&s2, &d2) { t = f; }
        }
    }
    t
}

/// Finds, samples and decodes one QR symbol in a `w`×`h` luma image.
pub fn scan(luma: &[u8], w: usize, h: usize) -> Result<Decoded, ScanError> {
    if w == 0 || h == 0 || luma.len() < w * h { return Err(not_found("empty image")); }
    let b = binarize(luma, w, h);
    let mut c = finders(&b);
    if c.len() < 3 { return Err(not_found("no QR finder patterns found")); }
    c.sort_by(|a, b| b.hits.cmp(&a.hits));
    c.truncate(8);
    // every plausible corner triple, strongest finders first (perspective skews the true triple's shape, so a
    // lookalike in the data can out-score it on geometry alone); the decode is what decides between them
    let mut triples = Vec::new();
    for i in 0..c.len() { for j in i + 1..c.len() { for k in j + 1..c.len() {
        if let Some(r) = as_corners(c[i], c[j], c[k]) { triples.push((c[i].hits.min(c[j].hits).min(c[k].hits), r)); }
    } } }
    if triples.is_empty() { return Err(not_found("finder patterns do not form a QR corner layout")); }
    triples.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.0.total_cmp(&b.1.0)));
    let mut last = String::new();
    // the strongest triple gets every size/refine retry; the fallbacks one refined sampling at the estimate,
    // so a frame with no readable code (mid-transition, blurred) stays cheap
    for (n, &(_, (_, tl, tr, bl))) in triples.iter().take(3).enumerate() {
        let ms = (tl.unit + tr.unit + bl.unit) / 3.0;
        let modules = (dist((tl.x, tl.y), (tr.x, tr.y)) + dist((tl.x, tl.y), (bl.x, bl.y))) / 2.0 / ms;
        let est = (((modules + 7.0 - 17.0) / 4.0).round() * 4.0 + 17.0).clamp(21.0, 177.0) as usize;
        let (dims, refines): (&[i64], &[bool]) = if n == 0 { (&[0, -4, 4], &[true, false]) } else { (&[0], &[true]) };
        for dim in dims.iter().map(|d| est as i64 + d) {
            if !(21..=177).contains(&dim) { continue; }
            for &refine in refines {
                match sample(&b, tl, tr, bl, dim as usize, refine) { Ok(d) => return Ok(d), Err(e) => last = e }
            }
        }
    }
    Err(ScanError { not_found: false, msg: format!("located a QR symbol but could not decode it: {last}") })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::qr::code::{encode, Level};

    /// Renders `g` with a 4-module quiet zone at `px` pixels per module into a `w`×`h` image, where `map`
    /// takes an image pixel to un-transformed image coordinates (identity = upright, top-left).
    pub fn raster(g: &Grid, px: f64, w: usize, h: usize, map: &dyn Fn(f64, f64) -> P) -> Vec<u8> {
        let mut img = vec![235u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = map(x as f64 + 0.5, y as f64 + 0.5);
                let (mx, my) = (sx / px - 4.0, sy / px - 4.0);
                if mx >= 0.0 && my >= 0.0 && g.get(mx as usize, my as usize) { img[y * w + x] = 25; }
            }
        }
        img
    }

    fn xs(s: &mut u32) -> u32 { *s ^= *s << 13; *s ^= *s >> 17; *s ^= *s << 5; *s }

    fn rotated(g: &Grid, px: f64, deg: f64) -> (Vec<u8>, usize) {
        let side = (g.size as f64 + 8.0) * px;
        let w = (side * 1.5) as usize;
        let (c, s) = (deg.to_radians().cos(), deg.to_radians().sin());
        let mid = w as f64 / 2.0;
        (raster(g, px, w, w, &|x, y| {
            let (dx, dy) = (x - mid, y - mid);
            (c * dx + s * dy + side / 2.0, -s * dx + c * dy + side / 2.0)
        }), w)
    }

    #[test]
    fn clean_at_several_scales() {
        let g = encode(b"https://example.com/scan?x=1", Level::M).unwrap();
        for px in [2.0, 3.0, 5.0, 9.0] {
            let side = ((g.size + 8) as f64 * px) as usize + 10;
            let img = raster(&g, px, side, side, &|x, y| (x, y));
            assert_eq!(scan(&img, side, side).unwrap().data, b"https://example.com/scan?x=1", "px={px}");
        }
    }

    #[test]
    fn rotations() {
        let g = encode(b"rotate me, a bit longer payload so it's v3 or so", Level::M).unwrap();
        for deg in [90.0, 180.0, 270.0, 7.0, 30.0, -12.0] {
            let (img, w) = rotated(&g, 5.0, deg);
            assert_eq!(scan(&img, w, w).unwrap().data, b"rotate me, a bit longer payload so it's v3 or so", "{deg}°");
        }
    }

    #[test]
    fn keystone_falloff_noise() {
        let text = b"perspective + light falloff + noise, still readable";
        let g = encode(text, Level::Q).unwrap();
        let px = 6.0;
        let side = (g.size as f64 + 8.0) * px;
        let w = (side * 1.3) as usize;
        let off = (w as f64 - side) / 2.0;
        for k in [0.02, 0.04] {   // keystone (a camera tilted back): the top edge k narrower on each side, projectively
            let (a, b) = (off + side * k, off + side - side * k);
            let inv = Persp::quad_to_quad([(a, off), (b, off), (off + side, off + side), (off, off + side)],
                                          [(0.0, 0.0), (side, 0.0), (side, side), (0.0, side)]);
            let img = raster(&g, px, w, w, &|x, y| inv.apply(x, y));
            assert_eq!(scan(&img, w, w).unwrap().data, text, "keystone {k}");
        }
        let base = raster(&g, px, w, w, &|x, y| (x - off, y - off));
        let fall: Vec<u8> = base.iter().enumerate().map(|(i, &v)| (v as f64 * (0.35 + 0.65 * (i % w) as f64 / w as f64)) as u8).collect();
        assert_eq!(scan(&fall, w, w).unwrap().data, text, "falloff");
        let mut seed = 5u32;
        let mut noisy = base.clone();
        for _ in 0..noisy.len() / 50 { let i = xs(&mut seed) as usize % noisy.len(); noisy[i] = xs(&mut seed) as u8; }
        assert_eq!(scan(&noisy, w, w).unwrap().data, text, "noise");

        // all at once: 6° rotation, 2% keystone, falloff 0.55 + 0.45·y/h, noise
        let (c, s) = (6f64.to_radians().cos(), 6f64.to_radians().sin());
        let mid = w as f64 / 2.0;
        let (a, b) = (off + side * 0.02, off + side * 0.98);
        let inv = Persp::quad_to_quad([(a, off), (b, off), (off + side, off + side), (off, off + side)],
                                      [(0.0, 0.0), (side, 0.0), (side, side), (0.0, side)]);
        let mut img = raster(&g, px, w, w, &|x, y| {
            let (dx, dy) = (x - mid, y - mid);
            inv.apply(c * dx + s * dy + mid, -s * dx + c * dy + mid)
        });
        for (i, v) in img.iter_mut().enumerate() { *v = (*v as f64 * (0.55 + 0.45 * (i / w) as f64 / w as f64)) as u8; }
        for _ in 0..img.len() / 50 { let i = xs(&mut seed) as usize % img.len(); img[i] = xs(&mut seed) as u8; }
        assert_eq!(scan(&img, w, w).unwrap().data, text, "combined");
    }

    #[test]
    fn noise_is_not_found() {
        let mut seed = 9u32;
        let img: Vec<u8> = (0..200 * 200).map(|_| xs(&mut seed) as u8).collect();
        assert!(scan(&img, 200, 200).is_err());
        assert!(scan(&vec![200u8; 100 * 100], 100, 100).unwrap_err().not_found);
    }

    #[test]
    fn transform_maps_corners() {
        let src = [(3.5, 3.5), (21.5, 3.5), (18.5, 18.5), (3.5, 21.5)];
        let dst = [(10.0, 12.0), (200.0, 30.0), (190.0, 210.0), (5.0, 180.0)];
        let t = Persp::quad_to_quad(src, dst);
        for (s, d) in src.iter().zip(dst) {
            let p = t.apply(s.0, s.1);
            assert!((p.0 - d.0).abs() < 1e-6 && (p.1 - d.1).abs() < 1e-6, "{p:?} vs {d:?}");
        }
    }
}

#[cfg(test)]
mod keystone {
    use super::*; use super::tests::raster; use crate::qr::code::{encode_version, Level};
    /// A trapezoid (top edge pulled in by `k` of the side at each end): small to large versions to 10%.
    #[test] fn keystone_to_ten_percent() {
        for v in [5usize, 10, 18, 25] {
            let g = encode_version(&vec![b'A'; 10], Level::M, v, None).unwrap();
            let px = 5.0; let side = (g.size as f64 + 8.0) * px; let w = (side * 1.6) as usize; let off = (w as f64 - side) / 2.0;
            for k in [0.05, 0.08, 0.10] {
                let (a, b) = (off + side * k, off + side - side * k);
                let inv = Persp::quad_to_quad([(a, off), (b, off), (off + side, off + side), (off, off + side)], [(0.0, 0.0), (side, 0.0), (side, side), (0.0, side)]);
                let img = raster(&g, px, w, w, &|x, y| inv.apply(x, y));
                assert!(scan(&img, w, w).is_ok(), "v{v} keystone {k}");
            }
        }
    }
}

#[cfg(test)]
mod fuzz {
    use super::*;
    use crate::qr::code::{encode_version, Level};

    /// Anything a camera can show: random grids into the decoder, noise and damaged codes into the scanner.
    #[test]
    fn hostile_input_never_panics() {
        let mut x = 0x1357_9bdfu32;
        let mut r = || { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x };
        for v in 1..=40usize {
            let n = 17 + 4 * v;
            for _ in 0..20 {
                // a real symbol with a random share of its modules flipped, and pure noise
                let mut g = encode_version(&vec![b'Z'; 10], Level::ALL[r() as usize % 4], v, None).unwrap();
                let rate = r() % 60;
                for m in g.m.iter_mut() { if r() % 100 < rate { *m = !*m; } }
                let _ = decode(&g);
                let noise = Grid { size: n, m: (0..n * n).map(|_| r() & 1 == 1).collect() };
                let _ = decode(&noise);
            }
        }
        for (w, h) in [(1usize, 1usize), (7, 300), (300, 7), (64, 64), (320, 240)] {
            for _ in 0..5 {
                let img: Vec<u8> = (0..w * h).map(|_| r() as u8).collect();
                let _ = scan(&img, w, h);
                let stripes: Vec<u8> = (0..w * h).map(|i| if (i % w) / 3 % 2 == 0 { 20 } else { 230 }).collect();
                let _ = scan(&stripes, w, h);
            }
        }
        assert!(scan(&[], 0, 0).is_err() && scan(&[0; 10], 100, 100).is_err());
    }
}
