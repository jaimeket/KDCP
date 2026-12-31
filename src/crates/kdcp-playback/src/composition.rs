//! A composition opened for playback: its reels' track files, content keys, subtitles and
//! the frame-to-reel mapping.

use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

use kdcp_core::Uuid;
use kdcp_dcp::Standard;
use kdcp_dcp::cpl::Cpl;
use kdcp_dcp::reader::Dcp;
use kdcp_kdm::KdmKey;
use kdcp_media::sign_language;
use kdcp_mxf::{Descriptor, TrackFile};
use kdcp_subs::Subtitles;

use crate::{Error, Result};

struct Reel {
    /// First composition frame of this reel.
    start: u64,
    len: u64,
    entry_point: u64,
    picture: Mutex<TrackFile>,
    picture_key_id: Option<Uuid>,
    sound: Option<(Mutex<TrackFile>, u64, Option<Uuid>)>,
}

/// Summary of one CPL for the picker.
#[derive(Clone, Debug)]
pub struct CplInfo {
    pub id: Uuid,
    pub title: String,
    pub kind: String,
    pub frames: u64,
    pub reels: usize,
    pub encrypted: bool,
    pub signed: bool,
    /// `(key type, key id)` of every key the composition needs.
    pub key_ids: Vec<(String, Uuid)>,
}

pub fn list_cpls(dcp: &Dcp) -> Vec<CplInfo> {
    dcp.cpls
        .iter()
        .map(|c| {
            let mut ids: Vec<(String, Uuid)> = Vec::new();
            for r in &c.cpl.reels {
                if let Some(id) = r.picture.as_ref().and_then(|p| p.asset.key_id) {
                    ids.push(("MDIK".into(), id));
                }
                if let Some(id) = r.sound.as_ref().and_then(|s| s.key_id) {
                    ids.push(("MDAK".into(), id));
                }
                if let Some(id) = r.subtitle.as_ref().and_then(|s| s.key_id) {
                    ids.push(("MDSK".into(), id));
                }
                if let Some(id) = r.immersive.as_ref().and_then(|s| s.key_id) {
                    ids.push(("MDEK".into(), id));
                }
            }
            ids.sort();
            ids.dedup();
            CplInfo {
                id: c.cpl.id,
                title: c.cpl.content_title.clone(),
                kind: c.cpl.content_kind.as_str().to_string(),
                frames: c.cpl.duration(),
                reels: c.cpl.reels.len(),
                encrypted: !ids.is_empty(),
                signed: c.signed,
                key_ids: ids,
            }
        })
        .collect()
}

/// One reel's subtitle track.
struct SubtitleAsset {
    /// First composition frame of the reel.
    start: u64,
    path: std::path::PathBuf,
    key_id: Option<Uuid>,
    entry_point: u64,
    len: u64,
}

pub struct Composition {
    pub cpl: Cpl,
    pub standard: Standard,
    pub fps: u32,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    sign_language: Option<String>,
    reels: Vec<Reel>,
    keys: RwLock<HashMap<Uuid, [u8; 16]>>,
    /// Subtitles in composition seconds, loaded lazily once keys are available.
    subtitles: Mutex<Option<Subtitles>>,
    subtitle_assets: Vec<SubtitleAsset>,
    /// Subtitle files the user loaded on top of the DCP (times from the composition start).
    external: Mutex<Vec<Subtitles>>,
}

impl Composition {
    /// Opens the CPL at `index` of `dcp`. Encrypted track files open fine; reading their
    /// frames needs keys ([`add_keys`](Self::add_keys)).
    pub fn open(dcp: &Dcp, index: usize) -> Result<Composition> {
        let cpl = dcp
            .cpls
            .get(index)
            .ok_or_else(|| Error::Open(format!("no CPL {index}")))?
            .cpl
            .clone();
        let path_of = |id: Uuid| {
            dcp.assets
                .get(&id)
                .cloned()
                .ok_or_else(|| Error::Open(format!("asset {id} is not in the ASSETMAP")))
        };
        let (mut reels, mut subtitle_assets) = (Vec::new(), Vec::new());
        let mut start = 0;
        let (mut width, mut height, mut sample_rate, mut channels) = (0, 0, 48_000, 0);
        let mut fps = 24;
        let mut labelled = false;
        for r in &cpl.reels {
            let Some(p) = &r.picture else {
                return Err(Error::Open(
                    "a reel has no picture (sound-only compositions are not supported)".into(),
                ));
            };
            fps = p.frame_rate.0.max(1);
            let picture = TrackFile::open(&path_of(p.asset.id)?)
                .map_err(|e| Error::Open(format!("picture {}: {e}", p.asset.id)))?;
            if let Descriptor::Picture {
                width: w,
                height: h,
                ..
            } = picture.descriptor()
            {
                (width, height) = (*w, *h);
            }
            let len = p.asset.duration;
            let sound = match &r.sound {
                Some(s) => {
                    let tf = TrackFile::open(&path_of(s.id)?)
                        .map_err(|e| Error::Open(format!("sound {}: {e}", s.id)))?;
                    if let Descriptor::Sound {
                        sample_rate: sr,
                        channels: ch,
                        ..
                    } = tf.descriptor()
                    {
                        (sample_rate, channels) = (*sr, *ch);
                    }
                    labelled |= tf.mca().is_some_and(|m| {
                        m.channels.iter().any(|(_, l, _)| {
                            l.dictionary_id == kdcp_mxf::mca::McaChannel::Slvs.dictionary_id()
                        })
                    });
                    Some((Mutex::new(tf), s.entry_point, s.key_id))
                }
                None => None,
            };
            if let Some(s) = &r.subtitle {
                subtitle_assets.push(SubtitleAsset {
                    start,
                    path: path_of(s.id)?,
                    key_id: s.key_id,
                    entry_point: s.entry_point,
                    len: s.duration,
                });
            }
            reels.push(Reel {
                start,
                len,
                entry_point: p.asset.entry_point,
                picture: Mutex::new(picture),
                picture_key_id: p.asset.key_id,
                sound,
            });
            start += len;
        }
        let sign_language = cpl
            .metadata
            .as_ref()
            .and_then(|m| m.sign_language.clone())
            .or(labelled.then(|| "und".into()))
            .filter(|_| channels as usize > sign_language::CHANNEL);
        Ok(Composition {
            sign_language,
            standard: dcp.standard,
            fps,
            frames: start,
            width,
            height,
            sample_rate,
            channels,
            reels,
            cpl,
            keys: RwLock::new(HashMap::new()),
            subtitles: Mutex::new(None),
            subtitle_assets,
            external: Mutex::new(Vec::new()),
        })
    }

    pub fn has_sound(&self) -> bool {
        self.reels.iter().any(|r| r.sound.is_some())
    }

    /// Reel boundaries as composition frame numbers (start of each reel after the first).
    pub fn reel_starts(&self) -> Vec<u64> {
        self.reels.iter().map(|r| r.start).collect()
    }

    pub fn add_keys(&self, keys: &[KdmKey]) {
        let mut map = self.keys.write().unwrap_or_else(|e| e.into_inner());
        for k in keys {
            map.insert(k.key_id, k.key);
        }
        *self.subtitles.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn key(&self, id: Option<Uuid>) -> Result<Option<[u8; 16]>> {
        match id {
            None => Ok(None),
            Some(id) => self
                .keys
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .copied()
                .map(Some)
                .ok_or(Error::NeedsKey(id)),
        }
    }

    pub fn has_key(&self, id: Uuid) -> bool {
        let keys = self.keys.read().unwrap_or_else(|e| e.into_inner());
        keys.contains_key(&id)
    }

    /// Key ids still missing for picture and sound.
    pub fn missing_keys(&self) -> Vec<Uuid> {
        let have = self.keys.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<Uuid> = self
            .reels
            .iter()
            .flat_map(|r| [r.picture_key_id, r.sound.as_ref().and_then(|s| s.2)])
            .flatten()
            .filter(|id| !have.contains_key(id))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn locate(&self, frame: u64) -> Result<&Reel> {
        self.reels
            .iter()
            .find(|r| frame >= r.start && frame < r.start + r.len)
            .ok_or(Error::OutOfRange(frame))
    }

    /// The decrypted JPEG2000 codestream of composition frame `frame`.
    pub fn picture_frame(&self, frame: u64) -> Result<Vec<u8>> {
        let reel = self.locate(frame)?;
        let key = self.key(reel.picture_key_id)?;
        let mut tf = reel.picture.lock().unwrap_or_else(|e| e.into_inner());
        tf.read_frame(reel.entry_point + frame - reel.start, key.as_ref())
            .map_err(|e| Error::Read(frame, e.to_string()))
    }

    /// One frame of sound as stored: 24-bit little-endian samples, interleaved.
    fn sound_bytes(&self, frame: u64) -> Result<Option<Vec<u8>>> {
        let reel = self.locate(frame)?;
        let Some((tf, entry, key_id)) = &reel.sound else {
            return Ok(None);
        };
        let key = self.key(*key_id)?;
        tf.lock()
            .unwrap_or_else(|e| e.into_inner())
            .read_frame(entry + frame - reel.start, key.as_ref())
            .map(Some)
            .map_err(|e| Error::Read(frame, e.to_string()))
    }

    /// One frame of sound as f32 samples, interleaved, `channels` per sample frame.
    /// `None` when the reel has no sound. Sign language video isn't sound: its channel is silent
    /// here (see [`data_channel`](Self::data_channel)).
    pub fn sound_frame(&self, frame: u64) -> Result<Option<Vec<f32>>> {
        let Some(bytes) = self.sound_bytes(frame)? else {
            return Ok(None);
        };
        let mut samples: Vec<f32> = bytes
            .as_chunks::<3>()
            .0
            .iter()
            .map(|b| {
                // 24-bit little endian, sign-extended.
                let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                v as f32 / 8_388_608.0
            })
            .collect();
        if self.sign_language.is_some() {
            for s in samples.chunks_exact_mut(self.channels as usize) {
                s[sign_language::CHANNEL] = 0.0;
            }
        }
        Ok(Some(samples))
    }

    /// The raw bytes of sound channel `channel` (0-based) in one frame.
    pub fn data_channel(&self, frame: u64, channel: usize) -> Result<Vec<u8>> {
        let n = self.channels as usize;
        let bytes = self.sound_bytes(frame)?.unwrap_or_default();
        Ok(bytes
            .chunks_exact(3 * n.max(1))
            .filter_map(|s| s.get(3 * channel..3 * channel + 3))
            .flatten()
            .copied()
            .collect())
    }

    /// The language tag of the sign language video in channel 15, if the composition has one
    /// (`und` when only the sound file's labels say so).
    pub fn sign_language(&self) -> Option<&str> {
        self.sign_language.as_deref()
    }

    /// The composition's subtitles, in composition seconds (empty if none or the keys are
    /// missing).
    pub fn subtitles(&self) -> Subtitles {
        let mut cached = self.subtitles.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = &*cached {
            return s.clone();
        }
        let mut all = Subtitles::default();
        for SubtitleAsset {
            start,
            path,
            key_id,
            entry_point,
            len,
        } in &self.subtitle_assets
        {
            let Ok(key) = self.key(*key_id) else {
                return Subtitles::default();
            };
            // Interop subtitles are plain XML files; SMPTE ones are timed-text MXFs.
            let xml = if path.extension().is_some_and(|e| e == "xml") {
                let Ok(xml) = std::fs::read_to_string(path) else {
                    continue;
                };
                xml
            } else {
                let Ok(mut tf) = TrackFile::open(path) else {
                    continue;
                };
                let Ok(xml) = tf.timed_text_xml(key.as_ref()) else {
                    continue;
                };
                xml
            };
            let Ok(subs) = Subtitles::parse_dcp_xml(&xml) else {
                continue;
            };
            let seconds = |frames: u64| frames as f64 / self.fps as f64;
            all.language = all.language.or(subs.language.clone());
            all.entries.extend(
                subs.shifted(-seconds(*entry_point), seconds(*len))
                    .shifted(seconds(*start), f64::MAX)
                    .entries,
            );
        }
        for ext in self
            .external
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            all.language = all.language.or(ext.language.clone());
            all.entries.extend(ext.entries.iter().cloned());
        }
        let all = all.normalised();
        *cached = Some(all.clone());
        all
    }

    /// Shows `subs` (SRT, ASS or DCP XML, times from the composition start) in addition to the
    /// DCP's own subtitles. Call [`Playback::keys_changed`](crate::Playback::keys_changed)
    /// afterwards to refresh a running player.
    pub fn add_external_subtitles(&self, subs: Subtitles) {
        self.external
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(subs);
        *self.subtitles.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Removes every externally loaded subtitle file; returns how many there were.
    pub fn clear_external_subtitles(&self) -> usize {
        let n = {
            let mut e = self.external.lock().unwrap_or_else(|e| e.into_inner());
            let n = e.len();
            e.clear();
            n
        };
        *self.subtitles.lock().unwrap_or_else(|e| e.into_inner()) = None;
        n
    }

    /// Peak level (linear, 0…1) of each sound channel in composition frame `frame`; `None`
    /// without sound or when the frame can't be read.
    pub fn sound_levels(&self, frame: u64) -> Option<Vec<f32>> {
        let samples = self.sound_frame(frame).ok()??;
        let n = self.channels.max(1) as usize;
        let mut peaks = vec![0f32; n];
        for chunk in samples.chunks_exact(n) {
            for (p, v) in peaks.iter_mut().zip(chunk) {
                *p = p.max(v.abs());
            }
        }
        Some(peaks)
    }
}
