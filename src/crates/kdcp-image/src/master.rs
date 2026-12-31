//! Pictures for IMF masters: R'G'B' or Y'CbCr of a Rec. 709 or Rec. 2020 display, both standard
//! dynamic range and gamma 2.4 (ITU-R BT.1886), as planes of 10 or 12 bits.
//!
//! Video that already is in the target's colour space passes through unchanged. Anything else
//! goes through linear light and CIE XYZ.

use crate::RgbF32Image;
use crate::colour::{
    ColourConversion, D65, Mat3, Primaries, TransferFunction, bradford, invert, mul,
};

/// Converts working-format R'G'B' into the R'G'B' of a master.
pub struct MasterConverter {
    /// `None`: the source already has the target's primaries and curve.
    change: Option<Change>,
}

struct Change {
    /// 16-bit encoded value → linear light.
    linearise: Vec<f32>,
    matrix: [[f32; 3]; 3],
}

impl MasterConverter {
    /// `source`'s conversion to X'Y'Z' says what its R'G'B' means. `target`'s white is D65.
    pub fn new(source: &ColourConversion, target: &Primaries) -> Self {
        // Rec. 709 video is graded on a BT.1886 display, whatever the camera curve was; that is
        // also how players show the result.
        let curve = match source.transfer {
            TransferFunction::Bt709Inverse => TransferFunction::BT1886,
            t => t,
        };
        if source.primaries == *target && curve == TransferFunction::BT1886 {
            return MasterConverter { change: None };
        }
        let adapt = bradford(source.primaries.white, D65);
        let to_target: Mat3 = mul(
            &invert(&target.rgb_to_xyz()),
            &mul(&adapt, &source.primaries.rgb_to_xyz()),
        );
        MasterConverter {
            change: Some(Change {
                linearise: (0..=u16::MAX)
                    .map(|v| curve.to_linear(v as f64 / 65535.0) as f32)
                    .collect(),
                matrix: to_target.map(|row| row.map(|c| c as f32)),
            }),
        }
    }

    /// Converts `img` in place. Colours outside the target's gamut are clipped.
    pub fn convert(&self, img: &mut RgbF32Image) {
        let Some(c) = &self.change else { return };
        let linear = |v: f32| c.linearise[(v.clamp(0.0, 1.0) * 65535.0).round() as usize];
        for p in img.data_mut().as_chunks_mut::<3>().0 {
            let rgb = p.map(linear);
            for (out, row) in p.iter_mut().zip(&c.matrix) {
                let v = row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2];
                *out = v.clamp(0.0, 1.0).powf(1.0 / 2.4);
            }
        }
    }
}

/// Full-range R'G'B' planes: 0 to 2^depth − 1.
pub fn rgb_planes(img: &RgbF32Image, depth: u8) -> [Vec<u16>; 3] {
    let max = ((1u32 << depth) - 1) as f32;
    std::array::from_fn(|c| {
        img.data()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| (p[c].clamp(0.0, 1.0) * max).round() as u16)
            .collect()
    })
}

/// Video-range Y'CbCr planes with half-width chroma (ITU-R BT.709 / BT.2020): luma 16–235 and
/// chroma 16–240 in units of 2^(depth − 8). Each chroma sample sits on a left luma sample, and
/// is filtered [1 2 1]/4 around it.
pub fn ycbcr422_planes(img: &RgbF32Image, depth: u8, primaries: &Primaries) -> [Vec<u16>; 3] {
    // The standards' own, rounded coefficients.
    let (kr, kb) = if *primaries == Primaries::REC2020 {
        (0.2627f32, 0.0593f32)
    } else {
        (0.2126, 0.0722)
    };
    let kg = 1.0 - kr - kb;
    let unit = (1u32 << (depth - 8)) as f32;
    let (w, h) = (img.width() as usize, img.height() as usize);
    let half = w.div_ceil(2);
    let mut planes = [
        Vec::with_capacity(w * h),
        Vec::with_capacity(half * h),
        Vec::with_capacity(half * h),
    ];
    let mut chroma = vec![[0f32; 2]; w];
    for row in img.data().chunks_exact(w * 3) {
        for (p, c) in row.as_chunks::<3>().0.iter().zip(&mut chroma) {
            let [r, g, b] = p.map(|v| v.clamp(0.0, 1.0));
            let y = kr * r + kg * g + kb * b;
            planes[0].push(((219.0 * y + 16.0) * unit).round() as u16);
            *c = [(b - y) / (2.0 * (1.0 - kb)), (r - y) / (2.0 * (1.0 - kr))];
        }
        for x in (0..w).step_by(2) {
            let (before, after) = (chroma[x.saturating_sub(1)], chroma[(x + 1).min(w - 1)]);
            for i in 0..2 {
                let v = (before[i] + 2.0 * chroma[x][i] + after[i]) / 4.0;
                planes[i + 1].push(((224.0 * v + 128.0) * unit).round() as u16);
            }
        }
    }
    planes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(pixels: &[[f32; 3]]) -> RgbF32Image {
        RgbF32Image::from_vec(pixels.len() as u32, 1, pixels.concat()).unwrap()
    }

    #[test]
    fn rec709_video_is_untouched() {
        let before = image(&[[0.1, 0.5, 0.9], [0.0, 1.0, 0.25]]);
        for source in [ColourConversion::REC709, ColourConversion::REC1886] {
            let mut img = before.clone();
            MasterConverter::new(&source, &Primaries::REC709).convert(&mut img);
            assert_eq!(img, before);
        }
    }

    #[test]
    fn white_stays_white_and_709_red_fits_in_2020() {
        for source in [
            ColourConversion::REC709,
            ColourConversion::DCI_P3,
            ColourConversion::P3_D65,
            ColourConversion::SRGB,
        ] {
            let mut img = image(&[[1.0; 3], [0.0; 3]]);
            MasterConverter::new(&source, &Primaries::REC2020).convert(&mut img);
            assert!(
                img.data()[..3].iter().all(|v| (v - 1.0).abs() < 1e-4),
                "{source:?}: {:?}",
                img.data()
            );
            assert_eq!(&img.data()[3..], &[0.0; 3]);
        }
        // ITU-R BT.2087: linear Rec. 709 red is (0.6274, 0.0691, 0.0164) in Rec. 2020.
        let mut img = image(&[[1.0, 0.0, 0.0]]);
        MasterConverter::new(&ColourConversion::REC709, &Primaries::REC2020).convert(&mut img);
        for (v, e) in img.data().iter().zip([0.6274f32, 0.0691, 0.0164]) {
            assert!((v.powf(2.4) - e).abs() < 2e-4, "{:?}", img.data());
        }
    }

    #[test]
    fn planes_hit_the_reference_levels() {
        let img = image(&[[1.0; 3], [1.0; 3], [0.0; 3], [0.0; 3]]);
        assert_eq!(rgb_planes(&img, 12)[1], [4095, 4095, 0, 0]);
        let [y, cb, cr] = ycbcr422_planes(&img, 10, &Primaries::REC709);
        assert_eq!(y, [940, 940, 64, 64]);
        assert_eq!((cb, cr), (vec![512; 2], vec![512; 2]));
        // Full blue has the highest Cb, 240 in 8-bit terms.
        let blue = image(&[[0.0, 0.0, 1.0]; 2]);
        assert_eq!(ycbcr422_planes(&blue, 10, &Primaries::REC709)[1], [960]);
        assert_eq!(ycbcr422_planes(&blue, 10, &Primaries::REC2020)[1], [960]);
    }
}
