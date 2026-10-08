//! KDCP KDM mode. KDM creator (plan §7.5).

use kdcp_ui::mode::empty_state;
use kdcp_ui::{AppContext, Mode, ModeId};

#[derive(Default)]
pub struct KdmMode;

impl Mode for KdmMode {
    fn id(&self) -> ModeId {
        ModeId::Kdm
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        empty_state(
            ui,
            ctx,
            "KDM",
            "Create KDMs for cinemas and screens. Coming in Phase 6.",
        );
    }
}
