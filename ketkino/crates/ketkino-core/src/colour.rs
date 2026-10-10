use serde::{Deserialize, Serialize};

/// Colour primaries (ITU-T H.273 code points).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColourPrimaries {
    Bt709,
    Bt470bg,
    Smpte170m,
    Bt2020,
    DciP3,
    DisplayP3,
    #[default]
    Unspecified,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransferFunction {
    Bt709,
    Srgb,
    Gamma22,
    Gamma28,
    Linear,
    /// SMPTE ST 2084 (HDR10, Dolby Vision base).
    Pq,
    /// ARIB STD-B67.
    Hlg,
    #[default]
    Unspecified,
}

/// Matrix coefficients for YUV ↔ RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColourMatrix {
    Identity,
    Bt709,
    Bt601,
    Bt2020Ncl,
    #[default]
    Unspecified,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColourRange {
    /// Studio swing (16–235 at 8 bit).
    Limited,
    Full,
    #[default]
    Unspecified,
}

/// SMPTE ST 2086 mastering display metadata. Chromaticities are in 0.00002 units, luminance in
/// 0.0001 cd/m², as stored in H.265 SEI and ISOBMFF `mdcv`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MasteringDisplay {
    pub primaries: [[u16; 2]; 3],
    pub white_point: [u16; 2],
    pub max_luminance: u32,
    pub min_luminance: u32,
}

/// Everything needed to interpret pixel values. Never dropped: every frame carries one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColourInfo {
    pub primaries: ColourPrimaries,
    pub transfer: TransferFunction,
    pub matrix: ColourMatrix,
    pub range: ColourRange,
    pub mastering: Option<MasteringDisplay>,
    /// MaxCLL / MaxFALL in cd/m² (`clli`).
    pub max_cll: Option<(u16, u16)>,
}

impl ColourInfo {
    /// From ITU-T H.273 code points as carried in H.264/HEVC VUI, `colr` and MKV. `full_range` is
    /// `None` when the source doesn't say.
    pub fn from_h273(primaries: u16, transfer: u16, matrix: u16, full_range: Option<bool>) -> ColourInfo {
        ColourInfo {
            primaries: match primaries {
                1 => ColourPrimaries::Bt709,
                5 => ColourPrimaries::Bt470bg,
                6 => ColourPrimaries::Smpte170m,
                9 => ColourPrimaries::Bt2020,
                11 => ColourPrimaries::DciP3,
                12 => ColourPrimaries::DisplayP3,
                _ => ColourPrimaries::Unspecified,
            },
            transfer: match transfer {
                1 | 6 | 14 | 15 => TransferFunction::Bt709,
                4 => TransferFunction::Gamma22,
                5 => TransferFunction::Gamma28,
                8 => TransferFunction::Linear,
                13 => TransferFunction::Srgb,
                16 => TransferFunction::Pq,
                18 => TransferFunction::Hlg,
                _ => TransferFunction::Unspecified,
            },
            matrix: match matrix {
                0 => ColourMatrix::Identity,
                1 => ColourMatrix::Bt709,
                5 | 6 => ColourMatrix::Bt601,
                9 => ColourMatrix::Bt2020Ncl,
                _ => ColourMatrix::Unspecified,
            },
            range: match full_range {
                Some(true) => ColourRange::Full,
                Some(false) => ColourRange::Limited,
                None => ColourRange::Unspecified,
            },
            mastering: None,
            max_cll: None,
        }
    }

    pub const BT709_LIMITED: ColourInfo = ColourInfo {
        primaries: ColourPrimaries::Bt709,
        transfer: TransferFunction::Bt709,
        matrix: ColourMatrix::Bt709,
        range: ColourRange::Limited,
        mastering: None,
        max_cll: None,
    };

    /// From a codec's VUI colour fields. Streams without a colour description report all three
    /// codes as 2 (unspecified) and `full_range` false; that means "unknown", not "limited".
    pub fn from_vui(primaries: u16, transfer: u16, matrix: u16, full_range: bool) -> ColourInfo {
        let mut c = ColourInfo::from_h273(primaries, transfer, matrix, Some(full_range));
        if (primaries, transfer, matrix) == (2, 2, 2) && !full_range {
            c.range = ColourRange::Unspecified;
        }
        c
    }

    /// ITU-T H.273 code points `(primaries, transfer, matrix)`, 2 for "unspecified".
    pub fn to_h273(&self) -> (u16, u16, u16) {
        let p = match self.primaries {
            ColourPrimaries::Bt709 => 1,
            ColourPrimaries::Bt470bg => 5,
            ColourPrimaries::Smpte170m => 6,
            ColourPrimaries::Bt2020 => 9,
            ColourPrimaries::DciP3 => 11,
            ColourPrimaries::DisplayP3 => 12,
            ColourPrimaries::Unspecified => 2,
        };
        let t = match self.transfer {
            TransferFunction::Bt709 => 1,
            TransferFunction::Gamma22 => 4,
            TransferFunction::Gamma28 => 5,
            TransferFunction::Linear => 8,
            TransferFunction::Srgb => 13,
            TransferFunction::Pq => 16,
            TransferFunction::Hlg => 18,
            TransferFunction::Unspecified => 2,
        };
        let m = match self.matrix {
            ColourMatrix::Identity => 0,
            ColourMatrix::Bt709 => 1,
            ColourMatrix::Bt601 => 6,
            ColourMatrix::Bt2020Ncl => 9,
            ColourMatrix::Unspecified => 2,
        };
        (p, t, m)
    }

    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer, TransferFunction::Pq | TransferFunction::Hlg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h273_round_trips() {
        for (p, t, m) in [(1, 1, 1), (9, 16, 9), (9, 18, 9), (6, 1, 6), (2, 2, 2)] {
            let c = ColourInfo::from_h273(p, t, m, None);
            let (p2, t2, m2) = c.to_h273();
            assert_eq!((p2, t2, m2), (p, if t == 1 && p == 6 { 1 } else { t }, m));
        }
    }
}
