//! Sound: for every DCP frame, mix the audio of the pieces playing at that frame (decoded,
//! resampled for any speed change, routed through the channel matrix with gain and delay),
//! and write 24-bit PCM into one sound MXF per reel with Bv2.1 MCA labels. Gaps are silent.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, anyhow};
use kdcp_audio::{ChannelMap, Resampler, db_to_gain, pack_24le};
use kdcp_core::Uuid;
use kdcp_media::{MediaSource, StreamSelection};
use kdcp_mxf::mca::{Mca, Soundfield};
use kdcp_mxf::{ContentKey, Essence, SoundInfo, TrackFileWriter, WriterOptions};
use kdcp_project::playlist::{Piece, Playlist};
use kdcp_project::{ContentType, Film};

use crate::{CancelToken, Cancelled, Progress, Stage};

pub(crate) struct SoundReel {
    pub id: Uuid,
    pub file_name: String,
}

/// The MCA labelling for the film's channel count (5.1 for up to 8 channels, else 7.1DS).
pub(crate) fn mca_for(film: &Film) -> Mca {
    let n = film.audio.channels as usize;
    let field = if n <= 8 {
        Soundfield::FiveOne
    } else {
        Soundfield::SevenOneDs
    };
    Mca::standard(field, n, &film.audio.language)
}

pub(crate) fn write_sound(
    film: &Film,
    playlist: &Playlist,
    reels: &[Range<u64>],
    dir: &Path,
    key: Option<ContentKey>,
    cancel: &CancelToken,
    progress: &dyn Fn(Progress),
) -> anyhow::Result<Vec<SoundReel>> {
    let fps = playlist.frame_rate;
    let rate = film.audio.sample_rate;
    let spf = fps
        .samples_per_frame(rate)
        .ok_or_else(|| anyhow!("{rate} Hz doesn't divide into {} fps frames", fps.fps()))?
        as usize;
    let channels = film.audio.channels as usize;
    let mca = mca_for(film);
    // Interop has no MCA labels (they are a Bv2.1 / SMPTE feature).
    let interop = film.dcp.standard == kdcp_dcp::Standard::Interop;
    // With the wild-audio switch off, SMPTE sound carries a 5.1 layout label instead.
    let labelled = !interop && film.dcp.compat.wild_audio;
    let layout_51 = !interop && !film.dcp.compat.wild_audio;
    let mut streams: HashMap<usize, AudioStream> = HashMap::new();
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
                mca: labelled.then(|| mca.clone()),
            }),
            WriterOptions {
                asset_id: id,
                key: key.clone(),
                interop,
                ..WriterOptions::default()
            },
        )?;
        for f in reel.clone() {
            if cancel.is_cancelled() {
                return Err(Cancelled.into());
            }
            let mut block = vec![0f32; spf * channels];
            for (pi, p) in playlist.pieces.iter().enumerate() {
                if !p.has_audio || !p.range().contains(&f) {
                    continue;
                }
                let stream = match streams.entry(pi) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(AudioStream::open(film, p, rate, channels)?)
                    }
                };
                stream.mix_into(&mut block)?;
                if f + 1 == p.end() {
                    streams.remove(&pi);
                }
            }
            w.write_frame(&pack_24le(&block))?;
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
    Ok(out)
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
            _ => piece.trim_start as f64 / film.frame_rate().fps() as f64,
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
            ChannelMap::default_for(in_channels, out_channels)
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
        })
    }

    /// Adds the next `block.len() / out_channels` samples into `block` (silence after the end).
    fn mix_into(&mut self, block: &mut [f32]) -> anyhow::Result<()> {
        while self.pending.len() < block.len() && !self.eof {
            let resampled = match self.src.next_audio()? {
                Some(b) if b.channels as usize == self.in_channels => {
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
