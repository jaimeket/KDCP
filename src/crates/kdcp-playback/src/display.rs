//! XYZ 12-bit (DCDM) → 8-bit display RGBA for the Player.

use kdcp_image::Xyz12Image;
use kdcp_image::colour::{Primaries, dcdm_decode, xyz_to_display};
use rayon::prelude::*;

/// The display the picture is converted for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    /// Rec. 709 primaries, sRGB-style transfer (laptop displays).
    #[default]
    Rec709,
    /// Display P3 (D65 white), sRGB-style transfer: wide-gamut Macs.
    DisplayP3,
}

/// A 3×3 matrix and two lookup tables, built once.
pub struct DisplayConverter {
    /// 12-bit code → linear XYZ (DCDM scale).
    decode: Vec<f32>,
    matrix: [[f32; 3]; 3],
    /// Linear 0–1 in 4096 steps → display code (sRGB OETF).
    encode: Vec<u8>,
}

impl DisplayConverter {
    pub fn new(display: Display) -> Self {
        let primaries = match display {
            Display::Rec709 => Primaries::REC709,
            Display::DisplayP3 => Primaries::P3_D65,
        };
        let m = xyz_to_display(&primaries);
        let encode = (0..4096u32)
            .map(|i| {
                let l = i as f64 / 4095.0;
                let v = if l <= 0.003_130_8 {
                    12.92 * l
                } else {
                    1.055 * l.powf(1.0 / 2.4) - 0.055
                };
                (v * 255.0).round().clamp(0.0, 255.0) as u8
            })
            .collect();
        DisplayConverter {
            decode: (0..4096u16).map(|c| dcdm_decode(c) as f32).collect(),
            matrix: m.map(|r| r.map(|v| v as f32)),
            encode,
        }
    }

    /// Converts to RGBA (alpha 255), `width × height × 4` bytes.
    pub fn convert(&self, img: &Xyz12Image) -> Vec<u8> {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut out = vec![255u8; w * h * 4];
        out.par_chunks_mut(w * 4)
            .zip(img.data().par_chunks(w * 3))
            .for_each(|(dst, src)| {
                let m = &self.matrix;
                for (d, s) in dst
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<3>().0)
                {
                    let x = self.decode[(s[0] & 0xFFF) as usize];
                    let y = self.decode[(s[1] & 0xFFF) as usize];
                    let z = self.decode[(s[2] & 0xFFF) as usize];
                    for c in 0..3 {
                        let lin = m[c][0] * x + m[c][1] * y + m[c][2] * z;
                        let i = (lin.clamp(0.0, 1.0) * 4095.0 + 0.5) as usize;
                        d[c] = self.encode[i];
                    }
                }
            });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_black_and_grey_convert_sensibly() {
        let c = DisplayConverter::new(Display::Rec709);
        let mut img = Xyz12Image::new(3, 1);
        // Black; the DCI reference white (Y = 48 cd/m² is code ≈ 3794); mid-grey.
        let d = |v: f64| kdcp_image::colour::dcdm_encode(v);
        let white = kdcp_image::colour::DCI_WHITE;
        let (wx, wy, wz) = (white.x / white.y, 1.0, (1.0 - white.x - white.y) / white.y);
        img.data_mut().copy_from_slice(&[
            0,
            0,
            0,
            d(wx),
            d(wy),
            d(wz),
            d(0.18 * wx),
            d(0.18 * wy),
            d(0.18 * wz),
        ]);
        let rgba = c.convert(&img);
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
        for ch in 0..3 {
            assert!(rgba[4 + ch] >= 250, "white {:?}", &rgba[4..8]);
        }
        // 18% grey in sRGB is about 118.
        for ch in 0..3 {
            assert!(
                (rgba[8 + ch] as i32 - 118).abs() <= 3,
                "grey {:?}",
                &rgba[8..12]
            );
        }
    }
}
