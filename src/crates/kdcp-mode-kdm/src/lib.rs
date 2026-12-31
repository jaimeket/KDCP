//! KDCP KDM mode (plan §7.5): the cinemas and screens database, a source (a project's
//! encrypted composition or a DKDM), a validity window, a formulation and output options, with
//! a live preview of every KDM that will be written.

mod window;

use std::path::{Path, PathBuf};

use egui::{RichText, vec2};
use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::Signer;
use kdcp_kdm::Formulation;
use kdcp_kdm::db::{Cinema, CinemaDb, Screen, import_certificate};
use kdcp_kdm::output::{self, KdmFile, OutputOptions};
use kdcp_pipeline::kdm as kdms;
use kdcp_ui::widgets::{row, section};
use kdcp_ui::{AppContext, Mode, ModeId, NavRequest, Tokens};

#[derive(Clone, Debug, PartialEq)]
enum SourceKind {
    Project,
    Dkdm,
}

/// What is selected in the cinema tree (for the editor below it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    Cinema(Uuid),
    Screen(Uuid),
}

/// One row of the preview.
struct Row {
    cinema: String,
    screen: String,
    file: String,
    window: String,
    problems: Vec<String>,
    ok: bool,
}

pub struct KdmMode {
    db: Option<CinemaDb>,
    checked: std::collections::HashSet<Uuid>,
    selection: Option<Selection>,
    source_kind: SourceKind,
    project: Option<PathBuf>,
    cpls: Vec<kdms::ProjectCpl>,
    cpl_index: usize,
    dkdm: Option<PathBuf>,
    source: Option<Result<kdms::Source, String>>,
    from: String,
    to: String,
    formulation: Formulation,
    no_forensic_picture: bool,
    no_forensic_audio: bool,
    protect_data_channels: bool,
    out_dir: Option<PathBuf>,
    /// `out_dir` is the default `<project>/KDMs`, not a user choice.
    out_dir_default: bool,
    template: String,
    folder_per_cinema: bool,
    zip: bool,
    message: Option<Result<String, String>>,
    written: Vec<PathBuf>,
    /// Certificate import result shown under the screen editor.
    import_note: Option<Result<String, String>>,
}

impl Default for KdmMode {
    fn default() -> Self {
        let now = Timestamp::now();
        KdmMode {
            db: None,
            checked: Default::default(),
            selection: None,
            source_kind: SourceKind::Project,
            project: None,
            cpls: Vec::new(),
            cpl_index: 0,
            dkdm: None,
            source: None,
            from: window::format_local(now, 0),
            to: window::format_local(now.add_seconds(7 * 86_400), 0),
            formulation: Formulation::default(),
            no_forensic_picture: false,
            no_forensic_audio: false,
            protect_data_channels: false,
            out_dir: None,
            out_dir_default: false,
            template: output::DEFAULT_TEMPLATE.to_string(),
            folder_per_cinema: false,
            zip: false,
            message: None,
            written: Vec::new(),
            import_note: None,
        }
    }
}

impl KdmMode {
    pub fn db(&self) -> Option<&CinemaDb> {
        self.db.as_ref()
    }

    /// Replaces the database (and saves it). For tests and imports.
    pub fn set_db(&mut self, db: CinemaDb, config: &Path) {
        let _ = db.save(config);
        self.db = Some(db);
    }

    pub fn check_all(&mut self) {
        if let Some(db) = &self.db {
            self.checked = db
                .cinemas
                .iter()
                .flat_map(|c| c.screens.iter().map(|s| s.id))
                .collect();
        }
    }

    fn ensure_db(&mut self, ctx: &mut AppContext) {
        if self.db.is_none() {
            match CinemaDb::load(&ctx.config_dir) {
                Ok(db) => self.db = Some(db),
                Err(e) => {
                    self.message = Some(Err(format!("{e}")));
                    self.db = Some(CinemaDb::default());
                }
            }
        }
    }

    fn save_db(&mut self, ctx: &AppContext) {
        if let Some(db) = &self.db
            && let Err(e) = db.save(&ctx.config_dir)
        {
            self.message = Some(Err(format!("Could not save the cinemas database: {e}")));
        }
    }

    /// Chooses a project (a folder with encrypted DCPs made by KDCP).
    pub fn set_project(&mut self, project: &Path, cpl: Option<Uuid>) {
        self.source_kind = SourceKind::Project;
        self.project = Some(project.to_path_buf());
        if self.out_dir.is_none() || self.out_dir_default {
            self.out_dir = Some(project.join("KDMs"));
            self.out_dir_default = true;
        }
        match kdms::project_cpls(project) {
            Ok(all) => {
                self.cpls = all.into_iter().filter(|c| c.encrypted).collect();
                self.cpl_index = cpl
                    .and_then(|id| self.cpls.iter().position(|c| c.id == id))
                    .unwrap_or(0);
                self.refresh_source();
                if self.cpls.is_empty() {
                    self.source = Some(Err("This project has no encrypted DCP yet. Turn on Encrypted (DCP tab) and make the DCP.".into()));
                }
            }
            Err(e) => self.source = Some(Err(format!("{e:#}"))),
        }
    }

    fn refresh_source(&mut self) {
        self.source = match (
            &self.source_kind,
            &self.project,
            self.cpls.get(self.cpl_index),
        ) {
            (SourceKind::Project, Some(p), Some(c)) => {
                Some(kdms::project_source(p, c).map_err(|e| format!("{e:#}")))
            }
            _ => None,
        };
    }

    fn load_dkdm(&mut self, path: &Path, ctx: &AppContext) {
        self.source_kind = SourceKind::Dkdm;
        self.dkdm = Some(path.to_path_buf());
        self.source = Some(
            kdcp_pipeline::certs::load_or_create_decryption(&ctx.config_dir)
                .map_err(|e| format!("{e:#}"))
                .and_then(|own| {
                    kdms::dkdm_source(path, &own, Timestamp::now()).map_err(|e| format!("{e:#}"))
                }),
        );
    }

    /// Everything the preview and Create need: one entry per checked screen.
    fn plan(&self) -> Vec<(Row, Option<kdms::Recipient>, Option<kdms::Window>)> {
        let Some(db) = &self.db else {
            return Vec::new();
        };
        let source_title = match &self.source {
            Some(Ok(s)) => s.title.clone(),
            _ => String::new(),
        };
        let now = Timestamp::now();
        let mut out = Vec::new();
        for c in &db.cinemas {
            for s in c.screens.iter().filter(|s| self.checked.contains(&s.id)) {
                let mut problems = Vec::new();
                let offset = c.utc_offset_minutes;
                let window = match (
                    window::parse_local(&self.from, offset),
                    window::parse_local(&self.to, offset),
                ) {
                    (Some(a), Some(b)) if b.unix() > a.unix() => {
                        Some(kdms::Window { from: a, to: b })
                    }
                    (Some(_), Some(_)) => {
                        problems.push("the window ends before it starts".to_string());
                        None
                    }
                    _ => {
                        problems.push("dates must look like 2026-10-09 18:00".to_string());
                        None
                    }
                };
                let cert = s.certificate();
                match &cert {
                    None => problems.push("no certificate".into()),
                    Some(cert) => {
                        let sys_now: std::time::SystemTime = std::time::UNIX_EPOCH
                            + std::time::Duration::from_secs(now.unix().max(0) as u64);
                        if sys_now > cert.not_after() {
                            problems.push("the certificate has expired".into());
                        }
                        if let Some(w) = &window {
                            let end = std::time::UNIX_EPOCH
                                + std::time::Duration::from_secs(w.to.unix().max(0) as u64);
                            if end > cert.not_after() && sys_now <= cert.not_after() {
                                problems.push("the KDM outlasts the certificate".into());
                            }
                        }
                    }
                }
                let ok = cert.is_some()
                    && window.is_some()
                    && !problems.iter().any(|p| p.contains("expired"));
                let file = window
                    .map(|w| {
                        output::file_name(
                            &self.template,
                            &KdmFile {
                                cinema: c.name.clone(),
                                screen: s.name.clone(),
                                film: source_title.clone(),
                                from: kdms::ymd(w.from),
                                to: kdms::ymd(w.to),
                                xml: String::new(),
                            },
                        )
                    })
                    .unwrap_or_default();
                let shown = window
                    .map(|w| {
                        format!(
                            "{} → {} ({})",
                            window::format_local(w.from, offset),
                            window::format_local(w.to, offset),
                            window::offset_label(offset)
                        )
                    })
                    .unwrap_or_default();
                out.push((
                    Row {
                        cinema: c.name.clone(),
                        screen: s.name.clone(),
                        file,
                        window: shown,
                        problems,
                        ok,
                    },
                    cert.map(|certificate| kdms::Recipient {
                        cinema: c.name.clone(),
                        screen: s.name.clone(),
                        certificate,
                        trusted_devices: s.trusted_devices.clone(),
                    }),
                    window,
                ));
            }
        }
        out
    }

    /// Builds the KDMs for every ready, checked screen and writes them.
    pub fn create(&mut self, ctx: &mut AppContext) {
        let Some(Ok(source)) = self.source.clone() else {
            self.message = Some(Err(
                "Choose what to unlock first (a project's encrypted DCP, or a DKDM).".into(),
            ));
            return;
        };
        let Some(dir) = self.out_dir.clone() else {
            self.message = Some(Err("Choose an output folder.".into()));
            return;
        };
        let signer: Signer = match kdcp_pipeline::certs::load_or_create_signer(&ctx.config_dir) {
            Ok(s) => s,
            Err(e) => {
                self.message = Some(Err(format!("{e:#}")));
                return;
            }
        };
        let now = Timestamp::now();
        let options = kdms::Options {
            formulation: self.formulation,
            disable_forensic_picture: self.no_forensic_picture,
            disable_forensic_audio: self.no_forensic_audio,
            protect_data_channels: self.protect_data_channels,
        };
        let mut files = Vec::new();
        for (row, recipient, window) in self.plan() {
            let (Some(r), Some(w)) = (recipient, window) else {
                continue;
            };
            if !row.ok {
                continue;
            }
            match kdms::make_kdms(&source, &[r], w, options, &signer, now) {
                Ok(mut f) => files.append(&mut f),
                Err(e) => {
                    self.message = Some(Err(format!("{e:#}")));
                    return;
                }
            }
        }
        if files.is_empty() {
            self.message = Some(Err(
                "Tick at least one screen with a usable certificate.".into()
            ));
            return;
        }
        let opts = OutputOptions {
            template: self.template.clone(),
            folder_per_cinema: self.folder_per_cinema,
            zip_per_cinema: self.zip,
        };
        match output::write(&dir, &files, &opts) {
            Ok(paths) => {
                let msg = format!(
                    "Wrote {} KDM(s) for \"{}\" to {}",
                    files.len(),
                    source.title,
                    dir.display()
                );
                ctx.log(msg.clone());
                self.message = Some(Ok(msg));
                self.written = paths;
            }
            Err(e) => self.message = Some(Err(format!("{}: {e}", dir.display()))),
        }
    }

    fn cinema_tree(&mut self, ui: &mut egui::Ui, t: &Tokens, ctx: &mut AppContext) {
        let mut changed = false;
        let mut delete: Option<Selection> = None;
        let Some(db) = &mut self.db else { return };
        for c in &mut db.cinemas {
            let all: Vec<Uuid> = c.screens.iter().map(|s| s.id).collect();
            let n_checked = all.iter().filter(|id| self.checked.contains(id)).count();
            ui.horizontal(|ui| {
                let mut on = !all.is_empty() && n_checked == all.len();
                let name = c.name.clone();
                let resp = ui
                    .add(egui::Checkbox::without_text(&mut on))
                    .on_hover_text("All screens");
                resp.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Checkbox,
                        true,
                        on,
                        format!("Select all screens of {name}"),
                    )
                });
                if resp.changed() {
                    for id in &all {
                        if on {
                            self.checked.insert(*id);
                        } else {
                            self.checked.remove(id);
                        }
                    }
                }
                let sel = self.selection == Some(Selection::Cinema(c.id));
                if ui
                    .selectable_label(
                        sel,
                        RichText::new(&c.name).family(kdcp_ui::fonts::semibold()),
                    )
                    .clicked()
                {
                    self.selection = Some(Selection::Cinema(c.id));
                }
                ui.label(
                    RichText::new(format!("{n_checked}/{}", all.len()))
                        .small()
                        .color(t.text_faint),
                );
            });
            for s in &c.screens {
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    let mut on = self.checked.contains(&s.id);
                    let name = s.name.clone();
                    let resp = ui.add(egui::Checkbox::without_text(&mut on));
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::Checkbox,
                            true,
                            on,
                            format!("Select screen {name}"),
                        )
                    });
                    if resp.changed() {
                        if on {
                            self.checked.insert(s.id);
                        } else {
                            self.checked.remove(&s.id);
                        }
                    }
                    let sel = self.selection == Some(Selection::Screen(s.id));
                    let label = if s.certificate().is_some() {
                        s.name.clone()
                    } else {
                        format!("{} ⚠", s.name)
                    };
                    if ui.selectable_label(sel, label).clicked() {
                        self.selection = Some(Selection::Screen(s.id));
                    }
                });
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Add cinema").clicked() {
                let c = Cinema {
                    name: "New cinema".into(),
                    ..Cinema::default()
                };
                self.selection = Some(Selection::Cinema(c.id));
                db.cinemas.push(c);
                changed = true;
            }
            let can_add_screen = self.selection.is_some_and(|s| match s {
                Selection::Cinema(_) => true,
                Selection::Screen(id) => db.find_screen(id).is_some(),
            });
            if ui
                .add_enabled(can_add_screen, egui::Button::new("Add screen"))
                .clicked()
            {
                let cinema_id = match self.selection {
                    Some(Selection::Cinema(id)) => Some(id),
                    Some(Selection::Screen(id)) => db.find_screen(id).map(|(c, _)| c.id),
                    None => None,
                };
                if let Some(c) = db.cinemas.iter_mut().find(|c| Some(c.id) == cinema_id) {
                    let s = Screen {
                        name: format!("Screen {}", c.screens.len() + 1),
                        ..Screen::default()
                    };
                    self.selection = Some(Selection::Screen(s.id));
                    c.screens.push(s);
                    changed = true;
                }
            }
            if ui
                .add_enabled(self.selection.is_some(), egui::Button::new("Delete"))
                .clicked()
            {
                delete = self.selection;
            }
        });
        if let Some(d) = delete {
            match d {
                Selection::Cinema(id) => db.cinemas.retain(|c| c.id != id),
                Selection::Screen(id) => db
                    .cinemas
                    .iter_mut()
                    .for_each(|c| c.screens.retain(|s| s.id != id)),
            }
            self.selection = None;
            changed = true;
        }
        if changed {
            self.save_db(ctx);
        }
    }

    fn editor(&mut self, ui: &mut egui::Ui, t: &Tokens, ctx: &mut AppContext) {
        let Some(sel) = self.selection else { return };
        let Some(db) = &mut self.db else { return };
        let mut changed = false;
        match sel {
            Selection::Cinema(id) => {
                let Some(c) = db.cinemas.iter_mut().find(|c| c.id == id) else {
                    return;
                };
                section(ui, t, "Cinema");
                row(ui, t, "Name", |ui| {
                    changed |= ui
                        .add(egui::TextEdit::singleline(&mut c.name).desired_width(200.0))
                        .changed()
                });
                row(ui, t, "Email(s)", |ui| {
                    let mut e = c.emails.join(", ");
                    if ui
                        .add(egui::TextEdit::singleline(&mut e).desired_width(200.0))
                        .changed()
                    {
                        c.emails = e
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        changed = true;
                    }
                });
                row(ui, t, "Time zone", |ui| {
                    let mut hours = c.utc_offset_minutes as f64 / 60.0;
                    if kdcp_ui::widgets::hot_number(ui, t, &mut hours, -12.0..=14.0, 0.25, 2, " h")
                        .changed()
                    {
                        c.utc_offset_minutes = (hours * 60.0).round() as i32;
                        changed = true;
                    }
                    ui.label(
                        RichText::new(window::offset_label(c.utc_offset_minutes))
                            .small()
                            .color(t.text_faint),
                    );
                });
                row(ui, t, "Notes", |ui| {
                    changed |= ui
                        .add(
                            egui::TextEdit::multiline(&mut c.notes)
                                .desired_rows(2)
                                .desired_width(200.0),
                        )
                        .changed()
                });
            }
            Selection::Screen(id) => {
                let Some(s) = db
                    .cinemas
                    .iter_mut()
                    .flat_map(|c| c.screens.iter_mut())
                    .find(|s| s.id == id)
                else {
                    return;
                };
                section(ui, t, "Screen");
                row(ui, t, "Name", |ui| {
                    changed |= ui
                        .add(egui::TextEdit::singleline(&mut s.name).desired_width(200.0))
                        .changed()
                });
                row(ui, t, "Certificate", |ui| {
                    if ui
                        .button("Import…")
                        .on_hover_text("A .pem/.crt file from the screen's server")
                        .clicked()
                        && let Some(f) =
                            kdcp_ui::files::choose_files("Choose the screen's certificate")
                                .into_iter()
                                .next()
                    {
                        match std::fs::read_to_string(&f)
                            .map_err(|e| e.to_string())
                            .and_then(|pem| import_certificate(&pem, std::time::SystemTime::now()))
                        {
                            Ok(imp) if imp.errors.is_empty() => {
                                s.certificate_pem = imp.leaf.to_pem();
                                self.import_note = Some(Ok(if imp.warnings.is_empty() {
                                    "Certificate imported.".into()
                                } else {
                                    format!("Imported, but: {}", imp.warnings.join("; "))
                                }));
                                changed = true;
                            }
                            Ok(imp) => self.import_note = Some(Err(imp.errors.join("; "))),
                            Err(e) => self.import_note = Some(Err(e)),
                        }
                    }
                });
                match s.certificate() {
                    Some(cert) => {
                        let (y, m, d, ..) = Timestamp::from_unix(
                            cert.not_after()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0, |d| d.as_secs() as i64),
                        )
                        .to_utc();
                        ui.label(
                            RichText::new(cert.subject())
                                .small()
                                .monospace()
                                .color(t.text_dim),
                        );
                        ui.label(
                            RichText::new(format!(
                                "thumbprint {} · valid until {y:04}-{m:02}-{d:02}",
                                cert.thumbprint()
                            ))
                            .small()
                            .monospace()
                            .color(t.text_faint),
                        );
                    }
                    None => {
                        ui.label(
                            RichText::new(
                                "No certificate yet: import one to make KDMs for this screen.",
                            )
                            .small()
                            .color(t.warning),
                        );
                    }
                }
                if let Some(n) = &self.import_note {
                    let (text, colour) = match n {
                        Ok(m) => (m.clone(), t.success),
                        Err(m) => (format!("⚠ {m}"), t.danger),
                    };
                    ui.label(RichText::new(text).small().color(colour));
                }
                row(ui, t, "Trusted devices", |ui| {
                    let mut text = s.trusted_devices.join("\n");
                    if ui
                        .add(
                            egui::TextEdit::multiline(&mut text)
                                .desired_rows(2)
                                .desired_width(200.0)
                                .hint_text("thumbprints, one per line"),
                        )
                        .changed()
                    {
                        s.trusted_devices = text
                            .lines()
                            .map(|l| l.trim().to_string())
                            .filter(|l| !l.is_empty())
                            .collect();
                        changed = true;
                    }
                });
                ui.label(
                    RichText::new("Used by “Multiple Modified Transitional 1”.")
                        .small()
                        .color(t.text_faint),
                );
            }
        }
        if changed {
            self.save_db(ctx);
        }
    }

    fn source_panel(&mut self, ui: &mut egui::Ui, t: &Tokens, ctx: &mut AppContext) {
        section(ui, t, "What to unlock");
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.source_kind == SourceKind::Project, "Project")
                .clicked()
            {
                self.source_kind = SourceKind::Project;
                self.refresh_source();
            }
            if ui
                .selectable_label(self.source_kind == SourceKind::Dkdm, "DKDM")
                .clicked()
            {
                self.source_kind = SourceKind::Dkdm;
                self.source = None;
                if let Some(d) = self.dkdm.clone() {
                    self.load_dkdm(&d, ctx);
                }
            }
        });
        match self.source_kind {
            SourceKind::Project => {
                ui.horizontal(|ui| {
                    if ui.button("Choose project…").clicked()
                        && let Some(p) =
                            kdcp_ui::files::choose_folder("Choose the film's project folder")
                    {
                        self.set_project(&p, None);
                    }
                    ui.label(
                        RichText::new(
                            self.project
                                .as_ref()
                                .map_or("none".into(), |p| p.display().to_string()),
                        )
                        .small()
                        .color(t.text_dim),
                    );
                });
                if self.cpls.len() > 1 {
                    let before = self.cpl_index;
                    egui::ComboBox::from_id_salt("cpl")
                        .selected_text(self.cpls[self.cpl_index].title.clone())
                        .show_ui(ui, |ui| {
                            for (i, c) in self.cpls.iter().enumerate() {
                                ui.selectable_value(&mut self.cpl_index, i, &c.title);
                            }
                        });
                    if before != self.cpl_index {
                        self.refresh_source();
                    }
                }
            }
            SourceKind::Dkdm => {
                ui.horizontal(|ui| {
                    if ui.button("Choose DKDM…").clicked()
                        && let Some(f) = kdcp_ui::files::choose_files("Choose a DKDM file")
                            .into_iter()
                            .next()
                    {
                        self.load_dkdm(&f, ctx);
                    }
                    ui.label(
                        RichText::new(
                            self.dkdm
                                .as_ref()
                                .map_or("none".into(), |p| p.display().to_string()),
                        )
                        .small()
                        .color(t.text_dim),
                    );
                });
            }
        }
        match &self.source {
            Some(Ok(s)) => {
                ui.label(
                    RichText::new(format!("✓ “{}”: {} key(s)", s.title, s.keys.len()))
                        .color(t.success),
                );
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("⚠ {e}")).color(t.danger));
            }
            None => {
                ui.label(RichText::new("Choose a project or DKDM.").color(t.text_faint));
            }
        }
    }

    fn settings_panel(&mut self, ui: &mut egui::Ui, t: &Tokens) {
        section(ui, t, "Validity");
        let local = "local time of each cinema";
        row(ui, t, "From", |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.from)
                    .desired_width(150.0)
                    .hint_text("2026-10-09 18:00"),
            )
        });
        row(ui, t, "Until", |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.to)
                    .desired_width(150.0)
                    .hint_text("2026-10-16 18:00"),
            )
        });
        ui.horizontal(|ui| {
            ui.add_space(kdcp_ui::widgets::LABEL_W + 8.0);
            let now = Timestamp::now();
            for (label, days) in [("1 week", 7), ("2 weeks", 14), ("1 month", 30)] {
                if ui.small_button(label).clicked() {
                    self.from = window::format_local(now, 0);
                    self.to = window::format_local(now.add_seconds(days * 86_400), 0);
                }
            }
            ui.label(RichText::new(local).small().color(t.text_faint));
        });
        section(ui, t, "Formulation");
        egui::ComboBox::from_id_salt("formulation")
            .selected_text(self.formulation.label())
            .show_ui(ui, |ui| {
                for f in Formulation::ALL {
                    ui.selectable_value(&mut self.formulation, f, f.label());
                }
            });
        let ok = self.formulation.allows_forensic_flags();
        ui.add_enabled_ui(ok, |ui| {
            ui.checkbox(
                &mut self.no_forensic_picture,
                "Disable forensic marking of the picture",
            );
            ui.checkbox(
                &mut self.no_forensic_audio,
                "Disable forensic marking of the audio",
            );
            ui.checkbox(
                &mut self.protect_data_channels,
                "No audio marks above channel 12",
            )
            .on_hover_text(
                "For DCPs with motion data, a sync signal or sign language video in channels 13 to \
                 15, which marks would damage. Always on when KDCP knows the DCP has immersive \
                 audio or sign language video",
            );
        });
        if !ok {
            ui.label(
                RichText::new("DCI formulations always keep forensic marking on.")
                    .small()
                    .color(t.text_faint),
            );
        }
        section(ui, t, "Output");
        row(ui, t, "Folder", |ui| {
            if ui.button("Choose…").clicked()
                && let Some(d) = kdcp_ui::files::choose_folder("Where to write the KDMs")
            {
                self.out_dir = Some(d);
                self.out_dir_default = false;
            }
            ui.label(
                RichText::new(
                    self.out_dir
                        .as_ref()
                        .map_or("none".into(), |p| p.display().to_string()),
                )
                .small()
                .color(t.text_dim),
            );
        });
        row(ui, t, "File name", |ui| {
            ui.add(egui::TextEdit::singleline(&mut self.template).desired_width(300.0))
        });
        ui.label(
            RichText::new("{film} {cinema} {screen} {from} {to}")
                .small()
                .color(t.text_faint),
        );
        ui.checkbox(&mut self.folder_per_cinema, "A folder per cinema");
        ui.checkbox(&mut self.zip, "A zip per cinema");
    }

    fn preview(&mut self, ui: &mut egui::Ui, t: &Tokens, ctx: &mut AppContext) {
        section(ui, t, "KDMs to make");
        let plan = self.plan();
        if plan.is_empty() {
            ui.label(RichText::new("Tick the screens on the left.").color(t.text_faint));
        }
        egui::ScrollArea::vertical()
            .id_salt("kdm-preview")
            .max_height(220.0)
            .show(ui, |ui| {
                for (r, ..) in &plan {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(if r.ok { "✓" } else { "✗" }).color(if r.ok {
                            t.success
                        } else {
                            t.danger
                        }));
                        ui.label(
                            RichText::new(format!("{} / {}", r.cinema, r.screen))
                                .color(t.text_strong),
                        );
                        ui.label(RichText::new(&r.window).small().color(t.text_dim));
                    });
                    if !r.file.is_empty() {
                        ui.label(
                            RichText::new(format!("    {}", r.file))
                                .small()
                                .monospace()
                                .color(t.text_faint),
                        );
                    }
                    for p in &r.problems {
                        ui.label(RichText::new(format!("    ⚠ {p}")).small().color(t.warning));
                    }
                }
            });
        let ready = plan.iter().filter(|(r, ..)| r.ok).count();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let go = egui::Button::new(
                RichText::new(format!("Create {ready} KDM(s)")).color(t.on_accent),
            )
            .fill(t.accent);
            let can = ready > 0 && matches!(self.source, Some(Ok(_))) && self.out_dir.is_some();
            if ui.add_enabled(can, go).clicked() {
                self.create(ctx);
            }
            if !self.written.is_empty() && ui.button("Show in Finder").clicked() {
                kdcp_ui::jobs::reveal(&self.written[0]);
            }
        });
        match &self.message {
            Some(Ok(m)) => {
                ui.label(RichText::new(format!("✓ {m}")).color(t.success));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("⚠ {e}")).color(t.danger));
            }
            None => {}
        }
    }
}

impl Mode for KdmMode {
    fn id(&self) -> ModeId {
        ModeId::Kdm
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        self.ensure_db(ctx);
        egui::Panel::left("kdm-left")
            .resizable(true)
            .default_size(320.0)
            .size_range(240.0..=480.0)
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(10))
            .show(ui, |ui| {
                section(ui, &t, "Cinemas and screens");
                if self.db.as_ref().is_some_and(|d| d.cinemas.is_empty()) {
                    ui.label(RichText::new("No cinemas yet. Add one, then add its screens and import their certificates.").small().color(t.text_dim));
                }
                egui::ScrollArea::vertical().id_salt("kdm-tree").max_height(260.0).show(ui, |ui| self.cinema_tree(ui, &t, ctx));
                ui.horizontal(|ui| {
                    if ui.small_button("Import database…").clicked()
                        && let Some(f) = kdcp_ui::files::choose_files("Import a cinemas database (JSON)").into_iter().next()
                    {
                        match std::fs::read_to_string(&f).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<CinemaDb>(&t).map_err(|e| e.to_string())) {
                            Ok(other) => {
                                if let Some(db) = &mut self.db {
                                    db.merge(other);
                                }
                                self.save_db(ctx);
                            }
                            Err(e) => self.message = Some(Err(format!("Import failed: {e}"))),
                        }
                    }
                    if ui.small_button("Export database…").clicked()
                        && let (Some(p), Some(db)) = (kdcp_ui::files::save_file("Export the cinemas database", "cinemas.json"), &self.db)
                    {
                        let _ = std::fs::write(p, serde_json::to_string_pretty(db).unwrap_or_default());
                    }
                });
                egui::ScrollArea::vertical().id_salt("kdm-editor").show(ui, |ui| self.editor(ui, &t, ctx));
            });
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(12))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("kdm-centre")
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width().max(vec2(400.0, 0.0).x));
                        self.source_panel(ui, &t, ctx);
                        self.settings_panel(ui, &t);
                        self.preview(ui, &t, ctx);
                    });
            });
    }

    fn on_navigate(&mut self, req: &NavRequest, ctx: &mut AppContext) {
        self.ensure_db(ctx);
        match req {
            NavRequest::MakeKdms { project, cpl } => self.set_project(project, Some(*cpl)),
            NavRequest::MakeKdmsFromDkdm(path) => self.load_dkdm(path, ctx),
            _ => {}
        }
    }
}
