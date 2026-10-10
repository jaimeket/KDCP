//! Watch folders: a folder whose new files become jobs.

use crate::batch::{Batch, JobId};
use crate::preset::Preset;
use ketkino_core::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

const MEDIA: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "mxf", "ts", "m2ts", "mts", "mpg", "mpeg", "vob", "wav", "aif", "aiff", "flac", "mp3", "ogg", "oga", "opus", "m4a",
    "264", "h264", "265", "hevc",
];

/// Files that appear in `dir` are queued with `preset`, once they have stopped growing (a copy
/// in progress is not a finished file). Each file is queued once per run.
pub struct WatchFolder {
    pub dir: PathBuf,
    pub output_dir: PathBuf,
    pub presets: Vec<Preset>,
    /// A file must keep its size and modification time for this long before it is taken.
    pub settle: Duration,
    seen: HashMap<PathBuf, (u64, SystemTime, SystemTime)>,
    queued: std::collections::HashSet<PathBuf>,
}

impl WatchFolder {
    pub fn new(dir: &Path, output_dir: &Path, presets: Vec<Preset>) -> Self {
        WatchFolder {
            dir: dir.to_path_buf(),
            output_dir: output_dir.to_path_buf(),
            presets,
            settle: Duration::from_secs(3),
            seen: HashMap::new(),
            queued: Default::default(),
        }
    }

    pub fn settle(mut self, d: Duration) -> Self {
        self.settle = d;
        self
    }

    /// Looks at the folder once; queues what has settled. Returns the jobs it added.
    pub fn poll(&mut self, batch: &Batch) -> Result<Vec<JobId>> {
        self.poll_at(batch, SystemTime::now())
    }

    /// Like [`poll`](Self::poll), with the clock given (for tests and for replaying a recorded folder).
    pub fn poll_at(&mut self, batch: &Batch, now: SystemTime) -> Result<Vec<JobId>> {
        let mut added = Vec::new();
        let mut present = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            let is_media = path.extension().and_then(|e| e.to_str()).is_some_and(|e| MEDIA.contains(&e.to_ascii_lowercase().as_str()));
            let hidden = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.'));
            if !path.is_file() || !is_media || hidden || self.queued.contains(&path) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            let sig = (meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            present.push(path.clone());
            match self.seen.get(&path) {
                Some((len, mtime, since)) if (*len, *mtime) == sig => {
                    if now.duration_since(*since).unwrap_or_default() >= self.settle && meta.len() > 0 {
                        self.queued.insert(path.clone());
                        let suffix_needed = self.presets.len() > 1;
                        for p in &self.presets {
                            let out = p.output_path(&path, &self.output_dir, suffix_needed.then_some(p.name.as_str()));
                            added.push(batch.add(&path, &out, p.job()?));
                        }
                    }
                }
                _ => {
                    self.seen.insert(path, (sig.0, sig.1, now));
                }
            }
        }
        self.seen.retain(|p, _| present.contains(p));
        Ok(added)
    }

    /// Polls on a thread every `interval` until the handle is stopped or dropped.
    pub fn spawn(mut self, batch: Arc<Batch>, interval: Duration) -> WatchHandle {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let handle = std::thread::Builder::new()
            .name("ketkino-watch".into())
            .spawn(move || {
                while !s.load(Ordering::Relaxed) {
                    if let Err(e) = self.poll(&batch) {
                        log::warn!("watch folder {}: {e}", self.dir.display());
                    }
                    let mut waited = Duration::ZERO;
                    while waited < interval && !s.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                        waited += Duration::from_millis(50);
                    }
                }
            })
            .ok();
        WatchHandle { stop, handle }
    }
}

pub struct WatchHandle {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl WatchHandle {
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}
