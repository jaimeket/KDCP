// The encoder's front end: source R'G'B' to quantised wavelet coefficients (plan Phase 14).
// Passes: resize_v, pixels, then per decomposition level dwt_v and dwt_h.

struct Frame {
    src_stride: u32,
    // The cropped source.
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    // The container, and the part of it the picture covers.
    width: u32,
    height: u32,
    vis_x: u32,
    vis_y: u32,
    vis_w: u32,
    vis_h: u32,
    // The visible part's origin in the scaled picture.
    scaled_x: u32,
    scaled_y: u32,
    // Taps per output pixel; the horizontal filter's data follows the vertical one's.
    window_v: u32,
    window_h: u32,
    rows_v: u32,
    to_x: vec4<f32>,
    to_y: vec4<f32>,
    to_z: vec4<f32>,
}

@group(0) @binding(0) var<uniform> f: Frame;
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read_write> mid: array<f32>;
@group(0) @binding(3) var<storage, read> weights: array<f32>;
@group(0) @binding(4) var<storage, read> starts: array<u32>;
@group(0) @binding(5) var<storage, read> linear: array<f32>;
@group(0) @binding(6) var<storage, read_write> planes: array<f32>;

fn source(x: u32, y: u32) -> vec3<f32> {
    let i = ((y + f.crop_y) * f.src_stride + x + f.crop_x) * 3u;
    let a = src[i >> 1u];
    let b = src[(i >> 1u) + 1u];
    if (i & 1u) == 0u {
        return vec3<f32>(vec3<u32>(a & 0xffffu, a >> 16u, b & 0xffffu));
    }
    return vec3<f32>(vec3<u32>(a >> 16u, b & 0xffffu, b >> 16u));
}

// Rows of the visible part, at the source's width.
@compute @workgroup_size(32, 2)
fn resize_v(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= f.crop_w || id.y >= f.vis_h { return; }
    let row = id.y + f.scaled_y;
    let start = starts[row];
    var sum = vec3<f32>(0.0);
    for (var j = 0u; j < f.window_v; j++) {
        let y = min(start + j, f.crop_h - 1u);
        sum = fma(vec3<f32>(weights[row * f.window_v + j]), source(id.x, y), sum);
    }
    let o = (id.y * f.crop_w + id.x) * 3u;
    mid[o] = sum.x;
    mid[o + 1u] = sum.y;
    mid[o + 2u] = sum.z;
}

// kdcp-image's dcdm_encode_fast, with the same polynomials.
fn dcdm(v: vec3<f32>) -> vec3<f32> {
    let l = clamp(v * (48.0 / 52.37), vec3<f32>(1e-30), vec3<f32>(1.0));
    let bits = bitcast<vec3<u32>>(l);
    let e = vec3<f32>(vec3<i32>(bits >> vec3<u32>(23u)) - 127);
    let u = bitcast<vec3<f32>>((bits & vec3<u32>(0x7fffffu)) | vec3<u32>(0x3f800000u)) - 1.0;
    var p = vec3<f32>(-0.024568534745288712);
    p = fma(p, u, vec3<f32>(0.11761308406661478));
    p = fma(p, u, vec3<f32>(-0.2726975648528214));
    p = fma(p, u, vec3<f32>(0.4545084921997514));
    p = fma(p, u, vec3<f32>(-0.717312780264883));
    p = fma(p, u, vec3<f32>(1.4424535262106046));
    p = fma(p, u, vec3<f32>(2.443438720295551e-6));
    let t = (e + p) * (1.0 / 2.6);
    let n = floor(t);
    let x = t - n;
    var q = vec3<f32>(0.0018937540581920975);
    q = fma(q, x, vec3<f32>(0.00894959042337237));
    q = fma(q, x, vec3<f32>(0.05586033707720827));
    q = fma(q, x, vec3<f32>(0.24014181820146044));
    q = fma(q, x, vec3<f32>(0.6931544896632286));
    q = fma(q, x, vec3<f32>(0.9999998983500245));
    let y = bitcast<vec3<f32>>(vec3<u32>(vec3<i32>(n) + 127) << vec3<u32>(23u)) * q;
    return floor(min(y * 4095.0 + 0.5, vec3<f32>(4095.0)));
}

// One container pixel: horizontal resize, X'Y'Z' in 12 bits, level shift and ICT.
@compute @workgroup_size(32, 2)
fn pixels(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= f.width || id.y >= f.height { return; }
    var rgb = vec3<f32>(0.0);
    let x = id.x - f.vis_x; // wraps to a large number left of or above the picture
    let y = id.y - f.vis_y;
    if x < f.vis_w && y < f.vis_h {
        let col = x + f.scaled_x;
        let start = starts[f.rows_v + col];
        let w = f.rows_v * f.window_v + col * f.window_h;
        for (var j = 0u; j < f.window_h; j++) {
            let i = (y * f.crop_w + min(start + j, f.crop_w - 1u)) * 3u;
            rgb = fma(vec3<f32>(weights[w + j]), vec3<f32>(mid[i], mid[i + 1u], mid[i + 2u]), rgb);
        }
    }
    let code = vec3<u32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(65535.0)) + 0.5);
    let lin = vec3<f32>(linear[code.x], linear[code.y], linear[code.z]);
    let xyz = dcdm(vec3<f32>(dot(f.to_x.xyz, lin), dot(f.to_y.xyz, lin), dot(f.to_z.xyz, lin)))
        - 2048.0;
    let o = id.y * f.width + id.x;
    let plane = f.width * f.height;
    planes[o] = dot(vec3<f32>(0.299, 0.587, 0.114), xyz);
    planes[o + plane] = dot(vec3<f32>(-0.16875, -0.33126, 0.5), xyz);
    planes[o + 2u * plane] = dot(vec3<f32>(0.5, -0.41869, -0.08131), xyz);
}

// The 9/7 DWT as convolution: every output reads its inputs once, so there are no barriers
// between lifting steps. Taps by distance from the centre, with the scaling of dwt.rs.
struct Level {
    width: u32,
    height: u32,
    stride: u32,
    plane: u32,
    low: vec4<f32>,
    low4: f32,
    // Quantiser: 1/step of the band each quadrant holds (1 for an LL that is split again).
    ll: f32,
    hl: f32,
    lh: f32,
    high: vec4<f32>,
    hh: f32,
}

@group(0) @binding(0) var<uniform> l: Level;
@group(0) @binding(1) var<storage, read> from_: array<f32>;
@group(0) @binding(2) var<storage, read_write> to: array<f32>;

fn mirror(i: i32, n: u32) -> u32 {
    let last = i32(n) - 1;
    let a = abs(i);
    return u32(select(a, 2 * last - a, a > last));
}

// Low and high outputs from the nine inputs around an even one.
fn filter97(s: array<f32, 9>) -> vec2<f32> {
    let low = l.low.x * s[4] + l.low.y * (s[3] + s[5]) + l.low.z * (s[2] + s[6])
        + l.low.w * (s[1] + s[7]) + l.low4 * (s[0] + s[8]);
    let high = l.high.x * s[5] + l.high.y * (s[4] + s[6]) + l.high.z * (s[3] + s[7])
        + l.high.w * (s[2] + s[8]);
    return vec2<f32>(low, high);
}

@compute @workgroup_size(32, 2)
fn dwt_v(@builtin(global_invocation_id) id: vec3<u32>) {
    let lows = (l.height + 1u) / 2u;
    if id.x >= l.width || id.y >= lows { return; }
    let base = id.z * l.plane + id.x;
    var s: array<f32, 9>;
    for (var j = 0; j < 9; j++) {
        s[j] = from_[base + mirror(2 * i32(id.y) + j - 4, l.height) * l.stride];
    }
    let r = filter97(s);
    to[base + id.y * l.stride] = r.x;
    if 2u * id.y + 1u < l.height {
        to[base + (lows + id.y) * l.stride] = r.y;
    }
}

@compute @workgroup_size(32, 2)
fn dwt_h(@builtin(global_invocation_id) id: vec3<u32>) {
    let lows = (l.width + 1u) / 2u;
    if id.x >= lows || id.y >= l.height { return; }
    let base = id.z * l.plane + id.y * l.stride;
    var s: array<f32, 9>;
    for (var j = 0; j < 9; j++) {
        s[j] = from_[base + mirror(2 * i32(id.x) + j - 4, l.width)];
    }
    let scale = select(vec2<f32>(l.lh, l.hh), vec2<f32>(l.ll, l.hl), id.y < (l.height + 1u) / 2u);
    let r = filter97(s) * scale;
    to[base + id.x] = r.x;
    if 2u * id.x + 1u < l.width {
        to[base + lows + id.x] = r.y;
    }
}
