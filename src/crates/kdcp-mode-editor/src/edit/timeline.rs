//! The edit timeline: the source's reels, the reels of the result, markers, trim handles and the
//! playhead. Every position is a frame of the source, so nothing moves while trimming.

use egui::{Color32, CursorIcon, Rect, Sense, Stroke, pos2, vec2};
use kdcp_pipeline::edit::EditOptions;
use kdcp_ui::Tokens;

use super::Source;

const LABEL_W: f32 = 72.0;

/// Draws the timeline and applies dragged trims to `opts`. Returns a frame to seek to.
/// `result` is the reels the edit makes, or `None` if its cuts can't work.
pub fn ui(
    ui: &mut egui::Ui,
    t: &Tokens,
    source: &Source,
    result: Option<&[(u64, u64)]>,
    opts: &mut EditOptions,
    position: u64,
) -> Option<u64> {
    let length = source.length().max(1);
    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, t.field_bg);
    // Room at both ends for the trim handles.
    let lane = Rect::from_min_max(
        pos2(rect.left() + LABEL_W, rect.top()),
        pos2(rect.right() - 10.0, rect.bottom()),
    );
    let x_of = |f: u64| lane.left() + (f as f64 / length as f64) as f32 * lane.width();
    let frame_at = |x: f32| {
        (((x - lane.left()) / lane.width()).clamp(0.0, 1.0) as f64 * length as f64).round() as u64
    };

    let seconds = length as f64 / source.fps as f64;
    let px_per_s = lane.width() as f64 / seconds.max(1e-9);
    let step = [1.0, 5.0, 10.0, 30.0, 60.0, 300.0, 600.0]
        .into_iter()
        .find(|s| s * px_per_s >= 80.0)
        .unwrap_or(1200.0);
    let mut s = 0.0;
    while s <= seconds {
        let x = lane.left() + (s * px_per_s) as f32;
        p.line_segment(
            [pos2(x, rect.top()), pos2(x, rect.top() + 5.0)],
            Stroke::new(1.0, t.text_faint),
        );
        p.text(
            pos2(x + 3.0, rect.top() + 1.0),
            egui::Align2::LEFT_TOP,
            format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64),
            egui::FontId::monospace(9.0),
            t.text_faint,
        );
        s += step;
    }

    let lane_h = ((rect.height() - 30.0) / 2.0).clamp(20.0, 40.0);
    let source_y = rect.top() + 28.0;
    let result_y = source_y + lane_h;
    for (y, name) in [(source_y, "Source"), (result_y, "Result")] {
        p.text(
            pos2(rect.left() + 8.0, y + lane_h / 2.0),
            egui::Align2::LEFT_CENTER,
            name,
            egui::FontId::proportional(11.0),
            t.text_dim,
        );
    }
    let block = |y: f32, a: u64, b: u64, fill: Color32, text: String| {
        let r = Rect::from_min_max(
            pos2(x_of(a), y + 2.0),
            pos2((x_of(b) - 1.0).max(x_of(a) + 1.0), y + lane_h - 2.0),
        );
        p.rect_filled(r, 2.0, fill);
        p.with_clip_rect(r).text(
            r.left_center() + vec2(5.0, 0.0),
            egui::Align2::LEFT_CENTER,
            text,
            egui::FontId::proportional(10.0),
            t.text,
        );
    };
    for (i, (start, len)) in source.starts().iter().zip(&source.durations).enumerate() {
        let fill = Color32::from_rgb(0x3B, 0x4A, 0x5C);
        block(
            source_y,
            *start,
            start + len,
            fill,
            format!("Reel {}", i + 1),
        );
    }
    match result {
        Some(reels) => {
            for (i, (a, b)) in reels.iter().enumerate() {
                let fill = Color32::from_rgb(0x2F, 0x5A, 0x4A);
                block(result_y, *a, *b, fill, format!("Reel {}", i + 1));
            }
        }
        None => {
            p.text(
                pos2(lane.left() + 5.0, result_y + lane_h / 2.0),
                egui::Align2::LEFT_CENTER,
                "These cuts don't work: see Changes",
                egui::FontId::proportional(11.0),
                t.danger,
            );
        }
    }
    for (label, at) in source
        .markers
        .iter()
        .filter(|(l, _)| {
            !opts.remove_markers.contains(l) && !opts.markers.iter().any(|m| m.0 == *l)
        })
        .chain(&opts.markers)
    {
        let x = x_of(*at);
        p.line_segment(
            [pos2(x, rect.top() + 14.0), pos2(x, source_y)],
            Stroke::new(1.0, t.accent),
        );
        // A label near the right edge goes to the left of its marker.
        let (dx, align) = if x + 34.0 > rect.right() {
            (-3.0, egui::Align2::RIGHT_TOP)
        } else {
            (3.0, egui::Align2::LEFT_TOP)
        };
        p.text(
            pos2(x + dx, rect.top() + 14.0),
            align,
            label,
            egui::FontId::monospace(9.0),
            t.accent,
        );
    }

    // The trimmed parts, and a handle at each end.
    let (first, end) = (
        opts.trim_start.min(length),
        length.saturating_sub(opts.trim_end),
    );
    for (a, b) in [(0, first), (end, length)] {
        if b > a {
            let r = Rect::from_min_max(
                pos2(x_of(a), source_y),
                pos2(x_of(b), source_y + 2.0 * lane_h),
            );
            p.rect_filled(r, 0.0, Color32::from_black_alpha(130));
        }
    }
    let min = source.fps as u64;
    let mut handle_used = false;
    for (id, at) in [("trim-start", first), ("trim-end", end)] {
        let x = x_of(at);
        let r = Rect::from_center_size(pos2(x, source_y + lane_h), vec2(8.0, 2.0 * lane_h));
        let h = ui
            .interact(r, ui.id().with(id), Sense::drag())
            .on_hover_cursor(CursorIcon::ResizeHorizontal);
        let active = h.hovered() || h.dragged();
        handle_used |= active;
        let colour = if active { t.accent } else { t.text_dim };
        p.rect_filled(
            Rect::from_center_size(r.center(), vec2(3.0, r.height())),
            1.0,
            colour,
        );
        if h.dragged()
            && let Some(pt) = h.interact_pointer_pos()
        {
            let f = frame_at(pt.x);
            if id == "trim-start" {
                opts.trim_start = f.min(end.saturating_sub(min));
            } else {
                opts.trim_end = length - f.max((first + min).min(length));
            }
        }
    }

    let x = x_of(position);
    p.line_segment(
        [pos2(x, rect.top()), pos2(x, rect.bottom())],
        Stroke::new(2.0, t.playhead),
    );
    if !handle_used
        && (resp.clicked() || resp.dragged())
        && let Some(pt) = resp.interact_pointer_pos()
        && pt.x >= lane.left() - 4.0
    {
        return Some(frame_at(pt.x).min(length - 1));
    }
    None
}
