//! MXF demuxer (OP1a, OP-Atom): an adapter over `filmcraft-mxf`.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo, VideoInfo};
use filmcraft_mxf as mxf;
use ketkino_core::{ByteSource, CodecId, ColourInfo, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::io;
use std::sync::Arc;

/// Sample frames per audio packet.
const AUDIO_PACKET_FRAMES: u64 = 4096;

struct Src(Arc<dyn ByteSource>);

impl mxf::ByteSource for Src {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_exact_at(offset, buf).map_err(|e| match e {
            Error::Io(e) => e,
            _ => io::Error::new(io::ErrorKind::UnexpectedEof, "read past end of byte source"),
        })
    }
}

/// Where a track's next packet comes from.
#[derive(Clone, Copy, Default)]
struct Cursor {
    /// Picture: next stored sample. Sound: next sample frame.
    next: u64,
    done: bool,
}

pub struct MxfDemuxer {
    src: Src,
    file: mxf::MxfFile,
    info: MediaInfo,
    cursors: Vec<Cursor>,
    enabled: Vec<bool>,
    /// Which MXF tracks became streams (and under which stream index).
    stream_track: Vec<usize>,
}

fn map_err(e: mxf::Error) -> Error {
    Error::Invalid(e.to_string())
}

fn rational(r: mxf::Rational) -> Rational {
    Rational::new(r.num as i64, r.den as i64)
}

impl MxfDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let src = Src(src);
        let file = mxf::open(&src).map_err(map_err)?;
        let mut streams = Vec::new();
        let mut stream_track = Vec::new();
        for (ti, t) in file.tracks.iter().enumerate() {
            if t.samples.is_empty() && t.chunks.is_empty() {
                continue;
            }
            if let Some(s) = stream_info(streams.len(), t) {
                streams.push(s);
                stream_track.push(ti);
            }
        }
        let mut metadata = Vec::new();
        if let Some(tc) = &file.timecode {
            metadata.push(("timecode".to_string(), tc.format()));
        }
        if let Some(n) = &file.material_package_name {
            metadata.push(("material_package_name".to_string(), n.clone()));
        }
        let duration = streams.iter().filter_map(|s| s.duration).max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let cursors = vec![Cursor::default(); streams.len()];
        let info = MediaInfo { container: ContainerKind::Mxf, duration, streams, metadata };
        let enabled = vec![true; cursors.len()];
        Ok(MxfDemuxer { src, file, info, cursors, enabled, stream_track })
    }

    fn track(&self, stream: usize) -> &mxf::EssenceTrack {
        &self.file.tracks[self.stream_track[stream]]
    }

    /// The time of a stream's next packet, for interleaving.
    fn next_time(&self, stream: usize) -> Option<Timestamp> {
        let c = self.cursors[stream];
        if c.done || !self.enabled[stream] {
            return None;
        }
        let t = self.track(stream);
        let tb = self.info.streams[stream].time_base;
        if t.sound.is_some() {
            (c.next < t.stored_sample_frames()).then(|| Timestamp::new(c.next as i64, tb))
        } else {
            (c.next < t.samples.len() as u64).then(|| Timestamp::new(t.samples[c.next as usize].pts, tb))
        }
    }
}

impl Demuxer for MxfDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn select(&mut self, streams: &[usize]) {
        self.enabled = (0..self.cursors.len()).map(|i| streams.contains(&i)).collect();
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let mut best: Option<(usize, Timestamp)> = None;
            for s in 0..self.cursors.len() {
                if let Some(t) = self.next_time(s)
                    && best.is_none_or(|(_, b)| t < b)
                {
                    best = Some((s, t));
                }
            }
            let Some((s, _)) = best else { return Ok(None) };
            let tb = self.info.streams[s].time_base;
            let track = self.track(s);
            let next = self.cursors[s].next;
            if let Some(sound) = &track.sound {
                // Find the chunk holding `next` and cut a packet from it.
                let Some(chunk) = track.chunks.iter().find(|c| next >= c.first_sample && next < c.first_sample + c.samples).copied() else {
                    self.cursors[s].done = true;
                    continue;
                };
                let fb = sound.frame_bytes() as u64;
                let frames = AUDIO_PACKET_FRAMES.min(chunk.first_sample + chunk.samples - next);
                let mut data = vec![0u8; (frames * fb) as usize];
                let at = chunk.offset + (next - chunk.first_sample) * fb;
                if at + data.len() as u64 > mxf::ByteSource::len(&self.src) || mxf::ByteSource::read_at(&self.src, at, &mut data).is_err() {
                    self.cursors[s].done = true; // a damaged file ends this stream; the others carry on
                    continue;
                }
                self.cursors[s].next += frames;
                let mut p = Packet::new(s, data);
                p.pts = Some(Timestamp::new(next as i64, tb));
                p.dts = p.pts;
                p.duration = Some(Timestamp::new(frames as i64, tb));
                p.keyframe = true;
                return Ok(Some(p));
            }
            let sample = track.samples[next as usize];
            let ti = self.stream_track[s];
            let data = match self.file.read_sample(&self.src, ti, next as usize) {
                Ok(d) => d,
                Err(_) => {
                    self.cursors[s].done = true;
                    continue;
                }
            };
            self.cursors[s].next += 1;
            let mut p = Packet::new(s, data);
            p.pts = Some(Timestamp::new(sample.pts, tb));
            p.dts = Some(Timestamp::new(next as i64, tb));
            p.duration = Some(Timestamp::new(1, tb));
            p.keyframe = sample.key;
            return Ok(Some(p));
        }
    }

    fn seek(&mut self, stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        if stream >= self.cursors.len() {
            return Err(Error::invalid("no such stream"));
        }
        let secs = t.seconds();
        let mut landing = None;
        for s in 0..self.cursors.len() {
            let tb = self.info.streams[s].time_base;
            let target = Timestamp::new((secs / tb.as_f64()).round() as i64, tb);
            let track = self.track(s);
            let pos = if track.sound.is_some() {
                target.value.max(0) as u64
            } else {
                let stored = track.sample_at(target.value).unwrap_or(0);
                track.sync_before(stored) as u64
            };
            if s == stream && track.sound.is_none() {
                landing = track.samples.get(pos as usize).map(|x| Timestamp::new(x.pts, tb));
            }
            self.cursors[s] = Cursor { next: pos, done: false };
        }
        Ok(landing.unwrap_or(t))
    }
}

fn stream_info(index: usize, t: &mxf::EssenceTrack) -> Option<StreamInfo> {
    let tb = Rational::new(t.edit_rate.den as i64, t.edit_rate.num as i64);
    if !t.edit_rate.is_valid() {
        return None;
    }
    if let Some(s) = &t.sound {
        let rate = rational(s.sample_rate);
        let supported = t.sound_format == mxf::SoundFormat::Pcm && s.bits > 0 && s.frame_bytes() as u32 * 8 == s.bits * s.channels;
        let stb = Rational::new(rate.den, rate.num);
        let total = t.stored_sample_frames() as i64;
        return Some(StreamInfo {
            index,
            kind: StreamKind::Audio,
            codec: if supported {
                CodecId::Pcm { bits: s.bits as u8, float: false, big_endian: false, signed: s.bits > 8 }
            } else {
                CodecId::Unknown("aes3".into())
            },
            codec_tag: None,
            time_base: stb,
            duration: Some(Timestamp::new(total, stb)),
            packets: Some((total as u64).div_ceil(AUDIO_PACKET_FRAMES)),
            extradata: Vec::new(),
            language: None,
            video: None,
            audio: Some(AudioInfo {
                sample_rate: rate.num as u32 / rate.den.max(1) as u32,
                channels: s.channels as u16,
                bits_per_sample: Some(s.bits as u16),
                channel_mask: None,
                ac3: None,
            }),
            start_timecode: None,
        });
    }
    let p = t.picture.as_ref()?;
    let codec = match t.codec {
        mxf::Codec::Vc3 => CodecId::Dnxhd,
        mxf::Codec::Avc { .. } => CodecId::H264,
        mxf::Codec::ProRes { .. } => CodecId::ProRes,
        mxf::Codec::Mpeg2 => CodecId::Mpeg2Video,
        mxf::Codec::Jpeg2000 => CodecId::Unknown("jpeg2000".into()),
        _ => CodecId::Unknown("unknown".into()),
    };
    let (num, den) = (p.aspect_ratio.num as i64, p.aspect_ratio.den as i64);
    let (w, h) = (p.frame_width() as i64, p.frame_height() as i64);
    // SAR = DAR / (w / h).
    let sar = if num > 0 && den > 0 && w > 0 && h > 0 { Rational::new(num * h, den * w) } else { Rational::new(1, 1) };
    Some(StreamInfo {
        index,
        kind: StreamKind::Video,
        codec,
        codec_tag: None,
        time_base: tb,
        duration: t.duration.map(|d| Timestamp::new(d, tb)),
        packets: Some(t.samples.len() as u64),
        extradata: Vec::new(),
        language: None,
        video: Some(VideoInfo {
            width: p.frame_width(),
            height: p.frame_height(),
            sar,
            avg_frame_rate: rational(t.edit_rate),
            colour: ColourInfo::default(),
            interlaced_tff: None,
            rotation: 0,
        }),
        audio: None,
        start_timecode: None,
    })
}
