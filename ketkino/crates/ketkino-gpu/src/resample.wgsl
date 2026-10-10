// Separable resampling of planes, as ketkino-scale does on the CPU: a horizontal pass from the
// source planes (textures, code values) into f32 rows, then a vertical pass between f32 buffers.
// Taps come from the CPU (`ketkino_scale::taps`), so both sides use identical weights.
//
// Measured on the M1 (KETKINO_GPU_TIMING): weights are stored tap-major (`k * dst + x`) so
// neighbouring threads read neighbouring words; the vertical pass does four columns per thread
// with vec4 loads. Tried and slower: workgroup-memory tiles for the horizontal pass (11.0 vs
// 6.4 ms for 4K to 2K Lanczos) and vertical-first ordering (4.7 vs 4.3 ms).

struct R {
    src_w: u32, src_h: u32, dst_w: u32, dst_h: u32,
    n: u32, mode: u32, mid_w: u32, x0: u32,
    // Normalised texel to code value: 255, or 65535 / 2^shift.
    scale: f32, y0: u32, pad3: u32, pad4: u32,
}

@group(0) @binding(0) var<uniform> r: R;
@group(0) @binding(1) var yt: texture_2d<f32>;
@group(0) @binding(2) var ut: texture_2d<f32>;
@group(0) @binding(3) var vt: texture_2d<f32>;
@group(0) @binding(4) var<storage, read> first: array<u32>;
@group(0) @binding(5) var<storage, read> weights: array<f32>;
@group(0) @binding(6) var<storage, read_write> out0: array<f32>;
@group(0) @binding(7) var<storage, read_write> out1: array<f32>;
@group(0) @binding(8) var<storage, read> src4: array<vec4<f32>>;
// The same buffers as out0/out1 viewed as vec4 (the horizontal pass writes rows `mid_w` long,
// a multiple of 4).

// Planes (textures) -> out0/out1 (mid_w-strided rows, src_h of them). mode 0: luma (yt.x);
// 1: biplanar chroma (ut.xy); 2: planar chroma (ut.x, vt.x).
@compute @workgroup_size(64, 4)
fn horizontal(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= r.dst_w || y >= r.src_h) { return; }
    let f = first[x];
    var a = 0.0;
    var b = 0.0;
    for (var k = 0u; k < r.n; k++) {
        let w = weights[k * r.dst_w + x];
        let at = vec2<u32>(r.x0 + f + k, r.y0 + y);
        if (r.mode == 0u) {
            a += textureLoad(yt, at, 0).x * w;
        } else if (r.mode == 1u) {
            let t = textureLoad(ut, at, 0).xy;
            a += t.x * w;
            b += t.y * w;
        } else {
            a += textureLoad(ut, at, 0).x * w;
            b += textureLoad(vt, at, 0).x * w;
        }
    }
    out0[y * r.mid_w + x] = a * r.scale;
    if (r.mode != 0u) {
        out1[y * r.mid_w + x] = b * r.scale;
    }
}

// src4 (mid_w/4 vec4 per row, src_h rows) -> out0 (dst_w x dst_h), four columns per thread.
@compute @workgroup_size(16, 16)
fn vertical(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x4 = gid.x;
    let y = gid.y;
    let x = x4 * 4u;
    if (x >= r.dst_w || y >= r.dst_h) { return; }
    let f = first[y];
    let row4 = r.mid_w / 4u;
    var a = vec4<f32>(0.0);
    for (var k = 0u; k < r.n; k++) {
        a += weights[y * r.n + k] * src4[(f + k) * row4 + x4];
    }
    let o = y * r.dst_w + x;
    out0[o] = a.x;
    if (x + 1u < r.dst_w) { out0[o + 1u] = a.y; }
    if (x + 2u < r.dst_w) { out0[o + 2u] = a.z; }
    if (x + 3u < r.dst_w) { out0[o + 3u] = a.w; }
}
