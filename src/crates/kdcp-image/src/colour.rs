//! Colour conversion from source R'G'B' to DCDM X'Y'Z' (SMPTE ST 428-1), plan §4.
//!
//! Per pixel: linearise with the source transfer function → 3×3 RGB→XYZ matrix (optionally
//! Bradford-adapted to the DCI white) → DCDM encode `CV = 4095·(48·v / 52.37)^(1/2.6)`.
//! Y = 1.0 is the source's peak white, which lands on 48 cd/m².

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{Image, Rgb16Image, RgbF32Image, Xyz12Image};

pub type Mat3 = [[f64; 3]; 3];

/// CIE 1931 xy chromaticity.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chromaticity {
    pub x: f64,
    pub y: f64,
}

const fn xy(x: f64, y: f64) -> Chromaticity {
    Chromaticity { x, y }
}

impl Chromaticity {
    /// XYZ with Y = 1.
    fn to_xyz(self) -> [f64; 3] {
        [self.x / self.y, 1.0, (1.0 - self.x - self.y) / self.y]
    }
}

pub const D65: Chromaticity = xy(0.3127, 0.3290);
pub const DCI_WHITE: Chromaticity = xy(0.314, 0.351);

/// Red, green and blue primaries plus the white point.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Primaries {
    pub red: Chromaticity,
    pub green: Chromaticity,
    pub blue: Chromaticity,
    pub white: Chromaticity,
}

impl Primaries {
    pub const REC709: Primaries = Primaries {
        red: xy(0.64, 0.33),
        green: xy(0.30, 0.60),
        blue: xy(0.15, 0.06),
        white: D65,
    };
    pub const REC2020: Primaries = Primaries {
        red: xy(0.708, 0.292),
        green: xy(0.170, 0.797),
        blue: xy(0.131, 0.046),
        white: D65,
    };
    pub const DCI_P3: Primaries = Primaries {
        red: xy(0.680, 0.320),
        green: xy(0.265, 0.690),
        blue: xy(0.150, 0.060),
        white: DCI_WHITE,
    };
    pub const P3_D65: Primaries = Primaries {
        white: D65,
        ..Self::DCI_P3
    };

    /// The normalised primary matrix: linear RGB → XYZ, with RGB (1,1,1) → white at Y = 1.
    pub fn rgb_to_xyz(&self) -> Mat3 {
        let [r, g, b] = [self.red.to_xyz(), self.green.to_xyz(), self.blue.to_xyz()];
        let p = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
        let s = mul_vec(&invert(&p), self.white.to_xyz());
        let mut m = p;
        for row in &mut m {
            for (c, scale) in row.iter_mut().zip(s) {
                *c *= scale;
            }
        }
        m
    }
}

/// Source electro-optical transfer: encoded value (0–1) → linear light (0–1).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransferFunction {
    /// IEC 61966-2-1 sRGB piecewise curve.
    Srgb,
    /// Inverse of the BT.709 camera OETF. Matches DCP-o-matic's "Rec. 709" preset.
    Bt709Inverse,
    /// Pure power law, e.g. 2.4 (BT.1886 display) or 2.6 (DCI-P3).
    Gamma {
        gamma: f64,
    },
    Linear,
}

impl TransferFunction {
    pub const BT1886: TransferFunction = TransferFunction::Gamma { gamma: 2.4 };

    pub fn to_linear(self, v: f64) -> f64 {
        let v = v.clamp(0.0, 1.0);
        match self {
            TransferFunction::Srgb => {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            }
            TransferFunction::Bt709Inverse => {
                if v < 0.081 {
                    v / 4.5
                } else {
                    ((v + 0.099) / 1.099).powf(1.0 / 0.45)
                }
            }
            TransferFunction::Gamma { gamma } => v.powf(gamma),
            TransferFunction::Linear => v,
        }
    }
}

/// The Video tab's colour conversion setting.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColourConversion {
    pub primaries: Primaries,
    pub transfer: TransferFunction,
    /// Bradford-adapt the source white to the DCI white (DCP-o-matic's "adjust white point").
    pub adjust_to_dci_white: bool,
}

impl ColourConversion {
    /// The default for video sources, matching DCP-o-matic's Rec. 709 preset.
    pub const REC709: Self = ColourConversion {
        primaries: Primaries::REC709,
        transfer: TransferFunction::Bt709Inverse,
        adjust_to_dci_white: false,
    };
    pub const SRGB: Self = ColourConversion {
        primaries: Primaries::REC709,
        transfer: TransferFunction::Srgb,
        adjust_to_dci_white: false,
    };
    pub const REC1886: Self = ColourConversion {
        primaries: Primaries::REC709,
        transfer: TransferFunction::BT1886,
        adjust_to_dci_white: false,
    };
    pub const REC2020: Self = ColourConversion {
        primaries: Primaries::REC2020,
        transfer: TransferFunction::BT1886,
        adjust_to_dci_white: false,
    };
    pub const P3_D65: Self = ColourConversion {
        primaries: Primaries::P3_D65,
        transfer: TransferFunction::Gamma { gamma: 2.6 },
        adjust_to_dci_white: false,
    };
    pub const DCI_P3: Self = ColourConversion {
        primaries: Primaries::DCI_P3,
        transfer: TransferFunction::Gamma { gamma: 2.6 },
        adjust_to_dci_white: false,
    };

    /// Full linear RGB → XYZ matrix including the optional white adaptation.
    pub fn matrix(&self) -> Mat3 {
        let m = self.primaries.rgb_to_xyz();
        if self.adjust_to_dci_white {
            mul(&bradford(self.primaries.white, DCI_WHITE), &m)
        } else {
            m
        }
    }
}

impl Default for ColourConversion {
    fn default() -> Self {
        Self::REC709
    }
}

/// DCDM encoding of one normalised XYZ component to a 12-bit code value.
pub fn dcdm_encode(v: f64) -> u16 {
    let l = (48.0 * v / 52.37).clamp(0.0, 1.0);
    (4095.0 * l.powf(1.0 / 2.6)).round() as u16
}

/// Converts whole frames. Build once per content (the LUT is 256 KiB) and share across threads.
pub struct XyzConverter {
    /// 16-bit encoded value → linear light.
    linearise: Vec<f32>,
    matrix: [[f32; 3]; 3],
}

impl XyzConverter {
    pub fn new(conversion: &ColourConversion) -> Self {
        let linearise = (0..=u16::MAX)
            .map(|v| conversion.transfer.to_linear(v as f64 / 65535.0) as f32)
            .collect();
        let m = conversion.matrix();
        let matrix = m.map(|row| row.map(|c| c as f32));
        XyzConverter { linearise, matrix }
    }

    pub fn convert_rgb16(&self, img: &Rgb16Image) -> Xyz12Image {
        self.convert(img, |v: u16| v)
    }

    /// Converts working-format floats (encoded 0–1), e.g. after resizing.
    pub fn convert_f32(&self, img: &RgbF32Image) -> Xyz12Image {
        self.convert(img, |v: f32| (v.clamp(0.0, 1.0) * 65535.0).round() as u16)
    }

    fn convert<T: Copy + Default + Sync>(
        &self,
        img: &Image<T>,
        to_u16: impl Fn(T) -> u16 + Sync,
    ) -> Xyz12Image {
        let (w, h) = (img.width(), img.height());
        let mut out = Xyz12Image::new(w, h);
        let stride = w as usize * 3;
        out.data_mut()
            .par_chunks_mut(stride)
            .zip(img.data().par_chunks(stride))
            .for_each(|(dst, src)| {
                for (d, s) in dst
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<3>().0)
                {
                    let rgb = [0, 1, 2].map(|i| self.linearise[to_u16(s[i]) as usize]);
                    for (out_c, row) in d.iter_mut().zip(&self.matrix) {
                        let v = row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2];
                        *out_c = dcdm_encode(v as f64);
                    }
                }
            });
        out
    }
}

/// Bradford chromatic adaptation from one white to another.
fn bradford(from: Chromaticity, to: Chromaticity) -> Mat3 {
    const B: Mat3 = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let src = mul_vec(&B, from.to_xyz());
    let dst = mul_vec(&B, to.to_xyz());
    let scale = [
        [dst[0] / src[0], 0.0, 0.0],
        [0.0, dst[1] / src[1], 0.0],
        [0.0, 0.0, dst[2] / src[2]],
    ];
    mul(&invert(&B), &mul(&scale, &B))
}

fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, c) in row.iter_mut().enumerate() {
            *c = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn mul_vec(m: &Mat3, v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn invert(m: &Mat3) -> Mat3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    let inv = [
        [e * i - f * h, c * h - b * i, b * f - c * e],
        [f * g - d * i, a * i - c * g, c * d - a * f],
        [d * h - e * g, b * g - a * h, a * e - b * d],
    ];
    inv.map(|row| row.map(|v| v / det))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reference values computed independently with numpy (see plan §4).

    #[test]
    fn rec709_matrix_matches_the_standard() {
        let m = Primaries::REC709.rgb_to_xyz();
        let expected = [
            [0.4124, 0.3576, 0.1805],
            [0.2126, 0.7152, 0.0722],
            [0.0193, 0.1192, 0.9505],
        ];
        for (row, exp) in m.iter().zip(expected) {
            for (v, e) in row.iter().zip(exp) {
                assert!((v - e).abs() < 1e-4, "{m:?}");
            }
        }
    }

    fn convert_pixel(conv: &ColourConversion, rgb: [u16; 3]) -> [u16; 3] {
        let img = Rgb16Image::from_vec(1, 1, rgb.to_vec()).unwrap();
        XyzConverter::new(conv).convert_rgb16(&img).pixel(0, 0)
    }

    #[test]
    fn dcdm_test_vectors() {
        let white = [u16::MAX; 3];
        assert_eq!(
            convert_pixel(&ColourConversion::REC709, white),
            [3883, 3960, 4092]
        );
        assert_eq!(
            convert_pixel(&ColourConversion::REC709, [u16::MAX, 0, 0]),
            [2817, 2183, 868]
        );
        assert_eq!(convert_pixel(&ColourConversion::REC709, [0; 3]), [0, 0, 0]);
        assert_eq!(
            convert_pixel(&ColourConversion::DCI_P3, white),
            [3794, 3960, 3890]
        );
        let adapted = ColourConversion {
            adjust_to_dci_white: true,
            ..ColourConversion::REC709
        };
        assert_eq!(convert_pixel(&adapted, white), [3794, 3960, 3890]);
    }

    #[test]
    fn mid_grey_through_each_curve() {
        let grey = [32768; 3]; // 0.5 encoded
        let near = |a: [u16; 3], b: [u16; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 1);
        assert!(near(
            convert_pixel(&ColourConversion::REC709, grey),
            [2312, 2357, 2436]
        ));
        assert!(near(
            convert_pixel(&ColourConversion::SRGB, grey),
            [2146, 2189, 2262]
        ));
    }

    #[test]
    fn peak_white_is_48_nits() {
        // Y' for Y = 1 must decode back to 48 cd/m².
        let y = dcdm_encode(1.0) as f64 / 4095.0;
        assert!((y.powf(2.6) * 52.37 - 48.0).abs() < 0.05);
        assert_eq!(dcdm_encode(-0.1), 0);
        assert_eq!(dcdm_encode(2.0), 4095);
    }

    #[test]
    fn f32_and_u16_paths_agree() {
        let rgb16 = Rgb16Image::from_vec(2, 1, vec![0, 1000, 65535, 40000, 20000, 5]).unwrap();
        let conv = XyzConverter::new(&ColourConversion::REC709);
        assert_eq!(
            conv.convert_rgb16(&rgb16),
            conv.convert_f32(&rgb16.to_f32())
        );
    }

    #[test]
    fn matrix_inverse_round_trips() {
        let m = Primaries::REC2020.rgb_to_xyz();
        let id = mul(&m, &invert(&m));
        for (i, row) in id.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                assert!((v - if i == j { 1.0 } else { 0.0 }).abs() < 1e-12);
            }
        }
    }
}
