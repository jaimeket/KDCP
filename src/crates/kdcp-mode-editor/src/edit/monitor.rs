//! The source composition on the Player's playback engine.

use std::sync::Arc;

use egui::{Color32, RichText, Sense, TextureHandle, TextureOptions, vec2};
use kdcp_core::{DcpTime, FrameRate, Timecode};
use kdcp_playback::{Composition, Options, Playback};
use kdcp_ui::Tokens;

#[derive(Default)]
pub struct Monitor {
    playback: Option<Playback>,
    texture: Option<TextureHandle>,
    /// Why there is no picture.
    pub message: Option<String>,
}

impl Monitor {
    pub fn open(&mut self, comp: Composition) {
        let mut pb = Playback::new(Arc::new(comp), Options::default());
        pb.seek(0);
        self.playback = Some(pb);
    }

    pub fn close(&mut self) {
        *self = Monitor::default();
    }

    pub fn position(&self) -> u64 {
        self.playback.as_ref().map_or(0, Playback::position)
    }

    pub fn seek(&mut self, frame: u64) {
        if let Some(p) = &mut self.playback {
            p.pause();
            p.seek(frame);
        }
    }

    pub fn toggle(&mut self) {
        if let Some(p) = &mut self.playback {
            p.toggle();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, t: &Tokens) {
        let Some(pb) = &mut self.playback else {
            ui.centered_and_justified(|ui| {
                let m = self.message.as_deref().unwrap_or("No picture");
                ui.label(RichText::new(m).color(t.text_faint));
            });
            return;
        };
        if let Some(frame) = pb.tick() {
            let img = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width as usize, frame.height as usize],
                &frame.rgba,
            );
            match &mut self.texture {
                Some(tex) => tex.set(img, TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ui.ctx().load_texture(
                        "kdcp-edit",
                        img,
                        TextureOptions::LINEAR,
                    ))
                }
            }
        }
        let waiting = pb.current().is_none_or(|f| f.index != pb.position());
        if pb.is_playing() {
            ui.ctx().request_repaint();
        } else if waiting && pb.error().is_none() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(15));
        }

        let comp = pb.composition().clone();
        let avail = ui.available_size() - vec2(0.0, 36.0);
        let (cw, ch) = (comp.width.max(1) as f32, comp.height.max(1) as f32);
        let scale = (avail.x / cw).min(avail.y / ch).max(0.01);
        let (area, _) =
            ui.allocate_exact_size(vec2(avail.x.max(1.0), avail.y.max(1.0)), Sense::hover());
        let pic = egui::Rect::from_center_size(area.center(), vec2(cw, ch) * scale);
        ui.painter().rect_filled(pic, 0.0, Color32::BLACK);
        if let Some(tex) = &self.texture {
            ui.painter().image(
                tex.id(),
                pic,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        if let Some(e) = pb.error() {
            let e = if comp.missing_keys().is_empty() {
                e
            } else {
                "Encrypted: choose its KDM in the Encryption tab to see it".into()
            };
            ui.painter().text(
                pic.center(),
                egui::Align2::CENTER_CENTER,
                e,
                egui::FontId::proportional(14.0),
                t.text_dim,
            );
        }

        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let mut to = None;
            let at = pb.position();
            if ui.button("⏮").on_hover_text("Start").clicked() {
                to = Some(0);
            }
            if ui.button("◀").on_hover_text("Previous frame (←)").clicked() {
                to = Some(at.saturating_sub(1));
            }
            let play = if pb.is_playing() { "⏸" } else { "▶" };
            if ui
                .button(play)
                .on_hover_text("Play/pause (space)")
                .clicked()
            {
                pb.toggle();
            }
            if ui.button("▶|").on_hover_text("Next frame (→)").clicked() {
                to = Some(at + 1);
            }
            ui.add_space(8.0);
            let rate = FrameRate::new(comp.fps).unwrap_or(FrameRate::FPS_24);
            let mut typed = at;
            if kdcp_ui::widgets::timecode_field(ui, t, &mut typed, rate).changed() {
                to = Some(typed);
            }
            let end = Timecode::from_dcp_time(DcpTime::from_frames(comp.frames as i64), rate);
            ui.label(
                RichText::new(format!("/ {end} · frame {at} of the source"))
                    .monospace()
                    .color(t.text_dim),
            );
            if let Some(f) = to {
                pb.pause();
                pb.seek(f);
            }
        });
    }
}
