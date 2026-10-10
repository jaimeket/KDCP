//! The Ketkino pipeline: transcode jobs and the machinery around them.
//!
//! - [`TranscodeJob`] and [`transcode`]: one input, one output; stages run on their own threads
//!   with bounded queues, so memory does not grow with the length of the file.
//! - [`Control`]: cancel a job and read its progress (frames, speed, time left).
//! - `Resume`: a long encode kept in pieces on disk, so a cancelled or crashed run continues.
//! - [`Preset`]: jobs as TOML files.
//! - [`Batch`]: a queue of jobs (inputs × presets) run in parallel within a budget, and
//!   [`WatchFolder`] to feed it from a folder.

mod batch;
mod engine;
mod job;
mod parts;
mod plan;
mod preset;
mod sink;
mod transcode;
mod watch;

pub use batch::{Batch, BatchConfig, Cost, Event, JobId, JobInfo, JobState};
pub use job::{
    AudioFilterSpec, CancelToken, Control, DeintModeSpec, Fit, Limits, PositionSpec, Progress, ProgressSnapshot, Resume, ToneCurveKind, TranscodeJob,
    TranscodeReport, VideoFilterSpec,
};
pub use plan::retime_timecode;
pub use preset::{AudioPreset, Preset, VideoPreset, audio_codec, builtin_preset, builtin_presets, colour_tags, find_preset, load_dir, parse_rate, video_codec};
pub use transcode::{transcode, transcode_multi, transcode_with};
pub use watch::{WatchFolder, WatchHandle};
