//! The shared render engine (plan §5.1): every mode and the CLI submit work here.
//!
//! - [`JobSpec`]s go into one queue, in order. A scheduler thread starts up to
//!   `max_parallel_jobs` at a time (default 1: each make already uses every core).
//! - Each job reports [`JobState`] changes and progress as [`EngineEvent`]s to every
//!   subscriber (progress is throttled to about 10 per second per job).
//! - The queue is saved to `jobs.json` in the config folder on every state change. On the
//!   next launch, jobs that were running come back as paused ("interrupted"); the encode
//!   cache makes resuming cheap.
//! - [`Command`]s are quick synchronous requests (examine a file, verify a DCP).
//! - [`EngineClient`] is the interface the GUI uses; [`LocalEngine`] runs in-process. A remote
//!   (IPC) engine can implement the same trait later.

/// Whether a folder holds a project a queue can run: a film or an edit of a DCP.
pub fn is_project(dir: &std::path::Path) -> bool {
    dir.join(kdcp_project::PROJECT_FILE).is_file() || kdcp_pipeline::edit::is_edit_project(dir)
}

mod local;
pub mod runner;

use std::path::PathBuf;

use crossbeam_channel::Receiver;
use serde::{Deserialize, Serialize};

pub use kdcp_pipeline::{Progress, Stage};
pub use local::LocalEngine;
pub use runner::{JobRunner, PipelineRunner};

pub type JobId = u64;

/// Work for the queue.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobSpec {
    /// Make the DCP of the project in `project` (a folder holding `project.kdcp`).
    MakeDcp {
        project: PathBuf,
        #[serde(default)]
        output: Option<PathBuf>,
        /// Replace the DCP files in an existing output folder.
        #[serde(default)]
        overwrite: bool,
    },
    /// Run the edit project in `project` (a folder holding `edit.kdcp`): a new DCP from an
    /// existing one.
    EditDcp { project: PathBuf },
    /// Re-examine every content item of a project and save it.
    Examine { project: PathBuf },
    /// Make a project from one media file (settings from `template`, a project folder or
    /// template file), then make its DCP: "add many files, one DCP each".
    ImportAndMake {
        media: PathBuf,
        /// A project or template whose settings the new film copies (none: a short film).
        #[serde(default)]
        template: Option<PathBuf>,
        /// The folder the new project folder is created in.
        parent: PathBuf,
        /// DCP or IMF (none: as the template has it).
        #[serde(default)]
        output_format: Option<kdcp_project::OutputFormat>,
    },
}

impl JobSpec {
    /// The job that makes the DCP of a film or edit project.
    pub fn for_project(project: PathBuf) -> JobSpec {
        if kdcp_pipeline::edit::is_edit_project(&project) {
            JobSpec::EditDcp { project }
        } else {
            JobSpec::MakeDcp {
                project,
                output: None,
                overwrite: true,
            }
        }
    }

    /// Short human title for lists ("Make DCP: My Film").
    pub fn title(&self) -> String {
        let name = |p: &PathBuf| {
            p.file_name()
                .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
        };
        match self {
            JobSpec::MakeDcp { project, .. } => format!("Make DCP: {}", name(project)),
            JobSpec::EditDcp { project } => format!("Edit DCP: {}", name(project)),
            JobSpec::Examine { project } => format!("Examine: {}", name(project)),
            JobSpec::ImportAndMake { media, .. } => format!("Import and make: {}", name(media)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    /// Stopped by the user, or interrupted by quitting; resume puts it back in the queue.
    Paused {
        #[serde(default)]
        interrupted: bool,
    },
    Done {
        /// For makes: the DCP folder.
        output: Option<PathBuf>,
        summary: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            JobState::Done { .. } | JobState::Failed { .. } | JobState::Cancelled
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobStatus {
    pub id: JobId,
    pub spec: JobSpec,
    pub state: JobState,
    /// Latest progress while running (not persisted).
    #[serde(skip)]
    pub progress: Option<Progress>,
}

impl JobStatus {
    /// Overall fraction done, 0–1, if known. Video dominates a make, so it is weighted 90%.
    pub fn fraction(&self) -> Option<f64> {
        let p = self.progress?;
        let f = p.done as f64 / p.total.max(1) as f64;
        Some(match p.stage {
            Stage::Video => 0.9 * f,
            Stage::Audio => 0.9 + 0.04 * f,
            Stage::Hashing => 0.94 + 0.05 * f,
            Stage::Verifying => 0.99,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EngineEvent {
    /// A job was added, changed state, or made progress.
    Job(JobStatus),
    /// A job was removed from the list.
    Removed(JobId),
    /// A log line for the log viewer.
    Log(String),
}

/// Quick synchronous requests.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Probe a media file, image-sequence folder, still or subtitle file.
    Examine { path: PathBuf },
    /// Verify a DCP folder.
    Verify {
        dir: PathBuf,
        /// For a version file: the OV folders it refers to.
        references: Vec<PathBuf>,
        check_hashes: bool,
    },
}

#[derive(Clone, Debug)]
pub enum CommandResult {
    Examined(kdcp_project::Examined),
    Verified(kdcp_dcp::verify::Report),
}

/// What the modes use to talk to the engine.
pub trait EngineClient: Send + Sync {
    fn submit(&self, spec: JobSpec) -> JobId;
    /// Stops a queued or running job for good.
    fn cancel(&self, id: JobId);
    /// Stops a running job (or holds a queued one) so it can be resumed.
    fn pause(&self, id: JobId);
    /// Puts a paused, failed or cancelled job back in the queue.
    fn resume(&self, id: JobId);
    /// Removes a finished or paused job from the list.
    fn remove(&self, id: JobId);
    /// Moves a job to `index` in the queue order.
    fn move_to(&self, id: JobId, index: usize);
    fn jobs(&self) -> Vec<JobStatus>;
    fn subscribe(&self) -> Receiver<EngineEvent>;
    fn command(&self, cmd: Command) -> anyhow::Result<CommandResult>;
}
