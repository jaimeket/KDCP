//! The transport bar under the picture: scrub bar with reel markers, play/step, timecode,
//! loop, quality, display and the dropped-frames counter.

use egui::{RichText, Sense, Stroke, pos2, vec2};
use kdcp_core::{DcpTime, FrameRate, Timecode};
use kdcp_playback::{Composition, Display, Quality};
use kdcp_ui::Tokens;

use crate::PlayerMode;

pub fn bar(p: &mut PlayerMode, ui: &mut egui::Ui, t: &Tokens, comp: &Composition) {
    let Some(pb) = &mut p.playback else { return };
    let rate = FrameRate::new(comp.fps).unwrap_or(FrameRate::FPS_24);
    let last = comp.frames.saturating_sub(1);
    let pos = pb.position();

    // Scrub bar with reel boundaries.
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width() - 16.0, 22.0),
        Sense::click_and_drag(),
    );
    let track = egui::Rect::from_min_max(
        pos2(rect.left() + 8.0, rect.center().y - 3.0),
        pos2(rect.right() - 8.0, rect.center().y + 3.0),
    );
    let x_of = |f: u64| track.left() + (f as f32 / last.max(1) as f32) * track.width();
    let painter = ui.painter();
    painter.rect_filled(track, 3.0, t.pressed);
    painter.rect_filled(
        egui::Rect::from_min_max(track.min, pos2(x_of(pos), track.max.y)),
        3.0,
        t.accent,
    );
    for s in comp.reel_starts().into_iter().skip(1) {
        painter.line_segment(
            [
                pos2(x_of(s), rect.top() + 2.0),
                pos2(x_of(s), rect.bottom() - 2.0),
            ],
            Stroke::new(1.0, t.text_dim),
        );
    }
    painter.circle_filled(pos2(x_of(pos), track.center().y), 6.0, t.text_strong);
    if resp.drag_started() {
        p.scrubbing = Some(pb.is_playing());
        if pb.is_playing() {
            pb.pause();
        }
    }
    if (resp.dragged() || resp.clicked())
        && let Some(pt) = resp.interact_pointer_pos()
    {
        let f =
            (((pt.x - track.left()) / track.width()).clamp(0.0, 1.0) * last as f32).round() as u64;
        pb.seek(f);
    }
    if resp.drag_stopped() {
        if p.scrubbing == Some(true) {
            pb.play();
        }
        p.scrubbing = None;
    }

    ui.horizontal(|ui| {
        if ui.button("⏮").on_hover_text("Start (Home)").clicked() {
            pb.seek(0);
        }
        if ui.button("◀").on_hover_text("Previous frame (←)").clicked() {
            pb.seek(pos.saturating_sub(1));
        }
        let play = egui::Button::new(
            RichText::new(if pb.is_playing() { "⏸" } else { "▶" }).color(t.on_accent),
        )
        .fill(t.accent);
        if ui.add(play).on_hover_text("Play/pause (space)").clicked() {
            pb.toggle();
        }
        if ui.button("▶|").on_hover_text("Next frame (→)").clicked() {
            pb.seek(pos + 1);
        }
        ui.add_space(8.0);
        let mut jump = pos;
        if kdcp_ui::widgets::timecode_field(ui, t, &mut jump, rate).changed() {
            pb.seek(jump);
        }
        let total = Timecode::from_dcp_time(DcpTime::from_frames(comp.frames as i64), rate);
        ui.label(
            RichText::new(format!("/ {total}"))
                .monospace()
                .color(t.text_dim),
        );
        ui.add_space(8.0);
        ui.checkbox(&mut p.looping, "Loop");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("⛶").on_hover_text("Fullscreen (F)").clicked() {
                p.fullscreen = !p.fullscreen;
            }
            ui.checkbox(&mut p.one_to_one, "1:1");
        });
    });
    ui.horizontal(|ui| {
        let mut q = p.quality;
        egui::ComboBox::from_id_salt("quality")
            .selected_text(match q {
                Quality::Auto => "Auto quality",
                Quality::Full => "Full",
                Quality::Half => "Half",
                Quality::Quarter => "Quarter",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut q, Quality::Auto, "Auto");
                ui.selectable_value(&mut q, Quality::Full, "Full resolution");
                ui.selectable_value(&mut q, Quality::Half, "Half resolution");
                ui.selectable_value(&mut q, Quality::Quarter, "Quarter resolution");
            });
        if q != p.quality {
            p.quality = q;
            pb.set_quality(q);
        }
        let mut d = p.display;
        egui::ComboBox::from_id_salt("display")
            .selected_text(match d {
                Display::Rec709 => "Rec. 709",
                Display::DisplayP3 => "Display P3",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut d, Display::Rec709, "Rec. 709 (sRGB)");
                ui.selectable_value(&mut d, Display::DisplayP3, "Display P3");
            });
        if d != p.display {
            p.display = d;
            pb.set_display(d);
        }
        if ui.checkbox(&mut p.subtitles, "Subtitles").changed() {
            pb.set_subtitles(p.subtitles);
        }
        if comp.sign_language().is_some() {
            ui.checkbox(&mut p.show_sign, "Sign language");
        }
        let s = pb.stats();
        let colour = if s.dropped > 0 {
            t.warning
        } else {
            t.text_faint
        };
        ui.label(
            RichText::new(format!(
                "dropped {} · decode {:.0} ms · {}{}",
                s.dropped,
                s.decode_ms,
                ["full", "half", "quarter"][s.reduce.min(2) as usize],
                if pb.has_audio_device() {
                    " · audio"
                } else {
                    ""
                }
            ))
            .small()
            .monospace()
            .color(colour),
        );
    });
}
