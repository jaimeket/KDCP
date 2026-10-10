//! MP4 / MOV demuxer: an adapter over `filmcraft-isobmff`.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo, VideoInfo};
use filmcraft_isobmff as iso;
use ketkino_core::{
    ByteSource, CodecId, ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, Error, MasteringDisplay, Packet, Rational, Result, StreamKind, Timestamp,
    TransferFunction,
};
use std::io;
use std::sync::Arc;

/// Lets the FilmCraft parser read from our source.
struct Src(Arc<dyn ByteSource>);

impl iso::ByteSource for Src {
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

pub struct Mp4Demuxer {
    src: Src,
    file: iso::Mp4File,
    info: MediaInfo,
    /// Next sample index per track.
    cursor: Vec<usize>,
}

fn map_err(e: iso::Error) -> Error {
    match e {
        iso::Error::Io(e) => Error::Io(e),
        iso::Error::Unsupported(m) => Error::Unsupported(m),
        other => Error::Invalid(other.to_string()),
    }
}

impl Mp4Demuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let file = iso::open(Src(src.clone())).map_err(map_err)?;
        let streams = file.tracks.iter().enumerate().map(|(i, t)| stream_info(i, t, file.timescale)).collect::<Vec<_>>();
        let movie_tb = Rational::new(1, file.timescale as i64);
        let info = MediaInfo {
            container: if file.is_quicktime { ContainerKind::Mov } else { ContainerKind::Mp4 },
            duration: (file.timescale > 0).then(|| Timestamp::new(file.duration as i64, movie_tb)),
            streams,
            metadata: file.metadata.entries.clone(),
        };
        let cursor = vec![0; file.tracks.len()];
        Ok(Mp4Demuxer { src: Src(src), file, info, cursor })
    }

    /// Presentation-shifted decode time of a track's next sample, for interleaving.
    fn next_dts(&self, track: usize) -> Option<Timestamp> {
        let t = &self.file.tracks[track];
        let s = t.samples.get(self.cursor[track])?;
        Some(Timestamp::new(s.dts + t.edit_offset, Rational::new(1, t.timescale.max(1) as i64)))
    }
}

impl Demuxer for Mp4Demuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let mut best: Option<(usize, Timestamp)> = None;
            for i in 0..self.cursor.len() {
                if let Some(t) = self.next_dts(i)
                    && best.is_none_or(|(_, b)| t < b)
                {
                    best = Some((i, t));
                }
            }
            let Some((track, _)) = best else { return Ok(None) };
            let index = self.cursor[track];
            let t = &self.file.tracks[track];
            let s = t.samples[index];
            let tb = Rational::new(1, t.timescale.max(1) as i64);
            let data = match self.file.read_sample(&self.src, track, index) {
                Ok(d) => d,
                // A sample cut off by a damaged file ends that track; others carry on.
                Err(iso::Error::Truncated(_)) => {
                    self.cursor[track] = t.samples.len();
                    continue;
                }
                Err(e) => return Err(map_err(e)),
            };
            self.cursor[track] += 1;
            let mut p = Packet::new(track, data);
            p.dts = Some(Timestamp::new(s.dts + t.edit_offset, tb));
            p.pts = Some(Timestamp::new(s.pts + t.edit_offset, tb));
            p.duration = Some(Timestamp::new(s.duration as i64, tb));
            p.keyframe = s.is_sync;
            return Ok(Some(p));
        }
    }

    fn seek(&mut self, stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let track = self.file.tracks.get(stream).ok_or_else(|| Error::invalid("no such stream"))?;
        let tb = Rational::new(1, track.timescale.max(1) as i64);
        let target = t.rescale(tb);
        let hit = track.sample_at_presentation_time(target.value).unwrap_or(0);
        let start = track.sync_sample_before(hit);
        let start_time = track.samples.get(start).map(|s| Timestamp::new(s.dts + track.edit_offset, tb));
        self.cursor[stream] = start;
        // Other tracks restart at the same moment, at their own random-access points.
        let from = start_time.unwrap_or(target);
        for (i, other) in self.file.tracks.iter().enumerate() {
            if i == stream {
                continue;
            }
            let otb = Rational::new(1, other.timescale.max(1) as i64);
            let k = other.sample_at_presentation_time(from.rescale(otb).value).unwrap_or(0);
            self.cursor[i] = other.sync_sample_before(k);
        }
        Ok(target)
    }
}

fn stream_info(index: usize, t: &iso::Track, movie_timescale: u32) -> StreamInfo {
    let tb = Rational::new(1, t.timescale as i64);
    let codec = t.codec();
    let kind = match t.kind {
        iso::TrackKind::Video => StreamKind::Video,
        iso::TrackKind::Audio => StreamKind::Audio,
        iso::TrackKind::Timecode => StreamKind::Timecode,
        iso::TrackKind::Subtitle => StreamKind::Subtitle,
        iso::TrackKind::Other => StreamKind::Data,
    };
    let tag = t.entries.first().map(|e| e.format.to_string_lossy());
    let video = (kind == StreamKind::Video).then(|| video_info(t)).flatten();
    let audio = (kind == StreamKind::Audio).then(|| audio_info(t)).flatten();
    let start_timecode = match codec {
        Some(iso::CodecConfig::Timecode(c)) => c.start_frame.map(|f| c.format_frame(f)),
        _ => None,
    };
    StreamInfo {
        index,
        kind,
        codec: codec.map(codec_id).unwrap_or_else(|| CodecId::Unknown("unknown".into())),
        codec_tag: tag,
        time_base: tb,
        duration: presented_duration(t, movie_timescale),
        packets: Some(t.samples.len() as u64),
        extradata: codec.map(extradata).unwrap_or_default(),
        language: (t.language != "und" && !t.language.is_empty()).then(|| t.language.clone()),
        video,
        audio,
        start_timecode,
    }
}

/// The track's length as presented: the edit list's non-empty segments when there is one (this is
/// what trims AAC encoder delay), else the media duration.
fn presented_duration(t: &iso::Track, movie_timescale: u32) -> Option<Timestamp> {
    if t.timescale == 0 {
        return None;
    }
    let shown: u64 = t.edits.iter().filter(|e| e.media_time >= 0).map(|e| e.segment_duration).sum();
    if movie_timescale > 0 && shown > 0 {
        return Some(Timestamp::new(shown as i64, Rational::new(1, movie_timescale as i64)));
    }
    Some(Timestamp::new(t.duration as i64, Rational::new(1, t.timescale as i64)))
}

fn codec_id(c: &iso::CodecConfig) -> CodecId {
    use iso::CodecConfig as C;
    match c {
        C::Avc(_) => CodecId::H264,
        C::Hevc(_) => CodecId::Hevc,
        C::Av1(_) => CodecId::Av1,
        C::Vp9(_) => CodecId::Vp9,
        C::ProRes { .. } => CodecId::ProRes,
        C::Jpeg { .. } => CodecId::Mjpeg,
        C::Dnx { .. } => CodecId::Dnxhd,
        C::Apv(_) => CodecId::Apv,
        C::Aac(_) => CodecId::Aac,
        C::Mp3 => CodecId::Mp3,
        C::Pcm(p) => CodecId::Pcm { bits: p.bits as u8, float: p.float, big_endian: p.big_endian, signed: p.signed },
        C::Alac { .. } => CodecId::Alac,
        C::Opus(_) => CodecId::Opus,
        C::Flac(_) => CodecId::Flac,
        C::Ac3 { .. } => CodecId::Ac3,
        C::Eac3 { .. } => CodecId::Eac3,
        C::Timecode(_) => CodecId::Timecode,
        C::Unknown { fourcc, .. } => CodecId::Unknown(fourcc.to_string_lossy()),
    }
}

fn extradata(c: &iso::CodecConfig) -> Vec<u8> {
    use iso::CodecConfig as C;
    match c {
        C::Avc(a) => a.to_bytes(),
        C::Hevc(h) => h.to_bytes(),
        C::Av1(a) => a.to_bytes(),
        C::Vp9(v) => v.to_bytes(),
        C::Aac(a) => a.asc.clone(),
        C::Alac { cookie } => cookie.clone(),
        C::Opus(o) => o.to_bytes(),
        C::Flac(f) => f.metadata_blocks.clone(),
        C::Ac3 { dac3 } => dac3.clone(),
        C::Eac3 { dec3 } => dec3.clone(),
        C::Apv(a) => a.to_bytes(),
        _ => Vec::new(),
    }
}

fn video_info(t: &iso::Track) -> Option<VideoInfo> {
    let v = t.video()?;
    let frames = t.samples.len() as i64;
    let avg_frame_rate = if t.duration > 0 && frames > 0 { Rational::new(frames * t.timescale as i64, t.duration as i64) } else { Rational::ZERO };
    let sar = match v.pixel_aspect {
        Some((h, w)) if h > 0 && w > 0 => Rational::new(h as i64, w as i64),
        _ => Rational::new(1, 1),
    };
    let interlaced_tff = v.field_info.filter(|f| f.fields == 2).map(|f| f.detail != 6 && f.detail != 14);
    let mut colour = v.color.as_ref().map(colour_info).unwrap_or_default();
    colour.mastering = v.mastering_display.map(|m| MasteringDisplay {
        primaries: m.primaries.map(|(x, y)| [x, y]),
        white_point: [m.white_point.0, m.white_point.1],
        max_luminance: m.max_luminance,
        min_luminance: m.min_luminance,
    });
    colour.max_cll = v.content_light;
    Some(VideoInfo { width: v.width as u32, height: v.height as u32, sar, avg_frame_rate, colour, interlaced_tff, rotation: t.display_rotation().unwrap_or(0) })
}

fn audio_info(t: &iso::Track) -> Option<AudioInfo> {
    let a = t.audio()?;
    let (mut rate, mut channels, mut bits) = (a.sample_rate as u32, a.channels as u16, Some(a.sample_size).filter(|&b| b > 0));
    match t.codec() {
        Some(iso::CodecConfig::Aac(c)) => {
            if c.sample_rate > 0 {
                rate = c.sample_rate;
            }
            if c.channels() > 0 {
                channels = c.channels() as u16;
            }
            bits = None;
        }
        Some(iso::CodecConfig::Pcm(p)) => {
            rate = p.sample_rate as u32;
            channels = p.channels as u16;
            bits = Some(p.bits);
        }
        Some(iso::CodecConfig::Flac(f)) if f.sample_rate > 0 => {
            rate = f.sample_rate;
            channels = f.channels as u16;
            bits = Some(f.bits_per_sample as u16);
        }
        Some(_) => bits = None,
        None => {}
    }
    Some(AudioInfo { sample_rate: rate, channels, bits_per_sample: bits })
}

/// ITU-T H.273 code points.
fn colour_info(c: &iso::ColorInfo) -> ColourInfo {
    let (p, t, m, full) = match c {
        iso::ColorInfo::Nclx { primaries, transfer, matrix, full_range } => (*primaries, *transfer, *matrix, Some(*full_range)),
        iso::ColorInfo::Nclc { primaries, transfer, matrix } => (*primaries, *transfer, *matrix, None),
        iso::ColorInfo::Icc { .. } => return ColourInfo::default(),
    };
    ColourInfo {
        primaries: match p {
            1 => ColourPrimaries::Bt709,
            5 => ColourPrimaries::Bt470bg,
            6 => ColourPrimaries::Smpte170m,
            9 => ColourPrimaries::Bt2020,
            11 => ColourPrimaries::DciP3,
            12 => ColourPrimaries::DisplayP3,
            _ => ColourPrimaries::Unspecified,
        },
        transfer: match t {
            1 | 6 | 14 | 15 => TransferFunction::Bt709,
            4 => TransferFunction::Gamma22,
            5 => TransferFunction::Gamma28,
            8 => TransferFunction::Linear,
            13 => TransferFunction::Srgb,
            16 => TransferFunction::Pq,
            18 => TransferFunction::Hlg,
            _ => TransferFunction::Unspecified,
        },
        matrix: match m {
            0 => ColourMatrix::Identity,
            1 => ColourMatrix::Bt709,
            5 | 6 => ColourMatrix::Bt601,
            9 => ColourMatrix::Bt2020Ncl,
            _ => ColourMatrix::Unspecified,
        },
        range: match full {
            Some(true) => ColourRange::Full,
            Some(false) => ColourRange::Limited,
            None => ColourRange::Unspecified,
        },
        mastering: None,
        max_cll: None,
    }
}
