//! Audio filters on interleaved `f32` frames: resample, remix, gain.

use crate::AudioFilter;
use ketkino_core::{AudioFrame, ChannelLayout, Error, Rational, Result, SampleFormat, Timestamp};
use std::f64::consts::PI;

fn need_f32(f: &AudioFrame) -> Result<()> {
    if f.format == SampleFormat::F32 { Ok(()) } else { Err(Error::invalid("audio filters take f32 samples")) }
}

fn samples(f: &AudioFrame) -> impl Iterator<Item = f32> + '_ {
    f.data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn frame_of(data: &[f32], layout: ChannelLayout, rate: u32, pts: Option<Timestamp>) -> AudioFrame {
    let ch = layout.channels() as usize;
    let mut bytes = Vec::with_capacity(data.len() * 4);
    for s in data {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    AudioFrame { format: SampleFormat::F32, layout, sample_rate: rate, samples: data.len() / ch.max(1), pts, data: bytes }
}

// ------------------------------------------------------------------ gain

/// Multiplies every sample by a constant (and optionally limits at full scale).
pub struct Gain {
    pub linear: f32,
    pub clip: bool,
}

impl Gain {
    pub fn db(db: f32) -> Self {
        Gain { linear: 10f32.powf(db / 20.0), clip: true }
    }
}

impl AudioFilter for Gain {
    fn name(&self) -> &'static str {
        "gain"
    }

    fn process(&mut self, mut f: AudioFrame) -> Result<Vec<AudioFrame>> {
        need_f32(&f)?;
        for b in f.data.as_chunks_mut::<4>().0 {
            let mut v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]) * self.linear;
            if self.clip {
                v = v.clamp(-1.0, 1.0);
            }
            b.copy_from_slice(&v.to_le_bytes());
        }
        Ok(vec![f])
    }
}

// ------------------------------------------------------------------ remix

/// Changes the channel layout with the usual downmix and upmix rules (ITU-R BS.775 coefficients
/// for surround to stereo; the LFE channel is dropped when downmixing).
pub struct Remix {
    out: ChannelLayout,
    normalize: bool,
    matrices: Option<(u16, Vec<Vec<f32>>)>,
}

impl Remix {
    pub fn new(out: ChannelLayout) -> Self {
        Remix { out, normalize: true, matrices: None }
    }

    /// Keeps the BS.775 coefficients as they are instead of scaling each output so it cannot
    /// clip when every input is at full scale.
    pub fn without_normalising(mut self) -> Self {
        self.normalize = false;
        self
    }

    /// Output channel `o` as a mix of the input channels, for layouts of `i` and `o` channels.
    pub fn matrix(i: u16, o: u16, normalize: bool) -> Vec<Vec<f32>> {
        const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let ident = |n: usize, m: usize| -> Vec<Vec<f32>> { (0..m).map(|r| (0..n).map(|c| if r == c { 1.0 } else { 0.0 }).collect()).collect() };
        // Down to stereo.
        let stereo_from = |n: u16| -> Vec<Vec<f32>> {
            let n = n as usize;
            let mut l = vec![0.0; n];
            let mut r = vec![0.0; n];
            l[0] = 1.0;
            r[1] = 1.0;
            if n >= 6 {
                l[2] = H;
                r[2] = H;
                l[4] = H;
                r[5] = H;
            }
            if n >= 8 {
                l[6] = H;
                r[7] = H;
            }
            let mut m = vec![l, r];
            if normalize {
                for row in &mut m {
                    let sum: f32 = row.iter().sum();
                    row.iter_mut().for_each(|v| *v /= sum);
                }
            }
            m
        };
        let compose = |a: &Vec<Vec<f32>>, b: &Vec<Vec<f32>>| -> Vec<Vec<f32>> {
            // `a` then `b`: rows of b over rows of a.
            b.iter().map(|brow| (0..a[0].len()).map(|c| brow.iter().zip(a).map(|(w, arow)| w * arow[c]).sum()).collect()).collect()
        };
        match (i, o) {
            (i, o) if i == o => ident(i as usize, o as usize),
            (1, 2) => vec![vec![1.0], vec![1.0]],
            (1, n) if n >= 6 => {
                let mut m = vec![vec![0.0]; n as usize];
                m[2] = vec![1.0];
                m
            }
            (2, n) if n >= 6 => {
                let mut m = vec![vec![0.0, 0.0]; n as usize];
                m[0] = vec![1.0, 0.0];
                m[1] = vec![0.0, 1.0];
                m
            }
            (6, 8) => {
                let mut m = ident(6, 8);
                m[6] = vec![0.0; 6];
                m[7] = vec![0.0; 6];
                m
            }
            (8, 6) => {
                let mut m = ident(8, 6);
                m[4][6] = 1.0;
                m[5][7] = 1.0;
                if normalize {
                    for (r, row) in m.iter_mut().enumerate() {
                        if r == 4 || r == 5 {
                            row.iter_mut().for_each(|v| *v *= 0.5);
                        }
                    }
                }
                m
            }
            (n, 2) if n >= 6 => stereo_from(n),
            (n, 1) if n >= 6 => compose(&stereo_from(n), &vec![vec![0.5, 0.5]]),
            (2, 1) => vec![vec![0.5, 0.5]],
            // Positions unknown: keep what lines up, silence for the rest.
            (i, o) => (0..o as usize).map(|r| (0..i as usize).map(|c| if r == c { 1.0 } else { 0.0 }).collect()).collect(),
        }
    }
}

impl AudioFilter for Remix {
    fn name(&self) -> &'static str {
        "remix"
    }

    fn process(&mut self, f: AudioFrame) -> Result<Vec<AudioFrame>> {
        need_f32(&f)?;
        let (i, o) = (f.layout.channels(), self.out.channels());
        if i == o {
            return Ok(vec![f]);
        }
        if self.matrices.as_ref().is_none_or(|(n, _)| *n != i) {
            self.matrices = Some((i, Remix::matrix(i, o, self.normalize)));
        }
        let m = &self.matrices.as_ref().map(|(_, m)| m).ok_or_else(|| Error::invalid("no remix matrix"))?;
        let inp: Vec<f32> = samples(&f).collect();
        let mut out = Vec::with_capacity(f.samples * o as usize);
        for frame in inp.chunks_exact(i as usize) {
            for row in m.iter() {
                out.push(row.iter().zip(frame).map(|(w, s)| w * s).sum());
            }
        }
        Ok(vec![frame_of(&out, self.out.clone(), f.sample_rate, f.pts)])
    }
}

// ------------------------------------------------------------------ resample

/// Windowed-sinc sample rate conversion, streaming. Quality is set by `zeros` (the number of
/// sinc zero crossings each side; 16 gives better than 100 dB of alias rejection with a
/// Blackman-Harris window).
pub struct Resample {
    in_rate: u32,
    out_rate: u32,
    zeros: usize,
    channels: usize,
    layout: Option<ChannelLayout>,
    /// `phases` rows of `2 * zeros` taps.
    table: Vec<f32>,
    phases: u64,
    /// Interleaved input not yet consumed, starting at input sample `base`.
    buf: Vec<f32>,
    base: i64,
    /// Input samples received.
    total_in: i64,
    /// Output samples produced.
    produced: i64,
    start_secs: Option<f64>,
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

impl Resample {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self::with_quality(in_rate, out_rate, 16)
    }

    pub fn with_quality(in_rate: u32, out_rate: u32, zeros: usize) -> Self {
        let g = gcd(in_rate as u64, out_rate as u64).max(1);
        let exact = (out_rate as u64) / g;
        let phases = exact.min(8192);
        let width = 2 * zeros;
        let fc = (out_rate as f64 / in_rate as f64).min(1.0) * 0.96;
        let mut table = vec![0f32; phases as usize * width];
        for p in 0..phases as usize {
            let frac = p as f64 / phases as f64;
            let row = &mut table[p * width..(p + 1) * width];
            let mut sum = 0.0;
            for (k, t) in row.iter_mut().enumerate() {
                // Tap k reads input sample idx - zeros + 1 + k.
                let d = (k as f64 - (zeros as f64 - 1.0)) - frac;
                let x = PI * d * fc;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { x.sin() / x };
                let u = (d / zeros as f64).clamp(-1.0, 1.0);
                // 4-term Blackman-Harris over -1..1.
                let w = {
                    let a = PI * (u + 1.0);
                    0.35875 - 0.48829 * a.cos() + 0.14128 * (2.0 * a).cos() - 0.01168 * (3.0 * a).cos()
                };
                let v = sinc * w * fc;
                *t = v as f32;
                sum += v;
            }
            row.iter_mut().for_each(|t| *t = (*t as f64 / sum) as f32);
        }
        Resample { in_rate, out_rate, zeros, channels: 0, layout: None, table, phases, buf: Vec::new(), base: 0, total_in: 0, produced: 0, start_secs: None }
    }

    fn start(&mut self, f: &AudioFrame) {
        self.channels = f.layout.channels() as usize;
        self.layout = Some(f.layout.clone());
        self.start_secs = Some(f.pts.map_or(0.0, |p| p.seconds()));
        // Silence before the start, so the first outputs have their whole kernel.
        self.buf = vec![0.0; (self.zeros - 1) * self.channels];
        self.base = -(self.zeros as i64 - 1);
    }

    /// Produces every output sample whose kernel lies inside the input received so far (or, at
    /// the end, every one that starts inside the input).
    fn drain(&mut self, finish: bool) -> Option<AudioFrame> {
        let ch = self.channels;
        let width = 2 * self.zeros;
        let mut out: Vec<f32> = Vec::new();
        let first_out = self.produced;
        loop {
            let n = self.produced as u128 * self.in_rate as u128;
            let idx = (n / self.out_rate as u128) as i64;
            let rem = (n % self.out_rate as u128) as f64 / self.out_rate as f64;
            if finish && idx >= self.total_in {
                break;
            }
            // Last input sample the kernel reads.
            if !finish && idx + self.zeros as i64 > self.total_in - 1 {
                break;
            }
            let phase = ((rem * self.phases as f64).round() as u64).min(self.phases - 1) as usize;
            let taps = &self.table[phase * width..(phase + 1) * width];
            let first = idx - (self.zeros as i64 - 1) - self.base;
            for c in 0..ch {
                let mut acc = 0f32;
                for (k, t) in taps.iter().enumerate() {
                    let i = first + k as i64;
                    // Past the end (flush): silence.
                    if i >= 0 && ((i as usize) * ch + c) < self.buf.len() {
                        acc += t * self.buf[i as usize * ch + c];
                    }
                }
                out.push(acc);
            }
            self.produced += 1;
        }
        // Drop input no later output needs.
        let n = self.produced as u128 * self.in_rate as u128;
        let keep_from = (n / self.out_rate as u128) as i64 - (self.zeros as i64 - 1);
        let drop = (keep_from - self.base).max(0) as usize;
        let drop = drop.min(self.buf.len() / ch.max(1));
        self.buf.drain(..drop * ch);
        self.base += drop as i64;
        if out.is_empty() {
            return None;
        }
        let tb = Rational::new(1, self.out_rate as i64);
        let t0 = (self.start_secs.unwrap_or(0.0) * self.out_rate as f64).round() as i64;
        let layout = self.layout.clone().unwrap_or(ChannelLayout::Stereo);
        Some(frame_of(&out, layout, self.out_rate, Some(Timestamp::new(t0 + first_out, tb))))
    }
}

impl AudioFilter for Resample {
    fn name(&self) -> &'static str {
        "resample"
    }

    fn process(&mut self, f: AudioFrame) -> Result<Vec<AudioFrame>> {
        need_f32(&f)?;
        if f.sample_rate != self.in_rate {
            return Err(Error::invalid(format!("resampler set up for {} Hz, got {} Hz", self.in_rate, f.sample_rate)));
        }
        if self.in_rate == self.out_rate {
            return Ok(vec![f]);
        }
        if self.layout.is_none() {
            self.start(&f);
        }
        if f.layout.channels() as usize != self.channels {
            return Err(Error::invalid("the channel count changed in the middle of the stream"));
        }
        self.buf.extend(samples(&f));
        self.total_in += f.samples as i64;
        Ok(self.drain(false).into_iter().collect())
    }

    fn flush(&mut self) -> Result<Vec<AudioFrame>> {
        if self.layout.is_none() || self.in_rate == self.out_rate {
            return Ok(Vec::new());
        }
        Ok(self.drain(true).into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, n: usize, start: usize, ch: usize) -> AudioFrame {
        let mut v = Vec::with_capacity(n * ch);
        for i in start..start + n {
            let s = (2.0 * PI * hz * i as f64 / rate as f64).sin() as f32 * 0.5;
            for _ in 0..ch {
                v.push(s);
            }
        }
        let mut f = frame_of(&v, ChannelLayout::from_count(ch as u16), rate, None);
        f.pts = Some(Timestamp::new(start as i64, Rational::new(1, rate as i64)));
        f
    }

    fn all(f: &mut dyn AudioFilter, frames: Vec<AudioFrame>) -> Vec<f32> {
        let mut out = Vec::new();
        for fr in frames {
            for o in f.process(fr).unwrap() {
                out.extend(samples(&o));
            }
        }
        for o in f.flush().unwrap() {
            out.extend(samples(&o));
        }
        out
    }

    #[test]
    fn resampling_keeps_the_tone_and_the_length() {
        let n = 48000;
        let frames: Vec<AudioFrame> = (0..n / 1000).map(|i| tone(48000, 1000.0, 1000, i * 1000, 1)).collect();
        let mut r = Resample::new(48000, 44100);
        let out = all(&mut r, frames);
        assert!((out.len() as i64 - 44100).abs() <= 1, "{}", out.len());
        // Compare against the ideal tone away from the edges.
        let worst = (2000..out.len() - 2000).map(|i| (out[i] - (2.0 * PI * 1000.0 * i as f64 / 44100.0).sin() as f32 * 0.5).abs()).fold(0f32, f32::max);
        assert!(worst < 2e-3, "worst error {worst}");
    }

    #[test]
    fn upsampling_44k_to_48k() {
        let frames: Vec<AudioFrame> = (0..44).map(|i| tone(44100, 5000.0, 1000, i * 1000, 2)).collect();
        let mut r = Resample::new(44100, 48000);
        let out = all(&mut r, frames);
        let n = out.len() / 2;
        assert!((n as i64 - 44000 * 48000 / 44100).abs() <= 2, "{n}");
        let worst = (3000..n - 3000).map(|i| (out[i * 2] - (2.0 * PI * 5000.0 * i as f64 / 48000.0).sin() as f32 * 0.5).abs()).fold(0f32, f32::max);
        assert!(worst < 2e-3, "{worst}");
    }

    #[test]
    fn frequencies_above_the_new_nyquist_are_rejected() {
        let frames: Vec<AudioFrame> = (0..48).map(|i| tone(48000, 20000.0, 1000, i * 1000, 1)).collect();
        let mut r = Resample::new(48000, 32000);
        let out = all(&mut r, frames);
        let peak = out[2000..out.len() - 2000].iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(peak < 0.01, "{peak}");
    }

    #[test]
    fn output_times_follow_the_input() {
        let mut f = tone(48000, 440.0, 4800, 0, 1);
        f.pts = Some(Timestamp::new(96000, Rational::new(1, 48000)));
        let mut r = Resample::new(48000, 24000);
        let first = r.process(f).unwrap();
        let t = first[0].pts.unwrap();
        assert_eq!(t.time_base, Rational::new(1, 24000));
        assert_eq!(t.value, 48000);
    }

    #[test]
    fn remix_5_1_to_stereo_does_not_clip() {
        let v: Vec<f32> = vec![1.0; 6 * 4];
        let f = frame_of(&v, ChannelLayout::Surround51, 48000, None);
        let out = Remix::new(ChannelLayout::Stereo).process(f).unwrap().remove(0);
        assert_eq!(out.layout, ChannelLayout::Stereo);
        assert_eq!(out.samples, 4);
        let s: Vec<f32> = samples(&out).collect();
        assert!(s.iter().all(|v| (*v - 1.0).abs() < 1e-5), "{s:?}");
    }

    #[test]
    fn remix_routes_the_centre_and_drops_the_lfe() {
        // Only the centre channel carries signal.
        let mut v = vec![0.0f32; 6];
        v[2] = 1.0;
        let out = Remix::new(ChannelLayout::Stereo).process(frame_of(&v, ChannelLayout::Surround51, 48000, None)).unwrap().remove(0);
        let s: Vec<f32> = samples(&out).collect();
        assert!((s[0] - s[1]).abs() < 1e-6 && s[0] > 0.2 && s[0] < 0.5, "{s:?}");
        v[2] = 0.0;
        v[3] = 1.0;
        let out = Remix::new(ChannelLayout::Stereo).process(frame_of(&v, ChannelLayout::Surround51, 48000, None)).unwrap().remove(0);
        assert!(samples(&out).all(|x| x == 0.0), "LFE leaked");
    }

    #[test]
    fn remix_mono_stereo_roundtrip() {
        let mono = frame_of(&[0.25, -0.5], ChannelLayout::Mono, 48000, None);
        let st = Remix::new(ChannelLayout::Stereo).process(mono).unwrap().remove(0);
        assert_eq!(samples(&st).collect::<Vec<_>>(), vec![0.25, 0.25, -0.5, -0.5]);
        let back = Remix::new(ChannelLayout::Mono).process(st).unwrap().remove(0);
        assert_eq!(samples(&back).collect::<Vec<_>>(), vec![0.25, -0.5]);
    }

    #[test]
    fn remix_stereo_to_5_1_puts_signal_on_front_left_and_right() {
        let st = frame_of(&[0.5, -0.5], ChannelLayout::Stereo, 48000, None);
        let out = Remix::new(ChannelLayout::Surround51).process(st).unwrap().remove(0);
        assert_eq!(samples(&out).collect::<Vec<_>>(), vec![0.5, -0.5, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn gain_scales_and_clips() {
        let f = frame_of(&[0.5, -0.8], ChannelLayout::Mono, 48000, None);
        let out = Gain::db(6.0).process(f).unwrap().remove(0);
        let s: Vec<f32> = samples(&out).collect();
        assert!((s[0] - 0.9976).abs() < 1e-3);
        assert_eq!(s[1], -1.0);
    }
}
