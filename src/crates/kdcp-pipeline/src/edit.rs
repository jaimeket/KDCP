//! Editing an existing DCP without its source (plan Phases 8 and 12): a new composition with
//! changed metadata, trimmed, split or joined reels, other encryption, a re-encoded picture or
//! other subtitles, re-hashed and re-signed.
//!
//! Nothing is decoded that doesn't have to be. A track file the edit doesn't change is
//! hard-linked into the new folder (or copied across volumes) and keeps its id; one that changes
//! is written as a new asset, frame by frame. Only a new bit rate or resolution decodes the
//! picture, and sound is never re-encoded.

pub(crate) mod copy;
mod picture;
mod project;
mod timeline;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use kdcp_core::{FrameRate, RandomIds, Timestamp, Uuid};
use kdcp_crypto::{Certificate, Signer};
use kdcp_dcp::cpl::{ContentKind, Cpl, Marker, Rating, Reel, ReelAsset, ReelMarkers};
use kdcp_dcp::reader::Dcp;
use kdcp_dcp::{PackageOptions, Standard, TrackFileEntry, write_package};
use kdcp_kdm::KdmKey;
use kdcp_mxf::{ContentKey, TrackFile};
use serde::{Deserialize, Serialize};

use crate::cache::FrameCache;
use crate::make::prepare_output;
use crate::{CancelToken, Progress, Stage};
use copy::{Output, Source, TextCuts, TextFile, Written};
pub use picture::PictureEdit;
pub use project::{EDIT_FILE, is_edit_project, reel_layout};
use timeline::{Cuts, OutReel, Piece, plan};

/// What to change; everything left `None` or empty stays as it is. Every position is a frame of
/// the source composition, whatever is trimmed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditOptions {
    /// New ContentTitleText (and AnnotationText, which Bv2.1 keeps equal to it).
    pub title: Option<String>,
    pub content_kind: Option<ContentKind>,
    /// Replaces the ratings when given.
    pub ratings: Option<Vec<Rating>>,
    /// Markers to set, as (label, frame offset from the composition start); an existing
    /// marker with the same label is replaced.
    pub markers: Vec<(String, u64)>,
    /// Labels of markers to remove.
    pub remove_markers: Vec<String>,
    /// Copy the track files instead of hard-linking them.
    pub copy: bool,

    pub encryption: Encryption,
    /// Frames to cut from the start and the end.
    pub trim_start: u64,
    pub trim_end: u64,
    /// Write new track files for trimmed reels instead of pointing into the old ones.
    pub rewrite: bool,
    /// Frames where a new reel starts.
    pub split_at: Vec<u64>,
    /// Runs of source reels to join, 1-based and inclusive.
    pub join: Vec<(usize, usize)>,
    /// New reels of this many frames, whatever the old ones were.
    pub reel_frames: Option<u64>,
    pub picture: Option<PictureEdit>,
    pub subtitles: SubtitleEdit,
    /// For a version file: the folders of the DCPs it refers to.
    pub references: Vec<PathBuf>,
    /// Make a version file self-contained, with the assets of its `references`.
    pub flatten: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encryption {
    /// As it is. A track file that has to be rewritten gets a new key if it was encrypted.
    #[default]
    Keep,
    Decrypt,
    /// Encrypt a plain DCP.
    Encrypt,
    /// New keys for an encrypted DCP.
    Rekey,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleEdit {
    #[default]
    Keep,
    /// Remove the subtitles (of this language only, if given).
    Remove { language: Option<String> },
    /// A subtitle file (SRT, ASS/SSA or DCP XML), its times counted from the start of the
    /// edited composition.
    Set {
        path: PathBuf,
        /// RFC 5646; `None`: what the file says.
        language: Option<String>,
        /// Take the place of subtitles that are already there (otherwise an error).
        replace: bool,
        /// Font size in points.
        size: u32,
    },
}

impl EditOptions {
    /// Whether anything but the composition's metadata changes.
    fn changes_tracks(&self) -> bool {
        let d = EditOptions {
            title: self.title.clone(),
            content_kind: self.content_kind,
            ratings: self.ratings.clone(),
            markers: self.markers.clone(),
            remove_markers: self.remove_markers.clone(),
            copy: self.copy,
            ..EditOptions::default()
        };
        *self != d
    }
}

/// A complete edit: what the CLI, the queue and the Editor run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditJob {
    pub dcp: PathBuf,
    /// Which composition of the DCP (index).
    pub cpl: usize,
    pub output: PathBuf,
    pub options: EditOptions,
    /// A KDM or DKDM for this machine's certificate.
    pub kdm: Option<PathBuf>,
    /// Leave the CPL and PKL unsigned.
    pub unsigned: bool,
    /// Replace the DCP files in an existing output folder.
    pub overwrite: bool,
}

impl EditJob {
    /// Runs the edit with the certificates in `config` ([`crate::certs::config_dir`]).
    pub fn run(
        &self,
        config: &Path,
        threads: Option<usize>,
        cancel: &CancelToken,
        progress: Option<&(dyn Fn(Progress) + Sync)>,
    ) -> anyhow::Result<EditedDcp> {
        self.with_context(config, |ctx| {
            edit_dcp(
                &self.dcp,
                self.cpl,
                &self.output,
                &self.options,
                &EditContext {
                    threads,
                    cancel: cancel.clone(),
                    progress,
                    verify: true,
                    ..ctx
                },
            )
        })
    }

    /// See [`describe_edit`].
    pub fn describe(&self, config: &Path) -> anyhow::Result<Vec<String>> {
        self.with_context(config, |ctx| {
            describe_edit(&self.dcp, self.cpl, &self.options, &ctx)
        })
    }

    fn with_context<T>(
        &self,
        config: &Path,
        f: impl FnOnce(EditContext) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let signer = crate::certs::load_or_create_signer(config)?;
        let own = crate::certs::load_or_create_decryption(config)?;
        let keys = match &self.kdm {
            Some(k) => {
                let dcp = Dcp::open(&self.dcp).with_context(|| self.dcp.display().to_string())?;
                let id = dcp
                    .cpls
                    .get(self.cpl)
                    .with_context(|| format!("the DCP has no composition #{}", self.cpl))?
                    .cpl
                    .id;
                crate::kdm::open_kdm(k, &own, id, Timestamp::now())?
            }
            None => Vec::new(),
        };
        f(EditContext {
            signer: (!self.unsigned).then_some(&signer),
            keys,
            dkdm: Some((own.chain.leaf(), &signer)),
            overwrite: self.overwrite,
            ..EditContext::default()
        })
    }
}

/// How to run an edit.
#[derive(Default)]
pub struct EditContext<'a> {
    /// Signs the CPL and PKL; `None` leaves them unsigned.
    pub signer: Option<&'a Signer>,
    /// Content keys of the source, from its KDM ([`crate::kdm::open_kdm`]).
    pub keys: Vec<KdmKey>,
    /// Makes a DKDM for an encrypted result: addressed to this certificate, signed by this
    /// signer.
    pub dkdm: Option<(&'a Certificate, &'a Signer)>,
    /// Replace the DCP files in an existing output folder.
    pub overwrite: bool,
    /// Run the verifier on the result.
    pub verify: bool,
    /// Encode threads; default: all cores.
    pub threads: Option<usize>,
    pub cancel: CancelToken,
    pub progress: Option<&'a (dyn Fn(Progress) + Sync)>,
}

#[derive(Debug)]
pub struct EditedDcp {
    pub dir: PathBuf,
    pub cpl_id: Uuid,
    pub title: String,
    pub frames: u64,
    pub reels: usize,
    /// Pictures encoded now, and taken from an interrupted run.
    pub encoded: u64,
    pub cached: u64,
    /// The DKDM for the result, next to its folder.
    pub dkdm: Option<PathBuf>,
    /// Things worth telling the user.
    pub notes: Vec<String>,
    pub report: Option<kdcp_dcp::verify::Report>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Picture,
    Sound,
    Subtitle,
    Immersive,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Picture, Kind::Sound, Kind::Subtitle, Kind::Immersive];

    fn name(self) -> &'static str {
        match self {
            Kind::Picture => "picture",
            Kind::Sound => "sound",
            Kind::Subtitle => "subtitles",
            Kind::Immersive => "immersive audio",
        }
    }

    fn key_type(self) -> &'static str {
        match self {
            Kind::Picture => "MDIK",
            Kind::Sound => "MDAK",
            Kind::Subtitle => "MDSK",
            Kind::Immersive => crate::immersive::KEY_TYPE,
        }
    }

    fn of(self, r: &Reel) -> Option<&ReelAsset> {
        match self {
            Kind::Picture => r.picture.as_ref().map(|p| &p.asset),
            Kind::Sound => r.sound.as_ref(),
            Kind::Subtitle => r.subtitle.as_ref(),
            Kind::Immersive => r.immersive.as_ref(),
        }
    }

    fn of_mut(self, r: &mut Reel) -> Option<&mut ReelAsset> {
        match self {
            Kind::Picture => r.picture.as_mut().map(|p| &mut p.asset),
            Kind::Sound => r.sound.as_mut(),
            Kind::Subtitle => r.subtitle.as_mut(),
            Kind::Immersive => r.immersive.as_mut(),
        }
    }
}

/// What happens to one track of one output reel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// The reel has no such track.
    None,
    /// The source's track file, from its frame `entry` on.
    Link {
        entry: u64,
    },
    Rewrite,
}

/// Where the DKDM of the edited DCP in `out` goes: next to it.
pub fn dkdm_path(out: &Path) -> PathBuf {
    let mut name = out.file_name().unwrap_or_default().to_os_string();
    name.push("_DKDM.xml");
    out.with_file_name(name)
}

/// Writes a new DCP in `out` from composition `cpl_index` of `src`.
pub fn edit_dcp(
    src: &Path,
    cpl_index: usize,
    out: &Path,
    opts: &EditOptions,
    ctx: &EditContext,
) -> anyhow::Result<EditedDcp> {
    let edit = Edit::open(src, cpl_index, opts, ctx)?;
    for used in std::iter::once(src).chain(opts.references.iter().map(PathBuf::as_path)) {
        if same_path(out, used) {
            bail!("write the edited DCP to a different folder");
        }
    }
    let occupied = std::fs::read_dir(out).is_ok_and(|mut d| d.next().is_some());
    if occupied && !ctx.overwrite {
        prepare_output(out, false)?; // explains
    }

    // Work next to the output and move it into place at the end, so a failed or cancelled edit
    // never leaves half a DCP (or destroys the one being replaced). The frames of a re-encode
    // are cached there too, and a later run picks them up.
    let name = out
        .file_name()
        .context("the output needs a folder name")?
        .to_string_lossy()
        .into_owned();
    let parent = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&parent).with_context(|| parent.display().to_string())?;
    let work = parent.join(format!(".{name}.kdcp-edit"));
    let dcp_dir = work.join("dcp");
    if dcp_dir.exists() {
        std::fs::remove_dir_all(&dcp_dir).with_context(|| dcp_dir.display().to_string())?;
    }
    std::fs::create_dir_all(&dcp_dir).with_context(|| dcp_dir.display().to_string())?;
    let result = edit.write(&dcp_dir, &work);
    let mut done = match result {
        Ok(d) => d,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dcp_dir);
            let _ = std::fs::remove_dir(&work); // only if there are no cached frames
            return Err(e);
        }
    };
    if occupied {
        prepare_output(out, true)?;
        for entry in std::fs::read_dir(&dcp_dir)? {
            let entry = entry?;
            std::fs::rename(entry.path(), out.join(entry.file_name()))?;
        }
    } else {
        let _ = std::fs::remove_dir(out);
        std::fs::rename(&dcp_dir, out).with_context(|| out.display().to_string())?;
    }
    let _ = std::fs::remove_dir_all(&work);
    done.dir = out.to_path_buf();
    if let Some(xml) = done.dkdm_xml.take() {
        let path = dkdm_path(out);
        std::fs::write(&path, xml).with_context(|| path.display().to_string())?;
        done.dkdm = Some(path);
    }
    let references: &[PathBuf] = if done.is_vf { &opts.references } else { &[] };
    let report = ctx.verify.then(|| {
        edit.tell(Stage::Verifying, 0, 1);
        kdcp_dcp::verify::verify_with_references(
            out,
            references,
            // The hashes were just computed from these files.
            &kdcp_dcp::verify::Options {
                check_hashes: false,
                ..Default::default()
            },
        )
    });
    Ok(EditedDcp {
        dir: done.dir,
        cpl_id: done.cpl_id,
        title: done.title,
        frames: done.frames,
        reels: done.reels,
        encoded: done.encoded,
        cached: done.cached,
        dkdm: done.dkdm,
        notes: done.notes,
        report,
    })
}

/// What an edit would do, without doing it: the layout and one line per change. Fails where the
/// edit itself would fail before writing (missing keys, impossible cuts).
pub fn describe_edit(
    src: &Path,
    cpl_index: usize,
    opts: &EditOptions,
    ctx: &EditContext,
) -> anyhow::Result<Vec<String>> {
    let edit = Edit::open(src, cpl_index, opts, ctx)?;
    let mut lines = vec![format!(
        "{} frames in {} reel(s), from {} frames in {}",
        edit.reels.iter().map(OutReel::len).sum::<u64>(),
        edit.reels.len(),
        edit.source.duration(),
        edit.source.reels.len()
    )];
    for kind in Kind::ALL {
        let count = |f: fn(&Action) -> bool| edit.actions(kind).iter().filter(|a| f(a)).count();
        let (kept, new) = (
            count(|a| matches!(a, Action::Link { .. })),
            count(|a| *a == Action::Rewrite),
        );
        if kept + new > 0 {
            lines.push(format!(
                "{}: {kept} track file(s) kept, {new} written",
                kind.name()
            ));
        }
    }
    if let Some(p) = &edit.reencode {
        lines.push(format!("picture re-encoded to {}×{}", p.0.0, p.0.1));
    }
    lines.extend(edit.notes);
    Ok(lines)
}

/// The output reels over source reels of `durations` frames.
fn layout(durations: &[u64], fps: u32, opts: &EditOptions) -> anyhow::Result<Vec<OutReel>> {
    let changes = opts.trim_start + opts.trim_end > 0
        || !opts.split_at.is_empty()
        || !opts.join.is_empty()
        || opts.reel_frames.is_some();
    if changes {
        return plan(
            durations,
            fps,
            &Cuts {
                trim_start: opts.trim_start,
                trim_end: opts.trim_end,
                split_at: &opts.split_at,
                join: &opts.join,
                reel_frames: opts.reel_frames,
            },
        );
    }
    // A metadata edit accepts any layout, however short its reels.
    let mut start = 0;
    Ok(durations
        .iter()
        .enumerate()
        .map(|(reel, &len)| {
            let r = OutReel {
                start,
                pieces: vec![Piece { reel, from: 0, len }],
            };
            start += len;
            r
        })
        .collect())
}

struct Located {
    path: PathBuf,
    /// In the edited DCP's own folder, or brought into the result by `flatten`.
    own: bool,
}

struct Edit<'a> {
    src: &'a Path,
    opts: &'a EditOptions,
    ctx: &'a EditContext<'a>,
    dcp: Dcp,
    references: Vec<Dcp>,
    source: Cpl,
    fps: FrameRate,
    reels: Vec<OutReel>,
    /// Per output reel, by [`Kind`].
    plan: Vec<[Action; 4]>,
    /// The new picture size and encoder settings.
    reencode: Option<((u32, u32), kdcp_j2k::J2kParams)>,
    keys: HashMap<Uuid, KdmKey>,
    /// The key each kind's new files get, where they are encrypted.
    new_keys: [ContentKey; 4],
    notes: Vec<String>,
}

/// The result before it is moved into place.
struct Draft {
    dir: PathBuf,
    cpl_id: Uuid,
    title: String,
    frames: u64,
    reels: usize,
    encoded: u64,
    cached: u64,
    dkdm_xml: Option<String>,
    dkdm: Option<PathBuf>,
    is_vf: bool,
    notes: Vec<String>,
}

impl<'a> Edit<'a> {
    /// Opens the source, lays out the reels and decides what happens to each track; refuses what
    /// can't work before anything is written.
    fn open(
        src: &'a Path,
        cpl_index: usize,
        opts: &'a EditOptions,
        ctx: &'a EditContext<'a>,
    ) -> anyhow::Result<Self> {
        let dcp = Dcp::open(src).with_context(|| src.display().to_string())?;
        let file = dcp
            .cpls
            .get(cpl_index)
            .with_context(|| format!("the DCP has no composition #{cpl_index}"))?;
        let source = file.cpl.clone();
        check_tracks_kept(file)?;
        let references: Vec<Dcp> = opts
            .references
            .iter()
            .map(|p| Dcp::open(p).with_context(|| p.display().to_string()))
            .collect::<anyhow::Result<_>>()?;
        if opts.flatten && references.is_empty() {
            bail!("flattening a version file needs the folder of the DCP it refers to");
        }
        let rate = source
            .reels
            .iter()
            .find_map(|r| r.picture.as_ref())
            .map(|p| p.asset.edit_rate)
            .context("the composition has no picture")?;
        for (i, r) in source.reels.iter().enumerate() {
            for a in Kind::ALL.iter().filter_map(|k| k.of(r)) {
                if a.edit_rate != rate || rate.1 != 1 {
                    bail!(
                        "reel {}: asset {} runs at {}/{} and the picture at {}/{}",
                        i + 1,
                        a.id,
                        a.edit_rate.0,
                        a.edit_rate.1,
                        rate.0,
                        rate.1
                    );
                }
            }
        }
        let fps = FrameRate::new(rate.0).map_err(|e| anyhow::anyhow!("{e}"))?;
        let durations: Vec<u64> = source.reels.iter().map(Reel::duration).collect();
        let reels = layout(&durations, rate.0, opts)?;
        let total: u64 = durations.iter().sum();
        for (label, offset) in &opts.markers {
            if *offset >= total {
                bail!("marker {label} at frame {offset} is past the end ({total} frames)");
            }
            if !reels.iter().any(|r| r.contains(*offset)) {
                bail!("marker {label} at frame {offset} is in a trimmed part");
            }
        }
        let mut edit = Edit {
            src,
            opts,
            ctx,
            references,
            fps,
            reels,
            plan: Vec::new(),
            reencode: None,
            keys: ctx.keys.iter().map(|k| (k.key_id, k.clone())).collect(),
            new_keys: std::array::from_fn(|_| ContentKey::generate()),
            notes: Vec::new(),
            source,
            dcp,
        };
        edit.check_encryption()?;
        edit.check_subtitles()?;
        edit.plan_picture()?;
        edit.plan_tracks()?;
        edit.check_sources()?;
        Ok(edit)
    }

    fn actions(&self, kind: Kind) -> Vec<Action> {
        self.plan.iter().map(|p| p[kind as usize]).collect()
    }

    fn tell(&self, stage: Stage, done: u64, total: u64) {
        if let Some(p) = self.ctx.progress {
            p(Progress {
                stage,
                done,
                total,
                fps: None,
            });
        }
    }

    fn interop(&self) -> bool {
        self.dcp.standard == Standard::Interop
    }

    fn assets(&self) -> impl Iterator<Item = (Kind, &ReelAsset)> {
        self.source.reels.iter().flat_map(|r| {
            Kind::ALL
                .into_iter()
                .filter_map(move |k| Some((k, k.of(r)?)))
        })
    }

    fn locate(&self, id: Uuid) -> Option<Located> {
        if let Some(p) = self.dcp.assets.get(&id) {
            return Some(Located {
                path: p.clone(),
                own: true,
            });
        }
        self.references.iter().find_map(|r| {
            r.assets.get(&id).map(|p| Located {
                path: p.clone(),
                own: self.opts.flatten,
            })
        })
    }

    fn is_own(&self, id: Uuid) -> bool {
        self.locate(id).is_some_and(|l| l.own)
    }

    fn check_encryption(&self) -> anyhow::Result<()> {
        let own: Vec<(Kind, &ReelAsset)> =
            self.assets().filter(|(_, a)| self.is_own(a.id)).collect();
        let encrypted = own.iter().any(|(_, a)| a.key_id.is_some());
        match self.opts.encryption {
            Encryption::Keep => {}
            Encryption::Decrypt if !encrypted => bail!("the DCP is not encrypted"),
            Encryption::Decrypt => {}
            Encryption::Encrypt if own.iter().all(|(_, a)| a.key_id.is_some()) => {
                bail!("the DCP is already encrypted: give it new keys with a re-key")
            }
            Encryption::Rekey if !encrypted => {
                bail!("the DCP is not encrypted: encrypt it instead")
            }
            Encryption::Encrypt | Encryption::Rekey => {
                if self.interop()
                    && self.opts.encryption == Encryption::Encrypt
                    && own.iter().any(|(k, _)| *k == Kind::Subtitle)
                    && !matches!(self.opts.subtitles, SubtitleEdit::Remove { .. })
                {
                    bail!("Interop subtitles can't be encrypted: remove them first");
                }
            }
        }
        Ok(())
    }

    /// Whether the result will be an encrypted DCP.
    fn stays_encrypted(&self) -> bool {
        match self.opts.encryption {
            Encryption::Decrypt => false,
            Encryption::Encrypt | Encryption::Rekey => true,
            Encryption::Keep => self.assets().any(|(_, a)| a.key_id.is_some()),
        }
    }

    fn check_subtitles(&self) -> anyhow::Result<()> {
        let languages: Vec<&str> = self
            .source
            .reels
            .iter()
            .filter(|r| r.subtitle.is_some())
            .map(|r| r.subtitle_language.as_deref().unwrap_or("unknown"))
            .collect();
        match &self.opts.subtitles {
            SubtitleEdit::Keep => {}
            SubtitleEdit::Remove { language } => {
                if languages.is_empty() {
                    bail!("the DCP has no subtitles to remove");
                }
                if let Some(l) = language
                    && !languages.iter().any(|x| x.eq_ignore_ascii_case(l))
                {
                    bail!("the DCP's subtitles are {}, not {l}", languages[0]);
                }
            }
            SubtitleEdit::Set { replace, .. } => {
                if !languages.is_empty() && !replace {
                    bail!(
                        "the DCP already has {} subtitles, and a reel holds one subtitle track: \
                         replace them instead",
                        languages[0]
                    );
                }
                if self.interop() && self.stays_encrypted() {
                    bail!("Interop subtitles can't be encrypted: decrypt the DCP, or use SMPTE");
                }
            }
        }
        Ok(())
    }

    fn plan_picture(&mut self) -> anyhow::Result<()> {
        let Some(p) = &self.opts.picture else {
            return Ok(());
        };
        let mut size = None;
        for r in &self.source.reels {
            let Some(a) = &r.picture else { continue };
            let l = self.locate(a.asset.id).with_context(|| {
                format!(
                    "picture {} is not in the DCP: give the folder of the DCP it refers to",
                    a.asset.id
                )
            })?;
            let tf = TrackFile::open(&l.path).with_context(|| l.path.display().to_string())?;
            let kdcp_mxf::Descriptor::Picture { width, height, .. } = *tf.descriptor() else {
                bail!("{} is not a picture track file", l.path.display());
            };
            let new = picture::resized((width, height), p.resolution);
            if *size.get_or_insert(new) != new {
                bail!("the reels have different picture sizes: re-encode them separately");
            }
            if new.0 > width && !self.notes.iter().any(|n| n.starts_with("upscaling")) {
                self.notes.push(format!(
                    "upscaling {width}×{height} to {}×{}: no detail is added",
                    new.0, new.1
                ));
            }
        }
        let size = size.context("the composition has no picture")?;
        self.reencode = Some((size, picture::params(p, size, self.fps)?));
        Ok(())
    }

    fn plan_tracks(&mut self) -> anyhow::Result<()> {
        // How many output reels play each asset.
        let mut uses: HashMap<Uuid, usize> = HashMap::new();
        for r in &self.reels {
            let mut seen = Vec::new();
            for p in &r.pieces {
                for a in Kind::ALL
                    .iter()
                    .filter_map(|k| k.of(&self.source.reels[p.reel]))
                {
                    if !seen.contains(&a.id) {
                        seen.push(a.id);
                        *uses.entry(a.id).or_default() += 1;
                    }
                }
            }
        }
        let mut plans = Vec::new();
        let mut notes = Vec::new();
        for (ri, r) in self.reels.iter().enumerate() {
            let mut actions = [Action::None; 4];
            for kind in Kind::ALL {
                actions[kind as usize] = self
                    .plan_track(kind, r, &uses, &mut notes)
                    .with_context(|| format!("reel {}, {}", ri + 1, kind.name()))?;
            }
            plans.push(actions);
        }
        for n in notes {
            if !self.notes.contains(&n) {
                self.notes.push(n);
            }
        }
        self.plan = plans;
        Ok(())
    }

    fn plan_track(
        &self,
        kind: Kind,
        r: &OutReel,
        uses: &HashMap<Uuid, usize>,
        notes: &mut Vec<String>,
    ) -> anyhow::Result<Action> {
        // Subtitles that are removed or replaced are not taken from the source.
        if kind == Kind::Subtitle && self.opts.subtitles != SubtitleEdit::Keep {
            return Ok(Action::None);
        }
        let assets: Vec<Option<&ReelAsset>> = r
            .pieces
            .iter()
            .map(|p| kind.of(&self.source.reels[p.reel]))
            .collect();
        if assets.iter().all(Option::is_none) {
            return Ok(Action::None);
        }
        let Some(assets) = assets.into_iter().collect::<Option<Vec<_>>>() else {
            bail!("some of the reels to join have a track the others don't");
        };
        let piece = r.pieces[0];
        let a = assets[0];
        // An unchanged reference to another DCP stays a reference.
        let own = assets.iter().all(|a| self.is_own(a.id));
        let single = assets.len() == 1;
        let partial = single && (piece.from > 0 || piece.len < a.duration);
        let shared = uses.get(&a.id).is_some_and(|n| *n > 1);
        let entry = a.entry_point + piece.from;
        let within_file = entry > 0 || piece.len < a.intrinsic_duration;

        let rekey = own
            && match self.opts.encryption {
                Encryption::Keep => false,
                Encryption::Decrypt => assets.iter().any(|a| a.key_id.is_some()),
                Encryption::Encrypt => assets.iter().any(|a| a.key_id.is_none()),
                Encryption::Rekey => !(self.interop() && kind == Kind::Subtitle),
            };
        let must = !single
            || (partial && shared)
            || rekey
            || (self.opts.rewrite && within_file)
            || (kind == Kind::Picture && self.reencode.is_some());
        if must {
            if !own && !(kind == Kind::Picture && self.reencode.is_some()) {
                bail!(
                    "this changes a track file that belongs to the DCP the version file refers \
                     to: flatten it, giving that DCP's folder"
                );
            }
            return Ok(Action::Rewrite);
        }
        if kind == Kind::Subtitle && partial {
            // Bv2.1 wants a subtitle EntryPoint of 0, so a trim re-times the document, if it
            // can be read.
            let readable = a.key_id.is_none_or(|k| self.keys.contains_key(&k));
            if own && readable {
                return Ok(Action::Rewrite);
            }
            if self.interop() {
                bail!("trimming Interop subtitles rewrites them: give the DCP's folder");
            }
            notes.push(
                "the subtitles can't be read without their DCP's keys, so they are trimmed with \
                 an EntryPoint, which some servers ignore: give the KDM to re-time them"
                    .into(),
            );
        }
        Ok(Action::Link { entry })
    }

    /// Every file a rewrite reads must be there and open with the keys we have: found out now,
    /// not hours into an encode.
    fn check_sources(&self) -> anyhow::Result<()> {
        let mut missing: Vec<String> = Vec::new();
        for (r, actions) in self.reels.iter().zip(&self.plan) {
            for kind in Kind::ALL {
                if actions[kind as usize] != Action::Rewrite {
                    continue;
                }
                for p in &r.pieces {
                    let Some(a) = kind.of(&self.source.reels[p.reel]) else {
                        continue;
                    };
                    if let Some(k) = a.key_id
                        && !self.keys.contains_key(&k)
                    {
                        let m = format!("{k} ({}, reel {})", kind.name(), p.reel + 1);
                        if !missing.contains(&m) {
                            missing.push(m);
                        }
                    }
                }
            }
        }
        if !missing.is_empty() {
            if self.keys.is_empty() {
                bail!(
                    "the DCP is encrypted and this edit has to read it: give a KDM (or DKDM) for \
                     this machine's certificate"
                );
            }
            bail!(
                "the KDM doesn't have every key: {} missing",
                missing.join(", ")
            );
        }
        for (r, actions) in self.reels.iter().zip(&self.plan) {
            for kind in Kind::ALL {
                if actions[kind as usize] == Action::Rewrite
                    && !(self.interop() && kind == Kind::Subtitle)
                {
                    for s in &mut self.sources(kind, r)? {
                        if kind == Kind::Subtitle {
                            let key = s.key;
                            s.file
                                .timed_text_xml(key.as_ref())
                                .with_context(|| s.name.clone())?;
                        } else {
                            s.read(0, false)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The track files behind output reel `r`, positioned at its pieces.
    fn sources(&self, kind: Kind, r: &OutReel) -> anyhow::Result<Vec<Source>> {
        r.pieces
            .iter()
            .filter_map(|p| Some((p, kind.of(&self.source.reels[p.reel])?)))
            .map(|(p, a)| {
                let path = self
                    .locate(a.id)
                    .with_context(|| format!("asset {} is not in the DCP", a.id))?
                    .path;
                let name = path.display().to_string();
                let file = TrackFile::open(&path).with_context(|| name.clone())?;
                let at = a.entry_point + p.from;
                if at + p.len > file.duration() {
                    bail!(
                        "{name} has {} frames and the composition plays up to {}",
                        file.duration(),
                        at + p.len
                    );
                }
                let key = match file.key_id() {
                    Some(k) => Some(
                        self.keys
                            .get(&k)
                            .with_context(|| format!("no key {k} for {name}"))?
                            .key,
                    ),
                    None => None,
                };
                Ok(Source {
                    file,
                    key,
                    at,
                    len: p.len,
                    name,
                })
            })
            .collect()
    }

    /// The key for a new `kind` file made from `r`.
    fn output_key(&self, kind: Kind, r: &OutReel) -> Option<ContentKey> {
        let encrypt = match self.opts.encryption {
            Encryption::Decrypt => false,
            Encryption::Encrypt | Encryption::Rekey => true,
            Encryption::Keep => r.pieces.iter().any(|p| {
                kind.of(&self.source.reels[p.reel])
                    .is_some_and(|a| a.key_id.is_some())
            }),
        };
        encrypt.then(|| self.new_keys[kind as usize].clone())
    }

    fn write(&self, dir: &Path, work: &Path) -> anyhow::Result<Draft> {
        let mut notes = self.notes.clone();
        let mut new_files: Vec<(Uuid, String)> = Vec::new();
        let mut reels: Vec<Reel> = Vec::new();

        let reencoder = self.reencode.map(|(size, params)| picture::Reencoder {
            params,
            size,
            encoder: kdcp_j2k::default_encoder(),
            cache: FrameCache::new(Some(work)),
            threads: self.ctx.threads.unwrap_or_else(|| {
                std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get)
            }),
            cancel: &self.ctx.cancel,
        });
        // Units of work per stage, for progress: pictures (each eye) and sound frames.
        let work_for = |kind: Kind| -> u64 {
            self.reels
                .iter()
                .zip(self.actions(kind))
                .filter(|(_, a)| *a == Action::Rewrite)
                .map(|(r, _)| {
                    let stereo = kind == Kind::Picture
                        && self.source.reels[r.pieces[0].reel]
                            .picture
                            .as_ref()
                            .is_some_and(|p| p.stereo);
                    r.len() * if stereo { 2 } else { 1 }
                })
                .sum()
        };
        let totals = [work_for(Kind::Picture), work_for(Kind::Sound)];
        let mut done = [0u64; 2];
        let started = std::time::Instant::now();
        let (mut encoded, mut cached) = (0, 0);
        let mut cuts = TextCuts::default();
        let mut image_ids: Vec<Uuid> = Vec::new();

        for (ri, (r, actions)) in self.reels.iter().zip(&self.plan).enumerate() {
            let first = &self.source.reels[r.pieces[0].reel];
            let mut reel = first.clone();
            if r.pieces.len() > 1 || r.len() != first.duration() {
                reel.id = Uuid::new_v4();
            }
            reel.markers = None;
            for kind in Kind::ALL {
                let written: Written = match actions[kind as usize] {
                    Action::None => {
                        if kind == Kind::Subtitle {
                            reel.subtitle = None;
                            reel.subtitle_language = None;
                        }
                        continue;
                    }
                    Action::Link { entry } => {
                        if let Some(a) = kind.of_mut(&mut reel) {
                            a.entry_point = entry;
                            a.duration = r.len();
                        }
                        continue;
                    }
                    Action::Rewrite => {
                        let output = Output {
                            dir,
                            key: self.output_key(kind, r),
                            fps: self.fps,
                            interop: self.interop(),
                            cancel: &self.ctx.cancel,
                        };
                        match kind {
                            Kind::Picture => {
                                let mut tick = || {
                                    done[0] += 1;
                                    if let Some(p) = self.ctx.progress {
                                        p(Progress {
                                            stage: Stage::Video,
                                            done: done[0],
                                            total: totals[0],
                                            fps: Some(
                                                done[0] as f64
                                                    / started.elapsed().as_secs_f64().max(1e-3),
                                            ),
                                        });
                                    }
                                };
                                let (w, c) = output.picture(
                                    &mut self.sources(kind, r)?,
                                    reencoder.as_ref(),
                                    &mut tick,
                                )?;
                                encoded += c.encoded;
                                cached += c.cached;
                                w
                            }
                            Kind::Sound => {
                                let mut tick = || {
                                    done[1] += 1;
                                    self.tell(Stage::Audio, done[1], totals[1]);
                                };
                                output.sound(&mut self.sources(kind, r)?, &mut tick)?
                            }
                            Kind::Immersive => {
                                if self.interop() {
                                    bail!(
                                        "this edit rewrites the immersive audio, which KDCP can \
                                         only do in SMPTE DCPs"
                                    );
                                }
                                output.immersive(&mut self.sources(kind, r)?)?
                            }
                            Kind::Subtitle if self.interop() => {
                                let files: Vec<TextFile> = r
                                    .pieces
                                    .iter()
                                    .filter_map(|p| {
                                        let a = kind.of(&self.source.reels[p.reel])?;
                                        Some(TextFile {
                                            path: self.locate(a.id)?.path,
                                            at: a.entry_point + p.from,
                                            len: p.len,
                                        })
                                    })
                                    .collect();
                                output.interop_text(
                                    &files,
                                    ri as u32 + 1,
                                    &mut image_ids,
                                    &mut cuts,
                                )?
                            }
                            Kind::Subtitle => output.timed_text(
                                &mut self.sources(kind, r)?,
                                ri as u32 + 1,
                                &mut cuts,
                            )?,
                        }
                    }
                };
                let encrypted = !(self.interop() && kind == Kind::Subtitle);
                if let Some(a) = kind.of_mut(&mut reel) {
                    *a = ReelAsset {
                        id: written.id,
                        annotation: None,
                        edit_rate: a.edit_rate,
                        intrinsic_duration: r.len(),
                        entry_point: 0,
                        duration: r.len(),
                        key_id: self.output_key(kind, r).filter(|_| encrypted).map(|k| k.id),
                        hash: None,
                    };
                }
                new_files.extend(written.files);
            }
            if let (Some((size, _)), Some(p)) = (self.reencode, &mut reel.picture) {
                p.screen_aspect = size;
            }
            reels.push(reel);
        }
        if cuts.cut > 0 {
            notes.push(format!("{} subtitle(s) cut at a reel edge", cuts.cut));
        }
        if cuts.dropped > 0 {
            notes.push(format!(
                "{} subtitle(s) dropped: the cut left less than 15 frames of them",
                cuts.dropped
            ));
        }

        let now = Timestamp::now();
        let mut cpl = self.source.clone();
        cpl.reels = reels;
        self.place_markers(&mut cpl, &mut notes);
        self.set_subtitles(&mut cpl, dir, now, &mut new_files, &mut notes)?;
        self.set_metadata(&mut cpl, now);

        let mixed = |cpl: &Cpl| {
            let assets: Vec<bool> = cpl
                .reels
                .iter()
                .flat_map(|r| Kind::ALL.into_iter().filter_map(move |k| k.of(r)))
                .map(|a| a.key_id.is_some())
                .collect();
            assets.contains(&true) && assets.contains(&false)
        };
        if mixed(&cpl) && !self.interop() {
            notes.push(
                "some track files are encrypted and some are not (Bv2.1 wants all or none)".into(),
            );
        }

        // The files that stay.
        let mut tracks: Vec<TrackFileEntry> = Vec::new();
        let flattened = self.references.iter().filter(|_| self.opts.flatten);
        for (dcp, root) in
            std::iter::once((&self.dcp, self.src)).chain(flattened.map(|r| (r, r.dir.as_path())))
        {
            let files: Vec<(Uuid, PathBuf)> = composition_files(dcp, &cpl, root)
                .into_iter()
                .filter(|(id, _)| !tracks.iter().any(|t| t.id == *id))
                .collect();
            link_files(root, dir, &files, self.opts.copy)?;
            tracks.extend(files.into_iter().map(|(id, rel)| TrackFileEntry {
                id,
                file_name: rel.to_string_lossy().replace('\\', "/"),
            }));
        }
        tracks.extend(
            new_files
                .into_iter()
                .map(|(id, file_name)| TrackFileEntry { id, file_name }),
        );
        let is_vf = cpl
            .reels
            .iter()
            .flat_map(|r| Kind::ALL.into_iter().filter_map(move |k| k.of(r)))
            .any(|a| !tracks.iter().any(|t| t.id == a.id));

        let total_bytes: u64 = tracks
            .iter()
            .filter_map(|t| std::fs::metadata(dir.join(&t.file_name)).ok())
            .map(|m| m.len())
            .sum();
        let (issuer, creator) = (cpl.issuer.clone(), cpl.creator.clone());
        let annotation = self
            .dcp
            .pkls
            .first()
            .and_then(|p| p.pkl.annotation.clone())
            .filter(|_| cpl.content_title == self.source.content_title)
            .unwrap_or_else(|| cpl.content_title.clone());
        write_package(
            dir,
            &mut cpl,
            &tracks,
            &PackageOptions {
                standard: self.dcp.standard,
                signer: self.ctx.signer,
                issuer,
                creator,
                annotation,
                issue_date: now,
                ids: &RandomIds,
                annotation_text: true,
            },
            |n| self.tell(Stage::Hashing, n, total_bytes),
        )?;
        let dkdm_xml = self.make_dkdm(&cpl, now, &mut notes)?;
        Ok(Draft {
            dir: dir.to_path_buf(),
            cpl_id: cpl.id,
            title: cpl.content_title.clone(),
            frames: cpl.duration(),
            reels: cpl.reels.len(),
            encoded,
            cached,
            dkdm_xml,
            dkdm: None,
            is_vf,
            notes,
        })
    }

    /// Moves the source's markers to the new reels, applies the user's, and keeps the ones a
    /// trim must not lose: FFOC and LFOC, and FFEC/FFMC when the credits already roll at the new
    /// start.
    fn place_markers(&self, cpl: &mut Cpl, notes: &mut Vec<String>) {
        let mut all: Vec<(String, u64)> = Vec::new();
        let mut at = 0;
        for r in &self.source.reels {
            for m in r.markers.iter().flat_map(|m| &m.markers) {
                all.push((m.label.clone(), at + m.offset));
            }
            at += r.duration();
        }
        let had_markers = !all.is_empty() || !self.opts.markers.is_empty();
        all.retain(|(l, _)| {
            !self.opts.remove_markers.contains(l) && !self.opts.markers.iter().any(|m| m.0 == *l)
        });
        all.extend(self.opts.markers.iter().cloned());

        let first = self.reels[0].start;
        let last = self.reels.last().map_or(0, |r| r.start + r.len());
        let kept = |f: u64| (first..last).contains(&f);
        let trimmed = self.opts.trim_start + self.opts.trim_end > 0;
        let removed = |l: &str| self.opts.remove_markers.iter().any(|m| m == l);
        if trimmed && had_markers {
            for (label, fallback) in [("FFOC", first + 1), ("LFOC", last - 1)] {
                if removed(label) {
                    continue;
                }
                match all.iter_mut().find(|m| m.0 == label) {
                    Some(m) if kept(m.1) => {}
                    Some(m) => m.1 = fallback,
                    None => all.push((label.into(), fallback)),
                }
            }
            for m in &mut all {
                if matches!(m.0.as_str(), "FFEC" | "FFMC") && m.1 < first {
                    m.1 = first;
                }
            }
        }
        for (label, _) in all.iter().filter(|m| !kept(m.1)) {
            notes.push(format!(
                "marker {label} was in the trimmed part and is gone"
            ));
        }
        for (r, reel) in self.reels.iter().zip(&mut cpl.reels) {
            let mut markers: Vec<Marker> = all
                .iter()
                .filter(|(_, f)| r.contains(*f))
                .map(|(label, f)| Marker {
                    label: label.clone(),
                    offset: f - r.start,
                })
                .collect();
            markers.sort_by_key(|m| m.offset);
            reel.markers = (!markers.is_empty()).then(|| ReelMarkers {
                id: Uuid::new_v4(),
                markers,
            });
        }
    }

    /// Writes the new subtitle track, if the edit has one, and the languages in the metadata.
    fn set_subtitles(
        &self,
        cpl: &mut Cpl,
        dir: &Path,
        now: Timestamp,
        files: &mut Vec<(Uuid, String)>,
        notes: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let languages = match &self.opts.subtitles {
            SubtitleEdit::Keep => return Ok(()),
            SubtitleEdit::Remove { .. } => Vec::new(),
            SubtitleEdit::Set {
                path,
                language,
                size,
                ..
            } => {
                let subs = kdcp_subs::Subtitles::load(path)
                    .with_context(|| path.display().to_string())?
                    .normalised();
                let language = language
                    .clone()
                    .or_else(|| subs.language.clone())
                    .context("give the subtitles' language (the file doesn't say)")?;
                let mut at = 0;
                let ranges: Vec<std::ops::Range<u64>> = cpl
                    .reels
                    .iter()
                    .map(|r| {
                        let range = at..at + r.duration();
                        at = range.end;
                        range
                    })
                    .collect();
                let seconds = at as f64 / self.fps.fps() as f64;
                let late = subs.entries.iter().filter(|e| e.end > seconds).count();
                if late > 0 {
                    notes.push(format!(
                        "{late} subtitle(s) run past the end of the composition and are cut"
                    ));
                }
                let subs = subs.shifted(0.0, seconds);
                if subs.entries.is_empty() {
                    bail!("{} has no subtitles inside the composition", path.display());
                }
                let key = self
                    .stays_encrypted()
                    .then(|| self.new_keys[Kind::Subtitle as usize].clone());
                let title = self.title(Some(&language));
                let written = crate::text::write_subtitles(&crate::text::TrackSpec {
                    subs: &subs,
                    language: &language,
                    size: *size,
                    reels: &ranges,
                    fps: self.fps,
                    dir,
                    key: key.clone(),
                    interop: self.interop(),
                    name: &title,
                    annotation: &title,
                    issue_date: now,
                })?;
                for ((reel, t), range) in cpl.reels.iter_mut().zip(written).zip(&ranges) {
                    let n = range.end - range.start;
                    reel.subtitle = Some(ReelAsset {
                        id: t.id,
                        annotation: None,
                        edit_rate: (self.fps.fps(), 1),
                        intrinsic_duration: n,
                        entry_point: 0,
                        duration: n,
                        key_id: key.as_ref().map(|k| k.id),
                        hash: None,
                    });
                    reel.subtitle_language = Some(t.language);
                    files.push((t.id, t.file_name));
                    files.extend(t.extra);
                }
                vec![language]
            }
        };
        if let Some(m) = &mut cpl.metadata {
            m.subtitle_languages = languages;
        }
        Ok(())
    }

    /// The new title: the user's, or the source's with the ISDCF fields the edit changes.
    fn title(&self, new_subtitles: Option<&str>) -> String {
        if let Some(t) = &self.opts.title {
            return t.clone();
        }
        kdcp_dcp::naming::update_fields(
            &self.source.content_title,
            &kdcp_dcp::naming::FieldChanges {
                subtitle_language: match (&self.opts.subtitles, new_subtitles) {
                    (SubtitleEdit::Remove { .. }, _) => Some("XX".into()),
                    (_, Some(l)) => Some(l.split('-').next().unwrap_or(l).to_ascii_uppercase()),
                    _ => None,
                },
                resolution: self
                    .reencode
                    .map(|(size, _)| if picture::is_4k(size) { "4K" } else { "2K" }.into()),
                package: self.opts.flatten.then(|| "OV".into()),
            },
        )
    }

    fn set_metadata(&self, cpl: &mut Cpl, now: Timestamp) {
        let language = match &self.opts.subtitles {
            SubtitleEdit::Set { .. } => cpl.reels[0].subtitle_language.clone(),
            _ => None,
        };
        let title = self.title(language.as_deref());
        if self.opts.title.is_some() || title != cpl.content_title {
            cpl.content_title = title.clone();
            cpl.annotation = Some(title.clone());
        }
        if let (Some(t), Some(m)) = (&self.opts.title, &mut cpl.metadata) {
            m.full_title = t.clone();
        }
        if let Some(k) = self.opts.content_kind {
            cpl.content_kind = k;
        }
        if let Some(r) = &self.opts.ratings {
            cpl.ratings = r.clone();
        }
        cpl.id = Uuid::new_v4();
        cpl.issue_date = now;
        if self.opts.changes_tracks() {
            // Other content is another version of it.
            cpl.content_version_id = format!("urn:uuid:{}", Uuid::new_v4());
        }
        if let Some(m) = &mut cpl.metadata {
            m.id = Uuid::new_v4();
            if let Some((size, _)) = self.reencode {
                let scale =
                    |v: u32, from: u32, to: u32| (v as u64 * to as u64 / from.max(1) as u64) as u32;
                m.active_area = (
                    scale(m.active_area.0, m.stored_area.0, size.0),
                    scale(m.active_area.1, m.stored_area.1, size.1),
                );
                m.stored_area = size;
            }
        }
    }

    /// A DKDM for the new composition with every key we know. The source's KDMs name the old
    /// composition, so they don't open this one.
    fn make_dkdm(
        &self,
        cpl: &Cpl,
        now: Timestamp,
        notes: &mut Vec<String>,
    ) -> anyhow::Result<Option<String>> {
        let mut keys: Vec<KdmKey> = Vec::new();
        let mut unknown = 0;
        for r in &cpl.reels {
            for kind in Kind::ALL {
                let Some(id) = kind.of(r).and_then(|a| a.key_id) else {
                    continue;
                };
                if keys.iter().any(|k| k.key_id == id) {
                    continue;
                }
                let new = &self.new_keys[kind as usize];
                if new.id == id {
                    keys.push(KdmKey {
                        key_type: kind.key_type().into(),
                        key_id: id,
                        key: new.key,
                    });
                } else if let Some(k) = self.keys.get(&id) {
                    keys.push(k.clone());
                } else {
                    unknown += 1;
                }
            }
        }
        if keys.is_empty() && unknown == 0 {
            return Ok(None);
        }
        if unknown > 0 {
            notes.push(
                "the result has a new composition id, so the source's KDMs don't open it: make \
                 new ones from a DKDM with the source's keys (give the source's KDM to get one)"
                    .into(),
            );
        }
        match (keys.is_empty(), self.ctx.dkdm) {
            (true, _) => Ok(None),
            (false, None) => bail!("an encrypted result needs a certificate for its DKDM"),
            (false, Some((own, signer))) => Ok(Some(kdcp_kdm::build_dkdm(
                cpl.id,
                &cpl.content_title,
                &keys,
                crate::kdm::has_data_channels(cpl),
                own,
                signer,
                now,
            )?)),
        }
    }
}

/// Fails when the composition has tracks that a CPL made from it would lose.
pub(crate) fn check_tracks_kept(file: &kdcp_dcp::reader::CplFile) -> anyhow::Result<()> {
    match kdcp_dcp::reader::tracks_not_kept(&file.path, &file.xml)?.first() {
        Some(what) => {
            bail!("the composition has {what}, which KDCP can't carry into a new DCP yet")
        }
        None => Ok(()),
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The files of `cpl` that live in the DCP folder `src`, as (asset id, path relative to
/// `src`): its assets, and (for Interop subtitles) the fonts next to the subtitle XML. Assets of
/// another DCP (a version file's OV) stay where they are.
pub(crate) fn composition_files(
    dcp: &Dcp,
    cpl: &kdcp_dcp::cpl::Cpl,
    src: &Path,
) -> Vec<(Uuid, PathBuf)> {
    let mut ids: Vec<Uuid> = Vec::new();
    for r in &cpl.reels {
        ids.extend(r.assets().map(|a| a.id));
    }
    let mut files: Vec<(Uuid, PathBuf)> = Vec::new();
    for id in &ids {
        let Some(path) = dcp.assets.get(id) else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(src) else {
            continue;
        };
        if !files.iter().any(|f| f.0 == *id) {
            files.push((*id, rel.to_path_buf()));
        }
    }
    if dcp.standard == kdcp_dcp::Standard::Interop {
        for pkl in &dcp.pkls {
            for a in &pkl.pkl.assets {
                let Some(path) = dcp.assets.get(&a.id) else {
                    continue;
                };
                let Ok(rel) = path.strip_prefix(src) else {
                    continue;
                };
                let in_subtitle_folder = rel.parent().is_some_and(|p| !p.as_os_str().is_empty())
                    && files
                        .iter()
                        .any(|f| f.1.parent() == rel.parent() && f.0 != a.id);
                if in_subtitle_folder && !files.iter().any(|f| f.0 == a.id) {
                    files.push((a.id, rel.to_path_buf()));
                }
            }
        }
    }
    files
}

/// Hard-links (or copies, across volumes or with `copy`) each file from `src` into `out`.
pub(crate) fn link_files(
    src: &Path,
    out: &Path,
    files: &[(Uuid, PathBuf)],
    copy: bool,
) -> anyhow::Result<()> {
    for (_, rel) in files {
        let (from, to) = (src.join(rel), out.join(rel));
        if to.exists() {
            continue; // the same track file reached from two compositions
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if copy || std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to).with_context(|| from.display().to_string())?;
        }
    }
    Ok(())
}
