//! The contract between the app shell (`apps/kdcp`) and the four mode crates.

use std::path::PathBuf;
use std::sync::Arc;

use kdcp_core::Uuid;
use kdcp_engine::{EngineClient, JobId, JobStatus};

use crate::Tokens;
use crate::brand::BrandTextures;
use crate::config::Preferences;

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
    MakeKdms {
        project: PathBuf,
        cpl: Uuid,
    },
    /// Make KDMs from a DKDM file (switches to KDM mode).
    MakeKdmsFromDkdm(PathBuf),
    /// Start an edit project from this DCP folder (switches to the Editor).
    EditDcp(PathBuf),
    /// Load a KDM file into the Player (switches to Player mode).
    LoadKdm(PathBuf),
    /// Show a job (switches to Batch mode, which lists every job).
    ShowJob(JobId),
}

/// A menu-bar command the active mode may handle (the shell handles the rest itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCommand {
    NewFilm,
    OpenFilm,
    Save,
    Undo,
    Redo,
    MakeDcp,
    MakeDcpInBatch,
}

/// State shared by every mode, owned by the shell.
pub struct AppContext {
    pub tokens: Tokens,
    pub brand: BrandTextures,
    /// Navigation requests queued this frame; the shell drains and routes them.
    pub nav: Vec<NavRequest>,
    /// The one engine every mode submits to.
    pub engine: Arc<dyn EngineClient>,
    /// The engine's jobs, refreshed by the shell from engine events each frame.
    pub jobs: Vec<JobStatus>,
    pub prefs: Preferences,
    /// Set when a mode changed `prefs`; the shell saves them.
    pub prefs_dirty: bool,
    pub config_dir: PathBuf,
    /// Log lines for the log viewer (newest last).
    pub log: Vec<String>,
}

impl AppContext {
    /// Adds a line to the log viewer (and the tracing log).
    pub fn log(&mut self, line: impl Into<String>) {
        let line = line.into();
        tracing::info!("{line}");
        self.log.push(line);
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }

    pub fn job(&self, id: JobId) -> Option<&JobStatus> {
        self.jobs.iter().find(|j| j.id == id)
    }
}

/// One app mode. Each mode crate exports exactly one type implementing this.
pub trait Mode {
    fn id(&self) -> ModeId;

    /// Draws the mode's content into the area below the header bar.
    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext);

    /// Called when another mode or the shell routes a request here (after switching to it).
    fn on_navigate(&mut self, _req: &NavRequest, _ctx: &mut AppContext) {}

    /// A menu-bar command, sent only to the active mode. Modes ignore what they do not use.
    fn on_command(&mut self, _cmd: MenuCommand, _ctx: &mut AppContext) {}

    /// Whether `on_command` handles `cmd` right now (greys out the menu item otherwise).
    fn handles(&self, _cmd: MenuCommand) -> bool {
        false
    }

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
