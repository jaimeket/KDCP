//! Fast Tier-1: per-coefficient flag words that carry neighbour significance and sign bits
//! (updated when a coefficient becomes significant), and lookup tables for the zero-coding and
//! sign-coding contexts. Produces exactly the same codeword as the reference coder.

use super::super::layout::Orient;
use super::super::mq::{CTX_RL, CTX_UNI, MqEncoder};
use super::{CodedBlock, Pass, Resume};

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
/// SC (context, xor) indexed directly by the low 12 flag bits (8 neighbour-significance bits,
/// then the N/W/E/S sign bits), so no bits need gathering per significant coefficient.
static SC12: [(u8, u8); 4096] = build_sc12();

const fn build_sc12() -> [(u8, u8); 4096] {
    let mut t = [(0u8, 0u8); 4096];
    let mut f = 0;
    while f < 4096 {
        t[f] = SC[sc_index(f as u16)];
        f += 1;
    }
    t
}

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
const fn sc_index(f: u16) -> usize {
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
const NEIGHBOURS4: u64 = lanes(NEIGHBOURS);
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

/// Bit `i` set where `pred(cols[i])` holds (`cols.len()` ≤ 64). Branch-free, so the passes walk
/// only the active columns with `trailing_zeros` instead of testing each one (about 40% of
/// column visits per pass are empty and hard to predict).
#[inline(always)]
fn active_mask(cols: &[u64], pred: impl Fn(u64) -> bool) -> u64 {
    debug_assert!(cols.len() <= 64);
    let mut m = 0u64;
    for (i, &c) in cols.iter().enumerate() {
        m |= u64::from(pred(c)) << i;
    }
    m
}

/// Lanes `0..rows` (bit 0 of each).
#[inline(always)]
const fn row_lanes(rows: usize) -> u64 {
    ONE4 >> (16 * (4 - rows))
}

/// What becoming significant at row `r` (sign `neg`) sets in its own column, the west column and
/// the east column (rows r−1..r+1 inside the stripe), indexed `[r][neg]`. Rows outside the
/// stripe (r−1 < 0, r+1 > 3) are handled separately.
struct SigMasks {
    own: [[u64; 2]; 4],
    west: [[u64; 2]; 4],
    east: [[u64; 2]; 4],
}

const fn at(bits: u16, row: usize) -> u64 {
    (bits as u64) << (16 * row)
}

const fn sig_masks() -> SigMasks {
    let mut m = SigMasks {
        own: [[0; 2]; 4],
        west: [[0; 2]; 4],
        east: [[0; 2]; 4],
    };
    let mut r = 0;
    while r < 4 {
        let mut neg = 0;
        while neg < 2 {
            let n = neg == 1;
            let mut own = at(SIG, r);
            let mut west = at(S_E | if n { E_NEG } else { 0 }, r);
            let mut east = at(S_W | if n { W_NEG } else { 0 }, r);
            if r > 0 {
                own |= at(S_S | if n { S_NEG } else { 0 }, r - 1);
                west |= at(S_SE, r - 1);
                east |= at(S_SW, r - 1);
            }
            if r < 3 {
                own |= at(S_N | if n { N_NEG } else { 0 }, r + 1);
                west |= at(S_NE, r + 1);
                east |= at(S_NW, r + 1);
            }
            m.own[r][neg] = own;
            m.west[r][neg] = west;
            m.east[r][neg] = east;
            neg += 1;
        }
        r += 1;
    }
    m
}

static SIG_MASKS: SigMasks = sig_masks();

impl Flags {
    /// Row `r` of column `ci` becomes significant: updates every *other* column in memory and
    /// returns the bits for the column itself, which the caller keeps in a register.
    #[inline(always)]
    fn significant_except_own(&mut self, ci: usize, r: usize, neg: bool) -> u64 {
        let n = neg as usize;
        self.cols[ci - 1] |= SIG_MASKS.west[r][n];
        self.cols[ci + 1] |= SIG_MASKS.east[r][n];
        if r == 0 {
            let up = ci - self.cw;
            self.cols[up] |= ((S_S | if neg { S_NEG } else { 0 }) as u64) << 48;
            self.cols[up - 1] |= (S_SE as u64) << 48;
            self.cols[up + 1] |= (S_SW as u64) << 48;
        } else if r == 3 {
            let down = ci + self.cw;
            self.cols[down] |= (S_N | if neg { N_NEG } else { 0 }) as u64;
            self.cols[down - 1] |= S_NE as u64;
            self.cols[down + 1] |= S_NW as u64;
        }
        SIG_MASKS.own[r][n]
    }

    /// Column index of stripe `s`, column `x` (unpadded coordinates).
    #[inline(always)]
    fn ci(&self, s: usize, x: usize) -> usize {
        (s + 1) * self.cw + x + 1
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
    code(values, w, h, orient, stop_below, None)
}

/// Continues a block that stopped early (`prev` must come from coding the same `values`) down
/// to the new early-stop threshold. The result is what coding with that threshold from the
/// start would have given.
pub fn resume_block(
    values: &[f32],
    w: usize,
    h: usize,
    orient: Orient,
    stop_below: Option<f64>,
    prev: CodedBlock,
) -> CodedBlock {
    match &prev.resume {
        Some(r) if stop_below.is_none_or(|t| r.estimate >= t) => {
            let r = prev.resume.expect("matched");
            code(values, w, h, orient, stop_below, Some(*r))
        }
        _ => prev,
    }
}

fn code(
    values: &[f32],
    w: usize,
    h: usize,
    orient: Orient,
    stop_below: Option<f64>,
    resume: Option<Resume>,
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
    let mut stopped_early = false;
    let (mut mq, mut passes, mut remaining, top) = match resume {
        Some(r) => {
            rebuild_flags(&mut fl, &mags, values, w, r.plane);
            (r.mq, r.passes, r.remaining, r.plane)
        }
        // Distortion still removable by later passes: starts at the block's energy, minus
        // each pass's gain. Used for the early-stop bound below.
        None => (
            MqEncoder::new(),
            Vec::with_capacity(3 * nplanes as usize),
            if stop_below.is_some() {
                energy(&absval)
            } else {
                0.0
            },
            nplanes - 1,
        ),
    };
    let mut snapshot = None;
    for p in (0..=top).rev() {
        let plane_start = (passes.len(), mq.num_bytes());
        let inv = 1.0 / (1u32 << p) as f32;
        let scale = 4f64.powi(p as i32);
        if p != nplanes - 1 {
            // Significance propagation.
            let mut dist = 0.0f32;
            for st in 0..stripes {
                let rows = (h - 4 * st).min(4);
                for x0 in (0..w).step_by(64) {
                    let n = (w - x0).min(64);
                    let row0 = fl.ci(st, x0);
                    // Columns where something has a significant neighbour. A column that
                    // becomes significant gives its east neighbour one, so that bit is added
                    // as we go (west and the other stripes are handled elsewhere).
                    let valid = u64::MAX >> (64 - n);
                    let mut active =
                        active_mask(&fl.cols[row0..row0 + n], |c| c & NEIGHBOURS4 != 0);
                    while active != 0 {
                        let xo = active.trailing_zeros() as usize;
                        active &= active - 1;
                        let x = x0 + xo;
                        let ci = row0 + xo;
                        let mut col = fl.cols[ci];
                        // Visit eligible rows (not significant, some significant neighbour) in
                        // order. Coding row r can make row r+1 eligible, so recompute each time.
                        // The column word stays in a register; other columns are updated in memory.
                        let mut todo = row_lanes(rows);
                        loop {
                            let elig = lane_has_neighbour(col) & !lane_bit(col, SIG) & todo;
                            if elig == 0 {
                                break;
                            }
                            let r = elig.trailing_zeros() as usize / 16;
                            todo &= !((1u64 << (16 * r + 1)) - 1);
                            let f = (col >> (16 * r)) as u16;
                            let k = (4 * st + r) * w + x;
                            let bit = ((mags[k] >> p) & 1) as u8;
                            mq.encode(zc[(f & NEIGHBOURS) as usize] as usize, bit);
                            if bit == 1 {
                                let (cx, xor) = SC12[(f & 0xFFF) as usize];
                                mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                                col |= fl.significant_except_own(ci, r, f & NEG != 0);
                                active |= (2u64 << xo) & valid;
                                dist += 3.0 * absval[k] * inv - 2.25;
                            }
                            col |= (VISITED as u64) << (16 * r);
                        }
                        fl.cols[ci] = col;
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
                for x0 in (0..w).step_by(64) {
                    let n = (w - x0).min(64);
                    let row0 = fl.ci(st, x0);
                    // Columns with a row significant before this plane (significant, not
                    // visited). Refinement changes only the column itself.
                    let mut active = active_mask(&fl.cols[row0..row0 + n], |c| {
                        lane_bit(c, SIG) & !lane_bit(c, VISITED) != 0
                    });
                    while active != 0 {
                        let xo = active.trailing_zeros() as usize;
                        active &= active - 1;
                        let x = x0 + xo;
                        let ci = row0 + xo;
                        let mut col = fl.cols[ci];
                        let mut elig = lane_bit(col, SIG) & !lane_bit(col, VISITED);
                        while elig != 0 {
                            let r = elig.trailing_zeros() as usize / 16;
                            elig &= elig - 1;
                            let f = (col >> (16 * r)) as u16;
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
                            col |= (REFINED as u64) << (16 * r);
                            let t = (absval[k] - ((mags[k] >> (p + 1)) << (p + 1)) as f32) * inv;
                            // bit 1: t − 1.25, bit 0: 0.75 − t.
                            dist += bit as f32 * (2.0 * t - 2.0) + 0.75 - t;
                        }
                        fl.cols[ci] = col;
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
            for x0 in (0..w).step_by(64) {
                let n = (w - x0).min(64);
                let row0 = fl.ci(st, x0);
                // Rows still to code per column: neither significant nor visited by
                // significance propagation. They depend only on the column's own state, which
                // coding other columns doesn't change. The VISITED marks are cleared here for
                // the next bit-plane, skipped columns included.
                let mut needs = [0u64; 64];
                let mut active = 0u64;
                let rl = row_lanes(rows);
                for (i, (c, nd)) in fl.cols[row0..row0 + n]
                    .iter_mut()
                    .zip(&mut needs)
                    .enumerate()
                {
                    let need = rl & !(lane_bit(*c, SIG) | lane_bit(*c, VISITED));
                    *nd = need;
                    *c &= !VISITED4;
                    active |= u64::from(need != 0) << i;
                }
                while active != 0 {
                    let xo = active.trailing_zeros() as usize;
                    active &= active - 1;
                    let x = x0 + xo;
                    let ci = row0 + xo;
                    // The column word stays in a register and is written back once.
                    let mut need = needs[xo];
                    let mut col = fl.cols[ci];
                    'column: {
                        // Run-length mode needs all 4 rows uncoded (so none significant or
                        // visited) and no significant neighbour.
                        if need == ONE4 && col & NEIGHBOURS4 == 0 {
                            // Run-length mode. No row is significant, so no bit above p is set and
                            // "a 1 at plane p" is "the column's maximum magnitude ≥ 2^p".
                            if colmax[st * w + x] >> p == 0 {
                                mq.encode(CTX_RL, 0);
                                break 'column;
                            }
                            let k0 = 4 * st * w + x;
                            let r = (0..4).find(|&r| mags[k0 + r * w] >> p != 0).unwrap_or(3);
                            mq.encode(CTX_RL, 1);
                            mq.encode(CTX_UNI, (r >> 1) as u8);
                            mq.encode(CTX_UNI, (r & 1) as u8);
                            let f = (col >> (16 * r)) as u16;
                            let (cx, xor) = SC12[(f & 0xFFF) as usize];
                            mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                            col |= fl.significant_except_own(ci, r, f & NEG != 0);
                            dist += 3.0 * absval[k0 + r * w] * inv - 2.25;
                            need &= !((1u64 << (16 * r + 1)) - 1);
                        }
                        while need != 0 {
                            let r = need.trailing_zeros() as usize / 16;
                            need &= need - 1;
                            let f = (col >> (16 * r)) as u16;
                            let k = (4 * st + r) * w + x;
                            let bit = ((mags[k] >> p) & 1) as u8;
                            mq.encode(zc[(f & NEIGHBOURS) as usize] as usize, bit);
                            if bit == 1 {
                                let (cx, xor) = SC12[(f & 0xFFF) as usize];
                                mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                                col |= fl.significant_except_own(ci, r, f & NEG != 0);
                                dist += 3.0 * absval[k] * inv - 2.25;
                            }
                        }
                    }
                    fl.cols[ci] = col;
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
            // Both are estimates: the gains are linear approximations, so `remaining` can drift
            // to ≤ 0 and a plane's gain can be ≤ 0 (refinement terms can be negative). Neither
            // means "nothing left to gain", so they don't count as a reason to stop. Treating
            // them as such cost 0.2 dB at 4K (GPUa.md).
            let bound = if remaining > 0.0 {
                remaining / plane_bytes
            } else {
                f64::INFINITY
            };
            let predicted = if plane_gain > 0.0 {
                plane_gain / plane_bytes * decay()
            } else {
                f64::INFINITY
            };
            let estimate = bound.min(predicted);
            if p > 0 && estimate < t {
                stopped_early = true;
                snapshot = Some(Box::new(Resume {
                    mq: mq.clone(),
                    passes: passes.clone(),
                    plane: p - 1,
                    remaining,
                    estimate,
                }));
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
        stopped_early,
        resume: snapshot,
    }
}

/// The flags as they are at the start of bit-plane `p`: significant where a bit above `p` is
/// set, refined where one above `p + 1` is, nothing visited. Signs were set by the caller.
fn rebuild_flags(fl: &mut Flags, mags: &[u32], values: &[f32], w: usize, p: u32) {
    for (k, &m) in mags.iter().enumerate() {
        if m >> (p + 1) == 0 {
            continue;
        }
        let (y, x) = (k / w, k % w);
        let (st, r) = (y / 4, y % 4);
        let ci = fl.ci(st, x);
        let mut own = fl.significant_except_own(ci, r, values[k] < 0.0);
        if m >> (p + 2) != 0 {
            own |= (REFINED as u64) << (16 * r);
        }
        fl.cols[ci] |= own;
    }
}
