use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as _};

use crate::{Error, Result};

/// Streaming sample-rate converter (synchronous FFT resampler, high quality).
///
/// Push interleaved samples of any length; get back everything that is ready. Call
/// [`flush`](Self::flush) at the end to drain. The resampler's startup delay is trimmed, so the
/// output lines up sample-for-sample with the input timeline and has exactly
/// `ceil(input_frames × out_rate / in_rate)` frames in total.
///
/// Speed changes (e.g. 25 fps content in a 24 fps DCP) are expressed by passing an adjusted
/// `in_rate`: 48 kHz audio slowed by 24/25 is resampled from 46 080 Hz to 48 000 Hz.
pub struct Resampler {
    inner: Option<Fft<f32>>,
    channels: usize,
    in_rate: u64,
    out_rate: u64,
    pending: Vec<f32>,
    out_buf: Vec<f32>,
    delay_left: usize,
    frames_in: u64,
    frames_out: u64,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> Result<Self> {
        let inner = if in_rate == out_rate {
            None
        } else {
            let fft = Fft::<f32>::new(
                in_rate as usize,
                out_rate as usize,
                1024,
                channels,
                FixedSync::Input,
            )
            .map_err(|e| Error::Resample(e.to_string()))?;
            Some(fft)
        };
        let delay_left = inner.as_ref().map_or(0, |r| r.output_delay());
        let out_len = inner
            .as_ref()
            .map_or(0, |r| r.output_frames_max() * channels);
        Ok(Resampler {
            inner,
            channels,
            in_rate: in_rate as u64,
            out_rate: out_rate as u64,
            pending: Vec::new(),
            out_buf: vec![0.0; out_len],
            delay_left,
            frames_in: 0,
            frames_out: 0,
        })
    }

    pub fn push(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        if !samples.len().is_multiple_of(self.channels) {
            return Err(Error::Misaligned {
                len: samples.len(),
                channels: self.channels,
            });
        }
        self.frames_in += (samples.len() / self.channels) as u64;
        if self.inner.is_none() {
            self.frames_out = self.frames_in;
            return Ok(samples.to_vec());
        }
        self.pending.extend_from_slice(samples);
        self.drain_ready(false)
    }

    /// Feeds silence through the filter and returns the remaining output.
    pub fn flush(&mut self) -> Result<Vec<f32>> {
        if self.inner.is_none() {
            return Ok(Vec::new());
        }
        let target = self.target_frames();
        let mut out = self.drain_ready(true)?;
        out.truncate(((target - self.frames_out.min(target)) as usize) * self.channels);
        self.frames_out += (out.len() / self.channels) as u64;
        Ok(out)
    }

    /// Total output frames for the input so far: `ceil(in × out_rate / in_rate)`, computed
    /// in integers because the float ratio overshoots (44 100 × 48000/44100 = 48 000.0000001).
    fn target_frames(&self) -> u64 {
        (self.frames_in * self.out_rate).div_ceil(self.in_rate)
    }

    fn drain_ready(&mut self, flushing: bool) -> Result<Vec<f32>> {
        let ch = self.channels;
        let target = self.target_frames();
        let resampler = self.inner.as_mut().expect("checked by callers");
        let mut out = Vec::new();
        loop {
            let need = resampler.input_frames_next();
            let have = self.pending.len() / ch;
            let produced_enough = self.frames_out + (out.len() / ch) as u64 >= target;
            if have < need && !(flushing && !produced_enough) {
                break;
            }
            let partial = (have < need).then_some(have);
            if have < need {
                self.pending.resize(need * ch, 0.0);
            }
            let input = InterleavedSlice::new(&self.pending[..need * ch], ch, need)
                .map_err(|e| Error::Resample(e.to_string()))?;
            let out_frames = self.out_buf.len() / ch;
            let mut output = InterleavedSlice::new_mut(&mut self.out_buf, ch, out_frames)
                .map_err(|e| Error::Resample(e.to_string()))?;
            let indexing = Indexing {
                input_offset: 0,
                output_offset: 0,
                partial_len: partial,
                active_channels_mask: None,
            };
            let (used, written) = resampler
                .process_into_buffer(&input, &mut output, Some(&indexing))
                .map_err(|e| Error::Resample(e.to_string()))?;
            self.pending
                .drain(..(partial.unwrap_or(used)).min(self.pending.len() / ch) * ch);
            if partial.is_some() {
                self.pending.clear();
            }
            let skip = self.delay_left.min(written);
            self.delay_left -= skip;
            out.extend_from_slice(&self.out_buf[skip * ch..written * ch]);
        }
        if !flushing {
            self.frames_out += (out.len() / ch) as u64;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, freq: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin() * 0.5)
            .collect()
    }

    fn run(r: &mut Resampler, input: &[f32], chunk: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for c in input.chunks(chunk) {
            out.extend(r.push(c).unwrap());
        }
        out.extend(r.flush().unwrap());
        out
    }

    #[test]
    fn same_rate_is_passthrough() {
        let mut r = Resampler::new(48_000, 48_000, 2).unwrap();
        assert_eq!(
            run(&mut r, &[0.1, 0.2, 0.3, 0.4], 2),
            vec![0.1, 0.2, 0.3, 0.4]
        );
    }

    #[test]
    fn length_is_exact_for_odd_chunking() {
        let input = sine(44_100, 440.0, 44_100);
        let mut r = Resampler::new(44_100, 48_000, 1).unwrap();
        let out = run(&mut r, &input, 777);
        assert_eq!(out.len(), 48_000);
    }

    #[test]
    fn preserves_a_sine_and_its_phase() {
        let input = sine(44_100, 1000.0, 44_100);
        let mut r = Resampler::new(44_100, 48_000, 1).unwrap();
        let out = run(&mut r, &input, 4096);
        let expected = sine(48_000, 1000.0, 48_000);
        // Ignore the filter's edge effects at the very start and end.
        let max_err = out[2000..46_000]
            .iter()
            .zip(&expected[2000..46_000])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_err < 1e-3, "max error {max_err}");
    }

    #[test]
    fn speed_change_25_to_24() {
        // 1 s of 48 kHz audio at 25 fps becomes 25/24 s in a 24 fps DCP.
        let input = vec![0.0f32; 48_000 * 2];
        let mut r = Resampler::new(46_080, 48_000, 2).unwrap();
        assert_eq!(run(&mut r, &input, 5000).len(), 50_000 * 2);
    }
}
