//! Resizing: Lanczos3 for the picture (our own separable f32 filter), bilinear for previews
//! (`fast_image_resize`).

use fast_image_resize::images::{Image as FirImage, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use rayon::prelude::*;

use crate::colour::madd;
use crate::{Error, Result, Rgb16Image, RgbF32Image};

/// Output rows per rayon task.
const ROWS: usize = 16;

/// Resizes to exactly `width`×`height` with a Lanczos3 filter. Lanczos can overshoot slightly
/// outside 0–1; the colour conversion clamps, so callers don't need to.
///
/// The weights are the ones `fast_image_resize` (and Pillow) use, but the sums are in f32 with
/// fused multiply-add rather than scalar f64, so results differ from it by float rounding only
/// (about 1e-6). Each output row is made in two steps, with no intermediate image: a vertical
/// pass sums whole source rows into one row buffer, then a horizontal pass filters that buffer
/// one RGB pixel (4 lanes, the 4th ignored) at a time.
pub fn resize(src: &RgbF32Image, width: u32, height: u32) -> Result<RgbF32Image> {
    if (src.width(), src.height()) == (width, height) {
        return Ok(src.clone());
    }
    if src.width() == 0 || src.height() == 0 || width == 0 || height == 0 {
        return Err(Error::Resize(format!(
            "cannot resize {}×{} to {width}×{height}",
            src.width(),
            src.height()
        )));
    }
    let in_w = src.width() as usize;
    let vert = Taps::lanczos3(src.height(), height);
    let horiz = (src.width() != width).then(|| Taps::lanczos3(src.width(), width));
    // Row buffer: the source width, plus room for the fixed-size horizontal window past the
    // right edge and the 4th lane of the last pixel (all zero, with zero weights).
    let pad = horiz.as_ref().map_or(0, |h| h.window * 3 + 1);
    let mut dst = RgbF32Image::new(width, height);
    let stride = width as usize * 3;
    dst.data_mut()
        .par_chunks_mut(stride * ROWS)
        .enumerate()
        .for_each(|(chunk, rows)| {
            let mut buf = vec![0.0f32; in_w * 3 + pad];
            for (i, out) in rows.chunks_exact_mut(stride).enumerate() {
                let y = chunk * ROWS + i;
                let line = &mut buf[..in_w * 3];
                let (start, weights) = vert.bound(y);
                let mut first = true;
                for (j, &w) in weights.iter().enumerate() {
                    let row = src.row(start as u32 + j as u32);
                    if first {
                        line.iter_mut().zip(row).for_each(|(l, &v)| *l = w * v);
                        first = false;
                    } else {
                        line.iter_mut()
                            .zip(row)
                            .for_each(|(l, &v)| *l = madd(w, v, *l));
                    }
                }
                match &horiz {
                    Some(h) => h.filter_row(&buf, out),
                    None => out.copy_from_slice(&buf[..stride]),
                }
            }
        });
    Ok(dst)
}

/// The filter weights for one direction: for each output pixel, where its source window starts
/// and the weights over it.
pub struct Taps {
    /// Weights per output pixel: always `window` of them (zero past the real ones), so the
    /// horizontal pass has a fixed-length loop.
    weights: Vec<f32>,
    /// Weights per output pixel in `weights`.
    window: usize,
    /// For each output pixel: first source pixel and how many weights are real.
    bounds: Vec<(usize, usize)>,
}

impl Taps {
    /// Lanczos3 weights from `in_size` to `out_size` pixels, as `fast_image_resize` 6
    /// computes them (`precompute_coefficients` with an adaptive kernel size): a window of
    /// 3 × max(scale, 1) source pixels each side of the centre, zero weights trimmed from both
    /// ends, normalised to sum to 1.
    pub fn lanczos3(in_size: u32, out_size: u32) -> Self {
        let scale = in_size as f64 / out_size as f64;
        let filter_scale = scale.max(1.0);
        let radius = 3.0 * filter_scale;
        let window = radius.ceil() as usize * 2 + 1;
        let mut weights = Vec::with_capacity(window * out_size as usize);
        let mut bounds = Vec::with_capacity(out_size as usize);
        let mut w = Vec::with_capacity(window);
        for out in 0..out_size {
            let in_center = (out as f64 + 0.5) * scale;
            let x_min = (in_center - radius).floor().max(0.0) as u32;
            let x_max = (in_center + radius).ceil().min(in_size as f64) as u32;
            let center = in_center - 0.5;
            w.clear();
            let mut start = x_min;
            for x in x_min..x_max {
                let v = lanczos3((x as f64 - center) / filter_scale);
                if x == start && v == 0.0 {
                    start += 1;
                } else {
                    w.push(v);
                }
            }
            while w.last() == Some(&0.0) {
                w.pop();
            }
            let sum: f64 = w.iter().sum();
            if sum != 0.0 {
                w.iter_mut().for_each(|v| *v /= sum);
            }
            bounds.push((start as usize, w.len()));
            weights.extend(w.iter().map(|&v| v as f32));
            weights.resize(weights.len() + window - w.len(), 0.0);
        }
        Taps {
            weights,
            window,
            bounds,
        }
    }

    /// Weights per output pixel.
    pub fn window(&self) -> usize {
        self.window
    }

    /// `window` weights for each output pixel (zero past the real ones).
    pub fn weights(&self) -> &[f32] {
        &self.weights
    }

    /// The first source pixel of each output pixel's window.
    pub fn starts(&self) -> impl Iterator<Item = u32> + '_ {
        self.bounds.iter().map(|b| b.0 as u32)
    }

    /// First source pixel and the real weights of output pixel `i`.
    fn bound(&self, i: usize) -> (usize, &[f32]) {
        let (start, len) = self.bounds[i];
        (start, &self.weights[i * self.window..][..len])
    }

    /// Filters one row of RGB pixels. `src` must have `window * 3 + 1` samples of padding past
    /// the source row.
    fn filter_row(&self, src: &[f32], out: &mut [f32]) {
        // A fixed window lets the tap loop unroll with no bounds checks. 7 is any upscale or
        // mild downscale; 9–15 cover downscales up to 2.5×.
        match self.window {
            7 => self.filter_row_n::<7>(src, out),
            9 => self.filter_row_n::<9>(src, out),
            11 => self.filter_row_n::<11>(src, out),
            13 => self.filter_row_n::<13>(src, out),
            15 => self.filter_row_n::<15>(src, out),
            _ => self.filter_row_any(src, out),
        }
    }

    /// Each pixel is summed as 4 lanes (R, G, B and the next pixel's R, unused), which
    /// LLVM turns into one vector FMA per tap; 4 pixels per step, so their FMA chains overlap
    /// instead of each waiting on the last. All 4 lanes are stored, over the next pixel's red
    /// (rewritten next): if the 4th lane were dropped, LLVM would go back to scalar code. The
    /// last pixel has no next pixel, so the tail is done 3 lanes at a time.
    ///
    /// Hand-written NEON (intrinsics, 1–2 sums per pixel, various stores) was 15–30% slower.
    #[inline(always)]
    fn filter_row_n<const K: usize>(&self, src: &[f32], out: &mut [f32]) {
        let n = out.len() / 3;
        let weights: &[[f32; K]] = self.weights.as_chunks::<K>().0;
        let mut x = 0;
        while x + 4 < n {
            let mut acc = [[0.0f32; 4]; 4];
            for (i, a) in acc.iter_mut().enumerate() {
                let w = &weights[x + i];
                let win = &src[self.bounds[x + i].0 * 3..][..K * 3 + 1];
                for j in 0..K {
                    let p = &win[j * 3..j * 3 + 4];
                    for l in 0..4 {
                        a[l] = madd(w[j], p[l], a[l]);
                    }
                }
            }
            for (i, a) in acc.iter().enumerate() {
                out[(x + i) * 3..(x + i) * 3 + 4].copy_from_slice(a);
            }
            x += 4;
        }
        self.filter_tail::<K>(src, out, x);
    }

    /// Pixels `from..` of a row, one at a time (the last one has no next pixel to spill into).
    fn filter_tail<const K: usize>(&self, src: &[f32], out: &mut [f32], from: usize) {
        let weights: &[[f32; K]] = self.weights.as_chunks::<K>().0;
        for x in from..out.len() / 3 {
            let w = &weights[x];
            let win = &src[self.bounds[x].0 * 3..][..K * 3 + 1];
            let mut a = [0.0f32; 3];
            for j in 0..K {
                for l in 0..3 {
                    a[l] = madd(w[j], win[j * 3 + l], a[l]);
                }
            }
            out[x * 3..x * 3 + 3].copy_from_slice(&a);
        }
    }

    fn filter_row_any(&self, src: &[f32], out: &mut [f32]) {
        let k = self.window;
        for ((px, w), &(start, _)) in out
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(self.weights.chunks_exact(k))
            .zip(&self.bounds)
        {
            let win = &src[start * 3..][..k * 3 + 1];
            let mut acc = [0.0f32; 3];
            for (j, &w) in w.iter().enumerate() {
                for l in 0..3 {
                    acc[l] = madd(w, win[j * 3 + l], acc[l]);
                }
            }
            *px = acc;
        }
    }
}

/// The Lanczos3 kernel: sinc(x)·sinc(x/3) inside ±3.
fn lanczos3(x: f64) -> f64 {
    fn sinc(x: f64) -> f64 {
        if x == 0.0 {
            1.0
        } else {
            let x = x * std::f64::consts::PI;
            x.sin() / x
        }
    }
    if (-3.0..3.0).contains(&x) {
        sinc(x) * sinc(x / 3.0)
    } else {
        0.0
    }
}

/// Resizes the `(left, top, width, height)` region of a 16-bit image to `width`×`height` with
/// a bilinear filter (fast; for previews).
pub fn resize_u16_region(
    src: &Rgb16Image,
    region: (u32, u32, u32, u32),
    width: u32,
    height: u32,
) -> Result<Rgb16Image> {
    let err = |e: &dyn std::fmt::Display| Error::Resize(e.to_string());
    let (left, top, rw, rh) = region;
    let mut data = vec![0u16; width as usize * height as usize * 3];
    {
        let src_view = ImageRef::new(
            src.width(),
            src.height(),
            bytemuck::cast_slice(src.data()),
            PixelType::U16x3,
        )
        .map_err(|e| err(&e))?;
        let mut dst_view = FirImage::from_slice_u8(
            width,
            height,
            bytemuck::cast_slice_mut(&mut data),
            PixelType::U16x3,
        )
        .map_err(|e| err(&e))?;
        let options = ResizeOptions::new()
            .crop(left as f64, top as f64, rw as f64, rh as f64)
            .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
        Resizer::new()
            .resize(&src_view, &mut dst_view, &options)
            .map_err(|e| err(&e))?;
    }
    Rgb16Image::from_vec(width, height, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_colour_stays_flat() {
        let src = RgbF32Image::from_vec(8, 6, [0.25f32, 0.5, 0.75].repeat(48)).unwrap();
        let out = resize(&src, 20, 14).unwrap();
        assert_eq!((out.width(), out.height()), (20, 14));
        for px in out.data().as_chunks::<3>().0.iter() {
            for (v, e) in px.iter().zip([0.25, 0.5, 0.75]) {
                assert!((v - e).abs() < 1e-4, "{px:?}");
            }
        }
    }

    /// The previous implementation (`fast_image_resize`, scalar f64 sums).
    fn reference(src: &RgbF32Image, width: u32, height: u32) -> RgbF32Image {
        let src_view = ImageRef::new(
            src.width(),
            src.height(),
            bytemuck::cast_slice(src.data()),
            PixelType::F32x3,
        )
        .unwrap();
        let mut dst = RgbF32Image::new(width, height);
        let mut dst_view = FirImage::from_slice_u8(
            width,
            height,
            bytemuck::cast_slice_mut(dst.data_mut()),
            PixelType::F32x3,
        )
        .unwrap();
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
        Resizer::new()
            .resize(&src_view, &mut dst_view, &options)
            .unwrap();
        dst
    }

    #[test]
    fn matches_fast_image_resize() {
        // Sharp detail (noise plus hard edges) is where filter differences show most.
        let (w, h) = (97u32, 61u32);
        let mut seed = 0x2545_f491u32;
        let data = (0..w * h * 3)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let edge = if (i / 3 % w) < w / 2 { 0.9 } else { 0.05 };
                edge * 0.7 + (seed % 1000) as f32 / 1000.0 * 0.3
            })
            .collect();
        let src = RgbF32Image::from_vec(w, h, data).unwrap();
        // Up, down, a large down (wider window), one dimension unchanged, and odd sizes.
        for (ow, oh) in [
            (131, 79),
            (40, 25),
            (13, 9),
            (97, 40),
            (50, 61),
            (1, 1),
            (200, 3),
        ] {
            let ours = resize(&src, ow, oh).unwrap();
            let theirs = reference(&src, ow, oh);
            let worst = ours
                .data()
                .iter()
                .zip(theirs.data())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(worst < 2e-6, "{ow}×{oh}: max difference {worst}");
        }
    }

    #[test]
    fn same_size_is_a_copy() {
        let src = RgbF32Image::from_vec(2, 1, vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6]).unwrap();
        assert_eq!(resize(&src, 2, 1).unwrap(), src);
    }
}
