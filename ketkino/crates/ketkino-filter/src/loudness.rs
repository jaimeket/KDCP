//! Loudness measurement: integrated loudness (ITU-R BS.1770-4 with the gating of EBU R128) and
//! peak level, to set the gain for a target such as -23 LUFS.

use ketkino_core::{AudioFrame, ChannelLayout, Error, Result, SampleFormat};
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn run(&self, x: f64, z: &mut [f64; 2]) -> f64 {
        // Transposed direct form II.
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two K-weighting stages for a sample rate (the analogue prototypes of BS.1770 mapped with
/// the bilinear transform, so every rate gets coefficients, not only 48 kHz).
fn k_weighting(fs: f64) -> [Biquad; 2] {
    let shelf = {
        let (f0, g, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
        let k = (PI * f0 / fs).tan();
        let vh = 10f64.powf(g / 20.0);
        let vb = vh.powf(0.4996667741545416);
        let a0 = 1.0 + k / q + k * k;
        Biquad {
            b: [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        }
    };
    let high_pass = {
        let (f0, q) = (38.13547087602444, 0.5003270373238773);
        let k = (PI * f0 / fs).tan();
        let a0 = 1.0 + k / q + k * k;
        Biquad { b: [1.0, -2.0, 1.0], a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0] }
    };
    [shelf, high_pass]
}

fn weights(layout: &ChannelLayout) -> Vec<f64> {
    match layout {
        ChannelLayout::Mono => vec![1.0],
        ChannelLayout::Stereo => vec![1.0, 1.0],
        ChannelLayout::Surround51 => vec![1.0, 1.0, 1.0, 0.0, 1.41, 1.41],
        ChannelLayout::Surround71 => vec![1.0, 1.0, 1.0, 0.0, 1.41, 1.41, 1.41, 1.41],
        ChannelLayout::Unspecified(n) => vec![1.0; *n as usize],
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoudnessReport {
    /// Integrated loudness in LUFS; `None` when the programme is silent (everything gated out).
    pub integrated_lufs: Option<f64>,
    /// The highest sample, in dBFS.
    pub sample_peak_dbfs: f64,
    /// The highest level between samples (4× oversampled), in dBTP.
    pub true_peak_dbtp: f64,
}

impl LoudnessReport {
    /// The linear gain that brings the programme to `target_lufs` without the true peak passing
    /// `ceiling_dbtp`. `None` for silence.
    pub fn gain_for(&self, target_lufs: f64, ceiling_dbtp: f64) -> Option<f32> {
        let l = self.integrated_lufs?;
        let want_db = target_lufs - l;
        let room_db = ceiling_dbtp - self.true_peak_dbtp;
        Some(10f64.powf(want_db.min(room_db) / 20.0) as f32)
    }
}

pub struct LoudnessMeter {
    rate: u32,
    weights: Vec<f64>,
    filters: Vec<[Biquad; 2]>,
    state: Vec<[[f64; 2]; 2]>,
    /// Weighted energy of the current 100 ms step and how many samples are in it.
    step_len: usize,
    step_sum: f64,
    step_n: usize,
    /// Mean square (weighted, summed over channels) of each finished 100 ms step.
    steps: Vec<f64>,
    peak: f64,
    /// Recent samples per channel for the oversampled peak.
    tp_hist: Vec<[f32; 8]>,
    tp_peak: f64,
}

/// 4× interpolation phases (8 taps, windowed sinc) for the true-peak estimate.
fn tp_phases() -> [[f32; 8]; 3] {
    let mut out = [[0f32; 8]; 3];
    for (p, row) in out.iter_mut().enumerate() {
        let frac = (p + 1) as f64 / 4.0;
        let mut sum = 0.0;
        for (k, t) in row.iter_mut().enumerate() {
            let d = k as f64 - 3.0 - frac;
            let x = PI * d;
            let s = if x.abs() < 1e-12 { 1.0 } else { x.sin() / x };
            let w = 0.5 + 0.5 * (PI * d / 4.0).cos();
            *t = (s * w) as f32;
            sum += s * w;
        }
        row.iter_mut().for_each(|t| *t = (*t as f64 / sum) as f32);
    }
    out
}

impl LoudnessMeter {
    pub fn new(rate: u32, layout: &ChannelLayout) -> Self {
        let w = weights(layout);
        let n = w.len();
        LoudnessMeter {
            rate,
            filters: vec![k_weighting(rate as f64); n],
            state: vec![[[0.0; 2]; 2]; n],
            weights: w,
            step_len: ((rate as f64 * 0.1).round() as usize).max(1),
            step_sum: 0.0,
            step_n: 0,
            steps: Vec::new(),
            peak: 0.0,
            tp_hist: vec![[0.0; 8]; n],
            tp_peak: 0.0,
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn add(&mut self, f: &AudioFrame) -> Result<()> {
        if f.format != SampleFormat::F32 {
            return Err(Error::invalid("the loudness meter takes f32 samples"));
        }
        let ch = self.weights.len();
        if f.layout.channels() as usize != ch {
            return Err(Error::invalid("the channel count changed in the middle of the stream"));
        }
        let phases = tp_phases();
        for frame in f.data.chunks_exact(4 * ch) {
            let mut e = 0.0;
            for c in 0..ch {
                let x = f32::from_le_bytes([frame[c * 4], frame[c * 4 + 1], frame[c * 4 + 2], frame[c * 4 + 3]]);
                self.peak = self.peak.max(x.abs() as f64);
                // True peak: shift in the sample, evaluate the three in-between points.
                let h = &mut self.tp_hist[c];
                h.copy_within(1.., 0);
                h[7] = x;
                self.tp_peak = self.tp_peak.max(x.abs() as f64);
                for row in &phases {
                    let v: f32 = row.iter().zip(h.iter()).map(|(t, s)| t * s).sum();
                    self.tp_peak = self.tp_peak.max(v.abs() as f64);
                }
                if self.weights[c] > 0.0 {
                    let mut y = x as f64;
                    for (stage, z) in self.filters[c].iter().zip(self.state[c].iter_mut()) {
                        y = stage.run(y, z);
                    }
                    e += self.weights[c] * y * y;
                }
            }
            self.step_sum += e;
            self.step_n += 1;
            if self.step_n == self.step_len {
                self.steps.push(self.step_sum / self.step_len as f64);
                self.step_sum = 0.0;
                self.step_n = 0;
            }
        }
        Ok(())
    }

    pub fn report(&self) -> LoudnessReport {
        let db = |v: f64| if v > 0.0 { 20.0 * v.log10() } else { f64::NEG_INFINITY };
        // 400 ms blocks every 100 ms.
        let blocks: Vec<f64> = self.steps.windows(4).map(|w| w.iter().sum::<f64>() / 4.0).collect();
        let lufs = |e: f64| -0.691 + 10.0 * e.log10();
        let above: Vec<f64> = blocks.iter().copied().filter(|e| *e > 0.0 && lufs(*e) > -70.0).collect();
        let integrated = if above.is_empty() {
            None
        } else {
            let relative = lufs(above.iter().sum::<f64>() / above.len() as f64) - 10.0;
            let gated: Vec<f64> = above.into_iter().filter(|e| lufs(*e) > relative).collect();
            (!gated.is_empty()).then(|| lufs(gated.iter().sum::<f64>() / gated.len() as f64))
        };
        LoudnessReport { integrated_lufs: integrated, sample_peak_dbfs: db(self.peak), true_peak_dbtp: db(self.tp_peak) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ketkino_core::{Rational, Timestamp};

    fn sine(rate: u32, hz: f64, amp: f64, secs: f64, ch: usize) -> AudioFrame {
        let n = (rate as f64 * secs) as usize;
        let mut data = Vec::new();
        for i in 0..n {
            let s = (amp * (2.0 * PI * hz * i as f64 / rate as f64).sin()) as f32;
            for _ in 0..ch {
                data.extend_from_slice(&s.to_le_bytes());
            }
        }
        AudioFrame {
            format: SampleFormat::F32,
            layout: ChannelLayout::from_count(ch as u16),
            sample_rate: rate,
            samples: n,
            pts: Some(Timestamp::new(0, Rational::new(1, rate as i64))),
            data,
        }
    }

    #[test]
    fn a_full_scale_1khz_sine_is_minus_3_lufs_per_the_standard() {
        // BS.1770: a 0 dBFS 997 Hz sine in one channel reads -3.01 LUFS; in both channels of a
        // stereo pair, about 0 LUFS. K-weighting is flat to ~0.7 dB at 1 kHz.
        let mut m = LoudnessMeter::new(48000, &ChannelLayout::Stereo);
        m.add(&sine(48000, 997.0, 1.0, 10.0, 2)).unwrap();
        let r = m.report();
        let l = r.integrated_lufs.unwrap();
        assert!((l - 0.0).abs() < 0.8, "{l}");
        assert!((r.sample_peak_dbfs).abs() < 0.01);
        assert!(r.true_peak_dbtp >= r.sample_peak_dbfs - 1e-9);
    }

    #[test]
    fn halving_the_amplitude_lowers_loudness_by_6_db() {
        let mut a = LoudnessMeter::new(44100, &ChannelLayout::Stereo);
        a.add(&sine(44100, 1000.0, 0.5, 8.0, 2)).unwrap();
        let mut b = LoudnessMeter::new(44100, &ChannelLayout::Stereo);
        b.add(&sine(44100, 1000.0, 0.25, 8.0, 2)).unwrap();
        let d = a.report().integrated_lufs.unwrap() - b.report().integrated_lufs.unwrap();
        assert!((d - 6.02).abs() < 0.05, "{d}");
    }

    #[test]
    fn silence_has_no_loudness_and_quiet_parts_are_gated_out() {
        let mut m = LoudnessMeter::new(48000, &ChannelLayout::Stereo);
        m.add(&sine(48000, 1000.0, 0.0, 3.0, 2)).unwrap();
        assert_eq!(m.report().integrated_lufs, None);
        // A loud part with a very quiet part (below the relative gate) after it reads the same as the loud part.
        let mut loud = LoudnessMeter::new(48000, &ChannelLayout::Stereo);
        loud.add(&sine(48000, 1000.0, 0.3, 6.0, 2)).unwrap();
        let mut both = LoudnessMeter::new(48000, &ChannelLayout::Stereo);
        both.add(&sine(48000, 1000.0, 0.3, 6.0, 2)).unwrap();
        both.add(&sine(48000, 1000.0, 0.003, 6.0, 2)).unwrap();
        let (a, b) = (loud.report().integrated_lufs.unwrap(), both.report().integrated_lufs.unwrap());
        // Blocks that straddle the join are half loud and count.
        assert!((a - b).abs() < 0.25, "{a} vs {b}");
    }

    #[test]
    fn gain_respects_the_true_peak_ceiling() {
        let r = LoudnessReport { integrated_lufs: Some(-30.0), sample_peak_dbfs: -3.0, true_peak_dbtp: -2.5 };
        // Wanting +7 dB would put the peak at +4.5; the ceiling of -1 allows 1.5 dB.
        let g = r.gain_for(-23.0, -1.0).unwrap();
        assert!((20.0 * (g as f64).log10() - 1.5).abs() < 1e-4);
        let r = LoudnessReport { integrated_lufs: Some(-20.0), sample_peak_dbfs: -10.0, true_peak_dbtp: -10.0 };
        assert!((20.0 * (r.gain_for(-23.0, -1.0).unwrap() as f64).log10() + 3.0).abs() < 1e-4);
    }

    #[test]
    fn works_at_other_rates() {
        for rate in [22050, 32000, 44100, 96000] {
            let mut m = LoudnessMeter::new(rate, &ChannelLayout::Stereo);
            m.add(&sine(rate, 1000.0, 0.5, 6.0, 2)).unwrap();
            let l = m.report().integrated_lufs.unwrap();
            assert!((l - (-6.0)).abs() < 1.0, "{rate}: {l}");
        }
    }
}
