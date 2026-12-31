//! Sign language video (sound channel 15): finds the blocks around the playback position and
//! decodes them on a thread of its own, two seconds at a time and one block ahead.

use std::sync::{Arc, Condvar, Mutex};

use kdcp_media::sign_language as sl;

use crate::Composition;

/// One picture of the signer.
pub struct SignPicture {
    pub width: u32,
    pub height: u32,
    /// RGBA, 8 bits per channel.
    pub rgba: Vec<u8>,
}

/// Part of the timeline, in seconds: one decoded block, or a stretch without video.
struct Span {
    start: f64,
    end: f64,
    pictures: Vec<Arc<SignPicture>>,
}

#[derive(Default)]
struct State {
    /// Position wanted, in seconds.
    target: f64,
    spans: Vec<Span>,
    stop: bool,
}

type Shared = (Mutex<State>, Condvar);

/// The sign language video of a composition.
pub struct SignView {
    shared: Arc<Shared>,
    fps: f64,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SignView {
    /// `None` when the composition has no sign language video.
    pub fn new(comp: Arc<Composition>) -> Option<SignView> {
        comp.sign_language()?;
        let shared: Arc<Shared> = Arc::default();
        let (s, fps) = (shared.clone(), comp.fps as f64);
        let thread = std::thread::Builder::new()
            .name("kdcp-sign-language".into())
            .spawn(move || run(&comp, &s))
            .ok()?;
        Some(SignView {
            shared,
            fps,
            thread: Some(thread),
        })
    }

    /// The picture for composition frame `frame`: `None` where there is none, or while it is
    /// being decoded.
    pub fn picture(&self, frame: u64) -> Option<Arc<SignPicture>> {
        let t = time(frame, self.fps);
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if st.target != t {
            st.target = t;
            self.shared.1.notify_all();
        }
        let span = st.spans.iter().find(|s| s.start <= t && t < s.end)?;
        let n = ((t - span.start) * sl::FPS as f64) as usize;
        span.pictures.get(n).cloned()
    }

    /// Forget what was read (after new keys).
    pub fn reload(&self) {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.spans.clear();
        self.shared.1.notify_all();
    }
}

impl Drop for SignView {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        self.shared.1.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The middle of a frame, so rounding never lands on the picture before it.
fn time(frame: u64, fps: f64) -> f64 {
    (frame as f64 + 0.5) / fps
}

fn run(comp: &Composition, shared: &Shared) {
    let length = comp.frames as f64 / comp.fps as f64;
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if st.stop {
            return;
        }
        // The span at the position, then the one after it.
        let at = |t: f64| st.spans.iter().find(|s| s.start <= t && t < s.end);
        let missing = match at(st.target) {
            None => Some(st.target),
            Some(s) if s.end < length && at(s.end).is_none() => Some(s.end),
            Some(_) => None,
        };
        let Some(t) = missing else {
            st = shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(st);
        let span = {
            // Ends KDCP if this gets stuck eating memory. Slower growth stops the playback, and
            // with it the reading here.
            let _memory = kdcp_core::memory::MemoryGuard::watch();
            read(comp, t)
        };
        st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        // Keep the neighbours only: a block of pictures is about 60 MB.
        let target = st.target;
        st.spans
            .retain(|s| s.end > target - 1.0 && s.start < target + 4.0);
        st.spans.push(span);
    }
}

/// The span that covers time `t`.
fn read(comp: &Composition, t: f64) -> Span {
    let fps = comp.fps as f64;
    let bytes_per_second = comp.sample_rate as f64 * 3.0;
    let block = sl::BLOCK_SECONDS as f64;
    // A block that covers `t` starts at most one block length before it.
    let first = ((t - block).max(0.0) * fps) as u64;
    let last = (((t + block) * fps).ceil() as u64 + 1).min(comp.frames);
    let mut data = Vec::new();
    for f in first..last {
        match comp.data_channel(f, sl::CHANNEL) {
            Ok(b) => data.extend(b),
            // No key yet, or a damaged frame: nothing to show here.
            Err(_) => break,
        }
    }
    let origin = first as f64 / fps;
    let mut next = t + block;
    for b in sl::find_blocks(&data) {
        let start = origin + b.offset as f64 / bytes_per_second;
        let end = start + b.length as f64 / bytes_per_second;
        // A hair of tolerance: `t` may be exactly where a block starts.
        if start <= t + 1e-6 && t < end - 1e-6 {
            let pictures = sl::decode(b.webm).unwrap_or_else(|e| {
                tracing::warn!("sign language block at {start:.2} s: {e}");
                Vec::new()
            });
            return Span {
                start: start.min(t),
                end,
                pictures: pictures.iter().map(|p| Arc::new(rgba(p))).collect(),
            };
        }
        if start > t {
            next = next.min(start);
        }
    }
    Span {
        start: t,
        end: next,
        pictures: Vec::new(),
    }
}

fn rgba(p: &kdcp_image::Rgb16Image) -> SignPicture {
    SignPicture {
        width: p.width(),
        height: p.height(),
        rgba: p
            .data()
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255])
            .collect(),
    }
}
