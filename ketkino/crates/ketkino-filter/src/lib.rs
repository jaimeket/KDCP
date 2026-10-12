//! Filters: the libavfilter of Ketkino.
//!
//! Video filters work on CPU frames ([`VideoFilter`]); audio filters on interleaved `f32` frames
//! ([`AudioFilter`]). Each filter takes one frame and returns the frames that are ready, so
//! filters that need neighbours (deinterlacing) or change the rate (frame-rate conversion) fit the
//! same shape. Call `flush` at the end of the stream.

mod audio;
mod deint;
mod font;
mod fps;
mod geometry;
mod loudness;
mod overlay;
mod tonemap;

pub use audio::{Gain, Remix, Resample};
pub use deint::{DeintMode, Deinterlace};
pub use fps::FrameRate;
pub use geometry::{Crop, Fit, FitMode, Pad, Placement, Scale, to_planar};
pub use loudness::{LoudnessMeter, LoudnessReport};
pub use overlay::{Burnin, BurninPosition};
pub use tonemap::{ToneCurve, Tonemap};

use ketkino_core::{AudioFrame, ColourInfo, Result, VideoFrame};

pub trait VideoFilter: Send {
    fn name(&self) -> &'static str;
    /// Feeds one frame; returns the frames that are ready (none, one, or several).
    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>>;
    /// The stream ended: returns what the filter was holding back.
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        Ok(Vec::new())
    }
    /// The colour tags of the frames this filter produces, given what comes in.
    fn output_colour(&self, input: ColourInfo) -> ColourInfo {
        input
    }
    /// The size of the frames this filter produces, given what comes in.
    fn output_size(&self, input: (u32, u32)) -> (u32, u32) {
        input
    }
    /// The sample aspect ratio of the frames this filter produces, given what comes in.
    fn output_sar(&self, input: ketkino_core::Rational) -> ketkino_core::Rational {
        input
    }
}

pub trait AudioFilter: Send {
    fn name(&self) -> &'static str;
    fn process(&mut self, frame: AudioFrame) -> Result<Vec<AudioFrame>>;
    fn flush(&mut self) -> Result<Vec<AudioFrame>> {
        Ok(Vec::new())
    }
}

/// Runs `frame` through `filters` in order; frames a filter produces go on to the next one.
pub fn run_video(filters: &mut [Box<dyn VideoFilter>], frame: VideoFrame) -> Result<Vec<VideoFrame>> {
    let mut frames = vec![frame];
    for f in filters.iter_mut() {
        let mut next = Vec::new();
        for fr in frames {
            next.extend(f.process(fr)?);
        }
        frames = next;
    }
    Ok(frames)
}

/// Flushes `filters` in order, running what each one releases through the ones after it.
pub fn flush_video(filters: &mut [Box<dyn VideoFilter>]) -> Result<Vec<VideoFrame>> {
    let mut out = Vec::new();
    for i in 0..filters.len() {
        let held = filters[i].flush()?;
        for fr in held {
            out.extend(run_video(&mut filters[i + 1..], fr)?);
        }
    }
    Ok(out)
}

pub fn run_audio(filters: &mut [Box<dyn AudioFilter>], frame: AudioFrame) -> Result<Vec<AudioFrame>> {
    let mut frames = vec![frame];
    for f in filters.iter_mut() {
        let mut next = Vec::new();
        for fr in frames {
            next.extend(f.process(fr)?);
        }
        frames = next;
    }
    Ok(frames)
}

pub fn flush_audio(filters: &mut [Box<dyn AudioFilter>]) -> Result<Vec<AudioFrame>> {
    let mut out = Vec::new();
    for i in 0..filters.len() {
        let held = filters[i].flush()?;
        for fr in held {
            out.extend(run_audio(&mut filters[i + 1..], fr)?);
        }
    }
    Ok(out)
}
