//! IMF packages (SMPTE ST 2067, Application 2E): the film's timeline as segments (its reels),
//! each with one track file per virtual track: picture, main sound, hearing-impaired and
//! narration mixes when sound is mapped to them, and subtitles per language.
//!
//! With a reference to another IMF package, the result is a supplemental package: its
//! composition plays the original's pictures (and sound, unless replaced), and it holds only
//! the new files.

use std::ops::Range;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, bail};
use kdcp_audio::{DcpChannel, pack_24le};
use kdcp_core::{FrameRate, Timestamp, Uuid};
use kdcp_dcp::TrackFileEntry;
use kdcp_dcp::cpl::ContentKind;
use kdcp_dcp::verify::{Finding, Report, Severity};
use kdcp_imf::{
    Cpl, EssenceDescriptor, Imp, Marker, PackageOptions, Resource, Segment, Sequence, SequenceKind,
    regxml, write_package,
};
use kdcp_j2k::{Chroma, Coding, EncoderKind, J2kParams, MasterParams, imf_rsiz};
use kdcp_mxf::mca::ImfSoundfield;
use kdcp_mxf::{
    ImfColour, ImfEssence, ImfSamples, ImfTrackFileWriter, ImfWriterOptions, TrackFile,
};
use kdcp_project::playlist::Playlist;
use kdcp_project::{Film, ImfColourSpace, ImfSampling, Reencode};
use kdcp_subs::{IMSC1_TEXT_NS, Imsc1Options, Subtitle, Subtitles, write_imsc1};

use crate::audio::{Mixer, SoundStats};
use crate::cache::FrameCache;
use crate::make::{MadeDcp, MakeOptions, mbps, prepare_output};
use crate::text::PlacedText;
use crate::video::{ImfPicture, VideoJob, VideoResult, write_picture};
use crate::{Cancelled, Progress, Stage};

/// The package that a supplemental one builds on.
struct Original {
    imp: Imp,
    cpl: Cpl,
}

impl Original {
    fn open(film: &Film) -> anyhow::Result<Option<Original>> {
        let Some(r) = &film.reference else {
            return Ok(None);
        };
        let imp = Imp::open(&r.path)
            .with_context(|| format!("opening the original {}", r.path.display()))?;
        let cpl = match r.cpl {
            Some(id) => imp.cpls.iter().find(|c| c.id == id),
            None => imp.cpls.first(),
        }
        .with_context(|| {
            format!(
                "{} has no such IMF composition (a supplemental package needs an IMF original, \
                 not a DCP)",
                r.path.display()
            )
        })?
        .clone();
        Ok(Some(Original { imp, cpl }))
    }

    /// Segments as frame ranges on the timeline.
    fn segments(&self) -> anyhow::Result<Vec<Range<u64>>> {
        let mut at = 0;
        self.cpl
            .segments
            .iter()
            .map(|s| {
                let frames = s
                    .sequences
                    .iter()
                    .find(|q| q.kind == SequenceKind::MainImage)
                    .and_then(|q| q.frames(self.cpl.edit_rate))
                    .context("a segment of the original has no picture")?;
                let range = at..at + frames;
                at = range.end;
                Ok(range)
            })
            .collect()
    }
}

/// A virtual track: the same in every segment.
struct Track {
    kind: SequenceKind,
    id: Uuid,
    /// One resource per segment.
    resources: Vec<Resource>,
}

/// Track files written so far.
struct Output<'a> {
    dir: &'a Path,
    files: Vec<TrackFileEntry>,
    descriptors: Vec<EssenceDescriptor>,
}

impl Output<'_> {
    /// Takes in a finished track file and returns a resource that plays all of it.
    fn add(&mut self, id: Uuid, file_name: String) -> anyhow::Result<Resource> {
        let path = self.dir.join(&file_name);
        let file = TrackFile::open(&path).with_context(|| format!("{}", path.display()))?;
        let xml = regxml::descriptor_xml(file.descriptor_sets())
            .with_context(|| format!("{}: no essence descriptor", path.display()))?;
        let encoding = Uuid::new_v4();
        self.descriptors
            .push(EssenceDescriptor { id: encoding, xml });
        self.files.push(TrackFileEntry { id, file_name });
        let (n, d) = file.edit_rate();
        Ok(Resource::whole(id, encoding, (n, d), file.duration()))
    }
}

pub(crate) fn make_imf(film: &Film, opts: &MakeOptions) -> anyhow::Result<MadeDcp> {
    let start = Instant::now();
    let noop = |_: Progress| {};
    let progress: &(dyn Fn(Progress) + Sync) = opts.progress.unwrap_or(&noop);

    // 1. Checks, and the timeline.
    if let Some(c) = film.content.iter().find(|c| c.examined.is_none()) {
        bail!("{} has not been examined", c.path.display());
    }
    crate::audio::check_audio_streams(film)?;
    let original = Original::open(film)?;
    let mut film = film.clone();
    if let Some(o) = &original {
        // New content is laid out at the original's rate.
        let (n, d) = o.cpl.edit_rate;
        let whole = FrameRate::new(n.div_ceil(d)).context("the original's frame rate")?;
        film.dcp.frame_rate = Some(whole);
        film.imf.fractional_rate = Some(d != 1);
    }
    let film = &film;
    film.check_imf()?;
    let playlist = Playlist::new(film);
    let edit_rate = (
        playlist.edit_rate.num() as u32,
        playlist.edit_rate.den() as u32,
    );
    if let Some(o) = &original
        && o.cpl.edit_rate != edit_rate
    {
        let (n, d) = o.cpl.edit_rate;
        bail!("KDCP can't add to an IMF at {n}/{d} fps");
    }
    let segments = match &original {
        Some(o) => o.segments()?,
        None => playlist.reels(film),
    };
    let len = segments.last().map_or(0, |s| s.end);
    if playlist.length == 0 || len == 0 {
        bail!("nothing to make: add content with video, audio or subtitles");
    }
    for (label, offset) in film.markers.set_markers() {
        if original.is_none() && offset >= len {
            bail!("marker {label} at frame {offset} is past the end ({len} frames)");
        }
    }
    let texts = crate::text::load(film, &playlist)?;
    if original.is_some() && texts.iter().any(|t| t.burn_in) {
        bail!(
            "a supplemental package keeps the original's pictures, so it can't burn in subtitles: \
             turn burn-in off"
        );
    }
    let new_sound = original.is_none() || playlist.pieces.iter().any(|p| p.has_audio);
    if original.is_some() && !new_sound && texts.is_empty() {
        bail!("a supplemental package needs new sound or subtitles: add them to the project");
    }

    // 2. Output folder.
    let now = Timestamp::now();
    let (y, m, d, ..) = now.to_utc();
    let date = format!("{y:04}{m:02}{d:02}");
    let name = film.dcp_name(&date);
    let dir = opts
        .output
        .clone()
        .or_else(|| film.output.clone())
        .or_else(|| opts.project_dir.as_ref().map(|p| p.join(&name)))
        .context("no output folder (give a project folder or an output path)")?;
    if original
        .as_ref()
        .is_some_and(|o| same_dir(&o.imp.dir, &dir))
    {
        bail!("a supplemental package can't be written into the original's folder");
    }
    prepare_output(&dir, opts.overwrite)?;
    let mut out = Output {
        dir: &dir,
        files: Vec::new(),
        descriptors: Vec::new(),
    };

    // 3. Track files.
    let mut tracks: Vec<Track> = Vec::new();
    let video = match &original {
        Some(_) => None,
        None => {
            let burn = crate::text::BurnIn::new(&texts, &playlist);
            let video = picture(film, &playlist, &segments, &dir, burn.as_ref(), opts)?;
            let resources = video
                .reels
                .iter()
                .map(|r| out.add(r.id, r.file_name.clone()))
                .collect::<anyhow::Result<_>>()?;
            tracks.push(Track {
                kind: SequenceKind::MainImage,
                id: Uuid::new_v4(),
                resources,
            });
            Some(video)
        }
    };
    let version = if original.is_some() {
        "Supplemental"
    } else {
        "Original"
    };
    let (mut warnings, concealed_audio_seconds) = if new_sound {
        let (new, stats) = sound(
            film, &playlist, &segments, edit_rate, version, &mut out, opts,
        )?;
        tracks.extend(new);
        crate::audio::sound_warnings(film, &stats)?
    } else {
        (Vec::new(), 0.0)
    };
    if playlist.padding() > 0 && original.is_none() {
        warnings.push(format!(
            "{} black frame(s) added at the end: at {:.2} fps only every fifth frame ends on a \
             whole sound sample, and an IMF has to",
            playlist.padding(),
            playlist.edit_rate.to_f64()
        ));
    }
    if texts
        .iter()
        .filter(|t| !t.burn_in)
        .flat_map(|t| &t.subs.entries)
        .any(|e| e.fade_in > 0.0 || e.fade_out > 0.0)
    {
        warnings.push("subtitle fades are left out: IMF text (IMSC1) has none".into());
    }
    let new_text = subtitles(film, &texts, &segments, edit_rate, &mut out)?;

    // 4. The composition: the original's tracks that nothing replaces, then the new ones.
    let markers = markers(film, len);
    let cpl_segments: Vec<Segment> = segments
        .iter()
        .enumerate()
        .map(|(i, range)| {
            let old = original.as_ref().map(|o| &o.cpl.segments[i]);
            let kept = old.into_iter().flat_map(|s| &s.sequences).filter(|q| {
                !(q.kind == SequenceKind::MainAudio && new_sound
                    || q.kind == SequenceKind::Subtitles && !new_text.is_empty())
            });
            let new = tracks.iter().chain(&new_text).map(|t| Sequence {
                kind: t.kind.clone(),
                id: Uuid::new_v4(),
                track_id: t.id,
                resources: vec![t.resources[i].clone()],
            });
            Segment {
                id: Uuid::new_v4(),
                markers: match old {
                    Some(s) => s.markers.clone(),
                    None => markers
                        .iter()
                        .filter(|(_, o)| range.contains(o))
                        .map(|(l, o)| Marker {
                            label: (*l).into(),
                            offset: o - range.start,
                        })
                        .collect(),
                },
                sequences: kept.cloned().chain(new).collect(),
            }
        })
        .collect();
    let mut descriptors = std::mem::take(&mut out.descriptors);
    if let Some(o) = &original {
        let used = |id| {
            cpl_segments
                .iter()
                .flat_map(|s| &s.sequences)
                .flat_map(|q| &q.resources)
                .any(|r| r.source_encoding == id)
        };
        descriptors.extend(o.cpl.descriptors.iter().filter(|d| used(d.id)).cloned());
    }
    let imf = picture_settings(film, edit_rate)?;
    let md = &film.metadata;
    let mut cpl = Cpl {
        id: Uuid::new_v4(),
        title: film.name.clone(),
        annotation: Some(name.clone()),
        issue_date: now,
        issuer: md.issuer.clone(),
        creator: md.creator.clone(),
        content_kind: match &original {
            Some(o) => o.cpl.content_kind.clone(),
            None => content_kind(film.dcp.content_kind).into(),
        },
        version: (
            format!("urn:uuid:{}", Uuid::new_v4()),
            format!("{name} ({version})"),
        ),
        edit_rate,
        descriptors,
        applications: match &original {
            Some(o) => o.cpl.applications.clone(),
            None => vec![kdcp_imf::application(imf.colour, imf.depth).into()],
        },
        segments: cpl_segments,
    };

    // 5. Package.
    let total: u64 = out
        .files
        .iter()
        .filter_map(|t| std::fs::metadata(dir.join(&t.file_name)).ok())
        .map(|m| m.len())
        .sum();
    write_package(
        &dir,
        &mut cpl,
        &out.files,
        &PackageOptions {
            issuer: &md.issuer,
            creator: &md.creator,
            annotation: &name,
            issue_date: now,
        },
        |done| {
            progress(Progress {
                stage: Stage::Hashing,
                done,
                total,
                fps: None,
            })
        },
    )?;

    // 6. Read it back.
    let report = if opts.verify {
        progress(Progress {
            stage: Stage::Verifying,
            done: 0,
            total: 1,
            fps: None,
        });
        let others: Vec<Imp> = original.iter().map(|o| o.imp.clone()).collect();
        Some(check(&dir, &others, false))
    } else {
        None
    };

    let fps = playlist.edit_rate.to_f64();
    let v = video.as_ref();
    Ok(MadeDcp {
        name,
        cpl_id: cpl.id,
        frames: len,
        reels: segments.len(),
        encoded: v.map_or(0, |v| v.encoded),
        cached: v.map_or(0, |v| v.cached),
        copied: 0,
        picture_mean_mbps: v.map_or(0.0, |v| mbps(v.bytes, len, fps)),
        picture_peak_mbps: v.map_or(0.0, |v| mbps(v.peak_frame_bytes, 1, fps)),
        elapsed: start.elapsed(),
        report,
        warnings,
        concealed_audio_seconds,
        dir,
    })
}

/// Checks `dir` when it is an IMF package; `None` when it isn't. `with` are the folders of the
/// packages it builds on, `hashes` also reads every file through.
pub fn check_imf(
    dir: &Path,
    with: &[std::path::PathBuf],
    hashes: bool,
) -> Option<anyhow::Result<Report>> {
    kdcp_imf::is_imf(dir).then(|| {
        let others = with
            .iter()
            .map(|p| Imp::open(p).with_context(|| format!("{}", p.display())))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(check(dir, &others, hashes))
    })
}

/// The lists, compositions, track files and, with `hashes`, every byte.
fn check(dir: &Path, others: &[Imp], hashes: bool) -> Report {
    let problems = match Imp::open(dir) {
        Ok(imp) => imp.check(others, hashes),
        Err(e) => vec![e.to_string()],
    };
    Report {
        findings: problems
            .into_iter()
            .map(|message| Finding {
                severity: Severity::Error,
                code: "imf",
                message,
            })
            .collect(),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// ST 2067-3 has fewer kinds than a DCP.
fn content_kind(kind: ContentKind) -> &'static str {
    match kind {
        ContentKind::Policy => "transitional",
        ContentKind::Promo => "advertisement",
        ContentKind::Clip => "short",
        k => k.as_str(),
    }
}

/// The film's markers, with the first and last frame of content by default.
fn markers(film: &Film, len: u64) -> Vec<(&'static str, u64)> {
    let mut out = vec![
        ("FFOC", film.markers.ffoc.unwrap_or(0)),
        ("LFOC", film.markers.lfoc.unwrap_or(len - 1)),
    ];
    out.extend(
        film.markers
            .set_markers()
            .into_iter()
            .filter(|(l, _)| *l != "FFOC" && *l != "LFOC"),
    );
    out.sort_by_key(|m| m.1);
    out
}

fn picture_settings(film: &Film, edit_rate: (u32, u32)) -> anyhow::Result<ImfPicture> {
    let s = &film.imf;
    let samples = match s.samples {
        ImfSampling::Yuv422x10 => ImfSamples::YCbCr,
        ImfSampling::Rgb10 | ImfSampling::Rgb12 => ImfSamples::Rgb,
    };
    let fps = f64::from(edit_rate.0) / f64::from(edit_rate.1);
    let coding = if s.lossless {
        Coding::Lossless
    } else {
        Coding::Lossy {
            max_bytes: (f64::from(s.bandwidth_mbps) * 1e6 / 8.0 / fps) as usize,
        }
    };
    let (w, h) = s.size.size();
    let chroma = match samples {
        ImfSamples::Rgb => Chroma::Full,
        ImfSamples::YCbCr => Chroma::Half,
    };
    Ok(ImfPicture {
        edit_rate,
        samples,
        depth: s.samples.depth(),
        colour: match s.colour {
            ImfColourSpace::Rec709 => ImfColour::Bt709,
            ImfColourSpace::Rec2020 => ImfColour::Bt2020,
        },
        params: MasterParams {
            coding,
            colour_transform: samples == ImfSamples::Rgb,
            rsiz: imf_rsiz(w, h, chroma, fps, coding)
                .context("no IMF JPEG2000 profile holds this size, rate and bandwidth")?,
        },
    })
}

fn picture(
    film: &Film,
    playlist: &Playlist,
    segments: &[Range<u64>],
    dir: &Path,
    burn: Option<&crate::text::BurnIn>,
    opts: &MakeOptions,
) -> anyhow::Result<VideoResult> {
    let noop = |_: Progress| {};
    let edit_rate = (
        playlist.edit_rate.num() as u32,
        playlist.edit_rate.den() as u32,
    );
    let cache = FrameCache::new(opts.project_dir.as_deref());
    // The DCP encoder and its settings are not used: `imf` replaces them.
    let kind = EncoderKind::default();
    write_picture(&VideoJob {
        film,
        playlist,
        reels: segments,
        dir,
        cache: &cache,
        encoder: kind.create().as_ref(),
        encoder_name: kind.name(),
        params: J2kParams::cinema_2k(film.dcp.bandwidth_mbps, playlist.frame_rate),
        key: None,
        threads: opts.threads.unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get)
        }),
        front_end: crate::FrontEnd::Cpu,
        cancel: &opts.cancel,
        progress: opts.progress.unwrap_or(&noop),
        burn,
        reencode: Reencode::Always,
        imf: Some(picture_settings(film, edit_rate)?),
    })
}

/// The sound tracks: which channels of the DCP layout each one takes.
fn soundfields(film: &Film) -> Vec<(ImfSoundfield, Vec<usize>)> {
    use DcpChannel::*;
    let at = |channels: &[DcpChannel]| channels.iter().map(|c| c.index()).collect::<Vec<_>>();
    let main = if film.audio.channels < 6 {
        (ImfSoundfield::Stereo, at(&[Left, Right]))
    } else {
        let front = [Left, Right, Centre, Lfe, LeftSurround, RightSurround];
        if film.uses_rear_surrounds() {
            let rear = [LeftBackSurround, RightBackSurround];
            (
                ImfSoundfield::SevenOneDs,
                at(&[front.as_slice(), &rear].concat()),
            )
        } else {
            (ImfSoundfield::FiveOne, at(&front))
        }
    };
    let extra = [
        (ImfSoundfield::Hi, HearingImpaired),
        (ImfSoundfield::Vin, VisuallyImpairedNarration),
    ];
    std::iter::once(main)
        .chain(
            extra
                .into_iter()
                .filter(|(_, c)| c.index() < film.audio.channels as usize && film.uses_channel(*c))
                .map(|(f, c)| (f, at(&[c]))),
        )
        .collect()
}

fn sound(
    film: &Film,
    playlist: &Playlist,
    segments: &[Range<u64>],
    edit_rate: (u32, u32),
    version: &str,
    out: &mut Output,
    opts: &MakeOptions,
) -> anyhow::Result<(Vec<Track>, Vec<SoundStats>)> {
    let rate = film.audio.sample_rate;
    let channels = film.audio.channels as usize;
    // Samples before frame `f`: exact, so frames of 1601.6 samples never drift.
    let before = |f: u64| {
        let (n, d) = (
            u128::from(f) * u128::from(rate) * u128::from(edit_rate.1),
            u128::from(edit_rate.0),
        );
        ((n / d) as u64, n.is_multiple_of(d))
    };
    if segments.iter().any(|s| !before(s.end).1) {
        bail!("a segment doesn't end on a whole sound sample, so its sound can't be replaced");
    }
    let fields = soundfields(film);
    let mut tracks: Vec<Track> = fields
        .iter()
        .map(|_| Track {
            kind: SequenceKind::MainAudio,
            id: Uuid::new_v4(),
            resources: Vec::new(),
        })
        .collect();
    let total = segments.last().map_or(0, |s| s.end);
    let mut mixer = Mixer::new(film, playlist);
    for segment in segments {
        let mut files = fields
            .iter()
            .map(|(field, from)| {
                let id = Uuid::new_v4();
                let file_name = format!("pcm_{id}.mxf");
                let w = ImfTrackFileWriter::create(
                    &out.dir.join(&file_name),
                    ImfEssence::Sound {
                        sample_rate: rate,
                        channels: from.len() as u32,
                        picture_rate: edit_rate,
                        mca: field.labels(&film.audio.language),
                        title: film.name.clone(),
                        title_version: version.into(),
                        content_kind: match field {
                            ImfSoundfield::Hi => "HI",
                            ImfSoundfield::Vin => "VIN",
                            _ => "PRM",
                        }
                        .into(),
                        element_kind: "FCMP".into(),
                    },
                    ImfWriterOptions {
                        asset_id: id,
                        ..ImfWriterOptions::default()
                    },
                )?;
                Ok((id, file_name, w))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        for f in segment.clone() {
            if opts.cancel.is_cancelled() {
                return Err(Cancelled.into());
            }
            let block = mixer.frame(f, (before(f + 1).0 - before(f).0) as usize)?;
            for ((_, from), (.., w)) in fields.iter().zip(&mut files) {
                let part: Vec<f32> = block
                    .chunks_exact(channels)
                    .flat_map(|s| from.iter().map(|&c| s[c]))
                    .collect();
                w.write(&pack_24le(&part))?;
            }
            if let Some(progress) = opts.progress
                && (f % 24 == 0 || f + 1 == total)
            {
                progress(Progress {
                    stage: Stage::Audio,
                    done: f + 1,
                    total,
                    fps: None,
                });
            }
        }
        for (track, (id, file_name, w)) in tracks.iter_mut().zip(files) {
            w.finish()?;
            track.resources.push(out.add(id, file_name)?);
        }
    }
    Ok((tracks, mixer.finish()))
}

/// One virtual track per language of the subtitles that aren't burned in.
fn subtitles(
    film: &Film,
    texts: &[PlacedText],
    segments: &[Range<u64>],
    edit_rate: (u32, u32),
    out: &mut Output,
) -> anyhow::Result<Vec<Track>> {
    let fps = f64::from(edit_rate.0) / f64::from(edit_rate.1);
    let mut languages: Vec<(&str, u32, Vec<Subtitle>)> = Vec::new();
    for t in texts.iter().filter(|t| !t.burn_in) {
        let entries = t.subs.entries.iter().cloned();
        match languages.iter_mut().find(|l| l.0 == t.language) {
            Some(l) => l.2.extend(entries),
            None => languages.push((&t.language, t.size, entries.collect())),
        }
    }
    languages
        .into_iter()
        .map(|(language, font_size, mut entries)| {
            entries.sort_by(|a, b| a.start.total_cmp(&b.start));
            let subs = Subtitles {
                language: Some(language.into()),
                entries,
            };
            let resources = segments
                .iter()
                .map(|s| {
                    let frames = s.end - s.start;
                    let xml = write_imsc1(
                        &subs.shifted(-(s.start as f64) / fps, frames as f64 / fps),
                        &Imsc1Options {
                            language,
                            title: &film.name,
                            edit_rate,
                            size: film.container_size(),
                            font_size,
                        },
                    );
                    let id = Uuid::new_v4();
                    let file_name = format!("sub_{id}.mxf");
                    let mut w = ImfTrackFileWriter::create(
                        &out.dir.join(&file_name),
                        ImfEssence::TimedText {
                            edit_rate,
                            duration: frames,
                            resource_id: Uuid::new_v4(),
                            namespace: IMSC1_TEXT_NS.into(),
                            language: language.into(),
                        },
                        ImfWriterOptions {
                            asset_id: id,
                            ..ImfWriterOptions::default()
                        },
                    )?;
                    w.write(xml.as_bytes())?;
                    w.finish()?;
                    out.add(id, file_name)
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(Track {
                kind: SequenceKind::Subtitles,
                id: Uuid::new_v4(),
                resources,
            })
        })
        .collect()
}
