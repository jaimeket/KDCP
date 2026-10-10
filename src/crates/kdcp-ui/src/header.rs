//! The header bar: logo and wordmark, the mode tabs, and the jobs indicator.

use egui::{Align, Layout, RichText, Sense, Stroke, vec2};

use crate::{AppContext, ModeId};

/// What the user asked for in the header this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeaderAction {
    pub mode: Option<ModeId>,
    pub about: bool,
    pub preferences: bool,
    pub log: bool,
    pub quit: bool,
}

/// Draws the header contents into `ui` (the caller supplies the panel).
pub fn header_bar(ui: &mut egui::Ui, ctx: &mut AppContext, active: ModeId) -> HeaderAction {
    let t = ctx.tokens;
    let mut action = HeaderAction::default();

    ui.horizontal_centered(|ui| {
        ui.add_space(12.0);
        // The logo and wordmark open the app menu (About, Preferences, Log, Quit).
        let resp = ui
            .horizontal(|ui| {
                ui.add(egui::Image::new(&ctx.brand.mark).fit_to_exact_size(vec2(20.0, 20.0)));
                ui.add_space(2.0);
                ui.label(
                    RichText::new("KDCP")
                        .family(crate::fonts::semibold())
                        .size(15.0)
                        .color(t.text_strong),
                );
            })
            .response
            .interact(Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        egui::Popup::menu(&resp).show(|ui| {
            if ui.button("About KDCP").clicked() {
                action.about = true;
            }
            if ui.button("Preferences…  ⌘,").clicked() {
                action.preferences = true;
            }
            if ui.button("Log").clicked() {
                action.log = true;
            }
            ui.separator();
            if ui.button("Quit KDCP  ⌘Q").clicked() {
                action.quit = true;
            }
        });
    });
    let picked = &mut action.mode;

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
                    *picked = Some(mode);
                }
            }
        });
    });

    // The right-hand group gets its own right-to-left layout over the whole bar; `with_layout`
    // would use the space left after the logo row, which is not the bar.
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(bar)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            ui.add_space(12.0);
            if ui
                .add(egui::Button::new(RichText::new("⚙").size(16.0)).frame(false))
                .on_hover_text("Preferences (⌘,)")
                .clicked()
            {
                action.preferences = true;
            }
            ui.add_space(12.0);
            crate::jobs::indicator(ui, ctx);
        },
    );

    action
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
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            active,
            mode.title(),
        )
    });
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
