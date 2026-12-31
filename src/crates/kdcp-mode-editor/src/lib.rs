//! KDCP Editor mode (plan §7.1): DCP-o-matic-style film editor.
//!
//! - Left: the Content panel (list, buttons, per-content tabs) and the DCP settings tabs.
//! - Centre: the preview monitor (the same frame code as the DCP).
//! - Bottom: the timeline, then Hints and Jobs.
//! - Toolbar: New, Open, Save, Undo/Redo, Make DCP, Make in batch.

mod content;
mod dcp;
mod edit;
mod fit;
mod hints;
mod preview;
mod session;
mod timeline;

use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::{Align, Layout, RichText, vec2};
use kdcp_core::Uuid;
use kdcp_engine::{Command, CommandResult, JobId, JobSpec, JobState};
use kdcp_project::playlist::Playlist;
use kdcp_project::{Content, Examined, Film};
use kdcp_ui::widgets::tab_bar;
use kdcp_ui::{AppContext, MenuCommand, Mode, ModeId, NavRequest, Tokens};

pub use edit::EditSession;
pub use session::Session;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LeftTab {
    #[default]
    Content,
    Dcp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BottomTab {
    #[default]
    Hints,
    Jobs,
}

struct NewFilm {
    name: String,
    folder: PathBuf,
    /// A template to start from (from `<config>/templates`).
    template: Option<PathBuf>,
    /// The project edits this DCP instead of being a new film.
    edit_of: Option<PathBuf>,
}

type ExamineResult = (Uuid, Result<Examined, String>);

pub struct EditorMode {
    session: Option<Session>,
    /// An open edit project (then there is no `session`).
    edit: Option<EditSession>,
    selected: Option<usize>,
    left_tab: LeftTab,
    content_tab: content::Tab,
    dcp_tab: dcp::Tab,
    bottom_tab: BottomTab,
    preview: preview::Preview,
    new_film: Option<NewFilm>,
    examine_tx: Sender<ExamineResult>,
    examine_rx: Receiver<ExamineResult>,
    hints: Option<(Film, Vec<(hints::Level, String)>)>,
    error: Option<String>,
    last_job: Option<JobId>,
    /// Memory alarms already dealt with.
    alarms: u64,
}

impl Default for EditorMode {
    fn default() -> Self {
        let (examine_tx, examine_rx) = unbounded();
        EditorMode {
            session: None,
            edit: None,
            selected: None,
            left_tab: LeftTab::default(),
            content_tab: content::Tab::default(),
            dcp_tab: dcp::Tab::default(),
            bottom_tab: BottomTab::default(),
            preview: preview::Preview::default(),
            new_film: None,
            examine_tx,
            examine_rx,
            hints: None,
            error: None,
            last_job: None,
            alarms: kdcp_core::memory::alarms(),
        }
    }
}

impl EditorMode {
    /// The open project, if any (for tests and the shell).
    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// The open edit project, if any.
    pub fn edit(&self) -> Option<&EditSession> {
        self.edit.as_ref()
    }

    fn dirty(&self) -> bool {
        self.session.as_ref().is_some_and(Session::dirty)
            || self.edit.as_ref().is_some_and(EditSession::dirty)
    }

    /// When the computer runs out of memory KDCP may have to end itself: puts a copy of the
    /// unsaved changes in the project folder, leaving the project as it was last saved.
    fn rescue(&mut self, ctx: &mut AppContext) {
        let alarms = kdcp_core::memory::alarms();
        if alarms == self.alarms {
            return;
        }
        self.alarms = alarms;
        if let Some(msg) = self.copy_unsaved() {
            ctx.log(msg.clone());
            self.error = Some(msg);
        }
    }

    /// The copy `rescue` makes, and what to tell the user. `None`: nothing is unsaved.
    fn copy_unsaved(&self) -> Option<String> {
        if !self.dirty() {
            return None;
        }
        let saved = if let Some(s) = &self.session {
            let to = recovery_folder(&s.dir);
            s.film.save(&to).map(|()| to).map_err(|e| e.to_string())
        } else if let Some(e) = &self.edit {
            let to = recovery_folder(&e.dir);
            e.job.save(&to).map(|()| to).map_err(|e| format!("{e:#}"))
        } else {
            return None;
        };
        Some(match saved {
            Ok(to) => format!(
                "The computer is running out of memory. Your unsaved changes were copied to {}",
                to.display()
            ),
            Err(e) => format!(
                "The computer is running out of memory, and your unsaved changes could not be \
                 copied: {e}. Save now"
            ),
        })
    }

    fn can_undo(&self) -> bool {
        self.session.as_ref().is_some_and(Session::can_undo)
            || self.edit.as_ref().is_some_and(EditSession::can_undo)
    }

    fn can_redo(&self) -> bool {
        self.session.as_ref().is_some_and(Session::can_redo)
            || self.edit.as_ref().is_some_and(EditSession::can_redo)
    }

    fn undo(&mut self) {
        if let Some(s) = &mut self.session {
            s.undo();
        }
        if let Some(e) = &mut self.edit {
            e.undo();
        }
    }

    fn redo(&mut self) {
        if let Some(s) = &mut self.session {
            s.redo();
        }
        if let Some(e) = &mut self.edit {
            e.redo();
        }
    }

    fn open_edit(&mut self, dir: &Path, ctx: &mut AppContext) {
        match EditSession::open(dir, &ctx.config_dir) {
            Ok(e) => {
                ctx.prefs.add_recent(dir);
                ctx.prefs_dirty = true;
                ctx.log(format!("Opened {}", dir.display()));
                self.session = None;
                self.preview.playing = false;
                self.edit = Some(e);
            }
            Err(e) => self.error = Some(format!("Could not open {}: {e:#}", dir.display())),
        }
    }

    pub fn open(&mut self, dir: &Path, ctx: &mut AppContext) {
        if kdcp_pipeline::edit::is_edit_project(dir) {
            return self.open_edit(dir, ctx);
        }
        match Session::open(dir) {
            Ok(s) => {
                ctx.prefs.add_recent(dir);
                ctx.prefs_dirty = true;
                ctx.log(format!("Opened {}", dir.display()));
                self.edit = None;
                self.session = Some(s);
                self.selected = None;
                self.preview.position = 0;
                self.hints = None;
                // Re-examine anything that wasn't examined (e.g. added from the CLI).
                let missing: Vec<(Uuid, PathBuf)> = self
                    .session
                    .iter()
                    .flat_map(|s| &s.film.content)
                    .filter(|c| c.examined.is_none())
                    .map(|c| (c.id, c.path.clone()))
                    .collect();
                for (id, path) in missing {
                    self.examine(ctx, id, path);
                }
            }
            Err(e) => self.error = Some(format!("Could not open {}: {e}", dir.display())),
        }
    }

    fn create(&mut self, ctx: &mut AppContext, name: &str, folder: &Path, template: Option<&Path>) {
        let dir = folder.join(name);
        if kdcp_project::project_file(&dir).exists() {
            self.error = Some(format!("{} already holds a project", dir.display()));
            return;
        }
        let film = match template.map(Film::load).transpose() {
            Ok(Some(t)) => Film::from_template(&t, name),
            Ok(None) => {
                let mut film = Film::new(name);
                apply_defaults(&mut film, ctx);
                film
            }
            Err(e) => {
                self.error = Some(format!("Could not read the template: {e}"));
                return;
            }
        };
        match film.save(&dir) {
            Ok(()) => self.open(&dir, ctx),
            Err(e) => self.error = Some(format!("Could not create {}: {e}", dir.display())),
        }
    }

    fn examine(&self, ctx: &AppContext, id: Uuid, path: PathBuf) {
        spawn_examine(ctx, self.examine_tx.clone(), id, path);
    }
}

/// Examines `path` on a background thread through the engine; the result arrives on `tx`.
fn spawn_examine(ctx: &AppContext, tx: Sender<ExamineResult>, id: Uuid, path: PathBuf) {
    {
        let engine = ctx.engine.clone();
        std::thread::spawn(move || {
            let r = match engine.command(Command::Examine { path }) {
                Ok(CommandResult::Examined(e)) => Ok(e),
                Ok(_) => Err("unexpected reply".into()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send((id, r));
        });
    }
}

impl EditorMode {
    fn add_paths(&mut self, ctx: &mut AppContext, paths: Vec<PathBuf>) {
        let Some(s) = &mut self.session else { return };
        s.checkpoint();
        for p in paths {
            let c = Content::new(p.clone());
            let id = c.id;
            s.film.content.push(c);
            self.selected = Some(s.film.content.len() - 1);
            spawn_examine(ctx, self.examine_tx.clone(), id, p);
        }
        s.checkpoint();
    }

    fn receive_examines(&mut self, ctx: &mut AppContext) {
        for (id, r) in self.examine_rx.try_iter().collect::<Vec<_>>() {
            let Some(s) = &mut self.session else { continue };
            match r {
                Ok(ex) => s.apply_external(|film| {
                    let channels = film.audio.channels;
                    if let Some(c) = film.content.iter_mut().find(|c| c.id == id) {
                        c.set_examined(ex.clone(), channels);
                    }
                }),
                Err(e) => {
                    let name = s
                        .film
                        .content
                        .iter()
                        .find(|c| c.id == id)
                        .map_or_else(String::new, |c| c.path.display().to_string());
                    ctx.log(format!("Could not examine {name}: {e}"));
                    self.error = Some(format!("Could not read {name}: {e}"));
                    s.apply_external(|film| film.content.retain(|c| c.id != id));
                    self.selected = None;
                }
            }
        }
    }

    fn save(&mut self, ctx: &mut AppContext) -> bool {
        if let Some(e) = &mut self.edit {
            if let Err(e) = e.save() {
                ctx.log(format!("Save failed: {e:#}"));
                self.error = Some(format!("Save failed: {e:#}"));
                return false;
            }
            return true;
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        match s.save() {
            Ok(()) => true,
            Err(e) => {
                ctx.log(format!("Save failed: {e}"));
                self.error = Some(format!("Save failed: {e}"));
                false
            }
        }
    }

    fn make(&mut self, ctx: &mut AppContext, batch: bool) {
        if !self.save(ctx) {
            return;
        }
        let (dir, name) = if let Some(e) = &mut self.edit {
            e.show_jobs();
            (e.dir.clone(), e.name())
        } else if let Some(s) = &self.session {
            if s.film.content.iter().any(|c| c.examined.is_none()) {
                self.error = Some("Wait for the content to be examined.".into());
                return;
            }
            (s.dir.clone(), s.film.name.clone())
        } else {
            return;
        };
        let id = ctx.engine.submit(JobSpec::for_project(dir));
        ctx.log(format!("Queued: make DCP of {name}"));
        self.last_job = Some(id);
        if batch {
            ctx.nav.push(NavRequest::ShowJob(id));
        } else {
            self.bottom_tab = BottomTab::Jobs;
        }
    }

    /// The newest encrypted composition made from this project.
    fn newest_encrypted(&self) -> Result<kdcp_pipeline::kdm::ProjectCpl, String> {
        let Some(s) = &self.session else {
            return Err("Open a film first.".into());
        };
        kdcp_pipeline::kdm::project_cpls(&s.dir)
            .map_err(|e| format!("{e:#}"))?
            .into_iter()
            .find(|c| c.encrypted)
            .ok_or_else(|| "Make the encrypted DCP first (Make DCP), then make KDMs.".to_string())
    }

    fn open_kdm_mode(&mut self, ctx: &mut AppContext) {
        match self.newest_encrypted() {
            Ok(c) => {
                if let Some(s) = &self.session {
                    ctx.nav.push(NavRequest::MakeKdms {
                        project: s.dir.clone(),
                        cpl: c.id,
                    });
                }
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// A KDM for our own Player, saved to a file the user chooses.
    fn make_self_kdm(&mut self, ctx: &mut AppContext) {
        let result = (|| -> Result<Option<PathBuf>, String> {
            let cpl = self.newest_encrypted()?;
            let dir = self
                .session
                .as_ref()
                .map(|s| s.dir.clone())
                .ok_or("no film")?;
            let source =
                kdcp_pipeline::kdm::project_source(&dir, &cpl).map_err(|e| format!("{e:#}"))?;
            let player = kdcp_pipeline::certs::load_or_create_decryption(&ctx.config_dir)
                .map_err(|e| format!("{e:#}"))?;
            let signer = kdcp_pipeline::certs::load_or_create_signer(&ctx.config_dir)
                .map_err(|e| format!("{e:#}"))?;
            let kdm = kdcp_pipeline::kdm::self_kdm(
                &source,
                &player,
                &signer,
                kdcp_core::Timestamp::now(),
            )
            .map_err(|e| format!("{e:#}"))?;
            let default = format!("KDM_self_{}.xml", kdcp_kdm::output::safe(&source.title));
            let Some(path) = kdcp_ui::files::save_file("Save the self-KDM", &default) else {
                return Ok(None);
            };
            std::fs::write(&path, kdm.xml).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(Some(path))
        })();
        match result {
            Ok(Some(p)) => ctx.log(format!("Self-KDM saved to {}", p.display())),
            Ok(None) => {}
            Err(e) => self.error = Some(e),
        }
    }

    fn shortcuts(&mut self, ui: &egui::Ui, ctx: &mut AppContext) {
        let typing = ui.ctx().egui_wants_keyboard_input();
        let (cmd, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
        let pressed = |k: egui::Key| ui.input(|i| i.key_pressed(k));
        if cmd && pressed(egui::Key::N) {
            self.start_new(ctx);
        }
        if cmd && pressed(egui::Key::O) {
            self.choose_open(ctx);
        }
        if cmd && pressed(egui::Key::S) {
            self.save(ctx);
        }
        if cmd && pressed(egui::Key::M) {
            self.make(ctx, false);
        }
        if cmd && pressed(egui::Key::Z) {
            if shift { self.redo() } else { self.undo() }
        }
        if !typing && let Some(e) = &mut self.edit {
            if pressed(egui::Key::Space) {
                e.toggle_play();
            }
            if pressed(egui::Key::ArrowLeft) {
                e.step(-1);
            }
            if pressed(egui::Key::ArrowRight) {
                e.step(1);
            }
        }
        if !typing && self.session.is_some() {
            if pressed(egui::Key::Space) {
                self.preview.toggle_play();
            }
            if pressed(egui::Key::ArrowLeft) {
                self.preview.position = self.preview.position.saturating_sub(1);
            }
            if pressed(egui::Key::ArrowRight) {
                self.preview.position += 1;
            }
        }
    }

    fn start_new(&mut self, ctx: &AppContext) {
        self.new_film = Some(NewFilm {
            name: "My Film".into(),
            folder: ctx
                .prefs
                .projects_folder
                .clone()
                .unwrap_or_else(|| PathBuf::from(".")),
            template: None,
            edit_of: None,
        });
    }

    /// Asks where the project that edits the DCP in `dcp` goes.
    fn start_edit(&mut self, dcp: &Path, ctx: &AppContext) {
        let title = match kdcp_dcp::reader::Dcp::open(dcp) {
            Ok(d) if !d.cpls.is_empty() => d.cpls[0].cpl.content_title.clone(),
            Ok(_) => {
                self.error = Some(format!("{} has no composition", dcp.display()));
                return;
            }
            Err(e) => {
                self.error = Some(format!("{} is not a DCP: {e}", dcp.display()));
                return;
            }
        };
        self.start_new(ctx);
        if let Some(n) = &mut self.new_film {
            n.name = format!("{} edit", kdcp_project::safe_name(&title));
            n.edit_of = Some(dcp.to_path_buf());
        }
    }

    fn choose_edit(&mut self, ctx: &AppContext) {
        if let Some(dir) = kdcp_ui::files::choose_folder("Choose the DCP to edit") {
            self.start_edit(&dir, ctx);
        }
    }

    fn choose_open(&mut self, ctx: &mut AppContext) {
        if let Some(dir) = kdcp_ui::files::choose_folder("Open a KDCP film folder") {
            self.open(&dir, ctx);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            if ui.button("New").on_hover_text("New film (⌘N)").clicked() {
                self.start_new(ctx);
            }
            if ui.button("Open").on_hover_text("Open film (⌘O)").clicked() {
                self.choose_open(ctx);
            }
            if ui
                .button("Edit DCP…")
                .on_hover_text("Change a finished DCP without its source")
                .clicked()
            {
                self.choose_edit(ctx);
            }
            if ui
                .add_enabled(
                    self.session.is_some(),
                    egui::Button::new("Save as template"),
                )
                .on_hover_text(
                    "Keep this film's settings (not its content) to start new films from",
                )
                .clicked()
                && let Some(s) = &self.session
            {
                match kdcp_project::templates::save(&ctx.config_dir, &s.film.name, &s.film) {
                    Ok(p) => ctx.log(format!("Saved template {}", p.display())),
                    Err(e) => self.error = Some(format!("Could not save the template: {e}")),
                }
            }
            let dirty = self.dirty();
            if ui
                .add_enabled(dirty, egui::Button::new("Save"))
                .on_hover_text("⌘S")
                .clicked()
            {
                self.save(ctx);
            }
            ui.separator();
            let (can_undo, can_redo) = (self.can_undo(), self.can_redo());
            if ui
                .add_enabled(can_undo, egui::Button::new("Undo"))
                .on_hover_text("Undo (⌘Z)")
                .clicked()
            {
                self.undo();
            }
            if ui
                .add_enabled(can_redo, egui::Button::new("Redo"))
                .on_hover_text("Redo (⇧⌘Z)")
                .clicked()
            {
                self.redo();
            }
            if self.session.as_ref().is_some_and(|s| s.film.dcp.encrypted) {
                ui.separator();
                if ui
                    .button("Make KDMs…")
                    .on_hover_text("Open KDM mode for this film's encrypted DCP")
                    .clicked()
                {
                    self.open_kdm_mode(ctx);
                }
                if ui
                    .button("Self-KDM")
                    .on_hover_text("A KDM for this app's own Player, saved where you choose")
                    .clicked()
                {
                    self.make_self_kdm(ctx);
                }
            }
            let name = match (&self.session, &self.edit) {
                (Some(s), _) => Some(s.film.name.clone()),
                (None, Some(e)) => Some(e.name()),
                (None, None) => None,
            };
            if let Some(name) = name {
                ui.separator();
                ui.label(
                    RichText::new(name)
                        .family(kdcp_ui::fonts::semibold())
                        .color(t.text_strong),
                );
                if dirty {
                    ui.label(RichText::new("● unsaved").small().color(t.text_faint));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(4.0);
                let can_make = self
                    .session
                    .as_ref()
                    .is_some_and(|s| !s.film.content.is_empty())
                    || self.edit.is_some();
                let label = if self.makes_imf() {
                    "Make IMF"
                } else {
                    "Make DCP"
                };
                let make =
                    egui::Button::new(RichText::new(label).color(t.on_accent)).fill(t.accent);
                if ui.add_enabled(can_make, make).on_hover_text("⌘M").clicked() {
                    self.make(ctx, false);
                }
                if ui
                    .add_enabled(can_make, egui::Button::new("Make in batch"))
                    .on_hover_text("Queue it and open Batch mode")
                    .clicked()
                {
                    self.make(ctx, true);
                }
            });
        });
    }

    /// Whether the open film's output is an IMF package.
    fn makes_imf(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.film.is_imf())
    }

    fn no_project(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() / 2.0 - 160.0).max(24.0));
            ui.add(
                egui::Image::new(&ctx.brand.icon)
                    .fit_to_exact_size(vec2(96.0, 96.0))
                    .tint(egui::Color32::from_white_alpha(70)),
            );
            ui.add_space(12.0);
            ui.label(RichText::new("Make a DCP").size(20.0).color(t.text_strong));
            ui.label(
                RichText::new("Start a new film, open one you've made before, or edit a DCP.")
                    .color(t.text_dim),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - 300.0).max(0.0) / 2.0);
                let new =
                    egui::Button::new(RichText::new("New film").color(t.on_accent)).fill(t.accent);
                if ui.add(new).clicked() {
                    self.start_new(ctx);
                }
                if ui.button("Open film…").clicked() {
                    self.choose_open(ctx);
                }
                if ui.button("Open DCP to edit…").clicked() {
                    self.choose_edit(ctx);
                }
            });
            let recent: Vec<PathBuf> = ctx
                .prefs
                .recent_projects
                .iter()
                .filter(|p| p.exists())
                .take(6)
                .cloned()
                .collect();
            if !recent.is_empty() {
                ui.add_space(16.0);
                ui.label(RichText::new("Recent").small().color(t.text_faint));
                for p in recent {
                    let name = p
                        .file_name()
                        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into());
                    if ui
                        .link(name)
                        .on_hover_text(p.display().to_string())
                        .clicked()
                    {
                        self.open(&p, ctx);
                    }
                }
            }
        });
    }

    fn new_film_dialog(&mut self, ui: &egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        let Some(nf) = &mut self.new_film else { return };
        let mut create = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::new("new-film")).show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            let title = if nf.edit_of.is_some() {
                "Edit a DCP"
            } else {
                "New film"
            };
            ui.label(RichText::new(title).size(16.0).color(t.text_strong));
            if let Some(dcp) = &nf.edit_of {
                ui.label(
                    RichText::new(format!("The DCP itself doesn't change: {}", dcp.display()))
                        .small()
                        .color(t.text_dim),
                );
            }
            ui.add_space(8.0);
            kdcp_ui::widgets::row(ui, &t, "Name", |ui| {
                ui.add(egui::TextEdit::singleline(&mut nf.name).desired_width(240.0))
                    .request_focus();
            });
            kdcp_ui::widgets::row(ui, &t, "Create in", |ui| {
                ui.label(
                    RichText::new(nf.folder.display().to_string())
                        .small()
                        .color(t.text),
                );
                if ui.small_button("Choose…").clicked()
                    && let Some(d) = kdcp_ui::files::choose_folder("Create the film in")
                {
                    nf.folder = d;
                }
            });
            let templates = kdcp_project::templates::list(&ctx.config_dir);
            if !templates.is_empty() && nf.edit_of.is_none() {
                kdcp_ui::widgets::row(ui, &t, "Template", |ui| {
                    let current = nf
                        .template
                        .as_ref()
                        .and_then(|p| p.file_stem())
                        .map_or("none".to_string(), |s| s.to_string_lossy().into_owned());
                    egui::ComboBox::from_id_salt("new-film-template")
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut nf.template, None, "none");
                            for (n, p) in &templates {
                                ui.selectable_value(&mut nf.template, Some(p.clone()), n);
                            }
                        });
                });
            }
            ui.label(
                RichText::new(format!("Folder: {}", nf.folder.join(&nf.name).display()))
                    .small()
                    .color(t.text_faint),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let ok = !nf.name.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new("Create")).clicked()
                    || (ok && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    create = true;
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
            });
        });
        if create {
            let (name, folder, template) = (
                nf.name.trim().to_string(),
                nf.folder.clone(),
                nf.template.clone(),
            );
            let edit_of = nf.edit_of.clone();
            self.new_film = None;
            if let Some(dcp) = edit_of {
                let dir = folder.join(&name);
                match EditSession::create(&dir, &dcp) {
                    Ok(()) => self.open_edit(&dir, ctx),
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
                return;
            }
            self.create(ctx, &name, &folder, template.as_deref());
        } else if cancel {
            self.new_film = None;
        }
    }

    fn workspace(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        let Some(s) = &mut self.session else { return };
        let playlist = Playlist::new(&s.film);
        let length = playlist.length;
        let mut to_add: Option<Vec<PathBuf>> = None;
        let (selected, left_tab, content_tab, dcp_tab) = (
            &mut self.selected,
            &mut self.left_tab,
            &mut self.content_tab,
            &mut self.dcp_tab,
        );

        egui::Panel::left("editor-left")
            .resizable(true)
            .default_size(430.0)
            .size_range(320.0..=700.0)
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(8))
            .show(ui, |ui| {
                tab_bar(
                    ui,
                    &t,
                    left_tab,
                    &[(LeftTab::Content, "Content"), (LeftTab::Dcp, "DCP")],
                );
                ui.add_space(6.0);
                match left_tab {
                    LeftTab::Content => {
                        let a = content::list(ui, &t, &mut s.film, selected);
                        if a.add_files {
                            let files = kdcp_ui::files::choose_files(
                                "Add film, sound, image or subtitle files",
                            );
                            if !files.is_empty() {
                                to_add = Some(files);
                            }
                        }
                        if a.add_folder
                            && let Some(d) =
                                kdcp_ui::files::choose_folder("Add an image-sequence folder")
                        {
                            to_add = Some(vec![d]);
                        }
                        if let Some(i) = a.remove {
                            s.film.content.remove(i);
                            *selected = None;
                        }
                        if let Some(i) = selected.filter(|&i| i < s.film.content.len()) {
                            ui.add_space(8.0);
                            content::settings(ui, &t, &mut s.film, i, content_tab);
                        }
                    }
                    LeftTab::Dcp => dcp::ui(ui, &t, &mut s.film, dcp_tab, length),
                }
            });
        if let Some(paths) = to_add {
            self.add_paths(ctx, paths);
        }

        let Some(s) = &mut self.session else { return };
        egui::Panel::bottom("editor-bottom")
            .resizable(true)
            .default_size(230.0)
            .size_range(150.0..=480.0)
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(8))
            .show(ui, |ui| {
                let tl_h = 110.0;
                ui.allocate_ui(vec2(ui.available_width(), tl_h), |ui| {
                    let a = timeline::ui(
                        ui,
                        &t,
                        &s.film,
                        &playlist,
                        self.preview.position,
                        self.selected,
                    );
                    if let Some(f) = a.seek {
                        self.preview.position = f;
                        self.preview.playing = false;
                    }
                    if let Some(c) = a.select {
                        self.selected = Some(c);
                        self.left_tab = LeftTab::Content;
                    }
                });
                ui.add_space(4.0);
                tab_bar(
                    ui,
                    &t,
                    &mut self.bottom_tab,
                    &[(BottomTab::Hints, "Hints"), (BottomTab::Jobs, "Jobs")],
                );
                egui::ScrollArea::vertical()
                    .id_salt("bottom")
                    .show(ui, |ui| match self.bottom_tab {
                        BottomTab::Hints => {
                            if self.hints.as_ref().is_none_or(|(f, _)| *f != s.film) {
                                self.hints =
                                    Some((s.film.clone(), hints::hints(&s.film, &playlist)));
                            }
                            let list = &self.hints.as_ref().expect("just set").1;
                            if list.is_empty() {
                                ui.label(
                                    RichText::new("✓ No hints: this film looks ready to make.")
                                        .color(t.success),
                                );
                            }
                            for (level, h) in list {
                                let colour = if *level == hints::Level::Warning {
                                    t.warning
                                } else {
                                    t.text_dim
                                };
                                ui.label(RichText::new(format!("• {h}")).color(colour));
                            }
                        }
                        BottomTab::Jobs => {
                            if ctx.jobs.is_empty() {
                                ui.label(RichText::new("No jobs yet.").color(t.text_faint));
                            }
                            kdcp_ui::jobs::job_list(ui, ctx);
                        }
                    });
            });

        let Some(s) = &mut self.session else { return };
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(t.app_bg))
            .show(ui, |ui| {
                let container = s.film.container_size();
                let source = self
                    .selected
                    .and_then(|i| s.film.content.get(i))
                    .filter(|c| c.has_video())
                    .and_then(|c| fit::placement(c, container))
                    .map(|p| {
                        egui::Rect::from_min_size(
                            egui::pos2(p.x as f32, p.y as f32),
                            vec2(p.scaled_width as f32, p.scaled_height as f32),
                        )
                    });
                self.preview.ui(ui, &t, &s.film, length, source);
            });
    }

    /// When the last make finished: offer to play it or make KDMs.
    fn finished_banner(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        let Some(id) = self.last_job else { return };
        let Some(job) = ctx.job(id).cloned() else {
            return;
        };
        if let JobState::Done {
            output: Some(dir), ..
        } = &job.state
        {
            egui::Frame::NONE
                .fill(t.row_selected)
                .inner_margin(6)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let imf = self.makes_imf();
                        ui.label(
                            RichText::new(format!(
                                "✓ {} ready: {}",
                                if imf { "IMF" } else { "DCP" },
                                dir.display()
                            ))
                            .color(t.text_strong),
                        );
                        // The Player plays DCPs only.
                        if !imf && ui.button("Play").clicked() {
                            ctx.nav.push(NavRequest::OpenDcp(vec![dir.clone()]));
                        }
                        if let Some(s) = &self.session
                            && s.film.dcp.encrypted
                            && ui.button("Make KDMs…").clicked()
                        {
                            let cpl = kdcp_dcp::reader::Dcp::open(dir)
                                .ok()
                                .and_then(|d| d.cpls.first().map(|c| c.cpl.id));
                            if let Some(cpl) = cpl {
                                ctx.nav.push(NavRequest::MakeKdms {
                                    project: s.dir.clone(),
                                    cpl,
                                });
                            }
                        }
                        let dkdm = kdcp_pipeline::edit::dkdm_path(dir);
                        if self.edit.is_some()
                            && dkdm.is_file()
                            && ui.button("Make KDMs…").clicked()
                        {
                            ctx.nav.push(NavRequest::MakeKdmsFromDkdm(dkdm));
                        }
                        if ui.button("Show").clicked() {
                            kdcp_ui::jobs::reveal(dir);
                        }
                        if ui.small_button("×").clicked() {
                            self.last_job = None;
                        }
                    });
                });
        }
    }

    fn error_bar(&mut self, ui: &mut egui::Ui, t: &Tokens) {
        if let Some(e) = self.error.clone() {
            egui::Frame::NONE
                .fill(t.hover)
                .inner_margin(6)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("⚠ {e}")).color(t.danger));
                        if ui.small_button("×").clicked() {
                            self.error = None;
                        }
                    });
                });
        }
    }
}

impl Mode for EditorMode {
    fn id(&self) -> ModeId {
        ModeId::Editor
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        self.rescue(ctx);
        self.receive_examines(ctx);
        self.shortcuts(ui, ctx);
        // Files dropped on the window become content.
        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() && self.session.is_some() {
            self.add_paths(ctx, dropped);
        }

        egui::Panel::top("editor-toolbar")
            .exact_size(36.0)
            .frame(
                egui::Frame::NONE
                    .fill(t.panel_bg)
                    .inner_margin(egui::Margin::symmetric(4, 4)),
            )
            .show(ui, |ui| self.toolbar(ui, ctx));
        self.error_bar(ui, &t);
        self.finished_banner(ui, ctx);
        if self.session.is_some() {
            self.workspace(ui, ctx);
        } else if let Some(e) = &mut self.edit {
            e.ui(ui, ctx);
        } else {
            self.no_project(ui, ctx);
        }
        self.new_film_dialog(ui, ctx);
        if let Some(s) = &mut self.session {
            s.end_frame();
        }
    }

    fn on_navigate(&mut self, req: &NavRequest, ctx: &mut AppContext) {
        match req {
            NavRequest::OpenProject(p) => self.open(p, ctx),
            NavRequest::EditDcp(p) => self.start_edit(p, ctx),
            _ => {}
        }
    }

    fn on_command(&mut self, cmd: MenuCommand, ctx: &mut AppContext) {
        match cmd {
            MenuCommand::NewFilm => self.start_new(ctx),
            MenuCommand::OpenFilm => self.choose_open(ctx),
            MenuCommand::Save => {
                self.save(ctx);
            }
            MenuCommand::Undo => self.undo(),
            MenuCommand::Redo => self.redo(),
            MenuCommand::MakeDcp => self.make(ctx, false),
            MenuCommand::MakeDcpInBatch => self.make(ctx, true),
        }
    }

    fn handles(&self, cmd: MenuCommand) -> bool {
        match cmd {
            MenuCommand::NewFilm | MenuCommand::OpenFilm => true,
            MenuCommand::Save => self.dirty(),
            MenuCommand::Undo => self.can_undo(),
            MenuCommand::Redo => self.can_redo(),
            MenuCommand::MakeDcp | MenuCommand::MakeDcpInBatch => {
                self.session.is_some() || self.edit.is_some()
            }
        }
    }

    fn can_close(&self) -> bool {
        !self.dirty()
    }
}

/// A folder for a recovery copy that doesn't exist yet, inside the project folder.
fn recovery_folder(project: &Path) -> PathBuf {
    let numbered = (2..).map(|n| format!("Recovered {n}"));
    std::iter::once("Recovered".to_string())
        .chain(numbered)
        .map(|name| project.join(name))
        .find(|p| !p.exists())
        .expect("endless names")
}

/// Preferences → settings of a brand-new film.
fn apply_defaults(film: &mut Film, ctx: &AppContext) {
    let p = &ctx.prefs;
    film.dcp.bandwidth_mbps = p.default_bandwidth_mbps;
    if let Ok(q) = serde_json::from_value(serde_json::Value::String(p.default_quality.clone())) {
        film.dcp.quality = q;
    }
    film.metadata.issuer = p.issuer.clone();
    film.metadata.creator = p.issuer.clone();
    let json = |s: &str| serde_json::Value::String(s.to_string());
    if let Ok(c) = serde_json::from_value(json(&p.default_container)) {
        film.dcp.container = c;
    }
    if let Ok(r) = serde_json::from_value(json(&p.default_resolution)) {
        film.dcp.resolution = r;
    }
    film.audio.language = p.default_audio_language.to_lowercase();
    film.isdcf.audio_language = p.default_audio_language.to_uppercase();
    film.isdcf.territory = p.default_territory.clone();
    film.metadata.release_territory = p.default_territory.clone();
    film.isdcf.studio = p.default_studio.clone();
    film.isdcf.facility = p.default_facility.clone();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unsaved changes go to a new folder each time, and the project itself stays as saved.
    #[test]
    fn copies_unsaved_changes_when_memory_runs_out() {
        let dir = tempfile::tempdir().unwrap();
        let film = Film::new("Saved");
        film.save(dir.path()).unwrap();
        let mut editor = EditorMode {
            session: Some(Session::open(dir.path()).unwrap()),
            ..EditorMode::default()
        };
        assert_eq!(editor.copy_unsaved(), None);
        editor.session.as_mut().unwrap().film.name = "Changed".into();
        for folder in ["Recovered", "Recovered 2"] {
            let msg = editor.copy_unsaved().unwrap();
            assert!(msg.ends_with(folder), "{msg}");
            let copy = Film::load(&dir.path().join(folder)).unwrap();
            assert_eq!(copy.name, "Changed");
        }
        assert_eq!(Film::load(dir.path()).unwrap().name, "Saved");
        assert!(editor.dirty());
    }
}
