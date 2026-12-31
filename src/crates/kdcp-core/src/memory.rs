//! Stops a job, or playback, before it takes the whole computer down.
//!
//! On 2026-12-31 a decoder bug kept every 4K picture it decoded. macOS ran out of room for
//! swapped memory within a minute, and the kernel panicked. Decoded pictures belong to the
//! kernel, so this process looked small (65 MB) throughout: what gives such a leak away is the
//! whole system's swap, which is what this watches.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const GB: f64 = (1u64 << 30) as f64;
const POLL: Duration = Duration::from_secs(1);
/// How long a job may take to stop before the process is ended.
const GRACE: Duration = Duration::from_secs(10);
/// Playback has no end, so hours of other programs' swap must not add up against it.
const WINDOW: Duration = Duration::from_secs(5 * 60);

static ALARMS: AtomicU64 = AtomicU64::new(0);

/// How many guards have tripped in this process: when it grows, KDCP may be about to end itself,
/// so unsaved work should be copied somewhere safe.
pub fn alarms() -> u64 {
    ALARMS.load(Ordering::Relaxed)
}

/// Why a guard tripped, once it has. Outlives the guard.
pub type Alarm = Arc<OnceLock<String>>;

/// Watches the system's memory until dropped. Drop it only when the work has really stopped: a
/// guard that tripped and is still there after a while ends the process if swap keeps growing.
pub struct MemoryGuard {
    tripped: Alarm,
    /// Closed to end the thread.
    done: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl MemoryGuard {
    /// For a job with an end: counts from now. Does nothing where swap can't be read (anywhere
    /// but macOS).
    pub fn start() -> Self {
        Self::system(None)
    }

    /// For playback and previews: counts over the last few minutes.
    pub fn watch() -> Self {
        Self::system(Some(WINDOW))
    }

    fn system(window: Option<Duration>) -> Self {
        let ram = sysctl("hw.memsize").and_then(|s| s.trim().parse().ok());
        // Not `exit`: it runs clean-up code, which can hang when memory is out.
        let end = || std::process::abort();
        Self::with(ram, swap_used, window, POLL, GRACE, end)
    }

    /// For tests: a computer with 16 GB of memory whose swap is what `swap` says, in bytes. Never
    /// ends the process.
    #[doc(hidden)]
    pub fn simulated(swap: impl Fn() -> u64 + Send + 'static) -> Self {
        let (ram, poll) = (Some(16 << 30), Duration::from_millis(5));
        Self::with(ram, move || Some(swap()), None, poll, GRACE, || {})
    }

    fn with(
        ram: Option<u64>,
        swap: impl Fn() -> Option<u64> + Send + 'static,
        window: Option<Duration>,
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
            let mut lowest = Lowest::new(window, before);
            // When it tripped, and the swap used then.
            let mut since: Option<(Instant, u64)> = None;
            while wait.recv_timeout(poll) == Err(mpsc::RecvTimeoutError::Timeout) {
                if let Some((t, then)) = since {
                    // Stuck but not growing is no danger, and ending would lose unsaved work.
                    // Unreadable swap counts as growing.
                    if t.elapsed() >= grace && swap().is_none_or(|now| now > then) {
                        tracing::error!("it didn't stop: ending KDCP to protect the computer");
                        end_process();
                        return;
                    }
                } else if let Some(now) = swap() {
                    let before = lowest.update(Instant::now(), now);
                    if let Some(why) = problem(ram, before, now, window.is_some()) {
                        tracing::error!("{why}");
                        let _ = tripped.set(why);
                        ALARMS.fetch_add(1, Ordering::Relaxed);
                        since = Some((Instant::now(), now));
                    }
                }
            }
        };
        let thread = std::thread::Builder::new().name("memory guard".into());
        guard.thread = thread.spawn(watch).ok();
        guard.done = Some(done);
        guard
    }

    /// Why the work has to stop, if it has to.
    pub fn tripped(&self) -> Option<&str> {
        self.tripped.get().map(String::as_str)
    }

    pub fn alarm(&self) -> Alarm {
        self.tripped.clone()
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

/// The swap to compare with: the first reading, or the lowest within `window`.
struct Lowest {
    window: Option<Duration>,
    first: u64,
    /// Rising readings; the front is the lowest still inside the window.
    seen: VecDeque<(Instant, u64)>,
}

impl Lowest {
    fn new(window: Option<Duration>, first: u64) -> Self {
        let seen = VecDeque::from([(Instant::now(), first)]);
        Lowest {
            window,
            first,
            seen,
        }
    }

    fn update(&mut self, at: Instant, now: u64) -> u64 {
        let Some(window) = self.window else {
            return self.first;
        };
        while self.seen.back().is_some_and(|(_, s)| *s >= now) {
            self.seen.pop_back();
        }
        self.seen.push_back((at, now));
        while self.seen.len() > 1 && at.duration_since(self.seen[0].0) > window {
            self.seen.pop_front();
        }
        self.seen[0].1
    }
}

/// A make needs up to about 4 GB, so it can push that much of other programs out. Half the
/// computer's memory more in swap than at the start is something running away. The kernel gave up
/// at about 42 GB on a 16 GB Mac.
fn problem(ram: u64, before: u64, now: u64, recent: bool) -> Option<String> {
    let grown = now.saturating_sub(before);
    let when = if recent {
        "in the last few minutes"
    } else {
        "since this job started"
    };
    (grown > ram / 2).then(|| {
        format!(
            "stopped because the computer is running out of memory: {:.1} GB more was swapped to \
             disk {when} ({:.1} GB in all). Close other apps or restart the \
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
    use std::sync::atomic::AtomicBool;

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
        assert_eq!(problem(RAM, 10 << 30, 14 << 30, false), None);
        assert_eq!(problem(RAM, 10 << 30, 2 << 30, false), None);
        assert!(problem(RAM, 10 << 30, 19 << 30, false).is_some());
    }

    #[test]
    fn playback_compares_with_the_last_few_minutes() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut recent = Lowest::new(Some(Duration::from_secs(300)), 4);
        assert_eq!(recent.update(at(100), 6), 4);
        assert_eq!(recent.update(at(200), 5), 4);
        assert_eq!(recent.update(at(450), 9), 5);
        assert_eq!(recent.update(at(900), 12), 12);
        let mut job = Lowest::new(None, 4);
        assert_eq!(job.update(at(900), 12), 4);
    }

    /// Swap that grows trips the guard; a job that then doesn't stop has its process ended.
    #[test]
    fn a_runaway_job_is_stopped_then_ended() {
        let swap = AtomicU64::new(0);
        let growing = move || Some(swap.fetch_add(1 << 30, Ordering::Relaxed));
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        let end = move || e.store(true, Ordering::Relaxed);
        let guard = MemoryGuard::with(Some(RAM), growing, None, MS, 200 * MS, end);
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
        let grace = 3600 * 1000 * MS;
        let guard = MemoryGuard::with(Some(RAM), growing, None, MS, grace, || panic!("ended"));
        while guard.tripped().is_none() {
            std::thread::sleep(MS);
        }
        drop(guard); // joins the thread
    }

    #[test]
    fn stuck_work_that_no_longer_grows_is_not_ended() {
        let reads = AtomicU64::new(0);
        let jump = move || Some((reads.fetch_add(1, Ordering::Relaxed).min(1) * 9) << 30);
        let ended = Arc::new(AtomicBool::new(false));
        let e = ended.clone();
        let end = move || e.store(true, Ordering::Relaxed);
        let guard = MemoryGuard::with(Some(RAM), jump, None, MS, 5 * MS, end);
        while guard.tripped().is_none() {
            std::thread::sleep(MS);
        }
        std::thread::sleep(100 * MS);
        assert!(!ended.load(Ordering::Relaxed));
    }
}
