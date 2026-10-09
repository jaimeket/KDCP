//! MQ arithmetic coder (ISO/IEC 15444-1 Annex C). The encoder is used by Tier-1; the decoder
//! exists to test the encoder (and later the GPU port) without a full codestream.

use std::hint::select_unpredictable;

/// Probability state table: (Qe, NMPS, NLPS, SWITCH), Table C.2.
pub const QE: [(u32, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0AC1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1C01, 13, 20, false),
    (0x1601, 29, 21, false),
    (0x5601, 15, 14, true),
    (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),
    (0x4801, 18, 16, false),
    (0x3801, 19, 17, false),
    (0x3401, 20, 18, false),
    (0x3001, 21, 19, false),
    (0x2801, 22, 19, false),
    (0x2401, 23, 20, false),
    (0x2201, 24, 21, false),
    (0x1C01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0AC1, 31, 28, false),
    (0x09C1, 32, 29, false),
    (0x08A1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02A1, 36, 33, false),
    (0x0221, 37, 34, false),
    (0x0141, 38, 35, false),
    (0x0111, 39, 36, false),
    (0x0085, 40, 37, false),
    (0x0049, 41, 38, false),
    (0x0025, 42, 39, false),
    (0x0015, 43, 40, false),
    (0x0009, 44, 41, false),
    (0x0005, 45, 42, false),
    (0x0001, 45, 43, false),
    (0x5601, 46, 46, false),
];

/// Number of Tier-1 contexts: 9 ZC, 5 SC, 3 MR, run-length, uniform.
pub const NUM_CTX: usize = 19;
pub const CTX_RL: usize = 17;
pub const CTX_UNI: usize = 18;

/// Context state: probability index and current MPS.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ctx {
    pub index: u8,
    pub mps: u8,
}

/// The initial states of Table D.7: uniform → 46, run-length → 3, ZC context 0 → 4.
pub fn initial_contexts() -> [Ctx; NUM_CTX] {
    let mut c = [Ctx::default(); NUM_CTX];
    c[CTX_UNI].index = 46;
    c[CTX_RL].index = 3;
    c[0].index = 4;
    c
}

/// Combined (probability index, MPS) states: entry `2·index + mps` holds Qe and the next
/// combined state after coding an MPS or an LPS (the LPS entry already applies SWITCH).
const fn build_states() -> [(u32, u8, u8); 94] {
    let mut t = [(0u32, 0u8, 0u8); 94];
    let mut i = 0;
    while i < 47 {
        let (qe, nmps, nlps, switch) = QE[i];
        let mut mps = 0;
        while mps < 2 {
            let lps_mps = if switch { 1 - mps } else { mps };
            t[2 * i + mps as usize] = (qe, 2 * nmps + mps, 2 * nlps + lps_mps);
            mps += 1;
        }
        i += 1;
    }
    t
}
static STATES: [(u32, u8, u8); 94] = build_states();

pub struct MqEncoder {
    a: u32,
    c: u32,
    ct: u32,
    /// Output; `buf[0]` is the dummy byte "before the start" the standard's BP points at.
    buf: Vec<u8>,
    /// Combined state per context (see [`STATES`]).
    state: [u8; NUM_CTX],
}

impl Default for MqEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl MqEncoder {
    #[inline(always)]
    pub fn new() -> Self {
        let mut buf = Vec::with_capacity(4096);
        buf.push(0);
        let mut state = [0u8; NUM_CTX];
        for (s, c) in state.iter_mut().zip(initial_contexts()) {
            *s = 2 * c.index + c.mps;
        }
        MqEncoder {
            a: 0x8000,
            c: 0,
            ct: 12,
            buf,
            state,
        }
    }

    /// Bytes produced so far (the last one can still change through a carry), as OpenJPEG's
    /// `opj_mqc_numbytes` counts them.
    pub fn num_bytes(&self) -> usize {
        self.buf.len() - 1
    }

    /// ENCODE (C.2.2), table-driven and branch-free: the coded symbol takes the upper
    /// sub-interval (C += Qe, A − Qe) when it is the MPS, unless the conditional exchange
    /// (A − Qe < Qe) swaps the two; otherwise the lower one (A = Qe). Real Tier-1 data codes at
    /// about half a bit per symbol, so MPS/LPS branches would mispredict constantly.
    ///
    /// A, C and CT never have their address taken (the byte output path receives and returns
    /// them by value), so they stay in registers across the Tier-1 loops.
    #[inline(always)]
    pub fn encode(&mut self, cx: usize, d: u8) {
        let st = self.state[cx];
        let (qe, next_mps, next_lps) = STATES[st as usize];
        let a = self.a - qe;
        let mps = d == st & 1;
        let upper = (mps ^ (a < qe)) as u32;
        let mask = upper.wrapping_neg();
        let c = self.c + (qe & mask);
        let a = (a & mask) | (qe & !mask);
        let n = a.leading_zeros() - 16; // renormalisation shifts (0 when A ≥ 0x8000)
        let next = select_unpredictable(mps, next_mps, next_lps);
        self.state[cx] = select_unpredictable(n != 0, next, st);
        if n < self.ct {
            self.a = a << n;
            self.c = c << n;
            self.ct -= n;
        } else {
            (self.a, self.c, self.ct) = renorm(&mut self.buf, a, c, self.ct, n);
        }
    }

    /// Terminates the codeword (FLUSH, C.2.9) and returns the bytes (without the dummy).
    #[inline(always)]
    pub fn flush(self) -> Vec<u8> {
        finish(self.buf, self.a, self.c, self.ct)
    }
}

/// FLUSH (C.2.9) for the final register values; returns the bytes without the dummy.
#[inline(never)]
fn finish(mut buf: Vec<u8>, a: u32, c: u32, ct: u32) -> Vec<u8> {
    // SETBITS
    let temp = c + a;
    let mut c = c | 0xFFFF;
    if c >= temp {
        c -= 0x8000;
    }
    let (c, ct) = byte_out(&mut buf, c << ct);
    byte_out(&mut buf, c << ct);
    // A trailing 0xFF is not needed (decoders pad with 0xFF).
    if buf.last() == Some(&0xFF) {
        buf.pop();
    }
    buf.remove(0);
    buf
}

/// RENORME for `n` shifts that reach a byte boundary, in chunks that stop each time CT reaches
/// 0. Returns the new (A, C, CT).
#[cold]
#[inline(never)]
fn renorm(buf: &mut Vec<u8>, mut a: u32, mut c: u32, mut ct: u32, mut n: u32) -> (u32, u32, u32) {
    while n > 0 {
        let s = n.min(ct);
        a <<= s;
        c <<= s;
        ct -= s;
        n -= s;
        if ct == 0 {
            (c, ct) = byte_out(buf, c);
        }
    }
    (a, c, ct)
}

/// BYTEOUT (C.2.5) with carry propagation into the previous byte. Returns the new (C, CT).
#[inline]
fn byte_out(buf: &mut Vec<u8>, mut c: u32) -> (u32, u32) {
    let last = buf.len() - 1;
    if buf[last] == 0xFF {
        buf.push((c >> 20) as u8);
        (c & 0xFFFFF, 7)
    } else if c < 0x8000000 {
        buf.push((c >> 19) as u8);
        (c & 0x7FFFF, 8)
    } else {
        buf[last] = buf[last].wrapping_add(1);
        if buf[last] == 0xFF {
            c &= 0x7FFFFFF;
            buf.push((c >> 20) as u8);
            (c & 0xFFFFF, 7)
        } else {
            buf.push((c >> 19) as u8);
            (c & 0x7FFFF, 8)
        }
    }
}

/// MQ decoder (C.3), for tests.
pub struct MqDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    a: u32,
    c: u32,
    ct: u32,
    pub ctx: [Ctx; NUM_CTX],
}

impl<'a> MqDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut d = MqDecoder {
            data,
            pos: 0,
            a: 0x8000,
            c: 0,
            ct: 0,
            ctx: initial_contexts(),
        };
        d.c = (d.byte(0) as u32) << 16;
        d.byte_in();
        d.c <<= 7;
        d.ct -= 7;
        d.a = 0x8000;
        d
    }

    fn byte(&self, i: usize) -> u8 {
        self.data.get(i).copied().unwrap_or(0xFF)
    }

    fn byte_in(&mut self) {
        if self.byte(self.pos) == 0xFF {
            if self.byte(self.pos + 1) > 0x8F {
                self.c += 0xFF00;
                self.ct = 8;
            } else {
                self.pos += 1;
                self.c += (self.byte(self.pos) as u32) << 9;
                self.ct = 7;
            }
        } else {
            self.pos += 1;
            self.c += (self.byte(self.pos) as u32) << 8;
            self.ct = 8;
        }
    }

    fn renorm(&mut self) {
        loop {
            if self.ct == 0 {
                self.byte_in();
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.a & 0x8000 != 0 {
                break;
            }
        }
    }

    pub fn decode(&mut self, cx: usize) -> u8 {
        let ctx = &mut self.ctx[cx];
        let (qe, nmps, nlps, switch) = QE[ctx.index as usize];
        self.a -= qe;
        let d;
        if (self.c >> 16) < qe {
            // Lower sub-interval (size Qe): the LPS, unless conditionally exchanged.
            if self.a < qe {
                d = ctx.mps;
                ctx.index = nmps;
            } else {
                d = 1 - ctx.mps;
                if switch {
                    ctx.mps ^= 1;
                }
                ctx.index = nlps;
            }
            self.a = qe;
            self.renorm();
        } else {
            // Upper sub-interval (size A − Qe): the MPS, unless conditionally exchanged.
            self.c -= qe << 16;
            if self.a & 0x8000 == 0 {
                if self.a < qe {
                    d = 1 - ctx.mps;
                    if switch {
                        ctx.mps ^= 1;
                    }
                    ctx.index = nlps;
                } else {
                    d = ctx.mps;
                    ctx.index = nmps;
                }
                self.renorm();
            } else {
                d = ctx.mps;
            }
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift for deterministic pseudo-random test data.
    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn round_trips_random_skewed_streams() {
        for trial in 0..50u64 {
            let mut seed = trial * 7919 + 1;
            let n = 1 + (rng(&mut seed) % 20_000) as usize;
            // Skewed per-context probabilities, like real Tier-1 data.
            let symbols: Vec<(usize, u8)> = (0..n)
                .map(|_| {
                    let cx = (rng(&mut seed) % NUM_CTX as u64) as usize;
                    let bias = (cx as u64 * 13) % 100;
                    (cx, u8::from(rng(&mut seed) % 100 < bias))
                })
                .collect();
            let mut enc = MqEncoder::new();
            for &(cx, d) in &symbols {
                enc.encode(cx, d);
            }
            let bytes = enc.flush();
            assert!(
                !bytes.windows(2).any(|w| w[0] == 0xFF && w[1] > 0x8F),
                "no marker codes in the stream"
            );
            let mut dec = MqDecoder::new(&bytes);
            for (i, &(cx, d)) in symbols.iter().enumerate() {
                assert_eq!(dec.decode(cx), d, "trial {trial}, symbol {i}/{n}");
            }
        }
    }

    #[test]
    fn highly_predictable_data_compresses() {
        let mut enc = MqEncoder::new();
        for _ in 0..100_000 {
            enc.encode(5, 0);
        }
        assert!(
            enc.flush().len() < 100,
            "100k MPS symbols should take a few bytes"
        );
    }
}
