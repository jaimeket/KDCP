//! The contract between the app shell (`apps/kdcp`) and the four mode crates.

use std::path::PathBuf;

use kdcp_core::Uuid;

use crate::Tokens;
use crate::brand::BrandTextures;

/// The four app modes, in header-tab order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModeId {
    Editor,
    Player,
    Batch,
    Kdm,
}

impl ModeId {
    pub const ALL: [ModeId; 4] = [ModeId::Editor, ModeId::Player, ModeId::Batch, ModeId::Kdm];

    pub const fn title(self) -> &'static str {
        match self {
            ModeId::Editor => "Editor",
            ModeId::Player => "Player",
            ModeId::Batch => "Batch",
            ModeId::Kdm => "KDM",
        }
    }

    /// Keyboard shortcut number: ⌘1 to ⌘4.
    pub const fn shortcut(self) -> u8 {
        match self {
            ModeId::Editor => 1,
            ModeId::Player => 2,
            ModeId::Batch => 3,
            ModeId::Kdm => 4,
        }
    }
}

/// Requests a mode makes to the shell: switch modes and hand data across.
#[derive(Clone, Debug, PartialEq)]
pub enum NavRequest {
    SwitchTo(ModeId),
    OpenProject(PathBuf),
    OpenDcp(Vec<PathBuf>),
    MakeKdms { project: PathBuf, cpl: Uuid },
}

/// State shared by every mode, owned by the shell.
///
/// Phase 4 adds the engine handle (`Arc<dyn EngineClient>`) and the config here.
pub struct AppContext {
    pub tokens: Tokens,
    pub brand: BrandTextures,
    /// Navigation requests queued this frame; the shell drains and routes them.
    pub nav: Vec<NavRequest>,
}

/// One app mode. Each mode crate exports exactly one type implementing this.
pub trait Mode {
    fn id(&self) -> ModeId;

    /// Draws the mode's content into the area below the header bar.
    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext);

    /// Called when another mode or the shell routes a request here (after switching to it).
    fn on_navigate(&mut self, _req: &NavRequest, _ctx: &mut AppContext) {}

    /// Return `false` to block quitting (e.g. unsaved changes).
    fn can_close(&self) -> bool {
        true
    }
}

/// A placeholder body used by modes that are not built yet: faded KDCP icon plus a caption.
pub fn empty_state(ui: &mut egui::Ui, ctx: &AppContext, title: &str, caption: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() / 2.0 - 120.0).max(24.0));
        let icon = egui::Image::new(&ctx.brand.icon)
            .fit_to_exact_size(egui::vec2(96.0, 96.0))
            .tint(egui::Color32::from_white_alpha(70));
        ui.add(icon);
        ui.add_space(16.0);
        ui.label(
            egui::RichText::new(title)
                .size(20.0)
                .color(ctx.tokens.text_strong),
        );
        ui.add_space(4.0);
        ui.label(egui::RichText::new(caption).color(ctx.tokens.text_dim));
    });
}
