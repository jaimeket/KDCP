//! The preview monitor: the processed frame (crop, fit, container, fades, burned subtitles)
//! from `kdcp_pipeline::preview`, the same code that makes the DCP, so preview equals output.
//!
//! Frames are made on a worker thread; only the latest request is served, so scrubbing and
//! playback never queue up work. Playback advances by wall-clock time and drops frames when
//! decoding can't keep up.

use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::{Color32, ColorImage, RichText, Sense, Stroke, TextureHandle, TextureOptions, vec2};
use kdcp_project::Film;
use kdcp_ui::Tokens;

/// Widest preview image sent to the GPU (the DCP itself is unaffected).
const PREVIEW_W: u32 = 1280;

struct Request {
    generation: u64,
    film: Option<Film>,
    frame: u64,
}

struct Reply {
    generation: u64,
    frame: u64,
    image: Result<ColorImage, String>,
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
            .spawn(move || worker(&req_rx, &reply_tx))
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
            position: 0,
            playing: false,
            play_start: None,
            overlays: true,
        }
    }
}

fn worker(rx: &Receiver<Request>, tx: &Sender<Reply>) {
    let mut previewer: Option<kdcp_pipeline::preview::Previewer> = None;
    while let Ok(mut req) = rx.recv() {
        // Latest wins, but keep any film update from skipped requests.
        let mut film = req.film.take();
        for newer in rx.try_iter() {
            if newer.film.is_some() {
                film = newer.film.clone();
            }
            req = newer;
        }
        if let Some(f) = film {
            match &mut previewer {
                Some(p) => p.update(&f),
                None => {
                    previewer = Some(kdcp_pipeline::preview::Previewer::new_scaled(&f, PREVIEW_W))
                }
            }
        }
        let Some(p) = &mut previewer else { continue };
        let image = p
            .frame(req.frame)
            .map(|rgb| to_colour_image(&rgb))
            .map_err(|e| format!("{e:#}"));
        if tx
            .send(Reply {
                generation: req.generation,
                frame: req.frame,
                image,
            })
            .is_err()
        {
            return;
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

    pub fn toggle_play(&mut self) {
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
        if length > 0 {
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
        if let Some(e) = &self.error {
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
