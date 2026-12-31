//! The info panel: composition metadata, reels, assets, encryption and keys.

use egui::RichText;
use kdcp_playback::{Composition, CplInfo};
use kdcp_ui::Tokens;

pub fn show(ui: &mut egui::Ui, t: &Tokens, comp: &Composition, info: &CplInfo) {
    kdcp_ui::widgets::section(ui, t, "Info");
    let line = |ui: &mut egui::Ui, k: &str, v: String| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(k).small().color(t.text_dim));
            ui.label(RichText::new(v).small().color(t.text));
        });
    };
    line(ui, "Title", info.title.clone());
    line(ui, "Kind", info.kind.clone());
    line(ui, "CPL", info.id.to_string());
    line(
        ui,
        "Standard",
        format!(
            "{:?}{}",
            comp.standard,
            if info.signed {
                ", signed"
            } else {
                ", unsigned"
            }
        ),
    );
    let secs = info.frames as f64 / comp.fps as f64;
    line(
        ui,
        "Length",
        format!(
            "{} frames, {}:{:02}:{:02} at {} fps",
            info.frames,
            (secs / 3600.0) as u64,
            (secs / 60.0) as u64 % 60,
            secs as u64 % 60,
            comp.fps
        ),
    );
    line(ui, "Picture", format!("{} × {}", comp.width, comp.height));
    line(
        ui,
        "Sound",
        if comp.has_sound() {
            format!("{} channels, {} Hz", comp.channels, comp.sample_rate)
        } else {
            "none".into()
        },
    );
    if comp.cpl.reels.iter().any(|r| r.immersive.is_some()) {
        line(
            ui,
            "Immersive audio",
            "yes (IAB); the Player plays the main sound".into(),
        );
    }
    let starts = comp.reel_starts();
    line(
        ui,
        "Reels",
        format!(
            "{} (starting at frames {})",
            info.reels,
            starts
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );
    if let Some(m) = &comp.cpl.metadata {
        if !m.main_sound_configuration.is_empty() {
            line(ui, "Sound layout", m.main_sound_configuration.clone());
        }
        if !m.subtitle_languages.is_empty() {
            line(ui, "Subtitles", m.subtitle_languages.join(", "));
        }
        if let Some(l) = comp.sign_language() {
            line(ui, "Sign language", l.to_string());
        }
        line(ui, "Territory", m.release_territory.clone());
    }
    if let Some(markers) = comp.cpl.reels.first().and_then(|r| r.markers.as_ref()) {
        let list: Vec<String> = markers
            .markers
            .iter()
            .map(|m| format!("{}@{}", m.label, m.offset))
            .collect();
        line(ui, "Markers (reel 1)", list.join(" "));
    }
    if info.encrypted {
        kdcp_ui::widgets::section(ui, t, "Keys");
        for (kind, id) in &info.key_ids {
            let have = comp.has_key(*id);
            ui.label(
                RichText::new(format!("{} {kind} {id}", if have { "✓" } else { "✗" }))
                    .small()
                    .monospace()
                    .color(if have { t.success } else { t.warning }),
            );
        }
    }
}
