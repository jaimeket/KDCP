//! A queue of transcode jobs: add many inputs × presets, run several at once within a budget
//! of CPU, hardware encoder sessions and memory, watch their progress, cancel them.

use crate::job::{Control, ProgressSnapshot, TranscodeJob, TranscodeReport};
use crate::preset::Preset;
use crate::transcode::transcode_with;
use ketkino_core::{CodecId, Error, Result, StreamKind};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(pub u64);

/// What a job takes from the budget while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cost {
    /// Cores' worth of work. Software encoders use every core; a hardware encoder needs a few
    /// for decoding and conversion.
    pub cpu: usize,
    /// Hardware encoder sessions.
    pub hw: usize,
    /// Memory in megabytes: the frames in flight between stages.
    pub memory_mb: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct BatchConfig {
    /// Most jobs at once.
    pub max_jobs: usize,
    pub cpu: usize,
    pub hw_sessions: usize,
    pub memory_mb: usize,
}

impl Default for BatchConfig {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        BatchConfig { max_jobs: 4, cpu: cores, hw_sessions: 2, memory_mb: 4096 }
    }
}

#[derive(Clone, Debug)]
pub enum JobState {
    Queued,
    Running,
    Done(TranscodeReport),
    Failed(String),
    Cancelled,
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        matches!(self, JobState::Done(_) | JobState::Failed(_) | JobState::Cancelled)
    }
}

#[derive(Clone, Debug)]
pub struct JobInfo {
    pub id: JobId,
    pub input: PathBuf,
    pub output: PathBuf,
    pub state: JobState,
    /// For a running job.
    pub progress: Option<ProgressSnapshot>,
    pub cost: Cost,
}

#[derive(Clone, Debug)]
pub enum Event {
    Queued(JobId),
    Started(JobId),
    Finished(JobId, JobState),
}

struct Entry {
    id: JobId,
    input: PathBuf,
    output: PathBuf,
    job: TranscodeJob,
    cost: Cost,
    ctl: Control,
    state: JobState,
}

struct State {
    entries: Vec<Entry>,
    queue: VecDeque<usize>,
    running: usize,
    used: Cost,
    next_id: u64,
    shutdown: bool,
    paused: bool,
}

type Listener = Box<dyn Fn(&Event) + Send + Sync>;

struct Shared {
    config: BatchConfig,
    state: Mutex<State>,
    cv: Condvar,
    listeners: Mutex<Vec<Listener>>,
}

impl Shared {
    fn emit(&self, e: Event) {
        if let Ok(l) = self.listeners.lock() {
            for f in l.iter() {
                f(&e);
            }
        }
    }
}

pub struct Batch {
    shared: Arc<Shared>,
    scheduler: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// What a job will need, from the file's size and the codecs.
pub fn estimate_cost(input: &Path, job: &TranscodeJob, cfg: &BatchConfig) -> Cost {
    let (w, h) = ketkino_format::open_path(input)
        .ok()
        .and_then(|d| {
            d.info().streams.iter().find(|s| s.kind == StreamKind::Video).and_then(|s| s.video.as_ref().map(|v| (v.width as usize, v.height as usize)))
        })
        .unwrap_or((1920, 1080));
    let (hw, cpu) = match &job.video {
        Some((CodecId::Hevc, _)) => (1, (cfg.cpu / 4).max(2)),
        Some((CodecId::H264, s)) if s.hardware => (1, (cfg.cpu / 4).max(2)),
        Some(_) => (0, cfg.cpu),
        None => (0, 1),
    };
    // A picture as the pipeline holds it (16-bit RGB at worst), in the queues and in the stages.
    let frame_mb = (w * h * 6).div_ceil(1 << 20);
    let in_flight = job.limits.queue_frames * 2 + 6;
    Cost { cpu: cpu.min(cfg.cpu).max(1), hw, memory_mb: frame_mb * in_flight + 200 }
}

impl Batch {
    pub fn new(config: BatchConfig) -> Batch {
        let shared = Arc::new(Shared {
            config,
            state: Mutex::new(State {
                entries: Vec::new(),
                queue: VecDeque::new(),
                running: 0,
                used: Cost { cpu: 0, hw: 0, memory_mb: 0 },
                next_id: 1,
                shutdown: false,
                paused: false,
            }),
            cv: Condvar::new(),
            listeners: Mutex::new(Vec::new()),
        });
        let s = shared.clone();
        let h = std::thread::Builder::new().name("ketkino-batch".into()).spawn(move || schedule(s)).ok();
        Batch { shared, scheduler: Mutex::new(h) }
    }

    /// Called from the batch's own threads whenever a job is queued, starts or finishes.
    pub fn on_event(&self, f: impl Fn(&Event) + Send + Sync + 'static) {
        if let Ok(mut l) = self.shared.listeners.lock() {
            l.push(Box::new(f));
        }
    }

    pub fn add(&self, input: &Path, output: &Path, job: TranscodeJob) -> JobId {
        let cost = estimate_cost(input, &job, &self.shared.config);
        let id = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let id = JobId(st.next_id);
            st.next_id += 1;
            let idx = st.entries.len();
            st.entries.push(Entry { id, input: input.to_path_buf(), output: output.to_path_buf(), job, cost, ctl: Control::new(), state: JobState::Queued });
            st.queue.push_back(idx);
            id
        };
        self.shared.emit(Event::Queued(id));
        self.shared.cv.notify_all();
        id
    }

    /// One job for `input` with `preset`, written to `dir`.
    pub fn add_preset(&self, input: &Path, dir: &Path, preset: &Preset) -> Result<JobId> {
        let job = preset.job()?;
        Ok(self.add(input, &preset.output_path(input, dir, None), job))
    }

    /// Every input with every preset. With more than one preset the outputs are named
    /// `<stem>_<preset>.<ext>`.
    pub fn add_matrix(&self, inputs: &[PathBuf], presets: &[Preset], dir: &Path) -> Result<Vec<JobId>> {
        let mut ids = Vec::new();
        for input in inputs {
            for p in presets {
                let job = p.job()?;
                let suffix = (presets.len() > 1).then_some(p.name.as_str());
                ids.push(self.add(input, &p.output_path(input, dir, suffix), job));
            }
        }
        Ok(ids)
    }

    pub fn info(&self, id: JobId) -> Option<JobInfo> {
        let st = self.shared.state.lock().ok()?;
        st.entries.iter().find(|e| e.id == id).map(info_of)
    }

    pub fn list(&self) -> Vec<JobInfo> {
        self.shared.state.lock().map(|st| st.entries.iter().map(info_of).collect()).unwrap_or_default()
    }

    /// Cancels a job: a queued one never starts, a running one stops and its output is removed.
    pub fn cancel(&self, id: JobId) {
        let finished = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(idx) = st.entries.iter().position(|e| e.id == id) else { return };
            match st.entries[idx].state {
                JobState::Queued => {
                    st.entries[idx].state = JobState::Cancelled;
                    st.queue.retain(|i| *i != idx);
                    true
                }
                JobState::Running => {
                    st.entries[idx].ctl.cancel.cancel();
                    false
                }
                _ => false,
            }
        };
        if finished {
            self.shared.emit(Event::Finished(id, JobState::Cancelled));
            self.shared.cv.notify_all();
        }
    }

    pub fn cancel_all(&self) {
        let ids: Vec<JobId> = self.list().into_iter().filter(|j| !j.state.is_finished()).map(|j| j.id).collect();
        for id in ids {
            self.cancel(id);
        }
    }

    /// Holds back the jobs that haven't started (running ones continue).
    pub fn pause(&self, paused: bool) {
        if let Ok(mut st) = self.shared.state.lock() {
            st.paused = paused;
        }
        self.shared.cv.notify_all();
    }

    /// Waits until nothing is queued or running.
    pub fn wait_idle(&self) {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while st.entries.iter().any(|e| !e.state.is_finished()) {
            st = self.shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The most jobs that were ever running at once (for tests and tuning).
    pub fn config(&self) -> BatchConfig {
        self.shared.config
    }
}

fn info_of(e: &Entry) -> JobInfo {
    let progress = matches!(e.state, JobState::Running).then(|| e.ctl.progress.snapshot());
    JobInfo { id: e.id, input: e.input.clone(), output: e.output.clone(), state: e.state.clone(), progress, cost: e.cost }
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.cancel_all();
        if let Ok(mut st) = self.shared.state.lock() {
            st.shutdown = true;
        }
        self.shared.cv.notify_all();
        if let Some(h) = self.scheduler.lock().ok().and_then(|mut g| g.take()) {
            let _ = h.join();
        }
    }
}

/// Starts queued jobs, in order, whenever the budget allows (the first job always may, so one
/// that is bigger than the whole budget still runs, alone).
fn schedule(shared: Arc<Shared>) {
    let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
    let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if st.shutdown && st.running == 0 {
            break;
        }
        let cfg = shared.config;
        let pick = if st.paused || st.shutdown {
            None
        } else {
            st.queue.iter().position(|&i| {
                let c = st.entries[i].cost;
                st.running == 0
                    || (st.running < cfg.max_jobs
                        && st.used.cpu + c.cpu <= cfg.cpu
                        && st.used.hw + c.hw <= cfg.hw_sessions
                        && st.used.memory_mb + c.memory_mb <= cfg.memory_mb)
            })
        };
        let Some(pos) = pick else {
            st = shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let Some(idx) = st.queue.remove(pos) else { continue };
        let cost = st.entries[idx].cost;
        st.running += 1;
        st.used = Cost { cpu: st.used.cpu + cost.cpu, hw: st.used.hw + cost.hw, memory_mb: st.used.memory_mb + cost.memory_mb };
        st.entries[idx].state = JobState::Running;
        let (id, input, output, job, ctl) = {
            let e = &st.entries[idx];
            (e.id, e.input.clone(), e.output.clone(), e.job.clone(), e.ctl.clone())
        };
        let s2 = shared.clone();
        shared.emit(Event::Started(id));
        workers.retain(|h| !h.is_finished());
        if let Ok(h) = std::thread::Builder::new().name(format!("ketkino-job-{}", id.0)).spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| transcode_with(&input, &output, &job, &ctl)));
            let state = match r {
                Ok(Ok(rep)) => JobState::Done(rep),
                Ok(Err(Error::Cancelled)) => JobState::Cancelled,
                Ok(Err(e)) => JobState::Failed(e.to_string()),
                Err(_) => JobState::Failed("the job panicked".into()),
            };
            {
                let mut st = s2.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(e) = st.entries.iter_mut().find(|e| e.id == id) {
                    e.state = state.clone();
                }
                st.running -= 1;
                st.used = Cost { cpu: st.used.cpu - cost.cpu, hw: st.used.hw - cost.hw, memory_mb: st.used.memory_mb - cost.memory_mb };
            }
            s2.emit(Event::Finished(id, state));
            s2.cv.notify_all();
        }) {
            workers.push(h);
        }
        // `emit` and the worker's own lock both need the state: let go while listeners run.
        drop(st);
        st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    }
    drop(st);
    for h in workers {
        let _ = h.join();
    }
}
