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

impl AudioFrame {
    /// Interleaves planar `f32` channels (already in Ketkino's channel order) into a frame.
    pub fn from_planar_f32(planes: &[Vec<f32>], sample_rate: u32, pts: Option<Timestamp>) -> AudioFrame {
        let samples = planes.first().map_or(0, Vec::len);
        let mut data = Vec::with_capacity(samples * planes.len() * 4);
        for i in 0..samples {
            for p in planes {
                data.extend_from_slice(&p[i].to_le_bytes());
            }
        }
        AudioFrame { format: SampleFormat::F32, layout: ChannelLayout::from_count(planes.len() as u16), sample_rate, samples, pts, data }
    }

    /// Drops the part of the frame that lies before time zero (encoder delay that a container's
    /// edit list tells the player to skip). Returns false if the whole frame was before zero.
    pub fn trim_before_zero(&mut self) -> bool {
        let Some(pts) = self.pts else { return true };
        if pts.value >= 0 {
            return true;
        }
        let skip = (-pts.seconds() * self.sample_rate as f64).round() as usize;
        // A time base coarser than a sample (Matroska's milliseconds) blurs where the frame
        // ends, so a frame that ends within one tick of zero is dropped whole.
        let tick = (pts.time_base.as_f64() * self.sample_rate as f64).ceil() as usize;
        if skip + tick >= self.samples {
            return false;
        }
        let frame_bytes = self.format.bytes() * self.layout.channels() as usize;
        self.data.drain(..skip * frame_bytes);
        self.samples -= skip;
        self.pts = Some(Timestamp::new(0, pts.time_base));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rational;

    #[test]
    fn trims_leading_delay() {
        let tb = Rational::new(1, 48000);
        let mut f = AudioFrame::silence(SampleFormat::S16, ChannelLayout::Stereo, 48000, 1024);
        f.pts = Some(Timestamp::new(-1000, tb));
        assert!(f.trim_before_zero());
        assert_eq!((f.samples, f.data.len(), f.pts.unwrap().value), (24, 24 * 4, 0));
        let mut g = AudioFrame::silence(SampleFormat::S16, ChannelLayout::Stereo, 48000, 100);
        g.pts = Some(Timestamp::new(-1000, tb));
        assert!(!g.trim_before_zero());
        // 1024 samples at -21 ms on a 1 ms clock: really -21.33 ms, so the frame is all delay.
        let mut h = AudioFrame::silence(SampleFormat::S16, ChannelLayout::Stereo, 48000, 1024);
        h.pts = Some(Timestamp::new(-21, Rational::new(1, 1000)));
        assert!(!h.trim_before_zero());
    }

    #[test]
    fn silence_size() {
        let f = AudioFrame::silence(SampleFormat::S24, ChannelLayout::Surround51, 48000, 1024);
        assert_eq!(f.data.len(), 1024 * 6 * 3);
        assert_eq!(ChannelLayout::from_count(8), ChannelLayout::Surround71);
    }
}
