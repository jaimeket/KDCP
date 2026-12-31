//! The whole-film settings tabs: DCP, Video, Audio, Markers, Metadata (plan §7.1).

use egui::RichText;
use kdcp_core::FrameRate;
use kdcp_dcp::Standard;
use kdcp_dcp::cpl::ContentKind;
use kdcp_project::{
    Container, Film, IMF_MAX_MBPS, ImfColourSpace, ImfSampling, ImfSize, OutputFormat, Rating,
    ReelMode, Resolution,
};
use kdcp_ui::Tokens;
use kdcp_ui::widgets::{hot_int, hot_number, row, section, tab_bar, toggle, visual_weighting};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Dcp,
    Video,
    Audio,
    Markers,
    Metadata,
}

pub(crate) const KINDS: [(ContentKind, &str); 13] = [
    (ContentKind::Feature, "Feature (FTR)"),
    (ContentKind::Short, "Short (SHR)"),
    (ContentKind::Trailer, "Trailer (TLR)"),
    (ContentKind::Teaser, "Teaser (TSR)"),
    (ContentKind::Test, "Test (TST)"),
    (ContentKind::Transitional, "Transitional (XSN)"),
    (ContentKind::Rating, "Rating (RTG)"),
    (ContentKind::Policy, "Policy (POL)"),
    (ContentKind::Psa, "PSA"),
    (ContentKind::Advertisement, "Advertisement (ADV)"),
    (ContentKind::Clip, "Clip (CLP)"),
    (ContentKind::Episode, "Episode (EPS)"),
    (ContentKind::Promo, "Promo (PRO)"),
];

pub fn ui(ui: &mut egui::Ui, t: &Tokens, film: &mut Film, tab: &mut Tab, length: u64) {
    tab_bar(
        ui,
        t,
        tab,
        &[
            (Tab::Dcp, "DCP"),
            (Tab::Video, "Video"),
            (Tab::Audio, "Audio"),
            (Tab::Markers, "Markers"),
            (Tab::Metadata, "Metadata"),
        ],
    );
    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .id_salt("dcp-settings")
        .show(ui, |ui| match tab {
            Tab::Dcp => dcp(ui, t, film),
            Tab::Video => video(ui, t, film),
            Tab::Audio => audio(ui, t, film),
            Tab::Markers => markers(ui, t, film, length),
            Tab::Metadata => metadata(ui, t, film),
        });
}

fn text(ui: &mut egui::Ui, value: &mut String, width: f32) -> egui::Response {
    ui.add(egui::TextEdit::singleline(value).desired_width(width))
}

fn dcp(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    row(ui, t, "Output", |ui| {
        ui.selectable_value(&mut film.output_format, OutputFormat::Dcp, "DCP");
        ui.selectable_value(&mut film.output_format, OutputFormat::Imf, "IMF")
            .on_hover_text(
                "An Interoperable Master Format package (SMPTE ST 2067, Application 2E) for \
                 broadcasters, streaming platforms and archives. Its picture settings are in the \
                 Video tab",
            );
    });
    row(ui, t, "Name", |ui| text(ui, &mut film.name, 220.0));
    if !film.is_imf() {
        row(ui, t, "Use ISDCF name", |ui| {
            toggle(ui, t, &mut film.dcp.use_isdcf_name)
        });
    }
    ui.label(
        RichText::new(film.dcp_name("YYYYMMDD"))
            .small()
            .monospace()
            .color(t.hot_text),
    );
    if !film.is_imf() {
        for w in film.isdcf_name("20260101").warnings() {
            ui.label(RichText::new(format!("⚠ {w}")).small().color(t.warning));
        }
    }
    row(ui, t, "Content type", |ui| {
        let current = KINDS
            .iter()
            .find(|k| k.0 == film.dcp.content_kind)
            .map_or("?", |k| k.1);
        egui::ComboBox::from_id_salt("kind")
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (k, name) in KINDS {
                    ui.selectable_value(&mut film.dcp.content_kind, k, name);
                }
            });
    });
    if film.dcp.use_isdcf_name && !film.is_imf() {
        egui::CollapsingHeader::new(RichText::new("ISDCF name details").color(t.text_dim))
            .id_salt("isdcf")
            .show(ui, |ui| {
                let i = &mut film.isdcf;
                row(ui, t, "Version", |ui| {
                    let mut v = i.content_version as i64;
                    if hot_int(ui, t, &mut v, 1..=99, "").changed() {
                        i.content_version = v as u32;
                    }
                });
                row(ui, t, "Audio language", |ui| {
                    text(ui, &mut i.audio_language, 50.0)
                });
                row(ui, t, "Subtitle language", |ui| {
                    text(ui, &mut i.subtitle_language, 50.0)
                })
                .on_hover_text("XX = none (or derived from subtitle content)");
                row(ui, t, "Territory", |ui| text(ui, &mut i.territory, 50.0));
                row(ui, t, "Rating", |ui| {
                    let mut r = i.rating.clone().unwrap_or_default();
                    if text(ui, &mut r, 60.0).changed() {
                        i.rating = (!r.is_empty()).then_some(r);
                    }
                });
                row(ui, t, "Studio", |ui| text(ui, &mut i.studio, 60.0));
                row(ui, t, "Facility", |ui| text(ui, &mut i.facility, 60.0));
                row(ui, t, "Package", |ui| {
                    ui.selectable_value(&mut i.package, "OV".into(), "OV");
                    ui.selectable_value(&mut i.package, "VF".into(), "VF");
                });
                row(ui, t, "Flags", |ui| {
                    ui.checkbox(&mut i.temp_version, "Temp");
                    ui.checkbox(&mut i.pre_release, "Pre-release");
                    ui.checkbox(&mut i.red_band, "Red band");
                });
            });
    }
    section(ui, t, "Package");
    if film.is_imf() {
        original(ui, t, film);
        reels(ui, t, film, "Segments");
        return;
    }
    row(ui, t, "Standard", |ui| {
        ui.selectable_value(&mut film.dcp.standard, Standard::Smpte, "SMPTE");
        ui.selectable_value(&mut film.dcp.standard, Standard::Interop, "Interop")
            .on_hover_text(
                "Legacy format for old servers; no Bv2.1 metadata, MCA or SMPTE subtitles",
            );
    });
    row(ui, t, "3D", |ui| toggle(ui, t, &mut film.dcp.three_d))
        .on_hover_text("Stereoscopic DCP: set each content item's eye in its Video tab");
    original(ui, t, film);
    row(ui, t, "Encrypted", |ui| {
        toggle(ui, t, &mut film.dcp.encrypted)
    });
    row(ui, t, "Signed", |ui| toggle(ui, t, &mut film.dcp.signed));
    reels(ui, t, film, "Reels");
}

/// The package this one is a version of: a DCP's VF, or an IMF's supplemental package.
fn original(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    let (button, help, title) = if film.is_imf() {
        (
            "Original IMF…",
            "Make a supplemental package: play this IMF's pictures and write only the new sound \
             and subtitles",
            "Choose the original IMF",
        )
    } else {
        (
            "Original DCP…",
            "Make a version file (VF): refer to this OV's picture and sound and write only the new subtitles / audio",
            "Choose the original DCP (OV)",
        )
    };
    row(ui, t, "Version of", |ui| match &film.reference {
        Some(r) => {
            ui.label(r.path.display().to_string());
            if ui.small_button("Clear").clicked() {
                film.reference = None;
            }
        }
        None => {
            if ui.button(button).on_hover_text(help).clicked()
                && let Some(path) = kdcp_ui::files::choose_folder(title)
            {
                film.reference = Some(kdcp_project::Reference { path, cpl: None });
                if !film.is_imf() {
                    film.isdcf.package = "VF".into();
                }
            }
        }
    });
}

/// How the film is cut into reels, or an IMF's segments.
fn reels(ui: &mut egui::Ui, t: &Tokens, film: &mut Film, label: &str) {
    row(ui, t, label, |ui| {
        let mut kind = match film.dcp.reels {
            ReelMode::Single => 0,
            ReelMode::ByContent => 1,
            ReelMode::ByLength { .. } => 2,
        };
        let before = kind;
        ui.selectable_value(&mut kind, 0, "Single");
        ui.selectable_value(&mut kind, 1, "By content");
        ui.selectable_value(&mut kind, 2, "By length");
        if kind != before {
            film.dcp.reels = match kind {
                0 => ReelMode::Single,
                1 => ReelMode::ByContent,
                _ => ReelMode::ByLength { gigabytes: 2.0 },
            };
        }
    });
    if let ReelMode::ByLength { gigabytes } = &mut film.dcp.reels {
        row(ui, t, "Reel size", |ui| {
            hot_number(ui, t, gigabytes, 0.1..=100.0, 0.05, 1, " GB")
        });
    }
}

/// Picture settings of an IMF.
fn imf_video(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    let s = &mut film.imf;
    row(ui, t, "Picture size", |ui| {
        for v in ImfSize::ALL {
            let (w, h) = v.size();
            ui.selectable_value(&mut s.size, v, v.label())
                .on_hover_text(format!("{w} × {h}"));
        }
    });
    row(ui, t, "Samples", |ui| {
        for v in ImfSampling::ALL {
            ui.selectable_value(&mut s.samples, v, v.label());
        }
    });
    row(ui, t, "Colour", |ui| {
        for v in ImfColourSpace::ALL {
            ui.selectable_value(&mut s.colour, v, v.label())
                .on_hover_text(
                    "Standard dynamic range. Content in another colour space is converted",
                );
        }
    });
    row(ui, t, "JPEG2000", |ui| {
        ui.selectable_value(&mut s.lossless, false, "Lossy");
        ui.selectable_value(&mut s.lossless, true, "Lossless")
            .on_hover_text("Decodes to exactly the same samples; the size is what it is");
    });
    if !s.lossless {
        row(ui, t, "Bandwidth", |ui| {
            let mut b = i64::from(s.bandwidth_mbps);
            if hot_int(ui, t, &mut b, 50..=i64::from(IMF_MAX_MBPS), " Mbit/s").changed() {
                s.bandwidth_mbps = b as u32;
            }
        });
    }
    frame_rate(ui, t, film);
    if !film.frame_rate().fps().is_multiple_of(25) {
        row(ui, t, "Exact rate", |ui| {
            let whole = film.frame_rate().fps();
            let s = &mut film.imf.fractional_rate;
            ui.selectable_value(s, None, "As the content");
            ui.selectable_value(s, Some(false), whole.to_string());
            ui.selectable_value(s, Some(true), format!("{:.3}", f64::from(whole) / 1.001));
        });
    }
    if let Err(e) = film.check_imf() {
        ui.label(RichText::new(format!("⚠ {e}")).small().color(t.warning));
    }
}

fn frame_rate(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    row(ui, t, "Frame rate", |ui| {
        let current = film.frame_rate();
        let label = if film.dcp.frame_rate.is_none() {
            format!("{} (best)", current.fps())
        } else {
            current.fps().to_string()
        };
        egui::ComboBox::from_id_salt("fps")
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut film.dcp.frame_rate, None, "Best for the content");
                for r in FrameRate::ALL {
                    ui.selectable_value(&mut film.dcp.frame_rate, Some(r), r.fps().to_string());
                }
            });
    });
}

fn video(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    if film.is_imf() {
        return imf_video(ui, t, film);
    }
    row(ui, t, "Container", |ui| {
        ui.selectable_value(&mut film.dcp.container, Container::Flat, "Flat 1.85");
        ui.selectable_value(&mut film.dcp.container, Container::Scope, "Scope 2.39");
        ui.selectable_value(&mut film.dcp.container, Container::Full, "Full 1.90");
    });
    row(ui, t, "Resolution", |ui| {
        ui.selectable_value(&mut film.dcp.resolution, Resolution::TwoK, "2K");
        ui.selectable_value(&mut film.dcp.resolution, Resolution::FourK, "4K");
    });
    let (w, h) = film.container_size();
    ui.label(
        RichText::new(format!("{w} × {h}"))
            .small()
            .color(t.text_faint),
    );
    frame_rate(ui, t, film);
    row(ui, t, "Bandwidth", |ui| {
        let mut b = film.dcp.bandwidth_mbps as i64;
        let max = film.dcp.max_bandwidth_mbps() as i64;
        if hot_int(ui, t, &mut b, 50..=max, " Mbit/s").changed() {
            film.dcp.bandwidth_mbps = b as u32;
        }
    });
    row(ui, t, "Quality", |ui| {
        egui::ComboBox::from_id_salt("jpeg_quality")
            .selected_text(film.dcp.quality.label())
            .show_ui(ui, |ui| {
                for q in kdcp_project::JpegQuality::ALL {
                    ui.selectable_value(&mut film.dcp.quality, q, q.label());
                }
            });
    });
    ui.label(
        RichText::new(format!(
            "A ceiling of about {:.0} GB per hour of picture; Standard uses only what the picture needs.",
            film.dcp.bandwidth_mbps as f64 / 8.0 * 3.6
        ))
        .small()
        .color(t.text_faint),
    );
    visual_weighting(ui, t, &mut film.dcp.visual_weighting);
    row(ui, t, "Higher bit rates", |ui| {
        if ui
            .checkbox(&mut film.dcp.higher_bitrates, "Enable (up to 500 Mbit/s)")
            .changed()
        {
            film.dcp.bandwidth_mbps = film.dcp.bandwidth_mbps.min(film.dcp.max_bandwidth_mbps());
        }
    });
    if film.dcp.higher_bitrates {
        ui.label(
            RichText::new("Above 250 Mbit/s the DCP is outside the DCI standard: servers and verifiers may refuse it.")
                .small()
                .color(t.warning),
        );
    }
    row(ui, t, "Encoder", |ui| {
        ui.selectable_value(&mut film.dcp.encoder, "native".into(), "KDCP (fast)");
        ui.selectable_value(&mut film.dcp.encoder, "openjpeg".into(), "OpenJPEG")
            .on_hover_text("Always fills the bandwidth (ignores Quality) and stops at 250 Mbit/s");
    });
    row(ui, t, "JPEG2000 content", |ui| {
        egui::ComboBox::from_id_salt("reencode")
            .selected_text(film.dcp.reencode.label())
            .show_ui(ui, |ui| {
                for r in kdcp_project::Reencode::ALL {
                    ui.selectable_value(&mut film.dcp.reencode, r, r.label());
                }
            })
            .response
    })
    .on_hover_text(
        "For .j2c folders and DCP picture files: copy frames that already meet the DCI profile \
         instead of decoding and encoding them. Fades, scaling and burned-in subtitles still \
         need an encode.",
    );
    ui.collapsing("Server compatibility", |ui| {
        ui.checkbox(
            &mut film.dcp.compat.interop_annotation_text,
            "Interop: write AnnotationText",
        )
        .on_hover_text("Some Interop servers reject it in the CPL, PKL and ASSETMAP");
        ui.checkbox(
            &mut film.dcp.compat.wild_audio,
            "SMPTE: wild sound track with MCA labels",
        )
        .on_hover_text(
            "Off writes a fixed 5.1 layout label instead (6 channels), with no MCA labels and no \
             Bv2.1 composition metadata",
        );
    });
}

fn audio(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    row(ui, t, "Channels", |ui| {
        egui::ComboBox::from_id_salt("channels")
            .selected_text(film.audio.channels.to_string())
            .show_ui(ui, |ui| {
                for n in [2u16, 6, 8, 10, 12, 14, 16] {
                    ui.selectable_value(&mut film.audio.channels, n, n.to_string());
                }
            });
    });
    row(ui, t, "Sample rate", |ui| {
        ui.selectable_value(&mut film.audio.sample_rate, 48_000, "48 kHz");
        ui.selectable_value(&mut film.audio.sample_rate, 96_000, "96 kHz");
    });
    row(ui, t, "Language", |ui| {
        text(ui, &mut film.audio.language, 70.0)
    })
    .on_hover_text("RFC 5646, e.g. en, fr, es-419 (also the MCA label language)");
    section(ui, t, "Sign language video");
    let mut remove = false;
    match &mut film.sign_language {
        None => {
            if ui
                .button("Add video…")
                .on_hover_text(
                    "A VP9 file of the interpreter, 480×640 at 24 fps and 1 Mbit/s at most, that \
                     starts with the DCP. It goes into sound channel 15 (ISDCF Document 13), so \
                     the DCP gets 16 channels at 48 kHz",
                )
                .clicked()
                && let Some(f) = kdcp_ui::files::choose_files("Choose the sign language video")
                    .into_iter()
                    .next()
            {
                film.sign_language = Some(kdcp_project::SignLanguage::new(f));
                (film.audio.channels, film.audio.sample_rate) = (16, 48_000);
            }
        }
        Some(s) => {
            row(ui, t, "File", |ui| {
                let name = s.path.file_name().unwrap_or(s.path.as_os_str());
                ui.label(name.to_string_lossy())
                    .on_hover_text(s.path.display().to_string());
                remove = ui.button("Remove").clicked();
            });
            row(ui, t, "Sign language", |ui| text(ui, &mut s.language, 70.0)).on_hover_text(
                "RFC 5646, e.g. ase (American), bfi (British), fsl (French), ssp (Spanish), gsg \
                 (German)",
            );
        }
    }
    if remove {
        film.sign_language = None;
    }
    immersive_audio(ui, t, film);
}

fn immersive_audio(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    section(ui, t, "Immersive audio");
    let mut remove = None;
    for (i, f) in film
        .immersive_audio
        .iter()
        .flat_map(|a| &a.files)
        .enumerate()
    {
        row(ui, t, &format!("File {}", i + 1), |ui| {
            let name = f.file_name().unwrap_or(f.as_os_str());
            ui.label(name.to_string_lossy())
                .on_hover_text(f.display().to_string());
            if ui.button("Remove").clicked() {
                remove = Some(i);
            }
        });
    }
    if let (Some(i), Some(a)) = (remove, &mut film.immersive_audio) {
        a.files.remove(i);
        if a.files.is_empty() {
            film.immersive_audio = None;
        }
    }
    if ui
        .button("Add track file…")
        .on_hover_text(
            "The finished immersive mix as an unencrypted IAB track file for DCPs (MXF, SMPTE ST \
             429-18), from the mixing facility. Several files play one after the other. The DCP \
             also needs the normal 5.1 or 7.1 sound, and gets 16 channels: channel 14 holds the \
             sync signal",
        )
        .clicked()
    {
        let files = kdcp_ui::files::choose_files("Choose the immersive audio track files");
        if !files.is_empty() {
            film.immersive_audio
                .get_or_insert_default()
                .files
                .extend(files);
            film.audio.channels = kdcp_project::ImmersiveAudio::CHANNELS;
        }
    }
}

fn markers(ui: &mut egui::Ui, t: &Tokens, film: &mut Film, length: u64) {
    let rate = film.frame_rate();
    let m = &mut film.markers;
    let rows: [(&str, &str, &mut Option<u64>); 10] = [
        (
            "FFOC",
            "First frame of content (default: frame 1)",
            &mut m.ffoc,
        ),
        (
            "LFOC",
            "Last frame of content (default: last frame)",
            &mut m.lfoc,
        ),
        ("FFTC", "First frame of title credits", &mut m.fftc),
        ("LFTC", "Last frame of title credits", &mut m.lftc),
        ("FFOI", "First frame of intermission", &mut m.ffoi),
        ("LFOI", "Last frame of intermission", &mut m.lfoi),
        (
            "FFEC",
            "First frame of end credits (required for features)",
            &mut m.ffec,
        ),
        ("LFEC", "Last frame of end credits", &mut m.lfec),
        (
            "FFMC",
            "First frame of moving credits (required for features)",
            &mut m.ffmc,
        ),
        ("LFMC", "Last frame of moving credits", &mut m.lfmc),
    ];
    for (label, help, value) in rows {
        row(ui, t, label, |ui| {
            let mut on = value.is_some();
            if toggle(ui, t, &mut on).on_hover_text(help).changed() {
                *value = on.then_some(length.saturating_sub(1).min(1));
            }
            if let Some(v) = value {
                kdcp_ui::widgets::timecode_field(ui, t, v, rate);
            }
        });
    }
}

fn metadata(ui: &mut egui::Ui, t: &Tokens, film: &mut Film) {
    let md = &mut film.metadata;
    row(ui, t, "Issuer", |ui| text(ui, &mut md.issuer, 200.0));
    row(ui, t, "Creator", |ui| text(ui, &mut md.creator, 200.0));
    for (label, v) in [
        ("Distributor", &mut md.distributor),
        ("Facility", &mut md.facility),
        ("Chain", &mut md.chain),
    ] {
        row(ui, t, label, |ui| {
            let mut s = v.clone().unwrap_or_default();
            if text(ui, &mut s, 200.0).changed() {
                *v = (!s.is_empty()).then_some(s);
            }
        });
    }
    row(ui, t, "Release territory", |ui| {
        text(ui, &mut md.release_territory, 60.0)
    });
    row(ui, t, "Version number", |ui| {
        let mut v = md.version_number as i64;
        if hot_int(ui, t, &mut v, 1..=999, "").changed() {
            md.version_number = v as u32;
        }
    });
    section(ui, t, "Ratings");
    let mut remove = None;
    for (i, r) in md.ratings.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut r.agency)
                    .hint_text("agency URI")
                    .desired_width(180.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut r.label)
                    .hint_text("label")
                    .desired_width(60.0),
            );
            if ui.small_button("×").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        md.ratings.remove(i);
    }
    if ui.small_button("Add rating").clicked() {
        md.ratings.push(Rating::default());
    }
}
