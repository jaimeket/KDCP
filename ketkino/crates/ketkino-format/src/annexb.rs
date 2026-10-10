//! H.264 / HEVC Annex B elementary streams (`.264`, `.h264`, `.jsv`, `.hevc`): packets are access
//! units, with start codes kept.

use crate::{ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo, VideoInfo};
use ketkino_core::{ByteSource, CodecId, ColourInfo, Error, Packet, Rational, Result, StreamKind, Timestamp};
use std::collections::VecDeque;
use std::sync::Arc;

/// Elementary streams carry no timing; like FFmpeg's raw demuxers we assume this.
const ASSUMED_FPS: i64 = 25;
const CHUNK: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    H264,
    Hevc,
}

/// Cuts a byte stream into NAL units and groups them into access units.
struct Splitter {
    src: Arc<dyn ByteSource>,
    codec: Codec,
    pos: u64,
    buf: Vec<u8>,
    eof: bool,
    /// A NAL read ahead that starts the next access unit.
    held: Option<Vec<u8>>,
    queue: VecDeque<Vec<u8>>,
}

impl Splitter {
    fn new(src: Arc<dyn ByteSource>, codec: Codec) -> Self {
        Splitter { src, codec, pos: 0, buf: Vec::new(), eof: false, held: None, queue: VecDeque::new() }
    }

    fn rewind(&mut self) {
        *self = Splitter::new(self.src.clone(), self.codec);
    }

    fn fill(&mut self) -> Result<()> {
        let mut chunk = vec![0u8; CHUNK];
        let n = self.src.read_at(self.pos, &mut chunk)?;
        if n == 0 {
            self.eof = true;
        }
        self.pos += n as u64;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    /// Offset of the first `00 00 01` at or after `from`.
    fn find_start(buf: &[u8], from: usize) -> Option<usize> {
        buf.get(from..)?.windows(3).position(|w| w == [0, 0, 1]).map(|i| i + from)
    }

    /// The next NAL, including its start code, without trailing zero bytes.
    fn next_nal(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(s) = Self::find_start(&self.buf, 0) {
                // The NAL runs to the next start code, which must be in the buffer to be sure.
                if let Some(e) = Self::find_start(&self.buf, s + 3) {
                    let mut nal: Vec<u8> = self.buf[s..e].to_vec();
                    while nal.last() == Some(&0) {
                        nal.pop();
                    }
                    self.buf.drain(..e);
                    // A 4-byte start code's leading zero belongs to the previous gap, not a NAL.
                    return Ok(Some(with_long_start_code(nal)));
                }
                if self.eof {
                    let mut nal = std::mem::take(&mut self.buf)[s..].to_vec();
                    while nal.last() == Some(&0) {
                        nal.pop();
                    }
                    return Ok((nal.len() > 3).then_some(with_long_start_code(nal)));
                }
            } else if self.eof {
                self.buf.clear();
                return Ok(None);
            } else if self.buf.len() > 4 {
                // No start code yet: keep only a tail that might hold half of one.
                let keep = self.buf.len() - 2;
                self.buf.drain(..keep);
            }
            self.fill()?;
        }
    }

    fn next_au(&mut self) -> Result<Option<(Vec<u8>, bool)>> {
        if let Some(q) = self.queue.pop_front() {
            let key = is_key_au(self.codec, &q);
            return Ok(Some((q, key)));
        }
        let mut au: Vec<u8> = Vec::new();
        let mut has_vcl = false;
        while let Some(nal) = self.held.take().map_or_else(|| self.next_nal(), |n| Ok(Some(n)))? {
            let (starts_au, is_vcl) = classify(self.codec, &nal);
            if starts_au && has_vcl {
                self.held = Some(nal);
                break;
            }
            has_vcl |= is_vcl;
            au.extend_from_slice(&nal);
        }
        if au.is_empty() {
            return Ok(None);
        }
        let key = is_key_au(self.codec, &au);
        Ok(Some((au, key)))
    }
}

fn with_long_start_code(nal: Vec<u8>) -> Vec<u8> {
    // Normalise to a 4-byte start code so access units always concatenate cleanly.
    if nal.starts_with(&[0, 0, 1]) {
        let mut v = Vec::with_capacity(nal.len() + 1);
        v.push(0);
        v.extend_from_slice(&nal);
        v
    } else {
        nal
    }
}

/// `(this NAL begins a new access unit if the current one already has picture data, is picture data)`.
fn classify(codec: Codec, nal: &[u8]) -> (bool, bool) {
    let hdr = nal.iter().position(|&b| b == 1).map_or(0, |i| i + 1);
    let Some(&b0) = nal.get(hdr) else { return (false, false) };
    match codec {
        Codec::H264 => {
            let ty = b0 & 0x1F;
            let first_mb = nal.get(hdr + 1).is_some_and(|b| b & 0x80 != 0);
            match ty {
                1 | 2 | 5 => (first_mb, true),
                6..=9 | 14..=18 => (true, false),
                _ => (false, false),
            }
        }
        Codec::Hevc => {
            let ty = (b0 >> 1) & 0x3F;
            let first = nal.get(hdr + 2).is_some_and(|b| b & 0x80 != 0);
            match ty {
                0..=31 => (first, true),
                32..=35 | 39 | 41..=44 | 48..=55 => (true, false),
                _ => (false, false),
            }
        }
    }
}

fn is_key_au(codec: Codec, au: &[u8]) -> bool {
    let mut i = 0;
    while let Some(s) = Splitter::find_start(au, i) {
        if let Some(&b0) = au.get(s + 3) {
            match codec {
                Codec::H264 if b0 & 0x1F == 5 => return true,
                Codec::Hevc if (16..=21).contains(&((b0 >> 1) & 0x3F)) => return true,
                _ => {}
            }
        }
        i = s + 3;
    }
    false
}

fn detect(head: &[u8]) -> Option<Codec> {
    let mut i = 0;
    while let Some(s) = Splitter::find_start(head, i) {
        if let Some(&b) = head.get(s + 3) {
            if b & 0x80 == 0 && b & 0x1F == 7 {
                return Some(Codec::H264);
            }
            if matches!((b >> 1) & 0x3F, 32 | 33) && b & 0x81 == 0 {
                return Some(Codec::Hevc);
            }
        }
        i = s + 3;
    }
    None
}

pub struct AnnexBDemuxer {
    split: Splitter,
    info: MediaInfo,
    index: i64,
}

impl AnnexBDemuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let mut head = vec![0u8; 64 * 1024];
        let n = src.read_at(0, &mut head)?;
        head.truncate(n);
        let codec = detect(&head).ok_or_else(|| Error::unsupported("Annex B stream that isn't H.264 or HEVC"))?;
        let (width, height, sar, colour) = first_picture_info(&src, codec)?;
        let tb = Rational::new(1, ASSUMED_FPS);
        let info = MediaInfo {
            container: ContainerKind::AnnexB,
            duration: None,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Video,
                codec: if codec == Codec::H264 { CodecId::H264 } else { CodecId::Hevc },
                codec_tag: None,
                time_base: tb,
                duration: None,
                packets: None,
                extradata: Vec::new(),
                language: None,
                video: Some(VideoInfo { width, height, sar, avg_frame_rate: Rational::new(ASSUMED_FPS, 1), colour, interlaced_tff: None, rotation: 0 }),
                audio: None,
                start_timecode: None,
            }],
            metadata: Vec::new(),
        };
        Ok(AnnexBDemuxer { split: Splitter::new(src, codec), info, index: 0 })
    }
}

/// Decodes the start of the stream to learn its size, aspect ratio and colour.
fn first_picture_info(src: &Arc<dyn ByteSource>, codec: Codec) -> Result<PictureInfo> {
    let mut split = Splitter::new(src.clone(), codec);
    let units = std::iter::from_fn(move || split.next_au().transpose().map(|r| r.map(|(au, _)| au)));
    picture_info(codec == Codec::Hevc, units)
}

pub(crate) type PictureInfo = (u32, u32, Rational, ColourInfo);

/// Decodes access units (Annex B or length-prefixed with the decoder already configured is not
/// supported here: Annex B only) until the first picture comes out.
pub(crate) fn picture_info(hevc: bool, units: impl Iterator<Item = Result<Vec<u8>>>) -> Result<PictureInfo> {
    macro_rules! scan {
        ($fc:ident) => {{
            let mut dec = $fc::Decoder::new();
            let mut pics = Vec::new();
            for (i, au) in units.take(256).enumerate() {
                pics = dec.decode(&au?, i as i64).map_err(|e| match e {
                    $fc::Error::Unsupported(m) => Error::Unsupported(m),
                    other => Error::Invalid(other.to_string()),
                })?;
                if !pics.is_empty() {
                    break;
                }
            }
            if pics.is_empty() {
                pics = dec.flush();
            }
            let p = pics.first().ok_or_else(|| Error::invalid("no picture in the first access units"))?;
            let c = p.color;
            (
                p.width,
                p.height,
                if p.sar.0 > 0 && p.sar.1 > 0 { Rational::new(p.sar.0 as i64, p.sar.1 as i64) } else { Rational::new(1, 1) },
                ColourInfo::from_vui(c.primaries as u16, c.transfer as u16, c.matrix as u16, c.full_range),
            )
        }};
    }
    Ok(if hevc { scan!(filmcraft_hevc) } else { scan!(filmcraft_h264) })
}

impl Demuxer for AnnexBDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some((au, key)) = self.split.next_au()? else { return Ok(None) };
        let tb = self.info.streams[0].time_base;
        let mut p = Packet::new(0, au);
        // No presentation times in the stream: decoders number frames in display order themselves.
        p.dts = Some(Timestamp::new(self.index, tb));
        p.duration = Some(Timestamp::new(1, tb));
        p.keyframe = key;
        self.index += 1;
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        if t.value > 0 {
            return Err(Error::unsupported("seeking in raw elementary streams other than to the start"));
        }
        self.split.rewind();
        self.index = 0;
        Ok(t)
    }
}
