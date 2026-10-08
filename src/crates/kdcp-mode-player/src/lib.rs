//! KDCP Player mode. DCP player (plan §7.4).

use kdcp_ui::mode::empty_state;
use kdcp_ui::{AppContext, Mode, ModeId};

#[derive(Default)]
pub struct PlayerMode;

impl Mode for PlayerMode {
    fn id(&self) -> ModeId {
        ModeId::Player
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        empty_state(
            ui,
            ctx,
            "Player",
            "Play DCPs you make or receive. Coming in Phase 5.",
        );
    }
}
