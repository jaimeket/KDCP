//! Native FLAC files (`fLaC`, metadata blocks, then frames): written from the FLAC format spec
//! (RFC 9639). The file is indexed at open by finding frame headers (sync code plus a valid
//! CRC-8) whose sample number continues the previous frame's, so audio that happens to look like
//! a header doesn't split a frame.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo};
use ketkino_core::{ByteSource, CodecId, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::sync::Arc;

pub struct FlacDemuxer {
    src: Arc<dyn ByteSource>,
    info: MediaInfo,
    /// (file offset, first sample, size in bytes)
    frames: Vec<(u64, u64, u32)>,
    next: usize,
}

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |mut c, &b| {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 };
        }
        c
    })
}

/// A parsed frame header at the start of `d`: (header length, first sample or frame number,
/// variable-blocksize flag, block size, sample rate if coded in the header, channel assignment code,
/// sample size code).
struct Header {
    len: usize,
    number: u64,
    variable: bool,
    block_size: u32,
    sample_rate: Option<u32>,
    channels: u8,
    size_code: u8,
}

fn parse_header(d: &[u8]) -> Option<Header> {
    if d.len() < 6 || d[0] != 0xFF || d[1] & 0xFE != 0xF8 {
        return None;
    }
    let variable = d[1] & 1 == 1;
    let (bs_code, sr_code) = (d[2] >> 4, d[2] & 15);
    let (ch_code, size_code) = (d[3] >> 4, (d[3] >> 1) & 7);
    if bs_code == 0 || sr_code == 15 || d[3] & 1 != 0 || ch_code > 10 || size_code == 3 || size_code == 7 {
        return None;
    }
    // UTF-8 style number.
    let first = d[4];
    let (extra, mut number) = match first {
        0x00..=0x7F => (0, first as u64),
        0xC0..=0xDF => (1, (first & 0x1F) as u64),
        0xE0..=0xEF => (2, (first & 0x0F) as u64),
        0xF0..=0xF7 => (3, (first & 0x07) as u64),
        0xF8..=0xFB => (4, (first & 0x03) as u64),
        0xFC..=0xFD => (5, (first & 0x01) as u64),
        0xFE => (6, 0),
        _ => return None,
    };
    let mut at = 5;
    for _ in 0..extra {
        let b = *d.get(at)?;
        if b & 0xC0 != 0x80 {
            return None;
        }
        number = (number << 6) | (b & 0x3F) as u64;
        at += 1;
    }
    let block_size = match bs_code {
        1 => 192,
        2..=5 => 576 << (bs_code - 2),
        6 => {
            at += 1;
            *d.get(at - 1)? as u32 + 1
        }
        7 => {
            at += 2;
            u16::from_be_bytes([*d.get(at - 2)?, *d.get(at - 1)?]) as u32 + 1
        }
        _ => 256 << (bs_code - 8),
    };
    let sample_rate = match sr_code {
        0 => None,
        1 => Some(88200),
        2 => Some(176400),
        3 => Some(192000),
        4 => Some(8000),
        5 => Some(16000),
        6 => Some(22050),
        7 => Some(24000),
        8 => Some(32000),
        9 => Some(44100),
        10 => Some(48000),
        11 => Some(96000),
        12 => {
            at += 1;
            Some(*d.get(at - 1)? as u32 * 1000)
        }
        13 | 14 => {
            at += 2;
            let v = u16::from_be_bytes([*d.get(at - 2)?, *d.get(at - 1)?]) as u32;
            Some(if sr_code == 13 { v } else { v * 10 })
        }
        _ => return None,
    };
    if *d.get(at)? != crc8(&d[..at]) {
        return None;
    }
    Some(Header { len: at + 1, number, variable, block_size, sample_rate, channels: ch_code, size_code })
}

impl FlacDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let mut head = [0u8; 4];
        src.read_exact_at(0, &mut head)?;
        if &head != b"fLaC" {
            return Err(Error::invalid("not a FLAC file"));
        }
        // Metadata blocks.
        let mut pos = 4u64;
        let mut streaminfo: Option<[u8; 34]> = None;
        let mut blocks = Vec::new();
        loop {
            let mut h = [0u8; 4];
            src.read_exact_at(pos, &mut h)?;
            let (last, kind, len) = (h[0] & 0x80 != 0, h[0] & 0x7F, u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64);
            if pos + 4 + len > src.len() {
                return Err(Error::invalid("metadata block runs past the end of the file"));
            }
            if kind == 0 {
                if len != 34 {
                    return Err(Error::invalid("STREAMINFO of the wrong size"));
                }
                let mut b = [0u8; 34];
                src.read_exact_at(pos + 4, &mut b)?;
                streaminfo = Some(b);
            }
            if kind != 1 && len <= 1 << 20 {
                // Keep everything but padding, for decoders that want the header blocks.
                let mut b = vec![0u8; 4 + len as usize];
                src.read_exact_at(pos, &mut b)?;
                blocks.extend_from_slice(&b);
            }
            pos += 4 + len;
            if last {
                break;
            }
        }
        let si = streaminfo.ok_or_else(|| Error::invalid("FLAC file without STREAMINFO"))?;
        let rate = u32::from_be_bytes([si[10], si[11], si[12], si[13]]) >> 12;
        let channels = ((si[12] >> 1) & 7) + 1;
        let bits = (((si[12] & 1) << 4) | (si[13] >> 4)) + 1;
        let total = u64::from_be_bytes([0, 0, 0, si[13] & 15, si[14], si[15], si[16], si[17]]);
        let min_block = u16::from_be_bytes([si[0], si[1]]) as u64;
        if rate == 0 {
            return Err(Error::invalid("FLAC sample rate of zero"));
        }

        // Index the frames.
        let len = src.len();
        let mut frames: Vec<(u64, u64, u32)> = Vec::new();
        let mut expected: Option<u64> = None;
        let mut last_accept = pos;
        let (mut off, window) = (pos, 4u64 << 20);
        let mut buf = Vec::new();
        'scan: while off < len {
            let n = window.min(len - off) as usize;
            buf.resize(n + 32, 0);
            let got = src.read_at(off, &mut buf[..n + 32.min((len - off - n as u64) as usize)])?;
            let end = got.min(n);
            let mut i = 0;
            while i < end {
                if buf[i] == 0xFF
                    && let Some(h) = parse_header(&buf[i..got])
                {
                    let first_sample = if h.variable { h.number } else { h.number * min_block.max(h.block_size as u64) };
                    let at = off + i as u64;
                    let continues = expected.is_none_or(|e| e == first_sample);
                    let size_ok = match h.size_code {
                        0 => true,
                        1 => bits == 8,
                        2 => bits == 12,
                        4 => bits == 16,
                        5 => bits == 20,
                        6 => bits == 24,
                        _ => false,
                    };
                    let consistent = h.sample_rate.is_none_or(|r| r == rate) && size_ok;
                    let channels_ok = match h.channels {
                        0..=7 => h.channels + 1 == channels,
                        _ => channels == 2,
                    };
                    let resync = at.saturating_sub(last_accept) > 1 << 20;
                    if (continues || resync) && consistent && channels_ok {
                        frames.push((at, first_sample, 0));
                        expected = Some(first_sample + h.block_size as u64);
                        last_accept = at;
                        i += h.len;
                        continue;
                    }
                }
                i += 1;
            }
            off += end as u64;
            if end == 0 {
                break 'scan;
            }
        }
        for i in 0..frames.len() {
            let next = frames.get(i + 1).map_or(len, |f| f.0);
            frames[i].2 = (next - frames[i].0).min(u32::MAX as u64) as u32;
        }
        let measured = frames.last().map_or(0, |f| {
            // Sample count: from the last frame's start plus its block size.
            expected.unwrap_or(f.1)
        });
        let samples = if total > 0 { total } else { measured };
        let tb = Rational::new(1, rate as i64);
        let bits = bits as u16;
        let info = MediaInfo {
            container: ContainerKind::Flac,
            duration: Some(Timestamp::new(samples as i64, tb)),
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: CodecId::Flac,
                codec_tag: None,
                time_base: tb,
                duration: Some(Timestamp::new(samples as i64, tb)),
                packets: Some(frames.len() as u64),
                extradata: [b"fLaC".as_slice(), &blocks].concat(),
                language: None,
                video: None,
                audio: Some(AudioInfo { sample_rate: rate, channels: channels as u16, bits_per_sample: Some(bits), channel_mask: None, ac3: None }),
                start_timecode: None,
            }],
            metadata: Vec::new(),
        };
        Ok(FlacDemuxer { src, info, frames, next: 0 })
    }
}

impl Demuxer for FlacDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(&(off, sample, size)) = self.frames.get(self.next) else { return Ok(None) };
        self.next += 1;
        let mut data = vec![0u8; size as usize];
        let n = self.src.read_at(off, &mut data)?;
        data.truncate(n);
        let tb = self.info.streams[0].time_base;
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(sample as i64, tb));
        p.dts = p.pts;
        p.keyframe = true;
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let tb = self.info.streams[0].time_base;
        let target = t.rescale(tb).value.max(0) as u64;
        // Every frame is a random-access point: land on the one holding the target.
        self.next = self.frames.partition_point(|f| f.1 <= target).saturating_sub(1);
        Ok(Timestamp::new(target as i64, tb))
    }
}
