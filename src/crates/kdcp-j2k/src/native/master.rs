//! JPEG2000 for masters, not DCPs: lossless or high-bit-rate, 8 to 16 bits, 4:4:4 or 4:2:2, in the
//! IMF profiles (ISO/IEC 15444-1:2004 Amd 8: one tile, CPRL, one tile-part per component, 32×32
//! blocks, precincts 128 then 256). Shares the block coder, packets and rate-control hulls with
//! the DCI encoder, which it doesn't otherwise touch.

use rayon::prelude::*;

use super::encoder::{
    Block, CB_EXP, FlatHulls, HullPoint, Job, assemble_tile_parts, band_origin, bisect, choose,
    headers_overhead, hull, precinct_regions,
};
use super::layout::{Orient, Resolution, codeblocks, resolutions};
use super::quant::{ICT_NORMS, Step, band_norm};
use super::t1::encode_block;
use super::{dwt, dwt53};
use crate::{Error, Result};

/// Decomposition levels of every master (the IMF 2K profiles allow up to 5).
const LEVELS: u32 = 5;

/// Which samples the second and third planes hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Chroma {
    #[default]
    Full,
    /// 4:2:2: half the width.
    Half,
}

/// A picture as three planes of unsigned samples.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanarImage {
    pub width: u32,
    pub height: u32,
    /// Bits per sample, 8 to 16.
    pub depth: u8,
    pub chroma: Chroma,
    /// R, G, B or Y, Cb, Cr.
    pub planes: [Vec<u16>; 3],
}

impl PlanarImage {
    /// Width of plane `c`.
    pub fn plane_width(&self, c: usize) -> u32 {
        match (c, self.chroma) {
            (1 | 2, Chroma::Half) => self.width.div_ceil(2),
            _ => self.width,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Coding {
    /// Reversible 5/3 wavelet: decodes to the same samples. The size is what it is.
    Lossless,
    /// Irreversible 9/7 wavelet, at most this many bytes per frame.
    Lossy { max_bytes: usize },
}

/// Settings of a master; all its frames share them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MasterParams {
    pub coding: Coding,
    /// Decorrelate the three planes (RCT or ICT). For RGB in 4:4:4 only: Y'CbCr already is.
    pub colour_transform: bool,
    /// The codestream's profile and level (SIZ Rsiz): see [`imf_rsiz`].
    pub rsiz: u16,
}

/// Rsiz for an IMF master: the smallest profile, main level and sublevel that hold it. `None`
/// when it is bigger than 8K or faster than the highest level. The reversible profiles have no
/// bit-rate limit: their sublevel is always 0 (the SMPTE labels exist for no other).
pub fn imf_rsiz(
    width: u32,
    height: u32,
    chroma: Chroma,
    frames_per_second: f64,
    coding: Coding,
) -> Option<u16> {
    let size = [(2048, 1556), (4096, 3112), (8192, 6224)]
        .iter()
        .position(|&(w, h)| width <= w && height <= h)? as u16;
    let profile = match coding {
        Coding::Lossy { .. } => 0x0400,
        Coding::Lossless => 0x0700,
    } + (size << 8);
    let per_pixel = if chroma == Chroma::Half { 2.0 } else { 3.0 };
    let samples = width as f64 * height as f64 * per_pixel * frames_per_second;
    const SAMPLES: [f64; 11] = [
        65.0, 130.0, 195.0, 260.0, 520.0, 1200.0, 2400.0, 4800.0, 9600.0, 19200.0, 38400.0,
    ];
    let main = SAMPLES.iter().position(|&m| samples <= m * 1e6)? as u16 + 1;
    let Coding::Lossy { max_bytes } = coding else {
        return Some(profile | main);
    };
    let bits = max_bytes as f64 * 8.0 * frames_per_second;
    let sub = (1..=9).find(|&s| bits <= 100e6 * f64::from(1u32 << s))?;
    // A sublevel is only allowed from two main levels above it.
    let main = if sub > 1 { main.max(sub + 2) } else { main };
    (main <= 11).then_some(profile | sub << 4 | main)
}

/// The transformed planes, as the block coder reads them.
struct Component {
    plane: Vec<f32>,
    width: usize,
    resolutions: Vec<Resolution>,
}

/// Exponent of the reversible quantiser: precision plus the band's gain (Annex E.1).
fn reversible_exponent(depth: u8, orient: Orient) -> u32 {
    depth as u32
        + match orient {
            Orient::Ll => 0,
            Orient::Hl | Orient::Lh => 1,
            Orient::Hh => 2,
        }
}

/// Encodes one picture.
pub fn encode_master(image: &PlanarImage, params: &MasterParams) -> Result<Vec<u8>> {
    let (w, h, depth) = (image.width, image.height, image.depth);
    let bad = |m: String| Err(Error::BadImage(m));
    if !(8..=16).contains(&depth) || w == 0 || h == 0 {
        return bad(format!("{w}×{h} at {depth} bits"));
    }
    if (0..3).any(|c| image.planes[c].len() != image.plane_width(c) as usize * h as usize) {
        return bad("a plane has the wrong size".into());
    }
    if params.colour_transform && image.chroma != Chroma::Full {
        return bad("a colour transform needs 4:4:4".into());
    }
    let max = ((1u32 << depth) - 1) as u16;
    if image.planes.iter().any(|p| p.iter().any(|&v| v > max)) {
        return bad(format!("samples over {depth} bits"));
    }
    let lossless = params.coding == Coding::Lossless;
    let precincts: Vec<(u32, u32)> = (0..=LEVELS)
        .map(|r| if r == 0 { (7, 7) } else { (8, 8) })
        .collect();
    let components: Vec<Component> = (0..3)
        .into_par_iter()
        .map(|c| {
            let cw = image.plane_width(c);
            let (pw, ph) = (cw as usize, h as usize);
            let plane = if lossless {
                let mut p = reversible_input(image, c, params.colour_transform);
                dwt53::forward_2d(&mut p, pw, ph, LEVELS);
                // Exact: the values stay far below 2^24.
                p.into_iter().map(|v| v as f32).collect()
            } else {
                let mut p = irreversible_input(image, c, params.colour_transform);
                dwt::forward_2d(&mut p, pw, ph, LEVELS);
                p
            };
            Component {
                plane,
                width: pw,
                resolutions: resolutions(cw, h, LEVELS, &precincts, (CB_EXP, CB_EXP)),
            }
        })
        .collect();

    let mut jobs = Vec::new();
    for (c, comp) in components.iter().enumerate() {
        for (r, resolution) in comp.resolutions.iter().enumerate() {
            for (b, band) in resolution.bands.iter().enumerate() {
                let step = Step::for_band(band.level, band.orient, depth as u32);
                let delta = if lossless {
                    1.0
                } else {
                    step.delta(depth as u32)
                };
                let expn = if lossless {
                    reversible_exponent(depth, band.orient)
                } else {
                    step.expn
                };
                let transform = if params.colour_transform {
                    ICT_NORMS[c]
                } else {
                    1.0
                };
                let weight = (delta * band_norm(band.level, band.orient) * transform).powi(2);
                let (ox, oy) = band_origin(band, &comp.resolutions, LEVELS);
                for (precinct, region) in precinct_regions(resolution, band, r as u32) {
                    let cbs = codeblocks(region, resolution.cbw, resolution.cbh);
                    let gw = cbs.iter().map(|c| c.0).max().map_or(0, |m| m + 1) as usize;
                    for (gx, gy, rect) in cbs {
                        let start = (oy + rect.y0 as usize) * comp.width + ox + rect.x0 as usize;
                        jobs.push(Job {
                            src: &comp.plane[start..],
                            stride: comp.width,
                            delta: delta as f32,
                            w: rect.width() as usize,
                            h: rect.height() as usize,
                            orient: band.orient,
                            weight,
                            comp: c,
                            res: r,
                            band: b,
                            precinct,
                            grid_index: gy as usize * gw + gx as usize,
                            // Without guard bits, which are only known once all is coded.
                            mb: expn as i32 - 1,
                        });
                    }
                }
            }
        }
    }
    let mut blocks: Vec<Block> = jobs
        .par_iter()
        .with_min_len(64)
        .map(|j| {
            let coded = encode_block(&j.values(), j.w, j.h, j.orient, None);
            Block {
                comp: j.comp,
                res: j.res,
                band: j.band,
                precinct: j.precinct,
                grid_index: j.grid_index,
                zero_bitplanes: j.mb - coded.num_bitplanes as i32,
                coded,
                weight: j.weight,
            }
        })
        .collect();
    // As many guard bits as the biggest coefficient needs; 2 is usual.
    let missing = blocks.iter().map(|b| b.zero_bitplanes).min().unwrap_or(0);
    let guard = (-missing).max(2);
    if guard > 7 {
        return bad("coefficients out of range".into());
    }
    for b in &mut blocks {
        b.zero_bitplanes += guard;
    }

    let res: [&[Resolution]; 3] = [0, 1, 2].map(|c| &components[c].resolutions[..]);
    #[allow(clippy::single_range_in_vec_init)] // one progression
    let progression = [0..LEVELS as usize + 1];
    let header = main_header(image, params, guard as u32, res[0]);
    let write = |choice: &[(u32, usize)]| {
        finish(
            &header,
            &assemble_tile_parts(&blocks, choice, &res, &progression),
        )
    };
    match params.coding {
        Coding::Lossless => {
            let all: Vec<(u32, usize)> = blocks
                .iter()
                .map(|b| (b.coded.passes.len() as u32, b.coded.data.len()))
                .collect();
            Ok(write(&all))
        }
        Coding::Lossy { max_bytes } => {
            let hulls: Vec<Vec<HullPoint>> = blocks
                .par_iter()
                .map(|b| hull(&b.coded, b.weight))
                .collect();
            let flat = FlatHulls::new(&hulls);
            let mut budget = max_bytes.saturating_sub(headers_overhead(res[0]));
            for _ in 0..12 {
                let l = bisect(|l| flat.bytes_at(l), budget);
                let stream = write(&choose(&blocks, &hulls, &[l; 3]));
                if stream.len() <= max_bytes {
                    return Ok(stream);
                }
                // Packet headers took more than expected.
                budget = budget.saturating_sub(stream.len() - max_bytes + 256);
            }
            bad(format!("doesn't fit in {max_bytes} bytes"))
        }
    }
}

/// DC level shift, then the reversible colour transform (Annex G.1, G.3).
fn reversible_input(image: &PlanarImage, c: usize, transform: bool) -> Vec<i32> {
    let shift = 1i32 << (image.depth - 1);
    let [r, g, b] = &image.planes;
    if !transform {
        return image.planes[c].iter().map(|&v| v as i32 - shift).collect();
    }
    let rgb = r.iter().zip(g).zip(b);
    match c {
        // ⌊(R + 2G + B) / 4⌋ of the shifted samples is the same as shifting the result.
        0 => rgb
            .map(|((&r, &g), &b)| ((r as i32 + 2 * g as i32 + b as i32) >> 2) - shift)
            .collect(),
        1 => rgb.map(|((_, &g), &b)| b as i32 - g as i32).collect(),
        _ => rgb.map(|((&r, &g), _)| r as i32 - g as i32).collect(),
    }
}

/// DC level shift, then the irreversible colour transform (Annex G.2).
fn irreversible_input(image: &PlanarImage, c: usize, transform: bool) -> Vec<f32> {
    let shift = (1u32 << (image.depth - 1)) as f32;
    let [r, g, b] = &image.planes;
    if !transform {
        return image.planes[c].iter().map(|&v| v as f32 - shift).collect();
    }
    let (kr, kg, kb) = super::encoder::ICT[c];
    r.iter()
        .zip(g)
        .zip(b)
        .map(|((&r, &g), &b)| {
            kr * (r as f32 - shift) + kg * (g as f32 - shift) + kb * (b as f32 - shift)
        })
        .collect()
}

/// SOC to the end of QCD. Subsampled components have the same bands, so QCD holds for all.
fn main_header(
    image: &PlanarImage,
    params: &MasterParams,
    guard: u32,
    res: &[Resolution],
) -> Vec<u8> {
    let lossless = params.coding == Coding::Lossless;
    let mut s = Vec::with_capacity(256);
    let put16 = |s: &mut Vec<u8>, v: u16| s.extend_from_slice(&v.to_be_bytes());
    put16(&mut s, 0xFF4F); // SOC
    put16(&mut s, 0xFF51); // SIZ
    put16(&mut s, 38 + 3 * 3);
    put16(&mut s, params.rsiz);
    for v in [
        image.width,
        image.height,
        0,
        0,
        image.width,
        image.height,
        0,
        0,
    ] {
        s.extend_from_slice(&v.to_be_bytes());
    }
    put16(&mut s, 3);
    for c in 0..3 {
        let half = c > 0 && image.chroma == Chroma::Half;
        s.extend_from_slice(&[image.depth - 1, if half { 2 } else { 1 }, 1]);
    }
    put16(&mut s, 0xFF52); // COD: precincts, CPRL, one layer
    put16(&mut s, 12 + LEVELS as u16 + 1);
    s.extend_from_slice(&[1, 4, 0, 1, u8::from(params.colour_transform)]);
    let cb = (CB_EXP - 2) as u8;
    s.extend_from_slice(&[LEVELS as u8, cb, cb, 0, u8::from(lossless)]);
    s.extend(res.iter().map(|r| ((r.ppy << 4) | r.ppx) as u8));
    let bands: Vec<_> = res.iter().flat_map(|r| &r.bands).collect();
    put16(&mut s, 0xFF5C); // QCD
    if lossless {
        put16(&mut s, 3 + bands.len() as u16);
        s.push((guard << 5) as u8);
        s.extend(
            bands
                .iter()
                .map(|b| (reversible_exponent(image.depth, b.orient) << 3) as u8),
        );
    } else {
        put16(&mut s, 3 + 2 * bands.len() as u16);
        s.push((guard << 5 | 2) as u8);
        for b in bands {
            let step = Step::for_band(b.level, b.orient, image.depth as u32);
            put16(&mut s, step.qcd_value());
        }
    }
    s
}

/// The main header, TLM, comment, tile-parts and EOC.
fn finish(header: &[u8], parts: &[Vec<u8>]) -> Vec<u8> {
    let mut s = Vec::with_capacity(header.len() + parts.iter().map(Vec::len).sum::<usize>() + 128);
    s.extend_from_slice(header);
    let put16 = |s: &mut Vec<u8>, v: u16| s.extend_from_slice(&v.to_be_bytes());
    let length = |p: &Vec<u8>| (14 + p.len() as u32).to_be_bytes();
    put16(&mut s, 0xFF55); // TLM: 8-bit tile index, 32-bit lengths
    put16(&mut s, 4 + 5 * parts.len() as u16);
    s.extend_from_slice(&[0, 0x50]);
    for p in parts {
        s.push(0);
        s.extend_from_slice(&length(p));
    }
    let comment = b"Created by KDCP";
    put16(&mut s, 0xFF64);
    put16(&mut s, 4 + comment.len() as u16);
    put16(&mut s, 1);
    s.extend_from_slice(comment);
    for (i, p) in parts.iter().enumerate() {
        put16(&mut s, 0xFF90); // SOT
        put16(&mut s, 10);
        put16(&mut s, 0);
        s.extend_from_slice(&length(p));
        s.extend_from_slice(&[i as u8, parts.len() as u8]);
        put16(&mut s, 0xFF93); // SOD
        s.extend_from_slice(p);
    }
    put16(&mut s, 0xFFD9);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OpenJpeg;
    use crate::inspect::parse;

    /// Smooth shading, hard edges and noise, over the whole range.
    fn picture(w: u32, h: u32, depth: u8, chroma: Chroma) -> PlanarImage {
        let max = (1u32 << depth) - 1;
        let mut seed = 0x1234_5678u32;
        let mut image = PlanarImage {
            width: w,
            height: h,
            depth,
            chroma,
            planes: Default::default(),
        };
        for c in 0..3 {
            let pw = image.plane_width(c);
            image.planes[c] = (0..pw * h)
                .map(|i| {
                    let (x, y) = (i % pw, i / pw);
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let edge = if (x / 23 + y / 17 + c as u32).is_multiple_of(5) {
                        max
                    } else {
                        (x * 7 + y * 3 * (c as u32 + 1)) * max / 4096 % (max + 1)
                    };
                    let noise = seed % (max / 64 + 2);
                    (if edge > max / 2 {
                        edge - noise
                    } else {
                        edge + noise
                    }) as u16
                })
                .collect();
        }
        image
    }

    fn params(image: &PlanarImage, coding: Coding, colour_transform: bool) -> MasterParams {
        let (w, h) = (image.width, image.height);
        MasterParams {
            coding,
            colour_transform,
            rsiz: imf_rsiz(w, h, image.chroma, 24.0, coding).unwrap(),
        }
    }

    #[test]
    fn lossless_is_bit_exact_through_openjpeg() {
        for (w, h) in [(640, 360), (333, 217), (17, 5), (1, 1)] {
            for depth in [8, 10, 12, 16] {
                for (chroma, rct) in [
                    (Chroma::Full, true),
                    (Chroma::Full, false),
                    (Chroma::Half, false),
                ] {
                    let p = picture(w, h, depth, chroma);
                    let cs = encode_master(&p, &params(&p, Coding::Lossless, rct)).unwrap();
                    let back = OpenJpeg.decode_planar(&cs).unwrap();
                    assert!(back == p, "{w}×{h} {depth} bits {chroma:?} RCT {rct}");
                }
            }
        }
    }

    #[test]
    fn worst_case_samples_survive() {
        // Checkerboards of full-scale opposites push the wavelet's gain the furthest.
        for depth in [12u8, 16] {
            let max = ((1u32 << depth) - 1) as u16;
            let (w, h) = (96u32, 96u32);
            let plane = |f: &dyn Fn(u32, u32) -> bool| -> Vec<u16> {
                (0..w * h)
                    .map(|i| if f(i % w, i / w) { max } else { 0 })
                    .collect()
            };
            let p = PlanarImage {
                width: w,
                height: h,
                depth,
                chroma: Chroma::Full,
                planes: [
                    plane(&|x, y| (x + y) % 2 == 0),
                    plane(&|x, y| (x + y) % 2 == 1),
                    plane(&|x, y| (x / 2 + y / 2) % 2 == 0),
                ],
            };
            let cs = encode_master(&p, &params(&p, Coding::Lossless, true)).unwrap();
            assert!(OpenJpeg.decode_planar(&cs).unwrap() == p, "{depth} bits");
        }
    }

    fn psnr(a: &PlanarImage, b: &PlanarImage) -> f64 {
        let (mut sum, mut n) = (0.0, 0.0);
        for (a, b) in a.planes.iter().zip(&b.planes) {
            n += a.len() as f64;
            sum += a
                .iter()
                .zip(b)
                .map(|(a, b)| (*a as f64 - *b as f64).powi(2))
                .sum::<f64>();
        }
        let max = ((1u32 << a.depth) - 1) as f64;
        10.0 * (max * max / (sum / n).max(1e-9)).log10()
    }

    #[test]
    fn lossy_keeps_its_budget_and_quality() {
        for depth in [10, 12] {
            for (chroma, ict) in [(Chroma::Full, true), (Chroma::Half, false)] {
                let p = picture(640, 360, depth, chroma);
                let mut last = 0.0;
                for max_bytes in [60_000, 180_000, 400_000] {
                    let cs =
                        encode_master(&p, &params(&p, Coding::Lossy { max_bytes }, ict)).unwrap();
                    assert!(cs.len() <= max_bytes, "{}", cs.len());
                    let back = OpenJpeg.decode_planar(&cs).unwrap();
                    assert_eq!((back.depth, back.chroma), (depth, chroma));
                    let q = psnr(&back, &p);
                    assert!(q > last + 3.0, "{depth} {chroma:?} {max_bytes}: {q:.1} dB");
                    last = q;
                }
                assert!(last > 45.0, "{depth} {chroma:?}: {last:.1} dB");
            }
        }
    }

    #[test]
    fn headers_say_what_is_inside() {
        let p = picture(320, 180, 10, Chroma::Half);
        let cs = encode_master(&p, &params(&p, Coding::Lossless, false)).unwrap();
        let i = parse(&cs).unwrap();
        assert_eq!(i.precision, [10, 10, 10]);
        assert_eq!(i.subsampling, [(1, 1), (2, 1), (2, 1)]);
        assert!(!i.irreversible && !i.mct);
        assert_eq!((i.progression, i.decomposition_levels), (4, 5));
        assert_eq!(i.rsiz & 0xff00, 0x0700);
    }

    #[test]
    fn levels_grow_with_size_and_rate() {
        let lossy = |mbps: usize| Coding::Lossy {
            max_bytes: mbps * 1_000_000 / 8 / 24,
        };
        let rsiz = |w, h, c| imf_rsiz(w, h, Chroma::Full, 24.0, c);
        // 2048 × 1080 × 3 × 24 = 159 Msamples/s: main level 3; up to 200 Mbit/s: sublevel 1.
        assert_eq!(rsiz(2048, 1080, lossy(200)), Some(0x0413));
        // 800 Mbit/s is sublevel 3, which starts at main level 5.
        assert_eq!(rsiz(2048, 1080, lossy(800)), Some(0x0435));
        assert_eq!(rsiz(3840, 2160, lossy(800)), Some(0x0536));
        assert_eq!(rsiz(2048, 1080, Coding::Lossless), Some(0x0703));
        assert_eq!(rsiz(3840, 2160, Coding::Lossless), Some(0x0806));
        assert_eq!(rsiz(9000, 1080, lossy(200)), None);
    }

    #[test]
    fn refuses_what_it_cannot_code() {
        let mut p = picture(32, 32, 10, Chroma::Half);
        let good = params(&p, Coding::Lossless, false);
        let transform = MasterParams {
            colour_transform: true,
            ..good
        };
        assert!(encode_master(&p, &transform).is_err());
        p.planes[0][3] = 1024;
        assert!(encode_master(&p, &good).is_err());
        p.planes[0].pop();
        assert!(encode_master(&p, &good).is_err());
    }
}
