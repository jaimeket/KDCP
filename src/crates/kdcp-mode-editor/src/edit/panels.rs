//! The settings tabs of an edit project: reels, tracks, encryption and output, metadata.

use std::path::Path;

use egui::RichText;
use kdcp_core::{DcpTime, FrameRate, Timecode};
use kdcp_dcp::cpl::Rating;
use kdcp_pipeline::edit::{
    EditJob, EditOptions, Encryption, PictureEdit, SubtitleEdit, reel_layout,
};
use kdcp_project::{DCI_MAX_MBPS, JpegQuality, Resolution};
use kdcp_ui::Tokens;
use kdcp_ui::files::{choose_files, choose_folder};
use kdcp_ui::widgets::{hot_int, row, section, timecode_field, toggle, visual_weighting};

use super::{Source, is_joined, set_joined};
use crate::dcp::KINDS;

const MARKERS: [&str; 12] = [
    "FFOC", "LFOC", "FFTC", "LFTC", "FFOI", "LFOI", "FFEC", "LFEC", "FFMC", "LFMC", "FFOB", "LFOB",
];

fn note(ui: &mut egui::Ui, t: &Tokens, text: impl Into<String>) {
    ui.label(RichText::new(text).small().color(t.text_dim));
}

fn rate(source: &Source) -> FrameRate {
    FrameRate::new(source.fps).unwrap_or(FrameRate::FPS_24)
}

fn timecode(source: &Source, frames: u64) -> String {
    Timecode::from_dcp_time(DcpTime::from_frames(frames as i64), rate(source)).to_string()
}

pub fn reels(
    ui: &mut egui::Ui,
    t: &Tokens,
    source: &Source,
    opts: &mut EditOptions,
    position: u64,
) {
    let length = source.length();
    section(ui, t, "Trim");
    row(ui, t, "Cut from the start", |ui| {
        timecode_field(ui, t, &mut opts.trim_start, rate(source));
        if ui
            .button("Start here")
            .on_hover_text("The frame on screen becomes the first")
            .clicked()
        {
            opts.trim_start = position;
        }
    });
    row(ui, t, "Cut from the end", |ui| {
        timecode_field(ui, t, &mut opts.trim_end, rate(source));
        if ui
            .button("End here")
            .on_hover_text("The frame on screen becomes the last")
            .clicked()
        {
            opts.trim_end = length.saturating_sub(position + 1);
        }
    });
    if opts.trim_start + opts.trim_end > 0 {
        row(ui, t, "Write new files", |ui| {
            toggle(ui, t, &mut opts.rewrite)
        });
        note(
            ui,
            t,
            "Off: the reels point into the existing track files, which keep the cut frames.",
        );
        if ui.button("Remove the trims").clicked() {
            (opts.trim_start, opts.trim_end) = (0, 0);
        }
    }

    section(ui, t, "Reels");
    let mut by_length = opts.reel_frames.is_some();
    row(ui, t, "Fixed length", |ui| {
        if toggle(ui, t, &mut by_length).changed() {
            opts.reel_frames = by_length.then_some(20 * 60 * source.fps as u64);
            if by_length {
                opts.split_at.clear();
                opts.join.clear();
            }
        }
        if let Some(n) = &mut opts.reel_frames {
            timecode_field(ui, t, n, rate(source));
        }
    });
    if !by_length {
        ui.horizontal(|ui| {
            let can_split = position > 0 && !source.starts().contains(&position);
            if ui
                .add_enabled(
                    can_split && !opts.split_at.contains(&position),
                    egui::Button::new("Split here"),
                )
                .on_hover_text("A new reel starts at the frame on screen")
                .clicked()
            {
                opts.split_at.push(position);
                opts.split_at.sort_unstable();
            }
            note(ui, t, format!("at {}", timecode(source, position)));
        });
        let mut remove = None;
        for (i, s) in opts.split_at.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Split at {}", timecode(source, *s))).color(t.text));
                if ui.small_button("Remove split").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            opts.split_at.remove(i);
        }
        for reel in 1..source.durations.len() {
            let mut joined = is_joined(opts, reel);
            if ui
                .checkbox(&mut joined, format!("Join reels {reel} and {}", reel + 1))
                .changed()
            {
                set_joined(opts, reel, joined);
            }
        }
    }

    section(ui, t, "Result");
    match reel_layout(&source.durations, source.fps, opts) {
        Ok(reels) => {
            for (i, (a, b)) in reels.iter().enumerate() {
                ui.label(
                    RichText::new(format!(
                        "Reel {}   {}   {} frames",
                        i + 1,
                        timecode(source, b - a),
                        b - a
                    ))
                    .monospace()
                    .small()
                    .color(t.text),
                );
            }
        }
        Err(e) => {
            ui.label(RichText::new(format!("⚠ {e:#}")).color(t.danger));
        }
    }
}

pub fn tracks(ui: &mut egui::Ui, t: &Tokens, source: &Source, opts: &mut EditOptions) {
    section(ui, t, "Picture");
    note(
        ui,
        t,
        format!(
            "{}×{}, {} fps, {}",
            source.size.0,
            source.size.1,
            source.fps,
            if source.interop { "Interop" } else { "SMPTE" }
        ),
    );
    let mut again = opts.picture.is_some();
    row(ui, t, "Encode again", |ui| {
        if toggle(ui, t, &mut again).changed() {
            opts.picture = again.then(PictureEdit::default);
        }
    });
    if let Some(p) = &mut opts.picture {
        row(ui, t, "Bandwidth", |ui| {
            let mut v = p.bandwidth_mbps.unwrap_or(DCI_MAX_MBPS) as i64;
            if hot_int(ui, t, &mut v, 25..=DCI_MAX_MBPS as i64, " Mbit/s").changed() {
                p.bandwidth_mbps = Some(v as u32);
            }
        });
        row(ui, t, "Quality", |ui| {
            let mut q = p.quality.unwrap_or_default();
            egui::ComboBox::from_id_salt("edit-quality")
                .selected_text(format!("{q:?}"))
                .show_ui(ui, |ui| {
                    for v in [
                        JpegQuality::Standard,
                        JpegQuality::High,
                        JpegQuality::Maximum,
                    ] {
                        if ui.selectable_value(&mut q, v, format!("{v:?}")).clicked() {
                            p.quality = Some(v);
                        }
                    }
                });
        });
        row(ui, t, "Resolution", |ui| {
            ui.selectable_value(&mut p.resolution, None, "As it is");
            ui.selectable_value(&mut p.resolution, Some(Resolution::TwoK), "2K");
            ui.selectable_value(&mut p.resolution, Some(Resolution::FourK), "4K");
        });
        visual_weighting(ui, t, &mut p.visual_weighting);
        note(
            ui,
            t,
            "Encoding a compressed picture again loses a little quality. Encode from the \
             original film when you have it.",
        );
    }

    section(ui, t, "Sound");
    note(
        ui,
        t,
        if source.channels > 0 {
            format!("{} channels, never encoded again", source.channels)
        } else {
            "No sound track found".into()
        },
    );

    section(ui, t, "Subtitles");
    note(
        ui,
        t,
        match (&source.subtitle_language, source.has_subtitles) {
            (Some(l), _) => format!("The DCP has subtitles in {l}"),
            (None, true) => "The DCP has subtitles, with no language given".into(),
            (None, false) => "The DCP has no subtitles".into(),
        },
    );
    let choose = || choose_files("Choose a subtitle file (SRT, ASS/SSA or DCP XML)").pop();
    ui.horizontal(|ui| {
        if ui
            .selectable_label(opts.subtitles == SubtitleEdit::Keep, "Leave as they are")
            .clicked()
        {
            opts.subtitles = SubtitleEdit::Keep;
        }
        if source.has_subtitles {
            let on = matches!(opts.subtitles, SubtitleEdit::Remove { .. });
            if ui.selectable_label(on, "Remove").clicked() {
                opts.subtitles = SubtitleEdit::Remove { language: None };
            }
        }
        let on = matches!(opts.subtitles, SubtitleEdit::Set { .. });
        let text = if source.has_subtitles {
            "Replace…"
        } else {
            "Add…"
        };
        if ui.selectable_label(on, text).clicked()
            && let Some(path) = choose()
        {
            opts.subtitles = SubtitleEdit::Set {
                path,
                language: None,
                replace: source.has_subtitles,
                size: 42,
            };
        }
    });
    if let SubtitleEdit::Set {
        path,
        language,
        size,
        ..
    } = &mut opts.subtitles
    {
        row(ui, t, "File", |ui| {
            ui.label(RichText::new(file_name(path)).color(t.text))
                .on_hover_text(path.display().to_string());
        });
        row(ui, t, "Language", |ui| {
            let mut l = language.clone().unwrap_or_default();
            let field = egui::TextEdit::singleline(&mut l)
                .desired_width(60.0)
                .hint_text("en");
            if ui
                .add(field)
                .on_hover_text("RFC 5646, e.g. es or pt-BR. Empty: what the file says")
                .changed()
            {
                *language = (!l.trim().is_empty()).then(|| l.trim().to_string());
            }
        });
        row(ui, t, "Size", |ui| {
            let mut v = *size as i64;
            if hot_int(ui, t, &mut v, 10..=120, " pt").changed() {
                *size = v as u32;
            }
        });
        note(
            ui,
            t,
            "Times count from the start of the edited film, after the trim.",
        );
    }

    if source.missing > 0 || !opts.references.is_empty() {
        section(ui, t, "Version file");
        if source.missing > 0 {
            ui.label(
                RichText::new(format!(
                    "{} asset(s) are in another DCP: add the original version (OV)",
                    source.missing
                ))
                .color(t.warning),
            );
        }
        let mut remove = None;
        for (i, r) in opts.references.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(file_name(r)).color(t.text))
                    .on_hover_text(r.display().to_string());
                if ui.small_button("Remove").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            opts.references.remove(i);
        }
        if ui.button("Add the OV…").clicked()
            && let Some(d) = choose_folder("Choose the DCP this version file refers to")
        {
            opts.references.push(d);
        }
        if opts.references.is_empty() {
            opts.flatten = false;
        } else {
            row(ui, t, "Bring its files in", |ui| {
                toggle(ui, t, &mut opts.flatten)
            });
            note(ui, t, "On: the result is a complete DCP that plays alone.");
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

pub fn protection(
    ui: &mut egui::Ui,
    t: &Tokens,
    source: &Source,
    job: &mut EditJob,
    kdm: &Option<Result<usize, String>>,
    dir: &Path,
) {
    section(ui, t, "Encryption");
    note(
        ui,
        t,
        if source.encrypted {
            "The DCP is encrypted"
        } else {
            "The DCP is not encrypted"
        },
    );
    let e = &mut job.options.encryption;
    let choices: &[(Encryption, &str)] = if source.encrypted {
        &[
            (Encryption::Keep, "Leave encrypted"),
            (Encryption::Decrypt, "Decrypt"),
            (Encryption::Rekey, "New keys"),
        ]
    } else {
        &[
            (Encryption::Keep, "Leave open"),
            (Encryption::Encrypt, "Encrypt"),
        ]
    };
    ui.horizontal(|ui| {
        for (value, text) in choices {
            ui.selectable_value(e, *value, *text);
        }
    });
    let stays = if source.encrypted {
        *e != Encryption::Decrypt
    } else {
        *e == Encryption::Encrypt
    };
    if stays {
        note(
            ui,
            t,
            "A DKDM with the keys is written next to the result. Make the cinemas' KDMs from it \
             in KDM mode.",
        );
    }

    if source.encrypted {
        section(ui, t, "Keys of the source");
        row(ui, t, "KDM", |ui| {
            if ui.button("Choose KDM…").clicked()
                && let Some(f) = choose_files("Choose the KDM or DKDM for this DCP").pop()
            {
                job.kdm = Some(f);
            }
            if let Some(f) = &job.kdm {
                ui.label(RichText::new(file_name(f)).color(t.text))
                    .on_hover_text(f.display().to_string());
            }
            if job.kdm.is_some() && ui.small_button("×").clicked() {
                job.kdm = None;
            }
        });
        match kdm {
            Some(Ok(n)) => {
                ui.label(RichText::new(format!("✓ {n} key(s)")).color(t.success));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("⚠ {e}")).color(t.danger));
            }
            None => note(
                ui,
                t,
                "It must be made for this KDCP's certificate (see the Player). Trims and \
                 metadata work without it.",
            ),
        }
    }

    section(ui, t, "Output");
    row(ui, t, "Folder", |ui| {
        let shown = if job.output.as_os_str().is_empty() {
            format!("in {}", file_name(dir))
        } else {
            job.output.display().to_string()
        };
        ui.label(RichText::new(shown).small().color(t.text));
    });
    ui.horizontal(|ui| {
        if ui.button("Choose folder…").clicked()
            && let Some(d) = choose_folder("Create the edited DCP in")
        {
            let title = job.options.title.as_deref().unwrap_or(&source.title);
            let name = kdcp_project::safe_name(title);
            // A name that is free now, so that replacing the last result never touches a DCP
            // this project didn't make.
            job.output = std::iter::once(d.join(&name))
                .chain((2..).map(|n| d.join(format!("{name} {n}"))))
                .find(|p| !p.exists())
                .unwrap_or_else(|| d.join(&name));
            job.overwrite = true;
        }
        if !job.output.as_os_str().is_empty() && ui.button("Use the project folder").clicked() {
            job.output = Default::default();
            job.overwrite = false;
        }
    });
    let mut signed = !job.unsigned;
    row(ui, t, "Sign", |ui| toggle(ui, t, &mut signed));
    job.unsigned = !signed;
    row(ui, t, "Copy files", |ui| {
        toggle(ui, t, &mut job.options.copy)
            .on_hover_text("Off: unchanged track files are hard links, which take no space")
    });
}

pub fn metadata(
    ui: &mut egui::Ui,
    t: &Tokens,
    source: &Source,
    job: &mut EditJob,
    position: u64,
    marker_label: &mut String,
) {
    if source.titles.len() > 1 {
        section(ui, t, "Composition");
        egui::ComboBox::from_id_salt("edit-cpl")
            .selected_text(&source.title)
            .show_ui(ui, |ui| {
                for (i, title) in source.titles.iter().enumerate() {
                    ui.selectable_value(&mut job.cpl, i, title);
                }
            });
    }
    let opts = &mut job.options;
    section(ui, t, "Title");
    let mut title = opts.title.clone().unwrap_or_else(|| source.title.clone());
    if ui
        .add(egui::TextEdit::singleline(&mut title).desired_width(f32::INFINITY))
        .changed()
    {
        opts.title = (title != source.title && !title.trim().is_empty()).then_some(title);
    }
    row(ui, t, "Content type", |ui| {
        let mut kind = opts.content_kind.unwrap_or(source.kind);
        let current = KINDS.iter().find(|k| k.0 == kind).map_or("?", |k| k.1);
        egui::ComboBox::from_id_salt("edit-kind")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (k, name) in KINDS {
                    ui.selectable_value(&mut kind, k, name);
                }
            });
        opts.content_kind = (kind != source.kind).then_some(kind);
    });

    section(ui, t, "Ratings");
    let mut ratings = opts
        .ratings
        .clone()
        .unwrap_or_else(|| source.ratings.clone());
    let mut remove = None;
    for (i, r) in ratings.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut r.agency).desired_width(200.0));
            ui.add(egui::TextEdit::singleline(&mut r.label).desired_width(60.0));
            if ui.small_button("×").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        ratings.remove(i);
    }
    if ui.button("Add rating").clicked() {
        ratings.push(Rating {
            agency: "http://www.mpaa.org/2003-ratings".into(),
            label: "PG".into(),
        });
    }
    opts.ratings = (ratings != source.ratings).then_some(ratings);

    section(ui, t, "Markers");
    for (label, at) in &source.markers {
        if opts.markers.iter().any(|m| m.0 == *label) {
            continue;
        }
        let mut keep = !opts.remove_markers.contains(label);
        if ui
            .checkbox(&mut keep, format!("{label} at {}", timecode(source, *at)))
            .changed()
        {
            opts.remove_markers.retain(|l| l != label);
            if !keep {
                opts.remove_markers.push(label.clone());
            }
        }
    }
    let mut remove = None;
    for (i, (label, at)) in opts.markers.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{label} at {} (new)", timecode(source, *at))).color(t.text),
            );
            if ui.small_button("×").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        opts.markers.remove(i);
    }
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("edit-marker")
            .selected_text(marker_label.as_str())
            .show_ui(ui, |ui| {
                for m in MARKERS {
                    ui.selectable_value(marker_label, m.to_string(), m);
                }
            });
        if ui
            .button("Set marker here")
            .on_hover_text("At the frame on screen")
            .clicked()
        {
            opts.markers.retain(|m| m.0 != *marker_label);
            opts.remove_markers.retain(|l| l != marker_label);
            opts.markers.push((marker_label.clone(), position));
        }
    });
}
