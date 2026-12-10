//! MPEG transport and program streams: an adapter over `filmcraft-mpegts`.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo, VideoInfo, annexb};
use filmcraft_mpegts as ts;
use ketkino_core::{ByteSource, CodecId, ColourInfo, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::io;
use std::sync::Arc;

const TB: Rational = Rational { num: 1, den: 90_000 };

struct Src(Arc<dyn ByteSource>);

impl ts::ByteSource for Src {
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

pub struct MpegTsDemuxer {
    src: Src,
    file: ts::File,
    info: MediaInfo,
    /// Streams that have packets (stream index → file stream index).
    map: Vec<usize>,
    cursors: Vec<usize>,
    enabled: Vec<bool>,
}

fn map_err(e: ts::Error) -> Error {
    match e {
        ts::Error::Io(e) => Error::Io(e),
        other => Error::Invalid(other.to_string()),
    }
}

impl MpegTsDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let src = Src(src);
        let file = ts::open(&src).map_err(map_err)?;
        let mut streams = Vec::new();
        let mut map = Vec::new();
        for (fi, s) in file.streams.iter().enumerate() {
            if s.units.is_empty() {
                continue;
            }
            if let Some(info) = stream_info(streams.len(), fi, s, &file, &src) {
                streams.push(info);
                map.push(fi);
            }
        }
        let container = if matches!(file.format, ts::Format::Ts { .. }) { ContainerKind::MpegTs } else { ContainerKind::MpegPs };
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        for s in &file.streams {
            if let Some((a, b)) = s.pts_range() {
                lo = lo.min(a);
                hi = hi.max(b);
            }
        }
        let duration = (hi >= lo).then(|| Timestamp::new(hi - lo, TB));
        let cursors = vec![0; streams.len()];
        let info = MediaInfo { container, duration, streams, metadata: Vec::new() };
        let enabled = vec![true; cursors.len()];
        Ok(MpegTsDemuxer { src, file, info, map, cursors, enabled })
    }

    fn unit(&self, s: usize) -> Option<&ts::Unit> {
        if !self.enabled[s] {
            return None;
        }
        self.file.streams[self.map[s]].units.get(self.cursors[s])
    }
}

impl Demuxer for MpegTsDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn select(&mut self, streams: &[usize]) {
        self.enabled = (0..self.cursors.len()).map(|i| streams.contains(&i)).collect();
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let mut best: Option<(usize, i64)> = None;
            for s in 0..self.cursors.len() {
                if let Some(u) = self.unit(s) {
                    let t = u.dts.or(u.pts).unwrap_or(i64::MIN);
                    if best.is_none_or(|(_, b)| t < b) {
                        best = Some((s, t));
                    }
                }
            }
            let Some((s, _)) = best else { return Ok(None) };
            let i = self.cursors[s];
            let u = *self.unit(s).ok_or_else(|| Error::invalid("cursor past the end"))?;
            self.cursors[s] += 1;
            let data = match self.file.read_unit(&self.src, self.map[s], i) {
                Ok(d) => d,
                Err(_) => {
                    // A unit cut off by a damaged file ends this stream; the rest carry on.
                    self.cursors[s] = self.file.streams[self.map[s]].units.len();
                    continue;
                }
            };
            let mut p = Packet::new(s, data);
            p.pts = u.pts.map(|v| Timestamp::new(v, TB));
            p.dts = u.dts.or(u.pts).map(|v| Timestamp::new(v, TB));
            p.keyframe = u.key;
            return Ok(Some(p));
        }
    }

    fn seek(&mut self, stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        if stream >= self.cursors.len() {
            return Err(Error::invalid("no such stream"));
        }
        let target = t.rescale(TB).value;
        // Times are the stream's own (packet pts values), which start wherever the encoder did.
        let want = target;
        let units = &self.file.streams[self.map[stream]].units;
        let hit = units.iter().rposition(|u| u.pts.is_some_and(|p| p <= want) && u.key).unwrap_or(0);
        let from = units[hit].pts.unwrap_or(want);
        self.cursors[stream] = hit;
        for s in 0..self.cursors.len() {
            if s != stream {
                let us = &self.file.streams[self.map[s]].units;
                self.cursors[s] = us.iter().rposition(|u| u.pts.is_some_and(|p| p <= from) && u.key).unwrap_or(0);
            }
        }
        Ok(Timestamp::new(want, TB))
    }
}

fn stream_info(index: usize, fi: usize, s: &ts::Stream, file: &ts::File, src: &Src) -> Option<StreamInfo> {
    let first_unit = |n: usize| (0..s.units.len().min(n)).map(|i| file.read_unit(src, fi, i).map_err(map_err));
    let frames = s.units.len() as i64;
    let rate = s.pts_range().filter(|r| r.1 > r.0 && frames > 1).map_or(Rational::ZERO, |(a, b)| Rational::new((frames - 1) * 90_000, b - a));
    let mut info = StreamInfo {
        index,
        kind: StreamKind::Video,
        codec: CodecId::Unknown(s.codec.name()),
        codec_tag: None,
        time_base: TB,
        duration: None,
        packets: Some(s.units.len() as u64),
        extradata: Vec::new(),
        language: s.language.clone().filter(|l| l != "und"),
        video: None,
        audio: None,
        start_timecode: None,
    };
    match &s.codec {
        ts::Codec::Mpeg2Video | ts::Codec::Mpeg1Video => {
            let seq = first_unit(8).filter_map(|u| u.ok()).find_map(|u| filmcraft_mpeg2v::probe(&u))?;
            info.codec = if seq.mpeg2 { CodecId::Mpeg2Video } else { CodecId::Mpeg1Video };
            let colour = seq.colour.map_or_else(ColourInfo::default, |(p, t, m)| ColourInfo::from_h273(p as u16, t as u16, m as u16, None));
            let (sx, sy) = seq.sar;
            let fps = seq.frame_rate.map_or(rate, |(n, d)| Rational::new(n as i64, d as i64));
            info.video = Some(VideoInfo {
                width: seq.width,
                height: seq.height,
                sar: if sx > 0 && sy > 0 { Rational::new(sx as i64, sy as i64) } else { Rational::new(1, 1) },
                avg_frame_rate: fps,
                colour,
                interlaced_tff: (!seq.progressive_sequence).then_some(true),
                rotation: 0,
            });
        }
        ts::Codec::H264 | ts::Codec::Hevc => {
            let hevc = s.codec == ts::Codec::Hevc;
            let (width, height, sar, colour) = annexb::picture_info(hevc, first_unit(256)).ok()?;
            info.codec = if hevc { CodecId::Hevc } else { CodecId::H264 };
            info.video = Some(VideoInfo { width, height, sar, avg_frame_rate: rate, colour, interlaced_tff: None, rotation: 0 });
        }
        ts::Codec::AacAdts => {
            let h = file.read_unit(src, fi, 0).ok()?;
            if h.len() < 7 {
                return None;
            }
            const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
            let rate = *RATES.get(((h[2] >> 2) & 15) as usize)?;
            let ch = (((h[2] & 1) << 2) | (h[3] >> 6)) as u16;
            info.kind = StreamKind::Audio;
            info.codec = CodecId::Aac;
            info.audio = Some(AudioInfo { sample_rate: rate, channels: if ch == 7 { 8 } else { ch }, bits_per_sample: None, channel_mask: None, ac3: None });
        }
        ts::Codec::Ac3 => {
            let h = ac3_header(&file.read_unit(src, fi, 0).ok()?)?;
            info.kind = StreamKind::Audio;
            info.codec = CodecId::Ac3;
            const CH: [u16; 8] = [2, 1, 2, 3, 3, 4, 4, 5];
            info.audio = Some(AudioInfo {
                sample_rate: h.sample_rate,
                channels: CH[h.acmod as usize & 7] + h.lfeon as u16,
                bits_per_sample: None,
                channel_mask: None,
                ac3: None,
            });
        }
        ts::Codec::MpegAudio => {
            let h = file.read_unit(src, fi, 0).ok()?;
            if h.len() < 4 || h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
                return None;
            }
            let version = (h[1] >> 3) & 3;
            let layer = (h[1] >> 1) & 3;
            let base = *[44100u32, 48000, 32000].get(((h[2] >> 2) & 3) as usize)?;
            let rate = match version {
                3 => base,
                2 => base / 2,
                _ => base / 4,
            };
            info.kind = StreamKind::Audio;
            info.codec = match layer {
                1 => CodecId::Mp3,
                2 => CodecId::Mp2,
                _ => CodecId::Unknown("mp1".into()),
            };
            info.audio =
                Some(AudioInfo { sample_rate: rate, channels: if h[3] >> 6 == 3 { 1 } else { 2 }, bits_per_sample: None, channel_mask: None, ac3: None });
        }
        _ => {
            info.kind = match s.codec.kind() {
                ts::Kind::Audio => StreamKind::Audio,
                ts::Kind::Subtitle => StreamKind::Subtitle,
                _ => StreamKind::Data,
            };
        }
    }
    Some(info)
}

fn ac3_header(frame: &[u8]) -> Option<filmcraft_ac3::Header> {
    filmcraft_ac3::parse_header(frame).ok()
}
