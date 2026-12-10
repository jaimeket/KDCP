//! MP3 files (MPEG audio layers I-III with optional ID3v2): frames are found by chaining valid
//! headers, written from ISO/IEC 11172-3 and 13818-3. A leading Xing/Info frame is not audio; its
//! LAME tag gives the encoder delay and padding, which set the stream's start and length.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo};
use ketkino_core::{ByteSource, CodecId, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::sync::Arc;

/// Samples a decoder drops at the start on top of the LAME encoder delay: the MP3 decoder's own
/// delay (528 samples) plus one.
const DECODER_DELAY: u64 = 529;

pub struct Mp3Demuxer {
    src: Arc<dyn ByteSource>,
    info: MediaInfo,
    /// (offset, size, first sample)
    frames: Vec<(u64, u32, u64)>,
    next: usize,
    /// Samples before the first audible one (encoder delay + decoder delay).
    skip: u64,
}

struct FrameHeader {
    len: u32,
    layer: u8,
    sample_rate: u32,
    channels: u16,
    samples: u32,
    version: u8,
    /// Free format (bit-rate index 0): `len` is only the padding until the scan measures it.
    free: bool,
    /// Padding bytes in this frame (0, or 1 slot: 4 bytes for layer I, 1 otherwise).
    pad_bytes: u32,
}

fn parse_header(h: &[u8]) -> Option<FrameHeader> {
    if h.len() < 4 || h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 3; // 0: 2.5, 2: 2, 3: 1
    let layer = 4 - ((h[1] >> 1) & 3); // 1, 2, 3
    if version == 1 || layer == 4 || h[2] >> 4 == 15 || (h[2] >> 2) & 3 == 3 {
        return None;
    }
    let br_idx = (h[2] >> 4) as usize;
    let lsf = version != 3;
    let kbps = match (lsf, layer) {
        (false, 1) => [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        (false, 2) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        (false, _) => [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
        (true, 1) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        (true, _) => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    }[br_idx] as u32
        * 1000;
    let base = [44100u32, 48000, 32000][((h[2] >> 2) & 3) as usize];
    let sample_rate = match version {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let pad = ((h[2] >> 1) & 1) as u32;
    let (len, samples) = match (layer, lsf) {
        (1, _) => ((12 * kbps / sample_rate + pad) * 4, 384),
        (2, _) => (144 * kbps / sample_rate + pad, 1152),
        (_, false) => (144 * kbps / sample_rate + pad, 1152),
        (_, true) => (72 * kbps / sample_rate + pad, 576),
    };
    let pad_bytes = if layer == 1 { pad * 4 } else { pad };
    Some(FrameHeader { len, layer, sample_rate, channels: if h[3] >> 6 == 3 { 1 } else { 2 }, samples, version, free: br_idx == 0, pad_bytes })
}

/// Where the audio ends: before an ID3v1 tag (`TAG`, the last 128 bytes, maybe preceded by a
/// 227-byte `TAG+` extension), then before an APEv2 tag (a 32-byte `APETAGEX` footer whose size
/// covers the items and the footer, plus a 32-byte header when its flag says so).
/// The largest free-format frame looked for: layer III at 640 kbit/s and 8 kHz (MPEG-2.5).
const MAX_FREE_FRAME: usize = 5760;

/// A free-format frame's length without padding: the distance to the next header with the same
/// fixed fields (sync, version, layer, bit-rate index 0, sample rate), less this frame's padding.
fn free_format_len(data: &[u8], at: usize, h: &FrameHeader) -> Option<u32> {
    let (b1, b2) = (data[at + 1], data[at + 2] & 0xFC);
    let last = (at + MAX_FREE_FRAME).min(data.len().saturating_sub(4));
    (at + 4..=last).find(|&p| data[p] == 0xFF && data[p + 1] == b1 && data[p + 2] & 0xFC == b2).map(|p| (p - at) as u32 - h.pad_bytes)
}

fn audio_end(src: &dyn ByteSource, start: u64, len: u64) -> Result<u64> {
    let mut end = len;
    let mut tail = [0u8; 4];
    if end >= start + 128 && src.read_at(end - 128, &mut tail[..3])? == 3 && &tail[..3] == b"TAG" {
        end -= 128;
        if end >= start + 227 && src.read_at(end - 227, &mut tail)? == 4 && &tail == b"TAG+" {
            end -= 227;
        }
    }
    let mut footer = [0u8; 32];
    if end >= start + 32 && src.read_at(end - 32, &mut footer)? == 32 && &footer[..8] == b"APETAGEX" {
        let size = u32::from_le_bytes([footer[12], footer[13], footer[14], footer[15]]) as u64;
        let flags = u32::from_le_bytes([footer[20], footer[21], footer[22], footer[23]]);
        let header = if flags & (1 << 31) != 0 { 32 } else { 0 };
        if size + header <= end - start {
            end -= size + header;
        }
    }
    Ok(end)
}

impl Mp3Demuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let len = src.len();
        let mut start = 0u64;
        let mut id3 = [0u8; 10];
        if src.read_at(0, &mut id3)? == 10 && &id3[..3] == b"ID3" {
            let size = id3[6..10].iter().fold(0u64, |a, &b| (a << 7) | (b & 0x7F) as u64);
            start = 10 + size + if id3[5] & 0x10 != 0 { 10 } else { 0 };
        }
        // Tags at the end aren't audio, and the last frame must chain to the end of the audio, not
        // to a tag (it used to be dropped when an ID3v1 or APE tag followed it).
        let end = audio_end(src.as_ref(), start, len)?;
        // The whole audio part, in memory, to chain headers quickly (an MP3 is rarely over 50 MB).
        let body_len = end.saturating_sub(start).min(1 << 31) as usize;
        let mut data = vec![0u8; body_len];
        src.read_exact_at(start, &mut data)?;
        let mut frames = Vec::new();
        let (mut at, mut first_header, mut samples_done) = (0usize, None::<(u8, u32, u16, u8)>, 0u64);
        let mut xing: Option<(usize, usize)> = None;
        // Where the last audio frame ended: damaged bytes between two frames stand for the frames
        // they destroyed, so the timeline keeps their place (and a reader can fill it).
        let mut last_end: Option<usize> = None;
        // A free-format stream's frame length without padding, once measured.
        let mut free_len: Option<u32> = None;
        while at + 4 <= data.len() {
            let Some(mut h) = parse_header(&data[at..]) else {
                at += 1;
                continue;
            };
            if h.free {
                // Free format: every frame has the same length apart from padding, measured once.
                let base = match free_len.or_else(|| free_format_len(&data, at, &h)) {
                    Some(l) => l,
                    None => {
                        at += 1;
                        continue;
                    }
                };
                h.len = base + h.pad_bytes;
            }
            let end = at + h.len as usize;
            // The next frame must start right after this one (or the file must end).
            let chained = end + 4 > data.len()
                || parse_header(&data[end..]).is_some_and(|n| n.layer == h.layer && n.sample_rate == h.sample_rate && n.version == h.version);
            if !chained || end > data.len() + 1 {
                at += 1;
                continue;
            }
            let key = (h.layer, h.sample_rate, h.channels, h.version);
            if first_header.is_none() {
                first_header = Some(key);
                // Xing / Info: not audio.
                let side = if h.version == 3 {
                    if h.channels == 1 { 17 } else { 32 }
                } else if h.channels == 1 {
                    9
                } else {
                    17
                };
                let tag = data.get(at + 4 + side..at + 8 + side);
                if tag == Some(b"Xing") || tag == Some(b"Info") {
                    xing = Some((at, end.min(data.len())));
                    at = end;
                    continue;
                }
            }
            if Some(key) != first_header {
                at += 1;
                continue;
            }
            // (A tag between frames, as in joined files, isn't lost audio.)
            if let Some(e) = last_end
                && at > e
                && h.len > 0
                && !(data[e..].starts_with(b"ID3") || data[e..].starts_with(b"TAG") || data[e..].starts_with(b"APETAGEX"))
            {
                let lost = ((at - e) as f64 / h.len as f64).round() as u64;
                samples_done += lost * h.samples as u64;
            }
            last_end = Some(end);
            if h.free {
                free_len = Some(h.len - h.pad_bytes);
            }
            let size = h.len.min((data.len() - at) as u32);
            frames.push((start + at as u64, size, samples_done));
            samples_done += h.samples as u64;
            at = end;
        }
        let (layer, rate, channels, _) = first_header.ok_or_else(|| Error::invalid("no MPEG audio frames found"))?;
        if frames.is_empty() {
            return Err(Error::invalid("no MPEG audio frames found"));
        }
        // LAME tag: encoder delay and padding.
        let (mut delay, mut padding) = (0u64, 0u64);
        if let Some((a, b)) = xing
            && let Some(p) = data[a..b].windows(4).position(|w| w == b"LAME" || w == b"Lavf" || w == b"Lavc")
            && let Some(d) = data.get(a + p + 21..a + p + 24)
        {
            delay = ((d[0] as u64) << 4) | (d[1] as u64 >> 4);
            padding = (((d[1] & 15) as u64) << 8) | d[2] as u64;
        }
        let skip = if layer == 3 { delay + DECODER_DELAY } else { 0 };
        let tb = Rational::new(1, rate as i64);
        // The padding LAME records includes the decoder's own delay, which `skip` already removed.
        let total = samples_done.saturating_sub(skip + padding.saturating_sub(DECODER_DELAY));
        let codec = match layer {
            1 => CodecId::Unknown("mp1".into()),
            2 => CodecId::Mp2,
            _ => CodecId::Mp3,
        };
        let info = MediaInfo {
            container: ContainerKind::Mp3,
            duration: Some(Timestamp::new(total as i64, tb)),
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec,
                codec_tag: None,
                time_base: tb,
                duration: Some(Timestamp::new(total as i64, tb)),
                packets: Some(frames.len() as u64),
                extradata: Vec::new(),
                language: None,
                video: None,
                audio: Some(AudioInfo { sample_rate: rate, channels, bits_per_sample: None, channel_mask: None, ac3: None }),
                start_timecode: None,
            }],
            metadata: Vec::new(),
        };
        Ok(Mp3Demuxer { src, info, frames, next: 0, skip })
    }
}

impl Demuxer for Mp3Demuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(&(off, size, sample)) = self.frames.get(self.next) else { return Ok(None) };
        self.next += 1;
        let mut data = vec![0u8; size as usize];
        let n = self.src.read_at(off, &mut data)?;
        data.truncate(n);
        let tb = self.info.streams[0].time_base;
        let mut p = Packet::new(0, data);
        // Times start `skip` samples early: the decoder's output before zero is delay, which
        // `AudioFrame::trim_before_zero` removes.
        p.pts = Some(Timestamp::new(sample as i64 - self.skip as i64, tb));
        p.dts = p.pts;
        p.keyframe = false; // frames depend on the bit reservoir of earlier ones
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let tb = self.info.streams[0].time_base;
        let target = t.rescale(tb).value.max(0) as u64 + self.skip;
        let hit = self.frames.partition_point(|f| f.2 <= target).saturating_sub(1);
        // Start a few frames early so the bit reservoir is full by the target.
        self.next = hit.saturating_sub(2);
        Ok(Timestamp::new(t.rescale(tb).value, tb))
    }
}
