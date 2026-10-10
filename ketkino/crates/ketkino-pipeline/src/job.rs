//! What a transcode is: a value. Input and output are named when it runs; the rest (codecs,
//! filters, sizes) is the job.

use ketkino_codec::{EncoderSettings, HwPolicy};
use ketkino_core::{CodecId, ColourInfo, Rational};
use ketkino_filter::{BurninPosition, DeintMode, FitMode, ToneCurve};
use ketkino_format::{ContainerKind, MuxOptions};
use ketkino_scale::Filter;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// A step on the video, in the order listed. Frame rate, size and format conversion come after
/// these (see [`TranscodeJob`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VideoFilterSpec {
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    Pad {
        width: u32,
        height: u32,
        #[serde(default)]
        rgb: [u8; 3],
    },
    Scale {
        width: u32,
        height: u32,
    },
    Deinterlace {
        #[serde(default = "default_deint_mode")]
        mode: DeintModeSpec,
        /// `true`: top field first; unset: as the source says.
        tff: Option<bool>,
        /// Treat every frame as interlaced, for sources that don't flag it.
        #[serde(default)]
        all_frames: bool,
    },
    /// PQ or HLG to BT.709 SDR; other pictures pass through.
    Tonemap {
        #[serde(default)]
        curve: ToneCurveKind,
        /// Where the shoulder starts, as a fraction of SDR white (curve `knee`; 0.7 by default).
        knee: Option<f32>,
        /// Source peak in cd/m² when the file doesn't carry mastering metadata.
        peak_nits: Option<f32>,
    },
    /// Text drawn on the picture. `{tc}`, `{frame}` and `{time}` are filled in per frame.
    Burnin {
        text: String,
        #[serde(default = "default_position")]
        position: PositionSpec,
        /// Text height as a fraction of the picture height.
        #[serde(default = "default_burnin_size")]
        size: f32,
        #[serde(default)]
        start_frame: i64,
    },
}

fn default_deint_mode() -> DeintModeSpec {
    DeintModeSpec::Frame
}
fn default_position() -> PositionSpec {
    PositionSpec::BottomLeft
}
fn default_burnin_size() -> f32 {
    0.04
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeintModeSpec {
    Frame,
    Field,
}

impl From<DeintModeSpec> for DeintMode {
    fn from(m: DeintModeSpec) -> DeintMode {
        match m {
            DeintModeSpec::Frame => DeintMode::Frame,
            DeintModeSpec::Field => DeintMode::Field,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToneCurveKind {
    Clip,
    /// Linear to a knee, then a smooth shoulder.
    #[default]
    Knee,
    Reinhard,
}

impl ToneCurveKind {
    pub fn curve(self, knee: Option<f32>) -> ToneCurve {
        match self {
            ToneCurveKind::Clip => ToneCurve::Clip,
            ToneCurveKind::Knee => ToneCurve::Knee(knee.unwrap_or(0.7)),
            ToneCurveKind::Reinhard => ToneCurve::Reinhard,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionSpec {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    BottomCentre,
}

impl From<PositionSpec> for BurninPosition {
    fn from(p: PositionSpec) -> BurninPosition {
        match p {
            PositionSpec::TopLeft => BurninPosition::TopLeft,
            PositionSpec::TopRight => BurninPosition::TopRight,
            PositionSpec::BottomLeft => BurninPosition::BottomLeft,
            PositionSpec::BottomRight => BurninPosition::BottomRight,
            PositionSpec::BottomCentre => BurninPosition::BottomCentre,
        }
    }
}

/// A step on the sound, in the order listed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AudioFilterSpec {
    Resample {
        rate: u32,
    },
    /// 1, 2, 6 or 8 channels (mono, stereo, 5.1, 7.1).
    Remix {
        channels: u16,
    },
    Gain {
        db: f32,
    },
    /// Sets the integrated loudness (EBU R128) by a constant gain, limited so the true peak stays
    /// under the ceiling. The programme is measured first, so the whole audio is decoded twice.
    Loudnorm {
        #[serde(default = "default_lufs")]
        target_lufs: f64,
        #[serde(default = "default_ceiling")]
        true_peak_db: f64,
    },
}

fn default_lufs() -> f64 {
    -23.0
}
fn default_ceiling() -> f64 {
    -1.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// Stretch to the size, whatever the shape.
    #[default]
    Stretch,
    /// Keep the shape, add bars.
    Letterbox,
    /// Keep the shape, cut what doesn't fit.
    Fill,
}

impl Fit {
    pub fn mode(self) -> Option<FitMode> {
        match self {
            Fit::Stretch => None,
            Fit::Letterbox => Some(FitMode::Letterbox),
            Fit::Fill => Some(FitMode::Fill),
        }
    }
}

/// Splits a long encode into independent pieces so an interrupted job continues from the last
/// finished one. The video is cut into segments of `segment_seconds`; each is encoded on its own
/// (starting on a key frame) and stored beside the output until all are done, then the pieces
/// are joined without re-encoding. The audio is encoded first, in one piece.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resume {
    pub segment_seconds: f64,
}

impl Default for Resume {
    fn default() -> Self {
        Resume { segment_seconds: 60.0 }
    }
}

#[derive(Clone, Debug)]
pub struct TranscodeJob {
    /// `None` leaves video out.
    pub video: Option<(CodecId, EncoderSettings)>,
    pub audio: Option<(CodecId, EncoderSettings)>,
    /// Scale the picture to this size (after `video_filters`; see `fit`).
    pub size: Option<(u32, u32)>,
    pub fit: Fit,
    pub filter: Filter,
    /// Output frame rate: the source's by default. Frames are dropped or repeated to match.
    pub frame_rate: Option<Rational>,
    /// A ceiling on the output rate: a faster source is cut by a whole number (59.94 to 29.97).
    pub max_frame_rate: Option<f64>,
    pub video_filters: Vec<VideoFilterSpec>,
    pub audio_filters: Vec<AudioFilterSpec>,
    pub container: Option<ContainerKind>,
    pub mux: MuxOptions,
    /// Stop after this many video frames.
    pub max_frames: Option<u64>,
    pub hw: HwPolicy,
    /// Colour tags (and HDR static metadata) to write instead of the source's. Only the tags and
    /// the YUV matrix and range change (use a `tonemap` filter to change the picture).
    pub colour: Option<ColourInfo>,
    pub resume: Option<Resume>,
    pub limits: Limits,
}

impl Default for TranscodeJob {
    fn default() -> Self {
        TranscodeJob {
            video: None,
            audio: None,
            size: None,
            fit: Fit::Stretch,
            filter: Filter::Lanczos3,
            frame_rate: None,
            max_frame_rate: None,
            video_filters: Vec::new(),
            audio_filters: Vec::new(),
            container: None,
            mux: MuxOptions::default(),
            max_frames: None,
            hw: HwPolicy::Auto,
            colour: None,
            resume: None,
            limits: Limits::default(),
        }
    }
}

/// What a job may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Pictures waiting between two stages. Memory in flight is about this many frames per queue.
    pub queue_frames: usize,
    /// Packets waiting for the writer.
    pub queue_packets: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { queue_frames: 4, queue_packets: 32 }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TranscodeReport {
    pub video_frames: u64,
    pub audio_samples: u64,
    pub seconds: f64,
    pub bytes: u64,
    /// Segments that were already finished when a resumed job started.
    pub segments_reused: u32,
    pub segments_encoded: u32,
}

/// Cancels a running job (and everything else that holds a clone of the token).
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Live numbers for a running job; read them from any thread.
#[derive(Debug)]
pub struct Progress {
    frames: AtomicU64,
    total_frames: AtomicU64,
    started: Instant,
    /// Frames that were done before this run (reused segments), which don't count towards speed.
    skipped: AtomicU64,
    stage: Mutex<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProgressSnapshot {
    pub frames: u64,
    pub total_frames: Option<u64>,
    pub elapsed: f64,
    /// Frames per second of this run.
    pub fps: f64,
    pub fraction: Option<f64>,
    pub eta_seconds: Option<f64>,
    pub stage: String,
}

impl Default for Progress {
    fn default() -> Self {
        Progress {
            frames: AtomicU64::new(0),
            total_frames: AtomicU64::new(0),
            started: Instant::now(),
            skipped: AtomicU64::new(0),
            stage: Mutex::new(String::new()),
        }
    }
}

impl Progress {
    pub fn new() -> Arc<Progress> {
        Arc::new(Progress::default())
    }
    pub(crate) fn set_total(&self, n: u64) {
        self.total_frames.store(n, Ordering::Relaxed);
    }
    pub(crate) fn add_frames(&self, n: u64) {
        self.frames.fetch_add(n, Ordering::Relaxed);
    }
    pub(crate) fn add_skipped(&self, n: u64) {
        self.frames.fetch_add(n, Ordering::Relaxed);
        self.skipped.fetch_add(n, Ordering::Relaxed);
    }
    pub(crate) fn set_stage(&self, s: &str) {
        if let Ok(mut g) = self.stage.lock() {
            *g = s.to_string();
        }
    }
    pub fn snapshot(&self) -> ProgressSnapshot {
        let frames = self.frames.load(Ordering::Relaxed);
        let total = Some(self.total_frames.load(Ordering::Relaxed)).filter(|t| *t > 0);
        let elapsed = self.started.elapsed().as_secs_f64();
        let done_here = frames.saturating_sub(self.skipped.load(Ordering::Relaxed));
        let fps = if elapsed > 0.0 { done_here as f64 / elapsed } else { 0.0 };
        let fraction = total.map(|t| (frames as f64 / t as f64).min(1.0));
        let eta = total.filter(|_| fps > 0.0).map(|t| (t.saturating_sub(frames)) as f64 / fps);
        ProgressSnapshot {
            frames,
            total_frames: total,
            elapsed,
            fps,
            fraction,
            eta_seconds: eta,
            stage: self.stage.lock().map(|g| g.clone()).unwrap_or_default(),
        }
    }
}

/// What a running job reports to and listens for.
#[derive(Clone, Debug, Default)]
pub struct Control {
    pub cancel: CancelToken,
    pub progress: Arc<Progress>,
}

impl Control {
    pub fn new() -> Self {
        Control { cancel: CancelToken::new(), progress: Progress::new() }
    }
}
