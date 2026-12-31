//! KDCP widgets (FilmCraft-style), all drawn from [`Tokens`].
//!
//! - [`hot_number`]: "hot text" number: drag to scrub, click to type, with a unit.
//! - [`row`]: a labelled settings row with a fixed label column.
//! - [`section`]: a section header.
//! - [`tab_bar`]: a row of tabs with a yellow underline on the active one.
//! - [`toggle`]: an on/off switch.
//! - [`timecode_field`]: `HH:MM:SS:FF` text field.
//! - [`swatch`]: a colour swatch.
//! - [`matrix`]: the audio mapping grid (inputs × outputs, gain in dB).

use egui::{Color32, CornerRadius, Response, RichText, Sense, Stroke, Ui, Vec2, vec2};
use kdcp_core::{DcpTime, FrameRate, Timecode};

use crate::Tokens;

/// Width of the label column in [`row`].
pub const LABEL_W: f32 = 132.0;

/// A number shown in the accent colour (monospace); drag left/right to change it, click to
/// type. Returns the response (`changed()` when the value changed).
pub fn hot_number(
    ui: &mut Ui,
    t: &Tokens,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    speed: f64,
    decimals: usize,
    unit: &str,
) -> Response {
    let r = ui
        .scope(|ui| {
            let v = &mut ui.visuals_mut().widgets;
            for s in [&mut v.inactive, &mut v.hovered, &mut v.active] {
                s.fg_stroke = Stroke::new(1.0, t.hot_text);
                s.bg_fill = Color32::TRANSPARENT;
                s.weak_bg_fill = Color32::TRANSPARENT;
                s.bg_stroke = Stroke::NONE;
            }
            ui.style_mut().override_font_id = Some(egui::FontId::monospace(13.0));
            ui.add(
                egui::DragValue::new(value)
                    .range(range)
                    .speed(speed)
                    .max_decimals(decimals)
                    .min_decimals(decimals)
                    .suffix(unit),
            )
        })
        .inner;
    r.on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
}

/// Integer version of [`hot_number`].
pub fn hot_int(
    ui: &mut Ui,
    t: &Tokens,
    value: &mut i64,
    range: std::ops::RangeInclusive<i64>,
    unit: &str,
) -> Response {
    let mut v = *value as f64;
    let r = hot_number(
        ui,
        t,
        &mut v,
        *range.start() as f64..=*range.end() as f64,
        0.25,
        0,
        unit,
    );
    if r.changed() {
        *value = v.round() as i64;
    }
    r
}

/// A settings row: a dim label in a fixed-width column, then `add`.
pub fn row<R>(ui: &mut Ui, t: &Tokens, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(LABEL_W, 20.0), Sense::hover());
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(13.0),
            t.text_dim,
        );
        add(ui)
    })
    .inner
}

/// A section header: semibold title and a separator line.
pub fn section(ui: &mut Ui, t: &Tokens, title: &str) {
    ui.add_space(8.0);
    ui.label(
        RichText::new(title)
            .family(crate::fonts::semibold())
            .size(13.0)
            .color(t.text_strong),
    );
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, t.separator);
    ui.add_space(4.0);
}

/// A row of tabs; returns `true` if the selection changed.
pub fn tab_bar<T: PartialEq + Copy>(
    ui: &mut Ui,
    t: &Tokens,
    current: &mut T,
    tabs: &[(T, &str)],
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (id, label) in tabs {
            let active = *current == *id;
            let text = RichText::new(*label).size(13.0).color(if active {
                t.text_strong
            } else {
                t.text_dim
            });
            let galley = egui::WidgetText::from(text).into_galley(
                ui,
                Some(egui::TextWrapMode::Extend),
                f32::INFINITY,
                egui::TextStyle::Button,
            );
            let size = vec2(galley.size().x + 24.0, t.tab_h);
            let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, active, *label)
            });
            if resp.hovered() && !active {
                ui.painter().rect_filled(rect, 0.0, t.hover);
            }
            ui.painter()
                .galley(rect.center() - galley.size() / 2.0, galley, t.text);
            if active {
                let line = egui::Rect::from_min_max(
                    egui::pos2(rect.left() + 6.0, rect.bottom() - 2.0),
                    egui::pos2(rect.right() - 6.0, rect.bottom()),
                );
                ui.painter().rect_filled(line, 0.0, t.accent);
            }
            if resp.clicked() && !active {
                *current = *id;
                changed = true;
            }
        }
    });
    changed
}

/// An on/off switch. Returns the response; `changed()` when toggled.
pub fn toggle(ui: &mut Ui, t: &Tokens, on: &mut bool) -> Response {
    let size = vec2(30.0, 16.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let k = ui.ctx().animate_bool(resp.id, *on);
    let bg = if *on { t.accent } else { t.pressed };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);
    let x = egui::lerp(rect.left() + 8.0..=rect.right() - 8.0, k);
    let knob = if *on { t.on_accent } else { t.text_dim };
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), 6.0, knob);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// An `HH:MM:SS:FF` field at `rate`. `value` is in frames; invalid text reverts on focus loss.
pub fn timecode_field(ui: &mut Ui, t: &Tokens, value: &mut u64, rate: FrameRate) -> Response {
    let id = ui.next_auto_id();
    let shown = Timecode::from_dcp_time(DcpTime::from_frames(*value as i64), rate).to_string();
    let mut text = ui
        .data_mut(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| shown.clone());
    let resp = ui.add(
        egui::TextEdit::singleline(&mut text)
            .font(egui::FontId::monospace(13.0))
            .text_color(t.timecode)
            .desired_width(96.0)
            .id(id),
    );
    let mut resp = resp;
    if resp.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, text.clone()));
    } else {
        ui.data_mut(|d| d.remove::<String>(id));
    }
    if resp.lost_focus() {
        if let Ok(tc) = Timecode::parse(&text, rate) {
            let frames = tc.to_dcp_time().frames().max(0) as u64;
            if frames != *value {
                *value = frames;
                resp.mark_changed();
            }
        }
        ui.data_mut(|d| d.remove::<String>(id));
    }
    resp
}

/// The visual weighting choice: off, cinema or a viewing distance.
pub fn visual_weighting(ui: &mut Ui, t: &Tokens, value: &mut kdcp_project::VisualWeighting) {
    use kdcp_project::VisualWeighting as V;
    row(ui, t, "Visual weighting", |ui| {
        ui.selectable_value(value, V::Off, "Off");
        ui.selectable_value(value, V::Cinema, "Cinema");
        let custom = matches!(value, V::Distance(_));
        if ui.selectable_label(custom, "Distance").clicked() && !custom {
            *value = V::Distance(value.distance().unwrap_or(V::CINEMA_DISTANCE));
        }
        if let V::Distance(d) = value {
            let range = V::MIN_DISTANCE..=V::MAX_DISTANCE;
            hot_number(ui, t, d, range, 0.05, 1, " × height");
        }
    })
}

/// A small colour swatch with a border.
pub fn swatch(ui: &mut Ui, t: &Tokens, colour: Color32, size: Vec2) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(2), colour);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(2),
        Stroke::new(1.0, t.field_border),
        egui::StrokeKind::Inside,
    );
    resp
}

/// The audio mapping grid: `gains[input][output]` (linear), shown and edited in dB; empty
/// cells are silent. Click a cell to toggle between 0 dB and off, drag to change the gain.
/// Returns `true` if anything changed.
pub fn matrix(
    ui: &mut Ui,
    t: &Tokens,
    inputs: &[String],
    outputs: &[String],
    gain: &mut dyn FnMut(usize, usize, Option<f32>) -> f32,
) -> bool {
    let mut changed = false;
    let cell = vec2(46.0, 20.0);
    egui::Grid::new(ui.next_auto_id())
        .spacing(vec2(2.0, 2.0))
        .show(ui, |ui| {
            ui.label("");
            for o in outputs {
                ui.label(RichText::new(o).small().color(t.text_dim));
            }
            ui.end_row();
            for (i, input) in inputs.iter().enumerate() {
                ui.label(RichText::new(input).small().color(t.text_dim));
                for o in 0..outputs.len() {
                    let g = gain(i, o, None);
                    let (rect, resp) = ui.allocate_exact_size(cell, Sense::click_and_drag());
                    let on = g > 0.0;
                    let fill = if on { t.row_selected } else { t.field_bg };
                    ui.painter().rect_filled(rect, 0.0, fill);
                    ui.painter().rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(
                            1.0,
                            if resp.hovered() {
                                t.text_faint
                            } else {
                                t.field_border
                            },
                        ),
                        egui::StrokeKind::Inside,
                    );
                    if on {
                        let db = 20.0 * g.log10();
                        let label = if db.abs() < 0.05 {
                            "0".into()
                        } else {
                            format!("{db:.1}")
                        };
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            label,
                            egui::FontId::monospace(11.0),
                            t.hot_text,
                        );
                    }
                    if resp.clicked() {
                        gain(i, o, Some(if on { 0.0 } else { 1.0 }));
                        changed = true;
                    } else if resp.dragged() && on {
                        let db = (20.0 * g.log10() + resp.drag_delta().x * 0.1).clamp(-60.0, 12.0);
                        gain(i, o, Some(10f32.powf(db / 20.0)));
                        changed = true;
                    }
                }
                ui.end_row();
            }
        });
    changed
}

/// A message in the middle of `area`, over a picture, wrapped to fit.
pub fn message_over(ui: &Ui, area: egui::Rect, msg: String, size: f32, colour: egui::Color32) {
    let font = egui::FontId::proportional(size);
    let width = (area.width() - 32.0).clamp(1.0, 640.0);
    let galley = ui.painter().layout(msg, font, colour, width);
    let at = area.center() - galley.size() / 2.0;
    ui.painter().galley(at, galley, colour);
}
