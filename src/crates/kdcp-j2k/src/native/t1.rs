//! Tier-1: EBCOT bit-plane coding of one code-block (ISO/IEC 15444-1 Annex D), code-block
//! style 0 (no bypass, no reset, no restart, no causal mode), one MQ codeword per block.
//!
//! Besides the codeword, every coding pass records the codeword length needed to stop after it
//! and the distortion it removes, for PCRD rate control.

#[cfg(test)]
use super::layout::Orient;
#[cfg(test)]
use super::mq::{CTX_RL, CTX_UNI, MqEncoder};

pub use fast::{encode_block, resume_block};

/// Result of coding one code-block.
#[derive(Clone, Debug, Default)]
pub struct CodedBlock {
    pub data: Vec<u8>,
    /// One entry per coding pass, in order.
    pub passes: Vec<Pass>,
    /// Number of magnitude bit-planes actually coded (0 = all coefficients zero).
    pub num_bitplanes: u32,
    /// Coding stopped before the last bit-plane (early stop); more passes exist.
    pub stopped_early: bool,
    /// Where coding stopped, so [`resume_block`] can carry on instead of starting over.
    pub resume: Option<Box<Resume>>,
}

/// The coder's state after an early stop, at a bit-plane boundary. The coefficient flags are
/// not kept: they follow from the magnitudes and the plane, so they are rebuilt on resume.
#[derive(Clone, Debug)]
pub struct Resume {
    pub(crate) mq: super::mq::MqEncoder,
    /// The passes so far, with rates before the final truncation adjustments.
    pub(crate) passes: Vec<Pass>,
    /// The next bit-plane to code.
    pub(crate) plane: u32,
    /// Distortion estimate still removable (early-stop bound).
    pub(crate) remaining: f64,
    /// The early-stop estimate that ended coding: a resume with a threshold still above it
    /// would stop at the same place.
    pub(crate) estimate: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Pass {
    /// Codeword bytes needed to include this and all earlier passes.
    pub rate: usize,
    /// Distortion removed by this pass, in quantiser-step² units (weighted by the caller).
    pub distortion: f64,
}

// Per-coefficient flags of the reference coder.
#[cfg(test)]
const SIG: u8 = 1;
#[cfg(test)]
const VISITED: u8 = 2;
#[cfg(test)]
const REFINED: u8 = 4;
#[cfg(test)]
const NEG: u8 = 8;

/// The first, straightforward Tier-1 (neighbour sums computed on the fly). Kept as the
/// reference that the fast coder and the GPU port must match byte for byte.
#[cfg(test)]
pub fn encode_block_reference(values: &[f32], w: usize, h: usize, orient: Orient) -> CodedBlock {
    let mags: Vec<u32> = values.iter().map(|v| v.abs() as u32).collect();
    let max = mags.iter().copied().max().unwrap_or(0);
    if max == 0 {
        return CodedBlock::default();
    }
    let nplanes = 32 - max.leading_zeros();

    // Flags with a one-coefficient border so neighbour lookups need no bounds checks.
    let fw = w + 2;
    let mut flags = vec![0u8; fw * (h + 2)];
    for (i, v) in values.iter().enumerate() {
        if *v < 0.0 {
            flags[(i / w + 1) * fw + i % w + 1] |= NEG;
        }
    }
    let at = |x: usize, y: usize| (y + 1) * fw + x + 1;

    let mut mq = MqEncoder::new();
    let mut passes = Vec::with_capacity(3 * nplanes as usize);
    let absval: Vec<f64> = values.iter().map(|v| v.abs() as f64).collect();

    for p in (0..nplanes).rev() {
        let first = p == nplanes - 1;
        if !first {
            // Significance propagation.
            let mut dist = 0.0;
            for_each_stripe_coeff(w, h, |x, y| {
                let f = flags[at(x, y)];
                if f & SIG != 0 || !has_sig_neighbour(&flags, at(x, y), fw) {
                    return;
                }
                let bit = ((mags[y * w + x] >> p) & 1) as u8;
                mq.encode(zc_context(&flags, at(x, y), fw, orient), bit);
                if bit == 1 {
                    encode_sign(&mut mq, &mut flags, at(x, y), fw);
                    dist += sig_gain(absval[y * w + x], mags[y * w + x], p);
                }
                flags[at(x, y)] |= VISITED;
            });
            passes.push(Pass {
                rate: mq.num_bytes() + 3,
                distortion: dist,
            });

            // Magnitude refinement.
            let mut dist = 0.0;
            for_each_stripe_coeff(w, h, |x, y| {
                let i = at(x, y);
                if flags[i] & (SIG | VISITED) != SIG {
                    return;
                }
                let cx = if flags[i] & REFINED != 0 {
                    16
                } else if has_sig_neighbour(&flags, i, fw) {
                    15
                } else {
                    14
                };
                mq.encode(cx, ((mags[y * w + x] >> p) & 1) as u8);
                flags[i] |= REFINED;
                dist += ref_gain(absval[y * w + x], mags[y * w + x], p);
            });
            passes.push(Pass {
                rate: mq.num_bytes() + 3,
                distortion: dist,
            });
        }

        // Cleanup.
        let mut dist = 0.0;
        for y0 in (0..h).step_by(4) {
            let rows = (h - y0).min(4);
            for x in 0..w {
                let mut start = 0;
                // Run-length mode: a full column of insignificant, unvisited coefficients
                // with all-insignificant neighbourhoods.
                if rows == 4
                    && (0..4).all(|k| {
                        let i = at(x, y0 + k);
                        flags[i] & (SIG | VISITED) == 0 && !has_sig_neighbour(&flags, i, fw)
                    })
                {
                    let first_one = (0..4).find(|&k| (mags[(y0 + k) * w + x] >> p) & 1 == 1);
                    match first_one {
                        None => {
                            mq.encode(CTX_RL, 0);
                            continue;
                        }
                        Some(k) => {
                            mq.encode(CTX_RL, 1);
                            mq.encode(CTX_UNI, (k >> 1) as u8);
                            mq.encode(CTX_UNI, (k & 1) as u8);
                            let i = at(x, y0 + k);
                            encode_sign(&mut mq, &mut flags, i, fw);
                            dist += sig_gain(absval[(y0 + k) * w + x], mags[(y0 + k) * w + x], p);
                            start = k + 1;
                        }
                    }
                }
                for k in start..rows {
                    let i = at(x, y0 + k);
                    if flags[i] & (SIG | VISITED) != 0 {
                        continue;
                    }
                    let bit = ((mags[(y0 + k) * w + x] >> p) & 1) as u8;
                    mq.encode(zc_context(&flags, i, fw, orient), bit);
                    if bit == 1 {
                        encode_sign(&mut mq, &mut flags, i, fw);
                        dist += sig_gain(absval[(y0 + k) * w + x], mags[(y0 + k) * w + x], p);
                    }
                }
            }
        }
        passes.push(Pass {
            rate: mq.num_bytes() + 3,
            distortion: dist,
        });
        for f in flags.iter_mut() {
            *f &= !VISITED;
        }
    }

    let data = mq.flush();
    // As OpenJPEG does: clamp estimates to the real length and never end a pass on 0xFF.
    for pass in &mut passes {
        pass.rate = pass.rate.min(data.len());
        if pass.rate > 1 && data[pass.rate - 1] == 0xFF {
            pass.rate -= 1;
        }
    }
    CodedBlock {
        stopped_early: false,
        resume: None,
        data,
        passes,
        num_bitplanes: nplanes,
    }
}

/// Stripe-oriented scan (D.1): 4-row stripes, column by column within each stripe.
#[cfg(test)]
#[inline]
fn for_each_stripe_coeff(w: usize, h: usize, mut f: impl FnMut(usize, usize)) {
    for y0 in (0..h).step_by(4) {
        let y1 = (y0 + 4).min(h);
        for x in 0..w {
            for y in y0..y1 {
                f(x, y);
            }
        }
    }
}

#[cfg(test)]
#[inline]
fn has_sig_neighbour(flags: &[u8], i: usize, fw: usize) -> bool {
    let s = |j: usize| flags[j] & SIG;
    (s(i - fw - 1)
        | s(i - fw)
        | s(i - fw + 1)
        | s(i - 1)
        | s(i + 1)
        | s(i + fw - 1)
        | s(i + fw)
        | s(i + fw + 1))
        != 0
}

/// Zero-coding context, Table D.1.
#[cfg(test)]
#[inline]
fn zc_context(flags: &[u8], i: usize, fw: usize, orient: Orient) -> usize {
    let s = |j: usize| (flags[j] & SIG) as u32;
    let h = s(i - 1) + s(i + 1);
    let v = s(i - fw) + s(i + fw);
    let d = s(i - fw - 1) + s(i - fw + 1) + s(i + fw - 1) + s(i + fw + 1);
    match orient {
        Orient::Hh => {
            let hv = h + v;
            match d {
                d if d >= 3 => 8,
                2 => {
                    if hv >= 1 {
                        7
                    } else {
                        6
                    }
                }
                1 => match hv {
                    0 => 3,
                    1 => 4,
                    _ => 5,
                },
                _ => match hv {
                    0 => 0,
                    1 => 1,
                    _ => 2,
                },
            }
        }
        _ => {
            // LL and LH use ΣH as the primary sum; HL swaps H and V (Table D.1). Verified
            // empirically: swapping LH instead breaks OpenJPEG decoding of vertical detail.
            let (h, v) = if orient == Orient::Hl { (v, h) } else { (h, v) };
            match h {
                2 => 8,
                1 => {
                    if v >= 1 {
                        7
                    } else if d >= 1 {
                        6
                    } else {
                        5
                    }
                }
                _ => match v {
                    2 => 4,
                    1 => 3,
                    _ => match d {
                        0 => 0,
                        1 => 1,
                        _ => 2,
                    },
                },
            }
        }
    }
}

/// Codes the sign of a newly significant coefficient (Tables D.2/D.3) and marks it significant.
#[cfg(test)]
#[inline]
fn encode_sign(mq: &mut MqEncoder, flags: &mut [u8], i: usize, fw: usize) {
    let contrib = |j: usize| -> i32 {
        match flags[j] & (SIG | NEG) {
            SIG => 1,
            x if x == SIG | NEG => -1,
            _ => 0,
        }
    };
    let h = (contrib(i - 1) + contrib(i + 1)).clamp(-1, 1);
    let v = (contrib(i - fw) + contrib(i + fw)).clamp(-1, 1);
    let (cx, xor) = match (h, v) {
        (1, 1) => (13, 0),
        (1, 0) => (12, 0),
        (1, -1) => (11, 0),
        (0, 1) => (10, 0),
        (0, 0) => (9, 0),
        (0, -1) => (10, 1),
        (-1, 1) => (11, 1),
        (-1, 0) => (12, 1),
        _ => (13, 1),
    };
    let sign = u8::from(flags[i] & NEG != 0);
    mq.encode(cx, sign ^ xor);
    flags[i] |= SIG;
}

/// Decoder reconstruction for magnitude `m` known down to plane `p` (midpoint of the interval).
#[inline]
#[cfg(test)]
fn recon(m: u32, p: u32) -> f64 {
    let known = (m >> p) << p;
    if known == 0 {
        0.0
    } else {
        known as f64 + 0.5 * (1u64 << p) as f64
    }
}

/// Distortion removed when a coefficient becomes significant at plane `p`.
#[inline]
#[cfg(test)]
fn sig_gain(v: f64, m: u32, p: u32) -> f64 {
    let r = recon(m, p);
    v * v - (v - r) * (v - r)
}

/// Distortion removed by refining a coefficient at plane `p`.
#[inline]
#[cfg(test)]
fn ref_gain(v: f64, m: u32, p: u32) -> f64 {
    let before = v - recon(m, p + 1);
    let after = v - recon(m, p);
    before * before - after * after
}

pub(crate) mod fast;

#[cfg(test)]
mod tests {
    use super::*;

    /// The fast coder must produce exactly the reference codeword and pass table.
    #[test]
    fn fast_matches_reference_byte_for_byte() {
        let mut seed = 12345u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for trial in 0..300 {
            let w = 1 + (rnd() % 32) as usize;
            let h = 1 + (rnd() % 32) as usize;
            let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][trial % 4];
            let sparsity = rnd() % 4;
            let vals: Vec<f32> = (0..w * h)
                .map(|_| {
                    let r = rnd();
                    if r % 4 < sparsity {
                        0.0
                    } else {
                        ((r >> 8) % 4000) as f32 / 3.7 - 540.0
                    }
                })
                .collect();
            let a = encode_block(&vals, w, h, orient, None);
            let b = encode_block_reference(&vals, w, h, orient);
            assert_eq!(a.data, b.data, "trial {trial} {w}×{h} {orient:?}");
            assert_eq!(a.num_bitplanes, b.num_bitplanes);
            assert_eq!(a.passes.len(), b.passes.len());
            for (x, y) in a.passes.iter().zip(&b.passes) {
                assert_eq!(x.rate, y.rate);
                // Distortion is a rate-control estimate (f32 sums in the fast coder).
                assert!((x.distortion - y.distortion).abs() <= 1e-3 * (1.0 + y.distortion.abs()));
            }
        }
    }

    /// Stopping early and resuming with a lower threshold gives exactly what coding with the
    /// lower threshold from the start gives.
    #[test]
    fn resuming_equals_coding_in_one_go() {
        let mut seed = 777u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut resumed = 0;
        for trial in 0..300 {
            let w = 1 + (rnd() % 32) as usize;
            let h = 1 + (rnd() % 32) as usize;
            let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][trial % 4];
            let vals: Vec<f32> = (0..w * h)
                .map(|_| {
                    let r = rnd();
                    // Laplacian-ish: mostly small, some large.
                    let m = ((r >> 8) % 1000) as f32 / 10.0;
                    let m = if r % 7 == 0 { m * 30.0 } else { m };
                    if r & 1 == 0 { m } else { -m }
                })
                .collect();
            let (hi, lo) = (2000.0 + (rnd() % 5000) as f64, 1.0 + (rnd() % 400) as f64);
            let first = encode_block(&vals, w, h, orient, Some(hi));
            let resumed_block = resume_block(&vals, w, h, orient, Some(lo), first.clone());
            let direct = encode_block(&vals, w, h, orient, Some(lo));
            if first.stopped_early {
                resumed += 1;
            }
            assert_eq!(
                resumed_block.data,
                direct.data,
                "trial {trial} {w}x{h} first {} passes stopped {} plane {:?}, resumed {} direct {} nbp {}",
                first.passes.len(),
                first.stopped_early,
                first.resume.as_ref().map(|r| r.plane),
                resumed_block.passes.len(),
                direct.passes.len(),
                direct.num_bitplanes
            );
            assert_eq!(resumed_block.stopped_early, direct.stopped_early);
            assert_eq!(resumed_block.passes.len(), direct.passes.len());
            for (x, y) in resumed_block.passes.iter().zip(&direct.passes) {
                assert_eq!(x.rate, y.rate);
                assert_eq!(x.distortion, y.distortion);
            }
            // And resuming all the way down gives the full codeword.
            let full = resume_block(&vals, w, h, orient, None, first);
            assert_eq!(full.data, encode_block(&vals, w, h, orient, None).data);
        }
        assert!(
            resumed > 50,
            "the test should exercise resuming ({resumed})"
        );
    }

    #[test]
    fn zero_block_codes_nothing() {
        let b = encode_block(&[0.0; 64], 8, 8, Orient::Hh, None);
        assert!(b.passes.is_empty() && b.data.is_empty() && b.num_bitplanes == 0);
    }

    #[test]
    fn pass_count_rates_and_distortion_are_consistent() {
        let vals: Vec<f32> = (0..32 * 32)
            .map(|i| (((i * 7919) % 401) as f32 - 200.0) * 0.37)
            .collect();
        let b = encode_block(&vals, 32, 32, Orient::Hl, None);
        assert_eq!(b.passes.len() as u32, 3 * b.num_bitplanes - 2);
        assert!(
            b.passes.windows(2).all(|w| w[0].rate <= w[1].rate),
            "rates are cumulative"
        );
        assert_eq!(b.passes.last().unwrap().rate, b.data.len());
        let total: f64 = b.passes.iter().map(|p| p.distortion).sum();
        let energy: f64 = vals.iter().map(|v| (*v as f64).powi(2)).sum();
        assert!(
            total > 0.9 * energy && total <= energy * 1.0001,
            "{total} vs {energy}"
        );
    }
}
