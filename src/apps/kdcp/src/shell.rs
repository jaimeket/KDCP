//! The GUI shell (plan §7.0): one window with the header bar (mode tabs, jobs indicator), the
//! active mode, and a status bar. Owns the engine, preferences and shared dialogs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use kdcp_engine::{EngineClient, EngineEvent, JobState, LocalEngine, PipelineRunner};
use kdcp_ui::brand::{self, BrandTextures};
use kdcp_ui::config::Preferences;
use kdcp_ui::{AppContext, Mode, ModeId, NavRequest, Tokens, header};

use crate::dialogs::Dialogs;

pub fn run(initial: Option<ModeId>, open: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    // One window per user: a second launch hands its path to the running app and exits.
    let egui_ctx: Arc<std::sync::OnceLock<egui::Context>> = Arc::default();
    let wake = {
        let egui_ctx = egui_ctx.clone();
        move || {
            if let Some(c) = egui_ctx.get() {
                c.request_repaint();
            }
        }
    };
    let launch_paths: Vec<_> = open.iter().cloned().collect();
    let incoming = if std::env::var_os("KDCP_ALLOW_MULTIPLE").is_some() {
        None
    } else {
        match crate::instance::claim(&kdcp_pipeline::certs::config_dir(), &launch_paths, wake) {
            Ok(crate::instance::Role::Forwarded) => return Ok(()),
            Ok(crate::instance::Role::Primary(rx)) => Some(rx),
            // No socket (read-only config folder?): run unshared.
            Err(_) => None,
        }
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("KDCP")
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([960.0, 600.0]);
    if let Some((rgba, width, height)) = brand::app_icon_rgba() {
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
        Box::new(move |cc| {
            let _ = egui_ctx.set(cc.egui_ctx.clone());
            let mut shell = Shell::new(&cc.egui_ctx, initial, kdcp_pipeline::certs::config_dir());
            shell.incoming = incoming;
            #[cfg(target_os = "macos")]
            {
                let repaint = cc.egui_ctx.clone();
                shell.menu = Some(crate::menu::NativeMenu::install(move || {
                    repaint.request_repaint();
                }));
            }
            if let Some(p) = open {
                shell.open_path(p);
            }
            Ok(Box::new(shell))
        }),
    )
    .map_err(|e| anyhow::anyhow!("failed to start the GUI: {e}"))
}

fn mode_from_name(name: &str) -> Option<ModeId> {
    ModeId::ALL.into_iter().find(|m| m.title() == name)
}

pub struct Shell {
    ctx: AppContext,
    active: ModeId,
    modes: Vec<Box<dyn Mode>>,
    engine: Arc<LocalEngine>,
    events: crossbeam_channel::Receiver<EngineEvent>,
    dialogs: Dialogs,
    confirm_quit: bool,
    quitting: bool,
    disk: DiskSpace,
    notifications: bool,
    /// Paths other launches of KDCP handed over (see [`crate::instance`]).
    incoming: Option<crossbeam_channel::Receiver<Vec<std::path::PathBuf>>>,
    /// The Dock badge now showing (unfinished job count).
    badge: Option<String>,
    /// The native menu bar; `None` in tests and off macOS.
    #[cfg(target_os = "macos")]
    menu: Option<crate::menu::NativeMenu>,
    /// Quit was chosen from the menu; `quit_guard` handles it like ⌘Q.
    quit_requested: bool,
}

impl Shell {
    /// The shell, with preferences, certificates and the job list in `config_dir`.
    pub fn new(
        egui_ctx: &egui::Context,
        initial: Option<ModeId>,
        config_dir: std::path::PathBuf,
    ) -> Self {
        let tokens = Tokens::dark();
        tokens.apply(egui_ctx);
        kdcp_ui::fonts::install(egui_ctx);
        let brand = BrandTextures::load(egui_ctx, tokens.accent);
        let prefs = Preferences::load(&config_dir);
        let engine = Arc::new(LocalEngine::new(
            Arc::new(PipelineRunner {
                config_dir: config_dir.clone(),
                threads: prefs.encode_threads,
                front_end: kdcp_pipeline::FrontEnd::from_name(&prefs.front_end),
            }),
            Some(config_dir.join("jobs.json")),
            prefs.max_parallel_jobs,
        ));
        let events = engine.subscribe();
        let active = initial
            .or_else(|| mode_from_name(&prefs.last_mode))
            .unwrap_or(ModeId::Editor);
        let modes: Vec<Box<dyn Mode>> = vec![
            Box::new(kdcp_mode_editor::EditorMode::default()),
            Box::new(kdcp_mode_player::PlayerMode::default()),
            Box::new(kdcp_mode_batch::BatchMode::default()),
            Box::new(kdcp_mode_kdm::KdmMode::default()),
        ];
        let jobs = engine.jobs();
        Shell {
            ctx: AppContext {
                tokens,
                brand,
                nav: Vec::new(),
                engine: engine.clone() as Arc<dyn EngineClient>,
                jobs,
                prefs,
                prefs_dirty: false,
                config_dir,
                log: Vec::new(),
            },
            active,
            modes,
            engine,
            events,
            dialogs: Dialogs::default(),
            confirm_quit: false,
            quitting: false,
            disk: DiskSpace::default(),
            notifications: true,
            incoming: None,
            badge: None,
            #[cfg(target_os = "macos")]
            menu: None,
            quit_requested: false,
        }
    }

    /// The engine (tests submit jobs through it).
    pub fn engine(&self) -> Arc<LocalEngine> {
        self.engine.clone()
    }

    /// Turns macOS notifications on or off (tests turn them off).
    pub fn set_notifications(&mut self, on: bool) {
        self.notifications = on;
    }

    /// The mode on screen.
    pub fn active_mode(&self) -> ModeId {
        self.active
    }

    /// Routes a file or folder to the right mode: projects to the Editor, everything else
    /// (DCP folders, MXFs) to the Player.
    pub fn open_path(&mut self, p: std::path::PathBuf) {
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")) && p.is_file() {
            self.ctx.nav.push(NavRequest::LoadKdm(p));
            return;
        }
        let is_project =
            kdcp_project::project_file(&p).is_file() || kdcp_pipeline::edit::is_edit_project(&p);
        self.ctx.nav.push(if is_project {
            NavRequest::OpenProject(p)
        } else {
            NavRequest::OpenDcp(vec![p])
        });
    }

    /// Opens what another launch of KDCP handed over, and brings the window forward.
    fn pump_incoming(&mut self, egui_ctx: &egui::Context) {
        let Some(rx) = &self.incoming else { return };
        let batches: Vec<_> = rx.try_iter().collect();
        if batches.is_empty() {
            return;
        }
        for p in batches.into_iter().flatten() {
            self.open_path(p);
        }
        egui_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Handles clicks in the native menu bar and greys out items the active mode can't do.
    #[cfg(target_os = "macos")]
    fn pump_menu(&mut self) {
        use crate::menu::Action;
        let Some(menu) = &self.menu else { return };
        let actions = menu.poll();
        let active = self.active;
        if let Some(mode) = self.modes.iter().find(|m| m.id() == active) {
            menu.set_enabled(|c| mode.handles(c));
        }
        for action in actions {
            match action {
                Action::About => self.dialogs.about = true,
                Action::Preferences => self.dialogs.preferences = true,
                Action::Log => self.dialogs.log = true,
                Action::Quit => self.quit_requested = true,
                Action::Mode(m) => self.active = m,
                Action::Command(c) => {
                    let Shell { ctx, modes, .. } = self;
                    if let Some(mode) = modes.iter_mut().find(|m| m.id() == active) {
                        mode.on_command(c, ctx);
                    }
                }
            }
        }
    }

    /// Shows the number of unfinished jobs on the Dock icon.
    fn update_badge(&mut self) {
        let n = self
            .ctx
            .jobs
            .iter()
            .filter(|j| !j.state.is_finished())
            .count();
        let text = crate::platform::badge_text(n);
        if text != self.badge {
            crate::platform::set_dock_badge(text.as_deref());
            self.badge = text;
        }
    }

    /// Applies engine events to the jobs snapshot; logs finished jobs.
    fn pump_events(&mut self) {
        for ev in self.events.try_iter() {
            match ev {
                EngineEvent::Job(status) => {
                    let was = self.ctx.job(status.id).map(|j| j.state.clone());
                    if was.as_ref() != Some(&status.state) {
                        match &status.state {
                            JobState::Done { summary, .. } => {
                                self.ctx
                                    .log
                                    .push(format!("{}: done. {summary}", status.spec.title()));
                                if self.notifications && self.ctx.prefs.notify_jobs {
                                    notify(&status.spec.title(), &format!("Finished. {summary}"));
                                }
                            }
                            JobState::Failed { error } => {
                                self.ctx
                                    .log
                                    .push(format!("{}: failed. {error}", status.spec.title()));
                                if self.notifications && self.ctx.prefs.notify_jobs {
                                    notify(&status.spec.title(), "Failed. Open Batch to see why.");
                                }
                            }
                            _ => {}
                        }
                    }
                    match self.ctx.jobs.iter_mut().find(|j| j.id == status.id) {
                        Some(j) => *j = status,
                        None => self.ctx.jobs.push(status),
                    }
                }
                EngineEvent::Removed(id) => self.ctx.jobs.retain(|j| j.id != id),
                EngineEvent::Log(line) => self.ctx.log.push(line),
            }
        }
        // Keep the engine's order (move_to).
        let order: Vec<_> = self.engine.jobs().into_iter().map(|j| j.id).collect();
        self.ctx.jobs.sort_by_key(|j| {
            order
                .iter()
                .position(|&id| id == j.id)
                .unwrap_or(usize::MAX)
        });
    }

    /// ⌘1 to ⌘4 switch modes; ⌘, opens Preferences.
    fn shortcuts(&mut self, ui: &egui::Ui) {
        use egui::Key;
        let keys = [Key::Num1, Key::Num2, Key::Num3, Key::Num4];
        let (mode, prefs) = ui.input(|i| {
            if !i.modifiers.command {
                return (None, false);
            }
            let mode = ModeId::ALL
                .into_iter()
                .zip(keys)
                .find(|(_, k)| i.key_pressed(*k))
                .map(|(m, _)| m);
            (mode, i.key_pressed(Key::Comma))
        });
        if let Some(m) = mode {
            self.active = m;
        }
        if prefs {
            self.dialogs.preferences = true;
        }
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
                    NavRequest::OpenProject(_) | NavRequest::EditDcp(_) => ModeId::Editor,
                    NavRequest::OpenDcp(_) => ModeId::Player,
                    NavRequest::MakeKdms { .. } | NavRequest::MakeKdmsFromDkdm(_) => ModeId::Kdm,
                    NavRequest::ShowJob(_) => ModeId::Batch,
                    NavRequest::LoadKdm(_) => ModeId::Player,
                };
                self.active = target;
                let Shell { ctx, modes, .. } = self;
                if let Some(mode) = modes.iter_mut().find(|m| m.id() == target) {
                    mode.on_navigate(&req, ctx);
                }
            }
        }
    }

    fn quit_guard(&mut self, ui: &egui::Ui) {
        let close_requested = ui.ctx().input(|i| i.viewport().close_requested());
        let cmd_q = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Q))
            || std::mem::take(&mut self.quit_requested);
        if (close_requested || cmd_q) && !self.quitting {
            let unsaved = self.modes.iter().any(|m| !m.can_close());
            if self.engine.busy() || unsaved {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm_quit = true;
            } else {
                self.quit(ui.ctx());
            }
        }
        if self.confirm_quit {
            let t = self.ctx.tokens;
            let running = self.engine.busy();
            let unsaved = self.modes.iter().any(|m| !m.can_close());
            egui::Modal::new(egui::Id::new("confirm-quit")).show(ui.ctx(), |ui| {
                ui.set_width(380.0);
                ui.label(egui::RichText::new("Quit KDCP?").size(16.0).color(t.text_strong));
                if running {
                    ui.label("Jobs are running. They will be paused and can be resumed next time; frames already encoded are kept.");
                }
                if unsaved {
                    ui.label("There are unsaved changes, which will be lost.");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Quit").clicked() {
                        self.confirm_quit = false;
                        self.quit(ui.ctx());
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_quit = false;
                    }
                });
            });
        }
    }

    fn quit(&mut self, egui_ctx: &egui::Context) {
        self.quitting = true;
        self.ctx.prefs.last_mode = self.active.title().into();
        self.ctx.prefs.save(&self.ctx.config_dir);
        self.engine.shutdown(Duration::from_secs(3));
        egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let t = self.ctx.tokens;
        let running = self
            .ctx
            .jobs
            .iter()
            .filter(|j| j.state == JobState::Running)
            .count();
        let queued = self
            .ctx
            .jobs
            .iter()
            .filter(|j| j.state == JobState::Queued)
            .count();
        let engine = match (running, queued) {
            (0, 0) => "Engine idle".to_string(),
            (r, 0) => format!("Engine: {r} running"),
            (r, q) => format!("Engine: {r} running, {q} queued"),
        };
        let threads = self.ctx.prefs.encode_threads.unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
        });
        let folder = self.ctx.prefs.projects_folder.clone();
        let free = folder.as_deref().and_then(|f| self.disk.free(f));
        ui.horizontal_centered(|ui| {
            let small = |s: String| egui::RichText::new(s).small().color(t.text_faint);
            ui.label(small(engine));
            ui.label(small(format!("· {threads} encode threads")));
            if let Some(gb) = free {
                ui.label(small(format!("· {gb:.0} GB free")));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(small(concat!("v", env!("CARGO_PKG_VERSION")).into()));
            });
        });
    }
}

/// Free space on the projects volume, refreshed every 30 s (via `df`, no extra dependency).
#[derive(Default)]
struct DiskSpace {
    last: Option<(Instant, f64)>,
}

impl DiskSpace {
    fn free(&mut self, path: &std::path::Path) -> Option<f64> {
        if let Some((at, gb)) = self.last
            && at.elapsed() < Duration::from_secs(30)
        {
            return Some(gb);
        }
        let probe = path
            .ancestors()
            .find(|p| p.exists())
            .unwrap_or(std::path::Path::new("/"));
        let out = std::process::Command::new("df")
            .arg("-k")
            .arg(probe)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let kb: f64 = text
            .lines()
            .nth(1)?
            .split_whitespace()
            .nth(3)?
            .parse()
            .ok()?;
        let gb = kb / 1024.0 / 1024.0;
        self.last = Some((Instant::now(), gb));
        Some(gb)
    }
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t = self.ctx.tokens;
        self.pump_events();
        self.pump_incoming(ui.ctx());
        self.update_badge();
        #[cfg(target_os = "macos")]
        self.pump_menu();
        self.shortcuts(ui);
        // Gaps between panels show the app background.
        ui.painter()
            .rect_filled(ui.ctx().content_rect(), 0.0, t.app_bg);

        egui::Panel::top("kdcp-header")
            .exact_size(t.header_h)
            .frame(egui::Frame::NONE.fill(t.header_bg))
            .show_separator_line(false)
            .show(ui, |ui| {
                let a = header::header_bar(ui, &mut self.ctx, self.active);
                if let Some(mode) = a.mode {
                    self.active = mode;
                }
                self.dialogs.about |= a.about;
                self.dialogs.preferences |= a.preferences;
                self.dialogs.log |= a.log;
                if a.quit {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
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
            .show(ui, |ui| self.status_bar(ui));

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

        self.dialogs.show(ui, &mut self.ctx);
        self.route_nav();
        if self.ctx.prefs_dirty {
            self.ctx.prefs_dirty = false;
            self.ctx.prefs.save(&self.ctx.config_dir);
        }
        self.quit_guard(ui);
        // Progress keeps arriving while jobs run.
        if self.engine.busy() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
    }
}

/// A macOS notification (`osascript`, so no extra dependency). Failures are ignored.
fn notify(title: &str, body: &str) {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "display notification \"{}\" with title \"KDCP\" subtitle \"{}\"",
        esc(body),
        esc(title)
    );
    let _ = std::process::Command::new("osascript")
        .args(["-e", &script])
        .spawn();
}
