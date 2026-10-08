// Tier-1 (EBCOT + MQ) on the GPU: one invocation codes one code-block.
// A line-for-line port of `native/t1/fast.rs` (no early stop). Must produce byte-identical
// codewords; distortion is f32 here (f64 on CPU).

struct BlockDesc {
    coeff_offset: u32,
    w: u32,
    h: u32,
    orient_table: u32,   // 0 = LL/LH, 1 = HL, 2 = HH
    out_offset: u32,     // in u32 words
    out_capacity: u32,   // in bytes (excluding the dummy byte)
    flags_offset: u32,   // in u32 words, (w+2)*(h+2)
    pass_offset: u32,    // index into `passes`
    stop_below: f32,     // early-stop threshold (unweighted); <= 0 disables
    decay: f32,          // predicted slope decay per plane (see fast.rs)
    _pad0: u32,
    _pad1: u32,
};

struct PassRec {
    rate: u32,
    dist: f32,
};

struct BlockResult {
    num_bytes: u32,
    num_passes: u32,
    num_bitplanes: u32,
    overflow: u32,
};

@group(0) @binding(0) var<storage, read> coeffs: array<f32>;
@group(0) @binding(1) var<storage, read> blocks: array<BlockDesc>;
@group(0) @binding(2) var<storage, read_write> flags: array<u32>;
@group(0) @binding(3) var<storage, read_write> out: array<u32>;
@group(0) @binding(4) var<storage, read_write> passes: array<PassRec>;
@group(0) @binding(5) var<storage, read_write> results: array<BlockResult>;
@group(0) @binding(6) var<storage, read> luts: array<u32>; // [0..768) ZC, [768..1024) SC
@group(0) @binding(7) var<uniform> num_blocks: vec4<u32>;
@group(0) @binding(8) var<storage, read> order: array<u32>;

// Flag bits (same as fast.rs).
const S_NW: u32 = 1u;
const S_N: u32 = 2u;
const S_NE: u32 = 4u;
const S_W: u32 = 8u;
const S_E: u32 = 16u;
const S_SW: u32 = 32u;
const S_S: u32 = 64u;
const S_SE: u32 = 128u;
const NEIGHBOURS: u32 = 255u;
const N_NEG: u32 = 256u;
const W_NEG: u32 = 512u;
const E_NEG: u32 = 1024u;
const S_NEG: u32 = 2048u;
const SIG: u32 = 4096u;
const VISITED: u32 = 8192u;
const REFINED: u32 = 16384u;
const NEG: u32 = 32768u;

const CTX_RL: u32 = 17u;
const CTX_UNI: u32 = 18u;

const QE: array<u32, 47> = array<u32, 47>(
    0x5601u, 0x3401u, 0x1801u, 0x0AC1u, 0x0521u, 0x0221u, 0x5601u, 0x5401u, 0x4801u, 0x3801u,
    0x3001u, 0x2401u, 0x1C01u, 0x1601u, 0x5601u, 0x5401u, 0x5101u, 0x4801u, 0x3801u, 0x3401u,
    0x3001u, 0x2801u, 0x2401u, 0x2201u, 0x1C01u, 0x1801u, 0x1601u, 0x1401u, 0x1201u, 0x1101u,
    0x0AC1u, 0x09C1u, 0x08A1u, 0x0521u, 0x0441u, 0x02A1u, 0x0221u, 0x0141u, 0x0111u, 0x0085u,
    0x0049u, 0x0025u, 0x0015u, 0x0009u, 0x0005u, 0x0001u, 0x5601u);
const NMPS: array<u32, 47> = array<u32, 47>(
    1u, 2u, 3u, 4u, 5u, 38u, 7u, 8u, 9u, 10u, 11u, 12u, 13u, 29u, 15u, 16u, 17u, 18u, 19u, 20u,
    21u, 22u, 23u, 24u, 25u, 26u, 27u, 28u, 29u, 30u, 31u, 32u, 33u, 34u, 35u, 36u, 37u, 38u, 39u, 40u,
    41u, 42u, 43u, 44u, 45u, 45u, 46u);
const NLPS: array<u32, 47> = array<u32, 47>(
    1u, 6u, 9u, 12u, 29u, 33u, 6u, 14u, 14u, 14u, 17u, 18u, 20u, 21u, 14u, 14u, 15u, 16u, 17u, 18u,
    19u, 19u, 20u, 21u, 22u, 23u, 24u, 25u, 26u, 27u, 28u, 29u, 30u, 31u, 32u, 33u, 34u, 35u, 36u, 37u,
    38u, 39u, 40u, 41u, 42u, 43u, 46u);

// Per-invocation MQ state.
var<private> mq_a: u32;
var<private> mq_c: u32;
var<private> mq_ct: u32;
var<private> mq_len: u32;      // bytes written incl. the dummy byte at index 0
var<private> out_base: u32;    // word offset of this block's output
var<private> out_cap: u32;     // capacity in bytes incl. dummy
var<private> overflow: u32;
var<private> ctx_index: array<u32, 19>;
var<private> ctx_mps: array<u32, 19>;

fn get_byte(i: u32) -> u32 {
    let word = out[out_base + (i >> 2u)];
    return (word >> ((i & 3u) * 8u)) & 0xFFu;
}

fn set_byte(i: u32, v: u32) {
    if (i >= out_cap) { overflow = 1u; return; }
    let idx = out_base + (i >> 2u);
    let shift = (i & 3u) * 8u;
    out[idx] = (out[idx] & ~(0xFFu << shift)) | ((v & 0xFFu) << shift);
}

fn byte_out() {
    let last = mq_len - 1u;
    let b = get_byte(last);
    if (b == 0xFFu) {
        set_byte(mq_len, mq_c >> 20u);
        mq_len += 1u;
        mq_c &= 0xFFFFFu;
        mq_ct = 7u;
    } else if (mq_c < 0x8000000u) {
        set_byte(mq_len, mq_c >> 19u);
        mq_len += 1u;
        mq_c &= 0x7FFFFu;
        mq_ct = 8u;
    } else {
        let nb = (b + 1u) & 0xFFu;
        set_byte(last, nb);
        if (nb == 0xFFu) {
            mq_c &= 0x7FFFFFFu;
            set_byte(mq_len, mq_c >> 20u);
            mq_len += 1u;
            mq_c &= 0xFFFFFu;
            mq_ct = 7u;
        } else {
            set_byte(mq_len, mq_c >> 19u);
            mq_len += 1u;
            mq_c &= 0x7FFFFu;
            mq_ct = 8u;
        }
    }
}

fn renorm() {
    var n = countLeadingZeros(mq_a) - 16u;
    loop {
        if (n == 0u) { break; }
        let s = min(n, mq_ct);
        mq_a <<= s;
        mq_c <<= s;
        mq_ct -= s;
        n -= s;
        if (mq_ct == 0u) { byte_out(); }
    }
}

fn mq_encode(cx: u32, d: u32) {
    let idx = ctx_index[cx];
    let qe = QE[idx];
    if (d == ctx_mps[cx]) {
        mq_a -= qe;
        if ((mq_a & 0x8000u) == 0u) {
            if (mq_a < qe) { mq_a = qe; } else { mq_c += qe; }
            ctx_index[cx] = NMPS[idx];
            renorm();
        } else {
            mq_c += qe;
        }
    } else {
        mq_a -= qe;
        if (mq_a < qe) { mq_c += qe; } else { mq_a = qe; }
        if (idx == 0u || idx == 6u || idx == 14u) { ctx_mps[cx] ^= 1u; } // SWITCH
        ctx_index[cx] = NLPS[idx];
        renorm();
    }
}

fn mq_flush() {
    let temp = mq_c + mq_a;
    mq_c |= 0xFFFFu;
    if (mq_c >= temp) { mq_c -= 0x8000u; }
    mq_c <<= mq_ct;
    byte_out();
    mq_c <<= mq_ct;
    byte_out();
    if (get_byte(mq_len - 1u) == 0xFFu) { mq_len -= 1u; }
}

fn sc_index(f: u32) -> u32 {
    return select(0u, 1u, (f & S_N) != 0u)
        | select(0u, 2u, (f & S_W) != 0u)
        | select(0u, 4u, (f & S_E) != 0u)
        | select(0u, 8u, (f & S_S) != 0u)
        | select(0u, 16u, (f & N_NEG) != 0u)
        | select(0u, 32u, (f & W_NEG) != 0u)
        | select(0u, 64u, (f & E_NEG) != 0u)
        | select(0u, 128u, (f & S_NEG) != 0u);
}

fn encode_sign(f: u32) {
    let sc = luts[768u + sc_index(f)];
    let neg = select(0u, 1u, (f & NEG) != 0u);
    mq_encode(sc & 0xFFu, neg ^ (sc >> 8u));
}

fn set_significant(fbase: u32, i: u32, fw: u32) {
    let j = fbase + i;
    let neg = (flags[j] & NEG) != 0u;
    flags[j] |= SIG;
    flags[j - fw - 1u] |= S_SE;
    flags[j - fw] |= S_S | select(0u, S_NEG, neg);
    flags[j - fw + 1u] |= S_SW;
    flags[j - 1u] |= S_E | select(0u, E_NEG, neg);
    flags[j + 1u] |= S_W | select(0u, W_NEG, neg);
    flags[j + fw - 1u] |= S_NE;
    flags[j + fw] |= S_N | select(0u, N_NEG, neg);
    flags[j + fw + 1u] |= S_NW;
}

fn recon(m: u32, p: u32) -> f32 {
    let known = (m >> p) << p;
    if (known == 0u) { return 0.0; }
    return f32(known) + 0.5 * f32(1u << p);
}

fn sig_gain(v: f32, m: u32, p: u32) -> f32 {
    let r = recon(m, p);
    return v * v - (v - r) * (v - r);
}

fn ref_gain(v: f32, m: u32, p: u32) -> f32 {
    let b = v - recon(m, p + 1u);
    let a = v - recon(m, p);
    return b * b - a * a;
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= num_blocks.x) { return; }
    let bi = order[gid.x];
    let d = blocks[bi];
    let w = d.w;
    let h = d.h;
    let fw = w + 2u;
    let fbase = d.flags_offset;
    let zc_base = d.orient_table * 256u;

    // Max magnitude, flags init.
    var maxm = 0u;
    for (var i = 0u; i < fw * (h + 2u); i++) { flags[fbase + i] = 0u; }
    for (var y = 0u; y < h; y++) {
        for (var x = 0u; x < w; x++) {
            let v = coeffs[d.coeff_offset + y * w + x];
            let m = u32(abs(v));
            maxm = max(maxm, m);
            if (v < 0.0) { flags[fbase + (y + 1u) * fw + x + 1u] |= NEG; }
        }
    }
    var res: BlockResult;
    res.overflow = 0u;
    if (maxm == 0u) {
        res.num_bytes = 0u; res.num_passes = 0u; res.num_bitplanes = 0u;
        results[bi] = res;
        return;
    }
    let nplanes = 32u - countLeadingZeros(maxm);

    // MQ init (dummy byte 0 = 0).
    mq_a = 0x8000u; mq_c = 0u; mq_ct = 12u; mq_len = 1u;
    out_base = d.out_offset; out_cap = d.out_capacity + 1u; overflow = 0u;
    set_byte(0u, 0u);
    for (var k = 0u; k < 19u; k++) { ctx_index[k] = 0u; ctx_mps[k] = 0u; }
    ctx_index[CTX_UNI] = 46u; ctx_index[CTX_RL] = 3u; ctx_index[0] = 4u;

    var npass = 0u;
    var remaining = 0.0;
    for (var i = 0u; i < w * h; i++) { let v = coeffs[d.coeff_offset + i]; remaining += v * v; }
    var p = nplanes;
    loop {
        if (p == 0u) { break; }
        p -= 1u;
        let plane_pass0 = npass;
        let plane_bytes0 = mq_len;
        if (p != nplanes - 1u) {
            // Significance propagation.
            var dist = 0.0;
            for (var y0 = 0u; y0 < h; y0 += 4u) {
                let y1 = min(y0 + 4u, h);
                for (var x = 0u; x < w; x++) {
                    for (var y = y0; y < y1; y++) {
                        let i = (y + 1u) * fw + x + 1u;
                        let f = flags[fbase + i];
                        if ((f & SIG) != 0u || (f & NEIGHBOURS) == 0u) { continue; }
                        let v = coeffs[d.coeff_offset + y * w + x];
                        let m = u32(abs(v));
                        let bit = (m >> p) & 1u;
                        mq_encode(luts[zc_base + (f & NEIGHBOURS)], bit);
                        if (bit == 1u) {
                            encode_sign(f);
                            set_significant(fbase, i, fw);
                            dist += sig_gain(abs(v), m, p);
                        }
                        flags[fbase + i] |= VISITED;
                    }
                }
            }
            passes[d.pass_offset + npass] = PassRec(mq_len - 1u + 3u, dist);
            npass++;

            // Magnitude refinement.
            dist = 0.0;
            for (var y0 = 0u; y0 < h; y0 += 4u) {
                let y1 = min(y0 + 4u, h);
                for (var x = 0u; x < w; x++) {
                    for (var y = y0; y < y1; y++) {
                        let i = (y + 1u) * fw + x + 1u;
                        let f = flags[fbase + i];
                        if ((f & (SIG | VISITED)) != SIG) { continue; }
                        var cx = 14u;
                        if ((f & REFINED) != 0u) { cx = 16u; } else if ((f & NEIGHBOURS) != 0u) { cx = 15u; }
                        let v = coeffs[d.coeff_offset + y * w + x];
                        let m = u32(abs(v));
                        mq_encode(cx, (m >> p) & 1u);
                        flags[fbase + i] |= REFINED;
                        dist += ref_gain(abs(v), m, p);
                    }
                }
            }
            passes[d.pass_offset + npass] = PassRec(mq_len - 1u + 3u, dist);
            npass++;
        }

        // Cleanup.
        var dist = 0.0;
        for (var y0 = 0u; y0 < h; y0 += 4u) {
            let rows = min(h - y0, 4u);
            for (var x = 0u; x < w; x++) {
                let i0 = (y0 + 1u) * fw + x + 1u;
                var start = 0u;
                if (rows == 4u) {
                    let any = flags[fbase + i0] | flags[fbase + i0 + fw] | flags[fbase + i0 + 2u * fw] | flags[fbase + i0 + 3u * fw];
                    if ((any & (SIG | VISITED | NEIGHBOURS)) == 0u) {
                        var first = 4u;
                        for (var k = 0u; k < 4u; k++) {
                            let m = u32(abs(coeffs[d.coeff_offset + (y0 + k) * w + x]));
                            if (((m >> p) & 1u) == 1u) { first = k; break; }
                        }
                        if (first == 4u) {
                            mq_encode(CTX_RL, 0u);
                            continue;
                        }
                        mq_encode(CTX_RL, 1u);
                        mq_encode(CTX_UNI, first >> 1u);
                        mq_encode(CTX_UNI, first & 1u);
                        let i = i0 + first * fw;
                        encode_sign(flags[fbase + i]);
                        set_significant(fbase, i, fw);
                        let v = coeffs[d.coeff_offset + (y0 + first) * w + x];
                        dist += sig_gain(abs(v), u32(abs(v)), p);
                        start = first + 1u;
                    }
                }
                for (var k = start; k < rows; k++) {
                    let i = i0 + k * fw;
                    let f = flags[fbase + i];
                    if ((f & (SIG | VISITED)) != 0u) { continue; }
                    let v = coeffs[d.coeff_offset + (y0 + k) * w + x];
                    let m = u32(abs(v));
                    let bit = (m >> p) & 1u;
                    mq_encode(luts[zc_base + (f & NEIGHBOURS)], bit);
                    if (bit == 1u) {
                        encode_sign(f);
                        set_significant(fbase, i, fw);
                        dist += sig_gain(abs(v), m, p);
                    }
                }
            }
        }
        passes[d.pass_offset + npass] = PassRec(mq_len - 1u + 3u, dist);
        npass++;
        for (var i = 0u; i < fw * (h + 2u); i++) { flags[fbase + i] &= ~VISITED; }
        // Early stop: same rule as native/t1/fast.rs (bound ∧ decay prediction).
        if (d.stop_below > 0.0) {
            var plane_gain = 0.0;
            for (var k = plane_pass0; k < npass; k++) { plane_gain += passes[d.pass_offset + k].dist; }
            remaining -= plane_gain;
            let plane_bytes = f32(max(mq_len - plane_bytes0, 1u));
            let bound = remaining / plane_bytes;
            let predicted = plane_gain / plane_bytes * d.decay;
            if (p > 0u && min(bound, predicted) < d.stop_below) { break; }
        }
    }

    mq_flush();
    let len = mq_len - 1u;
    for (var k = 0u; k < npass; k++) {
        var r = min(passes[d.pass_offset + k].rate, len);
        if (r > 1u && get_byte(r) == 0xFFu) { r -= 1u; } // byte r-1 of the data is byte r of the buffer
        passes[d.pass_offset + k].rate = r;
    }
    res.num_bytes = len;
    res.num_passes = npass;
    res.num_bitplanes = nplanes;
    res.overflow = overflow;
    results[bi] = res;
}
