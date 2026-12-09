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

/// Context records, indexed by the combined state:
/// `Qe | MPS << 16 | next-MPS state << 17 | next-LPS state << 24 | Qe·2ⁿ << 32 | n << 48`,
/// where `n` renormalises Qe. A context holds its record, so Qe needs one load, the lower
/// sub-interval's renormalised A is a constant, and both successor records can be fetched before
/// the symbol's renormalisation is known. Padded to 128 entries so a 7-bit index needs no
/// bounds check.
const fn build_records() -> [u64; 128] {
    let mut r = [0u64; 128];
    let mut s = 0;
    while s < 94 {
        let (qe, nm, nl) = STATES[s];
        let n = qe.leading_zeros() - 16;
        r[s] = qe as u64
            | ((s as u64 & 1) << 16)
            | ((nm as u64) << 17)
            | ((nl as u64) << 24)
            | (((qe << n) as u64) << 32)
            | ((n as u64) << 48);
        s += 1;
    }
    r
}
static RECORDS: [u64; 128] = build_records();

/// Context slots, a power of two so `cx & (SLOTS - 1)` needs no bounds check.
const SLOTS: usize = 32;

#[derive(Clone, Debug)]
pub struct MqEncoder {
    a: u32,
    /// C, 64 bits wide: renormalisation shifts it straight away and the byte output catches up
    /// when CT goes ≤ 0, using `C >> −CT` (the register as it was when CT reached 0).
    c: u64,
    /// Bits left before the next byte output; ≤ 0 only inside `encode`.
    ct: i32,
    /// Output bytes; `buf[0]` is the dummy byte "before the start" the standard's BP points at.
    buf: Vec<u8>,
    /// Record per context (see [`RECORDS`]).
    state: [u64; SLOTS],
}

impl Default for MqEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl MqEncoder {
    #[inline(always)]
    pub fn new() -> Self {
        let mut state = [0u64; SLOTS];
        for (s, c) in state.iter_mut().zip(initial_contexts()) {
            *s = RECORDS[(2 * c.index + c.mps) as usize];
        }
        let mut buf = Vec::with_capacity(4096);
        buf.push(0);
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
    /// RENORME shifts A and C by all `n` bits at once; bytes are due only about once every
    /// 16 symbols, so that rare case branches to [`bytes_out`]. A, C and CT never have their
    /// address taken, so they stay in registers.
    #[inline(always)]
    pub fn encode(&mut self, cx: usize, d: u8) {
        #[cfg(feature = "mq-trace")]
        trace::push(cx, d);
        let slot = cx & (SLOTS - 1);
        let rec = self.state[slot];
        let qe = (rec & 0xFFFF) as u32;
        let next_mps = RECORDS[((rec >> 17) & 0x7F) as usize];
        let next_lps = RECORDS[((rec >> 24) & 0x7F) as usize];
        // Both candidate intervals and their renormalisations are computed side by side, so the
        // A dependency chain is: subtract, then (compare | clz, shift), then select.
        let a = self.a - qe;
        let mps = u64::from(d) == (rec >> 16) & 1;
        let upper = mps ^ (a < qe);
        let n_upper = a.leading_zeros() - 16; // 0 when A − Qe ≥ 0x8000
        let n = select_unpredictable(upper, n_upper, ((rec >> 48) & 0xF) as u32);
        self.a = select_unpredictable(upper, a << n_upper, ((rec >> 32) & 0xFFFF) as u32);
        let c = self.c + u64::from(select_unpredictable(upper, qe, 0));
        let next = select_unpredictable(mps, next_mps, next_lps);
        self.state[slot] = select_unpredictable(n != 0, next, rec);
        self.c = c << n;
        self.ct -= n as i32;
        if self.ct <= 0 {
            // The buffer moves in and out by value: passing `&mut self.buf` would make the whole
            // encoder (A, C, CT included) live in memory instead of registers.
            let buf = std::mem::take(&mut self.buf);
            (self.buf, self.c, self.ct) = bytes_out(buf, self.c, self.ct);
        }
    }

    /// Terminates the codeword (FLUSH, C.2.9) and returns the bytes (without the dummy).
    #[inline(always)]
    pub fn flush(self) -> Vec<u8> {
        finish(self.buf, self.a, self.c as u32, self.ct as u32)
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

/// The byte outputs RENORME would have made while shifting: C has been shifted `−ct` bits past
/// the point where CT reached 0. Each BYTEOUT sees the register as it was then (`C >> −ct`), and
/// the remaining shifts are applied after it. Handles carries, 0xFF stuffing and several bytes.
#[cold]
#[inline(never)]
fn bytes_out(mut buf: Vec<u8>, mut c: u64, mut ct: i32) -> (Vec<u8>, u64, i32) {
    while ct <= 0 {
        let extra = (-ct) as u32;
        let (cm, ct_new) = byte_out(&mut buf, (c >> extra) as u32);
        c = u64::from(cm) << extra;
        ct = ct_new as i32 - extra as i32;
    }
    (buf, c, ct)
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

/// Records every symbol the MQ coder encodes on this thread (`mq-trace` feature, for the R3.3
/// GPU probe in GPUa.md): `(cx << 1) | d` per symbol.
#[cfg(feature = "mq-trace")]
pub mod trace {
    use std::cell::RefCell;

    thread_local! {
        static SYMBOLS: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
        static ON: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    }

    #[inline(always)]
    pub(crate) fn push(cx: usize, d: u8) {
        if ON.get() {
            SYMBOLS.with_borrow_mut(|s| s.push(((cx as u16) << 1) | u16::from(d)));
        }
    }

    /// Turns recording on or off for this thread (on by default).
    pub fn enable(on: bool) {
        ON.set(on);
    }

    /// The symbols recorded since the last call.
    pub fn take() -> Vec<u16> {
        SYMBOLS.take()
    }
}
