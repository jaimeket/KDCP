//! Q3: IMF packages (Application 2E) that Netflix Photon (which also validates against the SMPTE
//! schemas) and asdcplib accept: from the writers alone, and through `make_dcp` from media.

use std::path::Path;

use kdcp_core::{Rational, Timestamp, Uuid};
use kdcp_dcp::TrackFileEntry;
use kdcp_imf::{
    Cpl, EssenceDescriptor, Imp, PackageOptions, Resource, Segment, Sequence, SequenceKind,
    application, regxml, write_package,
};
use kdcp_j2k::{Chroma, Coding, MasterParams, PlanarImage, encode_master, imf_rsiz};
use kdcp_mxf::mca::ImfSoundfield;
use kdcp_mxf::{
    ImfColour, ImfEssence, ImfSamples, ImfTrackFileWriter, ImfWriterOptions, TrackFile,
};
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::{MadeDcp, MakeOptions, make_dcp};
use kdcp_project::{Content, Film, ImfColourSpace, ImfSampling, OutputFormat, ReelMode, Reference};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, require, run_tool};

/// Photon on a package: it lists nothing but "no errors".
fn photon(dir: &Path) {
    if require(Tool::Photon).is_none() {
        return;
    }
    let out = std::process::Command::new(Tool::Photon.path().unwrap())
        .arg(dir)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && !text.contains("ERROR") && !text.contains("FATAL"),
        "Photon:\n{text}"
    );
    // It did look at the composition, not only at the asset map.
    assert!(text.contains("CPL_"), "Photon:\n{text}");
}

/// asdcplib parses the file and gives back exactly the essence that went in: one buffer per
/// frame, or a single one with the samples or the document.
fn asdcplib_reads(file: &Path, essence: &[Vec<u8>]) {
    if require(Tool::As02Info).is_none() || require(Tool::As02Unwrap).is_none() {
        return;
    }
    // The bit-rate limit is given because the tool's own table only has the cinema profiles.
    run_tool(
        Tool::As02Info,
        &["-H", "-t", "9999", file.to_str().unwrap()],
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let prefix = out.path().join("out");
    run_tool(
        Tool::As02Unwrap,
        &[file.to_str().unwrap(), prefix.to_str().unwrap()],
    )
    .unwrap();
    let mut files: Vec<_> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), essence.len(), "{}", file.display());
    for (f, e) in files.iter().zip(essence) {
        let got = std::fs::read(f).unwrap();
        let same = match got.strip_prefix(b"RIFF") {
            None => got == *e,
            // The tool reads sound in 24 fps frames and fills up the last one.
            Some(_) => got[got.windows(4).position(|w| w == b"data").unwrap() + 8..].starts_with(e),
        };
        assert!(same, "{}: {}", file.display(), f.display());
    }
}

/// A moving ramp.
fn picture(n: u64, chroma: Chroma, depth: u8) -> PlanarImage {
    let (w, h) = (1920u32, 1080u32);
    let max = (1u32 << depth) - 1;
    let plane = |w: u32, k: u32| {
        (0..h)
            .flat_map(|y| (0..w).map(move |x| ((x * k + y * 2 + n as u32 * 16) % (max + 1)) as u16))
            .collect()
    };
    let half = if chroma == Chroma::Half { w / 2 } else { w };
    PlanarImage {
        width: w,
        height: h,
        depth,
        chroma,
        planes: [plane(w, 1), plane(half, 2), plane(half, 3)],
    }
}

/// Track files straight from the writer, in a hand-made composition.
fn package(dir: &Path, samples: ImfSamples, colour: ImfColour, coding: Coding, rate: (u32, u32)) {
    const FRAMES: u64 = 10;
    let fps = f64::from(rate.0) / f64::from(rate.1);
    let (chroma, depth) = match samples {
        ImfSamples::Rgb => (Chroma::Full, 12),
        ImfSamples::YCbCr => (Chroma::Half, 10),
    };
    let params = MasterParams {
        coding,
        colour_transform: samples == ImfSamples::Rgb,
        rsiz: imf_rsiz(1920, 1080, chroma, fps, coding).unwrap(),
    };
    let sound = |field: ImfSoundfield| ImfEssence::Sound {
        sample_rate: 48_000,
        channels: field.channels().len() as u32,
        picture_rate: rate,
        mca: field.labels("en-US"),
        title: "Test".into(),
        title_version: "Original".into(),
        content_kind: "PRM".into(),
        element_kind: "FCMP".into(),
    };
    let samples_total = FRAMES * 48_000 * u64::from(rate.1) / u64::from(rate.0);
    let tt_ns = "http://www.w3.org/ns/ttml/profile/imsc1/text";
    let mut essences = vec![(
        SequenceKind::MainImage,
        ImfEssence::Picture {
            edit_rate: rate,
            samples,
            colour,
        },
    )];
    for f in [
        ImfSoundfield::FiveOne,
        ImfSoundfield::Stereo,
        ImfSoundfield::SevenOneDs,
        ImfSoundfield::Hi,
        ImfSoundfield::Vin,
    ] {
        essences.push((SequenceKind::MainAudio, sound(f)));
    }
    essences.push((
        SequenceKind::Subtitles,
        ImfEssence::TimedText {
            edit_rate: rate,
            duration: FRAMES,
            resource_id: Uuid::new_v4(),
            namespace: tt_ns.into(),
            language: "en-US".into(),
        },
    ));

    let (mut files, mut descriptors, mut sequences) = (Vec::new(), Vec::new(), Vec::new());
    for (i, (kind, essence)) in essences.into_iter().enumerate() {
        let name = format!("track{i}.mxf");
        let path = dir.join(&name);
        let options = ImfWriterOptions::default();
        let id = options.asset_id;
        let mut w = ImfTrackFileWriter::create(&path, essence.clone(), options).unwrap();
        let mut written = Vec::new();
        let (edit_rate, duration) = match &essence {
            ImfEssence::Picture { .. } => {
                for n in 0..FRAMES {
                    let j2c = encode_master(&picture(n, chroma, depth), &params).unwrap();
                    written.push(j2c);
                }
                (rate, FRAMES)
            }
            ImfEssence::Sound { channels, .. } => {
                let bytes = samples_total as usize * *channels as usize * 3;
                written.push((0..bytes).map(|i| (i / 7) as u8).collect());
                ((48_000, 1), samples_total)
            }
            ImfEssence::TimedText { .. } => {
                let xml =
                    r#"<tt xmlns="http://www.w3.org/ns/ttml" xml:lang="en-US"><head/><body/></tt>"#;
                written.push(xml.as_bytes().to_vec());
                (rate, FRAMES)
            }
        };
        for e in &written {
            w.write(e).unwrap();
        }
        let done = w.finish().unwrap();
        assert_eq!(done.duration, duration, "{name}");
        asdcplib_reads(&path, &written);
        let xml = regxml::descriptor_xml(TrackFile::open(&path).unwrap().descriptor_sets())
            .unwrap_or_else(|| panic!("{name}: no descriptor"));
        let encoding = Uuid::new_v4();
        descriptors.push(EssenceDescriptor { id: encoding, xml });
        sequences.push(Sequence {
            kind,
            id: Uuid::new_v4(),
            track_id: Uuid::new_v4(),
            resources: vec![Resource::whole(id, encoding, edit_rate, duration)],
        });
        files.push(TrackFileEntry {
            id,
            file_name: name,
        });
    }
    let mut cpl = Cpl {
        id: Uuid::new_v4(),
        title: "Test & more".into(),
        annotation: None,
        issue_date: Timestamp::now(),
        issuer: "Test".into(),
        creator: "KDCP".into(),
        content_kind: "test".into(),
        version: (format!("urn:uuid:{}", Uuid::new_v4()), "Original".into()),
        edit_rate: rate,
        descriptors,
        applications: vec![application(colour, depth).into()],
        segments: vec![Segment {
            id: Uuid::new_v4(),
            markers: vec![kdcp_imf::Marker {
                label: "FFOC".into(),
                offset: 0,
            }],
            sequences,
        }],
    };
    write_package(
        dir,
        &mut cpl,
        &files,
        &PackageOptions {
            issuer: "Test",
            creator: "KDCP",
            annotation: "Test & more",
            issue_date: Timestamp::now(),
        },
        |_| {},
    )
    .unwrap();

    let read = Imp::open(dir).unwrap();
    assert_eq!(read.check(&[], true), Vec::<String>::new());
    assert_eq!(read.cpls[0].duration(), FRAMES);
    assert_eq!(read.cpls[0].segments, cpl.segments);
    photon(dir);
}

#[test]
fn rgb_lossless_24_from_the_writers() {
    let d = tempfile::tempdir().unwrap();
    package(
        d.path(),
        ImfSamples::Rgb,
        ImfColour::Bt709,
        Coding::Lossless,
        (24, 1),
    );
}

#[test]
fn ycbcr_lossy_2997_from_the_writers() {
    let d = tempfile::tempdir().unwrap();
    package(
        d.path(),
        ImfSamples::YCbCr,
        ImfColour::Bt2020,
        Coding::Lossy {
            max_bytes: 1_600_000,
        },
        (30_000, 1001),
    );
}

/// An examined clip: a moving test picture, a 1 kHz tone left and 2 kHz right.
fn clip(dir: &Path, name: &str, rate: &str, seconds: f64) -> Content {
    let path = generate_clip(
        dir,
        name,
        &ClipSpec {
            frame_rate: rate.into(),
            seconds,
            ..ClipSpec::default()
        },
    )
    .unwrap();
    let mut c = Content::new(path);
    examine_content(&mut c, 8).unwrap();
    c
}

fn film() -> Film {
    let mut film = Film::new("An IMF & more");
    film.output_format = OutputFormat::Imf;
    film.dcp.content_kind = kdcp_dcp::cpl::ContentKind::Test;
    film.audio.channels = 8;
    film
}

fn make(film: &Film, output: &Path) -> MadeDcp {
    let made = make_dcp(
        film,
        &MakeOptions {
            output: Some(output.to_path_buf()),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    let report = made.report.as_ref().unwrap();
    assert!(report.findings.is_empty(), "{:#?}", report.findings);
    assert_eq!(Imp::open(output).unwrap().check(&[], true).len(), 0);
    made
}

/// The track files of one kind of sequence, by segment.
fn files(imp: &Imp, kind: &SequenceKind) -> Vec<Vec<std::path::PathBuf>> {
    imp.cpls[0]
        .segments
        .iter()
        .map(|s| {
            s.sequences
                .iter()
                .filter(|q| q.kind == *kind)
                .flat_map(|q| &q.resources)
                .map(|r| imp.files.get(&r.track_file_id).cloned().unwrap_or_default())
                .collect()
        })
        .collect()
}

/// Frame `n` of a video as FFmpeg decodes it, in `format`.
fn ffmpeg_frame(file: &Path, n: u32, format: &str) -> Vec<u16> {
    let out = std::process::Command::new(Tool::Ffmpeg.path().unwrap())
        .args(["-v", "error", "-i", file.to_str().unwrap()])
        .args(["-vf", &format!("select=eq(n\\,{n})"), "-frames:v", "1"])
        .args(["-pix_fmt", format, "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success() && !out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect()
}

fn mean_difference(a: &[u16], b: &[u16]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    sum as f64 / a.len() as f64
}

#[test]
fn makes_an_imf_and_a_supplemental_package() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let mut film = film();
    let mut first = clip(d.path(), "a.mov", "24000/1001", 1.5);
    first.audio.mapping.set(0, 6, 1.0); // a hearing-impaired mix
    film.content.push(first.clone());
    film.content
        .push(clip(d.path(), "b.mov", "24000/1001", 1.25));
    film.dcp.reels = ReelMode::ByContent;
    let srt = |name: &str, text: &str| {
        let path = d.path().join(name);
        std::fs::write(&path, format!("1\n00:00:00,500 --> 00:00:02,000\n{text}\n")).unwrap();
        let mut c = Content::new(path);
        examine_content(&mut c, 8).unwrap();
        c
    };
    let mut english = srt("en.srt", "Hello <i>there</i>");
    english.text.language = Some("en".into());
    film.content.push(english);

    let ov = d.path().join("ov");
    let made = make(&film, &ov);
    assert_eq!((made.frames, made.reels), (66, 2));
    assert_eq!(made.warnings, Vec::<String>::new());
    photon(&ov);
    let imp = Imp::open(&ov).unwrap();
    assert_eq!(imp.cpls[0].edit_rate, (24_000, 1001));
    assert_eq!(imp.cpls[0].segments[0].markers[0].label, "FFOC");
    // 5.1 and the hearing-impaired mix; 2002 samples a frame.
    let sound = files(&imp, &SequenceKind::MainAudio);
    assert_eq!(sound.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2]);
    let main = TrackFile::open(&sound[0][0]).unwrap();
    assert_eq!(
        (main.edit_rate(), main.duration()),
        ((48_000, 1), 36 * 2002)
    );

    // The picture is the source's: FFmpeg decodes both to the same 10-bit 4:2:2, but for the
    // source's own 8 bits and 4:2:0. The second segment starts with the second clip.
    let picture = files(&imp, &SequenceKind::MainImage);
    for (clip, file) in [("a.mov", &picture[0][0]), ("b.mov", &picture[1][0])] {
        let got = ffmpeg_frame(file, 7, "yuv422p10le");
        let want = ffmpeg_frame(&d.path().join(clip), 7, "yuv422p10le");
        let luma = 1920 * 1080;
        let y = mean_difference(&got[..luma], &want[..luma]);
        let c = mean_difference(&got[luma..], &want[luma..]);
        assert!(y < 2.5 && c < 8.0, "{clip}: luma {y:.2}, chroma {c:.2}");
        let other = ffmpeg_frame(&d.path().join(clip), 9, "yuv422p10le");
        assert!(mean_difference(&got[..luma], &other[..luma]) > 2.0 * y);
    }

    // The subtitle crosses the cut: frames 12–48 are 12–36 and 0–12 of the segments.
    let text = files(&imp, &SequenceKind::Subtitles);
    for (file, times) in text
        .iter()
        .zip(["begin=\"12f\" end=\"36f\"", "begin=\"0f\" end=\"12f\""])
    {
        if require(Tool::As02Unwrap).is_none() {
            break;
        }
        let xml = d.path().join("subs.xml");
        run_tool(
            Tool::As02Unwrap,
            &[file[0].to_str().unwrap(), xml.to_str().unwrap()],
        )
        .unwrap();
        let xml = std::fs::read_to_string(xml).unwrap();
        assert!(xml.contains(times), "{xml}");
        assert!(xml.contains("Hello <span tts:fontStyle=\"italic\">there</span>"));
    }

    // A French version on top: new sound and subtitles, the original's pictures.
    let mut french = self::film();
    french.reference = Some(Reference {
        path: ov.clone(),
        cpl: None,
    });
    french.audio.language = "fr".into();
    first.video.use_video = false;
    french.content.push(first);
    let mut text = srt("fr.srt", "Bonjour");
    text.text.language = Some("fr".into());
    french.content.push(text);
    let out = d.path().join("fr");
    let made = make_dcp(
        &french,
        &MakeOptions {
            output: Some(out.clone()),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    assert!(made.report.unwrap().is_ok());
    assert_eq!((made.frames, made.reels), (66, 2));
    let sup = Imp::open(&out).unwrap();
    assert_eq!(sup.check(std::slice::from_ref(&imp), true).len(), 0);
    let mxfs = |dir: &Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|e| e == "mxf")
            })
            .count()
    };
    assert_eq!(
        mxfs(&out),
        2 * 3,
        "sound, hearing-impaired and subtitles only"
    );
    let picture_ids = |imp: &Imp| {
        imp.cpls[0]
            .segments
            .iter()
            .map(|s| s.sequences[0].resources[0].track_file_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(picture_ids(&sup), picture_ids(&imp));
    photon(&out);
}

#[test]
fn fractional_rates_end_on_a_sound_sample() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let mut film = film();
    // 32 frames at 29.97 fps, where only every fifth ends on a sample.
    film.content.push(clip(
        d.path(),
        "a.mov",
        "30000/1001",
        32.0 * 1001.0 / 30_000.0,
    ));
    film.audio.channels = 2;
    film.imf.samples = ImfSampling::Rgb12;
    film.imf.colour = ImfColourSpace::Rec2020;
    film.imf.lossless = true;
    assert_eq!(film.edit_rate(), Rational::new(30_000, 1001).unwrap());
    let out = d.path().join("imf");
    let made = make(&film, &out);
    assert_eq!(made.frames, 35);
    assert!(
        made.warnings[0].contains("3 black frame"),
        "{:?}",
        made.warnings
    );
    photon(&out);
    let imp = Imp::open(&out).unwrap();
    let sound = files(&imp, &SequenceKind::MainAudio);
    let sound = TrackFile::open(&sound[0][0]).unwrap();
    assert_eq!(sound.duration(), 7 * 8008);
}
