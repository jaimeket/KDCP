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

struct Block {
    flags: Vec<u16>,
    fw: usize,
}

impl Block {
    /// Marks coefficient `i` significant and tells its eight neighbours.
    #[inline(always)]
    fn set_significant(&mut self, i: usize) {
        let fw = self.fw;
        let neg = self.flags[i] & NEG != 0;
        self.flags[i] |= SIG;
        self.flags[i - fw - 1] |= S_SE;
        self.flags[i - fw] |= S_S | if neg { S_NEG } else { 0 };
        self.flags[i - fw + 1] |= S_SW;
        self.flags[i - 1] |= S_E | if neg { E_NEG } else { 0 };
        self.flags[i + 1] |= S_W | if neg { W_NEG } else { 0 };
        self.flags[i + fw - 1] |= S_NE;
        self.flags[i + fw] |= S_N | if neg { N_NEG } else { 0 };
        self.flags[i + fw + 1] |= S_NW;
    }
}

/// Codes a block. With `stop_below = Some(s)`, coding stops at a bit-plane boundary once even the
/// most optimistic slope for the remaining planes (all remaining distortion removed for the
/// bytes this plane cost) is below `s`, in this block's unweighted units. Rate control would
/// then discard those planes anyway (see `NativeEncoder`).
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

pub fn encode_block(
    values: &[f32],
    w: usize,
    h: usize,
    orient: Orient,
    stop_below: Option<f64>,
) -> CodedBlock {
    let mags: Vec<u32> = values.iter().map(|v| v.abs() as u32).collect();
    let max = mags.iter().copied().max().unwrap_or(0);
    if max == 0 {
        return CodedBlock::default();
    }
    let nplanes = 32 - max.leading_zeros();
    let zc = &ZC[match orient {
        Orient::Ll | Orient::Lh => 0,
        Orient::Hl => 1,
        Orient::Hh => 2,
    }];
    let fw = w + 2;
    let mut b = Block {
        flags: vec![0u16; fw * (h + 2)],
        fw,
    };
    for (i, v) in values.iter().enumerate() {
        if *v < 0.0 {
            b.flags[(i / w + 1) * fw + i % w + 1] |= NEG;
        }
    }
    let absval: Vec<f64> = values.iter().map(|v| v.abs() as f64).collect();
    let mut mq = MqEncoder::new();
    let mut passes = Vec::with_capacity(3 * nplanes as usize);

    // Distortion still removable by later passes: starts at the block's energy, minus each
    // pass's gain. Used for the early-stop bound below.
    let mut remaining: f64 = absval.iter().map(|v| v * v).sum();
    for p in (0..nplanes).rev() {
        let plane_start = (passes.len(), mq.num_bytes());
        if p != nplanes - 1 {
            // Significance propagation.
            let mut dist = 0.0;
            for y0 in (0..h).step_by(4) {
                let y1 = (y0 + 4).min(h);
                for x in 0..w {
                    for y in y0..y1 {
                        let i = (y + 1) * fw + x + 1;
                        let f = b.flags[i];
                        if f & SIG != 0 || f & NEIGHBOURS == 0 {
                            continue;
                        }
                        let k = y * w + x;
                        let bit = ((mags[k] >> p) & 1) as u8;
                        mq.encode(zc[(f & NEIGHBOURS) as usize] as usize, bit);
                        if bit == 1 {
                            let (cx, xor) = SC[sc_index(f)];
                            mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                            b.set_significant(i);
                            dist += super::sig_gain(absval[k], mags[k], p);
                        }
                        b.flags[i] |= VISITED;
                    }
                }
            }
            passes.push(Pass {
                rate: mq.num_bytes() + 3,
                distortion: dist,
            });

            // Magnitude refinement.
            let mut dist = 0.0;
            for y0 in (0..h).step_by(4) {
                let y1 = (y0 + 4).min(h);
                for x in 0..w {
                    for y in y0..y1 {
                        let i = (y + 1) * fw + x + 1;
                        let f = b.flags[i];
                        if f & (SIG | VISITED) != SIG {
                            continue;
                        }
                        let cx = if f & REFINED != 0 {
                            16
                        } else if f & NEIGHBOURS != 0 {
                            15
                        } else {
                            14
                        };
                        let k = y * w + x;
                        mq.encode(cx, ((mags[k] >> p) & 1) as u8);
                        b.flags[i] |= REFINED;
                        dist += super::ref_gain(absval[k], mags[k], p);
                    }
                }
            }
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
                let i0 = (y0 + 1) * fw + x + 1;
                let mut start = 0;
                if rows == 4
                    && (b.flags[i0]
                        | b.flags[i0 + fw]
                        | b.flags[i0 + 2 * fw]
                        | b.flags[i0 + 3 * fw])
                        & (SIG | VISITED | NEIGHBOURS)
                        == 0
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
                            let i = i0 + k * fw;
                            let f = b.flags[i];
                            let (cx, xor) = SC[sc_index(f)];
                            mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                            b.set_significant(i);
                            let kk = (y0 + k) * w + x;
                            dist += super::sig_gain(absval[kk], mags[kk], p);
                            start = k + 1;
                        }
                    }
                }
                for k in start..rows {
                    let i = i0 + k * fw;
                    let f = b.flags[i];
                    if f & (SIG | VISITED) != 0 {
                        continue;
                    }
                    let kk = (y0 + k) * w + x;
                    let bit = ((mags[kk] >> p) & 1) as u8;
                    mq.encode(zc[(f & NEIGHBOURS) as usize] as usize, bit);
                    if bit == 1 {
                        let (cx, xor) = SC[sc_index(f)];
                        mq.encode(cx as usize, u8::from(f & NEG != 0) ^ xor);
                        b.set_significant(i);
                        dist += super::sig_gain(absval[kk], mags[kk], p);
                    }
                }
            }
        }
        passes.push(Pass {
            rate: mq.num_bytes() + 3,
            distortion: dist,
        });
        for f in b.flags.iter_mut() {
            *f &= !VISITED;
        }
        // Early stop (only with a hint): lower planes never cost fewer bytes than this one, and
        // can remove at most `remaining`, so their best possible slope is remaining / bytes.
        // If even that is below the threshold, rate control cannot want them.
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
