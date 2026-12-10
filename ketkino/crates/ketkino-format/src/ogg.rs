//! Ogg files with Opus, Vorbis or FLAC audio: an adapter over `filmcraft-ogg`.
//!
//! Vorbis and FLAC extradata is the header packets laced Xiph-style (count - 1, then the lengths of
//! all but the last, then the packets), as Matroska stores Vorbis.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo};
use filmcraft_ogg as ogg;
use ketkino_core::{ByteSource, CodecId, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::io;
use std::sync::Arc;

struct Src(Arc<dyn ByteSource>);

impl ogg::ByteSource for Src {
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

/// Xiph lacing of header packets.
pub fn xiph_lace(packets: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![packets.len().saturating_sub(1) as u8];
    for p in &packets[..packets.len().saturating_sub(1)] {
        let mut n = p.len();
        while n >= 255 {
            out.push(255);
            n -= 255;
        }
        out.push(n as u8);
    }
    packets.iter().for_each(|p| out.extend_from_slice(p));
    out
}

pub struct OggDemuxer {
    src: Src,
    file: ogg::OggFile,
    info: MediaInfo,
    /// Per stream: (ogg stream index, start of each packet in the stream's time base).
    map: Vec<(usize, Vec<i64>)>,
    cursors: Vec<usize>,
    enabled: Vec<bool>,
}

fn map_err(e: ogg::Error) -> Error {
    match e {
        ogg::Error::Io(e) => Error::Io(e),
        other => Error::Invalid(other.to_string()),
    }
}

impl OggDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let src = Src(src);
        let file = ogg::open(&src).map_err(map_err)?;
        let mut streams = Vec::new();
        let mut map = Vec::new();
        for (oi, s) in file.streams.iter().enumerate() {
            let Some((info, starts)) = stream_info(streams.len(), s) else { continue };
            streams.push(info);
            map.push((oi, starts));
        }
        if streams.is_empty() {
            return Err(Error::unsupported("Ogg file without Opus, Vorbis or FLAC audio"));
        }
        let duration = streams.iter().filter_map(|s| s.duration).fold(None::<Timestamp>, |a, d| match a {
            Some(x) if x.partial_cmp(&d).is_some_and(|o| o.is_ge()) => Some(x),
            _ => Some(d),
        });
        let cursors = vec![0; streams.len()];
        let info = MediaInfo { container: ContainerKind::Ogg, duration, streams, metadata: Vec::new() };
        let enabled = vec![true; cursors.len()];
        Ok(OggDemuxer { src, file, info, map, cursors, enabled })
    }
}

fn stream_info(index: usize, s: &ogg::Stream) -> Option<(StreamInfo, Vec<i64>)> {
    let first = s.headers.first()?;
    let (codec, rate, channels, tb_rate, bits, duration, starts, extradata) = match s.codec {
        ogg::Codec::Opus => {
            let head = filmcraft_opus::OpusHead::parse(first).ok()?;
            let t = ogg::OpusTiming::of(s, head.pre_skip as u32);
            (CodecId::Opus, 48000u32, head.channels as u16, 48000u32, None, t.total, t.starts, first.clone())
        }
        ogg::Codec::Vorbis => {
            let v = ogg::VorbisInfo::parse(first)?;
            if s.headers.len() < 3 {
                return None;
            }
            let end = s.last_granule.unwrap_or(0).max(0);
            // Packet start positions: known at page ends; spread evenly over the packets in between.
            let mut starts = vec![0i64; s.packets.len()];
            let (mut last_idx, mut last_g) = (0usize, 0i64);
            for (i, p) in s.packets.iter().enumerate() {
                if let Some(g) = p.granule {
                    for (k, st) in starts.iter_mut().enumerate().take(i + 1).skip(last_idx) {
                        *st = last_g + (g - last_g) * (k - last_idx) as i64 / (i + 1 - last_idx) as i64;
                    }
                    last_idx = i + 1;
                    last_g = g;
                }
            }
            for st in starts.iter_mut().skip(last_idx) {
                *st = last_g;
            }
            (CodecId::Vorbis, v.sample_rate, v.channels as u16, v.sample_rate, None, end, starts, xiph_lace(&s.headers))
        }
        ogg::Codec::Flac => {
            // 0x7F "FLAC" major minor headers(2) "fLaC" then STREAMINFO.
            let si = first.get(13..)?;
            if first.len() < 51 || si.len() < 38 {
                return None;
            }
            let sr = u32::from_be_bytes([si[14], si[15], si[16], si[17]]) >> 12;
            let ch = ((si[16] >> 1) & 7) + 1;
            let bps = (((si[16] & 1) << 4) | (si[17] >> 4)) + 1;
            let total = u64::from_be_bytes([0, 0, 0, si[17] & 15, si[18], si[19], si[20], si[21]]) as i64;
            let end = if total > 0 { total } else { s.last_granule.unwrap_or(0).max(0) };
            let starts = s.packets.iter().map(|p| p.granule.unwrap_or(0)).collect();
            let mut blocks = b"fLaC".to_vec();
            blocks.extend_from_slice(&first[13..]);
            s.headers[1..].iter().for_each(|h| blocks.extend_from_slice(h));
            (CodecId::Flac, sr, ch as u16, sr, Some(bps as u16), end, starts, blocks)
        }
        _ => return None,
    };
    if rate == 0 {
        return None;
    }
    let tb = Rational::new(1, tb_rate as i64);
    Some((
        StreamInfo {
            index,
            kind: StreamKind::Audio,
            codec,
            codec_tag: None,
            time_base: tb,
            duration: Some(Timestamp::new(duration, tb)),
            packets: Some(s.packets.len() as u64),
            extradata,
            language: None,
            video: None,
            audio: Some(AudioInfo { sample_rate: rate, channels, bits_per_sample: bits, channel_mask: None, ac3: None }),
            start_timecode: None,
        },
        starts,
    ))
}

impl Demuxer for OggDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn select(&mut self, streams: &[usize]) {
        self.enabled = (0..self.cursors.len()).map(|i| streams.contains(&i)).collect();
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        // The stream whose next packet completes on the earliest page.
        let mut best: Option<(usize, u32)> = None;
        for (s, &(oi, _)) in self.map.iter().enumerate() {
            if !self.enabled[s] {
                continue;
            }
            if let Some(p) = self.file.streams[oi].packets.get(self.cursors[s])
                && best.is_none_or(|(_, b)| p.page < b)
            {
                best = Some((s, p.page));
            }
        }
        let Some((s, _)) = best else { return Ok(None) };
        let (oi, starts) = &self.map[s];
        let i = self.cursors[s];
        self.cursors[s] += 1;
        let data = match self.file.read_packet(&self.src, *oi, i) {
            Ok(d) => d,
            Err(_) => {
                // A packet cut off by a damaged file ends the stream.
                self.cursors[s] = usize::MAX / 2;
                return self.read_packet();
            }
        };
        // Ogg FLAC announces its metadata packets in the first header only; skip the rest here.
        if self.info.streams[s].codec == CodecId::Flac && !(data.len() > 2 && data[0] == 0xFF && data[1] & 0xFE == 0xF8) {
            return self.read_packet();
        }
        let tb = self.info.streams[s].time_base;
        let mut p = Packet::new(s, data);
        p.dts = Some(Timestamp::new(starts[i], tb));
        // Opus packets carry exact times; Vorbis and FLAC decoders number their own output.
        if self.info.streams[s].codec == CodecId::Opus {
            p.pts = p.dts;
        }
        p.keyframe = true;
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        for (s, (_, starts)) in self.map.iter().enumerate() {
            let tb = self.info.streams[s].time_base;
            let target = t.rescale(tb).value;
            let hit = starts.partition_point(|&x| x <= target).saturating_sub(1);
            // Vorbis and Opus overlap their windows: start two packets early to prime the decoder.
            self.cursors[s] = hit.saturating_sub(2);
        }
        Ok(t)
    }
}
