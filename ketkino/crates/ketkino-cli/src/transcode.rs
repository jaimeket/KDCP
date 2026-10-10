//! `ketkino transcode`: decode a file, convert, encode, mux. The simple one-file, one-output
//! pipeline; the batch pipeline (jobs, presets, queues) builds on the same pieces in K5.

use ketkino_codec::{
    AudioSpec, DecoderOptions, Encoder, EncoderSettings, Frame, HwPolicy, InputFormat, MediaReader, StreamSpec, VideoSpec, convert_samples, open_encoder,
};
use ketkino_core::{CodecId, ColourInfo, Error, Packet, Rational, Result, SampleFormat, StreamKind};
use ketkino_format::{ContainerKind, MuxOptions, container_for_extension, create_muxer};
use ketkino_scale::{ChromaSiting, ConvertOptions, Filter};
use std::cmp::Ordering;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct TranscodeJob {
    /// `None` leaves video out.
    pub video: Option<(CodecId, EncoderSettings)>,
    pub audio: Option<(CodecId, EncoderSettings)>,
    /// Scale the picture to this size (aspect ratio is the caller's business).
    pub size: Option<(u32, u32)>,
    pub filter: Filter,
    /// Output frame rate: the source's by default. Frames are dropped or repeated to match.
    pub frame_rate: Option<Rational>,
    pub container: Option<ContainerKind>,
    pub mux: MuxOptions,
    /// Stop after this many video frames.
    pub max_frames: Option<u64>,
    pub hw: HwPolicy,
    /// Colour tags (and HDR static metadata) to write instead of the source's. Only the tags and
    /// the YUV matrix and range change; no tone mapping is done.
    pub colour: Option<ColourInfo>,
}

impl Default for TranscodeJob {
    fn default() -> Self {
        TranscodeJob {
            video: None,
            audio: None,
            size: None,
            filter: Filter::Lanczos3,
            frame_rate: None,
            container: None,
            mux: MuxOptions::default(),
            max_frames: None,
            hw: HwPolicy::Auto,
            colour: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TranscodeReport {
    pub video_frames: u64,
    pub audio_samples: u64,
    pub seconds: f64,
    pub bytes: u64,
}

struct Lane {
    enc: Box<dyn Encoder>,
    stream: usize,
    /// Output stream index in the muxer.
    out: usize,
    input_time: f64,
    done: bool,
}

/// A packet waiting to be written, with its decode time in seconds.
struct Queued {
    secs: f64,
    packet: Packet,
}

pub fn transcode(input: &Path, output: &Path, job: &TranscodeJob) -> Result<TranscodeReport> {
    let t0 = std::time::Instant::now();
    let demux = ketkino_format::open_path(input)?;
    let info = demux.info().clone();
    let kind =
        job.container.or_else(|| container_for_extension(output)).ok_or_else(|| Error::unsupported("can't tell the output container from the file name"))?;

    // Streams to read.
    let vstream = info.streams.iter().find(|s| s.kind == StreamKind::Video && s.video.is_some()).filter(|_| job.video.is_some());
    let astream = info.streams.iter().find(|s| s.kind == StreamKind::Audio && s.audio.is_some()).filter(|_| job.audio.is_some());
    let wanted: Vec<usize> = vstream.iter().chain(astream.iter()).map(|s| s.index).collect();
    if wanted.is_empty() {
        return Err(Error::invalid("nothing to encode: the file has none of the requested streams"));
    }
    let mut reader = MediaReader::new(demux, &wanted, DecoderOptions { hw: job.hw, gpu_surfaces: false })?;

    // Encoders.
    let mut lanes: Vec<Lane> = Vec::new();
    let mut vconv = None;
    let mut frame_dur = None;
    if let (Some(s), Some((codec, settings))) = (vstream, &job.video) {
        let v = s.video.as_ref().ok_or_else(|| Error::invalid("video stream without video info"))?;
        let (w, h) = job.size.unwrap_or((v.width, v.height));
        let rate = job.frame_rate.or(Some(v.avg_frame_rate).filter(|r| r.num > 0)).unwrap_or(Rational::new(24, 1));
        let spec = VideoSpec {
            width: w & !1,
            height: h & !1,
            frame_rate: rate,
            sar: v.sar,
            colour: job.colour.unwrap_or_else(|| encoded_colour(&v.colour, v.height)),
        };
        let enc = open_encoder(codec, &StreamSpec::Video(spec.clone()), settings)?;
        let InputFormat::Video(fmt) = enc.input() else { return Err(Error::invalid("video encoder without a pixel format")) };
        vconv = Some(ConvertOptions {
            format: fmt,
            size: Some((spec.width, spec.height)),
            filter: job.filter,
            matrix: Some(spec.colour.matrix),
            // RGB outputs upsample the source's chroma the way swscale does (centred); YUV outputs
            // keep the left siting H.264 and ProRes pictures are written with
            siting: if fmt.is_yuv() { ChromaSiting::Left } else { ChromaSiting::Centre },
            out_range: Some(spec.colour.range),
            ..Default::default()
        });
        frame_dur = Some(Rational::new(rate.den, rate.num));
        lanes.push(Lane { enc, stream: s.index, out: 0, input_time: 0.0, done: false });
    }
    if let (Some(s), Some((codec, settings))) = (astream, &job.audio) {
        let a = s.audio.as_ref().ok_or_else(|| Error::invalid("audio stream without audio info"))?;
        let spec = AudioSpec { sample_rate: a.sample_rate, channels: a.channels };
        let enc = open_encoder(codec, &StreamSpec::Audio(spec), settings)?;
        lanes.push(Lane { enc, stream: s.index, out: 0, input_time: 0.0, done: false });
    }

    // The muxer needs each stream's final description, which some encoders only know after their
    // first packet, so it is created when the first packets are released.
    let mut muxer: Option<Box<dyn ketkino_format::Muxer>> = None;
    let mut pending: Vec<Queued> = Vec::new();
    let mut report = TranscodeReport::default();
    let mut video = VideoClock { origin: None, held: None, next_out: 0, frame_dur: frame_dur.unwrap_or(Rational::new(1, 24)) };

    fn drain(lane: &mut Lane, pending: &mut Vec<Queued>) -> Result<()> {
        while let Some(mut p) = lane.enc.receive()? {
            let secs = p.dts.or(p.pts).map_or(0.0, |t| t.seconds());
            // The packet still carries the encoder's stream 0; remember the source stream so the
            // muxer index can be found at write time.
            p.stream = lane.stream;
            pending.push(Queued { secs, packet: p });
        }
        Ok(())
    }

    let order = |lanes: &[Lane]| -> Option<usize> {
        lanes.iter().enumerate().filter(|(_, l)| !l.done).min_by(|a, b| a.1.input_time.partial_cmp(&b.1.input_time).unwrap_or(Ordering::Equal)).map(|(i, _)| i)
    };

    // Writes everything in `pending` up to `upto` seconds of decode time.
    let release = |pending: &mut Vec<Queued>, lanes: &mut Vec<Lane>, muxer: &mut Option<Box<dyn ketkino_format::Muxer>>, upto: f64| -> Result<()> {
        pending.sort_by(|a, b| a.secs.partial_cmp(&b.secs).unwrap_or(Ordering::Equal));
        let cut = pending.partition_point(|q| q.secs <= upto);
        let ready: Vec<Queued> = pending.drain(..cut).collect();
        if ready.is_empty() {
            return Ok(());
        }
        if muxer.is_none() {
            let mut m = create_muxer(output, kind, job.mux.clone())?;
            for lane in lanes.iter_mut() {
                lane.out = m.add_stream(&lane.enc.params())?;
            }
            *muxer = Some(m);
        }
        if let Some(m) = muxer.as_mut() {
            for mut q in ready {
                q.packet.stream = lanes.iter().find(|l| l.stream == q.packet.stream).map_or(q.packet.stream, |l| l.out);
                m.write_packet(&q.packet)?;
            }
        }
        Ok(())
    };

    while let Some(li) = order(&lanes) {
        let stream = lanes[li].stream;
        let frame = reader.next_frame(stream)?;
        match frame {
            None => {
                if vstream.is_some_and(|s| s.index == stream) {
                    // The last source frame is shown once more at the end.
                    let tail = video.finish();
                    for f in tail {
                        send_video(&mut lanes[li], &f, vconv.as_ref(), job, &mut report)?;
                    }
                }
                lanes[li].enc.send(None)?;
                lanes[li].done = true;
                drain(&mut lanes[li], &mut pending)?;
            }
            Some(Frame::Video(f)) => {
                lanes[li].input_time = f.pts.map_or(0.0, |p| p.seconds());
                for out in video.push(f) {
                    if job.max_frames.is_none_or(|m| report.video_frames < m) {
                        send_video(&mut lanes[li], &out, vconv.as_ref(), job, &mut report)?;
                    }
                }
                drain(&mut lanes[li], &mut pending)?;
                if job.max_frames.is_some_and(|m| report.video_frames >= m) {
                    // Enough: finish every lane (audio past the last picture isn't wanted).
                    for l in lanes.iter_mut().filter(|l| !l.done) {
                        l.enc.send(None)?;
                        l.done = true;
                        drain(l, &mut pending)?;
                    }
                }
            }
            Some(Frame::Audio(a)) => {
                lanes[li].input_time = a.pts.map_or(0.0, |p| p.seconds()) + a.samples as f64 / a.sample_rate as f64;
                let want = match lanes[li].enc.input() {
                    InputFormat::Audio(f) => f,
                    InputFormat::Video(_) => SampleFormat::F32,
                };
                report.audio_samples += a.samples as u64;
                lanes[li].enc.send(Some(&Frame::Audio(convert_samples(&a, want))))?;
                drain(&mut lanes[li], &mut pending)?;
            }
        }
        // Everything older than the slowest lane's input (less the reorder window) is final.
        let slowest = lanes.iter().filter(|l| !l.done).map(|l| l.input_time).fold(f64::INFINITY, f64::min);
        release(&mut pending, &mut lanes, &mut muxer, if slowest.is_finite() { slowest - 2.0 } else { f64::INFINITY })?;
    }
    release(&mut pending, &mut lanes, &mut muxer, f64::INFINITY)?;
    let mut m = muxer.ok_or_else(|| Error::invalid("no packets were produced"))?;
    // The presented length of each stream is known now.
    for lane in &lanes {
        if let Some(d) = lane.enc.params().info.duration {
            m.set_duration(lane.out, d)?;
        }
    }
    m.finish()?;
    report.seconds = t0.elapsed().as_secs_f64();
    report.bytes = std::fs::metadata(output).map(|m| m.len()).unwrap_or(0);
    Ok(report)
}

/// Converts a picture to the encoder's format and size and sends it.
fn send_video(lane: &mut Lane, f: &ketkino_core::VideoFrame, conv: Option<&ConvertOptions>, _job: &TranscodeJob, report: &mut TranscodeReport) -> Result<()> {
    let opts = conv.ok_or_else(|| Error::invalid("no video converter"))?;
    let out = ketkino_scale::convert(f, opts)?;
    lane.enc.send(Some(&Frame::Video(out)))?;
    report.video_frames += 1;
    Ok(())
}

/// Constant-rate output from source frames with their own times: each output frame shows the
/// latest source frame at or before its centre, so frames are repeated or dropped as needed.
struct VideoClock {
    origin: Option<f64>,
    held: Option<ketkino_core::VideoFrame>,
    next_out: i64,
    frame_dur: Rational,
}

impl VideoClock {
    /// A new source frame arrives: returns the output frames that are now settled (all showing
    /// the previously held frame).
    fn push(&mut self, f: ketkino_core::VideoFrame) -> Vec<ketkino_core::VideoFrame> {
        let t = f.pts.map_or(0.0, |p| p.seconds());
        let origin = *self.origin.get_or_insert(t);
        let fd = self.frame_dur.as_f64();
        let mut out = Vec::new();
        if let Some(h) = &self.held {
            while (self.next_out as f64 + 0.5) * fd < t - origin - 1e-9 {
                out.push(h.clone());
                self.next_out += 1;
            }
        }
        self.held = Some(f);
        out
    }

    /// The stream ended: the last frame is shown once.
    fn finish(&mut self) -> Vec<ketkino_core::VideoFrame> {
        self.held.take().map_or_else(Vec::new, |h| {
            self.next_out += 1;
            vec![h]
        })
    }
}

/// The colour tags to write: the source's, with anything unspecified filled in by size.
fn encoded_colour(c: &ColourInfo, height: u32) -> ColourInfo {
    let mut c = *c;
    if c.matrix == ketkino_core::ColourMatrix::Unspecified || c.matrix == ketkino_core::ColourMatrix::Identity {
        c.matrix = if height >= 720 { ketkino_core::ColourMatrix::Bt709 } else { ketkino_core::ColourMatrix::Bt601 };
    }
    if c.primaries == ketkino_core::ColourPrimaries::Unspecified {
        c.primaries = if height >= 720 { ketkino_core::ColourPrimaries::Bt709 } else { ketkino_core::ColourPrimaries::Smpte170m };
    }
    if c.transfer == ketkino_core::TransferFunction::Unspecified {
        c.transfer = ketkino_core::TransferFunction::Bt709;
    }
    if c.range == ketkino_core::ColourRange::Unspecified {
        c.range = ketkino_core::ColourRange::Limited;
    }
    c
}
