//! KDCP Player mode (plan §7.4): open DCPs (several folders for OV + VF), choose a CPL, load a
//! KDM, play with transport and a scrub bar, inspect the composition and verify it.

mod info;
mod transport;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::{RichText, TextureHandle, TextureOptions, vec2};
use kdcp_core::Timestamp;
use kdcp_crypto::Signer;
use kdcp_dcp::reader::Dcp;
use kdcp_dcp::verify::Report;
use kdcp_engine::{Command, CommandResult};
use kdcp_kdm::Kdm;
use kdcp_playback::{
    Composition, CplInfo, Display, Options, Playback, Quality, SignPicture, SignView, list_cpls,
    open_dcp,
};
use kdcp_ui::{AppContext, Mode, ModeId, NavRequest};

/// A screener export running on its own thread.
struct ExportJob {
    path: PathBuf,
    done: Arc<AtomicU64>,
    total: u64,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<(), String>>,
}

pub struct PlayerMode {
    export: Option<ExportJob>,
    export_status: Option<Result<String, String>>,
    /// Folders opened, in order (OV first, then VFs).
    folders: Vec<PathBuf>,
    dcp: Option<Dcp>,
    cpls: Vec<CplInfo>,
    selected: Option<usize>,
    playback: Option<Playback>,
    texture: Option<TextureHandle>,
    /// The composition's sign language video, and the picture of it on screen.
    sign: Option<SignView>,
    sign_texture: Option<TextureHandle>,
    sign_shown: Option<Arc<SignPicture>>,
    player_cert: Option<Signer>,
    kdm_status: Option<Result<String, String>>,
    verify_rx: Receiver<(PathBuf, Report)>,
    verify_tx: Sender<(PathBuf, Report)>,
    verifying: bool,
    report: Option<(PathBuf, Report)>,
    error: Option<String>,
    quality: Quality,
    display: Display,
    subtitles: bool,
    show_sign: bool,
    looping: bool,
    one_to_one: bool,
    fullscreen: bool,
    scrubbing: Option<bool>,
    /// Meter hold values (linear peak), decaying between frames.
    levels: Vec<f32>,
    subtitle_status: Option<Result<String, String>>,
}

impl Default for PlayerMode {
    fn default() -> Self {
        let (verify_tx, verify_rx) = unbounded();
        PlayerMode {
            export: None,
            export_status: None,
            folders: Vec::new(),
            dcp: None,
            cpls: Vec::new(),
            selected: None,
            playback: None,
            texture: None,
            sign: None,
            sign_texture: None,
            sign_shown: None,
            player_cert: None,
            kdm_status: None,
            verify_rx,
            verify_tx,
            verifying: false,
            report: None,
            error: None,
            quality: Quality::Auto,
            display: Display::Rec709,
            subtitles: true,
            show_sign: true,
            looping: false,
            one_to_one: false,
            fullscreen: false,
            scrubbing: None,
            levels: Vec::new(),
            subtitle_status: None,
        }
    }
}

/// Adds `other`'s assets and compositions to `base` (OV + VF).
fn merge(base: &mut Dcp, other: Dcp) {
    base.assets.extend(other.assets);
    base.pkls.extend(other.pkls);
    base.cpls.extend(other.cpls);
}

/// Draws the signer in the lower right corner of `picture`, a third of its height.
fn paint_sign(painter: &egui::Painter, tex: &TextureHandle, picture: egui::Rect) {
    let h = picture.height() / 3.0;
    let size = vec2(h * tex.size_vec2().x / tex.size_vec2().y.max(1.0), h);
    let margin = picture.height() * 0.03;
    let rect =
        egui::Rect::from_min_size(picture.right_bottom() - size - vec2(margin, margin), size);
    painter.image(
        tex.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

impl PlayerMode {
    /// The loaded compositions (for tests).
    pub fn cpls(&self) -> &[CplInfo] {
        &self.cpls
    }

    pub fn playback(&self) -> Option<&Playback> {
        self.playback.as_ref()
    }

    /// Opens DCP folders. A single `.mxf` opens the folder around it.
    pub fn open(&mut self, paths: &[PathBuf], ctx: &mut AppContext) {
        self.error = None;
        let mut folders = Vec::new();
        for p in paths {
            let dir = if p.is_dir() {
                p.clone()
            } else {
                p.parent().map(Path::to_path_buf).unwrap_or_default()
            };
            if !dir.join("ASSETMAP.xml").is_file() && !dir.join("ASSETMAP").is_file() {
                self.error = Some(format!(
                    "{} is not a DCP folder (no ASSETMAP)",
                    dir.display()
                ));
                return;
            }
            folders.push(dir);
        }
        let mut merged: Option<Dcp> = None;
        for f in &folders {
            match open_dcp(f) {
                Ok(d) => match &mut merged {
                    Some(m) => merge(m, d),
                    None => merged = Some(d),
                },
                Err(e) => {
                    self.error = Some(e.to_string());
                    return;
                }
            }
        }
        let Some(dcp) = merged else { return };
        self.playback = None;
        self.texture = None;
        self.clear_sign();
        self.cpls = list_cpls(&dcp);
        self.dcp = Some(dcp);
        self.folders = folders;
        self.kdm_status = None;
        self.report = None;
        ctx.log(format!("Opened DCP {}", self.folders[0].display()));
        self.select(0, ctx);
    }

    fn select(&mut self, index: usize, ctx: &mut AppContext) {
        self.playback = None;
        self.texture = None;
        self.clear_sign();
        let Some(dcp) = &self.dcp else { return };
        self.selected = Some(index);
        match Composition::open(dcp, index) {
            Ok(comp) => {
                let comp = Arc::new(comp);
                self.sign = SignView::new(comp.clone());
                let mut pb = Playback::new(comp, self.options());
                pb.seek(0);
                self.playback = Some(pb);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e.to_string());
                ctx.log(format!("Could not open composition: {e}"));
            }
        }
    }

    fn options(&self) -> Options {
        Options {
            quality: self.quality,
            display: self.display,
            subtitles: self.subtitles,
            ..Options::default()
        }
    }

    fn cert(&mut self, ctx: &AppContext) -> Option<&Signer> {
        if self.player_cert.is_none() {
            match kdcp_pipeline::certs::load_or_create_decryption(&ctx.config_dir) {
                Ok(c) => self.player_cert = Some(c),
                Err(e) => {
                    self.error = Some(format!("The player certificate is unavailable: {e:#}"))
                }
            }
        }
        self.player_cert.as_ref()
    }

    /// Loads a KDM: checks its signature, our certificate, the composition and the dates, then
    /// gives the keys to the player.
    pub fn load_kdm(&mut self, path: &Path, ctx: &mut AppContext) {
        let result = (|| -> Result<String, String> {
            let xml =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let kdm = Kdm::parse(&xml).map_err(|e| e.to_string())?;
            let cpl_id = self.selected.and_then(|i| self.cpls.get(i)).map(|c| c.id);
            let cert = self.cert(ctx).ok_or("no player certificate")?.clone();
            kdm.validate(cert.chain.leaf(), cpl_id, Timestamp::now())
                .map_err(|e| e.to_string())?;
            let keys = kdm.decrypt(&cert.key).map_err(|e| e.to_string())?;
            let comp = self
                .playback
                .as_ref()
                .map(|p| p.composition().clone())
                .ok_or("open a DCP first")?;
            comp.add_keys(&keys);
            let (b, a) = (kdm.not_valid_before, kdm.not_valid_after);
            Ok(format!(
                "KDM accepted: {} key(s), valid {b} to {a}",
                keys.len()
            ))
        })();
        match &result {
            Ok(m) => ctx.log(m.clone()),
            Err(e) => ctx.log(format!("KDM rejected: {e}")),
        }
        self.kdm_status = Some(result);
        if let Some(p) = &self.playback {
            p.keys_changed();
            if let Some(v) = &self.sign {
                v.reload();
            }
        }
    }

    /// Loads an SRT, ASS or DCP subtitle file on top of the composition.
    pub fn add_subtitles(&mut self, path: &Path, ctx: &mut AppContext) {
        let result = (|| -> Result<String, String> {
            let comp = self
                .playback
                .as_ref()
                .map(|p| p.composition().clone())
                .ok_or("open a DCP first")?;
            let subs = kdcp_subs::Subtitles::load(path).map_err(|e| e.to_string())?;
            let n = subs.entries.len();
            comp.add_external_subtitles(subs);
            Ok(format!("{}: {n} subtitle(s)", path.display()))
        })();
        match &result {
            Ok(m) => ctx.log(format!("Added subtitles: {m}")),
            Err(e) => ctx.log(format!("Subtitles rejected: {e}")),
        }
        self.subtitle_status = Some(result);
        if let Some(p) = &self.playback {
            p.keys_changed();
        }
    }

    fn subtitles_ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        kdcp_ui::widgets::section(ui, &t, "Subtitles");
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.playback.is_some(), egui::Button::new("Add subtitles…"))
                .on_hover_text("Show an SRT, ASS or DCP subtitle XML file over this composition")
                .clicked()
                && let Some(f) = kdcp_ui::files::choose_files("Choose a subtitle file")
                    .into_iter()
                    .next()
            {
                self.add_subtitles(&f, ctx);
            }
            if ui
                .add_enabled(self.playback.is_some(), egui::Button::new("Remove added"))
                .clicked()
                && let Some(p) = &self.playback
            {
                p.composition().clear_external_subtitles();
                p.keys_changed();
                self.subtitle_status = None;
            }
        });
        match &self.subtitle_status {
            Some(Ok(m)) => {
                ui.label(RichText::new(m).small().color(t.success));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("⚠ {e}")).small().color(t.danger));
            }
            None => {}
        }
    }

    /// Per-channel peak meters with hold and decay (dBFS, −60…0).
    fn meters_ui(&mut self, ui: &mut egui::Ui, t: kdcp_ui::Tokens) {
        let Some(p) = &self.playback else { return };
        if !p.composition().has_sound() {
            return;
        }
        let now = p.levels().unwrap_or_default();
        if self.levels.len() != now.len() {
            self.levels = vec![0.0; now.len()];
        }
        let playing = p.is_playing();
        for (hold, new) in self.levels.iter_mut().zip(&now) {
            // Fall by about 20 dB per second; rise instantly.
            *hold = if *new >= *hold { *new } else { *hold * 0.93 };
        }
        kdcp_ui::widgets::section(ui, &t, "Sound levels");
        const NAMES: [&str; 16] = [
            "L", "R", "C", "LFE", "Ls", "Rs", "HI", "VI", "9", "10", "BsL", "BsR", "Mot", "Sync",
            "Sign", "16",
        ];
        let to_frac = |v: f32| ((20.0 * v.max(1e-6).log10() + 60.0) / 60.0).clamp(0.0, 1.0);
        for (i, hold) in self.levels.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [34.0, 14.0],
                    egui::Label::new(RichText::new(NAMES.get(i).copied().unwrap_or("")).small()),
                );
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(180.0, 8.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 2.0, t.field_bg);
                let frac = to_frac(*hold);
                let mut bar = rect;
                bar.set_width(rect.width() * frac);
                let colour = if *hold >= 0.9999 {
                    t.danger
                } else if frac > 0.85 {
                    t.warning
                } else {
                    t.success
                };
                ui.painter().rect_filled(bar, 2.0, colour);
            });
        }
        if playing {
            ui.ctx().request_repaint();
        }
    }

    fn export_certificate(&mut self, ctx: &mut AppContext) {
        let Some(pem) = self.cert(ctx).map(|c| c.chain.leaf().to_pem()) else {
            return;
        };
        let Some(path) =
            kdcp_ui::files::save_file("Export the player certificate", "kdcp-player.pem")
        else {
            return;
        };
        match std::fs::write(&path, pem) {
            Ok(()) => ctx.log(format!(
                "Exported the player certificate to {}",
                path.display()
            )),
            Err(e) => self.error = Some(format!("{}: {e}", path.display())),
        }
    }

    fn verify(&mut self, ctx: &AppContext) {
        let Some(first) = self.folders.first().cloned() else {
            return;
        };
        self.verifying = true;
        // With several folders (OV + VF) each is verified with the others as references, so a
        // version file's borrowed assets are checked against their OV.
        let folders = self.folders.clone();
        let (engine, tx) = (ctx.engine.clone(), self.verify_tx.clone());
        std::thread::spawn(move || {
            let mut merged = Report::default();
            for dir in &folders {
                let references = folders.iter().filter(|f| *f != dir).cloned().collect();
                let Ok(CommandResult::Verified(r)) = engine.command(Command::Verify {
                    dir: dir.clone(),
                    references,
                    check_hashes: true,
                }) else {
                    continue;
                };
                for mut f in r.findings {
                    if folders.len() > 1 {
                        let name = dir
                            .file_name()
                            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                        f.message = format!("{name}: {}", f.message);
                    }
                    merged.findings.push(f);
                }
            }
            // "no problems found" only stands when nothing else was found.
            if merged.findings.iter().any(|f| f.code != "ok") {
                merged.findings.retain(|f| f.code != "ok");
            } else {
                merged.findings.truncate(1);
            }
            let _ = tx.send((first, merged));
        });
    }

    /// Uploads a new frame to the texture.
    fn show(&mut self, ctx: &egui::Context, frame: &kdcp_playback::Frame) {
        let img = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        match &mut self.texture {
            Some(t) => t.set(img, TextureOptions::LINEAR),
            None => {
                self.texture = Some(ctx.load_texture("kdcp-player", img, TextureOptions::LINEAR))
            }
        }
    }

    fn clear_sign(&mut self) {
        (self.sign, self.sign_texture, self.sign_shown) = (None, None, None);
    }

    /// Takes the signer's picture for the frame on screen.
    fn update_sign(&mut self, ctx: &egui::Context) {
        let (Some(v), Some(p)) = (&self.sign, &self.playback) else {
            return;
        };
        let picture = self
            .show_sign
            .then(|| v.picture(p.current().map_or(p.position(), |f| f.index)))
            .flatten();
        let same = match (&picture, &self.sign_shown) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        if let Some(p) = &picture {
            let img = egui::ColorImage::from_rgba_unmultiplied(
                [p.width as usize, p.height as usize],
                &p.rgba,
            );
            match &mut self.sign_texture {
                Some(t) => t.set(img, TextureOptions::LINEAR),
                None => {
                    self.sign_texture =
                        Some(ctx.load_texture("kdcp-sign", img, TextureOptions::LINEAR));
                }
            }
        }
        self.sign_shown = picture;
    }

    /// The signer to draw over the picture, if there is one now.
    fn sign_picture(&self) -> Option<TextureHandle> {
        self.sign_shown.as_ref()?;
        self.sign_texture.clone()
    }

    fn handle_drops(&mut self, ui: &egui::Ui, ctx: &mut AppContext) {
        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        let (kdms, dcps): (Vec<_>, Vec<_>) = dropped.into_iter().partition(|p| {
            p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")) && p.is_file()
        });
        if !dcps.is_empty() {
            self.open(&dcps, ctx);
        }
        for k in kdms {
            self.load_kdm(&k, ctx);
        }
    }

    fn shortcuts(&mut self, ui: &egui::Ui) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let pressed = |k: egui::Key| ui.input(|i| i.key_pressed(k));
        let Some(p) = &mut self.playback else { return };
        if pressed(egui::Key::Space) {
            p.toggle();
        }
        let pos = p.position();
        if pressed(egui::Key::ArrowLeft) {
            p.seek(pos.saturating_sub(1));
        }
        if pressed(egui::Key::ArrowRight) {
            p.seek(pos + 1);
        }
        if pressed(egui::Key::Home) {
            p.seek(0);
        }
        if pressed(egui::Key::F) {
            self.fullscreen = !self.fullscreen;
        }
    }

    fn fullscreen_window(&mut self, ui: &egui::Ui) {
        if !self.fullscreen {
            return;
        }
        let tex = self.texture.clone();
        let sign = self.sign_picture();
        let mut close = false;
        let aspect = self
            .playback
            .as_ref()
            .map(|p| p.composition())
            .map(|c| c.width as f32 / c.height.max(1) as f32);
        ui.ctx().show_viewport_immediate(
            egui::ViewportId::from_hash_of("kdcp-player-fullscreen"),
            egui::ViewportBuilder::default()
                .with_title("KDCP Player")
                .with_fullscreen(true)
                .with_decorations(false),
            |ui, _| {
                egui::CentralPanel::no_frame()
                    .frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
                    .show(ui, |ui| {
                        if let (Some(t), Some(a)) = (&tex, aspect) {
                            let avail = ui.available_size();
                            let size = if avail.x / avail.y > a {
                                vec2(avail.y * a, avail.y)
                            } else {
                                vec2(avail.x, avail.x / a)
                            };
                            let rect = egui::Rect::from_center_size(ui.max_rect().center(), size);
                            ui.painter().image(
                                t.id(),
                                rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                egui::Color32::WHITE,
                            );
                            if let Some(s) = &sign {
                                paint_sign(ui.painter(), s, rect);
                            }
                        }
                    });
                if ui.input(|i| {
                    i.key_pressed(egui::Key::Escape)
                        || i.key_pressed(egui::Key::F)
                        || i.viewport().close_requested()
                }) {
                    close = true;
                }
                ui.ctx().request_repaint();
            },
        );
        if close {
            self.fullscreen = false;
        }
    }
}

impl Mode for PlayerMode {
    fn id(&self) -> ModeId {
        ModeId::Player
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        for r in self.verify_rx.try_iter().collect::<Vec<_>>() {
            self.verifying = false;
            self.report = Some(r);
        }
        self.handle_drops(ui, ctx);
        self.shortcuts(ui);
        // Advance the clock and take a new frame; loop at the end.
        let was_playing = self.playback.as_ref().is_some_and(Playback::is_playing);
        let fresh = self.playback.as_mut().and_then(Playback::tick);
        if let Some(f) = fresh {
            self.show(ui.ctx(), &f);
        }
        self.update_sign(ui.ctx());
        if let Some(p) = &mut self.playback
            && was_playing
            && !p.is_playing()
            && self.looping
        {
            p.seek(0);
            p.play();
        }
        match &self.playback {
            Some(p) if p.is_playing() => ui.ctx().request_repaint(),
            // Paused: keep polling while a frame is still being decoded (seek, quality change).
            Some(p) if p.current().is_none() || self.scrubbing.is_some() => {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(16));
            }
            Some(_) => ui
                .ctx()
                .request_repaint_after(std::time::Duration::from_millis(100)),
            None => {}
        }

        egui::Panel::left("player-left")
            .resizable(true)
            .default_size(340.0)
            .size_range(260.0..=520.0)
            .frame(egui::Frame::NONE.fill(t.panel_bg).inner_margin(10))
            .show(ui, |ui| self.side_panel(ui, ctx));
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(t.app_bg))
            .show(ui, |ui| self.centre(ui, ctx));
        self.report_window(ui, ctx);
        self.fullscreen_window(ui);
    }

    fn on_navigate(&mut self, req: &NavRequest, ctx: &mut AppContext) {
        match req {
            NavRequest::OpenDcp(paths) => self.open(paths, ctx),
            NavRequest::LoadKdm(path) => self.load_kdm(path, ctx),
            _ => {}
        }
    }
}

impl PlayerMode {
    /// Asks for a file name and exports the open composition in the background.
    fn start_export(&mut self) {
        let Some(comp) = self.playback.as_ref().map(|p| p.composition().clone()) else {
            return;
        };
        let Some(path) = kdcp_ui::files::save_file("Export video", "screener.mp4") else {
            return;
        };
        let format = if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mov"))
        {
            kdcp_export::Format::ProRes
        } else {
            kdcp_export::Format::Mp4
        };
        let (done, cancel) = (
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, rx) = unbounded();
        let (d, c, out) = (done.clone(), cancel.clone(), path.clone());
        let total = comp.frames;
        std::thread::spawn(move || {
            let r = kdcp_export::export(
                &comp,
                &out,
                &kdcp_export::ExportOptions {
                    format,
                    ..Default::default()
                },
                &|n, _| d.store(n, Ordering::Relaxed),
                &|| c.load(Ordering::Relaxed),
            );
            if r.is_err() {
                let _ = std::fs::remove_file(&out);
            }
            let _ = tx.send(r.map_err(|e| e.to_string()));
        });
        self.export_status = None;
        self.export = Some(ExportJob {
            path,
            done,
            total,
            cancel,
            result: rx,
        });
    }

    fn export_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(job) = &self.export {
            if let Ok(r) = job.result.try_recv() {
                self.export_status = Some(r.map(|()| format!("Exported {}", job.path.display())));
                self.export = None;
            } else {
                let frac = job.done.load(Ordering::Relaxed) as f32 / job.total.max(1) as f32;
                ui.horizontal(|ui| {
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(140.0)
                            .show_percentage(),
                    );
                    if ui.button("Cancel").clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(200));
            }
        }
        match &self.export_status {
            Some(Ok(m)) => {
                ui.label(m);
            }
            Some(Err(e)) => {
                ui.colored_label(egui::Color32::LIGHT_RED, format!("Export failed: {e}"));
            }
            None => {}
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Open DCP…").clicked()
                && let Some(d) = kdcp_ui::files::choose_folder("Open a DCP folder")
            {
                self.open(&[d], ctx);
            }
            if ui
                .add_enabled(self.dcp.is_some(), egui::Button::new("Add VF…"))
                .on_hover_text("Add a version-file DCP that refers to the opened original")
                .clicked()
                && let Some(d) = kdcp_ui::files::choose_folder("Add a DCP folder (VF)")
            {
                let mut all = self.folders.clone();
                all.push(d);
                self.open(&all, ctx);
            }
        });
        if let Some(e) = &self.error {
            ui.add_space(4.0);
            ui.label(RichText::new(format!("⚠ {e}")).color(t.danger));
        }
        if self.dcp.is_none() {
            ui.add_space(24.0);
            ui.label(RichText::new("Open a DCP folder, or drop one here.").color(t.text_dim));
            ui.label(
                RichText::new("Drop a KDM (.xml) to unlock an encrypted DCP.")
                    .small()
                    .color(t.text_faint),
            );
            return;
        }
        ui.add_space(8.0);
        kdcp_ui::widgets::section(ui, &t, "Compositions");
        let mut pick = None;
        for (i, c) in self.cpls.iter().enumerate() {
            let label = format!(
                "{}  ({} fr{})",
                c.title,
                c.frames,
                if c.encrypted { ", encrypted" } else { "" }
            );
            if ui
                .selectable_label(self.selected == Some(i), label)
                .clicked()
            {
                pick = Some(i);
            }
        }
        if let Some(i) = pick {
            self.select(i, ctx);
        }

        kdcp_ui::widgets::section(ui, &t, "Keys");
        let encrypted = self
            .selected
            .and_then(|i| self.cpls.get(i))
            .is_some_and(|c| c.encrypted);
        let missing = self
            .playback
            .as_ref()
            .map_or(0, |p| p.composition().missing_keys().len());
        if encrypted {
            if missing > 0 {
                ui.label(
                    RichText::new(format!("🔒 {missing} key(s) needed: load a KDM."))
                        .color(t.warning),
                );
            } else {
                ui.label(RichText::new("🔓 Unlocked").color(t.success));
            }
        } else {
            ui.label(RichText::new("Not encrypted").color(t.text_dim));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.playback.is_some(), egui::Button::new("Load KDM…"))
                .clicked()
                && let Some(f) = kdcp_ui::files::choose_files("Choose a KDM")
                    .into_iter()
                    .next()
            {
                self.load_kdm(&f, ctx);
            }
            if ui
                .add_enabled(
                    self.playback.is_some() && self.export.is_none(),
                    egui::Button::new("Export video…"),
                )
                .on_hover_text("Write an MP4 (H.264) or ProRes screener of this composition")
                .clicked()
            {
                self.start_export();
            }
            if ui
                .button("Export certificate…")
                .on_hover_text("Give this to whoever makes KDMs for this player")
                .clicked()
            {
                self.export_certificate(ctx);
            }
        });
        self.export_ui(ui);
        if encrypted {
            // We can make KDMs when this DCP sits in one of our projects (the folder above holds
            // keys.kdcp).
            let project = self
                .folders
                .first()
                .and_then(|f| f.parent())
                .filter(|p| p.join("keys.kdcp").is_file())
                .map(Path::to_path_buf);
            let cpl = self.selected.and_then(|i| self.cpls.get(i)).map(|c| c.id);
            let button = ui.add_enabled(
                project.is_some(),
                egui::Button::new("Make KDM for this DCP…"),
            );
            if project.is_none() {
                button.on_disabled_hover_text(
                    "Only possible when KDCP made this DCP (its project holds the keys); or use a DKDM in KDM mode",
                );
            } else if button.clicked()
                && let (Some(project), Some(cpl)) = (project, cpl)
            {
                ctx.nav.push(NavRequest::MakeKdms { project, cpl });
            }
        }
        match &self.kdm_status {
            Some(Ok(m)) => {
                ui.label(RichText::new(m).small().color(t.success));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("⚠ {e}")).small().color(t.danger));
            }
            None => {}
        }
        if let Some(c) = self.cert(ctx) {
            let thumb = c.chain.leaf().thumbprint();
            ui.label(
                RichText::new(format!("Player certificate {thumb}"))
                    .small()
                    .monospace()
                    .color(t.text_faint),
            );
        }

        self.subtitles_ui(ui, ctx);
        self.meters_ui(ui, t);

        kdcp_ui::widgets::section(ui, &t, "Verify");
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.verifying, egui::Button::new("Verify DCP"))
                .clicked()
            {
                self.verify(ctx);
            }
            if let [dir] = &self.folders[..]
                && ui
                    .button("Edit…")
                    .on_hover_text("Trim, re-reel, re-encode, encrypt or subtitle this DCP")
                    .clicked()
            {
                ctx.nav.push(NavRequest::EditDcp(dir.clone()));
            }
            if self.verifying {
                ui.spinner();
                ui.label(RichText::new("checking hashes…").small().color(t.text_dim));
            }
        });
        if let Some((_, r)) = &self.report {
            let (e, w) = (r.errors().count(), r.findings.len() - r.errors().count());
            let colour = if e > 0 {
                t.danger
            } else if w > 0 {
                t.warning
            } else {
                t.success
            };
            ui.label(
                RichText::new(format!("{e} error(s), {w} other finding(s)"))
                    .small()
                    .color(colour),
            );
        }

        egui::ScrollArea::vertical()
            .id_salt("player-info")
            .show(ui, |ui| {
                if let (Some(pb), Some(i)) = (&self.playback, self.selected)
                    && let Some(c) = self.cpls.get(i)
                {
                    info::show(ui, &t, pb.composition(), c);
                }
            });
    }

    fn centre(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext) {
        let t = ctx.tokens;
        let sign = self.sign_picture();
        let Some(pb) = &mut self.playback else {
            kdcp_ui::mode::empty_state(ui, ctx, "Player", "Open a DCP to play it.");
            return;
        };
        let comp = pb.composition().clone();
        let bar_h = 96.0;
        let avail = ui.available_size() - vec2(0.0, bar_h);
        let aspect = comp.width as f32 / comp.height.max(1) as f32;
        let (area, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), avail.y.max(50.0)),
            egui::Sense::click(),
        );
        ui.painter().rect_filled(area, 0.0, egui::Color32::BLACK);
        if let Some(tex) = &self.texture {
            let size = if self.one_to_one {
                vec2(comp.width as f32, comp.height as f32) / ui.ctx().pixels_per_point()
            } else if area.width() / area.height() > aspect {
                vec2(area.height() * aspect, area.height())
            } else {
                vec2(area.width(), area.width() / aspect)
            };
            let rect = egui::Rect::from_center_size(area.center(), size);
            ui.painter().with_clip_rect(area).image(
                tex.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            if let Some(s) = &sign {
                paint_sign(&ui.painter().with_clip_rect(area), s, rect);
            }
        }
        if let Some(e) = pb.error() {
            let msg = if e.contains("KDM") {
                "🔒 Encrypted: load a KDM to play".to_string()
            } else {
                e
            };
            ui.painter().text(
                area.center(),
                egui::Align2::CENTER_CENTER,
                msg,
                egui::FontId::proportional(16.0),
                t.warning,
            );
        }
        transport::bar(self, ui, &t, &comp);
    }

    fn report_window(&mut self, ui: &egui::Ui, ctx: &AppContext) {
        let Some((dir, report)) = &self.report else {
            return;
        };
        let t = ctx.tokens;
        let mut open = true;
        egui::Window::new("Verification report")
            .open(&mut open)
            .default_size(vec2(560.0, 360.0))
            .show(ui.ctx(), |ui| {
                ui.label(
                    RichText::new(dir.display().to_string())
                        .small()
                        .color(t.text_dim),
                );
                if report.findings.is_empty() {
                    ui.label(RichText::new("✓ No problems found.").color(t.success));
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for f in &report.findings {
                        let colour = match f.severity {
                            kdcp_dcp::verify::Severity::Error => t.danger,
                            kdcp_dcp::verify::Severity::Warning => t.warning,
                            kdcp_dcp::verify::Severity::Info => t.text_dim,
                        };
                        ui.label(
                            RichText::new(format!("{:?} [{}] {}", f.severity, f.code, f.message))
                                .small()
                                .color(colour),
                        );
                    }
                });
            });
        if !open {
            self.report = None;
        }
    }
}
