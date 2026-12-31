//! Editing an existing DCP (plan Phase 12): the project is an [`EditJob`] saved as `edit.kdcp`.
//! The monitor plays the source composition; the timeline shows its reels, the reels the edit
//! makes, and the trim handles. The "Changes" tab says what the edit will do, from the same code
//! that does it.

mod monitor;
mod panels;
mod timeline;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::{RichText, vec2};
use kdcp_core::Timestamp;
use kdcp_dcp::cpl::{ContentKind, Rating};
use kdcp_dcp::reader::Dcp;
use kdcp_pipeline::edit::{EditJob, EditOptions, reel_layout};
use kdcp_playback::Composition;
use kdcp_ui::widgets::tab_bar;
use kdcp_ui::{AppContext, Tokens};

use crate::session::History;

/// How long the job must stay unchanged before its description is worked out again.
const SETTLE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Reels,
    Tracks,
    Protection,
    Metadata,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BottomTab {
    #[default]
    Changes,
    Jobs,
}

/// What the panels need to know about the composition being edited.
struct Source {
    /// Titles of the DCP's compositions.
    titles: Vec<String>,
    title: String,
    kind: ContentKind,
    ratings: Vec<Rating>,
    fps: u32,
    durations: Vec<u64>,
    /// (label, frame of the composition).
    markers: Vec<(String, u64)>,
    subtitle_language: Option<String>,
    has_subtitles: bool,
    encrypted: bool,
    interop: bool,
    size: (u32, u32),
    channels: u32,
    /// Assets that are neither in the DCP nor in its references (a version file without its OV).
    missing: usize,
}

impl Source {
    fn length(&self) -> u64 {
        self.durations.iter().sum()
    }

    /// First frame of each reel.
    fn starts(&self) -> Vec<u64> {
        self.durations
            .iter()
            .scan(0, |at, d| {
                let s = *at;
                *at += d;
                Some(s)
            })
            .collect()
    }
}

type Description = Result<Vec<String>, String>;

pub struct EditSession {
    pub dir: PathBuf,
    pub job: EditJob,
    history: History<EditJob>,
    source: Result<Source, String>,
    /// The parts of the job `source` and the monitor were opened with.
    opened: (PathBuf, usize, Vec<PathBuf>, Option<PathBuf>),
    monitor: monitor::Monitor,
    /// Why the KDM could not be used, or how many keys it gave.
    kdm_status: Option<Result<usize, String>>,
    tab: Tab,
    bottom_tab: BottomTab,
    /// The label for the next marker.
    marker_label: String,
    description: Option<Description>,
    /// The job last seen, since when, and whether its description was asked for.
    asked: (EditJob, Instant, bool),
    tx: Sender<(EditJob, Description)>,
    rx: Receiver<(EditJob, Description)>,
}

impl EditSession {
    /// Writes a new edit project for the DCP in `dcp` into the folder `dir`.
    pub fn create(dir: &Path, dcp: &Path) -> anyhow::Result<()> {
        if kdcp_engine::is_project(dir) {
            anyhow::bail!("{} already holds a project", dir.display());
        }
        let opened = Dcp::open(dcp).with_context(|| dcp.display().to_string())?;
        if opened.cpls.is_empty() {
            anyhow::bail!("{} has no composition", dcp.display());
        }
        EditJob {
            dcp: std::fs::canonicalize(dcp)?,
            ..EditJob::default()
        }
        .save(dir)
    }

    pub fn open(dir: &Path, config: &Path) -> anyhow::Result<Self> {
        let job = EditJob::load(dir)?;
        let (tx, rx) = unbounded();
        let mut s = EditSession {
            dir: dir.to_path_buf(),
            history: History::new(&job),
            source: Err(String::new()),
            opened: Default::default(),
            monitor: monitor::Monitor::default(),
            kdm_status: None,
            tab: Tab::default(),
            bottom_tab: BottomTab::default(),
            marker_label: "FFEC".into(),
            description: None,
            asked: (job.clone(), Instant::now(), false),
            job,
            tx,
            rx,
        };
        s.reopen(config);
        Ok(s)
    }

    pub fn name(&self) -> String {
        self.dir
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    }

    pub fn save(&mut self) -> anyhow::Result<()> {
        self.job.save(&self.dir)?;
        self.history.mark_saved(&self.job);
        Ok(())
    }

    pub fn dirty(&self) -> bool {
        self.history.dirty(&self.job)
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self) {
        self.history.undo(&mut self.job);
    }

    pub fn redo(&mut self) {
        self.history.redo(&mut self.job);
    }

    pub fn show_jobs(&mut self) {
        self.bottom_tab = BottomTab::Jobs;
    }

    pub fn toggle_play(&mut self) {
        self.monitor.toggle();
    }

    pub fn step(&mut self, by: i64) {
        let at = self.monitor.position().saturating_add_signed(by);
        self.monitor.seek(at);
    }

    /// Reads the source again after the DCP, composition, references or KDM changed.
    fn reopen(&mut self, config: &Path) {
        self.opened = (
            self.job.dcp.clone(),
            self.job.cpl,
            self.job.options.references.clone(),
            self.job.kdm.clone(),
        );
        self.monitor.close();
        self.kdm_status = None;
        match read_source(&self.job) {
            Ok((source, dcp, id)) => {
                self.source = Ok(source);
                match Composition::open(&dcp, self.job.cpl) {
                    Ok(comp) => {
                        if let Some(kdm) = &self.job.kdm {
                            let keys = kdcp_pipeline::certs::load_or_create_decryption(config)
                                .and_then(|own| {
                                    kdcp_pipeline::kdm::open_kdm(kdm, &own, id, Timestamp::now())
                                });
                            self.kdm_status = Some(match keys {
                                Ok(k) => {
                                    comp.add_keys(&k);
                                    Ok(k.len())
                                }
                                Err(e) => Err(format!("{e:#}")),
                            });
                        }
                        self.monitor.open(comp);
                    }
                    // The edit may still work (a version file without its OV).
                    Err(e) => self.monitor.message = Some(e.to_string()),
                }
            }
            Err(e) => self.source = Err(format!("{e:#}")),
        }
    }

    /// Asks for a new description once the job has settled, on a thread of its own.
    fn describe(&mut self, ctx: &egui::Context, config: &Path) {
        for (job, d) in self.rx.try_iter() {
            if job == self.asked.0 {
                self.description = Some(d);
            }
        }
        if self.asked.0 != self.job {
            self.asked = (self.job.clone(), Instant::now(), false);
        }
        if self.asked.2 {
            if self.description.is_none() {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            return;
        }
        let since = self.asked.1.elapsed();
        if self.description.is_some() && since < SETTLE {
            ctx.request_repaint_after(SETTLE - since);
            return;
        }
        self.asked.2 = true;
        self.description = None;
        let (job, config, tx, ctx) = (
            self.job.clone(),
            config.to_path_buf(),
            self.tx.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let d = job.describe(&config).map_err(|e| format!("{e:#}"));
            let _ = tx.send((job, d));
            ctx.request_repaint();
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        let now = (
            &self.job.dcp,
            self.job.cpl,
            &self.job.options.references,
            &self.job.kdm,
        );
        let was = &self.opened;
        if now != (&was.0, was.1, &was.2, &was.3) {
            self.reopen(&ctx.config_dir);
        }
        self.describe(ui.ctx(), &ctx.config_dir);

        egui::Panel::left("edit-left")
            .resizable(true)
            .default_size(430.0)
            .size_range(320.0..=700.0)
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(8))
            .show(ui, |ui| self.left(ui, &t));
        egui::Panel::bottom("edit-bottom")
            .resizable(true)
            .default_size(260.0)
            .size_range(180.0..=480.0)
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(8))
            .show(ui, |ui| self.bottom(ui, ctx));
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(t.app_bg))
            .show(ui, |ui| self.monitor.ui(ui, &t));
        self.history.end_frame(&self.job);
    }

    fn left(&mut self, ui: &mut egui::Ui, t: &Tokens) {
        let source = match &self.source {
            Ok(s) => s,
            Err(e) => {
                ui.label(RichText::new(format!("⚠ {e}")).color(t.danger));
                if ui.button("Choose the DCP…").clicked()
                    && let Some(d) = kdcp_ui::files::choose_folder("Choose the DCP to edit")
                {
                    self.job.dcp = d;
                }
                return;
            }
        };
        tab_bar(
            ui,
            t,
            &mut self.tab,
            &[
                (Tab::Reels, "Reels"),
                (Tab::Tracks, "Tracks"),
                (Tab::Protection, "Encryption"),
                (Tab::Metadata, "Metadata"),
            ],
        );
        ui.add_space(6.0);
        let position = self.monitor.position();
        egui::ScrollArea::vertical()
            .id_salt("edit-settings")
            .show(ui, |ui| match self.tab {
                Tab::Reels => panels::reels(ui, t, source, &mut self.job.options, position),
                Tab::Tracks => panels::tracks(ui, t, source, &mut self.job.options),
                Tab::Protection => {
                    panels::protection(ui, t, source, &mut self.job, &self.kdm_status, &self.dir)
                }
                Tab::Metadata => panels::metadata(
                    ui,
                    t,
                    source,
                    &mut self.job,
                    position,
                    &mut self.marker_label,
                ),
            });
    }

    fn bottom(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        if let Ok(source) = &self.source {
            let layout = reel_layout(&source.durations, source.fps, &self.job.options);
            ui.allocate_ui(vec2(ui.available_width(), 110.0), |ui| {
                let seek = timeline::ui(
                    ui,
                    &t,
                    source,
                    layout.as_deref().ok(),
                    &mut self.job.options,
                    self.monitor.position(),
                );
                if let Some(f) = seek {
                    self.monitor.seek(f);
                }
            });
        }
        ui.add_space(4.0);
        tab_bar(
            ui,
            &t,
            &mut self.bottom_tab,
            &[(BottomTab::Changes, "Changes"), (BottomTab::Jobs, "Jobs")],
        );
        egui::ScrollArea::vertical()
            .id_salt("edit-bottom-scroll")
            .show(ui, |ui| match self.bottom_tab {
                BottomTab::Changes => match &self.description {
                    None => {
                        ui.label(RichText::new("Checking…").color(t.text_faint));
                    }
                    Some(Ok(lines)) => {
                        for l in lines {
                            ui.label(RichText::new(format!("• {l}")).color(t.text));
                        }
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(format!("⚠ {e}")).color(t.danger));
                    }
                },
                BottomTab::Jobs => {
                    if ctx.jobs.is_empty() {
                        ui.label(RichText::new("No jobs yet.").color(t.text_faint));
                    }
                    kdcp_ui::jobs::job_list(ui, ctx);
                }
            });
    }
}

/// Opens the job's composition: what the panels show, the DCP with its references' assets, and
/// the composition's id.
fn read_source(job: &EditJob) -> anyhow::Result<(Source, Dcp, kdcp_core::Uuid)> {
    let mut dcp = Dcp::open(&job.dcp).with_context(|| job.dcp.display().to_string())?;
    let cpl = dcp
        .cpls
        .get(job.cpl)
        .with_context(|| format!("the DCP has no composition #{}", job.cpl))?
        .cpl
        .clone();
    for r in &job.options.references {
        let other = Dcp::open(r).with_context(|| r.display().to_string())?;
        dcp.assets.extend(other.assets);
    }
    let picture = cpl.reels.iter().find_map(|r| r.picture.as_ref());
    let assets = || {
        cpl.reels.iter().flat_map(|r| {
            r.picture
                .iter()
                .map(|p| &p.asset)
                .chain(&r.sound)
                .chain(&r.subtitle)
        })
    };
    let describe = |id: Option<kdcp_core::Uuid>| {
        id.and_then(|id| dcp.assets.get(&id))
            .and_then(|p| kdcp_mxf::TrackFile::open(p).ok())
            .map(|f| f.descriptor().clone())
    };
    let size = match describe(picture.map(|p| p.asset.id)) {
        Some(kdcp_mxf::Descriptor::Picture { width, height, .. }) => (width, height),
        _ => (0, 0),
    };
    let sound = cpl.reels.iter().find_map(|r| r.sound.as_ref());
    let channels = match describe(sound.map(|s| s.id)) {
        Some(kdcp_mxf::Descriptor::Sound { channels, .. }) => channels,
        _ => 0,
    };
    let mut markers = Vec::new();
    let mut start = 0;
    for r in &cpl.reels {
        for m in r.markers.iter().flat_map(|m| &m.markers) {
            markers.push((m.label.clone(), start + m.offset));
        }
        start += r.duration();
    }
    let source = Source {
        titles: dcp
            .cpls
            .iter()
            .map(|c| c.cpl.content_title.clone())
            .collect(),
        title: cpl.content_title.clone(),
        kind: cpl.content_kind,
        ratings: cpl.ratings.clone(),
        fps: picture.map_or(24, |p| p.asset.edit_rate.0),
        durations: cpl.reels.iter().map(|r| r.duration()).collect(),
        markers,
        subtitle_language: cpl.reels.iter().find_map(|r| r.subtitle_language.clone()),
        has_subtitles: cpl.reels.iter().any(|r| r.subtitle.is_some()),
        encrypted: assets().any(|a| a.key_id.is_some()),
        interop: dcp.standard == kdcp_dcp::Standard::Interop,
        size,
        channels,
        missing: assets().filter(|a| !dcp.assets.contains_key(&a.id)).count(),
    };
    Ok((source, dcp, cpl.id))
}

/// Joins or separates source reels `reel` and `reel + 1` (1-based) in a list of joined runs.
fn set_joined(opts: &mut EditOptions, reel: usize, joined: bool) {
    // Boundary n lies between reels n and n + 1.
    let mut bounds: Vec<usize> = opts.join.iter().flat_map(|&(a, b)| a..b).collect();
    bounds.retain(|b| *b != reel);
    if joined {
        bounds.push(reel);
    }
    bounds.sort_unstable();
    bounds.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for b in bounds {
        match runs.last_mut() {
            Some(r) if r.1 == b => r.1 = b + 1,
            _ => runs.push((b, b + 1)),
        }
    }
    opts.join = runs;
}

fn is_joined(opts: &EditOptions, reel: usize) -> bool {
    opts.join.iter().any(|&(a, b)| (a..b).contains(&reel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_are_runs_of_reels() {
        let mut o = EditOptions::default();
        set_joined(&mut o, 1, true);
        set_joined(&mut o, 3, true);
        assert_eq!(o.join, [(1, 2), (3, 4)]);
        set_joined(&mut o, 2, true);
        assert_eq!(o.join, [(1, 4)]);
        assert!(is_joined(&o, 2) && !is_joined(&o, 4));
        set_joined(&mut o, 2, false);
        assert_eq!(o.join, [(1, 2), (3, 4)]);
    }
}
