//! KDCP Batch mode. Batch converter over the shared engine queue (plan §7.2).

use kdcp_ui::mode::empty_state;
use kdcp_ui::{AppContext, Mode, ModeId};

#[derive(Default)]
pub struct BatchMode;

impl Mode for BatchMode {
    fn id(&self) -> ModeId {
        ModeId::Batch
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        empty_state(
            ui,
            ctx,
            "Batch",
            "Queue and render many DCPs. Coming in Phase 7.",
        );
    }
}
