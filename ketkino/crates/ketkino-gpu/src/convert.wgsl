// YUV to RGB, one invocation per pair of pixels. Mirrors ketkino-scale's CPU path operation for
// operation, so the two agree to within one 16-bit code value. Planes are textures (uploaded from
// CPU frames, or VideoToolbox surfaces imported without a copy).

struct P {
    w: u32, h: u32, ssx: u32, ssy: u32,
    shift: u32, wide: u32, biplanar: u32, siting: u32,
    cw: u32, ch: u32, out_fmt: u32, identity: u32,
    out_stride: u32, grey: u32, pad0: u32, pad1: u32,
    y_off: f32, y_scale: f32, c_off: f32, c_scale: f32,
    rv: f32, gu: f32, gv: f32, bu: f32,
    peak: f32, pad2: u32, pad3: u32, pad4: u32,
}

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var yt: texture_2d<f32>;
@group(0) @binding(2) var ut: texture_2d<f32>;
@group(0) @binding(3) var vt: texture_2d<f32>;
@group(0) @binding(4) var<storage, read_write> outb: array<u32>;
@group(0) @binding(5) var outt: texture_storage_2d<rgba8unorm, write>;

// A normalised texel back to its code value (exact for 8- and 16-bit unorm).
fn code(v: f32) -> f32 {
    if (p.wide == 1u) {
        return f32(u32(round(v * 65535.0)) >> p.shift);
    }
    return round(v * 255.0);
}

fn luma(x: u32, y: u32) -> f32 {
    return code(textureLoad(yt, vec2<u32>(x, y), 0).x);
}

fn chroma_at(cx: u32, cy: u32) -> vec2<f32> {
    if (p.biplanar == 1u) {
        let t = textureLoad(ut, vec2<u32>(cx, cy), 0);
        return vec2<f32>(code(t.x), code(t.y));
    }
    return vec2<f32>(code(textureLoad(ut, vec2<u32>(cx, cy), 0).x), code(textureLoad(vt, vec2<u32>(cx, cy), 0).x));
}

// Chroma column cx at luma row y, blended vertically (chroma sits between luma rows).
fn chroma_col(cx: u32, y: u32) -> vec2<f32> {
    if (p.ssy == 0u) {
        return chroma_at(cx, y);
    }
    let j = y / 2u;
    var far: u32;
    if ((y & 1u) == 0u) {
        far = select(0u, j - 1u, j > 0u);
    } else {
        far = min(j + 1u, p.ch - 1u);
    }
    return 0.75 * chroma_at(cx, j) + 0.25 * chroma_at(cx, far);
}

fn chroma(x: u32, y: u32) -> vec2<f32> {
    if (p.ssx == 0u) {
        return chroma_col(x, y);
    }
    let i = x / 2u;
    let here = chroma_col(i, y);
    if (p.siting == 0u) {
        if ((x & 1u) == 0u) { return here; }
        return 0.5 * (here + chroma_col(min(i + 1u, p.cw - 1u), y));
    }
    if ((x & 1u) == 0u) {
        return 0.75 * here + 0.25 * chroma_col(select(0u, i - 1u, i > 0u), y);
    }
    return 0.75 * here + 0.25 * chroma_col(min(i + 1u, p.cw - 1u), y);
}

fn rgb_at(x: u32, y: u32) -> vec3<f32> {
    let ys = p.y_scale * p.peak;
    let a = luma(x, y);
    if (p.grey == 1u) {
        let yy = (a - p.y_off) * ys;
        return vec3<f32>(yy, yy, yy);
    }
    let uv = chroma(x, y);
    if (p.identity == 1u) {
        // Planes are G, B, R.
        return vec3<f32>((uv.y - p.y_off) * ys, (a - p.y_off) * ys, (uv.x - p.y_off) * ys);
    }
    let cs = p.c_scale * p.peak;
    let yy = (a - p.y_off) * ys;
    let u = (uv.x - p.c_off) * cs;
    let v = (uv.y - p.c_off) * cs;
    return vec3<f32>(yy + p.rv * v, yy - p.gu * u - p.gv * v, yy + p.bu * u);
}

fn q(v: f32) -> u32 {
    return u32(clamp(v, 0.0, p.peak) + 0.5);
}

// Packed output in a buffer (read back by the CPU).
@compute @workgroup_size(16, 16)
fn to_buffer(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x0 = gid.x * 2u;
    let y = gid.y;
    if (x0 >= p.w || y >= p.h) { return; }
    let two = x0 + 1u < p.w;
    let c0 = rgb_at(x0, y);
    var c1 = vec3<f32>(0.0);
    if (two) { c1 = rgb_at(x0 + 1u, y); }
    let row = (y * p.out_stride) >> 2u;
    let r0 = q(c0.x); let g0 = q(c0.y); let b0 = q(c0.z);
    var r1 = 0u; var g1 = 0u; var b1 = 0u;
    if (two) { r1 = q(c1.x); g1 = q(c1.y); b1 = q(c1.z); }
    if (p.out_fmt == 0u) {
        let o = row + gid.x * 3u;
        outb[o] = r0 | (g0 << 16u);
        outb[o + 1u] = b0 | (r1 << 16u);
        if (two) { outb[o + 2u] = g1 | (b1 << 16u); }
    } else if (p.out_fmt == 1u) {
        let o = row + x0 * 2u;
        outb[o] = r0 | (g0 << 16u);
        outb[o + 1u] = b0 | (65535u << 16u);
        if (two) {
            outb[o + 2u] = r1 | (g1 << 16u);
            outb[o + 3u] = b1 | (65535u << 16u);
        }
    } else {
        let o = row + x0;
        outb[o] = r0 | (g0 << 8u) | (b0 << 16u) | (255u << 24u);
        if (two) { outb[o + 1u] = r1 | (g1 << 8u) | (b1 << 16u) | (255u << 24u); }
    }
}

// RGBA8 straight into a texture (for display: nothing goes back to the CPU).
@compute @workgroup_size(16, 16)
fn to_texture(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x0 = gid.x * 2u;
    let y = gid.y;
    if (x0 >= p.w || y >= p.h) { return; }
    let c0 = rgb_at(x0, y);
    textureStore(outt, vec2<u32>(x0, y), vec4<f32>(vec3<f32>(vec3<u32>(q(c0.x), q(c0.y), q(c0.z))) / 255.0, 1.0));
    if (x0 + 1u < p.w) {
        let c1 = rgb_at(x0 + 1u, y);
        textureStore(outt, vec2<u32>(x0 + 1u, y), vec4<f32>(vec3<f32>(vec3<u32>(q(c1.x), q(c1.y), q(c1.z))) / 255.0, 1.0));
    }
}
