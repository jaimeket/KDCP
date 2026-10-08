//! Scalar quantisation for the irreversible 9/7 path: step sizes, QCD encoding, and the
//! subband synthesis norms used for both step sizes and rate-distortion weights.

use super::layout::Orient;

/// L2 norms of the 9/7 synthesis basis functions per decomposition level and orientation
/// (LL, HL, LH, HH). These are properties of the standard 9/7 filter bank; the same values
/// appear in every JPEG2000 implementation, so our QCD matches OpenJPEG's byte for byte.
const NORMS: [[f64; 10]; 4] = [
    [
        1.000, 1.965, 4.177, 8.403, 16.90, 33.84, 67.69, 135.3, 270.6, 540.9,
    ],
    [
        2.022, 3.989, 8.355, 17.04, 34.27, 68.63, 137.3, 274.6, 549.0, 549.0,
    ],
    [
        2.022, 3.989, 8.355, 17.04, 34.27, 68.63, 137.3, 274.6, 549.0, 549.0,
    ],
    [
        2.080, 3.865, 8.307, 17.18, 34.71, 69.59, 139.3, 278.6, 557.2, 557.2,
    ],
];

/// Synthesis norm of a band at decomposition `level` (1 = finest; LL uses the coarsest level).
pub fn band_norm(level: u32, orient: Orient) -> f64 {
    // The table is indexed by "levels below the band": LL of NL levels → index NL;
    // detail bands at level n → index n - 1.
    let idx = match orient {
        Orient::Ll => level as usize,
        _ => level as usize - 1,
    };
    NORMS[orient.index()][idx.min(9)]
}

/// Synthesis norms of the irreversible component transform (Y, Cb, Cr).
pub const ICT_NORMS: [f64; 3] = [1.732, 1.805, 1.573];

/// A quantisation step as QCD writes it: 5-bit exponent ε and 11-bit mantissa μ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub expn: u32,
    pub mant: u32,
}

impl Step {
    /// The step for a band, as OpenJPEG computes it (`1 / norm`, encoded with 13 fractional
    /// bits). `precision` is the component bit depth (12 for DCI).
    pub fn for_band(level: u32, orient: Orient, precision: u32) -> Step {
        let fixed = (8192.0 / band_norm(level, orient)).floor() as i32;
        let log2 = 31 - fixed.leading_zeros() as i32;
        let p = log2 - 13;
        let n = 11 - log2;
        let mant = (if n < 0 { fixed >> -n } else { fixed << n }) as u32 & 0x7ff;
        Step {
            expn: (precision as i32 - p) as u32,
            mant,
        }
    }

    /// The 16-bit QCD/QCC value.
    pub fn qcd_value(self) -> u16 {
        ((self.expn << 11) | self.mant) as u16
    }

    /// The actual step size Δ_b = 2^(R_b − ε_b) (1 + μ/2^11), with R_b = precision (gain 0).
    pub fn delta(self, precision: u32) -> f64 {
        2f64.powi(precision as i32 - self.expn as i32) * (1.0 + self.mant as f64 / 2048.0)
    }

    /// Maximum number of magnitude bit-planes for this band: M_b = G + ε_b − 1.
    pub fn max_bitplanes(self, guard_bits: u32) -> u32 {
        guard_bits + self.expn - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// QCD bytes from an OpenJPEG cinema-2K codestream (12-bit, 5 levels):
    /// `22 9720 96f0 96f0 96c0 8f00 8f00 8ee0 8750 8750 8768 7005 7005 7047 77d3 77d3 7762`.
    #[test]
    fn steps_match_openjpeg_qcd() {
        let expected = [
            0x9720u16, 0x96f0, 0x96f0, 0x96c0, 0x8f00, 0x8f00, 0x8ee0, 0x8750, 0x8750, 0x8768,
            0x7005, 0x7005, 0x7047, 0x77d3, 0x77d3, 0x7762,
        ];
        let mut got = vec![Step::for_band(5, Orient::Ll, 12).qcd_value()];
        for level in (1..=5).rev() {
            for o in [Orient::Hl, Orient::Lh, Orient::Hh] {
                got.push(Step::for_band(level, o, 12).qcd_value());
            }
        }
        assert_eq!(got, expected);
    }
}
