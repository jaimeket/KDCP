//! Writing an edited DCP's track files from pieces of the source's, frame by frame and without
//! decoding: only the wrapping and the encryption change.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use kdcp_core::{FrameRate, Uuid};
use kdcp_mxf::mca::McaChannel;
use kdcp_mxf::sync::{self, SyncSignal, SyncUnit};
use kdcp_mxf::{
    ContentKey, Descriptor, Essence, ImmersiveInfo, PictureInfo, SoundInfo, TimedTextInfo,
    TrackFile, TrackFileWriter, WriterOptions,
};
use kdcp_subs::{SpliceOptions, SplicePiece, splice_dcp_xml};

use super::picture::{Counts, Reencoder};
use crate::{CancelToken, Cancelled};

/// `len` edit units of a track file from `at` on, with its key.
pub(crate) struct Source {
    pub file: TrackFile,
    pub key: Option<[u8; 16]>,
    pub at: u64,
    pub len: u64,
    pub name: String,
}

impl Source {
    pub fn read(&mut self, n: u64, right: bool) -> anyhow::Result<Vec<u8>> {
        self.file
            .read_eye(self.at + n, right, self.key.as_ref())
            .with_context(|| self.name.clone())
    }

    /// The piece is the whole file.
    fn is_whole(&self) -> bool {
        self.at == 0 && self.len == self.file.duration()
    }
}

pub(crate) struct Output<'a> {
    pub dir: &'a Path,
    pub key: Option<ContentKey>,
    pub fps: FrameRate,
    pub interop: bool,
    pub cancel: &'a CancelToken,
}

/// A written track file.
pub(crate) struct Written {
    pub id: Uuid,
    /// (asset id, file name) of the track file and anything that goes with it.
    pub files: Vec<(Uuid, String)>,
}

impl Output<'_> {
    fn writer(
        &self,
        prefix: &str,
        essence: Essence,
        stereo: bool,
    ) -> anyhow::Result<(TrackFileWriter, Written)> {
        let id = Uuid::new_v4();
        let name = format!("{prefix}_{id}.mxf");
        let w = TrackFileWriter::create(
            &self.dir.join(&name),
            essence,
            WriterOptions {
                asset_id: id,
                key: self.key.clone(),
                interop: self.interop,
                stereo,
                ..WriterOptions::default()
            },
        )?;
        let written = Written {
            id,
            files: vec![(id, name)],
        };
        Ok((w, written))
    }

    /// Picture: frames copied, or re-encoded with `reencoder`.
    pub fn picture(
        &self,
        sources: &mut [Source],
        reencoder: Option<&Reencoder>,
        tick: &mut dyn FnMut(),
    ) -> anyhow::Result<(Written, Counts)> {
        let first = &sources[0];
        let stereo = first.file.is_stereo();
        for s in &sources[1..] {
            if s.file.is_stereo() != stereo {
                bail!("a 2D reel can't be joined to a 3D one");
            }
            if reencoder.is_none() && s.file.descriptor() != first.file.descriptor() {
                bail!(
                    "{} and {} have different picture formats ({:?}, {:?}) and can't be joined",
                    first.name,
                    s.name,
                    first.file.descriptor(),
                    s.file.descriptor()
                );
            }
        }
        let essence = Essence::Picture(PictureInfo {
            edit_rate: self.fps,
        });
        let (mut w, written) = self.writer("j2c", essence, stereo)?;
        let mut counts = Counts::default();
        match reencoder {
            Some(r) => counts = r.run(sources, &mut w, tick)?,
            None => {
                for s in sources {
                    for n in 0..s.len {
                        self.check()?;
                        w.write_frame(&s.read(n, false)?)?;
                        tick();
                        if stereo {
                            w.write_frame(&s.read(n, true)?)?;
                            tick();
                        }
                    }
                }
            }
        }
        w.finish()?;
        Ok((written, counts))
    }

    /// Sound: PCM blocks copied, sample-exact.
    pub fn sound(&self, sources: &mut [Source], tick: &mut dyn FnMut()) -> anyhow::Result<Written> {
        let first = &sources[0];
        let &Descriptor::Sound {
            sample_rate,
            channels,
            bits,
        } = first.file.descriptor()
        else {
            bail!("{} is not a sound track file", first.name);
        };
        if bits != 24 {
            bail!("{} has {bits}-bit sound; DCP sound is 24-bit", first.name);
        }
        for s in &sources[1..] {
            if s.file.descriptor() != first.file.descriptor()
                || s.file.mca() != first.file.mca()
                || s.file.channel_assignment() != first.file.channel_assignment()
            {
                bail!(
                    "{} and {} have different sound formats, channel labels or languages and \
                     can't be joined",
                    first.name,
                    s.name
                );
            }
        }
        let essence = Essence::Sound(SoundInfo {
            edit_rate: self.fps,
            sample_rate,
            channels,
            channel_assignment: first.file.channel_assignment(),
            mca: first.file.mca().cloned(),
        });
        // The sync signal of immersive audio names the sound file and counts from its start, so
        // the new file gets its own.
        let labelled = first.file.mca().is_some_and(|m| {
            m.channels
                .iter()
                .any(|(_, l, _)| l.dictionary_id == McaChannel::FskSync.dictionary_id())
        });
        let has_sync = labelled
            || SyncUnit::read(&sources[0].read(0, false)?, channels as usize, sample_rate)
                .is_some();
        let (mut w, written) = self.writer("pcm", essence, false)?;
        let mut sync = if has_sync && channels as usize > sync::CHANNEL {
            Some(
                SyncSignal::new(written.id, self.fps, sample_rate)
                    .context("the immersive audio's sync signal can't be made at this rate")?,
            )
        } else {
            None
        };
        for s in sources {
            for n in 0..s.len {
                self.check()?;
                let mut pcm = s.read(n, false)?;
                if let Some(sync) = &mut sync {
                    sync.fill(&mut pcm, channels as usize);
                }
                w.write_frame(&pcm)?;
                tick();
            }
        }
        w.finish()?;
        Ok(written)
    }

    /// Immersive audio: frames copied, each checked against this DCP's rate and limits.
    pub fn immersive(&self, sources: &mut [Source]) -> anyhow::Result<Written> {
        let first = sources.first().context("no immersive audio")?;
        let mut essence = None;
        for s in sources.iter() {
            let &Descriptor::Immersive {
                version,
                max_channels,
                max_objects,
                id,
                first_frame,
                sample_rate,
            } = s.file.descriptor()
            else {
                bail!("{} is not an immersive audio track file", s.name);
            };
            let info = essence.get_or_insert(ImmersiveInfo {
                edit_rate: self.fps,
                version: version.unwrap_or(1),
                max_channels,
                max_objects,
                id,
                first_frame: (first_frame as u64).saturating_sub(first.at) as u32,
                sample_rate,
            });
            info.max_channels = info.max_channels.max(max_channels);
            info.max_objects = info.max_objects.max(max_objects);
        }
        let essence = Essence::Immersive(essence.context("no immersive audio")?);
        let (mut w, written) = self.writer("iab", essence, false)?;
        for s in sources {
            for n in 0..s.len {
                self.check()?;
                let frame = s.read(n, false)?;
                crate::immersive::check_frame(&frame, self.fps, s.at + n)
                    .with_context(|| s.name.clone())?;
                w.write_frame(&frame)?;
            }
        }
        w.finish()?;
        Ok(written)
    }

    /// SMPTE subtitles: the XML retimed (or, for a whole file, byte for byte), with its fonts
    /// and images.
    pub fn timed_text(
        &self,
        sources: &mut [Source],
        reel_number: u32,
        cuts: &mut TextCuts,
    ) -> anyhow::Result<Written> {
        let mut xmls = Vec::new();
        for s in sources.iter_mut() {
            let key = s.key;
            xmls.push(
                s.file
                    .timed_text_xml(key.as_ref())
                    .with_context(|| s.name.clone())?,
            );
        }
        let Descriptor::TimedText {
            resource_id,
            namespace,
            language,
            ..
        } = sources[0].file.descriptor().clone()
        else {
            bail!("{} is not a subtitle track file", sources[0].name);
        };
        let (xml, resource_id) = if sources.len() == 1 && sources[0].is_whole() {
            (xmls.remove(0), resource_id)
        } else {
            let id = Uuid::new_v4();
            let pieces: Vec<SplicePiece> = xmls
                .iter()
                .zip(sources.iter())
                .map(|(xml, s)| SplicePiece {
                    xml,
                    from: s.at,
                    len: s.len,
                    renamed_fonts: HashMap::new(),
                })
                .collect();
            let done = splice_dcp_xml(
                &pieces,
                &SpliceOptions {
                    id,
                    reel_number,
                    fps: self.fps.fps(),
                },
            )
            .with_context(|| sources[0].name.clone())?;
            cuts.add(&done);
            (done.xml, id)
        };
        // Only what the new document uses (an image may belong to another reel now).
        let used = kdcp_subs::dcp_xml_resources(&xml)?;
        let essence = Essence::TimedText(TimedTextInfo {
            edit_rate: self.fps,
            duration: sources.iter().map(|s| s.len).sum(),
            resource_id,
            namespace,
            language,
        });
        let (mut w, written) = self.writer("sub", essence, false)?;
        w.write_frame(xml.as_bytes())?;
        let mut done: Vec<Uuid> = Vec::new();
        for s in sources {
            let Descriptor::TimedText { resources, .. } = s.file.descriptor().clone() else {
                bail!("{} is not a subtitle track file", s.name);
            };
            for (id, mime) in resources {
                if done.contains(&id) || !used.contains(&id.to_string()) {
                    continue;
                }
                let key = s.key;
                let data = s
                    .file
                    .read_resource(id, key.as_ref())
                    .with_context(|| s.name.clone())?;
                w.write_resource(id, &mime, &data)?;
                done.push(id);
            }
        }
        w.finish()?;
        Ok(written)
    }

    /// Interop subtitles: a folder holding the retimed XML, its fonts and images.
    pub fn interop_text(
        &self,
        sources: &[TextFile],
        reel_number: u32,
        used_ids: &mut Vec<Uuid>,
        cuts: &mut TextCuts,
    ) -> anyhow::Result<Written> {
        let id = Uuid::new_v4();
        let folder = self.dir.join(id.to_string());
        std::fs::create_dir_all(&folder).with_context(|| folder.display().to_string())?;
        let xmls: Vec<String> = sources
            .iter()
            .map(|s| std::fs::read_to_string(&s.path).with_context(|| s.path.display().to_string()))
            .collect::<anyhow::Result<_>>()?;
        // Copy the files each document needs, renaming a different file of the same name.
        let mut files: Vec<(Uuid, String)> = vec![(id, format!("{id}/subtitle.xml"))];
        let mut placed: Vec<(String, Vec<u8>)> = Vec::new();
        let mut renames: Vec<HashMap<String, String>> = Vec::new();
        for (s, xml) in sources.iter().zip(&xmls) {
            let from = s.path.parent().unwrap_or(Path::new("."));
            let mut renamed = HashMap::new();
            for name in kdcp_subs::dcp_xml_resources(xml)? {
                // An image is named by its id, in a file of that name.
                let image = Uuid::parse_str(&name).ok();
                let file = image.map_or_else(|| name.clone(), |_| format!("{name}.png"));
                let path = from.join(&file);
                let Ok(data) = std::fs::read(&path) else {
                    bail!(
                        "{} needs {}, which is missing",
                        s.path.display(),
                        path.display()
                    );
                };
                let base = Path::new(&file)
                    .file_name()
                    .map_or_else(|| file.clone(), |f| f.to_string_lossy().into_owned());
                let mut new = base.clone();
                let mut k = 2;
                while placed.iter().any(|(n, d)| *n == new && *d != data) {
                    new = format!("{k}_{base}");
                    k += 1;
                }
                if image.is_none() && new != name {
                    renamed.insert(name.clone(), new.clone());
                }
                if placed.iter().any(|(n, _)| *n == new) {
                    continue;
                }
                std::fs::write(folder.join(&new), &data)?;
                let asset = match image {
                    Some(i) if !used_ids.contains(&i) => i,
                    _ => Uuid::new_v4(),
                };
                used_ids.push(asset);
                files.push((asset, format!("{id}/{new}")));
                placed.push((new, data));
            }
            renames.push(renamed);
        }
        let pieces: Vec<SplicePiece> = xmls
            .iter()
            .zip(sources)
            .zip(renames)
            .map(|((xml, s), renamed_fonts)| SplicePiece {
                xml,
                from: s.at,
                len: s.len,
                renamed_fonts,
            })
            .collect();
        let done = splice_dcp_xml(
            &pieces,
            &SpliceOptions {
                id,
                reel_number,
                fps: self.fps.fps(),
            },
        )
        .with_context(|| sources[0].path.display().to_string())?;
        cuts.add(&done);
        std::fs::write(folder.join("subtitle.xml"), done.xml)?;
        Ok(Written { id, files })
    }

    fn check(&self) -> anyhow::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        Ok(())
    }
}

/// `len` frames of an Interop subtitle XML from `at` on.
pub(crate) struct TextFile {
    pub path: PathBuf,
    pub at: u64,
    pub len: u64,
}

/// What cutting did to the subtitles, for the notes.
#[derive(Default)]
pub(crate) struct TextCuts {
    pub cut: usize,
    pub dropped: usize,
}

impl TextCuts {
    fn add(&mut self, s: &kdcp_subs::Spliced) {
        self.cut += s.cut;
        self.dropped += s.dropped;
    }
}
