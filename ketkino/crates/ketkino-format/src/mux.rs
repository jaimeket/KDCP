//! Muxers: the writing side of the containers (MP4, MOV, Matroska, WAV, MXF OP1a).
//!
//! A muxer is told its streams first ([`Muxer::add_stream`]), then handed packets in decode-time
//! order across streams (the caller interleaves), then finished. The file is only started at the
//! first packet, so everything about the streams is known when headers are written.

use crate::{ContainerKind, StreamInfo};
use filmcraft_isobmff as iso;
use ketkino_core::{CodecId, Error, Packet, Rational, Result, StreamKind};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// A stream to write: what the demuxers and encoders already describe, plus what only a muxer needs.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct StreamParams {
    pub info: StreamInfo,
    /// Time before the first presented sample that the container must skip, in `info.time_base`
    /// ticks: AAC's priming samples, or a video's reorder delay (first pts - first dts).
    pub start_offset: i64,
}

impl StreamParams {
    pub fn new(info: StreamInfo) -> Self {
        StreamParams { info, start_offset: 0 }
    }

    /// The offset a stream needs, from its first packet: what comes before the first presented
    /// sample, either because decoding starts earlier (B-frames: pts after dts) or because the
    /// first samples are encoder delay (negative times).
    pub fn with_first_packet(info: StreamInfo, first: &Packet) -> Self {
        let (dts, pts) = (first.dts.or(first.pts), first.pts.or(first.dts));
        let off = match (dts, pts) {
            (Some(d), Some(p)) => (p.value - d.value).max(-d.value).max(0),
            _ => 0,
        };
        StreamParams { info, start_offset: off }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MuxOptions {
    /// MP4/MOV: put `moov` before the media data (needed for streaming; costs a pass over the file).
    pub faststart: bool,
    /// Text tags (`title`, `comment`, `encoder`, ...).
    pub metadata: Vec<(String, String)>,
}

pub trait Muxer: Send {
    /// Declares a stream; returns the index packets use. Before the first packet only.
    fn add_stream(&mut self, params: &StreamParams) -> Result<usize>;
    /// Writes one packet. Packets of all streams arrive in decode-time order. `dts`, `pts` and
    /// `duration` are in the stream's time base.
    fn write_packet(&mut self, packet: &Packet) -> Result<()>;
    /// Tells the muxer how long a stream's presented part is, once that is known (after the last
    /// packet): containers with edit lists use it to cut encoder padding at the end.
    fn set_duration(&mut self, _stream: usize, _duration: ketkino_core::Timestamp) -> Result<()> {
        Ok(())
    }
    /// Finishes the file (tables, indexes, sizes).
    fn finish(self: Box<Self>) -> Result<()>;
}

/// Creates `path` as a `kind` file.
pub fn create(path: &Path, kind: ContainerKind, opts: MuxOptions) -> Result<Box<dyn Muxer>> {
    match kind {
        ContainerKind::Mp4 | ContainerKind::Mov => Ok(Box::new(Mp4Muxer::create(path, kind, opts)?)),
        ContainerKind::Matroska | ContainerKind::WebM => Ok(Box::new(MkvMuxer::create(path, kind, opts)?)),
        ContainerKind::Wav => Ok(Box::new(WavMuxer::create(path, opts)?)),
        ContainerKind::Mxf => Ok(Box::new(MxfMuxer::create(path)?)),
        ContainerKind::Png | ContainerKind::Tiff | ContainerKind::Dpx => Ok(Box::new(ImageSequenceMuxer::create(path, &opts)?)),
        other => Err(Error::unsupported(format!("writing {} files", other.name()))),
    }
}

/// Picks a container from a file name's extension.
pub fn container_for_extension(path: &Path) -> Option<ContainerKind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" | "m4a" => Some(ContainerKind::Mp4),
        "mov" | "qt" => Some(ContainerKind::Mov),
        "mkv" | "mka" => Some(ContainerKind::Matroska),
        "webm" => Some(ContainerKind::WebM),
        "wav" | "bwf" => Some(ContainerKind::Wav),
        "mxf" => Some(ContainerKind::Mxf),
        "png" => Some(ContainerKind::Png),
        "tif" | "tiff" => Some(ContainerKind::Tiff),
        "dpx" => Some(ContainerKind::Dpx),
        _ => None,
    }
}

fn map_iso(e: iso::Error) -> Error {
    match e {
        iso::Error::Io(e) => Error::Io(e),
        iso::Error::Unsupported(m) => Error::Unsupported(m),
        other => Error::Invalid(other.to_string()),
    }
}

/// `value` ticks of `tb` as ticks of `1 / timescale` seconds.
fn ticks(value: i64, tb: Rational, timescale: u32) -> i64 {
    let n = value as i128 * tb.num as i128 * timescale as i128;
    let d = tb.den as i128;
    ((n + if n >= 0 { d / 2 } else { -(d / 2) }) / d) as i64
}

// ---------------------------------------------------------------- MP4 / MOV

struct Mp4Track {
    index: usize,
    timescale: u32,
    time_base: Rational,
    /// Decode time of the previous packet, to fill in a missing duration.
    kind: StreamKind,
    pcm: bool,
}

pub struct Mp4Muxer {
    kind: ContainerKind,
    opts: MuxOptions,
    path: std::path::PathBuf,
    streams: Vec<StreamParams>,
    writer: Option<iso::Mp4Writer<File>>,
    tracks: Vec<Mp4Track>,
    durations: Vec<Option<ketkino_core::Timestamp>>,
}

impl Mp4Muxer {
    pub fn create(path: &Path, kind: ContainerKind, opts: MuxOptions) -> Result<Self> {
        // Fail now if the file can't be created, not at the first packet.
        File::create(path)?;
        Ok(Mp4Muxer { kind, opts, path: path.to_path_buf(), streams: Vec::new(), writer: None, tracks: Vec::new(), durations: Vec::new() })
    }

    fn start(&mut self) -> Result<()> {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&self.path)?;
        let brand = if self.kind == ContainerKind::Mov { iso::Brand::Mov } else { iso::Brand::Mp4 };
        let mut wo = iso::WriterOptions::new(brand);
        wo.metadata = self.opts.metadata.iter().map(|(k, v)| (tag_key(k), v.clone())).collect();
        let mut w = iso::Mp4Writer::new(file, wo).map_err(map_iso)?;
        for sp in self.streams.iter() {
            let tb = sp.info.time_base;
            let timescale = match sp.info.kind {
                // PCM must have one tick per sample frame.
                StreamKind::Audio => sp.info.audio.as_ref().map_or(tb.den as u32, |a| a.sample_rate),
                _ => tb.den as u32,
            };
            let mut cfg = iso::TrackConfig::new(sample_entry(&sp.info, self.kind)?, timescale.max(1));
            if let Some(l) = &sp.info.language {
                cfg.language = l.clone();
            }
            if sp.start_offset != 0 {
                cfg.media_start = Some(ticks(sp.start_offset, tb, timescale));
            }
            let track = w.add_track(cfg).map_err(map_iso)?;
            let pcm = matches!(sp.info.codec, CodecId::Pcm { .. });
            if sp.info.kind == StreamKind::Video
                && let Some(tc) = sp.info.start_timecode.as_deref()
                && let Some((cfgtc, start)) = timecode_track(tc, sp.info.video.as_ref().map(|v| v.avg_frame_rate))
            {
                w.add_timecode_track(track, cfgtc, start).map_err(map_iso)?;
            }
            self.tracks.push(Mp4Track { index: track, timescale, time_base: tb, kind: sp.info.kind, pcm });
        }
        self.writer = Some(w);
        Ok(())
    }
}

fn tag_key(k: &str) -> String {
    match k {
        "title" => "©nam".into(),
        "comment" => "©cmt".into(),
        "encoder" => "©too".into(),
        "artist" => "©ART".into(),
        other => other.into(),
    }
}

/// `HH:MM:SS:FF` (or `;` before FF for drop frame) to a QuickTime timecode track config.
fn timecode_track(tc: &str, fps: Option<Rational>) -> Option<(iso::TimecodeConfig, u32)> {
    let drop = tc.contains(';');
    let parts: Vec<u32> = tc.split([':', ';']).map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [h, m, s, f] = parts[..] else { return None };
    let fps = fps.filter(|r| r.num > 0 && r.den > 0)?;
    let nominal = (fps.num + fps.den / 2) / fps.den;
    let nominal = nominal.max(1) as u32;
    let mut frames = ((h * 60 + m) * 60 + s) * nominal + f;
    if drop && nominal >= 30 {
        let total_minutes = h * 60 + m;
        let dropped = (nominal / 30) * 2;
        frames -= dropped * (total_minutes - total_minutes / 10);
    }
    let cfg = iso::TimecodeConfig {
        flags: u32::from(drop),
        timescale: fps.num as u32,
        frame_duration: fps.den as u32,
        frames_per_second: nominal as u8,
        start_frame: None,
        name: None,
    };
    Some((cfg, frames))
}

fn colour_box(c: &ketkino_core::ColourInfo) -> Option<iso::ColorInfo> {
    let (p, t, m) = c.to_h273();
    if (p, t, m) == (2, 2, 2) && c.range == ketkino_core::ColourRange::Unspecified {
        return None;
    }
    Some(iso::ColorInfo::Nclx { primaries: p, transfer: t, matrix: m, full_range: c.range == ketkino_core::ColourRange::Full })
}

fn sample_entry(info: &StreamInfo, kind: ContainerKind) -> Result<iso::SampleEntry> {
    let video = info.video.as_ref();
    let (w, h) = video.map_or((0, 0), |v| (v.width as u16, v.height as u16));
    let tag = |default: &[u8; 4]| {
        let t = info.codec_tag.as_deref().map(str::as_bytes).filter(|t| t.len() == 4).map(|t| [t[0], t[1], t[2], t[3]]);
        iso::FourCc(t.unwrap_or(*default))
    };
    let mut entry = match &info.codec {
        CodecId::H264 => iso::SampleEntry::avc(iso::AvcConfig::parse(&info.extradata).map_err(map_iso)?, w, h),
        CodecId::Hevc => iso::SampleEntry::hevc(iso::HevcConfig::parse(&info.extradata).map_err(map_iso)?, w, h),
        CodecId::ProRes => iso::SampleEntry::prores(tag(b"apch"), w, h),
        CodecId::Dnxhd => iso::SampleEntry::dnx(tag(b"AVdh"), w, h),
        CodecId::Mjpeg => iso::SampleEntry::jpeg(w, h),
        CodecId::Aac => {
            let a = info.audio.as_ref().ok_or_else(|| Error::invalid("AAC stream without audio info"))?;
            iso::SampleEntry::aac(info.extradata.clone(), a.channels as u32, a.sample_rate)
        }
        CodecId::Pcm { bits, float, big_endian, signed } => {
            let a = info.audio.as_ref().ok_or_else(|| Error::invalid("PCM stream without audio info"))?;
            iso::SampleEntry::pcm(iso::PcmConfig {
                bits: *bits as u16,
                float: *float,
                big_endian: *big_endian,
                signed: *signed,
                channels: a.channels as u32,
                sample_rate: a.sample_rate as f64,
            })
        }
        other => return Err(Error::unsupported(format!("{} in {}", other.name(), if kind == ContainerKind::Mov { "MOV" } else { "MP4" }))),
    };
    if let (Some(v), Some(vp)) = (video, entry.video.as_mut()) {
        vp.color = colour_box(&v.colour);
        vp.mastering_display = v.colour.mastering.map(|m| iso::MasteringDisplay {
            primaries: m.primaries.map(|p| (p[0], p[1])),
            white_point: (m.white_point[0], m.white_point[1]),
            max_luminance: m.max_luminance,
            min_luminance: m.min_luminance,
        });
        vp.content_light = v.colour.max_cll;
        if v.sar != Rational::new(1, 1) && v.sar.num > 0 {
            vp.pixel_aspect = Some((v.sar.num as u32, v.sar.den as u32));
        }
        if let Some(tff) = v.interlaced_tff {
            vp.field_info = Some(iso::FieldInfo { fields: 2, detail: if tff { 9 } else { 14 } });
        }
    }
    Ok(entry)
}

impl Muxer for Mp4Muxer {
    fn add_stream(&mut self, params: &StreamParams) -> Result<usize> {
        if self.writer.is_some() {
            return Err(Error::invalid("streams must be added before the first packet"));
        }
        self.streams.push(params.clone());
        self.durations.push(None);
        Ok(self.streams.len() - 1)
    }

    fn set_duration(&mut self, stream: usize, duration: ketkino_core::Timestamp) -> Result<()> {
        *self.durations.get_mut(stream).ok_or_else(|| Error::invalid("no such stream"))? = Some(duration);
        Ok(())
    }

    fn write_packet(&mut self, p: &Packet) -> Result<()> {
        if self.writer.is_none() {
            self.start()?;
        }
        let t = self.tracks.get(p.stream).ok_or_else(|| Error::invalid("packet for an unknown stream"))?;
        let dts = p.dts.or(p.pts).ok_or_else(|| Error::invalid("packet without a timestamp"))?;
        let pts = p.pts.unwrap_or(dts);
        let duration = p.duration.map_or(0, |d| ticks(d.value, d.time_base, t.timescale));
        // Composition offset in the track's ticks.
        let cts = ticks(pts.value - dts.value, t.time_base, t.timescale);
        let sample = iso::WriteSample {
            data: &p.data,
            duration: duration.clamp(0, u32::MAX as i64) as u32,
            composition_offset: cts.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            is_sync: p.keyframe || t.pcm || t.kind == StreamKind::Audio,
        };
        let idx = t.index;
        self.writer.as_mut().map_or(Ok(()), |w| w.write_sample(idx, sample)).map_err(map_iso)
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        if self.writer.is_none() {
            self.start()?;
        }
        let mut w = self.writer.take().ok_or_else(|| Error::invalid("nothing to finish"))?;
        // Edit lists with the exact presented length (movie timescale is 1000).
        for (i, t) in self.tracks.iter().enumerate() {
            let Some(d) = self.durations.get(i).copied().flatten() else { continue };
            let off = ticks(self.streams[i].start_offset, t.time_base, t.timescale);
            let seg = ticks(d.value, d.time_base, 1000).max(0) as u64;
            w.set_edits(i, vec![iso::Edit { segment_duration: seg, media_time: off, media_rate: 0x0001_0000 }]).map_err(map_iso)?;
        }
        let mut f = if self.opts.faststart { w.finish_faststart().map_err(map_iso)? } else { w.finish().map_err(map_iso)? };
        f.flush()?;
        Ok(())
    }
}

// ------------------------------------------------------------------ Matroska

pub struct MkvMuxer {
    kind: ContainerKind,
    opts: MuxOptions,
    path: std::path::PathBuf,
    streams: Vec<StreamParams>,
    writer: Option<ketkino_mkv::Writer>,
}

/// A thin alias module so the Matroska writer's types stay in one place.
mod ketkino_mkv {
    pub use filmcraft_matroska::{MkvWriter, MuxOptions, TrackSpec};
    pub type Writer = MkvWriter<std::io::BufWriter<std::fs::File>>;
}

impl MkvMuxer {
    pub fn create(path: &Path, kind: ContainerKind, opts: MuxOptions) -> Result<Self> {
        File::create(path)?;
        Ok(MkvMuxer { kind, opts, path: path.to_path_buf(), streams: Vec::new(), writer: None })
    }

    fn start(&mut self) -> Result<()> {
        use filmcraft_matroska::TrackKind as K;
        let mut specs = Vec::new();
        for sp in &self.streams {
            let i = &sp.info;
            let (kind, id) = match &i.codec {
                CodecId::H264 => (K::Video, "V_MPEG4/ISO/AVC"),
                CodecId::Hevc => (K::Video, "V_MPEGH/ISO/HEVC"),
                CodecId::Vp9 => (K::Video, "V_VP9"),
                CodecId::Av1 => (K::Video, "V_AV1"),
                CodecId::ProRes => (K::Video, "V_PRORES"),
                CodecId::Aac => (K::Audio, "A_AAC"),
                CodecId::Opus => (K::Audio, "A_OPUS"),
                CodecId::Flac => (K::Audio, "A_FLAC"),
                CodecId::Pcm { float: true, .. } => (K::Audio, "A_PCM/FLOAT/IEEE"),
                CodecId::Pcm { big_endian: true, .. } => (K::Audio, "A_PCM/INT/BIG"),
                CodecId::Pcm { .. } => (K::Audio, "A_PCM/INT/LIT"),
                other => return Err(Error::unsupported(format!("{} in Matroska", other.name()))),
            };
            let mut t = ketkino_mkv::TrackSpec::new(kind, id);
            t.codec_private = i.extradata.clone();
            t.language = i.language.clone();
            if let Some(v) = &i.video {
                t.video_size = Some((v.width, v.height));
                if v.avg_frame_rate.num > 0 {
                    t.default_duration_ns = Some((1_000_000_000i128 * v.avg_frame_rate.den as i128 / v.avg_frame_rate.num as i128) as u64);
                }
            }
            if let Some(a) = &i.audio {
                t.audio = Some((a.sample_rate as f64, a.channels as u64, a.bits_per_sample.map(u64::from)));
                if i.codec == CodecId::Opus {
                    t.codec_delay_ns = (sp.start_offset.max(0) as u128 * 1_000_000_000 / a.sample_rate.max(1) as u128) as u64;
                    t.seek_pre_roll_ns = 80_000_000;
                }
            }
            specs.push(t);
        }
        let file = BufWriter::new(OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&self.path)?);
        let mo = ketkino_mkv::MuxOptions {
            doc_type: if self.kind == ContainerKind::WebM { "webm" } else { "matroska" }.into(),
            title: self.opts.metadata.iter().find(|(k, _)| k == "title").map(|(_, v)| v.clone()),
            writing_app: "ketkino".into(),
            ..Default::default()
        };
        self.writer = Some(ketkino_mkv::Writer::new(file, specs, mo).map_err(|e| Error::Invalid(e.to_string()))?);
        Ok(())
    }
}

impl Muxer for MkvMuxer {
    fn add_stream(&mut self, params: &StreamParams) -> Result<usize> {
        if self.writer.is_some() {
            return Err(Error::invalid("streams must be added before the first packet"));
        }
        self.streams.push(params.clone());
        Ok(self.streams.len() - 1)
    }

    fn write_packet(&mut self, p: &Packet) -> Result<()> {
        if self.writer.is_none() {
            self.start()?;
        }
        let pts = p.pts.or(p.dts).ok_or_else(|| Error::invalid("packet without a timestamp"))?;
        let ns = |t: ketkino_core::Timestamp| t.rescale(Rational::new(1, 1_000_000_000)).value;
        let dur = p.duration.map(|d| ns(d).max(0) as u64);
        let sp = self.streams.get(p.stream).ok_or_else(|| Error::invalid("packet for an unknown stream"))?;
        let w = self.writer.as_mut().ok_or_else(|| Error::invalid("muxer not started"))?;
        w.write_frame(p.stream, ns(pts), p.keyframe || sp.info.kind == StreamKind::Audio, &p.data, dur).map_err(|e| Error::Invalid(e.to_string()))
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        if self.writer.is_none() {
            self.start()?;
        }
        let w = self.writer.take().ok_or_else(|| Error::invalid("nothing to finish"))?;
        w.finish().map_err(|e| Error::Invalid(e.to_string()))?.flush()?;
        Ok(())
    }
}

// ----------------------------------------------------------------------- WAV

/// WAV / Broadcast Wave: PCM only. Sizes are patched when the file is finished.
pub struct WavMuxer {
    opts: MuxOptions,
    file: BufWriter<File>,
    stream: Option<StreamParams>,
    data_bytes: u64,
    started: bool,
    header_end: u64,
}

impl WavMuxer {
    pub fn create(path: &Path, opts: MuxOptions) -> Result<Self> {
        Ok(WavMuxer { opts, file: BufWriter::new(File::create(path)?), stream: None, data_bytes: 0, started: false, header_end: 0 })
    }

    fn start(&mut self) -> Result<()> {
        let sp = self.stream.as_ref().ok_or_else(|| Error::invalid("a WAV file needs one audio stream"))?;
        let a = sp.info.audio.as_ref().ok_or_else(|| Error::invalid("not an audio stream"))?;
        let CodecId::Pcm { bits, float, big_endian, .. } = sp.info.codec else { return Err(Error::unsupported("WAV holds PCM only")) };
        if big_endian && bits > 8 {
            return Err(Error::unsupported("big-endian PCM in WAV"));
        }
        let (ch, rate, bytes) = (a.channels, a.sample_rate, bits as u32 / 8);
        let extensible = ch > 2 || bits > 16;
        let tag: u16 = if float { 3 } else { 1 };
        let f = &mut self.file;
        f.write_all(b"RIFF\0\0\0\0WAVE")?;
        // bext (Broadcast Wave), when a time reference or description was given.
        let get = |k: &str| self.opts.metadata.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        if let Some(tr) = get("time_reference").and_then(|v| v.parse::<u64>().ok()) {
            let mut b = vec![0u8; 602];
            let desc = get("description").unwrap_or_default();
            b[..desc.len().min(256)].copy_from_slice(&desc.as_bytes()[..desc.len().min(256)]);
            let orig = get("originator").unwrap_or_else(|| "ketkino".into());
            b[256..256 + orig.len().min(32)].copy_from_slice(&orig.as_bytes()[..orig.len().min(32)]);
            b[338..346].copy_from_slice(&tr.to_le_bytes());
            b[346..348].copy_from_slice(&1u16.to_le_bytes()); // BWF version
            f.write_all(b"bext")?;
            f.write_all(&(b.len() as u32).to_le_bytes())?;
            f.write_all(&b)?;
        }
        f.write_all(b"fmt ")?;
        f.write_all(&(if extensible { 40u32 } else { 16 }).to_le_bytes())?;
        f.write_all(&(if extensible { 0xFFFEu16 } else { tag }).to_le_bytes())?;
        f.write_all(&ch.to_le_bytes())?;
        f.write_all(&rate.to_le_bytes())?;
        f.write_all(&(rate * ch as u32 * bytes).to_le_bytes())?;
        f.write_all(&((ch as u32 * bytes) as u16).to_le_bytes())?;
        f.write_all(&(bits as u16).to_le_bytes())?;
        if extensible {
            f.write_all(&22u16.to_le_bytes())?;
            f.write_all(&(bits as u16).to_le_bytes())?;
            let mask: u32 = match ch {
                1 => 0x4,
                2 => 0x3,
                4 => 0x33,
                6 => 0x3F,
                8 => 0x63F,
                n => (1u32 << n.min(31)) - 1,
            };
            f.write_all(&mask.to_le_bytes())?;
            // KSDATAFORMAT_SUBTYPE_PCM / IEEE_FLOAT: the format tag then the fixed GUID tail.
            f.write_all(&tag.to_le_bytes())?;
            f.write_all(&[0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71])?;
        }
        f.write_all(b"data\0\0\0\0")?;
        self.header_end = f.stream_position()?;
        self.started = true;
        Ok(())
    }
}

impl Muxer for WavMuxer {
    fn add_stream(&mut self, params: &StreamParams) -> Result<usize> {
        if self.stream.is_some() {
            return Err(Error::unsupported("WAV holds one stream"));
        }
        self.stream = Some(params.clone());
        Ok(0)
    }

    fn write_packet(&mut self, p: &Packet) -> Result<()> {
        if !self.started {
            self.start()?;
        }
        self.file.write_all(&p.data)?;
        self.data_bytes += p.data.len() as u64;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        if !self.started {
            self.start()?;
        }
        if self.data_bytes % 2 == 1 {
            self.file.write_all(&[0])?; // chunks are word aligned
        }
        let end = self.file.stream_position()?;
        let riff = (end - 8).min(u32::MAX as u64) as u32;
        let data = self.data_bytes.min(u32::MAX as u64) as u32;
        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&riff.to_le_bytes())?;
        self.file.seek(SeekFrom::Start(self.header_end - 4))?;
        self.file.write_all(&data.to_le_bytes())?;
        self.file.flush()?;
        Ok(())
    }
}

// -------------------------------------------------------------------- MXF OP1a

/// MXF OP1a with one picture track (ProRes or DNxHR, frame wrapped) and any number of PCM sound
/// tracks (BWF mapping). The writer interleaves picture and sound per edit unit itself, so packets
/// may arrive in any order across streams.
pub struct MxfMuxer {
    path: std::path::PathBuf,
    streams: Vec<StreamParams>,
    writer: Option<filmcraft_mxf::MxfWriter<BufWriter<File>>>,
    /// Stream index -> the writer's sound track number.
    sound: Vec<Option<usize>>,
    /// Sound packets that arrived before the first picture (the picture's header names the DNx
    /// compression id the file needs up front).
    held: Vec<Packet>,
}

fn map_mxf(e: std::io::Error) -> Error {
    Error::Io(e)
}

impl MxfMuxer {
    pub fn create(path: &Path) -> Result<Self> {
        File::create(path)?;
        Ok(MxfMuxer { path: path.to_path_buf(), streams: Vec::new(), writer: None, sound: Vec::new(), held: Vec::new() })
    }

    fn start(&mut self, first: &Packet) -> Result<()> {
        use filmcraft_mxf as mxf;
        let video = self.streams.iter().find(|s| s.info.kind == StreamKind::Video).ok_or_else(|| Error::invalid("an MXF file needs a video stream"))?;
        let v = video.info.video.as_ref().ok_or_else(|| Error::invalid("video stream without video info"))?;
        let rate = Rational::new(v.avg_frame_rate.num, v.avg_frame_rate.den);
        if rate.num <= 0 || rate.den <= 0 {
            return Err(Error::invalid("an MXF file needs the video frame rate"));
        }
        let edit_rate = mxf::Rational::new(rate.num as i32, rate.den as i32);
        let coding = match &video.info.codec {
            CodecId::ProRes => {
                let tag = video.info.codec_tag.as_deref().unwrap_or("apch");
                let profile = match tag {
                    "apco" => 1,
                    "apcs" => 2,
                    "apcn" => 3,
                    "apch" => 4,
                    "ap4h" => 5,
                    "ap4x" => 6,
                    t => return Err(Error::unsupported(format!("ProRes flavour {t} in MXF"))),
                };
                mxf::PictureCoding::ProRes { profile }
            }
            CodecId::Dnxhd => {
                // the compression id is in the frame header, after the 0x28 byte prefix
                let cid = Some(first)
                    .and_then(|p| p.data.get(0x28..0x2C))
                    .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                    .ok_or_else(|| Error::invalid("the first packet must be a DNx frame"))?;
                mxf::PictureCoding::Vc3 { cid }
            }
            other => return Err(Error::unsupported(format!("{} in MXF", other.name()))),
        };
        let name = self.path.file_name().and_then(|n| n.to_str()).unwrap_or("ketkino").to_string();
        let seed = format!("{}:{}", self.path.display(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        let mut cfg = mxf::WriterConfig::new(mxf::Pattern::Op1a, edit_rate, mxf::PackageIds::from_seed(&seed, &name));
        let mut pic = mxf::PictureDesc::new(coding, v.width, v.height);
        pic.color = match v.colour.transfer {
            ketkino_core::TransferFunction::Pq => mxf::ColorSpace::Rec2020Pq,
            ketkino_core::TransferFunction::Hlg => mxf::ColorSpace::Rec2020Hlg,
            _ => mxf::ColorSpace::Rec709,
        };
        cfg.picture = Some(pic);
        cfg.modified = mxf::Timestamp::from_unix(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64));
        if let Some((tc, frames)) = video.info.start_timecode.as_deref().and_then(|t| timecode_track(t, Some(rate))) {
            cfg.timecode = Some(mxf::StartTimecode { frames: i64::from(frames), rate: edit_rate, drop_frame: tc.flags & 1 != 0 });
        }
        self.sound = vec![None; self.streams.len()];
        for (i, s) in self.streams.iter().enumerate() {
            if s.info.kind != StreamKind::Audio {
                continue;
            }
            let a = s.info.audio.as_ref().ok_or_else(|| Error::invalid("audio stream without audio info"))?;
            let CodecId::Pcm { bits, float: false, big_endian: false, .. } = s.info.codec else {
                return Err(Error::unsupported("MXF holds little-endian integer PCM sound only"));
            };
            self.sound[i] = Some(cfg.sound.len());
            cfg.sound.push(mxf::SoundDesc { sample_rate: a.sample_rate, channels: u32::from(a.channels), bits: u32::from(bits) });
        }
        let file = BufWriter::new(OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&self.path)?);
        self.writer = Some(mxf::MxfWriter::new(file, cfg).map_err(map_mxf)?);
        Ok(())
    }
}

impl Muxer for MxfMuxer {
    fn add_stream(&mut self, params: &StreamParams) -> Result<usize> {
        if self.writer.is_some() {
            return Err(Error::invalid("streams must be added before the first packet"));
        }
        if params.info.kind == StreamKind::Video && self.streams.iter().any(|s| s.info.kind == StreamKind::Video) {
            return Err(Error::unsupported("an MXF OP1a file holds one picture track here"));
        }
        self.streams.push(params.clone());
        Ok(self.streams.len() - 1)
    }

    fn write_packet(&mut self, p: &Packet) -> Result<()> {
        if self.writer.is_none() {
            if self.streams.get(p.stream).map(|s| s.info.kind) != Some(StreamKind::Video) {
                self.held.push(p.clone());
                return Ok(());
            }
            self.start(p)?;
            for h in std::mem::take(&mut self.held) {
                self.put(&h)?;
            }
        }
        self.put(p)
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        let Some(w) = self.writer.take() else { return Err(Error::invalid("an MXF file needs a video packet")) };
        let mut file = w.finish().map_err(map_mxf)?;
        file.flush()?;
        Ok(())
    }
}

impl MxfMuxer {
    fn put(&mut self, p: &Packet) -> Result<()> {
        let w = self.writer.as_mut().ok_or_else(|| Error::invalid("MXF writer not started"))?;
        match (self.streams.get(p.stream).map(|s| s.info.kind), self.sound.get(p.stream).copied().flatten()) {
            (Some(StreamKind::Video), _) => w.push_picture(&p.data, filmcraft_mxf::FrameInfo::intra()).map_err(map_mxf),
            (Some(StreamKind::Audio), Some(track)) => w.push_sound(track, &p.data).map_err(map_mxf),
            _ => Err(Error::invalid("packet for an unknown stream")),
        }
    }
}

// -------------------------------------------------------- still-image sequences

/// A numbered sequence of image files, one packet each. The output name carries a printf-style
/// counter (`frame_%06d.png`); a name without one holds a single image.
pub struct ImageSequenceMuxer {
    pattern: String,
    next: u64,
    started: bool,
}

impl ImageSequenceMuxer {
    pub fn create(path: &Path, opts: &MuxOptions) -> Result<Self> {
        let pattern = path.to_str().ok_or_else(|| Error::invalid("the output name is not valid UTF-8"))?.to_string();
        let start = opts.metadata.iter().find(|(k, _)| k == "start_number").and_then(|(_, v)| v.parse().ok()).unwrap_or(1);
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        Ok(ImageSequenceMuxer { pattern, next: start, started: false })
    }

    /// `pattern` with its `%d` / `%0Nd` replaced by `n`; `None` when it has no counter.
    fn name(pattern: &str, n: u64) -> Option<String> {
        let at = pattern.find('%')?;
        let rest = &pattern[at + 1..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !rest[digits.len()..].starts_with('d') {
            return None;
        }
        let width = digits.trim_start_matches('0').parse::<usize>().unwrap_or(0).max(if digits.starts_with('0') { digits.len() } else { 0 });
        let num = if digits.starts_with('0') { format!("{n:0width$}") } else { format!("{n}") };
        Some(format!("{}{}{}", &pattern[..at], num, &rest[digits.len() + 1..]))
    }
}

impl Muxer for ImageSequenceMuxer {
    fn add_stream(&mut self, params: &StreamParams) -> Result<usize> {
        if self.started || params.info.kind != StreamKind::Video {
            return Err(Error::invalid("an image sequence has one video stream"));
        }
        self.started = true;
        Ok(0)
    }

    fn write_packet(&mut self, p: &Packet) -> Result<()> {
        let name = match Self::name(&self.pattern, self.next) {
            Some(n) => n,
            None if self.next == 1 || self.next == 0 => self.pattern.clone(),
            None => return Err(Error::invalid("more than one image needs a counter in the name, like frame_%06d.png")),
        };
        std::fs::write(name, &p.data)?;
        self.next += 1;
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod sequence_tests {
    use super::ImageSequenceMuxer as M;

    #[test]
    fn counter_names() {
        assert_eq!(M::name("a/f_%06d.png", 12).as_deref(), Some("a/f_000012.png"));
        assert_eq!(M::name("f%d.dpx", 7).as_deref(), Some("f7.dpx"));
        assert_eq!(M::name("f%03d_x.tif", 1234).as_deref(), Some("f1234_x.tif"));
        assert_eq!(M::name("f.png", 1), None);
        assert_eq!(M::name("100%.png", 1), None);
    }
}
