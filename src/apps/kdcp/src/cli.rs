//! The headless commands (plan §7.6): `new`, `add`, `set`, `make`, `verify`, `info`.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{Context, bail};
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
        println!(
            "added {}",
            describe(film.content.last().expect("just added"), &film)
        );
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
            if let Some(h) = FrameRateChange::new(v.frame_rate, film.frame_rate()).hint() {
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
    for a in &ex.audio {
        parts.push(format!("audio {} ch @ {} Hz", a.channels, a.sample_rate));
    }
    parts.join(", ")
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
        let key = a.split_once('=').map_or(a.as_str(), |(k, _)| k.trim());
        println!("{key} = {}", kdcp_project::set::get(&film, key)?);
    }
    film.save(project)?;
    Ok(())
}

/// `kdcp make <project> [--output DIR] [--threads N] [--force] [--no-verify]`
pub fn make(
    project: &Path,
    output: Option<PathBuf>,
    threads: Option<usize>,
    force: bool,
    verify: bool,
) -> anyhow::Result<()> {
    let film = Film::load(project)?;
    let project_dir = if project.is_dir() {
        project.to_path_buf()
    } else {
        project.parent().unwrap_or(Path::new(".")).to_path_buf()
    };
    let signer = if film.dcp.signed {
        Some(kdcp_pipeline::certs::load_or_create_signer(
            &kdcp_pipeline::certs::config_dir(),
        )?)
    } else {
        None
    };
    // On a terminal: one line rewritten at most 10× a second. Otherwise (logs, CI): a plain
    // line per stage and every 10%.
    let tty = std::io::stderr().is_terminal();
    let last = Mutex::new((Instant::now(), None::<Stage>, 0u64));
    let progress = |p: Progress| {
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
    };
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
        "  {} frames in {} reel(s); {} encoded, {} from cache; {:.1} s ({:.1} fps)",
        made.frames,
        made.reels,
        made.encoded,
        made.cached,
        secs,
        made.frames as f64 / secs.max(1e-9)
    );
    if let Some(r) = &made.report {
        print_findings(r);
        if !r.is_ok() {
            bail!("the DCP failed verification");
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

/// `kdcp verify <dcp> [--json] [--no-hash]`; exit code 1 when there are errors.
pub fn verify(dir: &Path, json: bool, hashes: bool) -> anyhow::Result<bool> {
    let report = kdcp_dcp::verify::verify(
        dir,
        &kdcp_dcp::verify::Options {
            check_hashes: hashes,
            ..Default::default()
        },
    );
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
    if kdcp_project::project_file(path).is_file() && path.is_dir() {
        return project_info(path);
    }
    if path.is_dir() {
        return dcp_info(path);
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

fn project_info(path: &Path) -> anyhow::Result<()> {
    let film = Film::load(path)?;
    let p = Playlist::new(&film);
    let (w, h) = film.container_size();
    println!("project \"{}\"", film.name);
    println!(
        "  {:?} {:?} {w}×{h}, {} fps, {} Mbit/s, {} ch audio, {:?}{}",
        film.dcp.standard,
        film.dcp.container,
        film.frame_rate().fps(),
        film.dcp.bandwidth_mbps,
        film.audio.channels,
        film.dcp.content_kind,
        if film.dcp.encrypted {
            ", encrypted"
        } else {
            ""
        }
    );
    println!("  DCP name: {}", film.dcp_name("YYYYMMDD"));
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
                "    reel {}: {} frames, picture {pic}, sound {}{markers}",
                i + 1,
                r.duration(),
                if r.sound.is_some() { "yes" } else { "no" }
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
