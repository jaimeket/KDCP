//! The headless commands (plan §7.6): `new`, `add`, `set`, `make`, `verify`, `info`.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{Context, bail};
use kdcp_pipeline::edit::EditJob;
use kdcp_pipeline::{MakeOptions, Progress, Stage, make_dcp};
use kdcp_project::playlist::{FrameRateChange, Playlist};
use kdcp_project::{Content, ContentType, Film};

/// `kdcp new <dir> --name X [--template T]`
pub fn new(dir: &Path, name: &str, template: Option<&Path>) -> anyhow::Result<()> {
    if kdcp_project::project_file(dir).exists() {
        bail!("{} already holds a project", dir.display());
    }
    let film = match template {
        Some(t) => {
            let t = resolve_template(t);
            Film::from_template(&Film::load(&t)?, name)
        }
        None => Film::new(name),
    };
    film.save(dir)?;
    println!("created {} (\"{name}\")", dir.display());
    Ok(())
}

/// A template given by name is looked up in `<config>/templates/<name>.kdcp`.
fn resolve_template(t: &Path) -> PathBuf {
    if t.exists() {
        return t.to_path_buf();
    }
    kdcp_pipeline::certs::config_dir()
        .join("templates")
        .join(t)
        .with_extension("kdcp")
}

/// `kdcp add <project> <media...>`: examines and appends each file.
pub fn add(project: &Path, media: &[PathBuf]) -> anyhow::Result<()> {
    let mut film = Film::load(project)?;
    for m in media {
        let path = std::fs::canonicalize(m).with_context(|| format!("{}", m.display()))?;
        let mut c = Content::new(path);
        kdcp_pipeline::examine::examine_content(&mut c, film.audio.channels)?;
        film.content.push(c);
        // Described after adding: the first video content can decide the DCP frame rate.
        let n = film.content.len() - 1;
        let c = &film.content[n];
        println!("added {}", describe(c, &film));
        for (i, a) in c.examined.iter().flat_map(|e| e.audio.iter()).enumerate() {
            if let Some(p) = &a.problem {
                println!(
                    "  warning: audio stream {} can't be decoded: {p}{}",
                    i + 1,
                    if i == c.audio.stream && c.audio.use_audio {
                        format!(
                            " (make will stop: `kdcp set` content.{n}.audio.use_audio=false, or \
                             choose another stream with content.{n}.audio.stream)"
                        )
                    } else {
                        String::new()
                    }
                );
            }
        }
    }
    film.save(project)?;
    let p = Playlist::new(&film);
    println!(
        "timeline: {} frames at {} fps ({})",
        p.length,
        p.frame_rate.fps(),
        seconds(p.length, p.frame_rate.fps())
    );
    Ok(())
}

fn describe(c: &Content, film: &Film) -> String {
    let name = c
        .path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into());
    let Some(ex) = &c.examined else {
        return format!("{name} (not examined)");
    };
    let mut parts = vec![format!(
        "{name}: {}",
        match ex.kind {
            ContentType::Movie if ex.video.is_none() => "sound",
            ContentType::Movie => "movie",
            ContentType::ImageSequence => "image sequence",
            ContentType::Still => "still image",
            ContentType::Subtitles => "subtitles",
        }
    )];
    if let Some(v) = &ex.video {
        parts.push(format!("{}×{}", v.width, v.height));
        if ex.kind != ContentType::Still {
            parts.push(format!(
                "{:.3} fps, {} frames",
                v.frame_rate.to_f64(),
                v.frames
            ));
            if let Some(h) = FrameRateChange::new(v.frame_rate, film.edit_rate()).hint() {
                parts.push(h);
            }
        }
    }
    if ex.kind == ContentType::Subtitles {
        parts.push(format!(
            "until {:.1} s, language {}{}",
            ex.duration_seconds.unwrap_or(0.0),
            c.text
                .language
                .as_deref()
                .unwrap_or("(film audio language)"),
            if c.text.burn_in { ", burned in" } else { "" }
        ));
    }
    let mut text = parts.join(", ");
    for (i, a) in ex.audio.iter().enumerate() {
        let codec = if a.codec.is_empty() {
            String::new()
        } else {
            format!("{}, ", a.codec)
        };
        let used = if c.audio.use_audio && i == c.audio.stream {
            ""
        } else {
            " (not used)"
        };
        text += &format!(
            "\n      audio {}: {codec}{} ({} ch), {} Hz{used}",
            i + 1,
            a.layout,
            a.channels,
            a.sample_rate
        );
        for (level, note) in a.notes() {
            let kind = if level == kdcp_project::NoteLevel::Warning {
                "warning"
            } else {
                "note"
            };
            text += &format!("\n        {kind}: {note}");
        }
    }
    text
}

fn seconds(frames: u64, fps: u32) -> String {
    let s = frames as f64 / fps.max(1) as f64;
    format!("{}:{:05.2}", (s / 60.0).floor(), s % 60.0)
}

/// `kdcp set <project> key=value...`
pub fn set(project: &Path, assignments: &[String]) -> anyhow::Result<()> {
    let mut film = Film::load(project)?;
    for a in assignments {
        kdcp_project::set::apply(&mut film, a)?;
        // Files are given from the current folder; the project is used from others too.
        let immersive = film.immersive_audio.iter_mut().flat_map(|i| &mut i.files);
        for path in immersive.chain(film.sign_language.iter_mut().map(|s| &mut s.path)) {
            *path = std::path::absolute(&*path)?;
        }
        let key = a.split_once('=').map_or(a.as_str(), |(k, _)| k.trim());
        println!("{key} = {}", kdcp_project::set::get(&film, key)?);
    }
    film.save(project)?;
    Ok(())
}

/// Prints progress to stderr. On a terminal: one line rewritten at most 10× a second. Otherwise
/// (logs, CI): a plain line per stage and every 10%.
fn progress_printer() -> impl Fn(Progress) + Sync {
    let tty = std::io::stderr().is_terminal();
    let last = Mutex::new((Instant::now(), None::<Stage>, 0u64));
    move |p: Progress| {
        let mut l = last.lock().expect("progress lock");
        let decile = p.done * 10 / p.total.max(1);
        let new_stage = l.1 != Some(p.stage);
        let due = if tty {
            new_stage || p.done == p.total || l.0.elapsed().as_millis() >= 100
        } else {
            new_stage || decile != l.2
        };
        if !due {
            return;
        }
        *l = (Instant::now(), Some(p.stage), decile);
        let line = match p.stage {
            Stage::Video => {
                let eta = p.fps.filter(|f| *f > 0.0).map_or(String::new(), |f| {
                    let left = (p.total - p.done) as f64 / f;
                    format!(
                        ", {f:.1} fps, ETA {:.0}:{:02.0}",
                        (left / 60.0).floor(),
                        left % 60.0
                    )
                });
                format!("picture {}/{}{eta}", p.done, p.total)
            }
            Stage::Audio => format!("sound {}/{}", p.done, p.total),
            Stage::Hashing => format!(
                "hashing {:.0}%",
                p.done as f64 * 100.0 / p.total.max(1) as f64
            ),
            Stage::Verifying => "verifying".into(),
        };
        if tty {
            eprint!("\r\x1b[2K{line}");
            let _ = std::io::stderr().flush();
        } else {
            eprintln!("{line}");
        }
    }
}

/// `kdcp make <project> [--output DIR] [--threads N] [--force] [--no-verify] [--imf]`
pub fn make(
    project: &Path,
    output: Option<PathBuf>,
    threads: Option<usize>,
    force: bool,
    verify: bool,
    imf: bool,
) -> anyhow::Result<()> {
    if kdcp_pipeline::edit::is_edit_project(project) {
        if imf {
            bail!("this project edits a DCP, so it can't make an IMF");
        }
        let dir = if project.is_dir() {
            project
        } else {
            project.parent().unwrap_or(Path::new("."))
        };
        let mut job = EditJob::load(project)?;
        if let Some(o) = output {
            job.output = o;
        }
        job.overwrite |= force;
        return run_edit(&job.resolved(dir)?, threads);
    }
    let mut film = Film::load(project)?;
    if imf {
        film.output_format = kdcp_project::OutputFormat::Imf;
    }
    let project_dir = if project.is_dir() {
        project.to_path_buf()
    } else {
        project.parent().unwrap_or(Path::new(".")).to_path_buf()
    };
    let signer = if film.dcp.signed && !film.is_imf() {
        Some(kdcp_pipeline::certs::load_or_create_signer(
            &kdcp_pipeline::certs::config_dir(),
        )?)
    } else {
        None
    };
    let tty = std::io::stderr().is_terminal();
    let progress = progress_printer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(project_dir),
            output,
            threads,
            signer: signer.as_ref(),
            overwrite: force,
            verify,
            progress: Some(&progress),
            ..MakeOptions::default()
        },
    )?;
    if tty {
        eprint!("\r\x1b[2K");
    }
    let secs = made.elapsed.as_secs_f64();
    println!("made {}", made.dir.display());
    println!(
        "  {} frames in {} {}; {} encoded, {} from cache, {} copied; {:.1} s ({:.1} fps)",
        made.frames,
        made.reels,
        if film.is_imf() {
            "segment(s)"
        } else {
            "reel(s)"
        },
        made.encoded,
        made.cached,
        made.copied,
        secs,
        made.frames as f64 / secs.max(1e-9)
    );
    if made.picture_mean_mbps > 0.0 {
        println!(
            "  picture: mean {:.1}, peak {:.1} Mbit/s",
            made.picture_mean_mbps, made.picture_peak_mbps
        );
    }
    if made.concealed_audio_seconds > 0.0 {
        println!(
            "  sound: {:.2} s couldn't be decoded (damaged data) and is silent",
            made.concealed_audio_seconds
        );
    }
    for w in &made.warnings {
        println!("  warning: {w}");
    }
    if let Some(r) = &made.report {
        print_findings(r);
        if !r.is_ok() {
            bail!("the package failed verification");
        }
    }
    Ok(())
}

fn print_findings(r: &kdcp_dcp::verify::Report) {
    if r.findings.is_empty() {
        println!("  verify: no findings");
    }
    for f in &r.findings {
        println!("  {:?} [{}] {}", f.severity, f.code, f.message);
    }
}

/// `kdcp verify <dcp> [--with <ov>]... [--json] [--no-hash]`; exit code 1 when there are errors.
pub fn verify(dir: &Path, with: &[PathBuf], json: bool, hashes: bool) -> anyhow::Result<bool> {
    let report = match kdcp_pipeline::check_imf(dir, with, hashes) {
        Some(report) => report?,
        None => kdcp_dcp::verify::verify_with_references(
            dir,
            with,
            &kdcp_dcp::verify::Options {
                check_hashes: hashes,
                ..Default::default()
            },
        ),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", dir.display());
        print_findings(&report);
        println!("{}", if report.is_ok() { "OK" } else { "FAILED" });
    }
    Ok(report.is_ok())
}

/// `kdcp info <project|dcp|mxf>`
pub fn info(path: &Path) -> anyhow::Result<()> {
    if kdcp_pipeline::edit::is_edit_project(path) {
        return edit_info(path);
    }
    if kdcp_project::project_file(path).is_file() && path.is_dir() {
        return project_info(path);
    }
    if path.is_dir() {
        return match kdcp_imf::Imp::open(path) {
            Ok(imp) if !imp.cpls.is_empty() => {
                imf_info(&imp);
                Ok(())
            }
            _ => dcp_info(path),
        };
    }
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mxf"))
    {
        return mxf_info(path);
    }
    if path.extension().is_some_and(|e| e == "kdcp") {
        return project_info(path);
    }
    bail!("{}: not a project, DCP folder or MXF file", path.display())
}

/// An edit project: its source and what the edit will change.
fn edit_info(path: &Path) -> anyhow::Result<()> {
    let job = EditJob::load(path)?;
    println!("edit of {} (composition #{})", job.dcp.display(), job.cpl);
    if !job.output.as_os_str().is_empty() {
        println!("  output: {}", job.output.display());
    }
    for line in job.describe(&kdcp_pipeline::certs::config_dir())? {
        println!("  {line}");
    }
    Ok(())
}

fn project_info(path: &Path) -> anyhow::Result<()> {
    let film = Film::load(path)?;
    let p = Playlist::new(&film);
    let (w, h) = film.container_size();
    println!("project \"{}\"", film.name);
    if film.is_imf() {
        println!(
            "  IMF {w}×{h}, {}, {}, {}, {:.3} fps, {} ch audio, {:?}",
            film.imf.samples.label(),
            film.imf.colour.label(),
            if film.imf.lossless {
                "lossless".into()
            } else {
                format!("{} Mbit/s", film.imf.bandwidth_mbps)
            },
            film.edit_rate().to_f64(),
            film.audio.channels,
            film.dcp.content_kind
        );
    } else {
        println!(
            "  {:?} {:?} {w}×{h}, {} fps, {} Mbit/s{} ({:?} quality), {} ch audio, {:?}{}",
            film.dcp.standard,
            film.dcp.container,
            film.frame_rate().fps(),
            film.dcp.bandwidth_mbps,
            if film.dcp.higher_bitrates {
                " (higher bit rates, not DCI)"
            } else {
                ""
            },
            film.dcp.quality,
            film.audio.channels,
            film.dcp.content_kind,
            if film.dcp.encrypted {
                ", encrypted"
            } else {
                ""
            }
        );
    }
    println!("  output name: {}", film.dcp_name("YYYYMMDD"));
    println!(
        "  timeline: {} frames ({}), {} reel(s)",
        p.length,
        seconds(p.length, p.frame_rate.fps()),
        p.reels(&film).len()
    );
    for (i, c) in film.content.iter().enumerate() {
        println!("  [{i}] {}", describe(c, &film));
    }
    Ok(())
}

/// An IMF package: every composition with its segments and what each virtual track plays.
fn imf_info(imp: &kdcp_imf::Imp) {
    println!("IMF {}", imp.dir.display());
    for cpl in &imp.cpls {
        let (n, d) = cpl.edit_rate;
        let frames = cpl.duration();
        println!(
            "  CPL {} \"{}\" {}: {} segment(s), {frames} frames ({}) at {n}/{d} fps",
            cpl.id,
            cpl.title,
            cpl.content_kind,
            cpl.segments.len(),
            seconds(frames, n.div_ceil(d))
        );
        println!("    {}", cpl.applications.join(" "));
        for (i, s) in cpl.segments.iter().enumerate() {
            let markers: Vec<String> = s
                .markers
                .iter()
                .map(|m| format!("{}@{}", m.label, m.offset))
                .collect();
            println!("    segment {}: {}", i + 1, markers.join(" "));
            for q in &s.sequences {
                for r in &q.resources {
                    let what = cpl
                        .descriptors
                        .iter()
                        .find(|d| d.id == r.source_encoding)
                        .map_or("no descriptor".into(), |d| d.summary());
                    let file = imp.files.get(&r.track_file_id).map_or_else(
                        || format!("{} (in another package)", r.track_file_id),
                        |f| {
                            f.file_name()
                                .map_or(String::new(), |n| n.to_string_lossy().into_owned())
                        },
                    );
                    let part = if r.entry_point == 0 && r.source_duration == r.intrinsic_duration {
                        String::new()
                    } else {
                        format!(" from {} for {}", r.entry_point, r.source_duration)
                    };
                    println!("      {}: {what}; {file}{part}", q.kind.element());
                }
            }
        }
    }
}

fn dcp_info(dir: &Path) -> anyhow::Result<()> {
    let dcp = kdcp_dcp::reader::Dcp::open(dir)?;
    println!("DCP {} ({:?})", dir.display(), dcp.standard);
    for c in &dcp.cpls {
        let cpl = &c.cpl;
        let encrypted = cpl.reels.iter().any(|r| {
            r.picture.as_ref().is_some_and(|p| p.asset.key_id.is_some())
                || r.sound.as_ref().is_some_and(|s| s.key_id.is_some())
        });
        println!(
            "  CPL {} \"{}\" {:?}: {} reel(s), {} frames{}{}",
            cpl.id,
            cpl.content_title,
            cpl.content_kind,
            cpl.reels.len(),
            cpl.duration(),
            if c.signed { ", signed" } else { "" },
            if encrypted { ", encrypted" } else { "" }
        );
        for (i, r) in cpl.reels.iter().enumerate() {
            let pic = r.picture.as_ref().map_or(String::from("-"), |p| {
                format!(
                    "{}×{} @ {}/{}",
                    p.screen_aspect.0, p.screen_aspect.1, p.frame_rate.0, p.frame_rate.1
                )
            });
            let markers = r.markers.as_ref().map_or(String::new(), |m| {
                let l: Vec<String> = m
                    .markers
                    .iter()
                    .map(|m| format!("{}@{}", m.label, m.offset))
                    .collect();
                format!(", markers {}", l.join(" "))
            });
            println!(
                "    reel {}: {} frames, picture {pic}, sound {}{}{markers}",
                i + 1,
                r.duration(),
                if r.sound.is_some() { "yes" } else { "no" },
                if r.immersive.is_some() {
                    ", immersive audio"
                } else {
                    ""
                }
            );
        }
    }
    Ok(())
}

fn mxf_info(path: &Path) -> anyhow::Result<()> {
    let tf = kdcp_mxf::TrackFile::open(path)?;
    let (n, d) = tf.edit_rate();
    let what = match tf.descriptor() {
        kdcp_mxf::Descriptor::Picture {
            width,
            height,
            rsiz,
        } => {
            format!("picture {width}×{height} (Rsiz {rsiz})")
        }
        kdcp_mxf::Descriptor::Sound {
            sample_rate,
            channels,
            bits,
        } => format!("sound {channels} ch, {sample_rate} Hz, {bits}-bit"),
        kdcp_mxf::Descriptor::TimedText {
            resource_id,
            language,
            resources,
            ..
        } => format!(
            "timed text \"{language}\" (document {resource_id}, {} font(s))",
            resources.len()
        ),
        kdcp_mxf::Descriptor::Immersive {
            max_channels,
            max_objects,
            first_frame,
            ..
        } => {
            let max = |n: &Option<u16>| n.map_or("?".into(), |n| n.to_string());
            format!(
                "immersive audio (IAB), up to {} channels and {} objects, first frame {first_frame}",
                max(max_channels),
                max(max_objects)
            )
        }
        kdcp_mxf::Descriptor::AuxData { coding } => {
            let ul: String = coding.iter().map(|b| format!("{b:02x}")).collect();
            format!("auxiliary data (coding {ul})")
        }
    };
    println!("MXF {}", path.display());
    println!(
        "  asset {}: {what}, {} frames @ {n}/{d}, written by {}{}",
        tf.asset_id(),
        tf.duration(),
        tf.product(),
        tf.key_id()
            .map_or(String::new(), |k| format!(", encrypted (key id {k})"))
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// KDMs, DKDMs and certificates

use kdcp_core::{Timestamp, Uuid};
use kdcp_kdm::db::{CinemaDb, import_certificate};
use kdcp_kdm::{Formulation, output};
use kdcp_pipeline::kdm as kdms;

/// Parses a validity bound: `2026-10-09`, `2026-10-09T12:00`, a full ISO 8601 time, or `+7d`
/// / `+2w` / `+12h` relative to `now`. Dates without a time are midnight UTC.
pub fn parse_when(s: &str, now: Timestamp) -> anyhow::Result<Timestamp> {
    let s = s.trim();
    if let Some(rel) = s.strip_prefix('+') {
        let (n, unit) = rel.split_at(rel.len().saturating_sub(1));
        let n: i64 = n
            .parse()
            .with_context(|| format!("bad duration {s:?} (try +7d, +2w, +12h)"))?;
        let secs = match unit {
            "h" => 3600,
            "d" => 86_400,
            "w" => 7 * 86_400,
            _ => bail!("bad duration {s:?} (try +7d, +2w, +12h)"),
        };
        return Ok(now.add_seconds(n * secs));
    }
    let full = match s.len() {
        10 => format!("{s}T00:00:00+00:00"),
        16 => format!("{s}:00+00:00"),
        19 => format!("{s}+00:00"),
        _ => s.to_string(),
    };
    Timestamp::parse_iso8601(&full).with_context(|| format!("can't read the time {s:?}"))
}

pub fn parse_formulation(s: &str) -> anyhow::Result<Formulation> {
    Ok(match s {
        "mt1" | "modified-transitional-1" => Formulation::ModifiedTransitional1,
        "mmt1" | "multiple-modified-transitional-1" => Formulation::MultipleModifiedTransitional1,
        "dci-any" => Formulation::DciAny,
        "dci-specific" => Formulation::DciSpecific,
        _ => bail!("unknown formulation {s:?} (mt1, mmt1, dci-any, dci-specific)"),
    })
}

pub struct KdmArgs {
    pub project: Option<PathBuf>,
    pub dkdm: Option<PathBuf>,
    pub cpl: Option<Uuid>,
    pub certs: Vec<PathBuf>,
    pub cinema: Option<String>,
    pub screen: Option<String>,
    pub from: String,
    pub to: String,
    pub formulation: String,
    pub no_forensic_picture: bool,
    pub no_forensic_audio: bool,
    pub protect_data_channels: bool,
    pub output: Option<PathBuf>,
    pub template: Option<String>,
    pub folder_per_cinema: bool,
    pub zip: bool,
}

fn source_of(
    project: Option<&Path>,
    dkdm: Option<&Path>,
    cpl: Option<Uuid>,
    config: &Path,
    now: Timestamp,
) -> anyhow::Result<kdms::Source> {
    match (project, dkdm) {
        (Some(_), Some(_)) => bail!("give either --project or --dkdm, not both"),
        (None, None) => bail!("give --project <folder> or --dkdm <file>"),
        (None, Some(d)) => {
            let own = kdcp_pipeline::certs::load_or_create_decryption(config)?;
            kdms::dkdm_source(d, &own, now)
        }
        (Some(p), None) => {
            let cpls = kdms::project_cpls(p)?;
            let pick = match cpl {
                Some(id) => cpls
                    .iter()
                    .find(|c| c.id == id)
                    .with_context(|| format!("no composition {id} in {}", p.display()))?,
                None => {
                    let mut enc = cpls.iter().filter(|c| c.encrypted);
                    let first = enc.next().with_context(|| {
                        format!(
                            "{} has no encrypted DCP: make one with dcp.encrypted=true",
                            p.display()
                        )
                    })?;
                    if enc.next().is_some() {
                        eprintln!(
                            "note: several encrypted compositions found; using the newest (\"{}\"). Choose with --cpl.",
                            first.title
                        );
                    }
                    first
                }
            };
            kdms::project_source(p, pick)
        }
    }
}

/// `kdcp kdm`: makes KDMs for certificates or cinema-database screens.
pub fn kdm(a: KdmArgs) -> anyhow::Result<()> {
    let config = kdcp_pipeline::certs::config_dir();
    let now = Timestamp::now();
    let source = source_of(a.project.as_deref(), a.dkdm.as_deref(), a.cpl, &config, now)?;
    let mut recipients = Vec::new();
    for c in &a.certs {
        let pem = std::fs::read_to_string(c).with_context(|| format!("{}", c.display()))?;
        let imp = import_certificate(&pem, std::time::SystemTime::now())
            .map_err(|e| anyhow::anyhow!("{}: {e}", c.display()))?;
        if let Some(e) = imp.errors.first() {
            bail!("{}: {e}", c.display());
        }
        for w in &imp.warnings {
            eprintln!("warning: {}: {w}", c.display());
        }
        let name = c
            .file_stem()
            .map_or_else(|| "screen".to_string(), |n| n.to_string_lossy().into());
        recipients.push(kdms::Recipient {
            cinema: "KDM".into(),
            screen: name,
            certificate: imp.leaf,
            trusted_devices: Vec::new(),
        });
    }
    if let Some(name) = &a.cinema {
        let db = CinemaDb::load(&config)?;
        let cinema = db
            .cinemas
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .with_context(|| {
                format!(
                    "no cinema {name:?} in {}",
                    config.join("cinemas.json").display()
                )
            })?;
        for s in cinema.screens.iter().filter(|s| {
            a.screen
                .as_ref()
                .is_none_or(|n| s.name.eq_ignore_ascii_case(n))
        }) {
            let cert = s.certificate().with_context(|| {
                format!("{} / {} has no usable certificate", cinema.name, s.name)
            })?;
            recipients.push(kdms::Recipient {
                cinema: cinema.name.clone(),
                screen: s.name.clone(),
                certificate: cert,
                trusted_devices: s.trusted_devices.clone(),
            });
        }
    }
    if recipients.is_empty() {
        bail!("no recipients: give --cert <file> (repeatable) or --cinema <name>");
    }
    let window = kdms::Window {
        from: parse_when(&a.from, now)?,
        to: parse_when(&a.to, now)?,
    };
    let signer = kdcp_pipeline::certs::load_or_create_signer(&config)?;
    let files = kdms::make_kdms(
        &source,
        &recipients,
        window,
        kdms::Options {
            formulation: parse_formulation(&a.formulation)?,
            disable_forensic_picture: a.no_forensic_picture,
            disable_forensic_audio: a.no_forensic_audio,
            protect_data_channels: a.protect_data_channels,
        },
        &signer,
        now,
    )?;
    let single_file = files.len() == 1
        && !a.zip
        && a.output
            .as_ref()
            .is_some_and(|o| o.extension().is_some_and(|e| e == "xml"));
    if single_file {
        let out = a.output.as_ref().expect("checked");
        std::fs::write(out, &files[0].xml)?;
        println!("wrote {}", out.display());
    } else {
        let dir = a.output.clone().unwrap_or_else(|| PathBuf::from("."));
        let written = output::write(
            &dir,
            &files,
            &output::OutputOptions {
                template: a.template.clone().unwrap_or_default(),
                folder_per_cinema: a.folder_per_cinema,
                zip_per_cinema: a.zip,
            },
        )?;
        for p in written {
            println!("wrote {}", p.display());
        }
    }
    println!(
        "{} KDM(s) for \"{}\", valid {} to {}",
        files.len(),
        source.title,
        window.from,
        window.to
    );
    Ok(())
}

/// `kdcp dkdm`: a DKDM for the project's encrypted composition, addressed to our own
/// decryption certificate.
pub fn dkdm(project: &Path, cpl: Option<Uuid>, output: &Path) -> anyhow::Result<()> {
    let config = kdcp_pipeline::certs::config_dir();
    let now = Timestamp::now();
    let source = source_of(Some(project), None, cpl, &config, now)?;
    let own = kdcp_pipeline::certs::load_or_create_decryption(&config)?;
    let signer = kdcp_pipeline::certs::load_or_create_signer(&config)?;
    let xml = kdms::make_dkdm(&source, own.chain.leaf(), &signer, now)?;
    std::fs::write(output, xml)?;
    println!("wrote {} (DKDM for \"{}\")", output.display(), source.title);
    Ok(())
}

/// `kdcp certs init|show|export`
pub fn certs(action: &str, output: Option<&Path>) -> anyhow::Result<()> {
    let config = kdcp_pipeline::certs::config_dir();
    match action {
        "init" | "show" => {
            let signer = kdcp_pipeline::certs::load_or_create_signer(&config)?;
            let player = kdcp_pipeline::certs::load_or_create_decryption(&config)?;
            println!("config folder: {}", config.display());
            for (what, s) in [
                ("signer (signs DCPs and KDMs)", &signer),
                ("player (decrypts KDMs)", &player),
            ] {
                let l = s.chain.leaf();
                println!("{what}:");
                println!("  subject     {}", l.subject());
                println!("  thumbprint  {}", l.thumbprint());
            }
            Ok(())
        }
        "export" => {
            let player = kdcp_pipeline::certs::load_or_create_decryption(&config)?;
            let pem = player.chain.leaf().to_pem();
            match output {
                Some(o) => {
                    std::fs::write(o, pem)?;
                    println!("wrote the player certificate to {}", o.display());
                }
                None => print!("{pem}"),
            }
            Ok(())
        }
        other => bail!("unknown action {other:?} (init, show, export)"),
    }
}

/// `kdcp batch run <project...>`: makes each project (or each project inside a folder), one
/// after the other, through the same engine the app uses. Exit code 1 if any job fails.
pub fn batch_run(projects: &[PathBuf], threads: Option<usize>) -> anyhow::Result<bool> {
    use kdcp_engine::{EngineClient, JobSpec, JobState, LocalEngine, PipelineRunner};
    let mut found = Vec::new();
    for p in projects {
        if kdcp_engine::is_project(p) {
            found.push(p.clone());
        } else {
            let mut inside: Vec<PathBuf> = std::fs::read_dir(p)
                .with_context(|| format!("{}", p.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|q| kdcp_engine::is_project(q))
                .collect();
            inside.sort();
            found.append(&mut inside);
        }
    }
    if found.is_empty() {
        bail!("no projects found (a project folder holds project.kdcp or edit.kdcp)");
    }
    let engine = LocalEngine::new(
        std::sync::Arc::new(PipelineRunner {
            config_dir: kdcp_pipeline::certs::config_dir(),
            threads,
            front_end: Default::default(),
        }),
        None,
        1,
    );
    let ids: Vec<_> = found
        .iter()
        .map(|p| engine.submit(JobSpec::for_project(p.clone())))
        .collect();
    println!("{} project(s) queued", ids.len());
    let mut done = std::collections::HashSet::new();
    let mut all_ok = true;
    while done.len() < ids.len() {
        std::thread::sleep(std::time::Duration::from_millis(200));
        for j in engine.jobs() {
            if ids.contains(&j.id) && j.state.is_finished() && done.insert(j.id) {
                match &j.state {
                    JobState::Done { output, summary } => println!(
                        "ok     {} → {} ({summary})",
                        j.spec.title(),
                        output
                            .as_ref()
                            .map_or(String::new(), |o| o.display().to_string())
                    ),
                    JobState::Failed { error } => {
                        all_ok = false;
                        println!("FAILED {}: {error}", j.spec.title());
                    }
                    s => {
                        all_ok = false;
                        println!("{:?} {}", s, j.spec.title());
                    }
                }
            }
        }
    }
    Ok(all_ok)
}

/// `kdcp export <dcp> -o file [--format mp4|prores] [--half] [--kdm file]`.
pub fn export(
    dcp: &Path,
    output: &Path,
    format: &str,
    half: bool,
    subtitles: bool,
    cpl: usize,
    kdm: Option<&Path>,
) -> anyhow::Result<()> {
    use anyhow::Context;
    let format = match format {
        "mp4" => kdcp_export::Format::Mp4,
        "prores" => kdcp_export::Format::ProRes,
        other => anyhow::bail!("unknown format {other:?}: use mp4 or prores"),
    };
    let package = kdcp_playback::open_dcp(dcp).map_err(|e| anyhow::anyhow!("{e}"))?;
    let comp = kdcp_playback::Composition::open(&package, cpl)?;
    if let Some(path) = kdm {
        let xml = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        let kdm = kdcp_kdm::Kdm::parse(&xml)?;
        let own =
            kdcp_pipeline::certs::load_or_create_decryption(&kdcp_pipeline::certs::config_dir())?;
        kdm.validate(
            own.chain.leaf(),
            Some(comp.cpl.id),
            kdcp_core::Timestamp::now(),
        )?;
        comp.add_keys(&kdm.decrypt(&own.key)?);
    }
    let missing = comp.missing_keys();
    if !missing.is_empty() {
        anyhow::bail!("the DCP is encrypted: give a KDM for this machine with --kdm");
    }
    let started = std::time::Instant::now();
    kdcp_export::export(
        &comp,
        output,
        &kdcp_export::ExportOptions {
            format,
            half_size: half,
            burn_subtitles: subtitles,
            ..Default::default()
        },
        &|done, total| {
            eprint!("\r{done}/{total} frames");
        },
        &|| false,
    )?;
    eprintln!();
    println!(
        "wrote {} in {:.1}s",
        output.display(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// `kdcp qc <dcp> [--cpl N] [--kdm file] [--json] [--html file] [--no-hash]`: the verifier's
/// findings plus picture bitrate and sound measurements. Exit status is non-zero on errors.
pub fn qc(
    dcp: &Path,
    cpl: usize,
    kdm: Option<&Path>,
    json: bool,
    html: Option<&Path>,
    hashes: bool,
    limit_mbps: f64,
) -> anyhow::Result<bool> {
    use anyhow::Context;
    let verify = kdcp_dcp::verify::verify(
        dcp,
        &kdcp_dcp::verify::Options {
            check_hashes: hashes,
            allow_higher_bitrate: limit_mbps > kdcp_playback::qc::LIMIT_MBPS,
            ..Default::default()
        },
    );
    let package = kdcp_playback::open_dcp(dcp).map_err(|e| anyhow::anyhow!("{e}"))?;
    let comp = kdcp_playback::Composition::open(&package, cpl)?;
    if let Some(path) = kdm {
        let xml = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        let kdm = kdcp_kdm::Kdm::parse(&xml)?;
        let own =
            kdcp_pipeline::certs::load_or_create_decryption(&kdcp_pipeline::certs::config_dir())?;
        kdm.validate(
            own.chain.leaf(),
            Some(comp.cpl.id),
            kdcp_core::Timestamp::now(),
        )?;
        comp.add_keys(&kdm.decrypt(&own.key)?);
    }
    if !comp.missing_keys().is_empty() {
        anyhow::bail!("the DCP is encrypted: give a KDM for this machine with --kdm");
    }
    let report = kdcp_playback::qc::analyse_with_limit(
        &comp,
        limit_mbps,
        &|done, total| {
            if !json {
                eprint!("\r{done}/{total} frames");
            }
        },
        &|| false,
    )?;
    if !json {
        eprintln!();
    }
    let ok = verify.is_ok() && report.is_ok();
    if let Some(path) = html {
        std::fs::write(path, qc_html(&verify, &report))
            .with_context(|| path.display().to_string())?;
        println!("wrote {}", path.display());
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": ok,
                "verifier": verify,
                "qc": report,
            }))?
        );
    } else {
        println!(
            "{} ({} frames at {} fps)",
            report.title, report.frames, report.fps
        );
        print_findings(&verify);
        let p = &report.picture;
        println!(
            "  picture: mean {:.1} Mbit/s, peak {:.1} Mbit/s at frame {}",
            p.mean_mbps, p.max_mbps, p.max_frame
        );
        if let Some(a) = &report.audio {
            println!(
                "  sound: {:.1} LUFS integrated, true peak {:.1} dBTP, reels {:?} LUFS",
                a.integrated_lufs,
                a.true_peak_dbtp,
                a.reel_lufs
                    .iter()
                    .map(|l| (l * 10.0).round() / 10.0)
                    .collect::<Vec<_>>()
            );
        }
        for i in &report.issues {
            println!("  {:?} [{}] {}", i.level, i.code, i.message);
        }
        println!("{}", if ok { "OK" } else { "FAILED" });
    }
    Ok(ok)
}

fn qc_html(v: &kdcp_dcp::verify::Report, r: &kdcp_playback::qc::QcReport) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let ok = v.is_ok() && r.is_ok();
    let mut h = format!(
        "<!doctype html><meta charset=utf-8><title>KDCP QC: {t}</title>\
<style>body{{font:15px system-ui;background:#1A171B;color:#D1D1D1;max-width:760px;margin:2em auto;padding:0 1em}}\
h1,h2{{color:#fff}}.ok{{color:#2D9D78}}.error,.bad{{color:#E8664F}}.warning{{color:#F0A93B}}.info{{color:#B0B0B0}}\
table{{border-collapse:collapse}}td,th{{padding:2px 12px 2px 0;text-align:left}}</style>\
<h1>{t}</h1><p class={c}><b>{s}</b> · {f} frames at {fps} fps</p>",
        t = esc(&r.title),
        c = if ok { "ok" } else { "bad" },
        s = if ok { "PASSED" } else { "FAILED" },
        f = r.frames,
        fps = r.fps
    );
    h += "<h2>Verifier</h2><ul>";
    for f in &v.findings {
        h += &format!(
            "<li class={:?}>[{}] {}</li>",
            format!("{:?}", f.severity).to_lowercase(),
            f.code,
            esc(&f.message)
        );
    }
    h += "</ul><h2>Picture</h2>";
    let p = &r.picture;
    h += &format!(
        "<p>Mean {:.1} Mbit/s, peak {:.1} Mbit/s (frame {}), limit {} Mbit/s, {} frame(s) over.</p><table><tr><th>Highest frames<th>Mbit/s</tr>",
        p.mean_mbps,
        p.max_mbps,
        p.max_frame,
        p.limit_mbps,
        p.over_limit.len()
    );
    for (f, m) in &p.peaks {
        h += &format!("<tr><td>{f}<td>{m:.1}</tr>");
    }
    h += "</table>";
    if let Some(a) = &r.audio {
        h += &format!(
            "<h2>Sound</h2><p>{:.1} LUFS integrated, true peak {:.1} dBTP.</p><table><tr><th>Channel<th>Peak dBFS<th>Clipped frames<th></tr>",
            a.integrated_lufs, a.true_peak_dbtp
        );
        for c in &a.channels {
            h += &format!(
                "<tr><td>{}<td>{:.1}<td>{}<td>{}</tr>",
                c.channel,
                c.peak_dbfs,
                c.clipped_frames,
                if c.silent { "silent" } else { "" }
            );
        }
        h += "</table><table><tr><th>Reel<th>LUFS</tr>";
        for (i, l) in a.reel_lufs.iter().enumerate() {
            h += &format!("<tr><td>{}<td>{l:.1}</tr>", i + 1);
        }
        h += "</table>";
    }
    h += "<h2>Findings</h2><ul>";
    for i in &r.issues {
        h += &format!(
            "<li class={:?}>[{}] {}</li>",
            format!("{:?}", i.level).to_lowercase(),
            i.code,
            esc(&i.message)
        );
    }
    h += "</ul>";
    h
}

#[derive(clap::Args)]
pub struct EditArgs {
    pub dcp: PathBuf,
    /// Where to write the edited DCP (a new folder).
    #[arg(long, short, required_unless_present_any = ["save_project", "dry_run"])]
    pub output: Option<PathBuf>,
    /// Which composition (index) when the DCP has several.
    #[arg(long, default_value_t = 0)]
    pub cpl: usize,

    /// New title (ContentTitleText and AnnotationText).
    #[arg(long, help_heading = "Metadata")]
    pub title: Option<String>,
    /// New content kind (feature, trailer, test, …).
    #[arg(long, help_heading = "Metadata")]
    pub kind: Option<String>,
    /// Replace the ratings: AGENCY=LABEL (repeatable; `--rating none` clears them).
    #[arg(long, help_heading = "Metadata")]
    pub rating: Vec<String>,
    /// Set a marker: LABEL=POSITION in the source (repeatable).
    #[arg(long, help_heading = "Metadata")]
    pub marker: Vec<String>,
    /// Remove a marker by label (repeatable).
    #[arg(long, help_heading = "Metadata")]
    pub remove_marker: Vec<String>,

    /// A KDM or DKDM for this machine's certificate (`kdcp certs`), to read an encrypted DCP.
    #[arg(long, help_heading = "Encryption")]
    pub kdm: Option<PathBuf>,
    /// Write a plain DCP.
    #[arg(long, help_heading = "Encryption", conflicts_with_all = ["encrypt", "rekey"])]
    pub decrypt: bool,
    /// Encrypt a plain DCP with new keys, and write their DKDM next to the output.
    #[arg(long, help_heading = "Encryption", conflicts_with = "rekey")]
    pub encrypt: bool,
    /// Give an encrypted DCP new keys, and write their DKDM next to the output.
    #[arg(long, help_heading = "Encryption")]
    pub rekey: bool,

    /// Cut this much from the start (frames or timecode).
    #[arg(long, help_heading = "Length and reels")]
    pub trim_start: Option<String>,
    /// Cut this much from the end (frames or timecode).
    #[arg(long, help_heading = "Length and reels")]
    pub trim_end: Option<String>,
    /// Write new track files for trimmed reels instead of only a new CPL.
    #[arg(long, help_heading = "Length and reels")]
    pub rewrite: bool,
    /// Start a new reel at this position (repeatable).
    #[arg(long, help_heading = "Length and reels")]
    pub split_at: Vec<String>,
    /// Join source reels A to B, counted from 1: `--join 1-3` (repeatable).
    #[arg(long, help_heading = "Length and reels")]
    pub join: Vec<String>,
    /// New reel lengths: `by-length=20m` (or `90s`, `2880` frames).
    #[arg(long, help_heading = "Length and reels")]
    pub reels: Option<String>,

    /// Encode the picture again with this bit rate limit, in Mbit/s.
    #[arg(long, help_heading = "Picture (encodes it again)")]
    pub bandwidth: Option<u32>,
    /// Encode the picture again: standard, high or maximum.
    #[arg(long, help_heading = "Picture (encodes it again)")]
    pub quality: Option<String>,
    /// Encode the picture again at 2k or 4k.
    #[arg(long, help_heading = "Picture (encodes it again)")]
    pub resolution: Option<String>,
    /// Encode the picture again for an audience at a distance: cinema, or picture heights
    /// (0.5 to 10).
    #[arg(long, help_heading = "Picture (encodes it again)")]
    pub visual_weighting: Option<kdcp_project::VisualWeighting>,

    /// Add subtitles (SRT, ASS/SSA or DCP XML), timed from the start of the edited DCP.
    #[arg(long, help_heading = "Subtitles", conflicts_with_all = ["replace_subs", "remove_subs"])]
    pub add_subs: Option<PathBuf>,
    /// The same, in place of the ones the DCP has.
    #[arg(long, help_heading = "Subtitles", conflicts_with = "remove_subs")]
    pub replace_subs: Option<PathBuf>,
    /// Remove the subtitles (only if they are in LANG, when given).
    #[arg(long, value_name = "LANG", num_args = 0..=1, help_heading = "Subtitles")]
    pub remove_subs: Option<Option<String>>,
    /// Language of the new subtitles, e.g. `es` (default: what the file says).
    #[arg(long, help_heading = "Subtitles")]
    pub lang: Option<String>,
    /// Font size of the new subtitles in DCP points (792 = picture height).
    #[arg(long, default_value_t = 42, help_heading = "Subtitles")]
    pub subs_size: u32,

    /// For a version file (VF): the folder of the DCP it refers to (repeatable).
    #[arg(long, value_name = "DCP", help_heading = "Version files")]
    pub ov: Vec<PathBuf>,
    /// Bring the assets of the `--ov` DCPs in, making a DCP that stands alone.
    #[arg(long, requires = "ov", help_heading = "Version files")]
    pub flatten: bool,

    /// Leave the CPL and PKL unsigned.
    #[arg(long)]
    pub unsigned: bool,
    /// Copy the track files instead of hard-linking them.
    #[arg(long)]
    pub copy: bool,
    /// Replace the DCP files in an existing output folder.
    #[arg(long)]
    pub force: bool,
    /// Only say what would change.
    #[arg(long)]
    pub dry_run: bool,
    /// Save the edit as a project in this folder instead of running it: open it in the Editor,
    /// or run it with `kdcp make` or `kdcp batch run`.
    #[arg(long, value_name = "FOLDER")]
    pub save_project: Option<PathBuf>,
}

/// A position or length: frames (`240`), a duration (`20m`, `90s`), or a timecode
/// (`HH:MM:SS:FF`, `HH:MM:SS`).
fn frames(s: &str, fps: u32) -> anyhow::Result<u64> {
    let bad = || format!("{s:?}: use frames (240), a duration (20m, 90s) or HH:MM:SS:FF");
    let t = s.trim();
    let scaled = |n: &str, seconds: f64| -> anyhow::Result<u64> {
        let v: f64 = n.parse().with_context(bad)?;
        if !(v.is_finite() && v >= 0.0) {
            bail!(bad());
        }
        Ok((v * seconds * fps as f64).round() as u64)
    };
    if let Some(n) = t.strip_suffix('m') {
        return scaled(n, 60.0);
    }
    if let Some(n) = t.strip_suffix('s') {
        return scaled(n, 1.0);
    }
    if !t.contains(':') {
        return t.parse().with_context(bad);
    }
    let parts: Vec<u64> = t
        .split(':')
        .map(|p| p.parse().with_context(bad))
        .collect::<anyhow::Result<_>>()?;
    let (h, m, sec, f) = match parts[..] {
        [h, m, s] => (h, m, s, 0),
        [h, m, s, f] => (h, m, s, f),
        _ => bail!(bad()),
    };
    if m > 59 || sec > 59 || f >= fps as u64 {
        bail!(bad());
    }
    Ok((h * 3600 + m * 60 + sec) * fps as u64 + f)
}

fn edit_job(a: EditArgs) -> anyhow::Result<EditJob> {
    use kdcp_pipeline::edit::{EditOptions, Encryption, PictureEdit, SubtitleEdit};
    let dcp = kdcp_dcp::reader::Dcp::open(&a.dcp)?;
    let fps = dcp
        .cpls
        .get(a.cpl)
        .with_context(|| format!("the DCP has no composition #{}", a.cpl))?
        .cpl
        .reels
        .iter()
        .find_map(|r| r.picture.as_ref().map(|p| p.asset.edit_rate.0))
        .unwrap_or(24);
    let position = |s: &String| frames(s, fps);
    let content_kind = a
        .kind
        .as_deref()
        .map(|k| {
            serde_json::from_str::<kdcp_dcp::cpl::ContentKind>(&format!("\"{k}\""))
                .with_context(|| format!("unknown content kind {k:?}"))
        })
        .transpose()?;
    let ratings = if a.rating.is_empty() {
        None
    } else if a.rating == ["none"] {
        Some(Vec::new())
    } else {
        Some(
            a.rating
                .iter()
                .map(|r| {
                    let (agency, label) = r
                        .split_once('=')
                        .with_context(|| format!("rating {r:?}: use AGENCY=LABEL"))?;
                    Ok(kdcp_dcp::cpl::Rating {
                        agency: agency.into(),
                        label: label.into(),
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?,
        )
    };
    let markers = a
        .marker
        .iter()
        .map(|m| {
            let (label, at) = m
                .split_once('=')
                .with_context(|| format!("marker {m:?}: use LABEL=POSITION"))?;
            Ok((label.to_ascii_uppercase(), frames(at, fps)?))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let join = a
        .join
        .iter()
        .map(|j| {
            j.split_once('-')
                .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)))
                .with_context(|| format!("join {j:?}: use FIRST-LAST, e.g. 1-3"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let reel_frames = a
        .reels
        .as_deref()
        .map(|r| {
            let len = r
                .strip_prefix("by-length=")
                .with_context(|| format!("reels {r:?}: use by-length=20m"))?;
            frames(len, fps)
        })
        .transpose()?;
    let setting = |name: &str, v: Option<&str>| -> anyhow::Result<Option<serde_json::Value>> {
        let Some(v) = v else { return Ok(None) };
        let known: &[&str] = match name {
            "quality" => &["standard", "high", "maximum"],
            _ => &["2k", "4k"],
        };
        let v = v.to_ascii_lowercase();
        if !known.contains(&v.as_str()) {
            bail!("{name} {v:?}: use {}", known.join(", "));
        }
        Ok(Some(serde_json::Value::String(v)))
    };
    let quality = setting("quality", a.quality.as_deref())?;
    let resolution = setting("resolution", a.resolution.as_deref())?;
    let picture = if a.bandwidth.is_some()
        || quality.is_some()
        || resolution.is_some()
        || a.visual_weighting.is_some()
    {
        Some(PictureEdit {
            bandwidth_mbps: a.bandwidth,
            quality: quality.map(serde_json::from_value).transpose()?,
            resolution: resolution.map(serde_json::from_value).transpose()?,
            visual_weighting: a.visual_weighting.unwrap_or_default(),
        })
    } else {
        None
    };
    let replace = a.replace_subs.is_some();
    let subtitles = match (a.add_subs.or(a.replace_subs), a.remove_subs) {
        (Some(path), _) => SubtitleEdit::Set {
            path,
            language: a.lang,
            replace,
            size: a.subs_size,
        },
        (None, Some(language)) => SubtitleEdit::Remove { language },
        (None, None) => SubtitleEdit::Keep,
    };
    Ok(EditJob {
        options: EditOptions {
            title: a.title,
            content_kind,
            ratings,
            markers,
            remove_markers: a
                .remove_marker
                .iter()
                .map(|m| m.to_ascii_uppercase())
                .collect(),
            copy: a.copy,
            encryption: if a.decrypt {
                Encryption::Decrypt
            } else if a.encrypt {
                Encryption::Encrypt
            } else if a.rekey {
                Encryption::Rekey
            } else {
                Encryption::Keep
            },
            trim_start: a.trim_start.as_ref().map_or(Ok(0), position)?,
            trim_end: a.trim_end.as_ref().map_or(Ok(0), position)?,
            rewrite: a.rewrite,
            split_at: a
                .split_at
                .iter()
                .map(position)
                .collect::<anyhow::Result<_>>()?,
            join,
            reel_frames,
            picture,
            subtitles,
            references: a.ov,
            flatten: a.flatten,
        },
        dcp: a.dcp,
        cpl: a.cpl,
        output: a.output.unwrap_or_default(),
        kdm: a.kdm,
        unsigned: a.unsigned,
        overwrite: a.force,
    })
}

/// `kdcp edit <dcp> -o <out> …`
pub fn edit(a: EditArgs) -> anyhow::Result<()> {
    let (dry_run, save) = (a.dry_run, a.save_project.clone());
    let mut job = edit_job(a)?;
    let config = kdcp_pipeline::certs::config_dir();
    if let Some(dir) = save {
        // The project may be opened from anywhere.
        job.dcp = std::fs::canonicalize(&job.dcp)?;
        let absolute = |p: &mut PathBuf| -> anyhow::Result<()> {
            if !p.as_os_str().is_empty() {
                *p = std::path::absolute(&*p)?;
            }
            Ok(())
        };
        absolute(&mut job.output)?;
        if let Some(k) = &mut job.kdm {
            absolute(k)?;
        }
        if let kdcp_pipeline::edit::SubtitleEdit::Set { path, .. } = &mut job.options.subtitles {
            absolute(path)?;
        }
        job.options.references.iter_mut().try_for_each(absolute)?;
        if kdcp_engine::is_project(&dir) {
            bail!("{} already holds a project", dir.display());
        }
        job.save(&dir)?;
        println!("saved the edit project {}", dir.display());
        return Ok(());
    }
    if dry_run {
        for line in job.describe(&config)? {
            println!("{line}");
        }
        return Ok(());
    }
    run_edit(&job, None)
}

fn run_edit(job: &EditJob, threads: Option<usize>) -> anyhow::Result<()> {
    let config = kdcp_pipeline::certs::config_dir();
    let start = Instant::now();
    let report = progress_printer();
    let done = job.run(
        &config,
        threads,
        &kdcp_pipeline::CancelToken::new(),
        Some(&report),
    )?;
    if std::io::stderr().is_terminal() {
        eprint!("\r\x1b[2K");
    }
    println!(
        "wrote {} (composition {}): {} frames in {} reel(s), {:.1} s",
        done.dir.display(),
        done.cpl_id,
        done.frames,
        done.reels,
        start.elapsed().as_secs_f64()
    );
    if done.encoded + done.cached > 0 {
        println!(
            "{} picture(s) encoded, {} from an interrupted run",
            done.encoded, done.cached
        );
    }
    if let Some(d) = &done.dkdm {
        println!(
            "wrote {} (DKDM: make KDMs from it with `kdcp kdm --dkdm`)",
            d.display()
        );
    }
    for n in &done.notes {
        println!("note: {n}");
    }
    if let Some(report) = &done.report {
        print_findings(report);
        if !report.is_ok() {
            std::process::exit(1);
        }
    }
    Ok(())
}

/// `kdcp merge <dcp>[:N] <dcp>[:N] … -o <out>`
pub fn merge(
    sources: &[String],
    output: &Path,
    title: Option<String>,
    unsigned: bool,
    copy: bool,
    force: bool,
) -> anyhow::Result<()> {
    use anyhow::Context;
    let parsed = sources
        .iter()
        .map(|s| {
            // A trailing `:N` is a composition index (Windows drive letters have no digits-only tail).
            match s.rsplit_once(':') {
                Some((path, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                    Ok((PathBuf::from(path), n.parse::<usize>()?))
                }
                _ => Ok((PathBuf::from(s), 0)),
            }
        })
        .collect::<anyhow::Result<Vec<_>>>()
        .context("sources")?;
    let signer = if unsigned {
        None
    } else {
        Some(kdcp_pipeline::certs::load_or_create_signer(
            &kdcp_pipeline::certs::config_dir(),
        )?)
    };
    let done = kdcp_pipeline::merge::merge_dcps(
        &parsed,
        output,
        &kdcp_pipeline::merge::MergeOptions {
            title,
            copy,
            overwrite: force,
            verify: true,
        },
        signer.as_ref(),
    )?;
    println!(
        "wrote {} ({} frames in {} reels, composition {})",
        done.dir.display(),
        done.frames,
        done.reels,
        done.cpl_id
    );
    for w in &done.warnings {
        println!("  warning: {w}");
    }
    if let Some(r) = &done.report {
        print_findings(r);
        if !r.is_ok() {
            std::process::exit(1);
        }
    }
    Ok(())
}

pub struct SubsArgs {
    pub input: PathBuf,
    pub output: PathBuf,
    pub standard: String,
    pub fps: u32,
    pub language: Option<String>,
    pub title: Option<String>,
    pub size: u32,
    pub fade_in: f64,
    pub fade_out: f64,
    pub offset: f64,
}

/// `kdcp subs <input> -o <out.xml|out.mxf> [--standard smpte|interop] [--fade-in S] [--fade-out S]`
pub fn subs(a: SubsArgs) -> anyhow::Result<()> {
    use anyhow::Context;
    use kdcp_core::{FrameRate, Timestamp, Uuid};
    let fps = FrameRate::new(a.fps).map_err(|e| anyhow::anyhow!("--fps {}: {e}", a.fps))?;
    let loaded = kdcp_subs::Subtitles::load(&a.input)?.normalised();
    let length = loaded.entries.iter().map(|e| e.end).fold(0.0, f64::max) + a.offset.max(0.0);
    let subs = loaded
        .shifted(a.offset, length.max(1.0))
        .with_fades(a.fade_in, a.fade_out);
    let language = a
        .language
        .or_else(|| subs.language.clone())
        .unwrap_or_else(|| "en".into());
    let title = a.title.unwrap_or_else(|| {
        a.input
            .file_stem()
            .map_or_else(|| "Subtitles".into(), |s| s.to_string_lossy().into_owned())
    });
    let mxf = a
        .output
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mxf"));
    let interop = a.standard.eq_ignore_ascii_case("interop");
    if mxf && interop {
        bail!("Interop subtitles are XML plus a font, not an MXF: use a .xml output");
    }
    if !interop && !a.standard.eq_ignore_ascii_case("smpte") {
        bail!("--standard is smpte or interop");
    }
    let doc_id = Uuid::new_v4();
    let font_uuid = Uuid::new_v4();
    let xml = if interop {
        kdcp_subs::write_interop(
            &subs,
            &kdcp_subs::InteropOptions {
                id: doc_id,
                movie_title: &title,
                reel_number: 1,
                language: &language,
                frame_rate: fps,
                font_id: "theFont",
                font_uri: "font.ttf",
                size: a.size,
                reel_duration: length,
            },
        )
    } else {
        kdcp_subs::write_smpte(
            &subs,
            &kdcp_subs::SmpteOptions {
                id: doc_id,
                content_title: &title,
                annotation: Some(&title),
                issue_date: Timestamp::now(),
                reel_number: 1,
                language: &language,
                frame_rate: fps,
                font_id: "font",
                font_uuid,
                size: a.size,
                reel_duration: length,
            },
        )
    };
    if mxf {
        use kdcp_mxf::{Essence, TimedTextInfo, TrackFileWriter, WriterOptions};
        let frames = (length * a.fps as f64).ceil() as u64;
        let mut w = TrackFileWriter::create(
            &a.output,
            Essence::TimedText(TimedTextInfo {
                edit_rate: fps,
                duration: frames,
                resource_id: doc_id,
                namespace: kdcp_subs::SMPTE_SUBTITLE_NS.into(),
                language: language.clone(),
            }),
            WriterOptions {
                asset_id: Uuid::new_v4(),
                ..WriterOptions::default()
            },
        )?;
        w.write_frame(xml.as_bytes())?;
        w.write_resource(
            font_uuid,
            "application/x-font-opentype",
            kdcp_subs::DEFAULT_FONT,
        )?;
        w.finish()?;
    } else {
        std::fs::write(&a.output, xml).with_context(|| a.output.display().to_string())?;
        if interop {
            let font = a.output.with_file_name("font.ttf");
            std::fs::write(&font, kdcp_subs::DEFAULT_FONT)
                .with_context(|| font.display().to_string())?;
        }
    }
    println!(
        "wrote {} ({} subtitles, {})",
        a.output.display(),
        subs.entries.len(),
        if interop { "Interop" } else { "SMPTE" }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_and_lengths() {
        for (text, want) in [
            ("240", 240),
            ("20m", 28_800),
            ("1.5s", 36),
            ("00:01:00", 1440),
            ("01:00:00:12", 86_412),
        ] {
            assert_eq!(frames(text, 24).unwrap(), want, "{text}");
        }
        for bad in ["", "-3", "-1s", "abc", "00:61:00", "00:00:00:24", "1:2"] {
            assert!(frames(bad, 24).is_err(), "{bad}");
        }
    }
}
