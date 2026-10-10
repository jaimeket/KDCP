use serde::{Deserialize, Serialize};

/// Which codec a stream uses. Names match ffprobe's `codec_name`, so probe output can be compared
/// field by field.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CodecId {
    H264,
    Hevc,
    Av1,
    Vp8,
    Vp9,
    ProRes,
    Dnxhd,
    Mpeg1Video,
    Mpeg2Video,
    Mjpeg,
    Png,
    Tiff,
    Dpx,
    Apv,
    Aac,
    Mp2,
    Mp3,
    Ac3,
    Eac3,
    Opus,
    Vorbis,
    Flac,
    Alac,
    Pcm {
        bits: u8,
        float: bool,
        big_endian: bool,
        signed: bool,
    },
    /// A QuickTime/MXF timecode track.
    Timecode,
    Unknown(String),
}

impl CodecId {
    pub fn name(&self) -> String {
        let s = match self {
            CodecId::H264 => "h264",
            CodecId::Hevc => "hevc",
            CodecId::Av1 => "av1",
            CodecId::Vp8 => "vp8",
            CodecId::Vp9 => "vp9",
            CodecId::ProRes => "prores",
            CodecId::Dnxhd => "dnxhd",
            CodecId::Mpeg1Video => "mpeg1video",
            CodecId::Mpeg2Video => "mpeg2video",
            CodecId::Mjpeg => "mjpeg",
            CodecId::Png => "png",
            CodecId::Tiff => "tiff",
            CodecId::Dpx => "dpx",
            CodecId::Apv => "apv",
            CodecId::Aac => "aac",
            CodecId::Mp2 => "mp2",
            CodecId::Mp3 => "mp3",
            CodecId::Ac3 => "ac3",
            CodecId::Eac3 => "eac3",
            CodecId::Opus => "opus",
            CodecId::Vorbis => "vorbis",
            CodecId::Flac => "flac",
            CodecId::Alac => "alac",
            CodecId::Timecode => "timecode",
            CodecId::Unknown(s) => return s.clone(),
            CodecId::Pcm { bits, float, big_endian, signed } => {
                let kind = if *float {
                    'f'
                } else if *signed || *bits > 8 {
                    's'
                } else {
                    'u'
                };
                let end = if *bits <= 8 {
                    ""
                } else if *big_endian {
                    "be"
                } else {
                    "le"
                };
                return format!("pcm_{kind}{bits}{end}");
            }
        };
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_names_match_ffprobe() {
        let p = |bits, float, big_endian, signed| CodecId::Pcm { bits, float, big_endian, signed }.name();
        assert_eq!(p(24, false, false, true), "pcm_s24le");
        assert_eq!(p(16, false, true, true), "pcm_s16be");
        assert_eq!(p(32, true, false, true), "pcm_f32le");
        assert_eq!(p(8, false, false, false), "pcm_u8");
    }
}
