//! KDCP Editor mode. DCP-o-matic-style film editor (plan §7.1).

use kdcp_ui::mode::empty_state;
use kdcp_ui::{AppContext, Mode, ModeId};

#[derive(Default)]
pub struct EditorMode;

impl Mode for EditorMode {
    fn id(&self) -> ModeId {
        ModeId::Editor
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        empty_state(
            ui,
            ctx,
            "Editor",
            "Create DCPs from your films. Coming in Phase 4.",
        );
    }
}
