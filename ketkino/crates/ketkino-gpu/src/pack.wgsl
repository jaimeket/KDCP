// Packs resampled planes (f32 code values at the source bit depth, rows `img_w` long) into a
// biplanar output surface, drawn as render targets: luma into R8/R16, chroma into RG8/RG16.
// Outside the picture's rectangle (letterbox bars) the plane gets black.

struct P {
    img_x: u32, img_y: u32, img_w: u32, img_h: u32,
    // Source code value -> output code value (a power of two), the largest output code, and
    // output code -> normalised texel (1/255; 64/65535 for 10 bits in the high bits of 16).
    factor: f32, out_max: f32, norm: f32, black: f32,
}

@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> a: array<f32>;
@group(0) @binding(2) var<storage, read> b: array<f32>;

// One triangle covering the target.
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn code(v: f32) -> f32 {
    return clamp(round(v * p.factor), 0.0, p.out_max) * p.norm;
}

// Index of the sample under `pos` in the planes, or -1 outside the picture.
fn at(pos: vec4<f32>) -> i32 {
    let x = u32(pos.x);
    let y = u32(pos.y);
    if (x < p.img_x || y < p.img_y || x >= p.img_x + p.img_w || y >= p.img_y + p.img_h) {
        return -1;
    }
    return i32((y - p.img_y) * p.img_w + (x - p.img_x));
}

@fragment
fn luma(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    // Both entry points share one bind group layout (`b` is chroma's second plane).
    _ = arrayLength(&b);
    let i = at(pos);
    if (i < 0) {
        return vec4<f32>(p.black * p.norm, 0.0, 0.0, 1.0);
    }
    return vec4<f32>(code(a[i]), 0.0, 0.0, 1.0);
}

@fragment
fn chroma(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let i = at(pos);
    if (i < 0) {
        return vec4<f32>(p.black * p.norm, p.black * p.norm, 0.0, 1.0);
    }
    return vec4<f32>(code(a[i]), code(b[i]), 0.0, 1.0);
}
