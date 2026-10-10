//! Shell-owned windows: Preferences, About, and the log viewer.

use egui::{RichText, vec2};
use kdcp_ui::AppContext;
use kdcp_ui::widgets::{row, section};

const ATTRIBUTION: &str = include_str!("../../../ATTRIBUTION.md");

#[derive(Default)]
pub struct Dialogs {
    pub confirm_regenerate: bool,
    pub preferences: bool,
    pub about: bool,
    pub log: bool,
}

impl Dialogs {
    pub fn show(&mut self, ui: &egui::Ui, ctx: &mut AppContext) {
        let egui_ctx = ui.ctx().clone();
        if self.preferences {
            self.preferences_window(&egui_ctx, ctx);
        }
        if self.confirm_regenerate {
            let t = ctx.tokens;
            egui::Modal::new(egui::Id::new("regen-certs")).show(&egui_ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new("Make new certificates?").size(16.0).color(t.text_strong));
                ui.label("KDMs already made for the old player certificate won't work with the new one. Existing DCPs keep working.");
                ui.horizontal(|ui| {
                    if ui.button("Regenerate").clicked() {
                        for n in ["signer-chain.pem", "signer-key.pem", "player-chain.pem", "player-key.pem"] {
                            let _ = std::fs::remove_file(ctx.config_dir.join("certs").join(n));
                        }
                        ctx.log("Certificates regenerated");
                        self.confirm_regenerate = false;
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_regenerate = false;
                    }
                });
            });
        }
        if self.about {
            about_window(&egui_ctx, ctx, &mut self.about);
        }
        if self.log {
            log_window(&egui_ctx, ctx, &mut self.log);
        }
    }

    fn preferences_window(&mut self, egui_ctx: &egui::Context, ctx: &mut AppContext) {
        let t = ctx.tokens;
        let mut open = true;
        let before = ctx.prefs.clone();
        egui::Window::new("Preferences")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(480.0)
            .show(egui_ctx, |ui| {
                let p = &mut ctx.prefs;
                section(ui, &t, "General");
                row(ui, &t, "Projects folder", |ui| {
                    let shown = p
                        .projects_folder
                        .as_ref()
                        .map_or("(none)".into(), |f| f.display().to_string());
                    ui.label(RichText::new(shown).color(t.text));
                    if ui.small_button("Choose…").clicked()
                        && let Some(dir) = kdcp_ui::files::choose_folder("Projects folder")
                    {
                        p.projects_folder = Some(dir);
                    }
                });
                row(ui, &t, "CPL issuer", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut p.issuer).desired_width(200.0));
                });
                section(ui, &t, "Media");
                row(ui, &t, "Decoder", |ui| {
                    for (v, label) in [("auto", "Ketkino"), ("ffmpeg", "FFmpeg")] {
                        ui.selectable_value(&mut p.decoder, v.to_string(), label);
                    }
                    ui.label(
                        RichText::new(if p.decoder == "ffmpeg" {
                            "FFmpeg only"
                        } else {
                            "FFmpeg is the fallback for what Ketkino can't read"
                        })
                        .small()
                        .color(t.text_faint),
                    );
                });
                section(ui, &t, "Encoding");
                row(ui, &t, "Encode threads", |ui| {
                    let mut all = p.encode_threads.is_none();
                    if ui.checkbox(&mut all, "All cores").changed() {
                        p.encode_threads = if all { None } else { Some(4) };
                    }
                    if let Some(n) = &mut p.encode_threads {
                        let mut v = *n as i64;
                        if kdcp_ui::widgets::hot_int(ui, &t, &mut v, 1..=64, "").changed() {
                            *n = v as usize;
                        }
                    }
                });
                row(ui, &t, "Parallel jobs", |ui| {
                    let mut v = p.max_parallel_jobs as i64;
                    if kdcp_ui::widgets::hot_int(ui, &t, &mut v, 1..=4, "").changed() {
                        p.max_parallel_jobs = v as usize;
                    }
                    ui.label(
                        RichText::new("applies on next launch")
                            .small()
                            .color(t.text_faint),
                    );
                });
                row(ui, &t, "New film bandwidth", |ui| {
                    let mut v = p.default_bandwidth_mbps as i64;
                    if kdcp_ui::widgets::hot_int(ui, &t, &mut v, 50..=250, " Mbit/s").changed() {
                        p.default_bandwidth_mbps = v as u32;
                    }
                });
                section(ui, &t, "New films");
                row(ui, &t, "Container", |ui| {
                    for (v, label) in [("flat", "Flat"), ("scope", "Scope"), ("full", "Full")] {
                        ui.selectable_value(&mut p.default_container, v.to_string(), label);
                    }
                });
                row(ui, &t, "Resolution", |ui| {
                    ui.selectable_value(&mut p.default_resolution, "2k".to_string(), "2K");
                    ui.selectable_value(&mut p.default_resolution, "4k".to_string(), "4K");
                });
                for (label, value, width) in [
                    ("Audio language", &mut p.default_audio_language, 50.0),
                    ("Territory", &mut p.default_territory, 50.0),
                    ("Studio", &mut p.default_studio, 60.0),
                    ("Facility", &mut p.default_facility, 60.0),
                ] {
                    row(ui, &t, label, |ui| {
                        ui.add(egui::TextEdit::singleline(value).desired_width(width));
                    });
                }
                section(ui, &t, "Notifications");
                row(ui, &t, "Job finished", |ui| {
                    kdcp_ui::widgets::toggle(ui, &t, &mut p.notify_jobs);
                    ui.label(RichText::new("a macOS notification").small().color(t.text_faint));
                });
                section(ui, &t, "Certificates");
                row(ui, &t, "Config folder", |ui| {
                    ui.label(RichText::new(ctx.config_dir.display().to_string()).small().color(t.text_dim));
                    if ui.small_button("Show").clicked() {
                        kdcp_ui::jobs::reveal(&ctx.config_dir);
                    }
                });
                for (label, loaded) in [
                    ("Signer", kdcp_pipeline::certs::load_or_create_signer(&ctx.config_dir)),
                    ("Player", kdcp_pipeline::certs::load_or_create_decryption(&ctx.config_dir)),
                ] {
                    row(ui, &t, label, |ui| match &loaded {
                        Ok(s) => {
                            ui.label(RichText::new(s.chain.leaf().thumbprint()).small().monospace().color(t.text_dim));
                        }
                        Err(e) => {
                            ui.label(RichText::new(format!("{e:#}")).small().color(t.danger));
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.add_space(kdcp_ui::widgets::LABEL_W + 8.0);
                    if ui.small_button("Regenerate…").on_hover_text("New signer and player certificates. Old DCPs stay valid; KDMs made for the old player certificate stop working.").clicked() {
                        self.confirm_regenerate = true;
                    }
                });
                ui.label(RichText::new("The signer chain signs DCPs and KDMs; the player certificate receives KDMs (export it from the Player).").small().color(t.text_faint));
            });
        if ctx.prefs != before {
            ctx.prefs_dirty = true;
            apply_decoder(&ctx.prefs.decoder);
        }
        self.preferences = open;
    }
}

/// Applies the Preferences decoder setting to `kdcp-media` (the `KDCP_DECODER` variable still wins).
pub fn apply_decoder(name: &str) {
    kdcp_media::set_decoder_choice(match name {
        "ffmpeg" => kdcp_media::DecoderChoice::Ffmpeg,
        "ketkino" => kdcp_media::DecoderChoice::Ketkino,
        _ => kdcp_media::DecoderChoice::Auto,
    });
}

fn about_window(egui_ctx: &egui::Context, ctx: &AppContext, open: &mut bool) {
    let t = ctx.tokens;
    egui::Window::new("About KDCP")
        .open(open)
        .collapsible(false)
        .resizable(false)
        .default_width(460.0)
        .show(egui_ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new(&ctx.brand.icon).fit_to_exact_size(vec2(96.0, 96.0)));
                ui.label(
                    RichText::new("KDCP")
                        .family(kdcp_ui::fonts::semibold())
                        .size(22.0)
                        .color(t.text_strong),
                );
                ui.label(
                    RichText::new(concat!("Version ", env!("CARGO_PKG_VERSION"))).color(t.text_dim),
                );
                ui.label(
                    RichText::new("Free, fast DCP suite: Editor, Player, Batch and KDM")
                        .color(t.text),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 140.0).max(0.0) / 2.0);
                    ui.label(RichText::new("by").color(t.text_dim));
                    ui.add(egui::Image::new(&ctx.brand.ketcom).fit_to_exact_size(vec2(28.0, 28.0)));
                    ui.label(RichText::new("Ketcom").color(t.text_strong));
                });
                ui.label(RichText::new("MIT licence").small().color(t.text_dim));
            });
            ui.add_space(8.0);
            ui.separator();
            ui.label(RichText::new("Third-party credits").color(t.text_strong));
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(ATTRIBUTION)
                            .small()
                            .monospace()
                            .color(t.text_dim),
                    );
                });
        });
}

fn log_window(egui_ctx: &egui::Context, ctx: &AppContext, open: &mut bool) {
    egui::Window::new("Log")
        .open(open)
        .default_size(vec2(640.0, 320.0))
        .show(egui_ctx, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &ctx.log {
                        ui.label(
                            RichText::new(line)
                                .small()
                                .monospace()
                                .color(ctx.tokens.text_dim),
                        );
                    }
                });
        });
}
