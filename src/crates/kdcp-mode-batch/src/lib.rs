//! KDCP Batch mode (plan §7.2): a view over the app's one engine queue. Every job appears here
//! whichever mode started it. Add projects, add many files (one DCP each, from a template),
//! reorder, pause, resume, cancel and inspect.

use std::path::{Path, PathBuf};

use egui::{RichText, vec2};
use kdcp_engine::{JobId, JobSpec, JobState, JobStatus};
use kdcp_project::OutputFormat;
use kdcp_ui::{AppContext, Mode, ModeId, NavRequest, Tokens};

#[derive(Default)]
pub struct BatchMode {
    selected: Option<JobId>,
    /// Template for "add many files": a file from the templates folder, or none.
    template: Option<PathBuf>,
    parent: Option<PathBuf>,
    /// What the new projects make (none: as the template has it).
    output_format: Option<OutputFormat>,
    message: Option<String>,
}

/// Projects directly in `dir`, or `dir` itself if it is one.
pub fn projects_in(dir: &Path) -> Vec<PathBuf> {
    if kdcp_engine::is_project(dir) {
        return vec![dir.to_path_buf()];
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| kdcp_engine::is_project(p))
        .collect();
    v.sort();
    v
}

impl BatchMode {
    pub fn selected(&self) -> Option<JobId> {
        self.selected
    }

    /// Queues a make for each project found in `dir`. Returns how many.
    pub fn add_projects(&mut self, dir: &Path, ctx: &AppContext) -> usize {
        let found = projects_in(dir);
        for p in &found {
            ctx.engine.submit(JobSpec::for_project(p.clone()));
        }
        self.message = Some(if found.is_empty() {
            format!(
                "{} holds no KDCP projects (no project.kdcp or edit.kdcp).",
                dir.display()
            )
        } else {
            format!("Queued {} project(s).", found.len())
        });
        found.len()
    }

    /// One new project and DCP per media file.
    pub fn add_files(&mut self, files: &[PathBuf], ctx: &AppContext) {
        let Some(parent) = self
            .parent
            .clone()
            .or_else(|| ctx.prefs.projects_folder.clone())
        else {
            self.message = Some("Choose where the new projects go.".into());
            return;
        };
        for f in files {
            ctx.engine.submit(JobSpec::ImportAndMake {
                media: f.clone(),
                template: self.template.clone(),
                parent: parent.clone(),
                output_format: self.output_format,
            });
        }
        self.message = Some(format!("Queued {} file(s), one DCP each.", files.len()));
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Add project(s)…")
                .on_hover_text("A project folder, or a folder of projects")
                .clicked()
                && let Some(d) = kdcp_ui::files::choose_folder(
                    "Choose a project folder, or a folder of projects",
                )
            {
                self.add_projects(&d, ctx);
            }
            ui.separator();
            let templates = kdcp_project::templates::list(&ctx.config_dir);
            let current = self
                .template
                .as_ref()
                .and_then(|t| t.file_stem())
                .map_or_else(
                    || "no template (short)".to_string(),
                    |s| s.to_string_lossy().into_owned(),
                );
            egui::ComboBox::from_id_salt("batch-template")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.template, None, "No template (short)");
                    for (name, path) in &templates {
                        ui.selectable_value(&mut self.template, Some(path.clone()), name);
                    }
                });
            let output = |f| match f {
                None => "Output: as the template",
                Some(OutputFormat::Dcp) => "Output: DCP",
                Some(OutputFormat::Imf) => "Output: IMF",
            };
            egui::ComboBox::from_id_salt("batch-output")
                .selected_text(output(self.output_format))
                .show_ui(ui, |ui| {
                    for f in [None, Some(OutputFormat::Dcp), Some(OutputFormat::Imf)] {
                        ui.selectable_value(&mut self.output_format, f, output(f));
                    }
                })
                .response
                .on_hover_text("For the files you add here. Projects make what their DCP tab says");
            let parent_label = self
                .parent
                .as_ref()
                .or(ctx.prefs.projects_folder.as_ref())
                .map_or("choose folder".into(), |p| {
                    p.file_name()
                        .map_or("…".into(), |n| n.to_string_lossy().into_owned())
                });
            if ui
                .button(format!("New projects in: {parent_label}"))
                .clicked()
                && let Some(d) = kdcp_ui::files::choose_folder("Where the new projects go")
            {
                self.parent = Some(d);
            }
            if ui.button("Add files → one DCP each…").clicked() {
                let files =
                    kdcp_ui::files::choose_files("Choose media files (one DCP is made from each)");
                if !files.is_empty() {
                    self.add_files(&files, ctx);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let paused = ctx
                .jobs
                .iter()
                .filter(|j| matches!(j.state, JobState::Paused { .. }))
                .count();
            let interrupted = ctx
                .jobs
                .iter()
                .filter(|j| matches!(j.state, JobState::Paused { interrupted: true }))
                .count();
            let label = if interrupted > 0 {
                format!("Resume all ({interrupted} interrupted)")
            } else {
                "Resume all".into()
            };
            if ui
                .add_enabled(paused > 0, egui::Button::new(label))
                .clicked()
            {
                for j in ctx
                    .jobs
                    .clone()
                    .iter()
                    .filter(|j| matches!(j.state, JobState::Paused { .. }))
                {
                    ctx.engine.resume(j.id);
                }
            }
            let live = ctx
                .jobs
                .iter()
                .any(|j| matches!(j.state, JobState::Running | JobState::Queued));
            if ui
                .add_enabled(live, egui::Button::new("Pause all"))
                .clicked()
            {
                for j in ctx
                    .jobs
                    .clone()
                    .iter()
                    .filter(|j| matches!(j.state, JobState::Running | JobState::Queued))
                {
                    ctx.engine.pause(j.id);
                }
            }
            let finished = ctx.jobs.iter().any(|j| j.state.is_finished());
            if ui
                .add_enabled(finished, egui::Button::new("Clear finished"))
                .clicked()
            {
                for j in ctx.jobs.clone().iter().filter(|j| j.state.is_finished()) {
                    ctx.engine.remove(j.id);
                }
            }
            ui.label(
                RichText::new(format!(
                    "{} job(s) · {} at a time (Preferences)",
                    ctx.jobs.len(),
                    ctx.prefs.max_parallel_jobs
                ))
                .small()
                .color(t.text_faint),
            );
        });
        if let Some(m) = &self.message {
            ui.label(RichText::new(m).small().color(t.text_dim));
        }
    }

    fn queue(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        if ctx.jobs.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new(&ctx.brand.icon).fit_to_exact_size(vec2(72.0, 72.0)).tint(egui::Color32::from_white_alpha(70)));
                ui.label(RichText::new("The queue is empty").size(18.0).color(t.text_strong));
                ui.label(RichText::new("Add projects, or drop project folders here. Jobs from the Editor show up too.").color(t.text_dim));
            });
            return;
        }
        let jobs = ctx.jobs.clone();
        let engine = ctx.engine.clone();
        egui::ScrollArea::vertical()
            .id_salt("batch-queue")
            .show(ui, |ui| {
                for (i, job) in jobs.iter().enumerate() {
                    let sel = self.selected == Some(job.id);
                    let fill = if sel {
                        t.row_selected
                    } else if i % 2 == 1 {
                        t.row_alt
                    } else {
                        t.panel_bg
                    };
                    egui::Frame::NONE
                        .fill(fill)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width((ui.available_width() - 330.0).max(160.0));
                                    let r = ui.selectable_label(
                                        sel,
                                        RichText::new(job.spec.title()).color(t.text_strong),
                                    );
                                    if r.clicked() {
                                        self.selected = Some(job.id);
                                    }
                                    if job.state == JobState::Running {
                                        kdcp_ui::jobs::progress_bar(
                                            ui,
                                            &t,
                                            job.fraction().unwrap_or(0.0) as f32,
                                            ui.available_width(),
                                        );
                                    }
                                    let colour = match job.state {
                                        JobState::Failed { .. } => t.danger,
                                        JobState::Done { .. } => t.success,
                                        JobState::Paused { .. } => t.warning,
                                        _ => t.text_dim,
                                    };
                                    ui.label(
                                        RichText::new(kdcp_ui::jobs::detail(job))
                                            .small()
                                            .color(colour),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        self.row_buttons(ui, ctx, &engine, job, i, jobs.len());
                                    },
                                );
                            });
                        });
                }
            });
    }

    fn row_buttons(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &mut AppContext,
        engine: &std::sync::Arc<dyn kdcp_engine::EngineClient>,
        job: &JobStatus,
        index: usize,
        total: usize,
    ) {
        match &job.state {
            JobState::Running | JobState::Queued => {
                if ui.small_button("Cancel").clicked() {
                    engine.cancel(job.id);
                }
                if ui.small_button("Pause").clicked() {
                    engine.pause(job.id);
                }
            }
            JobState::Paused { .. } => {
                if ui.small_button("Remove").clicked() {
                    engine.remove(job.id);
                }
                if ui.small_button("Resume").clicked() {
                    engine.resume(job.id);
                }
            }
            JobState::Failed { .. } | JobState::Cancelled => {
                if ui.small_button("Remove").clicked() {
                    engine.remove(job.id);
                }
                if ui.small_button("Retry").clicked() {
                    engine.resume(job.id);
                }
            }
            JobState::Done { output, .. } => {
                if ui.small_button("Remove").clicked() {
                    engine.remove(job.id);
                }
                if let Some(dir) = output {
                    if ui.small_button("Show").clicked() {
                        kdcp_ui::jobs::reveal(dir);
                    }
                    if ui
                        .small_button("Play")
                        .on_hover_text("Open in the Player")
                        .clicked()
                    {
                        ctx.nav.push(NavRequest::OpenDcp(vec![dir.clone()]));
                    }
                }
            }
        }
        if let Some(p) = project_of(&job.spec, &job.state)
            && ui
                .small_button("Edit")
                .on_hover_text("Open the project in the Editor")
                .clicked()
        {
            ctx.nav.push(NavRequest::OpenProject(p));
        }
        if ui
            .add_enabled(index + 1 < total, egui::Button::new("▼").small())
            .on_hover_text("Later in the queue")
            .clicked()
        {
            engine.move_to(job.id, index + 1);
        }
        if ui
            .add_enabled(index > 0, egui::Button::new("▲").small())
            .on_hover_text("Earlier in the queue")
            .clicked()
        {
            engine.move_to(job.id, index - 1);
        }
    }

    fn details(&self, ui: &mut egui::Ui, t: &Tokens, ctx: &AppContext) {
        let Some(job) = self.selected.and_then(|id| ctx.job(id)) else {
            ui.label(RichText::new("Select a job to see its details.").color(t.text_faint));
            return;
        };
        ui.label(
            RichText::new(job.spec.title())
                .family(kdcp_ui::fonts::semibold())
                .color(t.text_strong),
        );
        let line = |ui: &mut egui::Ui, k: &str, v: String| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(k).small().color(t.text_dim));
                ui.label(RichText::new(v).small().monospace().color(t.text));
            });
        };
        line(ui, "Job", job.id.to_string());
        match &job.spec {
            JobSpec::MakeDcp {
                project, output, ..
            } => {
                line(ui, "Project", project.display().to_string());
                if let Some(o) = output {
                    line(ui, "Output", o.display().to_string());
                }
            }
            JobSpec::EditDcp { project } | JobSpec::Examine { project } => {
                line(ui, "Project", project.display().to_string())
            }
            JobSpec::ImportAndMake {
                media,
                template,
                parent,
                output_format,
            } => {
                line(ui, "Media", media.display().to_string());
                line(
                    ui,
                    "Template",
                    template
                        .as_ref()
                        .map_or("none (short)".into(), |p| p.display().to_string()),
                );
                line(ui, "New project in", parent.display().to_string());
                if let Some(f) = output_format {
                    line(ui, "Output", format!("{f:?}").to_uppercase());
                }
            }
        }
        match &job.state {
            JobState::Done { output, summary } => {
                line(ui, "Result", summary.clone());
                if let Some(o) = output {
                    line(ui, "Output", o.display().to_string());
                }
            }
            JobState::Failed { error } => {
                ui.label(RichText::new("Failed").color(t.danger));
                egui::ScrollArea::vertical()
                    .max_height(120.0)
                    .show(ui, |ui| {
                        ui.label(RichText::new(error).small().monospace().color(t.danger));
                    });
            }
            s => line(ui, "State", format!("{s:?}")),
        }
    }
}

/// The project a job works on, once it exists (an import's project appears when it finishes).
fn project_of(spec: &JobSpec, state: &JobState) -> Option<PathBuf> {
    match spec {
        JobSpec::MakeDcp { project, .. }
        | JobSpec::EditDcp { project }
        | JobSpec::Examine { project } => Some(project.clone()),
        JobSpec::ImportAndMake { .. } => match state {
            // The DCP sits inside its project folder.
            JobState::Done {
                output: Some(o), ..
            } => o.parent().map(Path::to_path_buf),
            _ => None,
        },
    }
}

impl Mode for BatchMode {
    fn id(&self) -> ModeId {
        ModeId::Batch
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        // Dropped folders are projects (or folders of projects).
        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        for d in dropped.into_iter().filter(|d| d.is_dir()) {
            self.add_projects(&d, ctx);
        }
        egui::Panel::top("batch-toolbar")
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(8))
            .show(ui, |ui| self.toolbar(ui, ctx));
        egui::Panel::bottom("batch-details")
            .resizable(true)
            .default_size(150.0)
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(8))
            .show(ui, |ui| self.details(ui, &t, ctx));
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(t.panel_bg))
            .show(ui, |ui| self.queue(ui, ctx));
    }

    fn on_navigate(&mut self, req: &NavRequest, _ctx: &mut AppContext) {
        if let NavRequest::ShowJob(id) = req {
            self.selected = Some(*id);
        }
    }
}
