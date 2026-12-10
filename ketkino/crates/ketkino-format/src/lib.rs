//! Containers: the libavformat of Ketkino.
//!
//! [`open`] sniffs the bytes (never the extension) and returns a [`Demuxer`].

mod ac3info;
mod aiff;
mod annexb;
mod bitstream;
mod caf;
mod flac;
mod image;
mod mkv;
mod mp3;
mod mp4;
mod mpegts;
mod mux;
mod mxf;
mod ogg;
mod probe;
mod rawaudio;
mod wav;

pub use ac3info::{ac3_info, ac3_mask};

/// A sound stream's codec and profile, as a person reads them: "AAC LC", "HE-AAC v2", "AC-3",
/// "E-AC-3", "PCM 24-bit", "MP3". AAC's profile comes from its AudioSpecificConfig; raw ADTS has
/// none in the stream info, so it says "AAC" (an implicit HE-AAC stream shows only when
/// decoding, by its doubled sample rate).
pub fn codec_label(s: &StreamInfo) -> String {
    match &s.codec {
        CodecId::Aac => {
            if let Some((_, ps)) = mp4::sbr_rate(&s.extradata) {
                return if ps { "HE-AAC v2" } else { "HE-AAC" }.into();
            }
            match s.extradata.first().map(|b| b >> 3) {
                Some(1) => "AAC Main",
                Some(2) => "AAC LC",
                Some(3) => "AAC SSR",
                Some(4) => "AAC LTP",
                Some(23) => "AAC LD",
                Some(39) => "AAC ELD",
                _ => "AAC",
            }
            .into()
        }
        CodecId::Ac3 => "AC-3".into(),
        CodecId::Eac3 => "E-AC-3".into(),
        CodecId::Mp3 => "MP3".into(),
        CodecId::Mp2 => "MP2".into(),
        CodecId::Opus => "Opus".into(),
        CodecId::Vorbis => "Vorbis".into(),
        CodecId::Flac => "FLAC".into(),
        CodecId::Alac => "ALAC".into(),
        CodecId::Pcm { bits, float, .. } => format!("PCM {bits}-bit{}", if *float { " float" } else { "" }),
        c => c.name(),
    }
}
pub use image::{open_sequence, sequence_files};
pub use mux::{ImageSequenceMuxer, MkvMuxer, Mp4Muxer, MuxOptions, Muxer, MxfMuxer, StreamParams, WavMuxer, container_for_extension, create as create_muxer};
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

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: Option<u16>,
    /// Speaker positions as a WAVE_FORMAT_EXTENSIBLE mask (FL 0x1, FR 0x2, FC 0x4, LFE 0x8,
    /// BL 0x10, BR 0x20, FLC 0x40, FRC 0x80, BC 0x100, SL 0x200, SR 0x400, then the top
    /// channels), with the channels in the stream in ascending bit order. `None` when the file
    /// doesn't say; then only the count is known.
    #[serde(default)]
    pub channel_mask: Option<u32>,
    /// AC-3 / E-AC-3: what the first sync frame says (dialogue level, Lt/Rt, dual mono), when the
    /// demuxer could read it at open (raw files, MP4/MOV).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ac3: Option<Ac3Info>,
}

/// An AC-3 / E-AC-3 stream's description of itself (ETSI TS 102 366 bit stream information).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ac3Info {
    /// Dialogue level in dB below full scale (`dialnorm`; 0 counts as -31). Playback systems
    /// normalise to -31; a cinema mix is usually -27 or -31. Not applied by the decoder.
    pub dialnorm_db: i8,
    /// Stereo marked as matrix-encoded surround (Lt/Rt, `dsurmod` 2).
    pub matrix_surround: bool,
    /// Two independent mono programs (1+1, `acmod` 0): channel 1 and channel 2 are not L and R.
    pub dual_mono: bool,
    /// E-AC-3 (`bsid` 11–16).
    pub enhanced: bool,
    /// Audio coding mode (0 1+1, 1 C, 2 L R, 3 L C R, 4 L R S, 5 L C R S, 6 L R Ls Rs, 7 L C R Ls Rs).
    pub acmod: u8,
    pub lfeon: bool,
    /// E-AC-3 with joint object coding (JOC): object audio rides along with the channel bed.
    /// Decoders without an object renderer put out the bed only.
    #[serde(default)]
    pub objects: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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

    /// A hint that only these streams will be read: demuxers that can skip the others' data
    /// without reading it do so. Packets of other streams may still be returned.
    fn select(&mut self, _streams: &[usize]) {}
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
    fn select(&mut self, streams: &[usize]) {
        self.0.select(streams);
    }
}

/// Opens a file or, for a numbered still image (`shot_0001.png`), the sequence it starts, at 24 fps.
/// Use [`open_sequence`] for another frame rate.
pub fn open_path(path: &std::path::Path) -> Result<Box<dyn Demuxer>> {
    let source: Arc<dyn ByteSource> = Arc::new(ketkino_core::FileSource::open(path)?);
    if matches!(sniff(source.as_ref())?, ContainerKind::Png | ContainerKind::Jpeg | ContainerKind::Tiff | ContainerKind::Dpx) {
        let d = ketkino_core::guard("image sequence", || open_sequence(path, Rational::new(24, 1)).map(|d| Box::new(d) as Box<dyn Demuxer>))?;
        return Ok(Box::new(Guarded(d)));
    }
    open(source)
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
        ContainerKind::Ac3 => Ok(Box::new(rawaudio::RawAudioDemuxer::open_ac3(source)?)),
        ContainerKind::Caf => Ok(Box::new(caf::CafDemuxer::open(source)?)),
        ContainerKind::Adts => Ok(Box::new(rawaudio::RawAudioDemuxer::open_adts(source)?)),
        ContainerKind::Flac => Ok(Box::new(flac::FlacDemuxer::open(source)?)),
        ContainerKind::Aiff => Ok(Box::new(aiff::AiffDemuxer::open(source)?)),
        ContainerKind::Ogg => Ok(Box::new(ogg::OggDemuxer::open(source)?)),
        ContainerKind::Png | ContainerKind::Jpeg | ContainerKind::Tiff | ContainerKind::Dpx => {
            // A single image: one frame at 24 fps.
            Ok(Box::new(image::ImageDemuxer::from_sources(sniff(source.as_ref())?, vec![source], Rational::new(24, 1))?))
        }
        ContainerKind::Wav => Ok(Box::new(wav::WavDemuxer::open(source)?)),
        ContainerKind::AnnexB => Ok(Box::new(annexb::AnnexBDemuxer::open(source)?)),
        other => Err(ketkino_core::Error::unsupported(format!("{} demuxing isn't implemented yet", other.name()))),
    }
}
