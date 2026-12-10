//! Core Audio Format (`.caf`), Apple's container for Logic, GarageBand and `afconvert` exports,
//! written from Apple's "Core Audio Format Specification 1.0". Chunks: `desc` (the stream
//! format), `kuki` (the codec's magic cookie), `pakt` (packet sizes, priming and remainder),
//! `chan` (the channel layout) and `data`. Linear PCM, ALAC and AAC are mapped to codecs; others
//! come out as `Unknown`.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo};
use ketkino_core::{ByteSource, CodecId, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::sync::Arc;

/// PCM is handed out in packets of this many frames.
const PCM_FRAMES: u64 = 4096;

pub struct CafDemuxer {
    src: Arc<dyn ByteSource>,
    info: MediaInfo,
    /// (offset, size, first frame)
    packets: Vec<(u64, u32, u64)>,
    next: usize,
    /// Frames before the first audible one (the encoder's priming, from `pakt`).
    priming: u64,
    /// Packets a decoder needs before a seek target.
    pre_roll: usize,
}

/// The stream format in `desc` (an AudioStreamBasicDescription, big endian).
#[derive(Clone, Copy, Debug)]
struct Desc {
    rate: f64,
    format: [u8; 4],
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    channels: u32,
    bits: u32,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|v| u32::from_be_bytes(v.try_into().unwrap()))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8).map(|v| u64::from_be_bytes(v.try_into().unwrap()))
}

/// A `pakt` table number: 7 bits a byte, most significant first, high bit set on all but the last.
fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for _ in 0..10 {
        let x = *b.get(*at)?;
        *at += 1;
        v = (v << 7) | u64::from(x & 0x7f);
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// The AudioSpecificConfig inside an `esds` ES_Descriptor (CAF's AAC cookie).
fn esds_asc(d: &[u8]) -> Option<Vec<u8>> {
    let read = |at: &mut usize| -> Option<(u8, usize)> {
        let tag = *d.get(*at)?;
        *at += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let b = *d.get(*at)?;
            *at += 1;
            len = (len << 7) | (b & 0x7f) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        Some((tag, len))
    };
    let mut at = 0;
    if read(&mut at)?.0 != 0x03 {
        return None;
    }
    let flags = *d.get(at + 2)?;
    at += 3;
    if flags & 0x80 != 0 {
        at += 2;
    }
    if flags & 0x40 != 0 {
        at += 1 + *d.get(at)? as usize;
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    if read(&mut at)?.0 != 0x04 {
        return None;
    }
    at += 13;
    let (tag, len) = read(&mut at)?;
    (tag == 0x05).then(|| d.get(at..at + len).map(<[u8]>::to_vec)).flatten()
}

/// The speaker mask (WAVE_FORMAT_EXTENSIBLE bits) of a `chan` layout, when it names one: a bitmap
/// (CoreAudio's channel bits are the WAVE bits), or one of the common layout tags.
fn chan_mask(b: &[u8], channels: u32) -> Option<u32> {
    let tag = be32(b, 0)?;
    // Speakers only: the order is the decoder's business (the platform decoder reorders).
    let mask = match tag {
        0x1_0000 => be32(b, 4)?,                               // UseChannelBitmap
        0x64_0001 => 0x4,                                      // Mono
        0x65_0002 | 0x66_0002 => 0x3,                          // Stereo, StereoHeadphones
        0x79_0006 | 0x7A_0006 | 0x7B_0006 | 0x7C_0006 => 0x3f, // MPEG 5.1 A-D
        0x7D_0007 => 0x13f,                                    // MPEG 6.1 A
        0x7E_0008 | 0x7F_0008 => 0xff,                         // MPEG 7.1 A/B (front centres)
        0x80_0008 => 0x63f,                                    // MPEG 7.1 C (rear surrounds)
        _ => return None,
    };
    (mask.count_ones() == channels).then_some(mask)
}

impl CafDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let len = src.len();
        let mut head = [0u8; 8];
        src.read_exact_at(0, &mut head)?;
        if &head[..4] != b"caff" {
            return Err(Error::invalid("not a CAF file"));
        }
        let (mut desc, mut cookie, mut pakt, mut chan, mut data) = (None, Vec::new(), None, None, None);
        let mut at = 8u64;
        while at + 12 <= len {
            let mut h = [0u8; 12];
            src.read_exact_at(at, &mut h)?;
            let kind: [u8; 4] = h[..4].try_into().unwrap();
            let size = i64::from_be_bytes(h[4..12].try_into().unwrap());
            let body = at + 12;
            // A `data` chunk of size -1 runs to the end of the file (a recording still open).
            let size = if size < 0 && &kind == b"data" { len - body } else { size.max(0) as u64 };
            let read = |n: u64| -> Result<Vec<u8>> {
                let mut v = vec![0u8; n.min(64 << 20) as usize];
                src.read_exact_at(body, &mut v)?;
                Ok(v)
            };
            match &kind {
                b"desc" => {
                    let b = read(size)?;
                    desc = Some(Desc {
                        rate: f64::from_bits(be64(&b, 0).ok_or_else(|| Error::invalid("CAF: short desc"))?),
                        format: b.get(8..12).ok_or_else(|| Error::invalid("CAF: short desc"))?.try_into().unwrap(),
                        flags: be32(&b, 12).unwrap_or(0),
                        bytes_per_packet: be32(&b, 16).unwrap_or(0),
                        frames_per_packet: be32(&b, 20).unwrap_or(0),
                        channels: be32(&b, 24).unwrap_or(0),
                        bits: be32(&b, 28).unwrap_or(0),
                    });
                }
                b"kuki" => cookie = read(size)?,
                b"pakt" => pakt = Some(read(size)?),
                b"chan" => chan = Some(read(size)?),
                // The data starts after a 4-byte edit count.
                b"data" => data = Some((body + 4, size.saturating_sub(4))),
                _ => {}
            }
            at = body.saturating_add(size);
        }
        let d = desc.ok_or_else(|| Error::invalid("CAF: no desc chunk"))?;
        let (data_at, data_len) = data.ok_or_else(|| Error::invalid("CAF: no data chunk"))?;
        if d.rate <= 0.0 || d.channels == 0 {
            return Err(Error::invalid("CAF: no sample rate or channels"));
        }
        let rate = d.rate.round() as u32;

        // Packets: fixed size and length (PCM), or listed in `pakt`.
        let mut packets = Vec::new();
        let (mut frames_total, mut priming, mut valid) = (0u64, 0u64, None);
        if d.bytes_per_packet > 0 && d.frames_per_packet > 0 {
            let fpp = d.frames_per_packet as u64;
            let group = (PCM_FRAMES / fpp).max(1); // packets per handed-out packet
            let step = group * d.bytes_per_packet as u64;
            let mut off = 0u64;
            while off < data_len {
                let size = step.min(data_len - off);
                packets.push((data_at + off, size as u32, frames_total));
                frames_total += size / d.bytes_per_packet as u64 * fpp;
                off += size;
            }
        } else {
            let p = pakt.ok_or_else(|| Error::invalid("CAF: variable-size packets without a pakt chunk"))?;
            let n = be64(&p, 0).ok_or_else(|| Error::invalid("CAF: short pakt"))?;
            valid = be64(&p, 8).map(|v| v as i64).filter(|&v| v >= 0).map(|v| v as u64);
            priming = be32(&p, 16).map_or(0, |v| v as i32).max(0) as u64;
            let mut pos = 24usize;
            let mut off = 0u64;
            for _ in 0..n {
                let size = if d.bytes_per_packet > 0 {
                    d.bytes_per_packet as u64
                } else {
                    varint(&p, &mut pos).ok_or_else(|| Error::invalid("CAF: short packet table"))?
                };
                let frames = if d.frames_per_packet > 0 {
                    d.frames_per_packet as u64
                } else {
                    varint(&p, &mut pos).ok_or_else(|| Error::invalid("CAF: short packet table"))?
                };
                if off + size > data_len {
                    break; // a cut file: keep what is there
                }
                packets.push((data_at + off, size as u32, frames_total));
                frames_total += frames;
                off += size;
            }
        }
        if packets.is_empty() {
            return Err(Error::invalid("CAF: no audio packets"));
        }
        let shown = valid.unwrap_or(frames_total.saturating_sub(priming));

        let (codec, extradata, bits, pre_roll) = match &d.format {
            b"lpcm" => {
                // CAF's own flags (not CoreAudio's): 1 float, 2 little endian; big endian and
                // signed integers otherwise.
                let float = d.flags & 1 != 0;
                let big_endian = d.flags & 2 == 0;
                (CodecId::Pcm { bits: d.bits as u8, float, big_endian, signed: true }, Vec::new(), Some(d.bits as u16), 0)
            }
            b"alac" => (CodecId::Alac, cookie, None, 0),
            b"aac " => (CodecId::Aac, esds_asc(&cookie).unwrap_or(cookie), None, 2),
            other => (CodecId::Unknown(String::from_utf8_lossy(other).trim().to_string()), cookie, None, 0),
        };
        let tb = Rational::new(1, rate as i64);
        let duration = Some(Timestamp::new(shown as i64, tb));
        let channel_mask = chan.as_deref().and_then(|c| chan_mask(c, d.channels));
        let info = MediaInfo {
            container: ContainerKind::Caf,
            duration,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec,
                codec_tag: Some(String::from_utf8_lossy(&d.format).to_string()),
                time_base: tb,
                duration,
                packets: Some(packets.len() as u64),
                extradata,
                language: None,
                video: None,
                audio: Some(AudioInfo { sample_rate: rate, channels: d.channels as u16, bits_per_sample: bits, channel_mask, ac3: None }),
                start_timecode: None,
            }],
            metadata: Vec::new(),
        };
        Ok(CafDemuxer { src, info, packets, next: 0, priming, pre_roll })
    }
}

impl Demuxer for CafDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(&(off, size, frame)) = self.packets.get(self.next) else { return Ok(None) };
        self.next += 1;
        let mut data = vec![0u8; size as usize];
        let n = self.src.read_at(off, &mut data)?;
        data.truncate(n);
        let mut p = Packet::new(0, data);
        // Priming comes before time zero; the reader cuts it.
        p.pts = Some(Timestamp::new(frame as i64 - self.priming as i64, self.info.streams[0].time_base));
        p.dts = p.pts;
        p.keyframe = true;
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let tb = self.info.streams[0].time_base;
        let target = (t.rescale(tb).value.max(0) as u64) + self.priming;
        let hit = self.packets.partition_point(|p| p.2 <= target).saturating_sub(1);
        self.next = hit.saturating_sub(self.pre_roll);
        Ok(Timestamp::new(t.rescale(tb).value, tb))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_layouts_to_masks() {
        let tag = |t: u32| [t.to_be_bytes(), [0; 4], [0; 4]].concat();
        assert_eq!(chan_mask(&tag(0x7C_0006), 6), Some(0x3f));
        assert_eq!(chan_mask(&[0x0001_0000u32.to_be_bytes(), 0x60fu32.to_be_bytes(), [0; 4]].concat(), 6), Some(0x60f));
        assert_eq!(chan_mask(&tag(0x65_0002), 6), None);
    }

    #[test]
    fn packet_table_numbers() {
        let b = [0x81, 0x00, 0x7f, 0x90, 0x80, 0x01];
        let mut at = 0;
        assert_eq!(varint(&b, &mut at), Some(128));
        assert_eq!(varint(&b, &mut at), Some(127));
        assert_eq!(varint(&b, &mut at), Some((0x10 << 14) | 1));
    }
}
