// R3.3 probe (GPUa.md): the MQ coder alone, on symbol streams recorded from the CPU Tier-1.
// A cooperative GPU Tier-1 (one SIMD group per block) still runs the MQ coder serially, so this
// is the floor of any such kernel. Two layouts:
//   lane_per_block:  one invocation per block (best case for throughput).
//   group_per_block: one 32-invocation workgroup per block, only invocation 0 codes (the
//                    cooperative layout, with context modelling assumed free).

struct Desc {
    sym_off: u32,   // index of the first symbol (2 symbols per u32)
    count: u32,     // symbols
    out_off: u32,   // first output word
    out_cap: u32,   // output capacity in words
}

@group(0) @binding(0) var<storage, read> syms: array<u32>;
@group(0) @binding(1) var<storage, read> descs: array<Desc>;
@group(0) @binding(2) var<storage, read_write> out: array<u32>;
@group(0) @binding(3) var<storage, read_write> lens: array<u32>;
@group(0) @binding(4) var<uniform> params: vec4<u32>; // x: blocks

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

var<private> mq_a: u32;
var<private> mq_c: u32;
var<private> mq_ct: u32;
// The last byte produced (it can still change through a carry); `nbytes` counts bytes
// including the dummy byte at the start, which is never written out.
var<private> last: u32;
var<private> nbytes: u32;
var<private> acc: u32;
var<private> nacc: u32;
var<private> wout: u32;
var<private> base: u32;
var<private> cap: u32;
var<private> ctx_index: array<u32, 19>;
var<private> ctx_mps: array<u32, 19>;

fn put(v: u32) {
    acc |= (v & 0xFFu) << (nacc * 8u);
    nacc += 1u;
    if (nacc == 4u) {
        if (wout < cap) { out[base + wout] = acc; }
        wout += 1u;
        acc = 0u;
        nacc = 0u;
    }
}

fn emit(b: u32) {
    if (nbytes > 1u) { put(last); }
    last = b & 0xFFu;
    nbytes += 1u;
}

fn byte_out() {
    if (last == 0xFFu) {
        emit(mq_c >> 20u);
        mq_c &= 0xFFFFFu;
        mq_ct = 7u;
    } else if (mq_c < 0x8000000u) {
        emit(mq_c >> 19u);
        mq_c &= 0x7FFFFu;
        mq_ct = 8u;
    } else {
        last = (last + 1u) & 0xFFu;
        if (last == 0xFFu) {
            mq_c &= 0x7FFFFFFu;
            emit(mq_c >> 20u);
            mq_c &= 0xFFFFFu;
            mq_ct = 7u;
        } else {
            emit(mq_c >> 19u);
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
        if (idx == 0u || idx == 6u || idx == 14u) { ctx_mps[cx] ^= 1u; }
        ctx_index[cx] = NLPS[idx];
        renorm();
    }
}

fn code_block(b: u32) {
    let d = descs[b];
    mq_a = 0x8000u;
    mq_c = 0u;
    mq_ct = 12u;
    last = 0u;
    nbytes = 1u;
    acc = 0u;
    nacc = 0u;
    wout = 0u;
    base = d.out_off;
    cap = d.out_cap;
    for (var i = 0u; i < 19u; i++) {
        ctx_index[i] = 0u;
        ctx_mps[i] = 0u;
    }
    ctx_index[18] = 46u;
    ctx_index[17] = 3u;
    ctx_index[0] = 4u;
    for (var i = 0u; i < d.count; i++) {
        let k = d.sym_off + i;
        let s = (syms[k >> 1u] >> ((k & 1u) * 16u)) & 0xFFFFu;
        mq_encode(s >> 1u, s & 1u);
    }
    // FLUSH (C.2.9).
    let temp = mq_c + mq_a;
    mq_c |= 0xFFFFu;
    if (mq_c >= temp) { mq_c -= 0x8000u; }
    mq_c <<= mq_ct;
    byte_out();
    mq_c <<= mq_ct;
    byte_out();
    // A trailing 0xFF is dropped.
    var n = nbytes - 1u;
    if (last == 0xFFu) {
        n -= 1u;
    } else if (nbytes > 1u) {
        put(last);
    }
    if (nacc > 0u && wout < cap) { out[base + wout] = acc; }
    lens[b] = n;
}

@compute @workgroup_size(64)
fn lane_per_block(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x < params.x) { code_block(gid.x); }
}

@compute @workgroup_size(32)
fn group_per_block(@builtin(workgroup_id) wid: vec3<u32>,
                   @builtin(local_invocation_index) lid: u32) {
    let b = wid.x + wid.y * 65535u;
    if (lid == 0u && b < params.x) { code_block(b); }
}
