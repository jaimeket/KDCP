//! WAV / BWF demuxer (RIFF and RF64), written from the Microsoft WAVE spec and EBU Tech 3285.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo};
use ketkino_core::{ByteSource, CodecId, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::sync::Arc;

/// Sample frames per packet.
const FRAMES_PER_PACKET: u64 = 4096;

pub struct WavDemuxer {
    src: Arc<dyn ByteSource>,
    info: MediaInfo,
    data_start: u64,
    data_len: u64,
    block_align: u64,
    /// Next sample frame to read.
    pos: u64,
    total_frames: u64,
}

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
fn u64le(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8]))
}

impl WavDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let mut head = [0u8; 12];
        src.read_exact_at(0, &mut head)?;
        let rf64 = matches!(&head[..4], b"RF64" | b"BW64");
        if !(rf64 || &head[..4] == b"RIFF") || &head[8..12] != b"WAVE" {
            return Err(Error::invalid("not a WAVE file"));
        }
        let (mut fmt, mut data, mut ds64_data, mut bext_ref) = (None::<Vec<u8>>, None::<(u64, u64)>, None::<u64>, None::<u64>);
        let (mut pos, len) = (12u64, src.len());
        while pos + 8 <= len {
            let mut h = [0u8; 8];
            src.read_exact_at(pos, &mut h)?;
            let id = [h[0], h[1], h[2], h[3]];
            let mut size = u32le(&h[4..]) as u64;
            let body = pos + 8;
            match &id {
                b"ds64" => {
                    let mut b = [0u8; 16];
                    if src.read_exact_at(body, &mut b).is_ok() {
                        ds64_data = Some(u64le(&b[8..]));
                    }
                }
                b"fmt " => {
                    let mut b = vec![0u8; size.min(256) as usize];
                    src.read_exact_at(body, &mut b)?;
                    fmt = Some(b);
                }
                b"bext" if size >= 346 => {
                    let mut b = [0u8; 8];
                    if src.read_exact_at(body + 338, &mut b).is_ok() {
                        bext_ref = Some(u64le(&b));
                    }
                }
                b"data" => {
                    // RF64 and streamed files use 0xFFFFFFFF; take the real size or run to EOF.
                    if size == 0xFFFF_FFFF {
                        size = ds64_data.unwrap_or(len.saturating_sub(body));
                    }
                    size = size.min(len.saturating_sub(body));
                    data = Some((body, size));
                }
                _ => {}
            }
            if data.is_some() && fmt.is_some() {
                break;
            }
            pos = body.checked_add(size + (size & 1)).ok_or_else(|| Error::invalid("chunk size overflow"))?;
        }
        let fmt = fmt.ok_or_else(|| Error::invalid("WAVE file without a fmt chunk"))?;
        let (data_start, data_len) = data.ok_or_else(|| Error::invalid("WAVE file without a data chunk"))?;
        if fmt.len() < 16 {
            return Err(Error::invalid("short fmt chunk"));
        }
        let mut tag = u16le(&fmt);
        let channels = u16le(&fmt[2..]);
        let rate = u32le(&fmt[4..]);
        let block_align = u16le(&fmt[12..]) as u64;
        let bits = u16le(&fmt[14..]);
        let mut channel_mask = None;
        if tag == 0xFFFE && fmt.len() >= 26 {
            // dwChannelMask; ignored when it doesn't name one position per channel.
            let mask = u32le(&fmt[20..]);
            if mask != 0 && mask.count_ones() == channels as u32 {
                channel_mask = Some(mask);
            }
            tag = u16le(&fmt[24..]); // the sub-format GUID starts with the format tag
        }
        if channels == 0 || rate == 0 || block_align == 0 {
            return Err(Error::invalid("fmt chunk with zero channels, rate or block size"));
        }
        let codec = match (tag, bits) {
            (1, 8) => CodecId::Pcm { bits: 8, float: false, big_endian: false, signed: false },
            (1, 16 | 24 | 32) => CodecId::Pcm { bits: bits as u8, float: false, big_endian: false, signed: true },
            (3, 32 | 64) => CodecId::Pcm { bits: bits as u8, float: true, big_endian: false, signed: true },
            (t, b) => return Err(Error::unsupported(format!("WAVE format tag {t:#x} at {b} bits"))),
        };
        let total_frames = data_len / block_align;
        let tb = Rational::new(1, rate as i64);
        let mut metadata = Vec::new();
        if let Some(r) = bext_ref {
            metadata.push(("time_reference".to_string(), r.to_string()));
        }
        let info = MediaInfo {
            container: ContainerKind::Wav,
            duration: Some(Timestamp::new(total_frames as i64, tb)),
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec,
                codec_tag: None,
                time_base: tb,
                duration: Some(Timestamp::new(total_frames as i64, tb)),
                packets: Some(total_frames.div_ceil(FRAMES_PER_PACKET)),
                extradata: Vec::new(),
                language: None,
                video: None,
                audio: Some(AudioInfo { sample_rate: rate, channels, bits_per_sample: Some(bits), channel_mask, ac3: None }),
                start_timecode: None,
            }],
            metadata,
        };
        Ok(WavDemuxer { src, info, data_start, data_len, block_align, pos: 0, total_frames })
    }
}

impl Demuxer for WavDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if self.pos >= self.total_frames {
            return Ok(None);
        }
        let n = FRAMES_PER_PACKET.min(self.total_frames - self.pos);
        let mut data = vec![0u8; (n * self.block_align) as usize];
        let at = self.data_start + self.pos * self.block_align;
        debug_assert!(at + data.len() as u64 <= self.data_start + self.data_len);
        self.src.read_exact_at(at, &mut data)?;
        let tb = self.info.streams[0].time_base;
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(self.pos as i64, tb));
        p.dts = p.pts;
        p.duration = Some(Timestamp::new(n as i64, tb));
        p.keyframe = true;
        self.pos += n;
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let tb = self.info.streams[0].time_base;
        let target = t.rescale(tb);
        // Every sample is a random-access point, so the seek is exact.
        self.pos = (target.value.max(0) as u64).min(self.total_frames);
        Ok(target)
    }
}
