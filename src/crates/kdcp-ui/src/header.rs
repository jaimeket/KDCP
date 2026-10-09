//! The header bar: logo and wordmark, the mode tabs, and the jobs indicator.

use egui::{Align, Layout, RichText, Sense, Stroke, vec2};

use crate::{AppContext, ModeId};

/// Draws the header contents into `ui` (the caller supplies the panel). Returns the mode the
/// user picked this frame, if any.
pub fn header_bar(ui: &mut egui::Ui, ctx: &AppContext, active: ModeId) -> Option<ModeId> {
    let t = &ctx.tokens;
    let mut picked = None;

    ui.horizontal_centered(|ui| {
        ui.add_space(12.0);
        ui.add(egui::Image::new(&ctx.brand.mark).fit_to_exact_size(vec2(20.0, 20.0)));
        ui.add_space(2.0);
        ui.label(
            RichText::new("KDCP")
                .strong()
                .size(15.0)
                .color(t.text_strong),
        );
    });

    // Tabs centred on the whole bar, independent of the left/right content widths.
    let bar = ui.max_rect();
    let tab_w = 92.0;
    let total = tab_w * ModeId::ALL.len() as f32;
    let tabs_rect = egui::Rect::from_center_size(bar.center(), vec2(total, bar.height()));
    ui.scope_builder(egui::UiBuilder::new().max_rect(tabs_rect), |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for mode in ModeId::ALL {
                if mode_tab(ui, ctx, mode, mode == active, vec2(tab_w, bar.height())) {
                    picked = Some(mode);
                }
            }
        });
    });

    ui.scope_builder(egui::UiBuilder::new().max_rect(bar), |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(12.0);
            ui.label(RichText::new("No jobs").color(t.text_faint));
        });
    });

    picked
}

fn mode_tab(
    ui: &mut egui::Ui,
    ctx: &AppContext,
    mode: ModeId,
    active: bool,
    size: egui::Vec2,
) -> bool {
    let t = &ctx.tokens;
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_text(format!("⌘{}", mode.shortcut()));
    let painter = ui.painter_at(rect);
    if response.hovered() && !active {
        painter.rect_filled(rect.shrink2(vec2(2.0, 6.0)), t.radius_sm, t.hover);
    }
    let colour = if active { t.text_strong } else { t.text_dim };
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        mode.title(),
        egui::FontId::proportional(14.0),
        colour,
    );
    if active {
        let y = rect.bottom() - 1.5;
        let x = rect.x_range().shrink(18.0);
        painter.hline(x, y, Stroke::new(3.0, t.accent));
    }
    response.clicked()
}
