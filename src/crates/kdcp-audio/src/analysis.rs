use ebur128::{EbuR128, Mode};

use crate::{Error, Result};

/// Loudness figures for the Audio tab's "calculate…" gain helper and the hints panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Analysis {
    /// EBU R128 integrated loudness, LUFS. `-inf` for silence.
    pub integrated_lufs: f64,
    /// Highest sample peak across channels, dBFS.
    pub sample_peak_dbfs: f64,
    /// Highest true (inter-sample) peak across channels, dBTP.
    pub true_peak_dbtp: f64,
}

/// Measures interleaved `samples`. For whole films, feed this from the examine job in chunks
/// via [`ebur128`] directly; this helper suits clips and tests.
pub fn analyse(samples: &[f32], channels: u32, sample_rate: u32) -> Result<Analysis> {
    let err = |e: ebur128::Error| Error::Analysis(e.to_string());
    let mut meter = EbuR128::new(
        channels,
        sample_rate,
        Mode::I | Mode::SAMPLE_PEAK | Mode::TRUE_PEAK,
    )
    .map_err(err)?;
    meter.add_frames_f32(samples).map_err(err)?;
    let peak = |f: fn(&EbuR128, u32) -> std::result::Result<f64, ebur128::Error>| {
        (0..channels)
            .map(|c| f(&meter, c))
            .try_fold(0.0f64, |m, v| v.map(|v| m.max(v)))
    };
    let to_db = |v: f64| 20.0 * v.log10();
    Ok(Analysis {
        integrated_lufs: meter.loudness_global().map_err(err)?,
        sample_peak_dbfs: to_db(peak(EbuR128::sample_peak).map_err(err)?),
        true_peak_dbtp: to_db(peak(EbuR128::true_peak).map_err(err)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_scale_sine_loudness() {
        // EBU Tech 3341: a 1 kHz sine at 0 dBFS reads −3.01 LUFS on one channel, and 0 LUFS
        // when present on both channels of a stereo pair (channel powers add).
        let rate = 48_000;
        let samples: Vec<f32> = (0..rate * 5)
            .flat_map(|i| {
                let v = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / rate as f32).sin();
                [v, v]
            })
            .collect();
        let stereo = analyse(&samples, 2, rate).unwrap();
        assert!(stereo.integrated_lufs.abs() < 0.1, "{stereo:?}");
        assert!(stereo.sample_peak_dbfs.abs() < 0.01);
        let mono: Vec<f32> = samples.iter().step_by(2).copied().collect();
        let mono = analyse(&mono, 1, rate).unwrap();
        assert!((mono.integrated_lufs + 3.01).abs() < 0.1, "{mono:?}");
    }
}
