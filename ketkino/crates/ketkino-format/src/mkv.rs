//! Matroska / WebM demuxer: an adapter over `filmcraft-matroska`.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo, VideoInfo};
use filmcraft_matroska as mkv;
use ketkino_core::{ByteSource, CodecId, ColourInfo, ColourRange, Error, MasteringDisplay, Packet, Rational, Result, StreamKind, Timestamp};
use std::io;
use std::sync::Arc;

struct Src(Arc<dyn ByteSource>);

impl mkv::ByteSource for Src {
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

pub struct MkvDemuxer {
    inner: mkv::Demuxer<Src>,
    info: MediaInfo,
    time_bases: Vec<Rational>,
}

fn map_err(e: mkv::Error) -> Error {
    match e {
        mkv::Error::Io(e) => Error::Io(e),
        mkv::Error::Unsupported(m) => Error::Unsupported(m),
        other => Error::Invalid(other.to_string()),
    }
}

impl MkvDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let inner = mkv::Demuxer::new(Src(src)).map_err(map_err)?;
        let file = inner.file();
        let time_bases: Vec<Rational> = file.tracks.iter().map(|t| Rational::new(t.timebase.0 as i64, t.timebase.1 as i64)).collect();
        let streams = file.tracks.iter().enumerate().map(|(i, t)| stream_info(i, t, time_bases[i])).collect();
        let duration = file.duration_ns().map(|ns| Timestamp::new(ns as i64, Rational::new(1, 1_000_000_000)));
        let mut metadata = Vec::new();
        if let Some(t) = &file.info.title {
            metadata.push(("title".to_string(), t.clone()));
        }
        let info = MediaInfo { container: if file.is_webm() { ContainerKind::WebM } else { ContainerKind::Matroska }, duration, streams, metadata };
        Ok(MkvDemuxer { inner, info, time_bases })
    }
}

impl Demuxer for MkvDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let Some(p) = self.inner.next_packet().map_err(map_err)? else { return Ok(None) };
            if p.invisible && !p.keyframe && p.data.is_empty() {
                continue;
            }
            let tb = self.time_bases[p.track];
            let mut out = Packet::new(p.track, p.data);
            out.pts = Some(Timestamp::new(p.pts, tb));
            out.duration = (p.duration > 0).then(|| Timestamp::new(p.duration as i64, tb));
            out.keyframe = p.keyframe;
            return Ok(Some(out));
        }
    }

    fn seek(&mut self, stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let ns = t.rescale(Rational::new(1, 1_000_000_000)).value.max(0);
        self.inner.seek(stream, ns).map_err(map_err)?;
        Ok(t)
    }
}

fn stream_info(index: usize, t: &mkv::Track, tb: Rational) -> StreamInfo {
    use mkv::Codec as C;
    let kind = match t.kind {
        mkv::TrackKind::Video => StreamKind::Video,
        mkv::TrackKind::Audio => StreamKind::Audio,
        mkv::TrackKind::Subtitle => StreamKind::Subtitle,
        _ => StreamKind::Data,
    };
    let (codec, extradata) = match &t.codec {
        C::Avc { avcc } => (CodecId::H264, avcc.clone()),
        C::Hevc { hvcc } => (CodecId::Hevc, hvcc.clone()),
        C::Vp8 => (CodecId::Vp8, Vec::new()),
        C::Vp9 { private } => (CodecId::Vp9, private.clone()),
        C::Av1 { av1c } => (CodecId::Av1, av1c.clone()),
        C::Apv { apvc } => (CodecId::Apv, apvc.clone()),
        C::ProRes { .. } => (CodecId::ProRes, Vec::new()),
        C::Mjpeg => (CodecId::Mjpeg, Vec::new()),
        C::Aac { asc } => (CodecId::Aac, asc.clone()),
        C::Opus { head } => (CodecId::Opus, head.clone()),
        C::Vorbis { headers } => (CodecId::Vorbis, crate::ogg::xiph_lace(headers)),
        C::Flac { private } => (CodecId::Flac, private.clone()),
        C::Pcm { float, big_endian, bits } => (CodecId::Pcm { bits: *bits as u8, float: *float, big_endian: *big_endian, signed: *bits != 8 }, Vec::new()),
        C::Ac3 => (CodecId::Ac3, Vec::new()),
        C::Eac3 => (CodecId::Eac3, Vec::new()),
        C::Mp3 => (CodecId::Mp3, Vec::new()),
        other => (CodecId::Unknown(other.name()), Vec::new()),
    };
    let video = t.video.as_ref().map(|v| {
        let (sx, sy) = v.pixel_aspect();
        let avg = match t.default_duration_ns {
            Some(d) if d > 0 => Rational::new(1_000_000_000, d as i64),
            _ => frame_rate_from_samples(t),
        };
        let colour = v.colour.as_ref().map(colour_info).unwrap_or_default();
        VideoInfo {
            width: v.pixel_width,
            height: v.pixel_height,
            sar: Rational::new(sx as i64, sy as i64),
            avg_frame_rate: avg,
            colour,
            interlaced_tff: match (v.flag_interlaced, v.field_order) {
                (1, Some(6 | 14)) => Some(false),
                (1, _) => Some(true),
                _ => None,
            },
            rotation: v.display_rotation().unwrap_or(0),
        }
    });
    let mut video = video;
    if let (Some(v), Some(c)) = (video.as_mut(), crate::bitstream::sps_colour(&codec, &extradata)) {
        crate::bitstream::merge_colour(&mut v.colour, &c);
    }
    let audio = t.audio.as_ref().map(|a| AudioInfo {
        sample_rate: a.output_sampling_frequency.unwrap_or(a.sampling_frequency) as u32,
        channels: a.channels as u16,
        bits_per_sample: a.bit_depth.map(|b| b as u16),
        channel_mask: None,
        ac3: None,
    });
    StreamInfo {
        index,
        kind,
        codec,
        codec_tag: Some(t.codec_id.clone()),
        time_base: tb,
        duration: None,
        packets: (!t.samples.is_empty()).then_some(t.samples.len() as u64),
        extradata,
        language: (t.language != "und" && !t.language.is_empty()).then(|| t.language.clone()),
        video,
        audio,
        start_timecode: None,
    }
}

/// Frames per second from the first and last sample times, for files without `DefaultDuration`.
fn frame_rate_from_samples(t: &mkv::Track) -> Rational {
    let (Some(first), Some(last)) = (t.samples.iter().map(|s| s.pts).min(), t.samples.iter().map(|s| s.pts).max()) else {
        return Rational::ZERO;
    };
    let n = t.samples.len() as i64;
    if n < 2 || last <= first {
        return Rational::ZERO;
    }
    // (n - 1) intervals over the span, in timebase ticks.
    Rational::new((n - 1) * t.timebase.1 as i64, (last - first) * t.timebase.0 as i64)
}

fn colour_info(c: &mkv::Colour) -> ColourInfo {
    let mut info = ColourInfo::from_h273(
        c.primaries.unwrap_or(2) as u16,
        c.transfer_characteristics.unwrap_or(2) as u16,
        c.matrix_coefficients.unwrap_or(2) as u16,
        match c.range {
            Some(1) => Some(false),
            Some(2) => Some(true),
            _ => None,
        },
    );
    if c.range.is_none() || c.range == Some(0) {
        info.range = ColourRange::Unspecified;
    }
    info.mastering = c.mastering.as_ref().map(|m| MasteringDisplay {
        // Matroska stores R, G, B in cd/m² and xy; the SEI/`mdcv` order is G, B, R in 0.00002 units.
        primaries: [1, 2, 0].map(|i| [(m.primaries[i].0 * 50_000.0).round() as u16, (m.primaries[i].1 * 50_000.0).round() as u16]),
        white_point: [(m.white_point.0 * 50_000.0).round() as u16, (m.white_point.1 * 50_000.0).round() as u16],
        max_luminance: (m.luminance_max * 10_000.0).round() as u32,
        min_luminance: (m.luminance_min * 10_000.0).round() as u32,
    });
    info.max_cll = c.max_cll.zip(c.max_fall).map(|(a, b)| (a as u16, b as u16));
    info
}
