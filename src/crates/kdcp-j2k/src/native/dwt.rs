//! Forward irreversible 9/7 wavelet transform (ISO/IEC 15444-1 Annex F.4.8), lifting form,
//! with whole-sample symmetric extension.
//!
//! **Normalisation:** low-pass outputs are scaled by 1/K and high-pass by **K/2** (not K).
//! That is what real decoders (OpenJPEG) invert, with high × 2/K, and what the 9/7 norm table
//! in `quant.rs` assumes. Using K made every edge and detail reconstruct about 2× too strong
//! (found 2026-10-08 by decoding ramps with OpenJPEG; see GPUa.md). Operates in place on an f32 plane and leaves the
//! subbands in Mallat layout (LL top-left, then HL right, LH below, HH bottom-right per level).

// Lifting constants with the standard's full precision (Annex F); f32 rounds them.
#[allow(clippy::excessive_precision)]
const ALPHA: f32 = -1.586_134_342_059_924;
#[allow(clippy::excessive_precision)]
const BETA: f32 = -0.052_980_118_572_961;
#[allow(clippy::excessive_precision)]
const GAMMA: f32 = 0.882_911_075_530_934;
#[allow(clippy::excessive_precision)]
const DELTA: f32 = 0.443_506_852_043_971;
#[allow(clippy::excessive_precision)]
const K: f32 = 1.230_174_104_914_001;

/// 1-D forward transform of `x` (even samples → low-pass, odd → high-pass), result written as
/// `[low…, high…]` into `out`. Signal starts at an even coordinate (tile origin 0).
pub fn forward_1d(x: &mut [f32], out: &mut [f32]) {
    let n = x.len();
    if n == 1 {
        out[0] = x[0];
        return;
    }
    // Symmetric extension: x[-1] = x[1], x[n] = x[n-2].
    let at = |x: &[f32], i: isize| -> f32 {
        let n = x.len() as isize;
        let mut i = i;
        if i < 0 {
            i = -i;
        }
        if i >= n {
            i = 2 * (n - 1) - i;
        }
        x[i as usize]
    };
    // Lifting steps (F-? in the standard): odd += α(even neighbours), even += β(odd), …
    for i in (1..n).step_by(2) {
        x[i] += ALPHA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
    for i in (0..n).step_by(2) {
        x[i] += BETA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
    for i in (1..n).step_by(2) {
        x[i] += GAMMA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
    for i in (0..n).step_by(2) {
        x[i] += DELTA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
    let lows = n.div_ceil(2);
    for i in 0..n {
        if i % 2 == 0 {
            out[i / 2] = x[i] / K;
        } else {
            out[lows + i / 2] = x[i] * (K / 2.0);
        }
    }
}

/// Inverse of [`forward_1d`] (for tests and the GPU cross-checks).
pub fn inverse_1d(y: &[f32], out: &mut [f32]) {
    let n = y.len();
    if n == 1 {
        out[0] = y[0];
        return;
    }
    let lows = n.div_ceil(2);
    for i in 0..n {
        out[i] = if i % 2 == 0 {
            y[i / 2] * K
        } else {
            y[lows + i / 2] * (2.0 / K)
        };
    }
    let x = out;
    let at = |x: &[f32], i: isize| -> f32 {
        let n = x.len() as isize;
        let mut i = i.abs();
        if i >= n {
            i = 2 * (n - 1) - i;
        }
        x[i as usize]
    };
    for i in (0..n).step_by(2) {
        x[i] -= DELTA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
    for i in (1..n).step_by(2) {
        x[i] -= GAMMA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
    for i in (0..n).step_by(2) {
        x[i] -= BETA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
    for i in (1..n).step_by(2) {
        x[i] -= ALPHA * (at(x, i as isize - 1) + at(x, i as isize + 1));
    }
}

/// `levels` decompositions of a `w × h` row-major plane, in place.
///
/// The vertical transform lifts whole rows at a time (contiguous memory, auto-vectorised);
/// the horizontal transform lifts each row in place. Same maths as [`forward_1d`].
pub fn forward_2d(plane: &mut [f32], w: usize, h: usize, levels: u32) {
    let (mut cw, mut ch) = (w, h);
    let mut tmp = vec![0f32; w * h.div_ceil(1).max(1)];
    let mut row_tmp = vec![0f32; w];
    for _ in 0..levels {
        if ch > 1 {
            vertical(plane, w, cw, ch, &mut tmp);
        }
        if cw > 1 {
            for y in 0..ch {
                horizontal(&mut plane[y * w..y * w + cw], &mut row_tmp[..cw]);
            }
        }
        cw = cw.div_ceil(2);
        ch = ch.div_ceil(2);
    }
}

/// One lifting step over rows `start, start+2, …` of a `cw × ch` region with row `stride`.
fn lift_rows(plane: &mut [f32], stride: usize, cw: usize, ch: usize, start: usize, c: f32) {
    let mut i = start;
    while i < ch {
        // Symmetric extension: row −1 = row 1, row ch = row ch−2.
        let up = if i == 0 { 1 } else { i - 1 };
        let down = if i + 1 >= ch { ch - 2 } else { i + 1 };
        let (head, tail) = plane.split_at_mut(i * stride);
        let (row, rest) = tail.split_at_mut(stride.min(tail.len()));
        let pick = |r: usize| -> &[f32] {
            if r < i {
                &head[r * stride..r * stride + cw]
            } else {
                &rest[(r - i - 1) * stride..(r - i - 1) * stride + cw]
            }
        };
        let (a, b) = (pick(up), pick(down));
        for ((t, &x), &y) in row[..cw].iter_mut().zip(a).zip(b) {
            *t += c * (x + y);
        }
        i += 2;
    }
}

/// Columns per vertical strip. Measured 2026-10-09 (2K, M1): narrower strips (32–512) were
/// slower than whole rows, both on one core and with 8 frames in parallel, so a strip is a whole
/// 4K row. Kept as a knob for other machines.
const STRIP: usize = 4096;

fn vertical(plane: &mut [f32], stride: usize, cw: usize, ch: usize, tmp: &mut [f32]) {
    let lows = ch.div_ceil(2);
    for x0 in (0..cw).step_by(STRIP) {
        let sw = STRIP.min(cw - x0);
        let strip = &mut plane[x0..];
        lift_rows(strip, stride, sw, ch, 1, ALPHA);
        lift_rows(strip, stride, sw, ch, 0, BETA);
        lift_rows(strip, stride, sw, ch, 1, GAMMA);
        lift_rows(strip, stride, sw, ch, 0, DELTA);
        // Scale and de-interleave: even rows (low-pass) to the top, odd rows (high-pass) below.
        for i in 0..ch {
            let (dst, scale) = if i % 2 == 0 {
                (i / 2, 1.0 / K)
            } else {
                (lows + i / 2, K / 2.0)
            };
            let src = &strip[i * stride..i * stride + sw];
            for (d, &v) in tmp[dst * sw..dst * sw + sw].iter_mut().zip(src) {
                *d = v * scale;
            }
        }
        for i in 0..ch {
            strip[i * stride..i * stride + sw].copy_from_slice(&tmp[i * sw..i * sw + sw]);
        }
    }
}

/// Predict step on de-interleaved samples: `hi[i] += c·(lo[i] + lo[i+1])`, mirroring the last
/// low sample when the signal length is even.
#[inline]
fn predict(hi: &mut [f32], lo: &[f32], c: f32) {
    let m = hi.len().min(lo.len() - 1);
    for ((h, &a), &b) in hi[..m].iter_mut().zip(&lo[..m]).zip(&lo[1..=m]) {
        *h += c * (a + b);
    }
    if m < hi.len() {
        hi[m] += c * (lo[m] + lo[m]);
    }
}

/// Update step: `lo[i] += c·(hi[i−1] + hi[i])`, with `hi[−1] = hi[0]` and the last high sample
/// mirrored when the signal length is odd.
#[inline]
fn update(lo: &mut [f32], hi: &[f32], c: f32) {
    lo[0] += c * (hi[0] + hi[0]);
    let m = lo.len().min(hi.len());
    for ((l, &a), &b) in lo[1..m].iter_mut().zip(&hi[..m - 1]).zip(&hi[1..m]) {
        *l += c * (a + b);
    }
    if m < lo.len() {
        lo[m] += c * (hi[m - 1] + hi[m - 1]);
    }
}

/// Horizontal transform of one row: de-interleave first so every lifting step runs over
/// contiguous, vectorisable memory (same operations in the same order as [`forward_1d`]).
fn horizontal(row: &mut [f32], tmp: &mut [f32]) {
    let n = row.len();
    let lows = n.div_ceil(2);
    let (lo, hi) = tmp[..n].split_at_mut(lows);
    for (i, l) in lo.iter_mut().enumerate() {
        *l = row[2 * i];
    }
    for (i, h) in hi.iter_mut().enumerate() {
        *h = row[2 * i + 1];
    }
    predict(hi, lo, ALPHA);
    update(lo, hi, BETA);
    predict(hi, lo, GAMMA);
    update(lo, hi, DELTA);
    for (d, &v) in row[..lows].iter_mut().zip(lo.iter()) {
        *d = v / K;
    }
    for (d, &v) in row[lows..].iter_mut().zip(hi.iter()) {
        *d = v * (K / 2.0);
    }
}

/// The straightforward column-by-column version, kept as the reference for tests.
#[cfg(test)]
pub fn forward_2d_reference(plane: &mut [f32], w: usize, h: usize, levels: u32) {
    let (mut cw, mut ch) = (w, h);
    let mut line = vec![0f32; w.max(h)];
    let mut tmp = vec![0f32; w.max(h)];
    for _ in 0..levels {
        if ch > 1 {
            for x in 0..cw {
                for y in 0..ch {
                    line[y] = plane[y * w + x];
                }
                forward_1d(&mut line[..ch], &mut tmp[..ch]);
                for y in 0..ch {
                    plane[y * w + x] = tmp[y];
                }
            }
        }
        if cw > 1 {
            for y in 0..ch {
                let row = &mut plane[y * w..y * w + cw];
                line[..cw].copy_from_slice(row);
                forward_1d(&mut line[..cw], &mut tmp[..cw]);
                row.copy_from_slice(&tmp[..cw]);
            }
        }
        cw = cw.div_ceil(2);
        ch = ch.div_ceil(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_d_round_trip_all_small_lengths() {
        for n in 1..40 {
            let orig: Vec<f32> = (0..n).map(|i| ((i * 37 + 11) % 97) as f32 - 40.0).collect();
            let mut x = orig.clone();
            let mut y = vec![0.0; n];
            forward_1d(&mut x, &mut y);
            let mut back = vec![0.0; n];
            inverse_1d(&y, &mut back);
            for (a, b) in orig.iter().zip(&back) {
                assert!((a - b).abs() < 1e-3, "n={n}: {orig:?} vs {back:?}");
            }
        }
    }

    #[test]
    fn fast_2d_matches_reference() {
        for (w, h, levels) in [
            (64, 48, 3),
            (97, 61, 5),
            (2, 2, 1),
            (33, 2, 2),
            (2, 33, 2),
            (256, 120, 5),
        ] {
            let orig: Vec<f32> = (0..w * h)
                .map(|i| ((i * 7919 + 13) % 4096) as f32 - 2048.0)
                .collect();
            let mut a = orig.clone();
            let mut b = orig.clone();
            forward_2d(&mut a, w, h, levels);
            forward_2d_reference(&mut b, w, h, levels);
            for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                assert!(
                    (x - y).abs() <= 1e-3 * (1.0 + y.abs()),
                    "{w}×{h} L{levels} at {i}: {x} vs {y}"
                );
            }
        }
    }

    #[test]
    fn dc_goes_to_lowpass_with_unit_gain() {
        let mut x = vec![10.0f32; 16];
        let mut y = vec![0.0; 16];
        forward_1d(&mut x, &mut y);
        for v in &y[..8] {
            assert!((v - 10.0).abs() < 1e-3, "{y:?}");
        }
        for v in &y[8..] {
            assert!(v.abs() < 1e-3, "{y:?}");
        }
    }
}
