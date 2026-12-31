//! Stops a job before it takes the whole computer down.
//!
//! On 2026-12-31 a decoder bug kept every 4K picture it decoded. macOS ran out of room for
//! swapped memory within a minute, and the kernel panicked. Decoded pictures belong to the
//! kernel, so this process looked small (65 MB) throughout: what gives such a leak away is the
//! whole system's swap, which is what this watches.

use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const GB: f64 = (1u64 << 30) as f64;
const POLL: Duration = Duration::from_secs(1);
/// How long a job may take to stop before the process is ended.
const GRACE: Duration = Duration::from_secs(10);

/// Watches the system's memory until dropped.
pub(crate) struct MemoryGuard {
    tripped: Arc<OnceLock<String>>,
    /// Closed to end the thread.
    done: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl MemoryGuard {
    /// Does nothing where swap can't be read (anywhere but macOS).
    pub fn start() -> Self {
        let ram = sysctl("hw.memsize").and_then(|s| s.trim().parse().ok());
        // Not `exit`: it runs clean-up code, which can hang when memory is out.
        Self::with(ram, swap_used, POLL, GRACE, || std::process::abort())
    }

    fn with(
        ram: Option<u64>,
        swap: impl Fn() -> Option<u64> + Send + 'static,
        poll: Duration,
        grace: Duration,
        end_process: impl Fn() + Send + 'static,
    ) -> Self {
        let tripped = Arc::new(OnceLock::new());
        let mut guard = MemoryGuard {
            tripped: tripped.clone(),
            done: None,
            thread: None,
        };
        let (Some(ram), Some(before)) = (ram, swap()) else {
            return guard;
        };
        if before > ram / 2 {
            tracing::warn!(
                "{:.1} GB of memory is already swapped to disk: closing apps or restarting the \
                 computer will make this faster",
                before as f64 / GB
            );
        }
        let (done, wait) = mpsc::channel::<()>();
        let watch = move || {
            let mut since: Option<Instant> = None;
            while wait.recv_timeout(poll) == Err(mpsc::RecvTimeoutError::Timeout) {
                if let Some(t) = since {
                    if t.elapsed() >= grace {
                        tracing::error!("the job didn't stop: ending KDCP to protect the computer");
                        end_process();
                        return;
                    }
                } else if let Some(why) = swap().and_then(|now| problem(ram, before, now)) {
                    tracing::error!("{why}");
                    let _ = tripped.set(why);
                    since = Some(Instant::now());
                }
            }
        };
        let thread = std::thread::Builder::new().name("memory guard".into());
        guard.thread = thread.spawn(watch).ok();
        guard.done = Some(done);
        guard
    }

    /// Why the job has to stop, if it has to.
    pub fn tripped(&self) -> Option<&str> {
        self.tripped.get().map(String::as_str)
    }
}

impl Drop for MemoryGuard {
    fn drop(&mut self) {
        self.done = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A make needs up to about 4 GB, so it can push that much of other programs out. Half the
/// computer's memory more in swap than at the start is something running away. The kernel gave up
/// at about 42 GB on a 16 GB Mac.
fn problem(ram: u64, before: u64, now: u64) -> Option<String> {
    let grown = now.saturating_sub(before);
    (grown > ram / 2).then(|| {
        format!(
            "stopped because the computer is running out of memory: {:.1} GB more was swapped to \
             disk since this job started ({:.1} GB in all). Close other apps or restart the \
             computer, then try again",
            grown as f64 / GB,
            now as f64 / GB
        )
    })
}

fn sysctl(name: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok()
}

fn swap_used() -> Option<u64> {
    parse_swap(&sysctl("vm.swapusage")?)
}

/// `total = 7168.00M  used = 6628.75M  free = 539.25M  (encrypted)`, in bytes used.
fn parse_swap(s: &str) -> Option<u64> {
    let used = s.split("used = ").nth(1)?.split('M').next()?;
    let mb: f64 = used.parse().ok()?;
    Some((mb * (1u64 << 20) as f64) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    const RAM: u64 = 16 << 30;
    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn reads_swap() {
        let s = "total = 7168.00M  used = 6628.50M  free = 539.50M  (encrypted)\n";
        assert_eq!(parse_swap(s), Some(13257 << 19));
        assert_eq!(parse_swap("nonsense"), None);
        assert_eq!(swap_used().is_some(), cfg!(target_os = "macos"));
    }

    #[test]
    fn old_swap_is_fine_and_new_swap_is_not() {
        assert_eq!(problem(RAM, 10 << 30, 14 << 30), None);
        assert_eq!(problem(RAM, 10 << 30, 2 << 30), None);
        assert!(problem(RAM, 10 << 30, 19 << 30).is_some());
    }

    /// Swap that grows trips the guard; a job that then doesn't stop has its process ended.
    #[test]
    fn a_runaway_job_is_stopped_then_ended() {
        let swap = AtomicU64::new(0);
        let growing = move || Some(swap.fetch_add(1 << 30, Ordering::Relaxed));
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        let end = move || e.store(true, Ordering::Relaxed);
        let guard = MemoryGuard::with(Some(RAM), growing, MS, 200 * MS, end);
        let wait = |f: &dyn Fn() -> bool| {
            let t = Instant::now();
            while !f() && t.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(MS);
            }
            assert!(f());
        };
        wait(&|| guard.tripped().is_some());
        wait(&|| ended.load(Ordering::Relaxed));
    }

    #[test]
    fn a_job_that_stops_in_time_is_not_ended() {
        let swap = AtomicU64::new(0);
        let growing = move || Some(swap.fetch_add(9 << 30, Ordering::Relaxed));
        let guard = MemoryGuard::with(Some(RAM), growing, MS, 3600 * 1000 * MS, || panic!("ended"));
        while guard.tripped().is_none() {
            std::thread::sleep(MS);
        }
        drop(guard); // joins the thread
    }
}
