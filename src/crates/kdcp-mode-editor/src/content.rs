//! The Content panel (list and buttons) and the per-content settings tabs: Video, Audio,
//! Timed text, Timing (plan §7.1).

use egui::RichText;
use kdcp_core::Rational;
use kdcp_image::colour::ColourConversion;
use kdcp_project::playlist::FrameRateChange;
use kdcp_project::{Content, ContentType, Film};
use kdcp_ui::Tokens;
use kdcp_ui::widgets::{hot_int, hot_number, row, section, tab_bar, toggle};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Video,
    Audio,
    Text,
    Timing,
}

/// What the content list asked for this frame.
#[derive(Default)]
pub struct ListAction {
    pub add_files: bool,
    pub add_folder: bool,
    pub remove: Option<usize>,
}

/// DCP output channel labels (ST 428-12 slots).
pub const OUTPUT_LABELS: [&str; 16] = [
    "L", "R", "C", "LFE", "Ls", "Rs", "HI", "VI", "9", "10", "BsL", "BsR", "MD", "Sync", "SL", "16",
];

pub fn list(
    ui: &mut egui::Ui,
    t: &Tokens,
    film: &mut Film,
    selected: &mut Option<usize>,
) -> ListAction {
    let mut action = ListAction::default();
    ui.horizontal_wrapped(|ui| {
        if ui.button("Add file(s)…").clicked() {
            action.add_files = true;
        }
        if ui
            .button("Add folder…")
            .on_hover_text("An image sequence")
            .clicked()
        {
            action.add_folder = true;
        }
        let has = selected.is_some_and(|i| i < film.content.len());
        if ui.add_enabled(has, egui::Button::new("Remove")).clicked() {
            action.remove = *selected;
        }
        if ui
            .add_enabled(
                has && selected.unwrap_or(0) > 0,
                egui::Button::new("Earlier"),
            )
            .clicked()
            && let Some(i) = *selected
        {
            film.content.swap(i, i - 1);
            *selected = Some(i - 1);
        }
        if ui
            .add_enabled(
                has && selected.unwrap_or(usize::MAX) + 1 < film.content.len(),
                egui::Button::new("Later"),
            )
            .clicked()
            && let Some(i) = *selected
        {
            film.content.swap(i, i + 1);
            *selected = Some(i + 1);
        }
    });
    ui.add_space(4.0);
    egui::Frame::NONE
        .fill(t.field_bg)
        .inner_margin(4)
        .show(ui, |ui| {
            ui.set_min_height(120.0);
            ui.set_width(ui.available_width());
            if film.content.is_empty() {
                ui.label(
                    RichText::new(
                        "No content yet. Add a film, sound or subtitle file, or drop files here.",
                    )
                    .color(t.text_faint),
                );
            }
            for (i, c) in film.content.iter().enumerate() {
                let name = c.path.file_name().map_or_else(
                    || c.path.display().to_string(),
                    |n| n.to_string_lossy().into(),
                );
                let kind = match c.examined.as_ref().map(|e| e.kind) {
                    None => "examining…",
                    Some(ContentType::Movie) => {
                        if c.examined.as_ref().is_some_and(|e| e.video.is_none()) {
                            "sound"
                        } else {
                            "movie"
                        }
                    }
                    Some(ContentType::ImageSequence) => "sequence",
                    Some(ContentType::Still) => "still",
                    Some(ContentType::Subtitles) => "subtitles",
                };
                // Sound we can't decode is shown in the list, not only at Make DCP.
                let bad_audio = c.audio.use_audio
                    && c.examined.as_ref().is_some_and(|e| {
                        e.audio
                            .get(c.audio.stream)
                            .is_some_and(|a| a.problem.is_some())
                    });
                let kind = if bad_audio {
                    format!("{kind} · sound not supported")
                } else {
                    kind.to_string()
                };
                let text = RichText::new(format!("{name}   "))
                    .color(if bad_audio { t.warning } else { t.text })
                    .append_kind(&kind, t);
                if ui.selectable_label(*selected == Some(i), text).clicked() {
                    *selected = Some(i);
                }
            }
        });
    action
}

trait AppendKind {
    fn append_kind(self, kind: &str, t: &Tokens) -> egui::WidgetText;
}

impl AppendKind for RichText {
    fn append_kind(self, kind: &str, t: &Tokens) -> egui::WidgetText {
        let mut job = egui::text::LayoutJob::default();
        let style = egui::Style::default();
        self.append_to(
            &mut job,
            &style,
            egui::FontSelection::Default,
            egui::Align::Center,
        );
        RichText::new(kind).small().color(t.text_faint).append_to(
            &mut job,
            &style,
            egui::FontSelection::Default,
            egui::Align::Center,
        );
        job.into()
    }
}

/// The settings tabs for content `i`.
pub fn settings(ui: &mut egui::Ui, t: &Tokens, film: &mut Film, i: usize, tab: &mut Tab) {
    let container = film.container_size();
    let dcp_rate = film.frame_rate();
    let edit_rate = film.edit_rate();
    let channels = film.audio.channels;
    let Some(c) = film.content.get_mut(i) else {
        return;
    };
    let is_text = c
        .examined
        .as_ref()
        .is_some_and(|e| e.kind == ContentType::Subtitles);
    if is_text {
        *tab = if *tab == Tab::Timing {
            Tab::Timing
        } else {
            Tab::Text
        };
        tab_bar(
            ui,
            t,
            tab,
            &[(Tab::Text, "Timed text"), (Tab::Timing, "Timing")],
        );
    } else {
        tab_bar(
            ui,
            t,
            tab,
            &[
                (Tab::Video, "Video"),
                (Tab::Audio, "Audio"),
                (Tab::Timing, "Timing"),
            ],
        );
    }
    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .id_salt("content-settings")
        .show(ui, |ui| match tab {
            Tab::Video => video(ui, t, c, container),
            Tab::Audio => audio(ui, t, c, channels),
            Tab::Text => text(ui, t, c),
            Tab::Timing => timing(ui, t, c, dcp_rate, edit_rate),
        });
}

fn video(ui: &mut egui::Ui, t: &Tokens, c: &mut Content, container: (u32, u32)) {
    let Some(v) = c.examined.as_ref().and_then(|e| e.video.clone()) else {
        ui.label(RichText::new("No video in this content.").color(t.text_faint));
        return;
    };
    row(ui, t, "Use video", |ui| {
        toggle(ui, t, &mut c.video.use_video)
    });
    ui.label(
        RichText::new(format!(
            "{} × {} · {:.3} fps · {} frames",
            v.width,
            v.height,
            v.frame_rate.to_f64(),
            v.frames
        ))
        .small()
        .color(t.text_faint),
    );
    section(ui, t, "Crop");
    let crop = &mut c.video.crop;
    for (label, a, b) in [
        ("Left / right", &mut crop.left, &mut crop.right),
        ("Top / bottom", &mut crop.top, &mut crop.bottom),
    ] {
        row(ui, t, label, |ui| {
            let (mut x, mut y) = (*a as i64, *b as i64);
            if hot_int(ui, t, &mut x, 0..=4096, " px").changed() {
                *a = x as u32;
            }
            if hot_int(ui, t, &mut y, 0..=4096, " px").changed() {
                *b = y as u32;
            }
        });
    }
    section(ui, t, "Scale and position");
    crate::fit::ui(ui, t, c, container);
    section(ui, t, "Colour");
    row(ui, t, "Conversion", |ui| {
        let presets = [
            ("Rec. 709", ColourConversion::REC709),
            ("sRGB", ColourConversion::SRGB),
            ("Rec. 1886", ColourConversion::REC1886),
            ("Rec. 2020", ColourConversion::REC2020),
            ("P3 D65", ColourConversion::P3_D65),
            ("DCI-P3", ColourConversion::DCI_P3),
        ];
        let current = presets
            .iter()
            .find(|(_, p)| *p == c.video.colour)
            .map_or("Custom", |(n, _)| n);
        egui::ComboBox::from_id_salt("colour")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (name, p) in presets {
                    ui.selectable_value(&mut c.video.colour, p, name);
                }
            });
    });
    section(ui, t, "3D");
    row(ui, t, "Eye", |ui| {
        use kdcp_project::Eye;
        let name = |e: Eye| match e {
            Eye::Both => "Both (2D)",
            Eye::Left => "Left",
            Eye::Right => "Right",
            Eye::SideBySide => "Side by side",
            Eye::TopBottom => "Top / bottom",
        };
        egui::ComboBox::from_id_salt("eye")
            .selected_text(name(c.video.eye))
            .show_ui(ui, |ui| {
                for e in [
                    Eye::Both,
                    Eye::Left,
                    Eye::Right,
                    Eye::SideBySide,
                    Eye::TopBottom,
                ] {
                    ui.selectable_value(&mut c.video.eye, e, name(e));
                }
            })
            .response
            .on_hover_text("Only used when the DCP is 3D (DCP tab → Package → 3D)");
    });
    section(ui, t, "Fades");
    row(ui, t, "In / out", |ui| {
        let (mut a, mut b) = (c.video.fade_in as i64, c.video.fade_out as i64);
        if hot_int(ui, t, &mut a, 0..=10_000, " fr").changed() {
            c.video.fade_in = a as u64;
        }
        if hot_int(ui, t, &mut b, 0..=10_000, " fr").changed() {
            c.video.fade_out = b as u64;
        }
    });
    section(ui, t, "Overrides");
    row(ui, t, "Frame rate", |ui| {
        let mut on = c.video.frame_rate_override.is_some();
        if toggle(ui, t, &mut on).changed() {
            c.video.frame_rate_override = on.then_some(v.frame_rate);
        }
        if let Some(r) = &mut c.video.frame_rate_override {
            let mut f = r.to_f64();
            if hot_number(ui, t, &mut f, 1.0..=120.0, 0.01, 3, " fps").changed() {
                *r = Rational::new((f * 1000.0).round() as i64, 1000).unwrap_or(*r);
            }
        } else {
            ui.label(RichText::new("as detected").small().color(t.text_faint));
        }
    });
    row(ui, t, "Pixel aspect", |ui| {
        let mut on = c.video.sample_aspect_override.is_some();
        if toggle(ui, t, &mut on).changed() {
            c.video.sample_aspect_override = on.then(|| v.sample_aspect.to_f64());
        }
        match &mut c.video.sample_aspect_override {
            Some(s) => {
                hot_number(ui, t, s, 0.25..=4.0, 0.005, 3, "");
            }
            None => {
                ui.label(
                    RichText::new(format!("{:.3} (from file)", v.sample_aspect.to_f64()))
                        .small()
                        .color(t.text_faint),
                );
            }
        }
    });
}

/// The mapping matrix's input labels: "In 1 L", "In 2 R"… when the file names its speakers.
fn input_labels(inputs: usize, mask: Option<u32>) -> Vec<String> {
    use kdcp_audio::speaker::*;
    const NAMES: [(u32, &str); 11] = [
        (FL, "L"),
        (FR, "R"),
        (FC, "C"),
        (LFE, "LFE"),
        (BL, "Lb"),
        (BR, "Rb"),
        (FLC, "Lc"),
        (FRC, "Rc"),
        (BC, "Cb"),
        (SL, "Ls"),
        (SR, "Rs"),
    ];
    let named: Vec<&str> = match mask.filter(|m| m.count_ones() as usize == inputs) {
        Some(m) => (0..32)
            .map(|b| 1u32 << b)
            .filter(|b| m & b != 0)
            .map(|b| NAMES.iter().find(|n| n.0 == b).map_or("", |n| n.1))
            .collect(),
        None => Vec::new(),
    };
    (0..inputs)
        .map(|i| match named.get(i).filter(|n| !n.is_empty()) {
            Some(n) => format!("In {} {n}", i + 1),
            None => format!("In {}", i + 1),
        })
        .collect()
}

fn audio(ui: &mut egui::Ui, t: &Tokens, c: &mut Content, dcp_channels: u16) {
    let streams = c
        .examined
        .as_ref()
        .map(|e| e.audio.clone())
        .unwrap_or_default();
    if streams.is_empty() {
        ui.label(RichText::new("No audio in this content.").color(t.text_faint));
        return;
    }
    row(ui, t, "Use audio", |ui| {
        toggle(ui, t, &mut c.audio.use_audio)
    });
    if streams.len() > 1 {
        row(ui, t, "Stream", |ui| {
            egui::ComboBox::from_id_salt("audio-stream")
                .selected_text(format!("Stream {}", c.audio.stream + 1))
                .show_ui(ui, |ui| {
                    for (i, s) in streams.iter().enumerate() {
                        ui.selectable_value(
                            &mut c.audio.stream,
                            i,
                            if s.codec.is_empty() {
                                format!("Stream {} ({} ch, {})", i + 1, s.channels, s.layout)
                            } else {
                                format!(
                                    "Stream {} ({}, {} ch, {})",
                                    i + 1,
                                    s.codec,
                                    s.channels,
                                    s.layout
                                )
                            },
                        );
                    }
                });
        });
    }
    let s = &streams[c.audio.stream.min(streams.len() - 1)];
    ui.label(
        RichText::new(format!(
            "{}{} channels · {} Hz · {}",
            if s.codec.is_empty() {
                String::new()
            } else {
                format!("{} · ", s.codec)
            },
            s.channels,
            s.sample_rate,
            s.layout
        ))
        .small()
        .color(t.text_faint),
    );
    if let Some(t0) = s.time_reference_seconds {
        let t0 = t0.max(0.0);
        ui.label(
            RichText::new(format!(
                "BWF start {:02}:{:02}:{:02}.{:03} (time of day; not applied)",
                (t0 / 3600.0) as u64 % 24,
                (t0 / 60.0) as u64 % 60,
                t0 as u64 % 60,
                ((t0.fract()) * 1000.0) as u64
            ))
            .small()
            .color(t.text_faint),
        );
    }
    for (level, note) in s.notes() {
        let mut first = note.chars();
        let note = first
            .next()
            .map_or_else(String::new, |c| c.to_uppercase().chain(first).collect());
        ui.label(
            RichText::new(note)
                .small()
                .color(if level == kdcp_project::NoteLevel::Warning {
                    t.warning
                } else {
                    t.text_faint
                }),
        );
    }
    if let Some(p) = &s.problem {
        ui.label(
            RichText::new(format!("Can't be decoded: {p}"))
                .small()
                .color(t.warning),
        );
    }
    row(ui, t, "Gain", |ui| {
        let mut g = c.audio.gain_db as f64;
        if hot_number(ui, t, &mut g, -60.0..=24.0, 0.1, 1, " dB").changed() {
            c.audio.gain_db = g as f32;
        }
    });
    row(ui, t, "Delay", |ui| {
        let mut d = c.audio.delay_ms as i64;
        if hot_int(ui, t, &mut d, -10_000..=10_000, " ms").changed() {
            c.audio.delay_ms = d as i32;
        }
    });
    section(ui, t, "Channel mapping");
    let inputs = s.channels as usize;
    if c.audio.mapping.inputs() != inputs || c.audio.mapping.outputs() != dcp_channels as usize {
        c.audio.mapping =
            kdcp_audio::ChannelMap::for_layout(inputs, s.channel_mask, dcp_channels as usize);
    }
    let in_labels = input_labels(inputs, s.channel_mask);
    let out_labels: Vec<String> = OUTPUT_LABELS[..dcp_channels as usize]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let map = &mut c.audio.mapping;
    egui::ScrollArea::horizontal()
        .id_salt("matrix")
        .show(ui, |ui| {
            kdcp_ui::widgets::matrix(ui, t, &in_labels, &out_labels, &mut |i, o, set| {
                if let Some(g) = set {
                    map.set(i, o, g);
                }
                map.get(i, o)
            });
        });
    ui.label(
        RichText::new("Click a cell to route, drag left/right to change its gain.")
            .small()
            .color(t.text_faint),
    );
}

fn text(ui: &mut egui::Ui, t: &Tokens, c: &mut Content) {
    let tx = &mut c.text;
    row(ui, t, "Use subtitles", |ui| toggle(ui, t, &mut tx.use_text));
    row(ui, t, "Burn in", |ui| {
        toggle(ui, t, &mut tx.burn_in);
        ui.label(
            RichText::new(if tx.burn_in {
                "drawn into the picture"
            } else {
                "separate subtitle track"
            })
            .small()
            .color(t.text_faint),
        );
    });
    row(ui, t, "Language", |ui| {
        let mut lang = tx.language.clone().unwrap_or_default();
        if ui
            .add(
                egui::TextEdit::singleline(&mut lang)
                    .hint_text("e.g. fr, es-419")
                    .desired_width(90.0),
            )
            .changed()
        {
            tx.language = (!lang.trim().is_empty()).then(|| lang.trim().to_string());
        }
    });
    row(ui, t, "Offset", |ui| {
        let (mut x, mut y) = (tx.x_offset * 100.0, tx.y_offset * 100.0);
        if hot_number(ui, t, &mut x, -50.0..=50.0, 0.1, 1, "% X").changed() {
            tx.x_offset = x / 100.0;
        }
        if hot_number(ui, t, &mut y, -50.0..=50.0, 0.1, 1, "% Y").changed() {
            tx.y_offset = y / 100.0;
        }
    });
    row(ui, t, "Size", |ui| {
        let mut s = tx.size as i64;
        if hot_int(ui, t, &mut s, 12..=120, " pt").changed() {
            tx.size = s as u32;
        }
    });
    row(ui, t, "Fade", |ui| {
        if hot_number(ui, t, &mut tx.fade_in, 0.0..=5.0, 0.05, 2, " s in").changed() {
            tx.fade_in = tx.fade_in.max(0.0);
        }
        if hot_number(ui, t, &mut tx.fade_out, 0.0..=5.0, 0.05, 2, " s out").changed() {
            tx.fade_out = tx.fade_out.max(0.0);
        }
    });
}

fn timing(
    ui: &mut egui::Ui,
    t: &Tokens,
    c: &mut Content,
    dcp_rate: kdcp_core::FrameRate,
    edit_rate: kdcp_core::Rational,
) {
    let is_text = c.has_text();
    row(ui, t, "Position", |ui| {
        let mut follow = c.timing.position.is_none();
        let label = if is_text {
            "at the start"
        } else {
            "after the previous"
        };
        if ui.checkbox(&mut follow, label).changed() {
            c.timing.position = if follow { None } else { Some(0) };
        }
        if let Some(p) = &mut c.timing.position {
            kdcp_ui::widgets::timecode_field(ui, t, p, dcp_rate);
        }
    });
    let unit = if c.has_video() {
        " fr (content)"
    } else {
        " fr"
    };
    row(ui, t, "Trim start", |ui| {
        let mut v = c.timing.trim_start as i64;
        if hot_int(ui, t, &mut v, 0..=10_000_000, unit).changed() {
            c.timing.trim_start = v as u64;
        }
    });
    row(ui, t, "Trim end", |ui| {
        let mut v = c.timing.trim_end as i64;
        if hot_int(ui, t, &mut v, 0..=10_000_000, unit).changed() {
            c.timing.trim_end = v as u64;
        }
    });
    if c.examined
        .as_ref()
        .is_some_and(|e| e.kind == ContentType::Still)
    {
        row(ui, t, "Still length", |ui| {
            let mut v = c.timing.still_length.unwrap_or(10 * dcp_rate.fps() as u64) as i64;
            if hot_int(ui, t, &mut v, 1..=1_000_000, " fr").changed() {
                c.timing.still_length = Some(v as u64);
            }
        });
    }
    if let Some(r) = c.frame_rate()
        && c.has_video()
        && let Some(h) = FrameRateChange::new(r, edit_rate).hint()
    {
        ui.label(RichText::new(h).small().color(t.warning));
    }
}
