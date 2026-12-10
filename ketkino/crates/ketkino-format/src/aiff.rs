//! AIFF and AIFF-C with PCM audio (written from the AIFF 1.3 and AIFF-C specs).

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo};
use ketkino_core::{ByteSource, CodecId, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::sync::Arc;

const FRAMES_PER_PACKET: u64 = 4096;

pub struct AiffDemuxer {
    src: Arc<dyn ByteSource>,
    info: MediaInfo,
    data_start: u64,
    block_align: u64,
    pos: u64,
    total_frames: u64,
}

/// The 80-bit IEEE extended sample rate of the COMM chunk.
fn extended_to_u32(b: &[u8]) -> u32 {
    let exp = (((b[0] & 0x7F) as i32) << 8 | b[1] as i32) - 16383;
    let mant = u64::from_be_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
    if !(0..=63).contains(&exp) {
        return 0;
    }
    (mant >> (63 - exp)) as u32
}

impl AiffDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let mut head = [0u8; 12];
        src.read_exact_at(0, &mut head)?;
        let aifc = &head[8..12] == b"AIFC";
        if &head[..4] != b"FORM" || !(aifc || &head[8..12] == b"AIFF") {
            return Err(Error::invalid("not an AIFF file"));
        }
        let (mut comm, mut ssnd) = (None::<Vec<u8>>, None::<(u64, u64)>);
        let (mut pos, len) = (12u64, src.len());
        while pos + 8 <= len && !(comm.is_some() && ssnd.is_some()) {
            let mut h = [0u8; 8];
            src.read_exact_at(pos, &mut h)?;
            let size = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as u64;
            let body = pos + 8;
            match &h[..4] {
                b"COMM" => {
                    let mut b = vec![0u8; size.min(64) as usize];
                    src.read_exact_at(body, &mut b)?;
                    comm = Some(b);
                }
                b"SSND" => {
                    let mut o = [0u8; 8];
                    src.read_exact_at(body, &mut o)?;
                    let offset = u32::from_be_bytes([o[0], o[1], o[2], o[3]]) as u64;
                    let start = body + 8 + offset;
                    ssnd = Some((start, (body + size).min(len).saturating_sub(start)));
                }
                _ => {}
            }
            pos = body + size + (size & 1);
        }
        let comm = comm.filter(|c| c.len() >= 18).ok_or_else(|| Error::invalid("AIFF without a COMM chunk"))?;
        let (data_start, data_len) = ssnd.ok_or_else(|| Error::invalid("AIFF without a sound chunk"))?;
        let channels = u16::from_be_bytes([comm[0], comm[1]]);
        let bits = u16::from_be_bytes([comm[6], comm[7]]);
        let rate = extended_to_u32(&comm[8..18]);
        let compression: &[u8] = if aifc && comm.len() >= 22 { &comm[18..22] } else { b"NONE" };
        let (float, big_endian) = match compression {
            b"NONE" | b"twos" => (false, true),
            b"sowt" => (false, false),
            b"fl32" | b"FL32" => (true, true),
            other => return Err(Error::unsupported(format!("AIFF-C compression {}", String::from_utf8_lossy(other)))),
        };
        let bytes = bits.div_ceil(8) as u64;
        if channels == 0 || rate == 0 || bytes == 0 || (float && bits != 32) {
            return Err(Error::invalid("AIFF with a zero channel count, rate or sample size"));
        }
        let block_align = bytes * channels as u64;
        let total_frames = data_len / block_align;
        let tb = Rational::new(1, rate as i64);
        let info = MediaInfo {
            container: ContainerKind::Aiff,
            duration: Some(Timestamp::new(total_frames as i64, tb)),
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: CodecId::Pcm { bits: (bytes * 8) as u8, float, big_endian, signed: true },
                codec_tag: None,
                time_base: tb,
                duration: Some(Timestamp::new(total_frames as i64, tb)),
                packets: Some(total_frames.div_ceil(FRAMES_PER_PACKET)),
                extradata: Vec::new(),
                language: None,
                video: None,
                audio: Some(AudioInfo { sample_rate: rate, channels, bits_per_sample: Some(bits), channel_mask: None, ac3: None }),
                start_timecode: None,
            }],
            metadata: Vec::new(),
        };
        Ok(AiffDemuxer { src, info, data_start, block_align, pos: 0, total_frames })
    }
}

impl Demuxer for AiffDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if self.pos >= self.total_frames {
            return Ok(None);
        }
        let n = FRAMES_PER_PACKET.min(self.total_frames - self.pos);
        let mut data = vec![0u8; (n * self.block_align) as usize];
        self.src.read_exact_at(self.data_start + self.pos * self.block_align, &mut data)?;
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
        self.pos = (target.value.max(0) as u64).min(self.total_frames);
        Ok(target)
    }
}
