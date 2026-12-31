//! Sound: for every DCP frame, mix the audio of the pieces playing at that frame (decoded,
//! resampled for any speed change, routed through the channel matrix with gain and delay),
//! and write 24-bit PCM into one sound MXF per reel with Bv2.1 MCA labels. Gaps are silent.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, anyhow};
use kdcp_audio::{ChannelMap, Resampler, db_to_gain, pack_24le};
use kdcp_core::Uuid;
use kdcp_media::sign_language::{self, SignLanguageVideo};
use kdcp_media::{MediaSource, StreamSelection};
use kdcp_mxf::mca::{Mca, McaChannel, Soundfield};
use kdcp_mxf::sync::{self, SyncSignal};
use kdcp_mxf::{ContentKey, Essence, SoundInfo, TrackFileWriter, WriterOptions};
use kdcp_project::playlist::{Piece, Playlist};
use kdcp_project::{ContentType, Film};

use crate::{CancelToken, Cancelled, Progress, Stage};

pub(crate) struct SoundReel {
    pub id: Uuid,
    pub file_name: String,
}

/// What the sound pass saw of one piece's audio.
pub(crate) struct SoundStats {
    /// Index into `film.content`.
    pub content: usize,
    /// Seconds of source audio decoded, and how many of them were put out as silence because
    /// they couldn't be decoded (damaged data).
    pub decoded_seconds: f64,
    pub concealed_seconds: f64,
    /// Whether any sample was not zero.
    pub audible: bool,
}

/// The MCA labelling: 7.1DS when sound is mapped to the rear surrounds (ST 428-12 channels 11
/// and 12), otherwise 5.1, with HI and VI-N from 8 channels up.
pub(crate) fn mca_for(film: &Film) -> Mca {
    let field = if film.uses_rear_surrounds() {
        Soundfield::SevenOneDs
    } else {
        Soundfield::FiveOne
    };
    let mut mca = Mca::standard(field, film.audio.channels as usize, &film.audio.language);
    if film.sign_language.is_some()
        && let Some(c) = mca.channels.get_mut(sign_language::CHANNEL)
    {
        *c = Some(McaChannel::Slvs);
    }
    if film.immersive_audio.is_some()
        && let Some(c) = mca.channels.get_mut(sync::CHANNEL)
    {
        *c = Some(McaChannel::FskSync);
    }
    mca
}

/// Fails when content sends sound to `channel` (0-based), which the DCP uses for data (`what`).
pub(crate) fn check_channel_is_free(film: &Film, channel: usize, what: &str) -> anyhow::Result<()> {
    for c in film.content.iter().filter(|c| c.audio.use_audio) {
        let m = &c.audio.mapping;
        if m.outputs() > channel && (0..m.inputs()).any(|i| m.get(i, channel) != 0.0) {
            let n = channel + 1;
            return Err(anyhow!(
                "{}: its sound is mapped to channel {n}, which holds {what}. Take channel {n} out \
                 of its mapping",
                c.path.display()
            ));
        }
    }
    Ok(())
}

/// The shape of an RFC 5646 tag (not whether its parts are registered).
fn is_language_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let word = |p: &str| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric());
    parts
        .next()
        .is_some_and(|p| word(p) && p.len() >= 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
        && parts.all(word)
}

/// Fails when the film's sign language video can't go into this DCP: the settings (ISDCF
/// Document 13) and the whole file are checked, so a make stops here and not halfway. Returns
/// warnings.
pub(crate) fn check_sign_language(film: &Film, frames: u64) -> anyhow::Result<Vec<String>> {
    let Some(sign) = &film.sign_language else {
        return Ok(Vec::new());
    };
    let need = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(anyhow!("sign language video needs {what}"))
        }
    };
    need(
        film.dcp.standard == kdcp_dcp::Standard::Smpte && film.dcp.compat.wild_audio,
        "a SMPTE DCP with MCA labels (dcp.standard=Smpte, dcp.compat.wild_audio=true)",
    )?;
    need(
        film.audio.channels == sign_language::TRACK_CHANNELS,
        "16 sound channels (audio.channels=16); it uses channel 15",
    )?;
    need(
        film.audio.sample_rate == sign_language::SAMPLE_RATE,
        "48 kHz sound (audio.sample_rate=48000)",
    )?;
    need(
        is_language_tag(&sign.language),
        &format!(
            "an RFC 5646 language tag such as ase (American) or bfi (British), not \"{}\"",
            sign.language
        ),
    )?;
    check_channel_is_free(film, sign_language::CHANNEL, "the sign language video")?;
    let video = SignLanguageVideo::open(&sign.path)?;
    let dcp = frames as f64 / film.frame_rate().fps() as f64;
    let seconds = video.seconds();
    let name = sign.path.display();
    Ok(if seconds > dcp + 0.5 {
        vec![format!(
            "{name}: the sign language video lasts {seconds:.1} s and the DCP {dcp:.1} s; its end \
             is cut off"
        )]
    } else if seconds < dcp - 0.5 {
        vec![format!(
            "{name}: the sign language video lasts {seconds:.1} s and the DCP {dcp:.1} s; the rest \
             has none"
        )]
    } else {
        Vec::new()
    })
}

/// Puts the sign language blocks into channel 15, sample by sample.
struct SignChannel {
    video: SignLanguageVideo,
    block: Vec<u8>,
    used: usize,
    /// Bytes left in the channel to the end of the DCP.
    left: usize,
    ended: bool,
}

impl SignChannel {
    /// Overwrites channel 15 of `pcm` (interleaved 24-bit samples).
    fn fill(&mut self, pcm: &mut [u8], channels: usize) -> anyhow::Result<()> {
        for sample in pcm.chunks_exact_mut(channels * 3) {
            if self.used == self.block.len() && !self.ended {
                self.used = 0;
                // A block that the DCP's end cuts can still be decoded when the cut only takes
                // its padding; one that loses data is of no use to a decoder.
                self.block = match self.video.next_block()? {
                    Some(b) if data_len(&b) <= self.left => b,
                    _ => {
                        self.ended = true;
                        Vec::new()
                    }
                };
            }
            let at = sign_language::CHANNEL * 3;
            let bytes = self
                .block
                .get(self.used..self.used + 3)
                .unwrap_or(&[0, 0, 0]);
            sample[at..at + 3].copy_from_slice(bytes);
            self.used = (self.used + 3).min(self.block.len());
            self.left = self.left.saturating_sub(3);
        }
        Ok(())
    }
}

/// Length of a block without its padding.
fn data_len(block: &[u8]) -> usize {
    block.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)
}

/// Fails when content whose audio is used has a stream we can't decode (found at examine), so a
/// make never ends with a silent or missing sound track.
pub(crate) fn check_audio_streams(film: &Film) -> anyhow::Result<()> {
    for c in film.content.iter().filter(|c| c.audio.use_audio) {
        let Some(ex) = &c.examined else { continue };
        if let Some(p) = ex
            .audio
            .get(c.audio.stream)
            .and_then(|a| a.problem.as_ref())
        {
            anyhow::bail!(
                "{}: audio stream {} can't be used: {p}. Turn off its audio, choose another \
                 stream, or convert the file",
                c.path.display(),
                c.audio.stream + 1
            );
        }
    }
    Ok(())
}

/// Damaged audio: below this share concealed (put out as silence) the make just reports it.
const CONCEALED_WARN_FRACTION: f64 = 0.01;

/// Warnings (and the error for a source whose sound is all lost) from the sound pass, and the
/// total seconds concealed.
pub(crate) fn sound_warnings(
    film: &Film,
    stats: &[SoundStats],
) -> anyhow::Result<(Vec<String>, f64)> {
    let mut by_content: Vec<(usize, f64, f64, bool)> = Vec::new();
    for s in stats {
        match by_content.iter_mut().find(|e| e.0 == s.content) {
            Some(e) => {
                e.1 += s.decoded_seconds;
                e.2 += s.concealed_seconds;
                e.3 |= s.audible;
            }
            None => by_content.push((s.content, s.decoded_seconds, s.concealed_seconds, s.audible)),
        }
    }
    let mut warnings = Vec::new();
    let mut total = 0.0;
    for (content, decoded, concealed, audible) in by_content {
        let path = film.content[content].path.display();
        total += concealed;
        if decoded > 0.0 && concealed >= decoded - 1e-3 {
            anyhow::bail!(
                "{path}: none of its sound could be decoded (the data is damaged); the sound \
                 track would be silent"
            );
        }
        if concealed > decoded * CONCEALED_WARN_FRACTION {
            warnings.push(format!(
                "{path}: {concealed:.1} s of its sound ({:.1}%) couldn't be decoded (damaged \
                 data) and is silent in the DCP",
                100.0 * concealed / decoded
            ));
        } else if !audible && decoded > 0.0 {
            warnings.push(format!("{path}: its sound is digital silence"));
        }
    }
    Ok((warnings, total))
}

pub(crate) fn write_sound(
    film: &Film,
    playlist: &Playlist,
    reels: &[Range<u64>],
    dir: &Path,
    key: Option<ContentKey>,
    cancel: &CancelToken,
    progress: &dyn Fn(Progress),
) -> anyhow::Result<(Vec<SoundReel>, Vec<SoundStats>)> {
    let fps = playlist.frame_rate;
    let rate = film.audio.sample_rate;
    let spf = fps
        .samples_per_frame(rate)
        .ok_or_else(|| anyhow!("{rate} Hz doesn't divide into {} fps frames", fps.fps()))?
        as usize;
    let channels = film.audio.channels as usize;
    let mut sign = match &film.sign_language {
        Some(s) => Some(SignChannel {
            video: SignLanguageVideo::open(&s.path)?,
            block: Vec::new(),
            used: 0,
            left: playlist.length as usize * spf * 3,
            ended: false,
        }),
        None => None,
    };
    let mca = mca_for(film);
    // Interop has no MCA labels (they are a Bv2.1 / SMPTE feature).
    let interop = film.dcp.standard == kdcp_dcp::Standard::Interop;
    // With the wild-audio switch off, SMPTE sound carries a 5.1 layout label instead.
    let labelled = !interop && film.dcp.compat.wild_audio;
    let layout_51 = !interop && !film.dcp.compat.wild_audio;
    let mut mixer = Mixer::new(film, playlist);
    let mut out = Vec::new();
    for reel in reels {
        let id = Uuid::new_v4();
        let file_name = format!("pcm_{id}.mxf");
        let mut w = TrackFileWriter::create(
            &dir.join(&file_name),
            Essence::Sound(SoundInfo {
                edit_rate: fps,
                sample_rate: rate,
                channels: channels as u32,
                channel_assignment: layout_51.then_some(kdcp_mxf::ul::CHANNELS_51),
                mca: labelled.then(|| mca.clone().into()),
            }),
            WriterOptions {
                asset_id: id,
                key: key.clone(),
                interop,
                ..WriterOptions::default()
            },
        )?;
        // Counted from this file's first frame and carrying its id.
        let mut sync = match film.immersive_audio {
            Some(_) => Some(
                SyncSignal::new(id, fps, rate)
                    .ok_or_else(|| anyhow!("no sync signal at {} fps, {rate} Hz", fps.fps()))?,
            ),
            None => None,
        };
        for f in reel.clone() {
            if cancel.is_cancelled() {
                return Err(Cancelled.into());
            }
            let mut pcm = pack_24le(&mixer.frame(f, spf)?);
            if let Some(s) = &mut sign {
                s.fill(&mut pcm, channels)?;
            }
            if let Some(s) = &mut sync {
                s.fill(&mut pcm, channels);
            }
            w.write_frame(&pcm)?;
            if f % 24 == 0 || f + 1 == playlist.length {
                progress(Progress {
                    stage: Stage::Audio,
                    done: f + 1,
                    total: playlist.length,
                    fps: None,
                });
            }
        }
        w.finish()?;
        out.push(SoundReel { id, file_name });
    }
    Ok((out, mixer.finish()))
}

/// Mixes the sound of everything that plays, frame by frame in order.
pub(crate) struct Mixer<'a> {
    film: &'a Film,
    playlist: &'a Playlist,
    streams: HashMap<usize, AudioStream>,
    stats: Vec<SoundStats>,
}

impl<'a> Mixer<'a> {
    pub fn new(film: &'a Film, playlist: &'a Playlist) -> Self {
        Mixer {
            film,
            playlist,
            streams: HashMap::new(),
            stats: Vec::new(),
        }
    }

    /// The next `samples` samples, which belong to frame `f`, interleaved in the DCP channel
    /// layout (`film.audio.channels`).
    pub fn frame(&mut self, f: u64, samples: usize) -> anyhow::Result<Vec<f32>> {
        let channels = self.film.audio.channels as usize;
        let mut block = vec![0f32; samples * channels];
        for (pi, p) in self.playlist.pieces.iter().enumerate() {
            if !p.has_audio || !p.range().contains(&f) {
                continue;
            }
            let stream = match self.streams.entry(pi) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(AudioStream::open(
                    self.film,
                    p,
                    self.film.audio.sample_rate,
                    channels,
                )?),
            };
            stream.mix_into(&mut block)?;
            if f + 1 == p.end()
                && let Some(s) = self.streams.remove(&pi)
            {
                self.stats.push(s.stats());
            }
        }
        Ok(block)
    }

    pub fn finish(mut self) -> Vec<SoundStats> {
        self.stats
            .extend(self.streams.into_values().map(|s| s.stats()));
        self.stats
    }
}

/// One piece's audio, delivered as DCP-rate samples in the DCP channel layout.
struct AudioStream {
    src: Box<dyn MediaSource>,
    resampler: Resampler,
    mapping: ChannelMap,
    gain: f32,
    in_channels: usize,
    out_channels: usize,
    /// Mapped output samples (interleaved) not used yet.
    pending: VecDeque<f32>,
    /// Output samples still to drop (negative delay).
    skip: usize,
    eof: bool,
    content: usize,
    in_rate: u32,
    /// Source samples (per channel) decoded so far.
    decoded: u64,
    audible: bool,
}

impl AudioStream {
    fn open(film: &Film, piece: &Piece, rate: u32, out_channels: usize) -> anyhow::Result<Self> {
        let c = &film.content[piece.content];
        let ex = c.examined.as_ref().context("content not examined")?;
        let a = ex
            .audio
            .get(c.audio.stream)
            .context("audio stream missing")?;
        let mut src = kdcp_media::open_movie(
            &c.path,
            StreamSelection {
                video: false,
                audio: Some(c.audio.stream),
            },
        )
        .with_context(|| format!("{}", c.path.display()))?;
        // Trims are content frames for video content, DCP frames for audio-only content.
        let trim_seconds = match (&ex.video, piece.kind) {
            (Some(v), ContentType::Movie) if piece.has_video => {
                piece.trim_start as f64 / v.frame_rate.to_f64()
            }
            _ => piece.trim_start as f64 / film.edit_rate().to_f64(),
        };
        if trim_seconds > 0.0 {
            src.seek(trim_seconds)?;
        }
        // A speed change plays the content's audio faster or slower: resample to
        // rate / speed_up and treat the result as `rate`.
        let target = (rate as f64 / piece.frc.speed_up).round() as u32;
        let in_channels = a.channels as usize;
        let mapping = if c.audio.mapping.inputs() == in_channels
            && c.audio.mapping.outputs() == out_channels
        {
            c.audio.mapping.clone()
        } else {
            ChannelMap::for_layout(in_channels, a.channel_mask, out_channels)
        };
        let delay = (c.audio.delay_ms as i64 * rate as i64 / 1000) as isize;
        let mut pending = VecDeque::new();
        if delay > 0 {
            pending.extend(std::iter::repeat_n(0.0, delay as usize * out_channels));
        }
        Ok(AudioStream {
            src,
            resampler: Resampler::new(a.sample_rate, target, in_channels)?,
            mapping,
            gain: db_to_gain(c.audio.gain_db),
            in_channels,
            out_channels,
            pending,
            skip: if delay < 0 { (-delay) as usize } else { 0 },
            eof: false,
            content: piece.content,
            in_rate: a.sample_rate,
            decoded: 0,
            audible: false,
        })
    }

    fn stats(&self) -> SoundStats {
        let rate = self.in_rate.max(1) as f64;
        SoundStats {
            content: self.content,
            decoded_seconds: self.decoded as f64 / rate,
            concealed_seconds: self.src.concealed_audio_samples() as f64 / rate,
            audible: self.audible,
        }
    }

    /// Adds the next `block.len() / out_channels` samples into `block` (silence after the end).
    fn mix_into(&mut self, block: &mut [f32]) -> anyhow::Result<()> {
        while self.pending.len() < block.len() && !self.eof {
            let resampled = match self.src.next_audio()? {
                Some(b) if b.channels as usize == self.in_channels => {
                    self.decoded += (b.samples.len() / self.in_channels.max(1)) as u64;
                    self.audible |= b.samples.iter().any(|&s| s != 0.0);
                    self.resampler.push(&b.samples)?
                }
                Some(b) => {
                    return Err(anyhow!(
                        "audio stream changed from {} to {} channels",
                        self.in_channels,
                        b.channels
                    ));
                }
                None => {
                    self.eof = true;
                    self.resampler.flush()?
                }
            };
            let mapped = self.mapping.apply(&resampled, self.gain)?;
            let drop = (self.skip * self.out_channels).min(mapped.len());
            self.skip -= drop / self.out_channels;
            self.pending.extend(&mapped[drop..]);
        }
        let n = block.len().min(self.pending.len());
        for (b, s) in block.iter_mut().zip(self.pending.drain(..n)) {
            *b += s;
        }
        Ok(())
    }
}
