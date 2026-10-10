//! Separable resampling of `f32` planes.

use rayon::prelude::*;

/// The reconstruction filter for scaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    /// Triangle: fast, soft.
    Bilinear,
    /// Catmull-Rom: sharper than bilinear, a little ringing.
    Bicubic,
    /// Lanczos with three lobes: the sharpest, for final output.
    Lanczos3,
    /// Box average: for large downscales (previews); no ringing.
    Area,
}

impl Filter {
    fn support(self) -> f64 {
        match self {
            Filter::Nearest => 0.5,
            Filter::Bilinear => 1.0,
            Filter::Bicubic => 2.0,
            Filter::Lanczos3 => 3.0,
            Filter::Area => 0.5,
        }
    }

    fn weight(self, x: f64) -> f64 {
        let x = x.abs();
        match self {
            Filter::Nearest | Filter::Area => {
                if x <= 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
            Filter::Bilinear => (1.0 - x).max(0.0),
            Filter::Bicubic => {
                // Catmull-Rom (a = -0.5).
                if x < 1.0 {
                    1.5 * x * x * x - 2.5 * x * x + 1.0
                } else if x < 2.0 {
                    -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
                } else {
                    0.0
                }
            }
            Filter::Lanczos3 => {
                if x < 1e-9 {
                    1.0
                } else if x < 3.0 {
                    let px = std::f64::consts::PI * x;
                    3.0 * px.sin() * (px / 3.0).sin() / (px * px)
                } else {
                    0.0
                }
            }
        }
    }
}

/// For each output sample, `n` weights starting at source index `first`. All indices are in range
/// (weights that fell outside the source are folded into the edge samples).
pub struct Taps {
    /// Weights per output sample.
    pub n: usize,
    /// First source index per output sample.
    pub first: Vec<u32>,
    /// `n` weights per output sample, flattened.
    pub weights: Vec<f32>,
}

/// The filter taps for resampling `src` samples to `dst` along one axis.
pub fn taps(src: usize, dst: usize, filter: Filter) -> Taps {
    let scale = src as f64 / dst as f64;
    // Downscaling stretches the filter so every source sample contributes.
    let stretch = scale.max(1.0);
    let support = filter.support() * stretch;
    let n = ((support * 2.0).ceil() as usize + 1).min(src).max(1);
    let (mut first, mut weights) = (Vec::with_capacity(dst), Vec::with_capacity(dst * n));
    let mut w = vec![0f64; n];
    for x in 0..dst {
        let centre = (x as f64 + 0.5) * scale - 0.5;
        let lo = (centre - support).ceil() as i64;
        // Keep a window of exactly `n` taps inside the source.
        let start = lo.clamp(0, (src - n) as i64);
        w.iter_mut().for_each(|v| *v = 0.0);
        if filter == Filter::Nearest {
            let i = (centre + 0.5).floor().clamp(0.0, (src - 1) as f64) as i64;
            w[(i - start).clamp(0, n as i64 - 1) as usize] = 1.0;
        } else {
            let hi = (centre + support).floor() as i64;
            for pos in lo..=hi {
                let v = filter.weight((pos as f64 - centre) / stretch);
                // Out-of-range taps fold into the nearest edge sample.
                let at = (pos.clamp(0, src as i64 - 1) - start).clamp(0, n as i64 - 1) as usize;
                w[at] += v;
            }
        }
        let mut sum: f64 = w.iter().sum();
        if sum.abs() < 1e-12 {
            // No tap landed on the filter's support (a box between two samples): take the nearest.
            let i = (centre + 0.5).floor().clamp(0.0, (src - 1) as f64) as i64;
            w.iter_mut().for_each(|v| *v = 0.0);
            w[(i - start).clamp(0, n as i64 - 1) as usize] = 1.0;
            sum = 1.0;
        }
        let norm = 1.0 / sum;
        first.push(start as u32);
        weights.extend(w.iter().map(|&v| (v * norm) as f32));
    }
    Taps { n, first, weights }
}

/// Resamples a `sw × sh` plane to `dw × dh`.
pub fn resize_plane(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize, filter: Filter) -> Vec<f32> {
    assert!(src.len() >= sw * sh && sw > 0 && sh > 0 && dw > 0 && dh > 0);
    // Horizontal pass first when it shrinks the data (fewer rows to filter vertically).
    let hx = taps(sw, dw, filter);
    let hy = taps(sh, dh, filter);
    let mut mid = vec![0f32; dw * sh];
    mid.par_chunks_mut(dw).enumerate().for_each(|(y, out)| {
        let row = &src[y * sw..(y + 1) * sw];
        for (x, o) in out.iter_mut().enumerate() {
            let f = hx.first[x] as usize;
            let w = &hx.weights[x * hx.n..(x + 1) * hx.n];
            *o = row[f..f + hx.n].iter().zip(w).map(|(s, w)| s * w).sum();
        }
    });
    let mut out = vec![0f32; dw * dh];
    out.par_chunks_mut(dw).enumerate().for_each(|(y, out)| {
        let f = hy.first[y] as usize;
        let w = &hy.weights[y * hy.n..(y + 1) * hy.n];
        out.fill(0.0);
        for (k, &wk) in w.iter().enumerate() {
            if wk == 0.0 {
                continue;
            }
            let row = &mid[(f + k) * dw..(f + k + 1) * dw];
            out.iter_mut().zip(row).for_each(|(o, r)| *o += wk * r);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_images_stay_flat_for_every_filter() {
        for f in [Filter::Nearest, Filter::Bilinear, Filter::Bicubic, Filter::Lanczos3, Filter::Area] {
            for (sw, sh, dw, dh) in [(64, 48, 17, 9), (10, 10, 40, 33), (7, 5, 7, 5), (1920, 3, 5, 3)] {
                let out = resize_plane(&vec![0.37; sw * sh], sw, sh, dw, dh, f);
                assert!(out.iter().all(|v| (v - 0.37).abs() < 1e-5), "{f:?} {sw}x{sh}->{dw}x{dh}");
            }
        }
    }

    #[test]
    fn identity_size_is_exact_for_interpolating_filters() {
        let src: Vec<f32> = (0..12 * 7).map(|i| (i * 37 % 101) as f32).collect();
        for f in [Filter::Nearest, Filter::Bilinear, Filter::Bicubic, Filter::Lanczos3] {
            let out = resize_plane(&src, 12, 7, 12, 7, f);
            assert!(out.iter().zip(&src).all(|(a, b)| (a - b).abs() < 1e-3), "{f:?}");
        }
    }

    #[test]
    fn area_downscale_averages_blocks() {
        let src: Vec<f32> = (0..16).map(|i| i as f32).collect(); // 4x4
        let out = resize_plane(&src, 4, 4, 2, 2, Filter::Area);
        assert_eq!(out.iter().map(|v| v.round() as i32).collect::<Vec<_>>(), [3, 5, 11, 13]);
    }

    #[test]
    fn linear_ramp_survives_downscale() {
        let src: Vec<f32> = (0..100).map(|x| x as f32).collect();
        let out = resize_plane(&src, 100, 1, 25, 1, Filter::Bilinear);
        // Output i covers source 4i..4i+4: its centre is 4i + 1.5.
        for (i, v) in out.iter().enumerate().skip(1).take(22) {
            assert!((v - (4.0 * i as f32 + 1.5)).abs() < 0.3, "{i}: {v}");
        }
    }
}
