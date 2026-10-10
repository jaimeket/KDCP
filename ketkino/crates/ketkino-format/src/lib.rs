//! Containers: the libavformat of Ketkino.
//!
//! [`open`] sniffs the bytes (never the extension) and returns a [`Demuxer`].

mod aiff;
mod annexb;
mod flac;
mod mkv;
mod mp3;
mod mp4;
mod mpegts;
mod mxf;
mod ogg;
mod probe;
mod wav;

pub use ogg::xiph_lace;
pub use probe::{ContainerKind, sniff};

use ketkino_core::{ByteSource, CodecId, ColourInfo, Packet, Rational, Result, StreamKind, Timestamp};
use std::sync::Arc;

/// How [`Demuxer::seek`] lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekMode {
    /// The nearest random-access point at or before the time. The caller decodes forward and
    /// drops frames before the target to get an exact seek.
    Keyframe,
    /// Same position as `Keyframe`, but the demuxer also reports where the target sits in
    /// [`Demuxer::seek`]'s return value so the caller knows how far to decode forward.
    Exact,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    /// Sample aspect ratio; 1/1 when the file doesn't say.
    pub sar: Rational,
    /// Frames / duration; zero when unknown.
    pub avg_frame_rate: Rational,
    pub colour: ColourInfo,
    /// `Some(true)` top field first, `Some(false)` bottom first; `None` progressive/unknown.
    pub interlaced_tff: Option<bool>,
    /// Display rotation in clockwise quarter turns (phone footage).
    pub rotation: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: Option<u16>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamInfo {
    pub index: usize,
    pub kind: StreamKind,
    pub codec: CodecId,
    /// The container's own code for the codec (`avc1`, `apch`, `AVdh`, ...).
    pub codec_tag: Option<String>,
    pub time_base: Rational,
    pub duration: Option<Timestamp>,
    /// Number of packets, when the container knows.
    pub packets: Option<u64>,
    /// Codec configuration in the form the decoder wants (`avcC`, `hvcC`, AudioSpecificConfig, ...).
    pub extradata: Vec<u8>,
    pub language: Option<String>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
    /// For timecode streams: the first timecode, `HH:MM:SS:FF` (`;` for drop-frame).
    pub start_timecode: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub container: ContainerKind,
    pub duration: Option<Timestamp>,
    pub streams: Vec<StreamInfo>,
    pub metadata: Vec<(String, String)>,
}

pub trait Demuxer: Send {
    fn info(&self) -> &MediaInfo;

    /// The next packet, in interleaved (decode time) order across streams; `None` at the end.
    fn read_packet(&mut self) -> Result<Option<Packet>>;

    /// Repositions every stream so that `stream` restarts at the random-access point at or before
    /// `t`. Returns the target time on the stream's time base for [`SeekMode::Exact`], so the
    /// caller can decode forward and drop frames up to it.
    fn seek(&mut self, stream: usize, t: Timestamp, mode: SeekMode) -> Result<Timestamp>;
}

/// A demuxer whose panics (bugs triggered by damaged files) become errors.
struct Guarded(Box<dyn Demuxer>);

impl Demuxer for Guarded {
    fn info(&self) -> &MediaInfo {
        self.0.info()
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        ketkino_core::guard("demuxer", || self.0.read_packet())
    }
    fn seek(&mut self, stream: usize, t: Timestamp, mode: SeekMode) -> Result<Timestamp> {
        ketkino_core::guard("demuxer", || self.0.seek(stream, t, mode))
    }
}

/// Opens a demuxer, picking the container from the content.
pub fn open(source: Arc<dyn ByteSource>) -> Result<Box<dyn Demuxer>> {
    let d = ketkino_core::guard("demuxer", || open_unguarded(source))?;
    Ok(Box::new(Guarded(d)))
}

fn open_unguarded(source: Arc<dyn ByteSource>) -> Result<Box<dyn Demuxer>> {
    match sniff(source.as_ref())? {
        ContainerKind::Mp4 | ContainerKind::Mov => Ok(Box::new(mp4::Mp4Demuxer::open(source)?)),
        ContainerKind::Matroska | ContainerKind::WebM => Ok(Box::new(mkv::MkvDemuxer::open(source)?)),
        ContainerKind::MpegTs | ContainerKind::MpegPs => Ok(Box::new(mpegts::MpegTsDemuxer::open(source)?)),
        ContainerKind::Mxf => Ok(Box::new(mxf::MxfDemuxer::open(source)?)),
        ContainerKind::Mp3 => Ok(Box::new(mp3::Mp3Demuxer::open(source)?)),
        ContainerKind::Flac => Ok(Box::new(flac::FlacDemuxer::open(source)?)),
        ContainerKind::Aiff => Ok(Box::new(aiff::AiffDemuxer::open(source)?)),
        ContainerKind::Ogg => Ok(Box::new(ogg::OggDemuxer::open(source)?)),
        ContainerKind::Wav => Ok(Box::new(wav::WavDemuxer::open(source)?)),
        ContainerKind::AnnexB => Ok(Box::new(annexb::AnnexBDemuxer::open(source)?)),
        other => Err(ketkino_core::Error::unsupported(format!("{} demuxing isn't implemented yet", other.name()))),
    }
}
