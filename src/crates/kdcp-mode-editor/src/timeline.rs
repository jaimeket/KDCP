//! The timeline: reels, content blocks on video/audio/subtitle tracks, a time ruler and the
//! playhead. Click to seek; click a block to select its content.

use egui::{Color32, Rect, Sense, Stroke, pos2, vec2};
use kdcp_project::Film;
use kdcp_project::playlist::Playlist;
use kdcp_ui::Tokens;

pub struct TimelineAction {
    pub seek: Option<u64>,
    pub select: Option<usize>,
}

pub fn ui(
    ui: &mut egui::Ui,
    t: &Tokens,
    film: &Film,
    playlist: &Playlist,
    position: u64,
    selected: Option<usize>,
) -> TimelineAction {
    let mut action = TimelineAction {
        seek: None,
        select: None,
    };
    let fps = playlist.frame_rate.fps() as f64;
    let length = playlist.length.max(1);
    let label_w = 72.0;
    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, t.field_bg);
    let lane = Rect::from_min_max(pos2(rect.left() + label_w, rect.top()), rect.max);
    let x_of = |f: u64| lane.left() + (f as f64 / length as f64) as f32 * lane.width();
    let ruler_h = 16.0;
    let reel_h = 10.0;
    let tracks = ["Video", "Audio", "Subtitles"];
    let track_h =
        ((rect.height() - ruler_h - reel_h - 6.0) / tracks.len() as f32).clamp(14.0, 32.0);

    // Ruler: a tick every 1, 5, 10, 30 or 60 s, whichever gives ~80 px spacing.
    let seconds = length as f64 / fps;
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

    // Reels.
    let reel_top = rect.top() + ruler_h;
    for (i, r) in playlist.reels(film).iter().enumerate() {
        let rr = Rect::from_min_max(
            pos2(x_of(r.start), reel_top),
            pos2(x_of(r.end) - 1.0, reel_top + reel_h - 2.0),
        );
        let fill = if i % 2 == 0 { t.pressed } else { t.hover };
        p.rect_filled(rr, 1.0, fill);
    }

    // Tracks and blocks.
    let top = reel_top + reel_h + 2.0;
    for (ti, name) in tracks.iter().enumerate() {
        let y = top + ti as f32 * track_h;
        p.text(
            pos2(rect.left() + 8.0, y + track_h / 2.0),
            egui::Align2::LEFT_CENTER,
            *name,
            egui::FontId::proportional(11.0),
            t.text_dim,
        );
        p.line_segment(
            [
                pos2(rect.left(), y + track_h),
                pos2(rect.right(), y + track_h),
            ],
            Stroke::new(1.0, t.panel_bg),
        );
    }
    for piece in &playlist.pieces {
        let c = &film.content[piece.content];
        let name = c
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into());
        let rows: Vec<usize> = [
            (piece.has_video, 0),
            (piece.has_audio, 1),
            (piece.has_text, 2),
        ]
        .into_iter()
        .filter_map(|(on, r)| on.then_some(r))
        .collect();
        for r in rows {
            let y = top + r as f32 * track_h;
            let block = Rect::from_min_max(
                pos2(x_of(piece.start), y + 2.0),
                pos2(
                    x_of(piece.end()).max(x_of(piece.start) + 2.0),
                    y + track_h - 2.0,
                ),
            );
            let sel = selected == Some(piece.content);
            let fill = match r {
                0 => Color32::from_rgb(0x3B, 0x4A, 0x5C),
                1 => Color32::from_rgb(0x2F, 0x5A, 0x4A),
                _ => Color32::from_rgb(0x5A, 0x4A, 0x2F),
            };
            p.rect_filled(block, 2.0, fill);
            if sel {
                p.rect_stroke(
                    block,
                    2.0,
                    Stroke::new(1.5, t.accent),
                    egui::StrokeKind::Inside,
                );
            }
            p.with_clip_rect(block).text(
                block.left_center() + vec2(4.0, 0.0),
                egui::Align2::LEFT_CENTER,
                &name,
                egui::FontId::proportional(10.0),
                t.text,
            );
            if resp.clicked()
                && resp
                    .interact_pointer_pos()
                    .is_some_and(|pt| block.contains(pt))
            {
                action.select = Some(piece.content);
            }
        }
    }

    // Playhead.
    let x = x_of(position);
    p.line_segment(
        [pos2(x, rect.top()), pos2(x, rect.bottom())],
        Stroke::new(2.0, t.playhead),
    );

    if (resp.clicked() || resp.dragged())
        && let Some(pt) = resp.interact_pointer_pos()
        && pt.x >= lane.left()
    {
        let f = ((pt.x - lane.left()) / lane.width()).clamp(0.0, 1.0) as f64 * length as f64;
        action.seek = Some((f as u64).min(length.saturating_sub(1)));
    }
    action
}
