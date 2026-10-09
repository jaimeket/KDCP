//! The improved fit controls (plan §7.3): Fit / Fill / Custom % (aspect lock, per-axis when
//! unlocked) / Stretch (advanced), position offsets, presets, and live readouts.

use egui::RichText;
use kdcp_image::fit::{CUSTOM_PERCENT_RANGE, FitMode, FitParams, Placement, compute_placement};
use kdcp_project::Content;
use kdcp_ui::Tokens;
use kdcp_ui::widgets::{hot_number, row, toggle};

/// The fit parameters of `c` in a container of `container` (after crop), if examined.
pub fn params(c: &Content, container: (u32, u32)) -> Option<FitParams> {
    let v = c.examined.as_ref()?.video.as_ref()?;
    let crop = c.video.crop;
    let w = v.width.saturating_sub(crop.left + crop.right).max(2);
    let h = v.height.saturating_sub(crop.top + crop.bottom).max(2);
    let mut p = FitParams::new((w, h), container, c.video.fit);
    p.sample_aspect = c
        .video
        .sample_aspect_override
        .unwrap_or_else(|| v.sample_aspect.to_f64());
    p.offset_x = c.video.offset_x;
    p.offset_y = c.video.offset_y;
    Some(p)
}

/// Where the content lands in the container (for the preview's source outline).
pub fn placement(c: &Content, container: (u32, u32)) -> Option<Placement> {
    params(c, container).map(|p| compute_placement(&p))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fit,
    Fill,
    Custom,
    Stretch,
}

pub fn ui(ui: &mut egui::Ui, t: &Tokens, c: &mut Content, container: (u32, u32)) {
    let Some(params) = params(c, container) else {
        ui.label(RichText::new("Examine the content to set its fit.").color(t.text_faint));
        return;
    };
    let fit = &mut c.video.fit;
    let mut kind = match fit {
        FitMode::Fit => Kind::Fit,
        FitMode::Fill => Kind::Fill,
        FitMode::Custom { .. } => Kind::Custom,
        FitMode::Stretch => Kind::Stretch,
    };
    // Percent of the Fit scale that equals Fill (shown so users can aim for it).
    let fill_pct = params.fill_percent();
    row(ui, t, "Scale", |ui| {
        let before = kind;
        ui.selectable_value(&mut kind, Kind::Fit, "Fit")
            .on_hover_text("Whole image visible (letterbox or pillarbox)");
        ui.selectable_value(&mut kind, Kind::Fill, "Fill")
            .on_hover_text("Fill the container; the excess is cropped");
        ui.selectable_value(&mut kind, Kind::Custom, "Custom %");
        if kind != before {
            *fit = match kind {
                Kind::Fit => FitMode::Fit,
                Kind::Fill => FitMode::Fill,
                Kind::Custom => FitMode::custom(100.0),
                Kind::Stretch => FitMode::Stretch,
            };
        }
    });
    if let FitMode::Custom {
        percent_x,
        percent_y,
    } = fit
    {
        let mut locked = (*percent_x - *percent_y).abs() < 1e-9;
        row(ui, t, "Size", |ui| {
            let range = *CUSTOM_PERCENT_RANGE.start()..=*CUSTOM_PERCENT_RANGE.end();
            if locked {
                let mut p = *percent_x;
                if hot_number(ui, t, &mut p, range, 0.2, 1, "%").changed() {
                    *percent_x = p;
                    *percent_y = p;
                }
            } else {
                hot_number(ui, t, percent_x, range.clone(), 0.2, 1, "% W");
                hot_number(ui, t, percent_y, range, 0.2, 1, "% H");
            }
            if toggle(ui, t, &mut locked)
                .on_hover_text("Lock aspect ratio")
                .changed()
                && locked
            {
                *percent_y = *percent_x;
            }
            ui.label(RichText::new("lock").small().color(t.text_dim));
        });
        if !locked {
            ui.label(
                RichText::new("⚠ Unlocked: the picture is distorted (anamorphic correction only).")
                    .small()
                    .color(t.warning),
            );
        }
        row(ui, t, "", |ui| {
            ui.label(
                RichText::new(format!("100% = Fit · {fill_pct:.1}% = Fill"))
                    .small()
                    .color(t.text_faint),
            );
        });
    }
    egui::CollapsingHeader::new(RichText::new("Advanced").small().color(t.text_dim))
        .id_salt("fit-advanced")
        .show(ui, |ui| {
            let mut stretch = matches!(fit, FitMode::Stretch);
            row(ui, t, "Stretch", |ui| {
                if toggle(ui, t, &mut stretch).changed() {
                    *fit = if stretch {
                        FitMode::Stretch
                    } else {
                        FitMode::Fit
                    };
                }
                ui.label(
                    RichText::new("DCP-o-matic's legacy fill, ignores aspect")
                        .small()
                        .color(t.text_faint),
                );
            });
        });

    row(ui, t, "Position", |ui| {
        hot_number(ui, t, &mut c.video.offset_x, -100.0..=100.0, 0.5, 0, "% X");
        hot_number(ui, t, &mut c.video.offset_y, -100.0..=100.0, 0.5, 0, "% Y");
        if ui.small_button("Centre").clicked() {
            c.video.offset_x = 0.0;
            c.video.offset_y = 0.0;
        }
    });
    row(ui, t, "Presets", |_| {});
    ui.horizontal_wrapped(|ui| {
        ui.add_space(kdcp_ui::widgets::LABEL_W + ui.spacing().item_spacing.x);
        if ui.small_button("Fit to container").clicked() {
            c.video.fit = FitMode::Fit;
        }
        if ui.small_button("Fill container").clicked() {
            c.video.fit = FitMode::Fill;
        }
        if ui.small_button("100% (1:1 pixels)").clicked() {
            // Scale 1.0 is (100 / fit scale)% of Fit.
            c.video.fit = FitMode::custom((100.0 / params.fit_scale()).clamp(10.0, 400.0));
        }
        if ui
            .small_button("Match DCP-o-matic")
            .on_hover_text("DCP-o-matic's \"scale to fit the container\": the same as Fit")
            .clicked()
        {
            c.video.fit = FitMode::Fit;
            c.video.offset_x = 0.0;
            c.video.offset_y = 0.0;
        }
    });

    // Live readouts from the current settings.
    let Some(p) = self::params(c, container) else {
        return;
    };
    let placed = compute_placement(&p);
    let r = placed.readouts();
    let dim = |s: String| RichText::new(s).small().color(t.text_dim);
    row(ui, t, "Result", |ui| {
        ui.vertical(|ui| {
            ui.label(dim(format!(
                "Image {} × {} px in {} × {}",
                placed.scaled_width, placed.scaled_height, container.0, container.1
            )));
            ui.label(dim(format!(
                "Fills {:.1}% of the container width, {:.1}% of its height",
                r.fills_width_percent, r.fills_height_percent
            )));
            let cropped = if r.source_cropped_percent > 0.05 {
                t.warning
            } else {
                t.text_dim
            };
            ui.label(
                RichText::new(format!(
                    "{:.1}% of the source is cropped",
                    r.source_cropped_percent.max(0.0)
                ))
                .small()
                .color(cropped),
            );
            ui.label(dim(format!("Effective aspect {:.3}:1", r.aspect)));
        });
    });
}
