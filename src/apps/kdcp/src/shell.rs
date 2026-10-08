//! The GUI shell: one window, header bar with mode tabs, and the active mode below it
//! (plan §7.0).

use std::sync::Arc;

use eframe::egui;
use kdcp_ui::brand::{self, BrandTextures};
use kdcp_ui::{AppContext, Mode, ModeId, NavRequest, Tokens, header};

pub fn run(initial: ModeId) -> anyhow::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("KDCP")
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([960.0, 600.0]);
    if let Some((rgba, width, height)) = brand::app_icon_rgba(256) {
        viewport = viewport.with_icon(Arc::new(egui::IconData {
            rgba,
            width,
            height,
        }));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "KDCP",
        options,
        Box::new(move |cc| Ok(Box::new(Shell::new(&cc.egui_ctx, initial)))),
    )
    .map_err(|e| anyhow::anyhow!("failed to start the GUI: {e}"))
}

struct Shell {
    ctx: AppContext,
    active: ModeId,
    modes: Vec<Box<dyn Mode>>,
}

impl Shell {
    fn new(egui_ctx: &egui::Context, initial: ModeId) -> Self {
        let tokens = Tokens::dark();
        tokens.apply(egui_ctx);
        let brand = BrandTextures::load(egui_ctx, tokens.accent);
        let modes: Vec<Box<dyn Mode>> = vec![
            Box::new(kdcp_mode_editor::EditorMode),
            Box::new(kdcp_mode_player::PlayerMode),
            Box::new(kdcp_mode_batch::BatchMode),
            Box::new(kdcp_mode_kdm::KdmMode),
        ];
        Shell {
            ctx: AppContext {
                tokens,
                brand,
                nav: Vec::new(),
            },
            active: initial,
            modes,
        }
    }

    /// ⌘1 to ⌘4 switch modes.
    fn shortcut_mode(&self, ui: &egui::Ui) -> Option<ModeId> {
        use egui::Key;
        let keys = [Key::Num1, Key::Num2, Key::Num3, Key::Num4];
        ui.input(|i| {
            if !i.modifiers.command {
                return None;
            }
            ModeId::ALL
                .into_iter()
                .zip(keys)
                .find(|(_, k)| i.key_pressed(*k))
                .map(|(m, _)| m)
        })
    }

    /// Delivers queued [`NavRequest`]s: switches to the target mode and hands it the request.
    /// Handling a request may queue more, so this repeats, capped to stop accidental loops.
    fn route_nav(&mut self) {
        for _ in 0..8 {
            let pending = std::mem::take(&mut self.ctx.nav);
            if pending.is_empty() {
                return;
            }
            for req in pending {
                let target = match &req {
                    NavRequest::SwitchTo(m) => *m,
                    NavRequest::OpenProject(_) => ModeId::Editor,
                    NavRequest::OpenDcp(_) => ModeId::Player,
                    NavRequest::MakeKdms { .. } => ModeId::Kdm,
                };
                self.active = target;
                let Shell { ctx, modes, .. } = self;
                if let Some(mode) = modes.iter_mut().find(|m| m.id() == target) {
                    mode.on_navigate(&req, ctx);
                }
            }
        }
    }
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t = self.ctx.tokens;

        if let Some(mode) = self.shortcut_mode(ui) {
            self.active = mode;
        }

        egui::Panel::top("kdcp-header")
            .exact_size(t.header_h)
            .frame(egui::Frame::NONE.fill(t.header_bg))
            .show_separator_line(false)
            .show(ui, |ui| {
                if let Some(mode) = header::header_bar(ui, &self.ctx, self.active) {
                    self.active = mode;
                }
            });

        egui::Panel::bottom("kdcp-status")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(t.app_bg)
                    .inner_margin(egui::vec2(12.0, 0.0)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        egui::RichText::new("Engine idle")
                            .small()
                            .color(t.text_faint),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let version = concat!("v", env!("CARGO_PKG_VERSION"));
                        ui.label(egui::RichText::new(version).small().color(t.text_faint));
                    });
                });
            });

        let active = self.active;
        egui::CentralPanel::no_frame()
            .frame(
                egui::Frame::NONE
                    .fill(t.panel_bg)
                    .outer_margin(egui::Margin::same(t.gap as i8)),
            )
            .show(ui, |ui| {
                // Split borrows: the mode needs `&mut self.ctx` while living in `self.modes`.
                let Shell { ctx, modes, .. } = self;
                let mode = modes
                    .iter_mut()
                    .find(|m| m.id() == active)
                    .expect("mode exists");
                mode.ui(ui, ctx);
            });

        self.route_nav();
    }
}
