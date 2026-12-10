//! Encoders: the `Encoder` trait (the same send/receive shape as decoders), the settings an
//! encoder app needs, and adapters over the FilmCraft encoders and the PCM writer.
//!
//! Video encoders want one pixel format ([`Encoder::input_video`]); the caller converts to it
//! (`ketkino-scale`). Frames must arrive in presentation order at a constant rate: the encoder
//! numbers them itself.

use crate::Frame;
use crate::audio_util::aac_order;
use ketkino_core::{AudioFrame, CodecId, ColourInfo, Error, Packet, PixelFormat, Rational, Result, SampleFormat, StreamKind, Timestamp, VideoFrame};
use ketkino_format::{AudioInfo, StreamInfo, StreamParams, VideoInfo};
use std::collections::VecDeque;

/// What to aim for.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum RateControl {
    /// The codec's usual choice (its profile's nominal rate for ProRes and DNxHR, CRF 23 for H.264).
    #[default]
    Default,
    /// Constant quality (H.264: CRF, 0 to 51, lower is better; AAC: VBR quality 1.0 to 5.0).
    Quality(f32),
    /// Constant bitrate, kbit/s.
    Cbr { kbps: u32 },
    /// Variable bitrate: average and peak, kbit/s.
    Vbr { target_kbps: u32, max_kbps: u32 },
}

#[derive(Clone, Debug)]
pub struct EncoderSettings {
    /// Codec-specific flavour: H.264 `baseline|main|high`; ProRes `proxy|lt|standard|hq|4444|4444xq`;
    /// DNxHR `lb|sq|hq|hqx|444`; PCM `s16|s24|s32|f32`.
    pub profile: Option<String>,
    pub rate: RateControl,
    /// Distance between key frames, in frames (0: the codec's choice).
    pub gop: u32,
    /// Consecutive B-frames (H.264: 0 to 3).
    pub bframes: u8,
    /// H.264 speed/quality trade-off: `speed|balanced|quality`.
    pub preset: Option<String>,
    /// Worker threads (0: all cores).
    pub threads: usize,
    /// H.264 level times ten (41 = 4.1); `None`: the lowest that fits.
    pub level: Option<u8>,
    /// Use the hardware encoder (VideoToolbox) for H.264, falling back to the software one when
    /// the machine has none. On by default: on Apple Silicon the media engine matches the
    /// software encoder's quality per bit at several times its speed and almost no CPU. HEVC only
    /// has the hardware encoder. ProRes 422 always tries Apple's encoder first (see [`open_encoder`]).
    pub hardware: bool,
}

impl Default for EncoderSettings {
    fn default() -> Self {
        EncoderSettings { profile: None, rate: RateControl::Default, gop: 0, bframes: 0, preset: None, threads: 0, level: None, hardware: true }
    }
}

#[derive(Clone, Debug)]
pub struct VideoSpec {
    pub width: u32,
    pub height: u32,
    pub frame_rate: Rational,
    pub sar: Rational,
    /// Written into the stream and the container (and the HDR static metadata, if any).
    pub colour: ColourInfo,
}

#[derive(Clone, Debug)]
pub struct AudioSpec {
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Clone, Debug)]
pub enum StreamSpec {
    Video(VideoSpec),
    Audio(AudioSpec),
}

/// The frames an encoder accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputFormat {
    Video(PixelFormat),
    Audio(SampleFormat),
}

pub trait Encoder: Send {
    /// Describes the stream for a muxer. Complete once the encoder has produced its first packet
    /// (the extradata and start offset of some codecs are only known then), and its `duration`
    /// is filled in after the end of the stream has been sent.
    fn params(&self) -> StreamParams;
    fn input(&self) -> InputFormat;
    /// Feeds a frame, or `None` to finish. `Frame::Video` for video encoders, `Frame::Audio` for audio.
    fn send(&mut self, frame: Option<&Frame>) -> Result<()>;
    fn receive(&mut self) -> Result<Option<Packet>>;
    /// Whether `frame` (a hardware surface) can be sent as it is, without a CPU copy or a
    /// conversion to [`input`](Self::input).
    fn takes_surface(&self, _frame: &VideoFrame) -> bool {
        false
    }
    /// The surface layout (`Nv12`, `P010` or `P210`) the encoder takes without a CPU copy, if it
    /// takes surfaces at all; a GPU stage can draw pictures straight into one.
    fn surface_format(&self) -> Option<PixelFormat> {
        None
    }
}

/// Whether [`open_encoder`] tries VideoToolbox for `codec` with these settings (it falls back to
/// software when the machine has no session for it). For schedulers that budget hardware sessions.
pub fn uses_videotoolbox(codec: &CodecId, settings: &EncoderSettings) -> bool {
    match codec {
        CodecId::Hevc => cfg!(target_os = "macos"),
        CodecId::H264 => cfg!(target_os = "macos") && settings.hardware,
        #[cfg(target_os = "macos")]
        CodecId::ProRes => apple_prores(settings).is_some(),
        _ => false,
    }
}

/// Whether ProRes may go to Apple's encoder: a 422 flavour at its nominal rate, and not turned off
/// with `KETKINO_HW=0`.
#[cfg(target_os = "macos")]
fn apple_prores(settings: &EncoderSettings) -> Option<ketkino_hw::VtCodec> {
    let off = std::env::var("KETKINO_HW").is_ok_and(|v| v.trim() == "0");
    let nominal = matches!(settings.rate, RateControl::Default | RateControl::Quality(_));
    (!off && nominal).then(|| ketkino_hw::VtCodec::prores(settings.profile.as_deref().unwrap_or("hq"))).flatten()
}

/// Opens an encoder for `codec`. Hardware first where it helps: ProRes 422 goes to Apple's encoder
/// (the ProRes engine, or Apple's accelerated encoder on chips without one) unless a bitrate is
/// asked for or `KETKINO_HW=0`; H.264 to the media engine with `settings.hardware`. Either falls
/// back to the software encoder when VideoToolbox has no session for it.
pub fn open_encoder(codec: &CodecId, spec: &StreamSpec, settings: &EncoderSettings) -> Result<Box<dyn Encoder>> {
    match (codec, spec) {
        #[cfg(target_os = "macos")]
        (CodecId::H264, StreamSpec::Video(v)) if settings.hardware => match HwVideoEncoder::new(ketkino_hw::VtCodec::H264, v, settings) {
            Ok(e) => Ok(Box::new(e)),
            Err(e) => {
                log::info!("no hardware H.264 encoder ({e}); using software");
                Ok(Box::new(H264Encoder::new(v, settings)?))
            }
        },
        #[cfg(target_os = "macos")]
        (CodecId::Hevc, StreamSpec::Video(v)) => Ok(Box::new(HwVideoEncoder::new(ketkino_hw::VtCodec::Hevc, v, settings)?)),
        #[cfg(target_os = "macos")]
        (CodecId::ProRes, StreamSpec::Video(v)) if let Some(flavour) = apple_prores(settings) => match HwVideoEncoder::new(flavour, v, settings) {
            Ok(e) => Ok(Box::new(e)),
            Err(e) => {
                log::info!("no VideoToolbox ProRes encoder ({e}); using software");
                Ok(Box::new(ProResEncoder::new(v, settings)?))
            }
        },
        (CodecId::H264, StreamSpec::Video(v)) => Ok(Box::new(H264Encoder::new(v, settings)?)),
        (CodecId::Png | CodecId::Tiff | CodecId::Dpx, StreamSpec::Video(v)) => Ok(Box::new(ImageEncoder::new(codec, v, settings)?)),
        (CodecId::ProRes, StreamSpec::Video(v)) => Ok(Box::new(ProResEncoder::new(v, settings)?)),
        (CodecId::Dnxhd, StreamSpec::Video(v)) => Ok(Box::new(DnxEncoder::new(v, settings)?)),
        (CodecId::Aac, StreamSpec::Audio(a)) => Ok(Box::new(AacEncoder::new(a, settings)?)),
        (CodecId::Pcm { .. }, StreamSpec::Audio(a)) => Ok(Box::new(PcmEncoder::new(codec, a, settings)?)),
        (other, _) => Err(Error::unsupported(format!("no encoder for {}", other.name()))),
    }
}

fn frame_tb(v: &VideoSpec) -> Rational {
    Rational::new(v.frame_rate.den, v.frame_rate.num.max(1))
}

fn video_info(v: &VideoSpec, codec: CodecId, tag: Option<String>, extradata: Vec<u8>) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec,
        codec_tag: tag,
        time_base: frame_tb(v),
        duration: None,
        packets: None,
        extradata,
        language: None,
        video: Some(VideoInfo {
            width: v.width,
            height: v.height,
            sar: v.sar,
            avg_frame_rate: v.frame_rate,
            colour: v.colour,
            interlaced_tff: None,
            rotation: 0,
        }),
        audio: None,
        start_timecode: None,
    }
}

fn want_video(f: Option<&Frame>, format: PixelFormat, size: (u32, u32)) -> Result<Option<&VideoFrame>> {
    match f {
        None => Ok(None),
        Some(Frame::Video(v)) if v.format == format && (v.width, v.height) == size => Ok(Some(v)),
        Some(Frame::Video(v)) => {
            Err(Error::invalid(format!("the encoder takes {format:?} {}x{}, got {:?} {}x{}", size.0, size.1, v.format, v.width, v.height)))
        }
        Some(Frame::Audio(_)) => Err(Error::invalid("audio frame sent to a video encoder")),
    }
}

fn u16_samples(plane: &ketkino_core::Plane, w: usize, h: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let row = &plane.data[y * plane.stride..y * plane.stride + w * 2];
        out.extend(row.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)));
    }
    out
}

// ------------------------------------------------------------------ H.264

pub struct H264Encoder {
    enc: filmcraft_h264enc::Encoder,
    spec: VideoSpec,
    next: i64,
    out: VecDeque<Packet>,
    first_dts: Option<i64>,
    first_pts: Option<i64>,
}

impl H264Encoder {
    pub fn new(v: &VideoSpec, s: &EncoderSettings) -> Result<Self> {
        use filmcraft_h264enc as fc;
        if v.frame_rate.num <= 0 {
            return Err(Error::invalid("frame rate needed"));
        }
        let mut c = fc::EncoderConfig::new(v.width, v.height, v.frame_rate.num as u32, v.frame_rate.den.max(1) as u32);
        c.profile = match s.profile.as_deref() {
            Some("baseline") => fc::Profile::Baseline,
            Some("main") => fc::Profile::Main,
            Some("high") | None => fc::Profile::High,
            Some(p) => return Err(Error::invalid(format!("unknown H.264 profile {p}"))),
        };
        c.preset = match s.preset.as_deref() {
            Some("speed") => fc::Preset::Speed,
            Some("quality") => fc::Preset::Quality,
            Some("balanced") | None => fc::Preset::Balanced,
            Some(p) => return Err(Error::invalid(format!("unknown H.264 preset {p}"))),
        };
        c.rate = match s.rate {
            RateControl::Default => fc::RateControl::Crf(23.0),
            RateControl::Quality(q) => fc::RateControl::Crf(q),
            RateControl::Cbr { kbps } => fc::RateControl::Cbr { kbps },
            RateControl::Vbr { target_kbps, max_kbps } => fc::RateControl::Vbr { target_kbps, max_kbps },
        };
        if s.gop > 0 {
            c.keyint = s.gop;
        }
        c.bframes = s.bframes.min(3);
        c.threads = s.threads;
        c.level = s.level;
        c.format = fc::PacketFormat::LengthPrefixed;
        let (p, t, m) = v.colour.to_h273();
        c.color = fc::ColorConfig { primaries: p as u8, transfer: t as u8, matrix: m as u8, full_range: v.colour.range == ketkino_core::ColourRange::Full };
        c.sar = (v.sar.num.max(1) as u16, v.sar.den.max(1) as u16);
        if let Some(m) = v.colour.mastering {
            let mut b = [0u8; 24];
            let words = [
                m.primaries[0][0],
                m.primaries[0][1],
                m.primaries[1][0],
                m.primaries[1][1],
                m.primaries[2][0],
                m.primaries[2][1],
                m.white_point[0],
                m.white_point[1],
            ];
            for (i, w) in words.iter().enumerate() {
                b[i * 2..i * 2 + 2].copy_from_slice(&w.to_be_bytes());
            }
            b[16..20].copy_from_slice(&m.max_luminance.to_be_bytes());
            b[20..24].copy_from_slice(&m.min_luminance.to_be_bytes());
            c.mastering_display = Some(b);
        }
        c.content_light = v.colour.max_cll;
        let enc = fc::Encoder::new(c).map_err(|e| Error::Invalid(format!("H.264 encoder: {e}")))?;
        Ok(H264Encoder { enc, spec: v.clone(), next: 0, out: VecDeque::new(), first_dts: None, first_pts: None })
    }

    fn queue(&mut self, packets: Vec<filmcraft_h264enc::Packet>) {
        let tb = frame_tb(&self.spec);
        for p in packets {
            self.first_dts.get_or_insert(p.dts);
            self.first_pts.get_or_insert(p.pts);
            let mut o = Packet::new(0, p.data);
            o.pts = Some(Timestamp::new(p.pts, tb));
            o.dts = Some(Timestamp::new(p.dts, tb));
            o.duration = Some(Timestamp::new(1, tb));
            o.keyframe = p.keyframe;
            self.out.push_back(o);
        }
    }
}

impl Encoder for H264Encoder {
    fn params(&self) -> StreamParams {
        let mut info = video_info(&self.spec, CodecId::H264, Some("avc1".into()), self.enc.avcc());
        info.duration = Some(Timestamp::new(self.next, frame_tb(&self.spec)));
        // Decoding starts before presentation by the reorder delay.
        let start_offset = match (self.first_dts, self.first_pts) {
            (Some(d), Some(p)) => (p - d).max(-d).max(0),
            _ => self.enc.delay() as i64,
        };
        StreamParams { info, start_offset }
    }

    fn input(&self) -> InputFormat {
        InputFormat::Video(PixelFormat::Yuv420p8)
    }

    fn send(&mut self, frame: Option<&Frame>) -> Result<()> {
        match want_video(frame, PixelFormat::Yuv420p8, (self.spec.width, self.spec.height))? {
            Some(v) => {
                let planes = v.cpu_planes().ok_or_else(|| Error::invalid("the encoder needs a CPU frame"))?;
                let yuv = filmcraft_h264enc::YuvFrame {
                    y: &planes.0[0].data,
                    u: &planes.0[1].data,
                    v: &planes.0[2].data,
                    y_stride: planes.0[0].stride,
                    uv_stride: planes.0[1].stride,
                };
                let pts = self.next;
                self.next += 1;
                let packets = self.enc.try_encode(&yuv, pts).map_err(|e| Error::Invalid(format!("H.264 encode: {e}")))?;
                self.queue(packets);
            }
            None => {
                let packets = self.enc.flush();
                self.queue(packets);
            }
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        Ok(self.out.pop_front())
    }
}

// ----------------------------------------------------------------- ProRes

pub struct ProResEncoder {
    enc: filmcraft_prores::Encoder,
    spec: VideoSpec,
    profile: filmcraft_prores::Profile,
    format: PixelFormat,
    next: i64,
    out: VecDeque<Packet>,
}

impl ProResEncoder {
    pub fn new(v: &VideoSpec, s: &EncoderSettings) -> Result<Self> {
        use filmcraft_prores as fc;
        let profile = match s.profile.as_deref() {
            Some("proxy") => fc::Profile::Proxy,
            Some("lt") => fc::Profile::Lt,
            Some("standard") => fc::Profile::Standard,
            Some("hq") | None => fc::Profile::Hq,
            Some("4444") => fc::Profile::P4444,
            Some("4444xq") => fc::Profile::P4444Xq,
            Some(p) => return Err(Error::invalid(format!("unknown ProRes profile {p}"))),
        };
        let mut c = fc::EncoderConfig::new(profile, v.width, v.height);
        let (p, t, m) = v.colour.to_h273();
        c.color = fc::ColorInfo { primaries: p as u8, transfer: t as u8, matrix: m as u8 };
        c.threads = s.threads != 1;
        if let RateControl::Cbr { kbps } | RateControl::Vbr { target_kbps: kbps, .. } = s.rate {
            // Bits per macroblock from a bitrate.
            let mbs = (v.width.div_ceil(16) * v.height.div_ceil(16)) as f64;
            let per_frame = kbps as f64 * 1000.0 * v.frame_rate.den as f64 / v.frame_rate.num.max(1) as f64;
            c.bits_per_mb = Some((per_frame / mbs).round().max(1.0) as u32);
        }
        let format = if profile.chroma() == fc::ChromaFormat::Yuv444 { PixelFormat::Yuva444p12 } else { PixelFormat::Yuv422p10 };
        Ok(ProResEncoder { enc: fc::Encoder::with_config(c), spec: v.clone(), profile, format, next: 0, out: VecDeque::new() })
    }
}

impl Encoder for ProResEncoder {
    fn params(&self) -> StreamParams {
        let tag = String::from_utf8_lossy(&self.profile.fourcc()).into_owned();
        let mut info = video_info(&self.spec, CodecId::ProRes, Some(tag), Vec::new());
        info.duration = Some(Timestamp::new(self.next, frame_tb(&self.spec)));
        StreamParams::new(info)
    }

    fn input(&self) -> InputFormat {
        InputFormat::Video(self.format)
    }

    fn send(&mut self, frame: Option<&Frame>) -> Result<()> {
        let Some(v) = want_video(frame, self.format, (self.spec.width, self.spec.height))? else { return Ok(()) };
        let planes = v.cpu_planes().ok_or_else(|| Error::invalid("the encoder needs a CPU frame"))?;
        let (w, h) = (v.width as usize, v.height as usize);
        let chroma = self.profile.chroma();
        let cw = chroma.chroma_width(v.width) as usize;
        let depth = v.format.bit_depth();
        let mut f = filmcraft_prores::Frame::new(v.width, v.height, chroma, depth, v.format == PixelFormat::Yuva444p12);
        f.y = u16_samples(&planes.0[0], w, h);
        f.cb = u16_samples(&planes.0[1], cw, h);
        f.cr = u16_samples(&planes.0[2], cw, h);
        if v.format == PixelFormat::Yuva444p12 {
            f.alpha = Some(u16_samples(&planes.0[3], w, h));
        }
        let data = self.enc.encode(&f).map_err(|e| Error::Invalid(format!("ProRes encode: {e}")))?;
        let tb = frame_tb(&self.spec);
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(self.next, tb));
        p.dts = p.pts;
        p.duration = Some(Timestamp::new(1, tb));
        p.keyframe = true;
        self.next += 1;
        self.out.push_back(p);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        Ok(self.out.pop_front())
    }
}

// ------------------------------------------------------------------- DNxHR

pub struct DnxEncoder {
    enc: filmcraft_dnx::Encoder,
    spec: VideoSpec,
    format: PixelFormat,
    next: i64,
    out: VecDeque<Packet>,
}

impl DnxEncoder {
    pub fn new(v: &VideoSpec, s: &EncoderSettings) -> Result<Self> {
        use filmcraft_dnx as fc;
        let profile = match s.profile.as_deref() {
            Some("lb") => fc::Profile::Lb,
            Some("sq") => fc::Profile::Sq,
            Some("hq") | None => fc::Profile::Hq,
            Some("hqx") => fc::Profile::Hqx,
            Some("444") => fc::Profile::R444,
            Some(p) => return Err(Error::invalid(format!("unknown DNxHR profile {p}"))),
        };
        let mut c = fc::EncoderConfig::new(profile, v.width, v.height);
        c.par = (v.sar.num.max(0) as u16, v.sar.den.max(0) as u16);
        if v.colour.primaries == ketkino_core::ColourPrimaries::Bt2020 {
            c.color_volume = fc::ColorVolume::Bt2020Ncl;
        }
        let format = match (profile, c.bit_depth) {
            (fc::Profile::R444, 10) => PixelFormat::Yuv444p10,
            (fc::Profile::R444, _) => PixelFormat::Yuv444p12,
            (fc::Profile::Hqx, 10) => PixelFormat::Yuv422p10,
            (fc::Profile::Hqx, _) => PixelFormat::Yuv422p12,
            _ => PixelFormat::Yuv422p8,
        };
        let enc = fc::Encoder::with_config(c).map_err(|e| Error::Invalid(format!("DNxHR encoder: {e}")))?;
        Ok(DnxEncoder { enc, spec: v.clone(), format, next: 0, out: VecDeque::new() })
    }
}

impl Encoder for DnxEncoder {
    fn params(&self) -> StreamParams {
        let mut info = video_info(&self.spec, CodecId::Dnxhd, Some("AVdh".into()), Vec::new());
        info.duration = Some(Timestamp::new(self.next, frame_tb(&self.spec)));
        StreamParams::new(info)
    }

    fn input(&self) -> InputFormat {
        InputFormat::Video(self.format)
    }

    fn send(&mut self, frame: Option<&Frame>) -> Result<()> {
        let Some(v) = want_video(frame, self.format, (self.spec.width, self.spec.height))? else { return Ok(()) };
        let planes = v.cpu_planes().ok_or_else(|| Error::invalid("the encoder needs a CPU frame"))?;
        let (w, h) = (v.width as usize, v.height as usize);
        let cfg = self.enc.config();
        let chroma = cfg.chroma();
        let (cw, ch) = (chroma.chroma_width(v.width) as usize, chroma.chroma_height(v.height) as usize);
        let mut f = filmcraft_dnx::Frame::new(v.width, v.height, chroma, v.format.bit_depth(), false);
        let get = |pl: &ketkino_core::Plane, w: usize, h: usize| -> Vec<u16> {
            if v.format.bytes_per_sample() == 1 {
                (0..h).flat_map(|y| pl.data[y * pl.stride..y * pl.stride + w].iter().map(|&b| b as u16)).collect()
            } else {
                u16_samples(pl, w, h)
            }
        };
        f.y = get(&planes.0[0], w, h);
        f.cb = get(&planes.0[1], cw, ch);
        f.cr = get(&planes.0[2], cw, ch);
        let data = self.enc.encode(&f).map_err(|e| Error::Invalid(format!("DNxHR encode: {e}")))?;
        let tb = frame_tb(&self.spec);
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(self.next, tb));
        p.dts = p.pts;
        p.duration = Some(Timestamp::new(1, tb));
        p.keyframe = true;
        self.next += 1;
        self.out.push_back(p);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        Ok(self.out.pop_front())
    }
}

// ----------------------------------------------------------------------- AAC

/// Where the AAC comes from: AudioToolbox on macOS (Apple's encoder, as for decoding), our own
/// encoder elsewhere.
enum AacBackend {
    Ours(Box<filmcraft_aac::Encoder>),
    Apple(ketkino_hw::audio::AtAacEncoder),
}

pub struct AacEncoder {
    enc: AacBackend,
    spec: AudioSpec,
    /// Samples (per channel) sent in, to say how long the audible part is.
    total_in: u64,
    next_au: i64,
    out: VecDeque<Packet>,
}

/// Whether AAC is encoded by AudioToolbox: on macOS, unless `KETKINO_NATIVE_AUDIO=0` in a debug
/// build (to compare with our own encoder).
fn apple_aac() -> bool {
    cfg!(target_os = "macos") && !(cfg!(debug_assertions) && std::env::var("KETKINO_NATIVE_AUDIO").is_ok_and(|v| v.trim() == "0"))
}

impl AacEncoder {
    pub fn new(a: &AudioSpec, s: &EncoderSettings) -> Result<Self> {
        use filmcraft_aac as fc;
        let ch = a.channels as usize;
        let default_bps = 64_000 * ch.clamp(1, 8) as u32 / if ch > 2 { 2 } else { 1 };
        let enc = if apple_aac() {
            use ketkino_hw::audio::{AtAacEncodeConfig, AtAacEncoder, AtRate};
            let rate = match s.rate {
                // Our quality scale is 1–5 (as `fc::EncoderConfig::vbr`); Apple's is 0–127.
                RateControl::Quality(q) => AtRate::Quality(((q.clamp(1.0, 5.0) - 1.0) / 4.0 * 127.0).round() as u32),
                RateControl::Cbr { kbps } => AtRate::Constant(kbps * 1000),
                RateControl::Vbr { target_kbps, .. } => AtRate::Average(target_kbps * 1000),
                RateControl::Default => AtRate::Average(default_bps),
            };
            AacBackend::Apple(AtAacEncoder::new(&AtAacEncodeConfig { sample_rate: a.sample_rate, channels: a.channels as u32, rate })?)
        } else {
            let cfg = match s.rate {
                RateControl::Quality(q) => fc::EncoderConfig::vbr(a.sample_rate, ch, q.clamp(1.0, 5.0)),
                RateControl::Cbr { kbps } | RateControl::Vbr { target_kbps: kbps, .. } => fc::EncoderConfig::cbr(a.sample_rate, ch, kbps * 1000),
                RateControl::Default => fc::EncoderConfig::cbr(a.sample_rate, ch, default_bps),
            };
            AacBackend::Ours(Box::new(fc::Encoder::new(cfg).map_err(|e| Error::Invalid(format!("AAC encoder: {e}")))?))
        };
        Ok(AacEncoder { enc, spec: a.clone(), total_in: 0, next_au: 0, out: VecDeque::new() })
    }

    fn priming(&self) -> i64 {
        match &self.enc {
            AacBackend::Ours(e) => e.priming_samples() as i64,
            AacBackend::Apple(e) => e.priming() as i64,
        }
    }

    fn queue(&mut self, aus: Vec<Vec<u8>>) {
        let tb = Rational::new(1, self.spec.sample_rate as i64);
        let priming = self.priming();
        for au in aus {
            let mut p = Packet::new(0, au);
            // The first access units are the priming: they start before the audible time zero.
            p.pts = Some(Timestamp::new(self.next_au * 1024 - priming, tb));
            p.dts = p.pts;
            p.duration = Some(Timestamp::new(1024, tb));
            p.keyframe = true;
            self.next_au += 1;
            self.out.push_back(p);
        }
    }
}

impl Encoder for AacEncoder {
    fn params(&self) -> StreamParams {
        let tb = Rational::new(1, self.spec.sample_rate as i64);
        let extradata = match &self.enc {
            AacBackend::Ours(e) => e.audio_specific_config(),
            AacBackend::Apple(e) => e.audio_specific_config(),
        };
        let info = StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: CodecId::Aac,
            codec_tag: Some("mp4a".into()),
            time_base: tb,
            duration: Some(Timestamp::new(self.total_in as i64, tb)),
            packets: None,
            extradata,
            language: None,
            video: None,
            audio: Some(AudioInfo { sample_rate: self.spec.sample_rate, channels: self.spec.channels, bits_per_sample: None, channel_mask: None, ac3: None }),
            start_timecode: None,
        };
        StreamParams { info, start_offset: self.priming() }
    }

    fn input(&self) -> InputFormat {
        InputFormat::Audio(SampleFormat::F32)
    }

    fn send(&mut self, frame: Option<&Frame>) -> Result<()> {
        match frame {
            None => {
                let aus = match &mut self.enc {
                    AacBackend::Ours(e) => e.flush(),
                    AacBackend::Apple(e) => e.finish()?,
                };
                self.queue(aus);
            }
            Some(Frame::Audio(a)) => {
                if a.format != SampleFormat::F32 || a.layout.channels() != self.spec.channels || a.sample_rate != self.spec.sample_rate {
                    return Err(Error::invalid("the AAC encoder takes f32 audio at the stream's rate and channel count"));
                }
                self.total_in += a.samples as u64;
                let ch = a.layout.channels() as usize;
                let samples: Vec<f32> = a.data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                let aus = match &mut self.enc {
                    // AudioToolbox takes Ketkino's order (the input layout says which is which).
                    AacBackend::Apple(e) => e.encode(&samples)?,
                    AacBackend::Ours(e) => {
                        // To AAC's channel order: input channel `i` goes where `aac_order` takes it from.
                        let order = aac_order(ch);
                        let mut aac: Vec<Vec<f32>> = vec![Vec::new(); ch];
                        for (i, &src) in order.iter().enumerate() {
                            aac[src] = samples.iter().skip(i).step_by(ch).copied().collect();
                        }
                        let refs: Vec<&[f32]> = aac.iter().map(Vec::as_slice).collect();
                        e.encode(&refs)
                    }
                };
                self.queue(aus);
            }
            Some(Frame::Video(_)) => return Err(Error::invalid("video frame sent to an audio encoder")),
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        Ok(self.out.pop_front())
    }
}

// ----------------------------------------------------------------------- PCM

pub struct PcmEncoder {
    codec: CodecId,
    spec: AudioSpec,
    format: SampleFormat,
    total: u64,
    out: VecDeque<Packet>,
}

impl PcmEncoder {
    pub fn new(codec: &CodecId, a: &AudioSpec, s: &EncoderSettings) -> Result<Self> {
        let (bits, float, big_endian, signed) = match codec {
            CodecId::Pcm { bits, float, big_endian, signed } => (*bits, *float, *big_endian, *signed),
            _ => return Err(Error::invalid("not a PCM codec")),
        };
        // `profile` can force a depth when the codec id left it open (`pcm_s24le` is explicit).
        let _ = s;
        let format = match (bits, float) {
            (8, false) => SampleFormat::U8,
            (16, false) => SampleFormat::S16,
            (24, false) => SampleFormat::S24,
            (32, false) => SampleFormat::S32,
            (32, true) => SampleFormat::F32,
            (64, true) => SampleFormat::F64,
            _ => return Err(Error::unsupported(format!("{bits}-bit PCM (float: {float})"))),
        };
        if big_endian && bits > 8 {
            return Err(Error::unsupported("big-endian PCM output (containers here take little-endian)"));
        }
        let _ = signed;
        Ok(PcmEncoder { codec: codec.clone(), spec: a.clone(), format, total: 0, out: VecDeque::new() })
    }
}

/// `a` in another sample format (same layout, rate and time).
pub fn convert_samples(a: &AudioFrame, to: SampleFormat) -> AudioFrame {
    if a.format == to {
        return a.clone();
    }
    let mut data = Vec::with_capacity(a.samples * a.layout.channels() as usize * to.bytes());
    for b in a.data.chunks_exact(a.format.bytes()) {
        from_f64(to_f64(b, a.format), to, &mut data);
    }
    AudioFrame { format: to, data, ..a.clone() }
}

/// One sample as a float in -1..1 (or the integer scaled).
fn to_f64(b: &[u8], f: SampleFormat) -> f64 {
    match f {
        SampleFormat::U8 => (b[0] as f64 - 128.0) / 128.0,
        SampleFormat::S16 => i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0,
        SampleFormat::S24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f64 / 8_388_608.0,
        SampleFormat::S32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2_147_483_648.0,
        SampleFormat::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
        SampleFormat::F64 => f64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8])),
    }
}

fn from_f64(v: f64, f: SampleFormat, out: &mut Vec<u8>) {
    let scaled = |bits: u32| (v.clamp(-1.0, 1.0 - 1.0 / (1u64 << (bits - 1)) as f64) * (1u64 << (bits - 1)) as f64).round();
    match f {
        SampleFormat::U8 => out.push((v.clamp(-1.0, 127.0 / 128.0) * 128.0 + 128.0).round() as u8),
        SampleFormat::S16 => out.extend_from_slice(&(scaled(16) as i16).to_le_bytes()),
        SampleFormat::S24 => out.extend_from_slice(&(scaled(24) as i32).to_le_bytes()[..3]),
        SampleFormat::S32 => out.extend_from_slice(&(scaled(32) as i32).to_le_bytes()),
        SampleFormat::F32 => out.extend_from_slice(&(v as f32).to_le_bytes()),
        SampleFormat::F64 => out.extend_from_slice(&v.to_le_bytes()),
    }
}

impl Encoder for PcmEncoder {
    fn params(&self) -> StreamParams {
        let tb = Rational::new(1, self.spec.sample_rate as i64);
        let bits = (self.format.bytes() * 8) as u16;
        StreamParams::new(StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: self.codec.clone(),
            codec_tag: None,
            time_base: tb,
            duration: Some(Timestamp::new(self.total as i64, tb)),
            packets: None,
            extradata: Vec::new(),
            language: None,
            video: None,
            audio: Some(AudioInfo {
                sample_rate: self.spec.sample_rate,
                channels: self.spec.channels,
                bits_per_sample: Some(bits),
                channel_mask: None,
                ac3: None,
            }),
            start_timecode: None,
        })
    }

    fn input(&self) -> InputFormat {
        InputFormat::Audio(self.format)
    }

    fn send(&mut self, frame: Option<&Frame>) -> Result<()> {
        let Some(frame) = frame else { return Ok(()) };
        let Frame::Audio(a) = frame else { return Err(Error::invalid("video frame sent to an audio encoder")) };
        if a.layout.channels() != self.spec.channels || a.sample_rate != self.spec.sample_rate {
            return Err(Error::invalid("audio doesn't match the encoder's rate and channel count"));
        }
        let tb = Rational::new(1, self.spec.sample_rate as i64);
        let data = if a.format == self.format {
            a.data.clone()
        } else {
            let mut out = Vec::with_capacity(a.samples * a.layout.channels() as usize * self.format.bytes());
            for b in a.data.chunks_exact(a.format.bytes()) {
                from_f64(to_f64(b, a.format), self.format, &mut out);
            }
            out
        };
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(self.total as i64, tb));
        p.dts = p.pts;
        p.duration = Some(Timestamp::new(a.samples as i64, tb));
        p.keyframe = true;
        self.total += a.samples as u64;
        self.out.push_back(p);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        Ok(self.out.pop_front())
    }
}

// ------------------------------------------------------- VideoToolbox (hardware)

/// H.264 and HEVC on the VideoToolbox hardware encoder. HEVC profile `main` (8 bit) or `main10`
/// (10 bit, the default when the stream's transfer is PQ or HLG); `bframes > 0` allows frame
/// reordering (VideoToolbox picks the structure). `RateControl::Quality(q)` is read on the H.264
/// CRF scale (0 to 51, lower is better) and mapped to VideoToolbox's 0 to 1 quality.
#[cfg(target_os = "macos")]
pub struct HwVideoEncoder {
    enc: ketkino_hw::VtEncoder,
    codec: CodecId,
    tag: String,
    spec: VideoSpec,
    format: PixelFormat,
    next: i64,
    out: VecDeque<Packet>,
    first_dts: Option<i64>,
    first_pts: Option<i64>,
}

#[cfg(target_os = "macos")]
impl HwVideoEncoder {
    pub fn new(codec: ketkino_hw::VtCodec, v: &VideoSpec, s: &EncoderSettings) -> Result<Self> {
        use ketkino_hw::{HwRate, VtCodec, VtEncodeConfig};
        if v.frame_rate.num <= 0 || v.frame_rate.den <= 0 {
            return Err(Error::invalid("frame rate needed"));
        }
        let ten = match (codec, s.profile.as_deref()) {
            (VtCodec::Hevc, Some("main10")) => true,
            (VtCodec::Hevc, Some("main")) => false,
            (VtCodec::Hevc, None) => matches!(v.colour.transfer, ketkino_core::TransferFunction::Pq | ketkino_core::TransferFunction::Hlg),
            (VtCodec::Hevc, Some(p)) => return Err(Error::invalid(format!("unknown HEVC profile {p}"))),
            (VtCodec::H264, _) => false,
            (VtCodec::ProRes(_), _) => true,
        };
        let rate = match s.rate {
            RateControl::Default => HwRate::Quality(0.6),
            RateControl::Quality(q) => HwRate::Quality(1.0 - q / 51.0),
            RateControl::Cbr { kbps } => HwRate::Cbr { kbps },
            RateControl::Vbr { target_kbps, max_kbps } => HwRate::Vbr { target_kbps, max_kbps },
        };
        let enc = ketkino_hw::VtEncoder::new(VtEncodeConfig {
            codec,
            width: v.width,
            height: v.height,
            frame_rate: (v.frame_rate.num as u32, v.frame_rate.den as u32),
            gop: s.gop,
            bit_depth: if ten { 10 } else { 8 },
            bframes: s.bframes > 0,
            profile: if codec == VtCodec::H264 { s.profile.clone() } else { None },
            rate,
            colour: v.colour,
        })?;
        let (codec_id, tag) = match codec {
            VtCodec::H264 => (CodecId::H264, "avc1".to_string()),
            VtCodec::Hevc => (CodecId::Hevc, "hvc1".to_string()),
            VtCodec::ProRes(f) => (CodecId::ProRes, String::from_utf8_lossy(&f).into_owned()),
        };
        let format = enc.input_format();
        Ok(HwVideoEncoder { enc, codec: codec_id, tag, spec: v.clone(), format, next: 0, out: VecDeque::new(), first_dts: None, first_pts: None })
    }

    fn queue(&mut self, packets: Vec<ketkino_hw::EncodedPacket>) {
        let tb = frame_tb(&self.spec);
        let den = self.spec.frame_rate.den.max(1);
        for p in packets {
            // the packet times are in 1/num s; the stream's time base is one frame (den/num s)
            let (pts, dts) = (p.pts / den, p.dts / den);
            self.first_dts.get_or_insert(dts);
            self.first_pts.get_or_insert(pts);
            let mut o = Packet::new(0, p.data);
            o.pts = Some(Timestamp::new(pts, tb));
            o.dts = Some(Timestamp::new(dts, tb));
            o.duration = Some(Timestamp::new(1, tb));
            o.keyframe = p.key;
            self.out.push_back(o);
        }
    }
}

#[cfg(target_os = "macos")]
impl Encoder for HwVideoEncoder {
    fn params(&self) -> StreamParams {
        let mut info = video_info(&self.spec, self.codec.clone(), Some(self.tag.clone()), self.enc.extradata().unwrap_or_default());
        info.duration = Some(Timestamp::new(self.next, frame_tb(&self.spec)));
        let start_offset = match (self.first_dts, self.first_pts) {
            (Some(d), Some(p)) => (p - d).max(-d).max(0),
            _ => 0,
        };
        StreamParams { info, start_offset }
    }

    fn input(&self) -> InputFormat {
        InputFormat::Video(self.format)
    }

    fn send(&mut self, frame: Option<&Frame>) -> Result<()> {
        if let Some(Frame::Video(v)) = frame
            && self.enc.takes_surface(v)
        {
            self.next += 1;
            let packets = self.enc.encode(v)?;
            self.queue(packets);
            return Ok(());
        }
        let packets = match want_video(frame, self.format, (self.spec.width, self.spec.height))? {
            Some(v) => {
                self.next += 1;
                self.enc.encode(v)?
            }
            None => self.enc.flush()?,
        };
        self.queue(packets);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        Ok(self.out.pop_front())
    }

    fn takes_surface(&self, frame: &VideoFrame) -> bool {
        self.enc.takes_surface(frame)
    }

    fn surface_format(&self) -> Option<PixelFormat> {
        Some(match self.format {
            PixelFormat::Yuv420p10 => PixelFormat::P010,
            PixelFormat::Yuv422p10 => PixelFormat::P210,
            _ => PixelFormat::Nv12,
        })
    }
}

// ---------------------------------------------------------- stills (PNG, TIFF, DPX)

/// One still-image file per frame (for numbered sequences). `profile` is the bit depth: `8` or
/// `16` for PNG and TIFF (default 8), `10` or `16` for DPX (default 10). Input is full-range RGB.
pub struct ImageEncoder {
    codec: CodecId,
    spec: VideoSpec,
    bits: u8,
    next: i64,
    out: VecDeque<Packet>,
}

impl ImageEncoder {
    pub fn new(codec: &CodecId, v: &VideoSpec, s: &EncoderSettings) -> Result<Self> {
        let bits = match (codec, s.profile.as_deref()) {
            (CodecId::Png | CodecId::Tiff, None | Some("8")) => 8,
            (CodecId::Png | CodecId::Tiff, Some("16")) => 16,
            (CodecId::Dpx, None | Some("10")) => 10,
            (CodecId::Dpx, Some("16")) => 16,
            (_, Some(p)) => return Err(Error::invalid(format!("unsupported bit depth {p} for {}", codec.name()))),
            _ => return Err(Error::unsupported(format!("no still-image encoder for {}", codec.name()))),
        };
        Ok(ImageEncoder { codec: codec.clone(), spec: v.clone(), bits, next: 0, out: VecDeque::new() })
    }

    fn format(&self) -> PixelFormat {
        if self.bits == 8 { PixelFormat::Rgb8 } else { PixelFormat::Rgb48 }
    }
}

/// An uncompressed DPX file (SMPTE 268M v2.0, big endian, RGB, packed "method A" at 10 bits) from
/// full-range 16-bit RGB samples.
fn write_dpx(rgb16: &[u16], width: u32, height: u32, bits: u8, transfer: ketkino_core::TransferFunction, frame: i64, rate: Rational) -> Vec<u8> {
    const HEADER: usize = 2048;
    let words = if bits == 10 { (width as usize * height as usize).max(1) } else { 0 };
    let data_len = if bits == 10 { words * 4 } else { rgb16.len() * 2 };
    let mut f = vec![0u8; HEADER];
    let put32 = |f: &mut Vec<u8>, o: usize, v: u32| f[o..o + 4].copy_from_slice(&v.to_be_bytes());
    f[0..4].copy_from_slice(b"SDPX");
    put32(&mut f, 4, HEADER as u32);
    f[8..11].copy_from_slice(b"V2.");
    f[11] = b'0';
    put32(&mut f, 16, (HEADER + data_len) as u32);
    put32(&mut f, 20, 1); // ditto key: new frame
    put32(&mut f, 24, 1664);
    put32(&mut f, 28, 384);
    f[160..160 + 7].copy_from_slice(b"Ketkino");
    put32(&mut f, 660, u32::MAX); // encryption key: not encrypted
    f[768 + 2..768 + 4].copy_from_slice(&1u16.to_be_bytes()); // one image element
    put32(&mut f, 772, width);
    put32(&mut f, 776, height);
    put32(&mut f, 780, 0); // unsigned data
    put32(&mut f, 784, 0);
    f[788..792].copy_from_slice(&0f32.to_be_bytes());
    put32(&mut f, 792, if bits == 10 { 1023 } else { 65535 });
    f[796..800].copy_from_slice(&(if bits == 10 { 1023f32 } else { 65535f32 }).to_be_bytes());
    f[800] = 50; // RGB
    let t = match transfer {
        ketkino_core::TransferFunction::Linear => 2,
        ketkino_core::TransferFunction::Unspecified => 4,
        _ => 6,
    };
    f[801] = t;
    f[802] = t;
    f[803] = bits;
    f[804..806].copy_from_slice(&(if bits == 10 { 1u16 } else { 0 }).to_be_bytes()); // packing: filled method A
    put32(&mut f, 808, HEADER as u32);
    // film header (at 1664): frame position and frame rate; TV header (at 1920): temporal sampling rate
    put32(&mut f, 1664 + 48, frame.max(0) as u32);
    let fps = if rate.den > 0 { rate.num as f32 / rate.den as f32 } else { 0.0 };
    f[1664 + 60..1664 + 64].copy_from_slice(&fps.to_be_bytes());
    f[1920 + 16..1920 + 20].copy_from_slice(&fps.to_be_bytes());
    if bits == 10 {
        f.reserve(data_len);
        for px in rgb16.as_chunks::<3>().0 {
            let q = |v: u16| ((u32::from(v) * 1023 + 32767) / 65535).min(1023);
            f.extend_from_slice(&((q(px[0]) << 22) | (q(px[1]) << 12) | (q(px[2]) << 2)).to_be_bytes());
        }
    } else {
        f.extend(rgb16.iter().flat_map(|v| v.to_be_bytes()));
    }
    f
}

impl Encoder for ImageEncoder {
    fn params(&self) -> StreamParams {
        let mut info = video_info(&self.spec, self.codec.clone(), None, Vec::new());
        info.duration = Some(Timestamp::new(self.next, frame_tb(&self.spec)));
        StreamParams::new(info)
    }

    fn input(&self) -> InputFormat {
        InputFormat::Video(self.format())
    }

    fn send(&mut self, frame: Option<&Frame>) -> Result<()> {
        let Some(v) = want_video(frame, self.format(), (self.spec.width, self.spec.height))? else { return Ok(()) };
        let planes = v.cpu_planes().ok_or_else(|| Error::invalid("the encoder needs a CPU frame"))?;
        let (w, h) = (v.width as usize, v.height as usize);
        let bytes = if self.bits == 8 { 3 } else { 6 };
        let plane = &planes.0[0];
        let mut raw = Vec::with_capacity(w * h * bytes);
        for y in 0..h {
            raw.extend_from_slice(&plane.data[y * plane.stride..y * plane.stride + w * bytes]);
        }
        let data = match (&self.codec, self.bits) {
            (CodecId::Dpx, bits) => {
                let samples: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
                write_dpx(&samples, v.width, v.height, bits, self.spec.colour.transfer, self.next, self.spec.frame_rate)
            }
            (codec, bits) => {
                let format = if matches!(codec, CodecId::Png) { image::ImageFormat::Png } else { image::ImageFormat::Tiff };
                let img = if bits == 8 {
                    image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(v.width, v.height, raw).ok_or_else(|| Error::invalid("bad RGB8 frame"))?)
                } else {
                    let samples: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
                    image::DynamicImage::ImageRgb16(image::ImageBuffer::from_raw(v.width, v.height, samples).ok_or_else(|| Error::invalid("bad RGB16 frame"))?)
                };
                let mut out = std::io::Cursor::new(Vec::new());
                img.write_to(&mut out, format).map_err(|e| Error::Invalid(format!("{} encode: {e}", codec.name())))?;
                out.into_inner()
            }
        };
        let tb = frame_tb(&self.spec);
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(self.next, tb));
        p.dts = p.pts;
        p.duration = Some(Timestamp::new(1, tb));
        p.keyframe = true;
        self.next += 1;
        self.out.push_back(p);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        Ok(self.out.pop_front())
    }
}
