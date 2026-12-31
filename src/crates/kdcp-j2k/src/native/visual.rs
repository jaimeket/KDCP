//! Visual weighting: how much an error in each subband matters to an eye at a stated distance.
//!
//! ISO/IEC 15444-1 Annex J.8 describes the method: scale each band's distortion by the contrast
//! sensitivity function (CSF) at the frequencies the band covers, seen from the viewing
//! distance. The weights only steer rate control. Step sizes don't change and nothing is
//! signalled, so the codestream stays DCI-compliant.
//!
//! - Luma uses the Mannos–Sakrison CSF (1974), flat below its peak: coarse errors are never
//!   discounted, since they are seen from closer too.
//! - Chroma falls off sooner (Mullen 1985 measured about a third of luma's acuity), modelled as
//!   the same curve with the frequency scaled up.

use super::layout::Orient;

/// Frequency (cycles per degree) scale for the chroma components after the ICT.
const CHROMA_SCALE: f64 = 2.5;
/// No band is discounted by more than this: the far seats aren't the only ones, and a decoder
/// may zoom.
const FLOOR: f64 = 0.05;

/// Mannos–Sakrison contrast sensitivity at `f` cycles per degree, 1 at its peak and below.
fn csf(f: f64) -> f64 {
    const PEAK_F: f64 = 7.9;
    let s = |f: f64| 2.6 * (0.0192 + 0.114 * f) * (-(0.114 * f).powf(1.1)).exp();
    if f <= PEAK_F { 1.0 } else { s(f) / s(PEAK_F) }
}

/// The factor for the squared error of a band at `level` (1 = finest) of component `comp`
/// (0 luma, 1 and 2 chroma), for a picture `height` samples high seen from `distance` picture
/// heights.
pub fn band_weight(level: u32, orient: Orient, comp: usize, height: u32, distance: f64) -> f64 {
    // Samples per degree at the centre of the picture.
    let per_degree = height as f64 / (2.0 * (0.5 / distance).atan().to_degrees());
    let nyquist = per_degree / 2.0;
    // A detail band at level n covers the octave (nyquist / 2^n, nyquist / 2^(n-1)) in the
    // directions it is high-pass in, and 0 to its lower edge in the others.
    let hi = nyquist / f64::from(1u32 << (level - 1));
    let lo = hi / 2.0;
    let (x, y) = match orient {
        Orient::Ll => ((0.0, lo), (0.0, lo)),
        Orient::Hl => ((lo, hi), (0.0, lo)),
        Orient::Lh => ((0.0, lo), (lo, hi)),
        Orient::Hh => ((lo, hi), (lo, hi)),
    };
    let scale = if comp == 0 { 1.0 } else { CHROMA_SCALE };
    // Mean of CSF² over the band.
    const N: u32 = 8;
    let at = |(a, b): (f64, f64), i: u32| a + (b - a) * (i as f64 + 0.5) / N as f64;
    let mut sum = 0.0;
    for i in 0..N {
        for j in 0..N {
            sum += csf(at(x, i).hypot(at(y, j)) * scale).powi(2);
        }
    }
    (sum / (N * N) as f64).max(FLOOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finer_bands_matter_less_from_further_away() {
        let w = |level, orient, comp, d| band_weight(level, orient, comp, 1080, d);
        // Two picture heights from a 2K screen: about 38 samples per degree.
        assert!((w(5, Orient::Ll, 0, 2.0) - 1.0).abs() < 1e-9);
        assert!(w(1, Orient::Hh, 0, 2.0) < w(1, Orient::Hl, 0, 2.0));
        assert!(w(1, Orient::Hl, 0, 2.0) < w(2, Orient::Hl, 0, 2.0));
        assert!(w(1, Orient::Hl, 0, 4.0) < w(1, Orient::Hl, 0, 2.0));
        assert!(w(2, Orient::Hl, 1, 2.0) < w(2, Orient::Hl, 0, 2.0));
        assert_eq!(w(2, Orient::Hl, 0, 2.0), w(2, Orient::Lh, 0, 2.0));
        // Up close everything counts; the discount never reaches zero.
        assert!(w(1, Orient::Hh, 0, 0.3) > 0.99);
        assert!(w(1, Orient::Hh, 2, 20.0) >= FLOOR);
        // 4K's extra level is what 2K doesn't have; its second one is 2K's first.
        let k4 = band_weight(2, Orient::Hl, 0, 2160, 2.0);
        assert!((k4 - w(1, Orient::Hl, 0, 2.0)).abs() < 1e-9);
    }
}
