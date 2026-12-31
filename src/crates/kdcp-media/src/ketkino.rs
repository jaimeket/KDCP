//! Ketkino backend: demuxing, decoding and colour conversion in Rust (hardware decode through
//! VideoToolbox where the chip has it), replacing FFmpeg. Plan: ketkino.md §7.

use std::path::Path;

use kdcp_core::Rational;
use kdcp_image::Rgb16Image;
use ketkino_codec::{DecoderOptions, Frame, HwPolicy, MediaReader};
use ketkino_core::{
    AudioFrame, ColourMatrix, ColourRange, PixelFormat, SampleFormat, StreamKind, Timestamp,
};
use ketkino_format::{ContainerKind, StreamInfo};
use ketkino_scale::{ChromaSiting, ConvertOptions, Filter};

use crate::{
    AudioBlock, AudioStreamInfo, Error, FitRequest, MediaBackend, MediaInfo, MediaSource, Result,
    StreamSelection, VideoFrame, VideoInfo,
};

/// Where chroma sits when converting to RGB. FFmpeg's swscale (what DCPs were made with until
/// now) assumes it sits between luma pairs; MPEG-2, H.264 and HEVC specify the left sample.
/// `Centre` keeps output continuous with those DCPs. `KDCP_CHROMA=left` picks the spec's.
pub(crate) fn chroma_siting() -> ChromaSiting {
    match std::env::var("KDCP_CHROMA").as_deref() {
        Ok("left") => ChromaSiting::Left,
        _ => ChromaSiting::Centre,
    }
}

/// The GPU converter, made on first use. `KDCP_GPU=0` turns the GPU path off.
fn gpu() -> Option<&'static ketkino_gpu::GpuConverter> {
    static GPU: std::sync::OnceLock<Option<ketkino_gpu::GpuConverter>> = std::sync::OnceLock::new();
    GPU.get_or_init(|| {
        if std::env::var("KDCP_GPU").as_deref() == Ok("0") {
            return None;
        }
        let g = ketkino_gpu::GpuConverter::new();
        match &g {
            Some(g) => log::info!("Ketkino GPU conversion on {}", g.adapter_name),
            None => log::info!("Ketkino: no GPU adapter, converting on the CPU"),
        }
        g
    })
    .as_ref()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct KetkinoBackend;

impl MediaBackend for KetkinoBackend {
    fn open(&self, path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
        Ok(Box::new(KetkinoSource::open(path, streams)?))
    }
}

pub struct KetkinoSource {
    info: MediaInfo,
    reader: MediaReader,
    video: Option<VideoLane>,
    audio: Option<usize>,
    /// Video frames before this time are dropped (accurate seeking).
    discard_before: Option<f64>,
    /// Audio before this time is dropped: the exact seek target (audio is cut to the sample,
    /// without the half-frame tolerance video frames get).
    audio_from: Option<f64>,
    convert: ConvertOptions,
    /// The first video frame, decoded at open to prove the stream is decodable.
    primed_video: Option<Frame>,
    primed_audio: Option<Frame>,
}

struct VideoLane {
    stream: usize,
    time_base: ketkino_core::Rational,
}

fn rational(r: ketkino_core::Rational) -> Option<Rational> {
    (r.den > 0 && r.num > 0)
        .then(|| Rational::new(r.num, r.den).ok())
        .flatten()
}

fn container_name(k: ContainerKind) -> &'static str {
    match k {
        ContainerKind::Mp4 | ContainerKind::Mov => "mov,mp4,m4a,3gp,3g2,mj2",
        ContainerKind::Matroska | ContainerKind::WebM => "matroska,webm",
        ContainerKind::MpegTs => "mpegts",
        ContainerKind::MpegPs => "mpeg",
        ContainerKind::AnnexB => "h264",
        ContainerKind::Png | ContainerKind::Jpeg | ContainerKind::Tiff | ContainerKind::Dpx => {
            "image2"
        }
        other => other.name(),
    }
}

fn layout_name(channels: u16) -> String {
    match channels {
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} channels"),
    }
}

fn colour_space_name(m: ColourMatrix) -> &'static str {
    match m {
        ColourMatrix::Bt709 => "bt709",
        ColourMatrix::Bt601 => "smpte170m",
        ColourMatrix::Bt2020Ncl => "bt2020ncl",
        ColourMatrix::Identity => "rgb",
        ColourMatrix::Unspecified => "unspecified",
    }
}

fn half_frame(info: &MediaInfo) -> f64 {
    info.video
        .as_ref()
        .map_or(0.0, |v| 0.5 / v.frame_rate.to_f64())
}

fn seconds(t: Timestamp) -> f64 {
    t.seconds()
}

impl KetkinoSource {
    pub fn open(path: &Path, select: StreamSelection) -> Result<Self> {
        let open_err = |m: String| Error::Open {
            path: path.to_path_buf(),
            message: m,
        };
        let demux = ketkino_format::open_path(path).map_err(|e| open_err(e.to_string()))?;
        let mi = demux.info().clone();

        // The biggest video stream, like FFmpeg's "best".
        let video_stream: Option<&StreamInfo> = mi
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Video && s.video.is_some())
            .max_by_key(|s| {
                s.video
                    .as_ref()
                    .map_or(0, |v| v.width as u64 * v.height as u64)
            });
        let video_info = video_stream.and_then(|s| {
            let v = s.video.as_ref()?;
            Some(VideoInfo {
                codec: s.codec.name(),
                width: v.width,
                height: v.height,
                frame_rate: rational(v.avg_frame_rate).unwrap_or(Rational::integer(24)),
                sample_aspect: rational(v.sar).unwrap_or(Rational::integer(1)),
                frames: s.packets.filter(|&n| n > 0),
                colour_space: colour_space_name(v.colour.matrix).into(),
                full_range: v.colour.range == ColourRange::Full,
            })
        });
        let audio_streams: Vec<&StreamInfo> = mi
            .streams
            .iter()
            .filter(|s| s.kind == StreamKind::Audio && s.audio.is_some())
            .collect();
        let audio_info: Vec<AudioStreamInfo> = audio_streams
            .iter()
            .enumerate()
            .map(|(n, s)| {
                let a = s.audio.as_ref().expect("filtered");
                AudioStreamInfo {
                    index: n,
                    codec: s.codec.name(),
                    label: ketkino_format::codec_label(s),
                    channels: a.channels,
                    sample_rate: a.sample_rate,
                    layout: layout_name(a.channels),
                    channel_mask: a.channel_mask,
                    // BWF `bext`: samples since midnight.
                    time_reference_seconds: mi
                        .metadata
                        .iter()
                        .find(|(k, _)| k == "time_reference")
                        .and_then(|(_, v)| v.parse::<u64>().ok())
                        .filter(|_| a.sample_rate > 0)
                        .map(|t| t as f64 / a.sample_rate as f64),
                    ac3: a.ac3.map(|i| crate::Ac3Details {
                        dialnorm_db: i.dialnorm_db,
                        matrix_surround: i.matrix_surround,
                        dual_mono: i.dual_mono,
                        objects: i.objects,
                    }),
                }
            })
            .collect();

        let mut wanted = Vec::new();
        let video = match (select.video, video_stream) {
            (true, Some(s)) => {
                wanted.push(s.index);
                Some(VideoLane {
                    stream: s.index,
                    time_base: s.time_base,
                })
            }
            _ => None,
        };
        let audio = select.audio.and_then(|n| audio_streams.get(n)).map(|s| {
            wanted.push(s.index);
            s.index
        });
        // Hardware-decoded frames stay on the GPU and are converted there; software-decoded ones are CPU frames.
        let opts = DecoderOptions {
            hw: HwPolicy::Auto,
            gpu_surfaces: gpu().is_some(),
        };
        let mut reader =
            MediaReader::new(demux, &wanted, opts).map_err(|e| open_err(e.to_string()))?;
        reader.lenient = true;

        let info = MediaInfo {
            path: path.to_path_buf(),
            format: container_name(mi.container).to_string(),
            duration_seconds: mi.duration.map(seconds).filter(|d| *d > 0.0),
            video: video_info,
            audio: audio_info,
        };
        let convert = ConvertOptions {
            format: PixelFormat::Rgb48,
            siting: chroma_siting(),
            ..Default::default()
        };
        // Decode the first frame now: some streams only show they can't be decoded (a profile
        // Ketkino lacks) at their first packet, and opening must fail then, so callers can fall back.
        let mut prime = |stream: Option<usize>| -> Result<Option<Frame>> {
            match stream {
                Some(s) => reader.next_frame(s).map_err(|e| open_err(e.to_string())),
                None => Ok(None),
            }
        };
        let primed_video = prime(video.as_ref().map(|v| v.stream))?;
        let primed_audio = prime(audio)?;
        // What the decoder puts out is the truth: an implicit HE-AAC stream signals half its
        // rate (and HE-AAC v2 one channel) until its first frame is decoded.
        let mut info = info;
        if let (Some(n), Some(Frame::Audio(f))) = (select.audio, &primed_audio)
            && let Some(a) = info.audio.get_mut(n)
        {
            let channels = f.layout.channels();
            if f.sample_rate > 0 && f.sample_rate != a.sample_rate {
                if f.sample_rate == 2 * a.sample_rate && a.codec == "aac" {
                    a.label = if channels > a.channels {
                        "HE-AAC v2"
                    } else {
                        "HE-AAC"
                    }
                    .into();
                }
                a.sample_rate = f.sample_rate;
            }
            if channels > 0 && channels != a.channels {
                a.channels = channels;
                a.channel_mask = a
                    .channel_mask
                    .filter(|m| m.count_ones() == u32::from(channels));
                a.layout = layout_name(channels);
            }
        }
        let half_frame = half_frame(&info);
        Ok(KetkinoSource {
            info,
            reader,
            video,
            audio,
            // Frames before zero are there to be decoded, not shown: an edit list hides them.
            discard_before: Some(-half_frame),
            audio_from: None,
            convert,
            primed_video,
            primed_audio,
        })
    }
}

impl KetkinoSource {
    /// Converts on the GPU when the frame is a hardware surface, else on the CPU.
    fn to_rgb(
        &self,
        f: &ketkino_core::VideoFrame,
        opts: &ConvertOptions,
    ) -> Result<ketkino_core::VideoFrame> {
        let on_gpu = matches!(f.data, ketkino_core::FrameData::Surface(_));
        let r = match (on_gpu, gpu()) {
            (true, Some(g)) => g.convert(f, opts),
            (true, None) => f.to_cpu().and_then(|c| ketkino_scale::convert(&c, opts)),
            (false, _) => ketkino_scale::convert(f, opts),
        };
        r.map_err(|e| Error::Decode(format!("colour conversion: {e}")))
    }

    fn rgb16(&self, f: &ketkino_core::VideoFrame, opts: &ConvertOptions) -> Result<Rgb16Image> {
        rgb48_image(&self.to_rgb(f, opts)?)
    }
}

/// Copies an `Rgb48` frame in memory into an image.
pub(crate) fn rgb48_image(rgb: &ketkino_core::VideoFrame) -> Result<Rgb16Image> {
    let planes = rgb
        .cpu_planes()
        .ok_or_else(|| Error::Decode("converted frame isn't in memory".into()))?;
    let (w, h) = (rgb.width as usize, rgb.height as usize);
    let plane = &planes.0[0];
    let mut data = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &plane.data[y * plane.stride..y * plane.stride + w * 6];
        data.extend(
            row.as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes(*b)),
        );
    }
    Rgb16Image::from_vec(rgb.width, rgb.height, data).map_err(|e| Error::Decode(e.to_string()))
}

impl MediaSource for KetkinoSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, seconds: f64) -> Result<()> {
        // In the first selected stream's time base; the demuxer lands at the key frame at or
        // before it and everything is decoded forward from there.
        let tb = self
            .video
            .as_ref()
            .map(|v| v.time_base)
            .or_else(|| {
                self.audio
                    .and_then(|a| self.reader.stream(a).ok().map(|s| s.time_base))
            })
            .unwrap_or(ketkino_core::Rational::new(1, 1000));
        // Audio-only reads start a little early: every audio packet is a random-access point,
        // but MP3 frames borrow bit-reservoir data from the frames before them, so the first
        // frames after the landing point can't be decoded. `audio_from` drops the extra.
        let preroll = if self.video.is_none() && self.audio.is_some() {
            AUDIO_PREROLL_SECONDS
        } else {
            0.0
        };
        let target = (seconds - preroll).max(0.0);
        let t = Timestamp::new((target / tb.as_f64()).round() as i64, tb);
        self.reader
            .seek_raw(t)
            .map_err(|e| Error::Decode(format!("seek: {e}")))?;
        (self.primed_video, self.primed_audio) = (None, None);
        // Keep frames that start within half a frame of the target, so a seek to a frame
        // boundary returns that frame despite timestamp rounding.
        let half_frame = half_frame(&self.info);
        self.discard_before = Some(seconds - half_frame);
        self.audio_from = Some(seconds);
        Ok(())
    }

    fn next_video(&mut self) -> Result<Option<VideoFrame>> {
        let Some(lane) = &self.video else {
            return Ok(None);
        };
        let stream = lane.stream;
        loop {
            let next = match self.primed_video.take() {
                Some(f) => Some(f),
                None => self
                    .reader
                    .next_frame(stream)
                    .map_err(|e| Error::Decode(e.to_string()))?,
            };
            let Some(frame) = next else { return Ok(None) };
            let Frame::Video(f) = frame else { continue };
            let t = f.pts.map_or(0.0, seconds);
            if self.discard_before.is_some_and(|d| t < d) {
                continue;
            }
            let image = self.rgb16(&f, &self.convert)?;
            return Ok(Some(VideoFrame {
                image,
                time_seconds: t,
            }));
        }
    }

    fn skip_video(&mut self) -> Result<bool> {
        let Some(lane) = &self.video else {
            return Ok(false);
        };
        let stream = lane.stream;
        loop {
            let next = match self.primed_video.take() {
                Some(f) => Some(f),
                None => self
                    .reader
                    .next_frame(stream)
                    .map_err(|e| Error::Decode(e.to_string()))?,
            };
            match next {
                None => return Ok(false),
                Some(Frame::Video(f)) => {
                    // Frames before a seek target don't count (the same rule as `next_video`).
                    if self
                        .discard_before
                        .is_some_and(|d| f.pts.map_or(0.0, seconds) < d)
                    {
                        continue;
                    }
                    return Ok(true);
                }
                Some(_) => {}
            }
        }
    }

    fn next_video_fitted(&mut self, req: FitRequest) -> Result<Option<VideoFrame>> {
        let Some(lane) = &self.video else {
            return Ok(None);
        };
        let stream = lane.stream;
        loop {
            let next = match self.primed_video.take() {
                Some(f) => Some(f),
                None => self
                    .reader
                    .next_frame(stream)
                    .map_err(|e| Error::Decode(e.to_string()))?,
            };
            let Some(frame) = next else { return Ok(None) };
            let Frame::Video(f) = frame else { continue };
            let t = f.pts.map_or(0.0, seconds);
            if self.discard_before.is_some_and(|d| t < d) {
                continue;
            }
            let (x, y, w, h) = req.region;
            // Bilinear stretches over the source samples it covers (so it averages when scaling
            // down a lot), which is what a preview wants.
            let opts = ConvertOptions {
                crop: Some((x, y, w, h)),
                size: Some(req.size),
                filter: Filter::Bilinear,
                ..self.convert.clone()
            };
            let image = self.rgb16(&f, &opts)?;
            return Ok(Some(VideoFrame {
                image,
                time_seconds: t,
            }));
        }
    }

    fn concealed_audio_samples(&self) -> u64 {
        self.audio.map_or(0, |s| self.reader.concealed_samples(s))
    }

    fn next_audio(&mut self) -> Result<Option<AudioBlock>> {
        let Some(stream) = self.audio else {
            return Ok(None);
        };
        loop {
            let next = match self.primed_audio.take() {
                Some(f) => Some(f),
                None => self
                    .reader
                    .next_frame(stream)
                    .map_err(|e| Error::Decode(e.to_string()))?,
            };
            let Some(frame) = next else { return Ok(None) };
            let Frame::Audio(a) = frame else { continue };
            let block = AudioBlock {
                time_seconds: a.pts.map_or(0.0, seconds),
                channels: a.layout.channels(),
                sample_rate: a.sample_rate,
                samples: to_f32(&a),
            };
            let block = match self.audio_from {
                Some(d) => match trim_audio(block, d) {
                    Some(b) => b,
                    None => continue,
                },
                None => block,
            };
            return Ok(Some(block));
        }
    }
}

/// Interleaved f32 in -1..1, whatever the decoder produced.
fn to_f32(a: &AudioFrame) -> Vec<f32> {
    let bytes = a.format.bytes();
    let n = a.samples * a.layout.channels() as usize;
    let mut out = Vec::with_capacity(n);
    for b in a.data.chunks_exact(bytes).take(n) {
        out.push(match a.format {
            SampleFormat::U8 => (b[0] as f32 - 128.0) / 128.0,
            SampleFormat::S16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
            SampleFormat::S24 => {
                (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0
            }
            SampleFormat::S32 => {
                i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0
            }
            SampleFormat::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            SampleFormat::F64 => f64::from_le_bytes(b[..8].try_into().expect("8 bytes")) as f32,
        });
    }
    out
}

/// How far before the target an audio-only seek lands (about ten MP3 frames, enough to refill
/// the 511-byte bit reservoir).
const AUDIO_PREROLL_SECONDS: f64 = 0.25;

/// Drops the part of a block before `start` seconds; `None` if all of it is earlier.
fn trim_audio(mut block: AudioBlock, start: f64) -> Option<AudioBlock> {
    let end = block.time_seconds + block.frames() as f64 / block.sample_rate as f64;
    if end <= start {
        return None;
    }
    if block.time_seconds < start {
        let skip = ((start - block.time_seconds) * block.sample_rate as f64).round() as usize;
        block
            .samples
            .drain(..skip.min(block.frames()) * block.channels as usize);
        block.time_seconds = start;
    }
    Some(block)
}
