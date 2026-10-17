//! Quality-control metrics for a composition (plan Phase 8 "Quality-control report"): picture
//! bitrate against the 250 Mbit/s DCI limit, and sound levels, silence, phase and A/V length.
//! The verifier's structural findings are added by the caller (`kdcp qc`).

use ebur128::{EbuR128, Mode};
use serde::Serialize;

use crate::{Composition, Result};

/// DCI maximum picture bitrate.
pub const LIMIT_MBPS: f64 = 250.0;
/// Below this a channel counts as silent.
const SILENCE: f32 = 1e-4; // -80 dBFS
/// At or above this a sample counts as clipped.
const CLIP: f32 = 0.9999;

#[derive(Clone, Debug, Serialize)]
pub struct PictureQc {
    pub frames: u64,
    pub mean_mbps: f64,
    pub max_mbps: f64,
    pub max_frame: u64,
    /// The limit frames were checked against, Mbit/s ([`LIMIT_MBPS`] unless the DCP was made
    /// with higher bit rates on purpose).
    pub limit_mbps: f64,
    /// Frames over `limit_mbps`.
    pub over_limit: Vec<u64>,
    /// The ten highest-bitrate frames: (frame, Mbit/s).
    pub peaks: Vec<(u64, f64)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ChannelQc {
    pub channel: usize,
    pub peak_dbfs: f64,
    pub silent: bool,
    pub clipped_frames: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct AudioQc {
    pub channels: Vec<ChannelQc>,
    pub integrated_lufs: f64,
    pub true_peak_dbtp: f64,
    /// Integrated loudness of each reel.
    pub reel_lufs: Vec<f64>,
    /// Correlation of channels 1 and 2 (L/R), −1…1; strongly negative means out of phase.
    pub lr_correlation: Option<f64>,
    /// Frames whose sound length isn't `sample_rate / fps` (an A/V length mismatch).
    pub bad_length_frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct Issue {
    pub level: Level,
    pub code: &'static str,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct QcReport {
    pub title: String,
    pub frames: u64,
    pub fps: u32,
    pub picture: PictureQc,
    pub audio: Option<AudioQc>,
    pub issues: Vec<Issue>,
}

impl QcReport {
    pub fn is_ok(&self) -> bool {
        self.issues.iter().all(|i| i.level != Level::Error)
    }
}

fn db(v: f64) -> f64 {
    20.0 * v.max(1e-12).log10()
}

/// Reads every frame of `comp` (it must be decryptable) and measures it. `progress(done,
/// total)` is called about once per second of picture; return `false` from `cancel` to stop.
pub fn analyse(
    comp: &Composition,
    progress: &dyn Fn(u64, u64),
    cancel: &dyn Fn() -> bool,
) -> Result<QcReport> {
    analyse_with_limit(comp, LIMIT_MBPS, progress, cancel)
}

/// Like [`analyse`], checking the picture bit rate against `limit_mbps` instead of the DCI limit.
pub fn analyse_with_limit(
    comp: &Composition,
    limit_mbps: f64,
    progress: &dyn Fn(u64, u64),
    cancel: &dyn Fn() -> bool,
) -> Result<QcReport> {
    let fps = comp.fps.max(1) as f64;
    let total = comp.frames;
    let starts = comp.reel_starts();
    let channels = comp.channels.max(1) as usize;
    let mode = Mode::I | Mode::TRUE_PEAK;
    let mut global = EbuR128::new(channels as u32, comp.sample_rate, mode).ok();
    let mut reel_meter: Option<EbuR128> = None;
    let mut reel_lufs = Vec::new();

    let mut sizes: Vec<(u64, f64)> = Vec::with_capacity(total as usize);
    let (mut peak, mut clipped) = (vec![0f32; channels], vec![0u64; channels]);
    let (mut sum_lr, mut sum_l2, mut sum_r2) = (0f64, 0f64, 0f64);
    let (mut any_sound, mut bad_length) = (false, 0u64);
    let expect_samples = (comp.sample_rate as f64 / fps).round() as usize;

    for frame in 0..total {
        if cancel() {
            break;
        }
        if frame % comp.fps.max(1) as u64 == 0 {
            progress(frame, total);
        }
        let bytes = comp.picture_frame(frame)?.len() as f64;
        sizes.push((frame, bytes * 8.0 * fps / 1e6));

        if starts.contains(&frame) {
            if let Some(m) = reel_meter.take() {
                reel_lufs.push(m.loudness_global().unwrap_or(f64::NEG_INFINITY));
            }
            reel_meter = EbuR128::new(channels as u32, comp.sample_rate, mode).ok();
        }
        let Some(samples) = comp.sound_frame(frame)? else {
            continue;
        };
        any_sound = true;
        if samples.len() != expect_samples * channels {
            bad_length += 1;
        }
        let mut frame_clipped = vec![false; channels];
        for chunk in samples.chunks_exact(channels) {
            for (c, &v) in chunk.iter().enumerate() {
                let a = v.abs();
                peak[c] = peak[c].max(a);
                frame_clipped[c] |= a >= CLIP;
            }
            if channels >= 2 {
                let (l, r) = (chunk[0] as f64, chunk[1] as f64);
                sum_lr += l * r;
                sum_l2 += l * l;
                sum_r2 += r * r;
            }
        }
        for (c, f) in frame_clipped.iter().enumerate() {
            clipped[c] += u64::from(*f);
        }
        if let Some(m) = &mut global {
            let _ = m.add_frames_f32(&samples);
        }
        if let Some(m) = &mut reel_meter {
            let _ = m.add_frames_f32(&samples);
        }
    }
    if let Some(m) = reel_meter.take() {
        reel_lufs.push(m.loudness_global().unwrap_or(f64::NEG_INFINITY));
    }

    // Picture.
    let n = sizes.len().max(1) as f64;
    let mean_mbps = sizes.iter().map(|s| s.1).sum::<f64>() / n;
    let &(max_frame, max_mbps) = sizes
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or(&(0, 0.0));
    let over_limit: Vec<u64> = sizes
        .iter()
        .filter(|s| s.1 > limit_mbps)
        .map(|s| s.0)
        .collect();
    let mut peaks = sizes.clone();
    peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
    peaks.truncate(10);
    let picture = PictureQc {
        frames: sizes.len() as u64,
        mean_mbps,
        max_mbps,
        max_frame,
        limit_mbps,
        over_limit,
        peaks,
    };

    // Sound.
    let audio = any_sound.then(|| {
        let chans: Vec<ChannelQc> = (0..channels)
            .map(|c| ChannelQc {
                channel: c + 1,
                peak_dbfs: db(peak[c] as f64),
                silent: peak[c] < SILENCE,
                clipped_frames: clipped[c],
            })
            .collect();
        let true_peak = global.as_ref().map_or(f64::NEG_INFINITY, |m| {
            (0..channels as u32)
                .filter_map(|c| m.true_peak(c).ok())
                .fold(0.0f64, f64::max)
        });
        let denom = (sum_l2 * sum_r2).sqrt();
        AudioQc {
            channels: chans,
            integrated_lufs: global
                .as_ref()
                .and_then(|m| m.loudness_global().ok())
                .unwrap_or(f64::NEG_INFINITY),
            true_peak_dbtp: db(true_peak),
            reel_lufs,
            lr_correlation: (channels >= 2 && denom > 0.0).then(|| sum_lr / denom),
            bad_length_frames: bad_length,
        }
    });

    let mut issues = Vec::new();
    let mut add = |level, code, message: String| {
        issues.push(Issue {
            level,
            code,
            message,
        })
    };
    if !picture.over_limit.is_empty() {
        add(
            Level::Error,
            "bitrate-over-limit",
            format!(
                "{} frame(s) exceed {} Mbit/s (first: {}, peak {:.1} Mbit/s)",
                picture.over_limit.len(),
                picture.limit_mbps,
                picture.over_limit[0],
                picture.max_mbps
            ),
        );
    }
    match &audio {
        None => add(
            Level::Warning,
            "no-sound",
            "the composition has no sound".into(),
        ),
        Some(a) => {
            if a.bad_length_frames > 0 {
                add(
                    Level::Error,
                    "av-length",
                    format!(
                        "{} sound frame(s) don't hold {expect_samples} samples: picture and sound drift",
                        a.bad_length_frames
                    ),
                );
            }
            let clipped_channels: Vec<usize> = a
                .channels
                .iter()
                .filter(|c| c.clipped_frames > 0)
                .map(|c| c.channel)
                .collect();
            if !clipped_channels.is_empty() {
                add(
                    Level::Warning,
                    "clipping",
                    format!("channel(s) {clipped_channels:?} reach full scale (clipping)"),
                );
            }
            // Main channels (L, R, C, Ls, Rs; LFE may be quiet) silent while others play.
            let main: Vec<usize> = [0usize, 1, 2, 4, 5]
                .into_iter()
                .filter(|&c| c < a.channels.len())
                .collect();
            let silent: Vec<usize> = main
                .iter()
                .copied()
                .filter(|&c| a.channels[c].silent)
                .map(|c| c + 1)
                .collect();
            if !silent.is_empty() && silent.len() < main.len() {
                add(
                    Level::Warning,
                    "silent-channel",
                    format!("channel(s) {silent:?} are silent for the whole composition"),
                );
            }
            if a.lr_correlation.is_some_and(|c| c < -0.5) {
                add(
                    Level::Warning,
                    "phase",
                    "left and right are strongly out of phase".into(),
                );
            }
            if a.true_peak_dbtp > 0.0 {
                add(
                    Level::Warning,
                    "true-peak",
                    format!("true peak {:.1} dBTP is above 0", a.true_peak_dbtp),
                );
            }
        }
    }
    Ok(QcReport {
        title: comp.cpl.content_title.clone(),
        frames: total,
        fps: comp.fps,
        picture,
        audio,
        issues,
    })
}
