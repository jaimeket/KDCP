//! Fast Tier-1: per-coefficient flag words that carry neighbour significance and sign bits
//! (updated when a coefficient becomes significant), and lookup tables for the zero-coding and
//! sign-coding contexts. Produces exactly the same codeword as the reference coder.

use super::super::layout::Orient;
use super::super::mq::{CTX_RL, CTX_UNI, MqEncoder};
use super::{CodedBlock, Pass};

// Neighbour significance bits (bits 0..8) and neighbour sign bits for the 4-neighbourhood.
const S_NW: u16 = 1 << 0;
const S_N: u16 = 1 << 1;
const S_NE: u16 = 1 << 2;
const S_W: u16 = 1 << 3;
const S_E: u16 = 1 << 4;
const S_SW: u16 = 1 << 5;
const S_S: u16 = 1 << 6;
const S_SE: u16 = 1 << 7;
const NEIGHBOURS: u16 = 0xff;
const N_NEG: u16 = 1 << 8; // north neighbour is negative
const W_NEG: u16 = 1 << 9;
const E_NEG: u16 = 1 << 10;
const S_NEG: u16 = 1 << 11;
// Own state.
const SIG: u16 = 1 << 12;
const VISITED: u16 = 1 << 13;
const REFINED: u16 = 1 << 14;
const NEG: u16 = 1 << 15;

/// ZC context tables indexed by the 8 neighbour bits: [LL/LH, HL, HH].
pub(crate) static ZC: [[u8; 256]; 3] = build_zc();
/// SC (context, xor) indexed by N/W/E/S significance (4 bits) and their signs (4 bits).
pub(crate) static SC: [(u8, u8); 256] = build_sc();

const fn bit(bits: usize, b: usize) -> u32 {
    ((bits >> b) & 1) as u32
}

const fn zc_of(bits: usize, table: usize) -> u8 {
    let h = bit(bits, 3) + bit(bits, 4);
    let v = bit(bits, 1) + bit(bits, 6);
    let d = bit(bits, 0) + bit(bits, 2) + bit(bits, 5) + bit(bits, 7);
    if table == 2 {
        let hv = h + v;
        return match d {
            0 => match hv {
                0 => 0,
                1 => 1,
                _ => 2,
            },
            1 => match hv {
                0 => 3,
                1 => 4,
                _ => 5,
            },
            2 => {
                if hv >= 1 {
                    7
                } else {
                    6
                }
            }
            _ => 8,
        };
    }
    let (h, v) = if table == 1 { (v, h) } else { (h, v) };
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

const fn build_zc() -> [[u8; 256]; 3] {
    let mut t = [[0u8; 256]; 3];
    let mut table = 0;
    while table < 3 {
        let mut i = 0;
        while i < 256 {
            t[table][i] = zc_of(i, table);
            i += 1;
        }
        table += 1;
    }
    t
}

/// Index: bit0 N sig, bit1 W sig, bit2 E sig, bit3 S sig, bit4 N neg, bit5 W neg, bit6 E neg, bit7 S neg.
const fn build_sc() -> [(u8, u8); 256] {
    let mut t = [(0u8, 0u8); 256];
    let mut i = 0;
    while i < 256 {
        let h = clamp1(contrib(i, 1, 5) + contrib(i, 2, 6));
        let v = clamp1(contrib(i, 0, 4) + contrib(i, 3, 7));
        t[i] = match (h, v) {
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
        i += 1;
    }
    t
}

const fn contrib(i: usize, sig: usize, neg: usize) -> i32 {
    if (i >> sig) & 1 == 0 {
        0
    } else if (i >> neg) & 1 == 1 {
        -1
    } else {
        1
    }
}

const fn clamp1(x: i32) -> i32 {
    if x > 1 {
        1
    } else if x < -1 {
        -1
    } else {
        x
    }
}

#[inline(always)]
fn sc_index(f: u16) -> usize {
    ((f & S_N != 0) as usize)
        | (((f & S_W != 0) as usize) << 1)
        | (((f & S_E != 0) as usize) << 2)
        | (((f & S_S != 0) as usize) << 3)
        | (((f & N_NEG != 0) as usize) << 4)
        | (((f & W_NEG != 0) as usize) << 5)
        | (((f & E_NEG != 0) as usize) << 6)
        | (((f & S_NEG != 0) as usize) << 7)
}

/// Flags in stripe-column order: one `u64` per column of a 4-row stripe, lane `r` (16 bits)
/// holding row `r`. Columns and stripes are padded by one on every side so neighbour updates
/// need no bounds checks. A whole column can be tested with one load and mask.
struct Flags {
    cols: Vec<u64>,
    /// Columns per stripe including the padding (w + 2).
    cw: usize,
}

const fn lanes(bits: u16) -> u64 {
    (bits as u64) * 0x0001_0001_0001_0001
}
const SIG4: u64 = lanes(SIG);
const NEIGHBOURS4: u64 = lanes(NEIGHBOURS);
const RL_BLOCKERS4: u64 = lanes(SIG | VISITED | NEIGHBOURS);
const VISITED4: u64 = lanes(VISITED);
const ONE4: u64 = lanes(1);

/// Bit 0 of each lane set where the lane has `bit` (a single flag bit) set.
#[inline(always)]
const fn lane_bit(col: u64, bit: u16) -> u64 {
    (col >> bit.trailing_zeros()) & ONE4
}

/// Bit 0 of each lane set where the lane has any significant neighbour.
#[inline(always)]
const fn lane_has_neighbour(col: u64) -> u64 {
    // Each lane's neighbour byte plus 0xFF carries into bit 8 iff it is non-zero; lanes are
    // 16 bits wide so nothing crosses into the next lane.
    (((col & NEIGHBOURS4) + lanes(0xFF)) >> 8) & ONE4
}

/// Lanes `0..rows` (bit 0 of each).
#[inline(always)]
const fn row_lanes(rows: usize) -> u64 {
    ONE4 >> (16 * (4 - rows))
}

impl Flags {
    /// Column index of stripe `s`, column `x` (unpadded coordinates).
    #[inline(always)]
    fn ci(&self, s: usize, x: usize) -> usize {
        (s + 1) * self.cw + x + 1
    }

    #[inline(always)]
    fn get(&self, ci: usize, r: usize) -> u16 {
        (self.cols[ci] >> (16 * r)) as u16
    }

    #[inline(always)]
    fn or(&mut self, ci: usize, r: usize, bits: u16) {
        self.cols[ci] |= (bits as u64) << (16 * r);
    }

    /// Marks row `r` of column `ci` significant and tells its eight neighbours.
    #[inline(always)]
    fn set_significant(&mut self, ci: usize, r: usize) {
        let neg = self.get(ci, r) & NEG != 0;
        let (up, down) = (ci - self.cw, ci + self.cw); // same column, stripe above/below
        self.or(ci, r, SIG);
        // North neighbour (row r−1) learns its south is significant.
        let (nci, nr) = if r == 0 { (up, 3) } else { (ci, r - 1) };
        self.or(nci, nr, S_S | if neg { S_NEG } else { 0 });
        self.or(nci - 1, nr, S_SE);
        self.or(nci + 1, nr, S_SW);
        // South neighbour (row r+1).
        let (sci, sr) = if r == 3 { (down, 0) } else { (ci, r + 1) };
        self.or(sci, sr, S_N | if neg { N_NEG } else { 0 });
        self.or(sci - 1, sr, S_NE);
        self.or(sci + 1, sr, S_NW);
        // West and east neighbours (same row).
        self.or(ci - 1, r, S_E | if neg { E_NEG } else { 0 });
        self.or(ci + 1, r, S_W | if neg { W_NEG } else { 0 });
    }
}

/// Predicted slope decay from one bit-plane to the next, for early stopping. Measured on real
/// footage (GPUa.md): 0.25 gave the best speed for about 0.1 dB. `KDCP_J2K_DECAY` overrides it
/// for tuning.
pub(crate) fn decay() -> f64 {
    static D: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *D.get_or_init(|| {
        std::env::var("KDCP_J2K_DECAY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.25)
    })
}

/// Σ v², in f32 lanes (independent accumulators vectorise) summed in f64 per chunk.
fn energy(absval: &[f32]) -> f64 {
    let (chunks, rest) = absval.as_chunks::<8>();
    let mut total: f64 = rest.iter().map(|&v| (v as f64) * (v as f64)).sum();
    for group in chunks.chunks(16) {
        let mut acc = [0f32; 8];
        for c in group {
            for i in 0..8 {
                acc[i] += c[i] * c[i];
            }
        }
        total += acc.iter().map(|&a| a as f64).sum::<f64>();
    }
    total
}

pub fn encode_block(
    values: &[f32],
    w: usize,
    h: usize,
    orient: Orient,
    stop_below: Option<f64>,
) -> CodedBlock {
    // |v| in f32 and its integer magnitude.
    let absval: Vec<f32> = values.iter().map(|v| v.abs()).collect();
    let mags: Vec<u32> = absval.iter().map(|&a| a as u32).collect();
    let max = mags.iter().fold(0, |m, &v| m.max(v));
    if max == 0 {
        return CodedBlock::default();
    }
    let nplanes = 32 - max.leading_zeros();
    let zc = &ZC[match orient {
        Orient::Ll | Orient::Lh => 0,
        Orient::Hl => 1,
        Orient::Hh => 2,
    }];
    let stripes = h.div_ceil(4);
    let mut fl = Flags {
        cols: vec![0u64; (stripes + 2) * (w + 2)],
        cw: w + 2,
    };
    for (y, row) in values.chunks_exact(w).enumerate() {
        let base = fl.ci(y / 4, 0);
        let shift = 16 * (y % 4);
        for (c, v) in fl.cols[base..base + w].iter_mut().zip(row) {
            *c |= (u64::from(*v < 0.0) * NEG as u64) << shift;
        }
    }
    // |v| in f32. Distortion gains are linear in the coefficient's position t inside its
    // quantisation interval (see `sig_gain`/`ref_gain` in t1.rs):
    //   significance at plane p:  4^p · (3t − 2.25),          t = |v| / 2^p ∈ [1, 2)
    //   refinement at plane p:    4^p · (t′ − 1.25) if bit=1,  4^p · (0.75 − t′) if bit=0,
    //                             t′ = (|v| − known bits above p) / 2^p ∈ [0, 2)
    // so each pass sums cheap f32 terms and scales by 4^p once.
    // Per stripe column: the largest magnitude among its rows (run-length mode test).
    let mut colmax = vec![0u32; stripes * w];
    for (y, row) in mags.chunks_exact(w).enumerate() {
        let cm = &mut colmax[(y / 4) * w..(y / 4 + 1) * w];
        for (m, &v) in cm.iter_mut().zip(row) {
            *m = (*m).max(v);
        }
    }
    let mut mq = MqEncoder::new();
    let mut passes = Vec::with_capacity(3 * nplanes as usize);

    // Distortion still removable by later passes: starts at the block's energy, minus each
    // pass's gain. Used for the early-stop bound below.
    let mut remaining: f64 = if stop_below.is_some() {
        energy(&absval)
    } else {
        0.0
    };
    for p in (0..nplanes).rev() {
        let plane_start = (passes.len(), mq.num_bytes());
        let inv = 1.0 / (1u32 << p) as f32;
        let scale = 4f64.powi(p as i32);
        if p != nplanes - 1 {
            // Significance propagation.
            let mut dist = 0.0f32;
            for st in 0..stripes {
                let rows = (h - 4 * st).min(4);
                for x in 0..w {
                    let ci = fl.ci(st, x);
                    if fl.cols[ci] & NEIGHBOURS4 == 0 {
                        continue; // nothing in this column has a significant neighbour
                    }
                    // Visit eligible rows (not significant, some significant neighbour) in
                    // order. Coding row r can make row r+1 eligible, so recompute each time.
                    let mut todo = row_lanes(rows);
                    loop {
                        let col = fl.cols[ci];
                        let elig = lane_has_neighbour(col) & !lane_bit(col, SIG) & todo;
                        if elig == 0 {
                            break;
                        }
                        let r = elig.trailing_zeros() as usize / 16;
                        todo &= !((1u64 << (16 * r + 1)) - 1);
                        let f = fl.get(ci, r);
                        let k = (4 * st + r) * w + x;
                        let bit = ((mags[k] >> p) & 1) as u8;
                        mq.encode(zc[(f & NEIGHBOURS) as usize] as usize, bit);
                        if bit == 1 {
                            let (cx, xor) = SC[sc_index(f)];
                            mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                            fl.set_significant(ci, r);
                            dist += 3.0 * absval[k] * inv - 2.25;
                        }
                        fl.or(ci, r, VISITED);
                    }
                }
            }
            passes.push(Pass {
                rate: mq.num_bytes() + 3,
                distortion: dist as f64 * scale,
            });

            // Magnitude refinement.
            let mut dist = 0.0f32;
            for st in 0..stripes {
                for x in 0..w {
                    let ci = fl.ci(st, x);
                    if fl.cols[ci] & SIG4 == 0 {
                        continue;
                    }
                    let col = fl.cols[ci];
                    let mut elig = lane_bit(col, SIG) & !lane_bit(col, VISITED);
                    while elig != 0 {
                        let r = elig.trailing_zeros() as usize / 16;
                        elig &= elig - 1;
                        let f = fl.get(ci, r);
                        let cx = if f & REFINED != 0 {
                            16
                        } else if f & NEIGHBOURS != 0 {
                            15
                        } else {
                            14
                        };
                        let k = (4 * st + r) * w + x;
                        let bit = (mags[k] >> p) & 1;
                        mq.encode(cx, bit as u8);
                        fl.or(ci, r, REFINED);
                        let t = (absval[k] - ((mags[k] >> (p + 1)) << (p + 1)) as f32) * inv;
                        // bit 1: t − 1.25, bit 0: 0.75 − t.
                        dist += bit as f32 * (2.0 * t - 2.0) + 0.75 - t;
                    }
                }
            }
            passes.push(Pass {
                rate: mq.num_bytes() + 3,
                distortion: dist as f64 * scale,
            });
        }

        // Cleanup. Also clears the VISITED marks.
        let mut dist = 0.0f32;
        for st in 0..stripes {
            let rows = (h - 4 * st).min(4);
            for x in 0..w {
                let ci = fl.ci(st, x);
                let col = fl.cols[ci];
                // Rows still to code: neither significant nor visited by significance
                // propagation. The VISITED marks are cleared for the next bit-plane.
                let mut need = row_lanes(rows) & !(lane_bit(col, SIG) | lane_bit(col, VISITED));
                fl.cols[ci] = col & !VISITED4;
                if need == 0 {
                    continue;
                }
                if rows == 4 && col & RL_BLOCKERS4 == 0 {
                    // Run-length mode. No row is significant, so no bit above p is set and
                    // "a 1 at plane p" is "the column's maximum magnitude ≥ 2^p".
                    if colmax[st * w + x] >> p == 0 {
                        mq.encode(CTX_RL, 0);
                        continue;
                    }
                    let k0 = 4 * st * w + x;
                    let r = (0..4).find(|&r| mags[k0 + r * w] >> p != 0).unwrap_or(3);
                    mq.encode(CTX_RL, 1);
                    mq.encode(CTX_UNI, (r >> 1) as u8);
                    mq.encode(CTX_UNI, (r & 1) as u8);
                    let f = fl.get(ci, r);
                    let (cx, xor) = SC[sc_index(f)];
                    mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                    fl.set_significant(ci, r);
                    dist += 3.0 * absval[k0 + r * w] * inv - 2.25;
                    need &= !((1u64 << (16 * r + 1)) - 1);
                }
                while need != 0 {
                    let r = need.trailing_zeros() as usize / 16;
                    need &= need - 1;
                    let f = fl.get(ci, r);
                    let k = (4 * st + r) * w + x;
                    let bit = ((mags[k] >> p) & 1) as u8;
                    mq.encode(zc[(f & NEIGHBOURS) as usize] as usize, bit);
                    if bit == 1 {
                        let (cx, xor) = SC[sc_index(f)];
                        mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                        fl.set_significant(ci, r);
                        dist += 3.0 * absval[k] * inv - 2.25;
                    }
                }
            }
        }
        passes.push(Pass {
            rate: mq.num_bytes() + 3,
            distortion: dist as f64 * scale,
        });
        if let Some(t) = stop_below {
            let plane_gain = passes[plane_start.0..]
                .iter()
                .map(|p| p.distortion)
                .sum::<f64>();
            remaining -= plane_gain;
            let plane_bytes = (mq.num_bytes() - plane_start.1).max(1) as f64;
            let bound = remaining / plane_bytes;
            let predicted = plane_gain / plane_bytes * decay();
            if p > 0 && bound.min(predicted) < t {
                break;
            }
        }
    }

    let data = mq.flush();
    for pass in &mut passes {
        pass.rate = pass.rate.min(data.len());
        if pass.rate > 1 && data[pass.rate - 1] == 0xFF {
            pass.rate -= 1;
        }
    }
    CodedBlock {
        data,
        passes,
        num_bitplanes: nplanes,
    }
}
