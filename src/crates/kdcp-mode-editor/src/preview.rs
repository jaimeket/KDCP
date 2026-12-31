//! The preview monitor: the processed frame (crop, fit, container, fades, burned subtitles)
//! from `kdcp_pipeline::preview`, the same code that makes the DCP, so preview equals output.
//!
//! Frames are made on a worker thread; only the latest request is served, so scrubbing and
//! playback never queue up work. Playback advances by wall-clock time and drops frames when
//! decoding can't keep up. If the computer runs out of memory the preview stops, frees its
//! decoders, and waits to be asked again.

use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use egui::{Color32, ColorImage, RichText, Sense, Stroke, TextureHandle, TextureOptions, vec2};
use kdcp_core::memory::MemoryGuard;
use kdcp_project::Film;
use kdcp_ui::Tokens;

/// Widest preview image sent to the GPU (the DCP itself is unaffected).
const PREVIEW_W: u32 = 1280;
/// How long after the last frame the memory guard keeps watching.
const IDLE: Duration = Duration::from_secs(2);

struct Request {
    generation: u64,
    film: Option<Film>,
    frame: u64,
}

struct Reply {
    generation: u64,
    frame: u64,
    image: Result<ColorImage, String>,
    /// The computer ran out of memory: `image` says so.
    stopped: bool,
}

pub struct Preview {
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    generation: u64,
    sent_film: Option<Film>,
    pending: Option<(u64, u64)>,
    texture: Option<TextureHandle>,
    shown: Option<u64>,
    error: Option<String>,
    /// Stopped for lack of memory: asks for nothing until told to try again.
    stopped: bool,
    pub position: u64,
    pub playing: bool,
    play_start: Option<(Instant, u64)>,
    pub overlays: bool,
}

impl Default for Preview {
    fn default() -> Self {
        let (tx, req_rx) = unbounded::<Request>();
        let (reply_tx, rx) = unbounded::<Reply>();
        std::thread::Builder::new()
            .name("kdcp-preview".into())
            .spawn(move || worker(&req_rx, &reply_tx, MemoryGuard::watch))
            .expect("spawn preview worker");
        Preview {
            tx,
            rx,
            generation: 0,
            sent_film: None,
            pending: None,
            texture: None,
            shown: None,
            error: None,
            stopped: false,
            position: 0,
            playing: false,
            play_start: None,
            overlays: true,
        }
    }
}

fn worker(rx: &Receiver<Request>, tx: &Sender<Reply>, guard: impl Fn() -> MemoryGuard) {
    let mut film: Option<Film> = None;
    let mut previewer: Option<kdcp_pipeline::preview::Previewer> = None;
    // Watches while frames are being made.
    let mut memory: Option<MemoryGuard> = None;
    loop {
        let next = match &memory {
            Some(_) => rx.recv_timeout(IDLE),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let mut req = match next {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                memory = None;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Latest wins, but keep any film update from skipped requests.
        let mut changed = req.film.is_some();
        film = req.film.take().or(film);
        for newer in rx.try_iter() {
            if newer.film.is_some() {
                film = newer.film.clone();
                changed = true;
            }
            req = newer;
        }
        let Some(f) = &film else { continue };
        let watching = memory.get_or_insert_with(&guard);
        let p = previewer.get_or_insert_with(|| {
            changed = false;
            kdcp_pipeline::preview::Previewer::new_scaled(f, PREVIEW_W)
        });
        if changed {
            p.update(f);
        }
        let mut image = p
            .frame(req.frame)
            .map(|rgb| to_colour_image(&rgb))
            .map_err(|e| format!("{e:#}"));
        let why = watching.tripped().map(str::to_owned);
        let stopped = why.is_some();
        if let Some(why) = why {
            image = Err(why);
        }
        if tx
            .send(Reply {
                generation: req.generation,
                frame: req.frame,
                image,
                stopped,
            })
            .is_err()
        {
            return;
        }
        if stopped {
            // The decoders first: the guard must still be there if they don't let go.
            previewer = None;
            memory = None;
        }
    }
}

/// Box-downscales the R'G'B' frame to at most [`PREVIEW_W`] wide for display.
fn to_colour_image(rgb: &kdcp_image::RgbF32Image) -> ColorImage {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let step = (w as u32).div_ceil(PREVIEW_W).max(1) as usize;
    let (ow, oh) = (w / step, h / step);
    let data = rgb.data();
    let mut pixels = Vec::with_capacity(ow * oh);
    for y in 0..oh {
        for x in 0..ow {
            let mut acc = [0f32; 3];
            for dy in 0..step {
                let row = (y * step + dy) * w;
                for dx in 0..step {
                    let i = (row + x * step + dx) * 3;
                    acc[0] += data[i];
                    acc[1] += data[i + 1];
                    acc[2] += data[i + 2];
                }
            }
            let n = (step * step) as f32;
            let c = |v: f32| ((v / n).clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels.push(Color32::from_rgb(c(acc[0]), c(acc[1]), c(acc[2])));
        }
    }
    ColorImage {
        size: [ow, oh],
        source_size: vec2(ow as f32, oh as f32),
        pixels,
    }
}

impl Preview {
    /// Asks for the frame at `position` if it isn't on screen or on its way; sends the film
    /// along when it changed.
    fn request(&mut self, film: &Film) {
        let film_changed = self.sent_film.as_ref() != Some(film);
        if film_changed {
            self.generation += 1;
        }
        let want = (self.generation, self.position);
        if !film_changed
            && (self.pending == Some(want)
                || (self.pending.is_none() && self.shown == Some(self.position)))
        {
            return;
        }
        if self.pending.is_some() && !film_changed && self.playing {
            return; // one in flight at a time while playing; the next tick asks again
        }
        let _ = self.tx.send(Request {
            generation: self.generation,
            film: film_changed.then(|| film.clone()),
            frame: self.position,
        });
        if film_changed {
            self.sent_film = Some(film.clone());
        }
        self.pending = Some(want);
    }

    fn receive(&mut self, ctx: &egui::Context) {
        for reply in self.rx.try_iter() {
            if Some((reply.generation, reply.frame)) == self.pending {
                self.pending = None;
            }
            if reply.stopped {
                self.stopped = true;
                self.playing = false;
                self.pending = None;
                self.error = reply.image.err();
                continue;
            }
            if reply.generation != self.generation {
                continue;
            }
            match reply.image {
                Ok(img) => {
                    match &mut self.texture {
                        Some(t) => t.set(img, TextureOptions::LINEAR),
                        None => {
                            self.texture =
                                Some(ctx.load_texture("kdcp-preview", img, TextureOptions::LINEAR))
                        }
                    }
                    self.shown = Some(reply.frame);
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
    }

    /// Makes frames again after the preview stopped for lack of memory.
    fn try_again(&mut self) {
        if self.stopped {
            self.stopped = false;
            self.error = None;
            self.shown = None;
        }
    }

    pub fn toggle_play(&mut self) {
        self.try_again();
        self.playing = !self.playing;
        self.play_start = None;
    }

    /// Draws the monitor. `fit` is the placement of the selected content (for its outline).
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        t: &Tokens,
        film: &Film,
        length: u64,
        source_rect: Option<egui::Rect>,
    ) {
        self.receive(ui.ctx());
        let fps = film.frame_rate().fps() as u64;
        if self.playing {
            let (start, from) = *self
                .play_start
                .get_or_insert((Instant::now(), self.position));
            let pos = from + (start.elapsed().as_secs_f64() * fps as f64) as u64;
            if pos + 1 >= length {
                self.position = length.saturating_sub(1);
                self.playing = false;
            } else {
                self.position = pos;
            }
            ui.ctx().request_repaint();
        }
        self.position = self.position.min(length.saturating_sub(1));
        if length > 0 && !self.stopped {
            self.request(film);
        }
        if self.pending.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(15));
        }

        let (cw, ch) = film.container_size();
        let transport_h = 36.0;
        let avail = ui.available_size() - vec2(0.0, transport_h);
        let scale = (avail.x / cw as f32).min(avail.y / ch as f32).max(0.01);
        let size = vec2(cw as f32 * scale, ch as f32 * scale);
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), avail.y), Sense::hover());
        ui.painter().rect_filled(area, 0.0, t.app_bg);
        let pic = egui::Rect::from_center_size(area.center(), size);
        ui.painter().rect_filled(pic, 0.0, Color32::BLACK);
        if let Some(tex) = &self.texture {
            ui.painter().image(
                tex.id(),
                pic,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        if length == 0 {
            ui.painter().text(
                pic.center(),
                egui::Align2::CENTER_CENTER,
                "Add content to see a preview",
                egui::FontId::proportional(14.0),
                t.text_faint,
            );
        }
        if self.stopped {
            let e = self.error.clone().unwrap_or_default();
            kdcp_ui::widgets::message_over(ui, pic, e, 14.0, t.danger);
        } else if let Some(e) = &self.error {
            ui.painter().text(
                pic.left_top() + vec2(8.0, 8.0),
                egui::Align2::LEFT_TOP,
                e,
                egui::FontId::proportional(12.0),
                t.danger,
            );
        }
        if self.overlays {
            let p = ui.painter();
            p.rect_stroke(
                pic,
                0.0,
                Stroke::new(1.0, t.accent),
                egui::StrokeKind::Outside,
            );
            // Safe areas: action 95%, title 90% (dashed look via thin faint lines).
            for (frac, alpha) in [(0.95, 90), (0.90, 60)] {
                let r = egui::Rect::from_center_size(pic.center(), pic.size() * frac);
                p.rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.0, Color32::from_white_alpha(alpha)),
                    egui::StrokeKind::Inside,
                );
            }
            if let Some(src) = source_rect {
                let r = egui::Rect::from_min_max(
                    pic.min + src.min.to_vec2() * scale,
                    pic.min + src.max.to_vec2() * scale,
                );
                p.rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.5, t.warning),
                    egui::StrokeKind::Middle,
                );
            }
        }

        // Transport.
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            if ui.button("⏮").on_hover_text("Start").clicked() {
                self.position = 0;
            }
            if ui.button("◀").on_hover_text("Previous frame (←)").clicked() {
                self.position = self.position.saturating_sub(1);
            }
            let play = if self.playing { "⏸" } else { "▶" };
            if ui
                .button(play)
                .on_hover_text("Play/pause (space)")
                .clicked()
            {
                self.toggle_play();
            }
            if ui.button("▶|").on_hover_text("Next frame (→)").clicked() {
                self.position += 1;
            }
            if self.stopped && ui.button("Try again").clicked() {
                self.try_again();
            }
            ui.add_space(8.0);
            let rate = film.frame_rate();
            if kdcp_ui::widgets::timecode_field(ui, t, &mut self.position, rate).changed() {
                self.playing = false;
            }
            ui.label(
                RichText::new(format!(
                    "/ {}",
                    kdcp_core::Timecode::from_dcp_time(
                        kdcp_core::DcpTime::from_frames(length as i64),
                        rate
                    )
                ))
                .monospace()
                .color(t.text_dim),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.checkbox(&mut self.overlays, "Overlays");
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn ask(tx: &Sender<Request>, rx: &Receiver<Reply>, film: Option<Film>, frame: u64) -> Reply {
        let _ = tx.send(Request {
            generation: 1,
            film,
            frame,
        });
        rx.recv_timeout(Duration::from_secs(20)).unwrap()
    }

    /// The first guard sees swap run away, the next ones don't: the preview stops, then works
    /// again without being sent the film again.
    #[test]
    fn stops_when_memory_runs_out_and_can_try_again() {
        let (tx, req_rx) = unbounded();
        let (reply_tx, rx) = unbounded();
        let guards = AtomicU64::new(0);
        let guard = move || {
            let first = guards.fetch_add(1, Ordering::Relaxed) == 0;
            let reads = AtomicU64::new(0);
            let g = MemoryGuard::simulated(move || {
                let n = reads.fetch_add(1, Ordering::Relaxed);
                if first { n * (9 << 30) } else { 0 }
            });
            while first && g.tripped().is_none() {
                std::thread::sleep(Duration::from_millis(1));
            }
            g
        };
        let thread = std::thread::spawn(move || worker(&req_rx, &reply_tx, guard));
        let r = ask(&tx, &rx, Some(Film::new("Memory")), 0);
        assert!(r.stopped);
        assert!(r.image.unwrap_err().contains("running out of memory"));
        let r = ask(&tx, &rx, None, 1);
        assert!(!r.stopped);
        assert!(r.image.is_ok());
        drop(tx);
        thread.join().unwrap();
    }
}
