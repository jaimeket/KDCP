//! The in-process engine.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use kdcp_pipeline::{CancelToken, Progress};

use crate::runner::JobRunner;
use crate::{
    Command, CommandResult, EngineClient, EngineEvent, JobId, JobSpec, JobState, JobStatus,
};

/// Why a running job's cancel token was triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    Pause,
    Cancel,
    /// The app is quitting: comes back as paused (interrupted).
    Interrupt,
}

struct Entry {
    status: JobStatus,
    cancel: Option<CancelToken>,
    stop: Option<Stop>,
}

struct Inner {
    jobs: Vec<Entry>,
    next_id: JobId,
    subscribers: Vec<Sender<EngineEvent>>,
    running: usize,
    max_parallel: usize,
    jobs_file: Option<PathBuf>,
    shut_down: bool,
}

impl Inner {
    fn broadcast(&mut self, event: &EngineEvent) {
        self.subscribers.retain(|s| s.send(event.clone()).is_ok());
    }

    fn entry(&mut self, id: JobId) -> Option<&mut Entry> {
        self.jobs.iter_mut().find(|e| e.status.id == id)
    }

    fn changed(&mut self, id: JobId) {
        if let Some(status) = self
            .jobs
            .iter()
            .find(|e| e.status.id == id)
            .map(|e| e.status.clone())
        {
            self.broadcast(&EngineEvent::Job(status));
        }
        self.persist();
    }

    /// Saves the job list (without progress). Failures are logged, never fatal.
    fn persist(&self) {
        let Some(path) = &self.jobs_file else { return };
        let jobs: Vec<&JobStatus> = self.jobs.iter().map(|e| &e.status).collect();
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(
                &tmp,
                serde_json::to_vec_pretty(&jobs).map_err(std::io::Error::other)?,
            )?;
            std::fs::rename(&tmp, path)
        };
        if let Err(e) = write() {
            tracing::warn!("could not save {}: {e}", path.display());
        }
    }
}

/// The engine running jobs on background threads in this process.
pub struct LocalEngine {
    inner: Arc<Mutex<Inner>>,
    runner: Arc<dyn JobRunner>,
    wake: Sender<()>,
}

impl LocalEngine {
    /// Starts the engine. `jobs_file` (usually `<config>/jobs.json`) is loaded and kept up to
    /// date; unfinished jobs from last time come back paused. `None` keeps nothing on disk.
    pub fn new(
        runner: Arc<dyn JobRunner>,
        jobs_file: Option<PathBuf>,
        max_parallel: usize,
    ) -> Self {
        let mut jobs: Vec<Entry> = Vec::new();
        if let Some(path) = &jobs_file
            && let Ok(text) = std::fs::read_to_string(path)
        {
            match serde_json::from_str::<Vec<JobStatus>>(&text) {
                Ok(saved) => {
                    jobs = saved
                        .into_iter()
                        .map(|mut s| {
                            if matches!(s.state, JobState::Queued | JobState::Running) {
                                s.state = JobState::Paused { interrupted: true };
                            }
                            Entry {
                                status: s,
                                cancel: None,
                                stop: None,
                            }
                        })
                        .collect();
                }
                Err(e) => tracing::warn!("ignoring unreadable {}: {e}", path.display()),
            }
        }
        let next_id = jobs.iter().map(|e| e.status.id).max().unwrap_or(0) + 1;
        let inner = Arc::new(Mutex::new(Inner {
            jobs,
            next_id,
            subscribers: Vec::new(),
            running: 0,
            max_parallel: max_parallel.max(1),
            jobs_file,
            shut_down: false,
        }));
        let (wake, wake_rx) = unbounded::<()>();
        {
            let (inner, runner, wake) = (inner.clone(), runner.clone(), wake.clone());
            std::thread::Builder::new()
                .name("kdcp-scheduler".into())
                .spawn(move || scheduler(&inner, &runner, &wake, &wake_rx))
                .expect("spawn scheduler");
        }
        LocalEngine {
            inner,
            runner,
            wake,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stop(&self, id: JobId, how: Stop) {
        let mut g = self.lock();
        let Some(e) = g.entry(id) else { return };
        match (&e.status.state, &e.cancel) {
            (JobState::Running, Some(c)) => {
                e.stop = Some(how);
                c.cancel();
            }
            (JobState::Queued | JobState::Paused { .. }, _) => {
                e.status.state = match how {
                    Stop::Cancel => JobState::Cancelled,
                    Stop::Pause => JobState::Paused { interrupted: false },
                    Stop::Interrupt => JobState::Paused { interrupted: true },
                };
                g.changed(id);
            }
            _ => {}
        }
        drop(g);
        let _ = self.wake.send(());
    }

    /// Stops running jobs so they come back paused next time (call when the app quits).
    /// Waits up to `wait` for them to stop.
    pub fn shutdown(&self, wait: Duration) {
        let running: Vec<JobId> = {
            let mut g = self.lock();
            g.shut_down = true;
            g.jobs
                .iter()
                .filter(|e| e.status.state == JobState::Running)
                .map(|e| e.status.id)
                .collect()
        };
        for id in running {
            self.stop(id, Stop::Interrupt);
        }
        let deadline = Instant::now() + wait;
        while self.lock().running > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Anything still running is recorded as interrupted.
        let mut g = self.lock();
        for e in &mut g.jobs {
            if e.status.state == JobState::Running {
                e.status.state = JobState::Paused { interrupted: true };
            }
        }
        g.persist();
    }

    /// True while any job is queued or running.
    pub fn busy(&self) -> bool {
        self.lock()
            .jobs
            .iter()
            .any(|e| matches!(e.status.state, JobState::Queued | JobState::Running))
    }
}

impl Drop for LocalEngine {
    fn drop(&mut self) {
        self.shutdown(Duration::from_secs(2));
    }
}

fn scheduler(
    inner: &Arc<Mutex<Inner>>,
    runner: &Arc<dyn JobRunner>,
    wake: &Sender<()>,
    wake_rx: &Receiver<()>,
) {
    loop {
        let _ = wake_rx.recv_timeout(Duration::from_millis(500));
        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.shut_down {
            return;
        }
        while g.running < g.max_parallel {
            let Some(e) = g
                .jobs
                .iter_mut()
                .find(|e| e.status.state == JobState::Queued)
            else {
                break;
            };
            let cancel = CancelToken::new();
            e.status.state = JobState::Running;
            e.status.progress = None;
            e.cancel = Some(cancel.clone());
            e.stop = None;
            let (id, spec) = (e.status.id, e.status.spec.clone());
            g.running += 1;
            g.changed(id);
            let (inner, runner, wake) = (inner.clone(), runner.clone(), wake.clone());
            std::thread::Builder::new()
                .name(format!("kdcp-job-{id}"))
                .spawn(move || run_job(&inner, &runner, &wake, id, &spec, &cancel))
                .expect("spawn job");
        }
    }
}

fn run_job(
    inner: &Arc<Mutex<Inner>>,
    runner: &Arc<dyn JobRunner>,
    wake: &Sender<()>,
    id: JobId,
    spec: &JobSpec,
    cancel: &CancelToken,
) {
    let last = Mutex::new(Instant::now() - Duration::from_secs(1));
    let progress = |p: Progress| {
        let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
        let finished_stage = p.done >= p.total;
        if l.elapsed() < Duration::from_millis(100) && !finished_stage {
            return;
        }
        *l = Instant::now();
        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.entry(id) {
            e.status.progress = Some(p);
            let status = e.status.clone();
            g.broadcast(&EngineEvent::Job(status));
        }
    };
    let result = runner.run(spec, cancel, &progress);
    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
    g.running = g.running.saturating_sub(1);
    if let Some(e) = g.entry(id) {
        e.status.state = match e.stop {
            Some(Stop::Pause) => JobState::Paused { interrupted: false },
            Some(Stop::Interrupt) => JobState::Paused { interrupted: true },
            Some(Stop::Cancel) => JobState::Cancelled,
            None => result,
        };
        e.cancel = None;
        e.stop = None;
        if let JobState::Failed { error } = &e.status.state {
            let line = format!("{}: {error}", e.status.spec.title());
            g.broadcast(&EngineEvent::Log(line));
        }
    }
    g.changed(id);
    drop(g);
    let _ = wake.send(());
}

impl EngineClient for LocalEngine {
    fn submit(&self, spec: JobSpec) -> JobId {
        let mut g = self.lock();
        let id = g.next_id;
        g.next_id += 1;
        g.jobs.push(Entry {
            status: JobStatus {
                id,
                spec,
                state: JobState::Queued,
                progress: None,
            },
            cancel: None,
            stop: None,
        });
        g.changed(id);
        drop(g);
        let _ = self.wake.send(());
        id
    }

    fn cancel(&self, id: JobId) {
        self.stop(id, Stop::Cancel);
    }

    fn pause(&self, id: JobId) {
        self.stop(id, Stop::Pause);
    }

    fn resume(&self, id: JobId) {
        let mut g = self.lock();
        if let Some(e) = g.entry(id)
            && matches!(
                e.status.state,
                JobState::Paused { .. } | JobState::Failed { .. } | JobState::Cancelled
            )
        {
            e.status.state = JobState::Queued;
            e.status.progress = None;
            g.changed(id);
        }
        drop(g);
        let _ = self.wake.send(());
    }

    fn remove(&self, id: JobId) {
        let mut g = self.lock();
        let removable = g
            .jobs
            .iter()
            .any(|e| e.status.id == id && e.status.state != JobState::Running);
        if removable {
            g.jobs.retain(|e| e.status.id != id);
            g.broadcast(&EngineEvent::Removed(id));
            g.persist();
        }
    }

    fn move_to(&self, id: JobId, index: usize) {
        let mut g = self.lock();
        if let Some(from) = g.jobs.iter().position(|e| e.status.id == id) {
            let e = g.jobs.remove(from);
            let to = index.min(g.jobs.len());
            g.jobs.insert(to, e);
            let all: Vec<JobStatus> = g.jobs.iter().map(|e| e.status.clone()).collect();
            for s in all {
                g.broadcast(&EngineEvent::Job(s));
            }
            g.persist();
        }
    }

    fn jobs(&self) -> Vec<JobStatus> {
        self.lock().jobs.iter().map(|e| e.status.clone()).collect()
    }

    fn subscribe(&self) -> Receiver<EngineEvent> {
        let (tx, rx) = unbounded();
        self.lock().subscribers.push(tx);
        rx
    }

    fn command(&self, cmd: Command) -> anyhow::Result<CommandResult> {
        self.runner.command(&cmd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts to `steps` in 10 ms steps, reporting progress; stops when cancelled.
    struct Fake {
        steps: u64,
        concurrent: AtomicUsize,
        max_seen: AtomicUsize,
    }

    impl JobRunner for Fake {
        fn run(
            &self,
            _: &JobSpec,
            cancel: &CancelToken,
            progress: &(dyn Fn(Progress) + Sync),
        ) -> JobState {
            let now = self.concurrent.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_seen.fetch_max(now, Ordering::SeqCst);
            for i in 0..self.steps {
                if cancel.is_cancelled() {
                    self.concurrent.fetch_sub(1, Ordering::SeqCst);
                    return JobState::Failed {
                        error: "cancelled".into(),
                    };
                }
                std::thread::sleep(Duration::from_millis(10));
                progress(Progress {
                    stage: crate::Stage::Video,
                    done: i + 1,
                    total: self.steps,
                    fps: None,
                });
            }
            self.concurrent.fetch_sub(1, Ordering::SeqCst);
            JobState::Done {
                output: None,
                summary: "ok".into(),
            }
        }

        fn command(&self, _: &Command) -> anyhow::Result<CommandResult> {
            anyhow::bail!("not in tests")
        }
    }

    fn fake(steps: u64) -> Arc<Fake> {
        Arc::new(Fake {
            steps,
            concurrent: AtomicUsize::new(0),
            max_seen: AtomicUsize::new(0),
        })
    }

    fn spec(n: u32) -> JobSpec {
        JobSpec::MakeDcp {
            project: PathBuf::from(format!("/p{n}")),
            output: None,
            overwrite: false,
        }
    }

    fn wait_until(engine: &LocalEngine, what: impl Fn(&[JobStatus]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !what(&engine.jobs()) {
            assert!(Instant::now() < deadline, "timed out: {:#?}", engine.jobs());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn runs_one_at_a_time_in_order_with_events() {
        let runner = fake(5);
        let engine = LocalEngine::new(runner.clone(), None, 1);
        let events = engine.subscribe();
        let ids: Vec<JobId> = (0..3).map(|n| engine.submit(spec(n))).collect();
        wait_until(&engine, |j| j.iter().all(|s| s.state.is_finished()));
        assert_eq!(runner.max_seen.load(Ordering::SeqCst), 1);
        let progressed = events
            .try_iter()
            .filter(|e| matches!(e, EngineEvent::Job(s) if s.progress.is_some()))
            .count();
        assert!(progressed >= 3, "progress events: {progressed}");
        assert_eq!(engine.jobs().iter().map(|s| s.id).collect::<Vec<_>>(), ids);
    }

    #[test]
    fn parallel_limit_is_respected() {
        let runner = fake(10);
        let engine = LocalEngine::new(runner.clone(), None, 2);
        for n in 0..4 {
            engine.submit(spec(n));
        }
        wait_until(&engine, |j| j.iter().all(|s| s.state.is_finished()));
        assert_eq!(runner.max_seen.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn pause_resume_cancel() {
        let engine = LocalEngine::new(fake(200), None, 1);
        let a = engine.submit(spec(1));
        let b = engine.submit(spec(2));
        wait_until(&engine, |j| j[0].state == JobState::Running);
        engine.pause(a);
        wait_until(&engine, |j| {
            j[0].state == JobState::Paused { interrupted: false }
        });
        // With a paused, b runs next; cancel it.
        wait_until(&engine, |j| j[1].state == JobState::Running);
        engine.cancel(b);
        wait_until(&engine, |j| j[1].state == JobState::Cancelled);
        engine.move_to(b, 0);
        assert_eq!(engine.jobs()[0].id, b);
        engine.remove(b);
        assert_eq!(engine.jobs().len(), 1);
        engine.resume(a);
        wait_until(&engine, |j| j[0].state == JobState::Running);
        engine.cancel(a);
        wait_until(&engine, |j| j[0].state == JobState::Cancelled);
    }

    #[test]
    fn unfinished_jobs_come_back_paused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs.json");
        {
            let engine = LocalEngine::new(fake(1000), Some(file.clone()), 1);
            engine.submit(spec(1));
            engine.submit(spec(2));
            wait_until(&engine, |j| j[0].state == JobState::Running);
            engine.shutdown(Duration::from_secs(5));
        }
        let engine = LocalEngine::new(fake(1), Some(file), 1);
        let jobs = engine.jobs();
        assert_eq!(jobs.len(), 2);
        assert!(
            jobs.iter()
                .all(|j| j.state == JobState::Paused { interrupted: true }),
            "{jobs:#?}"
        );
        // Nothing starts by itself.
        std::thread::sleep(Duration::from_millis(100));
        assert!(!engine.busy());
        let next = engine.submit(spec(3));
        assert!(next > jobs[1].id, "ids continue after the saved ones");
    }
}
