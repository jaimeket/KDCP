//! What a stream's parameter sets say, for containers that don't say it themselves (an MP4
//! without a `colr` box still has the colour description in the SPS's VUI).

use filmcraft_isobmff as iso;
use ketkino_core::{CodecId, ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, TransferFunction};

/// Fills the fields of `into` the container left unspecified from `from`.
pub(crate) fn merge_colour(into: &mut ColourInfo, from: &ColourInfo) {
    if into.primaries == ColourPrimaries::Unspecified {
        into.primaries = from.primaries;
    }
    if into.transfer == TransferFunction::Unspecified {
        into.transfer = from.transfer;
    }
    if into.matrix == ColourMatrix::Unspecified {
        into.matrix = from.matrix;
    }
    if into.range == ColourRange::Unspecified {
        into.range = from.range;
    }
}

/// The colour description in the first SPS of an `avcC` / `hvcC` record, if it has one.
pub(crate) fn sps_colour(codec: &CodecId, extradata: &[u8]) -> Option<ColourInfo> {
    match codec {
        CodecId::H264 => {
            let c = iso::AvcConfig::parse(extradata).ok()?;
            let nal = c.sps.first()?;
            let sps = filmcraft_h264::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(nal.get(1..)?)).ok()?;
            let v = sps.vui?;
            Some(ColourInfo::from_vui(v.colour_primaries as u16, v.transfer_characteristics as u16, v.matrix_coefficients as u16, v.full_range))
        }
        CodecId::Hevc => {
            let c = iso::HevcConfig::parse(extradata).ok()?;
            let nal = *c.sps().first()?;
            let sps = filmcraft_hevc::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(nal.get(2..)?)).ok()?;
            let v = sps.vui?;
            Some(ColourInfo::from_vui(v.colour_primaries as u16, v.transfer_characteristics as u16, v.matrix_coefficients as u16, v.full_range))
        }
        _ => None,
    }
}
