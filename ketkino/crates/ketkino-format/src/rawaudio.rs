//! Raw audio elementary streams: ADTS AAC (`.aac`, ISO/IEC 13818-7 §6.2 / 14496-3 §1.A.2) and
//! AC-3 / E-AC-3 (`.ac3`, `.ec3`, ETSI TS 102 366). Frames
//! are found by chaining valid headers, as for MP3; each frame (header included) is one packet.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo};
use ketkino_core::{ByteSource, CodecId, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::sync::Arc;

/// The AAC sampling frequencies by index (ISO/IEC 14496-3 Table 1.18).
const AAC_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// The fields of a frame header the scan needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawHeader {
    pub len: usize,
    pub samples: u32,
    pub sample_rate: u32,
    pub channels: u16,
    /// What must stay the same from frame to frame (rate, channels, profile).
    pub key: u32,
}

/// An ADTS header (fixed and variable parts) at the start of `h`.
pub(crate) fn adts_header(h: &[u8]) -> Option<RawHeader> {
    if h.len() < 7 || h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
        return None; // sync, then layer 0
    }
    let profile = h[2] >> 6;
    let sf_index = (h[2] >> 2) & 0x0F;
    let channel_config = ((h[2] & 1) << 2) | (h[3] >> 6);
    let len = (((h[3] & 3) as usize) << 11) | ((h[4] as usize) << 3) | (h[5] as usize >> 5);
    let header = if h[1] & 1 == 1 { 7 } else { 9 };
    let sample_rate = *AAC_RATES.get(sf_index as usize)?;
    if len < header {
        return None;
    }
    let blocks = (h[6] & 3) as u32 + 1;
    let channels = match channel_config {
        7 => 8,
        c => c as u16, // 0: a program config element in the frame says
    };
    Some(RawHeader { len, samples: 1024 * blocks, sample_rate, channels, key: (profile as u32) << 8 | (sf_index as u32) << 4 | channel_config as u32 })
}

pub struct RawAudioDemuxer {
    src: Arc<dyn ByteSource>,
    info: MediaInfo,
    /// (offset, size, first sample)
    frames: Vec<(u64, u32, u64)>,
    next: usize,
}

impl RawAudioDemuxer {
    pub fn open_adts(src: Arc<dyn ByteSource>) -> Result<Self> {
        Self::open(src, ContainerKind::Adts, |h| adts_header(h).map(|r| (r, false)))
    }

    /// Raw AC-3 or E-AC-3 (`.ac3`, `.ec3`, `.eac3`): each packet is a whole program, an
    /// independent substream with its dependent substreams (so 7.1 decodes as one block).
    pub fn open_ac3(src: Arc<dyn ByteSource>) -> Result<Self> {
        Self::open(src, ContainerKind::Ac3, |h| crate::ac3info::sync_frame(h).map(|f| (f.raw, f.continues)))
    }

    /// `parse` reads a frame header and says whether the frame continues the packet before it.
    fn open(src: Arc<dyn ByteSource>, kind: ContainerKind, parse: fn(&[u8]) -> Option<(RawHeader, bool)>) -> Result<Self> {
        let len = src.len();
        let mut start = 0u64;
        let mut id3 = [0u8; 10];
        if src.read_at(0, &mut id3)? == 10 && &id3[..3] == b"ID3" {
            let size = id3[6..10].iter().fold(0u64, |a, &b| (a << 7) | (b & 0x7F) as u64);
            start = 10 + size + if id3[5] & 0x10 != 0 { 10 } else { 0 };
        }
        let mut data = vec![0u8; len.saturating_sub(start).min(1 << 31) as usize];
        src.read_exact_at(start, &mut data)?;
        let (mut frames, mut at, mut samples_done) = (Vec::<(u64, u32, u64)>::new(), 0usize, 0u64);
        let mut first: Option<RawHeader> = None;
        let mut last_end: Option<usize> = None;
        while at + 7 <= data.len() {
            let Some((h, continues)) = parse(&data[at..]) else {
                at += 1;
                continue;
            };
            let end = at + h.len;
            // The next frame must start right after this one (or the file must end there).
            let chained = end + 7 > data.len() || parse(&data[end..]).is_some_and(|n: (RawHeader, bool)| n.0.key == h.key);
            if !chained || end > data.len() || first.is_some_and(|f| f.key != h.key) {
                at += 1;
                continue;
            }
            if continues {
                // Part of the packet before it (an E-AC-3 dependent substream), when right after it.
                if let Some(last) = frames.last_mut()
                    && last_end == Some(at)
                {
                    last.1 += h.len as u32;
                    last_end = Some(end);
                }
                at = end;
                continue;
            }
            // Damaged bytes between two frames stand for the frames they destroyed.
            if let Some(e) = last_end
                && at > e
            {
                samples_done += ((at - e) as f64 / h.len as f64).round() as u64 * h.samples as u64;
            }
            first.get_or_insert(h);
            frames.push((start + at as u64, h.len as u32, samples_done));
            samples_done += h.samples as u64;
            last_end = Some(end);
            at = end;
        }
        let first = first.ok_or_else(|| Error::invalid(format!("no {} frames found", kind.name())))?;
        let (mut channels, mut channel_mask, mut ac3, mut codec) = (first.channels, None, None, CodecId::Aac);
        if kind == ContainerKind::Ac3 {
            let (off, size, _) = frames[0];
            let packet = &data[(off - start) as usize..(off - start) as usize + size as usize];
            ac3 = crate::ac3info::ac3_info(packet);
            // E-AC-3 when the program is, or when dependent substreams extend an AC-3 core (7.1).
            let core = crate::ac3info::sync_frame(packet).map_or(0, |f| f.raw.len);
            let enhanced = ac3.is_some_and(|a| a.enhanced) || packet.len() > core;
            if let Some(a) = ac3.as_mut() {
                a.enhanced = enhanced;
            }
            codec = if enhanced { CodecId::Eac3 } else { CodecId::Ac3 };
            if enhanced {
                if let Some((n, mask)) = crate::ac3info::program_layout(packet) {
                    channels = n;
                    channel_mask = mask;
                }
            } else {
                channel_mask = ac3.and_then(|a| crate::ac3_mask(a.acmod, a.lfeon));
            }
        }
        let tb = Rational::new(1, first.sample_rate as i64);
        let duration = Some(Timestamp::new(samples_done as i64, tb));
        let info = MediaInfo {
            container: kind,
            duration,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec,
                codec_tag: None,
                time_base: tb,
                duration,
                packets: Some(frames.len() as u64),
                extradata: Vec::new(),
                language: None,
                video: None,
                audio: Some(AudioInfo { sample_rate: first.sample_rate, channels, bits_per_sample: None, channel_mask, ac3 }),
                start_timecode: None,
            }],
            metadata: Vec::new(),
        };
        Ok(RawAudioDemuxer { src, info, frames, next: 0 })
    }
}

impl Demuxer for RawAudioDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(&(off, size, sample)) = self.frames.get(self.next) else { return Ok(None) };
        self.next += 1;
        let mut data = vec![0u8; size as usize];
        let n = self.src.read_at(off, &mut data)?;
        data.truncate(n);
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(sample as i64, self.info.streams[0].time_base));
        p.dts = p.pts;
        // Transform codecs overlap each frame with the one before: seeks start early (see `seek`).
        p.keyframe = true;
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let tb = self.info.streams[0].time_base;
        let target = t.rescale(tb).value.max(0) as u64;
        let hit = self.frames.partition_point(|f| f.2 <= target).saturating_sub(1);
        // Two frames early (the transform's overlap, and HE-AAC's SBR state): their output is
        // dropped by the caller.
        self.next = hit.saturating_sub(2);
        Ok(Timestamp::new(t.rescale(tb).value, tb))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adts_header_fields() {
        // AAC LC, 48 kHz (index 3), stereo, 371-byte frame, one raw data block, no CRC.
        let len = 371usize;
        let h = [0xFF, 0xF1, 0x4C, 0x80 | (len >> 11) as u8, (len >> 3) as u8, ((len & 7) << 5) as u8 | 0x1F, 0xFC];
        let r = adts_header(&h).unwrap();
        assert_eq!((r.len, r.samples, r.sample_rate, r.channels), (371, 1024, 48000, 2));
        // MP3 (layer III) is not ADTS.
        assert!(adts_header(&[0xFF, 0xFB, 0x90, 0x64, 0, 0, 0]).is_none());
    }
}
