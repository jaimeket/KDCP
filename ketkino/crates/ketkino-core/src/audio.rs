use crate::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SampleFormat {
    U8,
    S16,
    S24,
    S32,
    F32,
    F64,
}

impl SampleFormat {
    pub fn bytes(self) -> usize {
        match self {
            SampleFormat::U8 => 1,
            SampleFormat::S16 => 2,
            SampleFormat::S24 => 3,
            SampleFormat::S32 | SampleFormat::F32 => 4,
            SampleFormat::F64 => 8,
        }
    }
}

/// Channel order follows SMPTE/film convention where it matters (L R C LFE Ls Rs ...).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelLayout {
    Mono,
    Stereo,
    Surround51,
    Surround71,
    /// `n` channels with no known positions.
    Unspecified(u16),
}

impl ChannelLayout {
    pub fn channels(&self) -> u16 {
        match self {
            ChannelLayout::Mono => 1,
            ChannelLayout::Stereo => 2,
            ChannelLayout::Surround51 => 6,
            ChannelLayout::Surround71 => 8,
            ChannelLayout::Unspecified(n) => *n,
        }
    }

    pub fn from_count(n: u16) -> Self {
        match n {
            1 => ChannelLayout::Mono,
            2 => ChannelLayout::Stereo,
            6 => ChannelLayout::Surround51,
            8 => ChannelLayout::Surround71,
            n => ChannelLayout::Unspecified(n),
        }
    }
}

/// Interleaved audio.
#[derive(Clone, Debug)]
pub struct AudioFrame {
    pub format: SampleFormat,
    pub layout: ChannelLayout,
    pub sample_rate: u32,
    /// Samples per channel.
    pub samples: usize,
    pub pts: Option<Timestamp>,
    pub data: Vec<u8>,
}

impl AudioFrame {
    pub fn silence(format: SampleFormat, layout: ChannelLayout, sample_rate: u32, samples: usize) -> Self {
        let n = samples * layout.channels() as usize * format.bytes();
        let fill = if format == SampleFormat::U8 { 0x80 } else { 0 };
        AudioFrame { format, layout, sample_rate, samples, pts: None, data: vec![fill; n] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_size() {
        let f = AudioFrame::silence(SampleFormat::S24, ChannelLayout::Surround51, 48000, 1024);
        assert_eq!(f.data.len(), 1024 * 6 * 3);
        assert_eq!(ChannelLayout::from_count(8), ChannelLayout::Surround71);
    }
}
