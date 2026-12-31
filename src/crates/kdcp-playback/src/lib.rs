//! DCP playback (plan §5.1, §7.4): reads, decrypts and decodes a composition and presents it
//! against an audio-driven clock.
//!
//! ```text
//! decode workers (N threads): MXF frame → decrypt → JPEG2000 (reduce) → XYZ→display RGBA
//!        → burn subtitles → ring of the next frames
//! audio thread: sound frames → downmix → resample → ring → device callback (the clock)
//! UI thread: Playback::tick() → clock → best decoded frame ≤ target
//! ```
//!
//! - The audio clock is master: video frames are chosen by the number of samples the device
//!   has consumed. With no audio device a null sink keeps the same logic running in real
//!   time.
//! - Frames that arrive late are skipped (counted as dropped). If decoding can't keep up, the
//!   resolution drops (JPEG2000 `reduce`): Full → Half → Quarter, automatically.

mod audio;
mod composition;
mod display;
pub mod qc;
mod sign;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use kdcp_core::Uuid;
use kdcp_core::memory::{Alarm, MemoryGuard};
use kdcp_j2k::{J2kDecoder, OpenJpeg};
use kdcp_subs::{Burner, Subtitles};

pub use audio::{AudioMode, downmix};
pub use composition::{Composition, CplInfo, list_cpls};
pub use display::{Display, DisplayConverter};
pub use sign::{SignPicture, SignView};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Open(String),
    #[error("frame {0} is out of range")]
    OutOfRange(u64),
    #[error("this composition is encrypted: a KDM with key {0} is needed")]
    NeedsKey(Uuid),
    #[error("frame {0}: {1}")]
    Read(u64, String),
    #[error("frame {0}: {1}")]
    Decode(u64, String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Decoding resolution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quality {
    /// Full until decoding falls behind, then half, then quarter.
    #[default]
    Auto,
    Full,
    Half,
    Quarter,
}

/// A decoded, display-ready picture.
pub struct Frame {
    pub index: u64,
    pub width: u32,
    pub height: u32,
    /// RGBA, 8 bits per channel.
    pub rgba: Vec<u8>,
    /// JPEG2000 resolution levels discarded (0 = full).
    pub reduce: u8,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub decoded: u64,
    pub dropped: u64,
    /// Current `reduce` (0 full, 1 half, 2 quarter).
    pub reduce: u8,
    /// Average decode time per frame, milliseconds.
    pub decode_ms: f64,
    /// How many frames behind the clock the displayed frame is.
    pub behind: u64,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub audio: AudioMode,
    pub display: Display,
    pub quality: Quality,
    /// Decode threads (default: cores − 1, at least 2).
    pub threads: Option<usize>,
    pub subtitles: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            audio: AudioMode::default(),
            display: Display::default(),
            quality: Quality::default(),
            threads: None,
            subtitles: true,
        }
    }
}

struct State {
    generation: u64,
    target: u64,
    ahead: u64,
    ring: BTreeMap<u64, Arc<Frame>>,
    inflight: BTreeSet<u64>,
    /// Frames that failed in this generation (not retried).
    failed: BTreeMap<u64, String>,
    reduce: u8,
    subs: Arc<Subtitles>,
    show_subs: bool,
    decoded: u64,
    decode_ms: f64,
}

struct Shared {
    comp: Arc<Composition>,
    converter: Mutex<Arc<DisplayConverter>>,
    state: Mutex<State>,
    wake: Condvar,
    stop: AtomicBool,
    /// Bumped to make the audio thread restart from `audio_base`.
    audio_generation: AtomicU64,
    audio_base: AtomicU64,
    audio_playing: AtomicBool,
}

pub struct Playback {
    shared: Arc<Shared>,
    audio: Option<audio::AudioOut>,
    /// The decoders. They end by themselves when the computer runs out of memory.
    workers: Vec<std::thread::JoinHandle<()>>,
    audio_thread: Option<std::thread::JoinHandle<()>>,
    /// Set when they did, until `play()` starts new ones.
    alarm: Alarm,
    guard: fn() -> MemoryGuard,
    quality: Quality,
    /// Clock: the frame at the last play/seek and when playing started.
    base_frame: u64,
    started: Option<Instant>,
    /// Set from `play()` until enough frames are decoded to start the clock.
    preroll: Option<Instant>,
    n_threads: usize,
    /// The next frame index we expect to show while playing (to count skipped frames).
    expected_next: u64,
    playing: bool,
    last_shown: Option<u64>,
    shown: Option<Arc<Frame>>,
    dropped: u64,
    /// When the display last fell more than two frames behind the clock without recovering.
    late_since: Option<Instant>,
    behind: u64,
}

impl Playback {
    pub fn new(comp: Arc<Composition>, opts: Options) -> Playback {
        Self::guarded(comp, opts, MemoryGuard::watch)
    }

    /// `new` with another memory guard, for tests.
    #[doc(hidden)]
    pub fn guarded(comp: Arc<Composition>, opts: Options, guard: fn() -> MemoryGuard) -> Playback {
        let audio = if comp.has_sound() {
            audio::AudioOut::open(opts.audio)
        } else {
            None
        };
        let reduce = match opts.quality {
            Quality::Auto | Quality::Full => 0,
            Quality::Half => 1,
            Quality::Quarter => 2,
        };
        let subs = if opts.subtitles {
            comp.subtitles()
        } else {
            Subtitles::default()
        };
        let shared = Arc::new(Shared {
            converter: Mutex::new(Arc::new(DisplayConverter::new(opts.display))),
            state: Mutex::new(State {
                generation: 0,
                target: 0,
                ahead: 0,
                ring: BTreeMap::new(),
                inflight: BTreeSet::new(),
                failed: BTreeMap::new(),
                reduce,
                subs: Arc::new(subs),
                show_subs: opts.subtitles,
                decoded: 0,
                decode_ms: 0.0,
            }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            audio_generation: AtomicU64::new(0),
            audio_base: AtomicU64::new(0),
            audio_playing: AtomicBool::new(false),
            comp,
        });
        let n = opts.threads.unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(2, |p| p.get().saturating_sub(1).max(2))
        });
        let (workers, alarm) = spawn_workers(&shared, n, guard);
        let audio_thread = audio.as_ref().map(|a| {
            let (s, ring) = (shared.clone(), a.ring.clone());
            std::thread::Builder::new()
                .name("kdcp-audio-feed".into())
                .spawn(move || audio_feed(&s, &ring))
                .expect("spawn audio feed")
        });
        Playback {
            shared,
            audio,
            workers,
            audio_thread,
            alarm,
            guard,
            quality: opts.quality,
            base_frame: 0,
            started: None,
            preroll: None,
            n_threads: n,
            expected_next: 0,
            playing: false,
            last_shown: None,
            shown: None,
            dropped: 0,
            late_since: None,
            behind: 0,
        }
    }

    pub fn composition(&self) -> &Arc<Composition> {
        &self.shared.comp
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// True if the audio clock is a real output device.
    pub fn has_audio_device(&self) -> bool {
        self.audio.as_ref().is_some_and(|a| a.is_device)
    }

    /// The current position in frames, from the audio clock (or the wall clock).
    pub fn position(&self) -> u64 {
        if !self.playing || self.preroll.is_some() {
            return self.base_frame;
        }
        let fps = self.shared.comp.fps as f64;
        let secs = match &self.audio {
            Some(a) => a.ring.consumed.load(Ordering::SeqCst) as f64 / a.ring.rate as f64,
            None => self.started.map_or(0.0, |t| t.elapsed().as_secs_f64()),
        };
        (self.base_frame + (secs * fps) as u64).min(self.shared.comp.frames.saturating_sub(1))
    }

    /// True after playback stopped itself because the computer was running out of memory.
    /// `play()` tries again.
    pub fn out_of_memory(&self) -> bool {
        self.alarm.get().is_some()
    }

    pub fn play(&mut self) {
        if self.playing {
            return;
        }
        if self.out_of_memory() {
            if !self.workers.iter().all(|w| w.is_finished()) {
                return; // still stopping
            }
            (self.workers, self.alarm) = spawn_workers(&self.shared, self.n_threads, self.guard);
        }
        if self.base_frame + 1 >= self.shared.comp.frames {
            self.base_frame = 0;
        }
        self.restart_clock(self.base_frame);
        self.playing = true;
        self.preroll = Some(Instant::now());
        self.expected_next = self.base_frame;
        self.started = None;
        self.late_since = None;
        self.set_ahead(10);
        // The audio feed pre-buffers now; the device and the clock start with the picture.
        self.shared.audio_playing.store(true, Ordering::SeqCst);
    }

    /// Starts the clock once the decode ring has a few frames (or after a timeout).
    fn finish_preroll(&mut self) {
        let Some(since) = self.preroll else { return };
        let ready = {
            let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let have = st.ring.range(st.target..).count() as u64;
            let remaining = self.shared.comp.frames.saturating_sub(st.target);
            have >= 8.min(remaining)
        };
        let audio_ready = self.audio.as_ref().is_none_or(|a| {
            a.ring.buffered() >= a.ring.rate as usize / 8
                || since.elapsed() > Duration::from_secs(1)
        });
        // Auto quality: if the measured decode time can't sustain the frame rate, go smaller
        // before the clock starts instead of stuttering for a second first.
        if ready && self.quality == Quality::Auto {
            let (decode_ms, reduce) = {
                let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                (st.decode_ms, st.reduce)
            };
            let capacity = self.n_threads as f64 * 1000.0 / decode_ms.max(1.0);
            if capacity < self.shared.comp.fps as f64 * 1.25 && reduce < 2 {
                self.set_reduce(reduce + 1);
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.decode_ms = 0.0; // measure the new size from scratch
                self.preroll = Some(Instant::now());
                return;
            }
        }
        if (ready && audio_ready) || since.elapsed() > Duration::from_secs(4) {
            self.preroll = None;
            self.started = Some(Instant::now());
            if let Some(a) = &self.audio {
                a.ring.consumed.store(0, Ordering::SeqCst);
                a.ring.playing.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn pause(&mut self) {
        if !self.playing {
            return;
        }
        let pos = self.position();
        self.playing = false;
        self.preroll = None;
        self.base_frame = pos;
        self.shared.audio_playing.store(false, Ordering::SeqCst);
        if let Some(a) = &self.audio {
            a.ring.playing.store(false, Ordering::SeqCst);
        }
        self.set_ahead(0);
        self.seek_decode(pos);
    }

    pub fn toggle(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn seek(&mut self, frame: u64) {
        let frame = frame.min(self.shared.comp.frames.saturating_sub(1));
        let was_playing = self.playing;
        if was_playing {
            self.pause();
        }
        self.base_frame = frame;
        self.seek_decode(frame);
        if was_playing {
            self.play();
        }
    }

    pub fn set_quality(&mut self, q: Quality) {
        self.quality = q;
        let reduce = match q {
            Quality::Auto | Quality::Full => 0,
            Quality::Half => 1,
            Quality::Quarter => 2,
        };
        self.set_reduce(reduce);
    }

    pub fn set_display(&self, d: Display) {
        *self
            .shared
            .converter
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Arc::new(DisplayConverter::new(d));
        self.invalidate();
    }

    pub fn set_subtitles(&self, on: bool) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .show_subs = on;
        self.invalidate();
    }

    /// Peak level per sound channel at the current position (for level meters).
    pub fn levels(&self) -> Option<Vec<f32>> {
        self.shared.comp.sound_levels(self.position())
    }

    /// Call after adding keys or external subtitles: reloads subtitles and retries failed
    /// frames.
    pub fn keys_changed(&self) {
        let subs = self.shared.comp.subtitles();
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subs = Arc::new(subs);
        self.invalidate();
    }

    pub fn stats(&self) -> Stats {
        let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        Stats {
            decoded: st.decoded,
            dropped: self.dropped,
            reduce: st.reduce,
            decode_ms: st.decode_ms,
            behind: self.behind,
        }
    }

    /// The first decode error in the current generation near the position, if any.
    pub fn error(&self) -> Option<String> {
        if let Some(why) = self.alarm.get() {
            return Some(why.clone());
        }
        let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.failed
            .get(&st.target)
            .cloned()
            .or_else(|| st.failed.values().next().cloned())
    }

    /// Updates the clock and returns a new frame to show, if there is one.
    pub fn tick(&mut self) -> Option<Arc<Frame>> {
        if self.out_of_memory() {
            self.pause();
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.ring.clear();
            return None;
        }
        self.finish_preroll();
        let pos = self.position();
        if self.playing && pos + 1 >= self.shared.comp.frames {
            self.pause();
            self.base_frame = self.shared.comp.frames.saturating_sub(1);
        }
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.target != pos {
            st.target = pos;
            // Forget frames older than one behind the target.
            let keep_from = pos.saturating_sub(1);
            st.ring = st.ring.split_off(&keep_from);
            self.shared.wake.notify_all();
        }
        let best = st.ring.range(..=pos).next_back().map(|(_, f)| f.clone());
        let reduce = st.reduce;
        drop(st);

        let mut fresh = None;
        if let Some(f) = best {
            self.behind = pos - f.index;
            if self.last_shown != Some(f.index) {
                if self.playing && self.preroll.is_none() && f.index > self.expected_next {
                    self.dropped += f.index - self.expected_next;
                }
                self.expected_next = self.expected_next.max(f.index + 1);
                self.last_shown = Some(f.index);
                self.shown = Some(f.clone());
                fresh = Some(f);
            }
        } else if self.playing {
            self.behind = pos - self.last_shown.unwrap_or(0).min(pos);
        }
        // Adaptive resolution: more than two frames behind for a full second while playing
        // (the first half second is the ring filling) → decode at a smaller size.
        if self.playing && self.quality == Quality::Auto {
            let warmed_up = self
                .started
                .is_some_and(|t| t.elapsed() > Duration::from_millis(300));
            if self.behind > 2 && warmed_up {
                let since = *self.late_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(1) && reduce < 2 {
                    self.set_reduce(reduce + 1);
                    self.late_since = None;
                }
            } else {
                self.late_since = None;
            }
        }
        fresh
    }

    /// The frame currently on screen.
    pub fn current(&self) -> Option<Arc<Frame>> {
        self.shown.clone()
    }

    fn set_ahead(&self, n: u64) {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ahead = n;
        drop(st);
        self.shared.wake.notify_all();
    }

    fn set_reduce(&self, reduce: u8) {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.reduce != reduce {
            st.reduce = reduce;
            st.generation += 1;
            st.ring.clear();
            st.failed.clear();
        }
        drop(st);
        self.shared.wake.notify_all();
    }

    /// Drops every decoded frame (settings changed) and decodes again.
    fn invalidate(&self) {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.generation += 1;
        st.ring.clear();
        st.failed.clear();
        drop(st);
        self.shared.wake.notify_all();
    }

    fn seek_decode(&mut self, frame: u64) {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.generation += 1;
        st.target = frame;
        st.ring.clear();
        st.failed.clear();
        drop(st);
        self.last_shown = None;
        self.shared.wake.notify_all();
    }

    fn restart_clock(&mut self, frame: u64) {
        self.base_frame = frame;
        if let Some(a) = &self.audio {
            a.ring.playing.store(false, Ordering::SeqCst);
            a.ring.reset();
        }
        self.shared.audio_base.store(frame, Ordering::SeqCst);
        self.shared.audio_generation.fetch_add(1, Ordering::SeqCst);
        self.seek_decode(frame);
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        for t in self.workers.drain(..).chain(self.audio_thread.take()) {
            let _ = t.join();
        }
    }
}

/// Starts `n` decoders that share a memory guard: it goes away with the last of them, so a
/// decoder that is stuck keeps it watching.
fn spawn_workers(
    shared: &Arc<Shared>,
    n: usize,
    guard: fn() -> MemoryGuard,
) -> (Vec<std::thread::JoinHandle<()>>, Alarm) {
    let memory = Arc::new(guard());
    let alarm = memory.alarm();
    let workers = (0..n)
        .map(|i| {
            let (s, m) = (shared.clone(), memory.clone());
            std::thread::Builder::new()
                .name(format!("kdcp-decode-{i}"))
                .spawn(move || worker(&s, &m))
                .expect("spawn decoder")
        })
        .collect();
    (workers, alarm)
}

fn worker(shared: &Shared, memory: &MemoryGuard) {
    let decoder = OpenJpeg;
    loop {
        // Pick the lowest frame in the window that nobody has.
        let (idx, generation, reduce, subs, show) = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if shared.stop.load(Ordering::SeqCst) || memory.tripped().is_some() {
                    return;
                }
                let end = (st.target + st.ahead).min(shared.comp.frames.saturating_sub(1));
                let next = (st.target..=end).find(|i| {
                    !st.ring.contains_key(i)
                        && !st.inflight.contains(i)
                        && !st.failed.contains_key(i)
                });
                if let Some(i) = next
                    && i < shared.comp.frames
                {
                    st.inflight.insert(i);
                    break (i, st.generation, st.reduce, st.subs.clone(), st.show_subs);
                }
                st = shared
                    .wake
                    .wait_timeout(st, Duration::from_millis(100))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        };
        let t0 = Instant::now();
        let result = decode_one(shared, &decoder, idx, reduce, &subs, show);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.inflight.remove(&idx);
        if st.generation == generation {
            match result {
                Ok(f) => {
                    st.decoded += 1;
                    st.decode_ms = if st.decode_ms == 0.0 {
                        ms
                    } else {
                        st.decode_ms * 0.9 + ms * 0.1
                    };
                    if idx + 1 >= st.target {
                        st.ring.insert(idx, Arc::new(f));
                    }
                }
                Err(e) => {
                    st.failed.insert(idx, e.to_string());
                }
            }
        }
        drop(st);
        shared.wake.notify_all();
    }
}

fn decode_one(
    shared: &Shared,
    decoder: &OpenJpeg,
    idx: u64,
    reduce: u8,
    subs: &Subtitles,
    show_subs: bool,
) -> Result<Frame> {
    let cs = shared.comp.picture_frame(idx)?;
    let xyz = decoder
        .decode(&cs, reduce)
        .map_err(|e| Error::Decode(idx, e.to_string()))?;
    let converter = shared
        .converter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut rgba = converter.convert(&xyz);
    let (w, h) = (xyz.width() as usize, xyz.height() as usize);
    if show_subs && !subs.entries.is_empty() {
        let t = idx as f64 / shared.comp.fps as f64;
        let active: Vec<_> = subs
            .entries
            .iter()
            .filter(|e| e.start <= t && t < e.end)
            .flat_map(|e| e.lines.iter().cloned())
            .collect();
        if !active.is_empty() {
            Burner::default().burn_rgba8(&mut rgba, w, h, &active);
        }
    }
    Ok(Frame {
        index: idx,
        width: w as u32,
        height: h as u32,
        rgba,
        reduce,
    })
}

/// Feeds the audio ring: sound frames from the clock's start position onward.
fn audio_feed(shared: &Shared, ring: &audio::Ring) {
    let comp = &shared.comp;
    let (dcp_ch, dcp_rate) = (comp.channels as usize, comp.sample_rate);
    let out_ch = ring.channels;
    let mut generation = u64::MAX;
    let mut next = 0u64;
    let mut resampler: Option<kdcp_audio::Resampler> = None;
    let target_buffer = ring.rate as usize / 2; // half a second
    while !shared.stop.load(Ordering::SeqCst) {
        let g = shared.audio_generation.load(Ordering::SeqCst);
        if g != generation {
            generation = g;
            next = shared.audio_base.load(Ordering::SeqCst);
            resampler = (dcp_rate != ring.rate)
                .then(|| kdcp_audio::Resampler::new(dcp_rate, ring.rate, out_ch).ok())
                .flatten();
        }
        if !shared.audio_playing.load(Ordering::SeqCst)
            || next >= comp.frames
            || ring.buffered() >= target_buffer
        {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }
        let samples = match comp.sound_frame(next) {
            Ok(Some(s)) => downmix(&s, dcp_ch.max(1), out_ch),
            Ok(None) => vec![0.0; (dcp_rate as u64 / comp.fps as u64) as usize * out_ch],
            Err(_) => vec![0.0; (dcp_rate as u64 / comp.fps as u64) as usize * out_ch],
        };
        let samples = match &mut resampler {
            Some(r) => r.push(&samples).unwrap_or_default(),
            None => samples,
        };
        let mut buf = ring.buf.lock().unwrap_or_else(|e| e.into_inner());
        // A seek or play may have happened while we were converting.
        if shared.audio_generation.load(Ordering::SeqCst) == generation {
            buf.extend(samples);
            next += 1;
        }
    }
}

/// Opens a DCP folder and lists its compositions.
pub fn open_dcp(dir: &std::path::Path) -> Result<kdcp_dcp::reader::Dcp> {
    match kdcp_dcp::reader::Dcp::open(dir) {
        Ok(d) if !d.cpls.is_empty() => Ok(d),
        // An IMF has the same asset map, but nothing a DCP player can use.
        _ if kdcp_imf::is_imf(dir) => Err(Error::Open(format!(
            "{} is an IMF package; the Player opens DCPs",
            dir.display()
        ))),
        other => other.map_err(|e| Error::Open(format!("{}: {e}", dir.display()))),
    }
}
