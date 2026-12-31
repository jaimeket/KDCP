//! Sign language video for DCPs (ISDCF Document 13): a 480×640, 24 fps VP9 video carried as
//! data in sound channel 15. Every two seconds of video become one block of 288,000 bytes,
//! exactly the size of two seconds of 24-bit 48 kHz PCM:
//!
//! ```text
//! FFFFFFFF | segment length | block length | header length | FFFFFFFF   (big-endian u32s)
//! WebM header (EBML header, Segment start, Info, Tracks)
//! one WebM cluster: the two seconds of VP9, starting with a key frame
//! zeros up to the block length
//! ```
//!
//! The header is the same in every block and cluster times run on from the start, so a decoder
//! can either join header and cluster of any block (random access) or send the header once and
//! then every cluster (a live stream).
//!
//! KDCP doesn't encode VP9: it checks a file made elsewhere and re-wraps its packets.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kdcp_image::Rgb16Image;
use ketkino_codec::{DecoderOptions, Frame, HwPolicy, MediaReader};
use ketkino_core::{CodecId, MemorySource, PixelFormat, StreamKind};
use ketkino_format::Demuxer;
use ketkino_scale::ConvertOptions;

use crate::{Error, Result};

pub const WIDTH: u32 = 480;
pub const HEIGHT: u32 = 640;
/// Whatever the DCP's frame rate is.
pub const FPS: u32 = 24;
pub const SAMPLE_RATE: u32 = 48_000;
/// 0-based sound channel (channel 15).
pub const CHANNEL: usize = 14;
/// The sound track file must have this many channels.
pub const TRACK_CHANNELS: u16 = 16;
pub const BLOCK_SECONDS: u32 = 2;
pub const BLOCK_FRAMES: u64 = (FPS * BLOCK_SECONDS) as u64;
/// Two seconds of 24-bit 48 kHz samples.
pub const BLOCK_BYTES: usize = SAMPLE_RATE as usize * 3 * BLOCK_SECONDS as usize;
pub const MAX_BITS_PER_SECOND: u64 = 1_000_000;
const HEADER_BYTES: usize = 20;
const MARKER: [u8; 4] = [0xff; 4];

/// How to make a file that passes the checks, for error messages.
pub const FFMPEG_HINT: &str = "ffmpeg -i <video> -vf \"fps=24,\
scale=480:640:force_original_aspect_ratio=decrease,pad=480:640:-1:-1,setsar=1\" -an \
-c:v libvpx-vp9 -pix_fmt yuv420p -b:v 600k -maxrate 800k -bufsize 800k -g 48 -keyint_min 48 \
sign.webm";

/// What a VP9 frame's uncompressed header says (VP9 bitstream specification §6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameHeader {
    profile: u8,
    /// Size, for key frames.
    key: Option<(u32, u32)>,
}

fn frame_header(data: &[u8]) -> Option<FrameHeader> {
    let mut at = 0usize;
    let mut bits = |n: usize| -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | u32::from(data.get(at / 8)? >> (7 - at % 8) & 1);
            at += 1;
        }
        Some(v)
    };
    if bits(2)? != 2 {
        return None;
    }
    let profile = (bits(1)? | bits(1)? << 1) as u8;
    if profile == 3 {
        bits(1)?;
    }
    let show_existing = bits(1)? == 1;
    if show_existing || bits(1)? == 1 {
        return Some(FrameHeader { profile, key: None });
    }
    bits(2)?; // show_frame, error_resilient_mode
    if bits(24)? != 0x49_8342 {
        return None;
    }
    if profile != 0 {
        // Another bit depth or subsampling: refused before its size matters.
        return Some(FrameHeader {
            profile,
            key: Some((0, 0)),
        });
    }
    const RGB: u32 = 7;
    if bits(3)? == RGB {
        return None; // not allowed in profile 0
    }
    bits(1)?; // colour range
    let (w, h) = (bits(16)? + 1, bits(16)? + 1);
    Some(FrameHeader {
        profile,
        key: Some((w, h)),
    })
}

/// A checked VP9 file, read two seconds at a time.
pub struct SignLanguageVideo {
    path: PathBuf,
    demux: Box<dyn Demuxer>,
    stream: usize,
    header: Vec<u8>,
    /// The first packet of the next block, already read.
    held: Option<Vec<u8>>,
    next_frame: u64,
    frames: u64,
}

impl SignLanguageVideo {
    /// Opens `path` and checks every packet against ISDCF Document 13, so a make fails at the
    /// start and not halfway.
    pub fn open(path: &Path) -> Result<Self> {
        let mut check = Self::start(path)?;
        while check.next_chunk()?.is_some() {}
        if check.next_frame == 0 {
            return Err(check.bad("the video is empty"));
        }
        Ok(SignLanguageVideo {
            frames: check.next_frame,
            ..Self::start(path)?
        })
    }

    fn start(path: &Path) -> Result<Self> {
        let err = |message: String| Error::Open {
            path: path.to_path_buf(),
            message,
        };
        let mut demux = ketkino_format::open_path(path).map_err(|e| err(e.to_string()))?;
        let s = demux
            .info()
            .streams
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .ok_or_else(|| err("it has no video".into()))?;
        if s.codec != CodecId::Vp9 {
            return Err(err(format!(
                "sign language video must be VP9, and this is {}. Convert it, for example with: \
                 {FFMPEG_HINT}",
                s.codec.name()
            )));
        }
        let stream = s.index;
        demux.select(&[stream]);
        Ok(SignLanguageVideo {
            path: path.to_path_buf(),
            demux,
            stream,
            header: webm_header(),
            held: None,
            next_frame: 0,
            frames: 0,
        })
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn seconds(&self) -> f64 {
        self.frames as f64 / FPS as f64
    }

    fn bad(&self, m: impl std::fmt::Display) -> Error {
        Error::Open {
            path: self.path.clone(),
            message: format!("{m}. Encode it again, for example with: {FFMPEG_HINT}"),
        }
    }

    /// The next packet, checked: right time, profile and size, and a key frame where a block
    /// starts.
    fn next_packet(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let p = self.demux.read_packet().map_err(|e| Error::Open {
                path: self.path.clone(),
                message: e.to_string(),
            })?;
            let Some(p) = p else { return Ok(None) };
            if p.stream != self.stream {
                continue;
            }
            let n = self.next_frame;
            let expected = n as f64 / FPS as f64;
            let t = p.pts.map_or(expected, |t| t.seconds());
            // Containers round to a millisecond or so.
            if (t - expected).abs() > 0.005 {
                return Err(self.bad(format!(
                    "sign language video must be exactly 24 fps from time 0, but frame {n} is \
                     at {t:.3} s instead of {expected:.3} s"
                )));
            }
            let h = frame_header(&p.data)
                .ok_or_else(|| self.bad(format!("frame {n} is not a valid VP9 frame")))?;
            if h.profile != 0 {
                return Err(self.bad(format!(
                    "sign language video must be 8-bit 4:2:0 (VP9 profile 0), and this is \
                     profile {}",
                    h.profile
                )));
            }
            if let Some((w, h)) = h.key
                && (w, h) != (WIDTH, HEIGHT)
            {
                return Err(self.bad(format!(
                    "sign language video must be {WIDTH}×{HEIGHT} (upright), and this is {w}×{h}"
                )));
            }
            if n.is_multiple_of(BLOCK_FRAMES) && h.key.is_none() {
                return Err(self.bad(format!(
                    "sign language video needs a key frame every {BLOCK_FRAMES} frames, and \
                     frame {n} is not one"
                )));
            }
            self.next_frame += 1;
            return Ok(Some(p.data));
        }
    }

    /// The next two seconds as one WebM cluster.
    fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let start = self.next_frame - u64::from(self.held.is_some());
        let first = match self.held.take() {
            Some(p) => p,
            None => match self.next_packet()? {
                Some(p) => p,
                None => return Ok(None),
            },
        };
        let mut packets = vec![first];
        while let Some(p) = self.next_packet()? {
            if packets.len() as u64 == BLOCK_FRAMES {
                self.held = Some(p);
                break;
            }
            packets.push(p);
        }
        let bytes: u64 = packets.iter().map(|p| p.len() as u64).sum();
        let rate = bytes * 8 / BLOCK_SECONDS as u64;
        if rate > MAX_BITS_PER_SECOND {
            return Err(self.bad(format!(
                "sign language video may use 1 Mbit/s at most, and the 2 seconds from {} s use \
                 {:.2} Mbit/s",
                start / FPS as u64,
                rate as f64 / 1e6
            )));
        }
        Ok(Some(cluster(start, &packets)))
    }

    /// The next PCM block ([`BLOCK_BYTES`] bytes), or `None` after the video's end.
    pub fn next_block(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(segment) = self.next_chunk()? else {
            return Ok(None);
        };
        Ok(Some(pack_block(&self.header, &segment)))
    }
}

/// Fits by construction: 1 Mbit/s for 2 s is 250,000 bytes, and WebM adds a few hundred.
fn pack_block(header: &[u8], segment: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(BLOCK_BYTES);
    out.extend(MARKER);
    for n in [segment.len(), BLOCK_BYTES, header.len()] {
        out.extend((n as u32).to_be_bytes());
    }
    out.extend(MARKER);
    out.extend_from_slice(header);
    out.extend_from_slice(segment);
    debug_assert!(out.len() <= BLOCK_BYTES);
    out.resize(BLOCK_BYTES, 0);
    out
}

/// A block found in the bytes of a sound channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// Byte offset of its header.
    pub offset: usize,
    /// Length on the timeline, in bytes.
    pub length: usize,
    /// Header and cluster: a WebM file by itself.
    pub webm: Vec<u8>,
}

/// Every complete block in `data` (24-bit little-endian samples of one channel). Other data
/// is skipped: a trimmed DCP starts in the middle of a block, and channel 15 may hold silence.
pub fn find_blocks(data: &[u8]) -> Vec<Block> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(h) = data.get(at..at + HEADER_BYTES) {
        let word = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]) as usize;
        let (segment, length, header) = (word(4), word(8), word(12));
        let used = HEADER_BYTES + segment.saturating_add(header);
        let plausible = h[..4] == MARKER
            && h[16..] == MARKER
            && segment > 0
            && header > 0
            && used <= length
            // Leave room for other block durations, not for nonsense.
            && length <= 16 * BLOCK_BYTES;
        match data.get(at + HEADER_BYTES..at + used) {
            Some(webm) if plausible => {
                out.push(Block {
                    offset: at,
                    length,
                    webm: webm.to_vec(),
                });
                at += length;
            }
            _ => at += 1,
        }
    }
    out
}

/// Decodes one block's WebM; the first picture is at the block's start and the others follow
/// at 24 fps.
pub fn decode(webm: Vec<u8>) -> Result<Vec<Rgb16Image>> {
    let err = |e: String| Error::Decode(format!("sign language video: {e}"));
    let demux =
        ketkino_format::open(Arc::new(MemorySource(webm))).map_err(|e| err(e.to_string()))?;
    let stream = demux
        .info()
        .streams
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .map(|s| s.index)
        .ok_or_else(|| err("no video in the block".into()))?;
    let opts = DecoderOptions {
        hw: HwPolicy::Off,
        gpu_surfaces: false,
    };
    let mut reader = MediaReader::new(demux, &[stream], opts).map_err(|e| err(e.to_string()))?;
    let convert = ConvertOptions {
        format: PixelFormat::Rgb48,
        siting: crate::ketkino::chroma_siting(),
        ..Default::default()
    };
    let mut out = Vec::new();
    while let Some(f) = reader.next_frame(stream).map_err(|e| err(e.to_string()))? {
        if let Frame::Video(f) = f {
            let rgb = ketkino_scale::convert(&f, &convert).map_err(|e| err(e.to_string()))?;
            out.push(crate::ketkino::rgb48_image(&rgb)?);
        }
    }
    Ok(out)
}

// ---- WebM, as little as is needed (IETF RFC 8794, RFC 9559) ----

/// An element with its size in the shortest form.
fn el(id: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    let n = data.len() as u64;
    let len = (1..=8).find(|&l| n < (1 << (7 * l)) - 1).unwrap_or(8);
    out.extend_from_slice(&(n | 1 << (7 * len)).to_be_bytes()[8 - len..]);
    out.extend_from_slice(data);
    out
}

fn uint(id: &[u8], v: u64) -> Vec<u8> {
    let skip = (v.leading_zeros() as usize / 8).min(7);
    el(id, &v.to_be_bytes()[skip..])
}

/// EBML header, a Segment of unknown length, Info and Tracks: what a live WebM starts with.
fn webm_header() -> Vec<u8> {
    let ebml = [
        uint(&[0x42, 0x86], 1),     // EBMLVersion
        uint(&[0x42, 0xf7], 1),     // EBMLReadVersion
        uint(&[0x42, 0xf2], 4),     // EBMLMaxIDLength
        uint(&[0x42, 0xf3], 8),     // EBMLMaxSizeLength
        el(&[0x42, 0x82], b"webm"), // DocType
        uint(&[0x42, 0x87], 2),     // DocTypeVersion
        uint(&[0x42, 0x85], 2),     // DocTypeReadVersion
    ]
    .concat();
    let info = [
        uint(&[0x2a, 0xd7, 0xb1], 1_000_000), // TimestampScale: milliseconds
        el(&[0x4d, 0x80], b"KDCP"),           // MuxingApp
        el(&[0x57, 0x41], b"KDCP"),           // WritingApp
    ]
    .concat();
    let video = [uint(&[0xb0], WIDTH as u64), uint(&[0xba], HEIGHT as u64)].concat();
    let track = [
        uint(&[0xd7], 1),                                      // TrackNumber
        uint(&[0x73, 0xc5], 1),                                // TrackUID
        uint(&[0x83], 1),                                      // TrackType: video
        uint(&[0x9c], 0),                                      // FlagLacing
        uint(&[0x23, 0xe3, 0x83], 1_000_000_000 / FPS as u64), // DefaultDuration
        el(&[0x86], b"V_VP9"),
        el(&[0xe0], &video),
    ]
    .concat();
    [
        el(&[0x1a, 0x45, 0xdf, 0xa3], &ebml),
        // Segment, size unknown.
        vec![
            0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ],
        el(&[0x15, 0x49, 0xa9, 0x66], &info),
        el(&[0x16, 0x54, 0xae, 0x6b], &el(&[0xae], &track)),
    ]
    .concat()
}

/// One cluster holding `packets`, the first of which is video frame `start` (a key frame).
fn cluster(start: u64, packets: &[Vec<u8>]) -> Vec<u8> {
    let ms = |frame: u64| (frame * 1000 + FPS as u64 / 2) / FPS as u64;
    let base = ms(start);
    let mut body = uint(&[0xe7], base);
    for (i, p) in packets.iter().enumerate() {
        let key = frame_header(p).is_some_and(|h| h.key.is_some());
        let mut block = vec![0x81]; // track 1
        block.extend(((ms(start + i as u64) - base) as i16).to_be_bytes());
        block.push(if key { 0x80 } else { 0 });
        block.extend_from_slice(p);
        body.extend(el(&[0xa3], &block));
    }
    el(&[0x1f, 0x43, 0xb6, 0x75], &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_found_anywhere_in_a_channel() {
        let a = pack_block(b"head", b"first");
        let b = pack_block(b"head", b"second");
        assert_eq!(a.len(), 288_000);
        assert_eq!(
            &a[..24],
            b"\xff\xff\xff\xff\0\0\0\x05\0\x04\x65\0\0\0\0\x04\xff\xff\xff\xffhead"
        );
        // Half a block (a trim), then two whole ones, then one cut short after its data and one
        // cut inside it.
        let mut data = a[1000..4000].to_vec();
        data.extend(&a);
        data.extend(&b);
        data.extend(&a[..100]);
        let found = find_blocks(&data);
        let at: Vec<_> = found.iter().map(|b| (b.offset, b.webm.clone())).collect();
        assert_eq!(
            at,
            [
                (3000, b"headfirst".to_vec()),
                (291_000, b"headsecond".to_vec()),
                (579_000, b"headfirst".to_vec()),
            ]
        );
        assert!(find_blocks(&a[..25]).is_empty(), "data cut off");
        assert!(
            find_blocks(&[0xff; 5000]).is_empty(),
            "loud noise isn't a block"
        );
    }

    #[test]
    fn ebml_sizes() {
        assert_eq!(el(&[0xec], &[]), [0xec, 0x80]);
        // 127 would read as "unknown" in one byte.
        assert_eq!(el(&[0xec], &[0; 127])[..3], [0xec, 0x40, 0x7f]);
        assert_eq!(uint(&[0xd7], 0), [0xd7, 0x81, 0]);
        assert_eq!(uint(&[0xd7], 256), [0xd7, 0x82, 1, 0]);
    }

    #[test]
    fn vp9_headers() {
        // Key frame, profile 0, shown, BT.709 limited, 480×640.
        let (w, h) = (479u64, 639u64);
        let mut v = vec![0x82, 0x49, 0x83, 0x42];
        v.extend(&(2u64 << 37 | w << 20 | h << 4).to_be_bytes()[3..]);
        assert_eq!(
            frame_header(&v),
            Some(FrameHeader {
                profile: 0,
                key: Some((480, 640))
            })
        );
        assert_eq!(
            frame_header(&[0x86]).map(|h| h.key),
            Some(None),
            "inter frame"
        );
        assert_eq!(frame_header(&[0x00, 1, 2]), None);
        assert_eq!(frame_header(&[]), None);
    }
}
