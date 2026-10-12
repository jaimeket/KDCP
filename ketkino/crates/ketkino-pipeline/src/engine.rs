//! The running pipeline: a decode thread, a thread per encoded stream (filters, conversion,
//! encoder) and the writer, joined by bounded queues. Frames sit in at most `queue_frames`
//! places between stages, so memory does not grow with the length of the file.

use crate::job::{Control, TranscodeJob};
use crate::plan::{Plan, audio_chain, fit_of, video_chain};
use crate::sink::PacketSink;
use ketkino_codec::{AudioSpec, DecoderOptions, Encoder, Frame, InputFormat, MediaReader, StreamSpec, convert_samples, open_encoder};
use ketkino_core::{AudioFrame, Error, Packet, Result, SampleFormat, Timestamp, VideoFrame};
use ketkino_filter::{AudioFilter, FrameRate, VideoFilter, flush_audio, flush_video, run_audio, run_video};
use ketkino_format::StreamParams;
use ketkino_scale::{ConvertOptions, convert};
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

/// What part of the file to encode.
#[derive(Clone, Debug, Default)]
pub(crate) struct Slice {
    pub video: bool,
    pub audio: bool,
    /// Output pictures `start..end` (counting from the first picture); `None` is to the end.
    pub frames: Option<(u64, Option<u64>)>,
}

impl Slice {
    pub fn all() -> Slice {
        Slice { video: true, audio: true, frames: None }
    }
}

#[derive(Default)]
pub(crate) struct Counts {
    pub video_frames: AtomicU64,
    pub audio_samples: AtomicU64,
}

struct Flags {
    /// Something failed or the job was cancelled: everyone stops.
    abort: AtomicBool,
    ctl: Control,
}

impl Flags {
    fn halted(&self) -> bool {
        self.abort.load(AtomicOrdering::Relaxed) || self.ctl.cancel.is_cancelled()
    }
}

enum Msg {
    First { lane: usize, params: Box<StreamParams> },
    Packet { lane: usize, packet: Packet },
    Done { lane: usize, params: Box<StreamParams> },
}

fn closed<T>(_: T) -> Error {
    Error::Cancelled
}

/// Sends the encoder's finished packets to the writer; the first one also carries the stream's
/// description, which some encoders only know by then.
struct Outbox<'a> {
    lane: usize,
    tx: &'a SyncSender<Msg>,
    first: bool,
}

impl Outbox<'_> {
    fn drain(&mut self, enc: &mut dyn Encoder) -> Result<()> {
        while let Some(p) = enc.receive()? {
            if self.first {
                self.first = false;
                self.tx.send(Msg::First { lane: self.lane, params: Box::new(enc.params()) }).map_err(closed)?;
            }
            self.tx.send(Msg::Packet { lane: self.lane, packet: p }).map_err(closed)?;
        }
        Ok(())
    }

    fn finish(&mut self, enc: &mut dyn Encoder) -> Result<()> {
        enc.send(None)?;
        self.drain(enc)?;
        self.tx.send(Msg::Done { lane: self.lane, params: Box::new(enc.params()) }).map_err(closed)
    }
}

pub(crate) fn open_video_encoder(plan: &Plan, job: &TranscodeJob) -> Result<Box<dyn Encoder>> {
    let (codec, settings) = job.video.as_ref().ok_or_else(|| Error::invalid("no video codec"))?;
    let spec = plan.vspec.clone().ok_or_else(|| Error::invalid("no video stream"))?;
    open_encoder(codec, &StreamSpec::Video(spec), settings)
}

pub(crate) fn open_audio_encoder(plan: &Plan, job: &TranscodeJob) -> Result<Box<dyn Encoder>> {
    let (codec, settings) = job.audio.as_ref().ok_or_else(|| Error::invalid("no audio codec"))?;
    let spec: AudioSpec = plan.aspec.clone().ok_or_else(|| Error::invalid("no audio stream"))?;
    open_encoder(codec, &StreamSpec::Audio(spec), settings)
}

/// One output of a run: what to make, and where the packets go.
pub(crate) struct Output<'a> {
    pub plan: &'a Plan,
    pub job: &'a TranscodeJob,
    pub slice: Slice,
    pub sink: &'a mut dyn PacketSink,
}

/// Runs `slice` of the job into `sink`. Returns the pictures and audio samples written.
pub(crate) fn run(plan: &Plan, job: &TranscodeJob, slice: &Slice, sink: &mut dyn PacketSink, ctl: &Control) -> Result<(u64, u64)> {
    let out = Output { plan, job, slice: slice.clone(), sink };
    Ok(run_outputs(vec![out], ctl)?.remove(0))
}

/// Decodes the input once and feeds every output: each has its own filters, encoder and sink.
pub(crate) fn run_outputs(mut outputs: Vec<Output>, ctl: &Control) -> Result<Vec<(u64, u64)>> {
    let first = outputs.first().ok_or_else(|| Error::invalid("no outputs"))?;
    let (plan0, job0) = (first.plan, first.job);
    let want_v: Vec<bool> = outputs.iter().map(|o| o.slice.video && o.plan.vstream.is_some()).collect();
    let want_a: Vec<bool> = outputs.iter().map(|o| o.slice.audio && o.plan.astream.is_some()).collect();
    if outputs.iter().enumerate().any(|(i, _)| !want_v[i] && !want_a[i]) {
        return Err(Error::invalid("nothing to encode"));
    }
    if outputs.len() > 1 && outputs.iter().any(|o| o.slice.frames.is_some_and(|(s, _)| s > 0)) {
        return Err(Error::unsupported("part of a file can be encoded to one output at a time"));
    }
    let vstream = outputs.iter().zip(&want_v).find(|(_, w)| **w).and_then(|(o, _)| o.plan.vstream);
    let astream = outputs.iter().zip(&want_a).find(|(_, w)| **w).and_then(|(o, _)| o.plan.astream);
    let streams: Vec<usize> = [vstream, astream].into_iter().flatten().collect();
    // Surfaces when some output can encode them as they are; the others download them.
    let gpu_surfaces = outputs.iter().zip(&want_v).any(|(o, w)| *w && o.plan.surfaces);
    let mut reader = MediaReader::new(ketkino_format::open_path(&plan0.input)?, &streams, DecoderOptions { hw: job0.hw, gpu_surfaces })?;
    // Where to start reading: a segment starts at its first picture's time.
    let seek_to = match (vstream, outputs[0].slice.frames) {
        (Some(_), Some((start, _))) if start > 0 => Some(plan0.origin + start as f64 / plan0.rate.as_f64()),
        _ => None,
    };
    if let (Some(t), Some(vs)) = (seek_to, vstream) {
        let tb = plan0.info.streams.iter().find(|s| s.index == vs).map_or(ketkino_core::Rational::new(1, 90000), |s| s.time_base);
        reader.seek_raw(Timestamp::new((t / tb.as_f64()).floor() as i64, tb))?;
    }

    let flags = Flags { abort: AtomicBool::new(false), ctl: ctl.clone() };
    let counts: Vec<Counts> = outputs.iter().map(|_| Counts::default()).collect();
    let cuts: Vec<AtomicBool> = outputs.iter().map(|_| AtomicBool::new(false)).collect();
    let mut vtxs = Vec::new();
    let mut atxs = Vec::new();
    // Per output: the receivers and encoders its threads take.
    struct Wiring {
        vrx: Option<Receiver<VideoFrame>>,
        arx: Option<Receiver<AudioFrame>>,
        venc: Option<Box<dyn Encoder>>,
        aenc: Option<Box<dyn Encoder>>,
    }
    let mut wiring = Vec::new();
    for (i, o) in outputs.iter().enumerate() {
        let lim = o.job.limits;
        let (mut w, mut a) = (None, None);
        if want_v[i] {
            let (tx, rx) = sync_channel::<VideoFrame>(lim.queue_frames.max(1));
            vtxs.push(tx);
            w = Some(rx);
        }
        if want_a[i] {
            let (tx, rx) = sync_channel::<AudioFrame>(lim.queue_frames.max(1) * 4);
            atxs.push(tx);
            a = Some(rx);
        }
        wiring.push(Wiring {
            vrx: w,
            arx: a,
            venc: if want_v[i] { Some(open_video_encoder(o.plan, o.job)?) } else { None },
            aenc: if want_a[i] { Some(open_audio_encoder(o.plan, o.job)?) } else { None },
        });
    }

    let results: Vec<Result<()>> = std::thread::scope(|scope| {
        let flags = &flags;
        let mut handles: Vec<std::thread::ScopedJoinHandle<'_, Result<()>>> = Vec::new();
        let decode = scope.spawn(move || {
            let r = decode_loop(reader, vstream, vtxs, astream, atxs, seek_to, flags);
            if r.is_err() {
                flags.abort.store(true, AtomicOrdering::SeqCst);
            }
            r
        });
        for (i, (o, w)) in outputs.iter_mut().zip(wiring).enumerate() {
            let (plan, job, slice) = (o.plan, o.job, o.slice.clone());
            let sink: &mut dyn PacketSink = &mut *o.sink;
            let lim = job.limits;
            let (ptx, prx) = sync_channel::<Msg>(lim.queue_packets.max(2));
            let (counts, cut) = (&counts[i], &cuts[i]);
            let mut nlanes = 0;
            if let (Some(rx), Some(enc)) = (w.vrx, w.venc) {
                let (ptx, lane) = (ptx.clone(), nlanes);
                nlanes += 1;
                handles.push(scope.spawn(move || {
                    let r = video_stage(plan, job, &slice, rx, enc, lane, &ptx, flags, counts, cut);
                    if r.is_err() {
                        flags.abort.store(true, AtomicOrdering::SeqCst);
                    }
                    r
                }));
            }
            if let (Some(rx), Some(enc)) = (w.arx, w.aenc) {
                let (ptx, lane) = (ptx.clone(), nlanes);
                nlanes += 1;
                handles.push(scope.spawn(move || {
                    let r = audio_stage(plan, job, rx, enc, lane, &ptx, flags, counts, cut);
                    if r.is_err() {
                        flags.abort.store(true, AtomicOrdering::SeqCst);
                    }
                    r
                }));
            }
            handles.push(scope.spawn(move || {
                let r = write_loop(prx, nlanes, sink, flags);
                if r.is_err() {
                    flags.abort.store(true, AtomicOrdering::SeqCst);
                }
                r
            }));
        }
        let mut res = vec![decode.join().unwrap_or_else(|_| Err(Error::invalid("the decoder thread panicked")))];
        for h in handles {
            res.push(h.join().unwrap_or_else(|_| Err(Error::invalid("a pipeline thread panicked"))));
        }
        res
    });

    // The first real error wins; "cancelled" from a closed queue is only a consequence.
    let mut first = None;
    for r in results {
        match r {
            Err(Error::Cancelled) => {}
            Err(e) if first.is_none() => first = Some(e),
            _ => {}
        }
    }
    if let Some(e) = first {
        return Err(e);
    }
    if ctl.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(counts.iter().map(|c| (c.video_frames.load(AtomicOrdering::Relaxed), c.audio_samples.load(AtomicOrdering::Relaxed))).collect())
}

/// Reads and decodes, handing each lane's frames to every output that wants them, in time
/// order (the lane that is furthest behind goes next, so neither runs ahead of the other).
fn decode_loop(
    mut reader: MediaReader,
    vstream: Option<usize>,
    mut vtx: Vec<SyncSender<VideoFrame>>,
    astream: Option<usize>,
    mut atx: Vec<SyncSender<AudioFrame>>,
    seek_to: Option<f64>,
    flags: &Flags,
) -> Result<()> {
    struct Lane {
        stream: usize,
        time: f64,
        done: bool,
    }
    let mut lanes: Vec<Lane> = [vstream, astream].into_iter().flatten().map(|stream| Lane { stream, time: 0.0, done: false }).collect();
    // After a seek the picture at or before the target is kept (the frame-rate stage needs the
    // one that is on screen at the start); the ones before it are dropped.
    let mut held: Option<VideoFrame> = None;
    let mut seeking = seek_to;
    fn fan<T: Clone>(txs: &mut Vec<SyncSender<T>>, item: T) {
        // The last output gets the frame itself; the others a copy. Outputs that have gone are dropped.
        let n = txs.len();
        let mut item = Some(item);
        let mut dead = Vec::new();
        for (i, tx) in txs.iter().enumerate() {
            let v = if i + 1 == n { item.take() } else { item.clone() };
            if v.is_some_and(|v| tx.send(v).is_err()) {
                dead.push(i);
            }
        }
        for i in dead.into_iter().rev() {
            txs.remove(i);
        }
    }
    loop {
        if flags.halted() {
            return Ok(());
        }
        let Some(li) =
            lanes.iter().enumerate().filter(|(_, l)| !l.done).min_by(|a, b| a.1.time.partial_cmp(&b.1.time).unwrap_or(Ordering::Equal)).map(|(i, _)| i)
        else {
            return Ok(());
        };
        let stream = lanes[li].stream;
        match reader.next_frame(stream)? {
            None => {
                if Some(stream) == vstream {
                    if let Some(h) = held.take() {
                        fan(&mut vtx, h);
                    }
                    vtx.clear();
                } else {
                    atx.clear();
                }
                lanes[li].done = true;
            }
            Some(Frame::Video(f)) => {
                let t = f.pts.map_or(0.0, |p| p.seconds());
                lanes[li].time = t;
                match seeking {
                    Some(target) if t <= target + 1e-9 => held = Some(f),
                    _ => {
                        seeking = None;
                        if let Some(h) = held.take() {
                            fan(&mut vtx, h);
                        }
                        fan(&mut vtx, f);
                    }
                }
                if vtx.is_empty() {
                    lanes[li].done = true;
                }
            }
            Some(Frame::Audio(a)) => {
                lanes[li].time = a.pts.map_or(0.0, |p| p.seconds()) + a.samples as f64 / a.sample_rate as f64;
                fan(&mut atx, a);
                if atx.is_empty() {
                    lanes[li].done = true;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn video_stage(
    plan: &Plan,
    job: &TranscodeJob,
    slice: &Slice,
    rx: Receiver<VideoFrame>,
    mut enc: Box<dyn Encoder>,
    lane: usize,
    tx: &SyncSender<Msg>,
    flags: &Flags,
    counts: &Counts,
    cut: &AtomicBool,
) -> Result<()> {
    let conv = plan.vconv.clone().ok_or_else(|| Error::invalid("no video converter"))?;
    // With surfaces, the fit is done when the picture is sent (on the GPU when it can be).
    let mut chain = video_chain(job, plan.rate, plan.origin, !plan.surfaces);
    let mut pictures = Pictures::new(conv, if plan.surfaces { fit_of(job) } else { None });
    let (start, mut end) = slice.frames.unwrap_or((0, None));
    if let Some(m) = job.max_frames {
        end = Some(end.map_or(start + m, |e| e.min(start + m)));
    }
    let mut clock = FrameRate::new(plan.rate).with_origin(plan.origin).with_range(start, end);
    let mut out = Outbox { lane, tx, first: true };
    let mut sent = |f: VideoFrame, enc: &mut Box<dyn Encoder>, out: &mut Outbox| -> Result<()> {
        pictures.send(enc.as_mut(), f)?;
        counts.video_frames.fetch_add(1, AtomicOrdering::Relaxed);
        flags.ctl.progress.add_frames(1);
        out.drain(enc.as_mut())
    };
    'frames: for f in rx.iter() {
        if flags.halted() {
            return Err(Error::Cancelled);
        }
        // Filters work on CPU frames.
        let f = if plan.surfaces { f } else { f.to_cpu()? };
        for filtered in run_video(&mut chain, f)? {
            for o in ketkino_filter::VideoFilter::process(&mut clock, filtered)? {
                sent(o, &mut enc, &mut out)?;
            }
            if clock.done() {
                // The last wanted picture is out; this output's sound past it isn't wanted.
                cut.store(true, AtomicOrdering::SeqCst);
                break 'frames;
            }
        }
    }
    if !clock.done() {
        for filtered in flush_video(&mut chain)? {
            for o in clock.process(filtered)? {
                sent(o, &mut enc, &mut out)?;
            }
        }
        for o in clock.flush()? {
            sent(o, &mut enc, &mut out)?;
        }
    }
    pictures.flush(enc.as_mut())?;
    out.finish(enc.as_mut())
}

/// Brings pictures to the encoder's format and size and sends them, the cheapest way that works:
/// 1. a hardware surface the encoder takes as it is (no copy, no conversion);
/// 2. a hardware surface scaled and placed on the GPU into a surface the encoder takes (no CPU
///    copy; `Lanczos`-class taps, the same as on the CPU);
/// 3. on the CPU: download, fit, convert.
struct Pictures {
    conv: ConvertOptions,
    /// The fit left out of the filter chain (done here).
    fit: Option<ketkino_filter::Fit>,
    #[cfg(target_os = "macos")]
    gpu: GpuDraw,
    /// The picture being drawn on the GPU, sent once the next one is submitted (or at the end).
    #[cfg(target_os = "macos")]
    pending: Option<ketkino_gpu::PendingDraw>,
    /// A draw failed: no more for this output.
    #[cfg(target_os = "macos")]
    gpu_failed: bool,
}

#[cfg(target_os = "macos")]
enum GpuDraw {
    Untried,
    Ready(Box<(ketkino_gpu::GpuConverter, ketkino_hw::SurfacePool)>),
    Unavailable,
}

impl Pictures {
    fn new(conv: ConvertOptions, fit: Option<ketkino_filter::Fit>) -> Self {
        Pictures {
            conv,
            fit,
            #[cfg(target_os = "macos")]
            gpu: if std::env::var("KETKINO_GPU").is_ok_and(|v| v.trim() == "0") { GpuDraw::Unavailable } else { GpuDraw::Untried },
            #[cfg(target_os = "macos")]
            pending: None,
            #[cfg(target_os = "macos")]
            gpu_failed: false,
        }
    }

    /// Sends the picture still being drawn, if any.
    fn flush(&mut self, enc: &mut dyn Encoder) -> Result<()> {
        #[cfg(target_os = "macos")]
        if let (Some(p), GpuDraw::Ready(g)) = (self.pending.take(), &self.gpu) {
            let f = g.0.finish_draw(p)?;
            return enc.send(Some(&Frame::Video(f)));
        }
        let _ = enc;
        Ok(())
    }

    fn send(&mut self, enc: &mut dyn Encoder, f: VideoFrame) -> Result<()> {
        // Surfaces keep their range: the encoder writes the stream's own, so they must agree.
        let surface_ok =
            matches!(f.data, ketkino_core::FrameData::Surface(_)) && self.conv.crop.is_none() && self.conv.out_range.is_none_or(|r| r == f.colour.range);
        let size = self.conv.size.unwrap_or((f.width, f.height));
        if surface_ok {
            let place = match &self.fit {
                Some(fit) => {
                    let p = fit.placement(f.width, f.height, f.sar, f.format);
                    #[cfg(target_os = "macos")]
                    let p = ketkino_gpu::Placement { crop: p.crop, size: p.size, at: p.at };
                    p
                }
                #[cfg(target_os = "macos")]
                None => ketkino_gpu::Placement { crop: None, size, at: (0, 0) },
                #[cfg(not(target_os = "macos"))]
                None => ketkino_filter::Placement { crop: None, size, at: (0, 0) },
            };
            // As it is only when nothing changes but the layout: a change of chroma subsampling
            // (4:2:0 to ProRes's 4:2:2) is drawn on the GPU, whose chroma interpolation is closer
            // to the source than VideoToolbox's own conversion (4-6 dB on Cb/Cr, measured on two
            // 1080p H.264 sources; about 10% slower).
            let same_chroma = enc.surface_format().is_none_or(|s| s.chroma_shift() == f.format.chroma_shift());
            let identity = same_chroma && place.crop.is_none() && place.size == (f.width, f.height) && place.at == (0, 0) && size == (f.width, f.height);
            if identity && enc.takes_surface(&f) {
                self.flush(enc)?;
                return enc.send(Some(&Frame::Video(f)));
            }
            #[cfg(target_os = "macos")]
            if let Some(drawn) = self.draw(enc, &f, &place, size) {
                // One picture in flight: the GPU draws this one while the encoder takes the last.
                if let (Some(prev), GpuDraw::Ready(g)) = (self.pending.replace(drawn), &self.gpu) {
                    let prev = g.0.finish_draw(prev)?;
                    return enc.send(Some(&Frame::Video(prev)));
                }
                return Ok(());
            }
        }
        self.flush(enc)?;
        let mut f = f.to_cpu()?;
        if let Some(fit) = &mut self.fit {
            f = fit.process(f)?.remove(0);
        }
        let out = convert(&f, &self.conv)?;
        enc.send(Some(&Frame::Video(out)))
    }

    /// The picture drawn on the GPU into a surface the encoder takes, or `None` (no GPU, or the
    /// encoder takes no surfaces): the caller then works on the CPU. A GPU failure is logged once
    /// and the GPU isn't tried again for this output.
    #[cfg(target_os = "macos")]
    fn draw(&mut self, enc: &dyn Encoder, f: &VideoFrame, place: &ketkino_gpu::Placement, size: (u32, u32)) -> Option<ketkino_gpu::PendingDraw> {
        if matches!(self.gpu, GpuDraw::Untried) {
            let full = f.colour.range == ketkino_core::ColourRange::Full;
            let made = enc.surface_format().and_then(|fmt| {
                let gpu = ketkino_gpu::GpuConverter::new()?;
                let pool = ketkino_hw::SurfacePool::new(fmt, full, size.0, size.1).map_err(|e| log::info!("no output surfaces: {e}")).ok()?;
                Some(Box::new((gpu, pool)))
            });
            self.gpu = made.map_or(GpuDraw::Unavailable, GpuDraw::Ready);
        }
        let GpuDraw::Ready(g) = &self.gpu else { return None };
        if self.gpu_failed {
            return None;
        }
        match g.0.submit_draw(f, place, self.conv.filter, &g.1) {
            Ok(mut d) if enc.takes_surface(d.frame()) => {
                if self.fit.is_some() {
                    d.set_sar(ketkino_core::Rational::new(1, 1));
                }
                Some(d)
            }
            Ok(_) => {
                log::warn!("the encoder refused a GPU surface; using the CPU");
                // Keep the context: a picture drawn before may still be in flight.
                self.gpu_failed = true;
                None
            }
            Err(e) => {
                log::warn!("GPU scaling failed ({e}); using the CPU");
                // Keep the context: a picture drawn before may still be in flight.
                self.gpu_failed = true;
                None
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn audio_stage(
    plan: &Plan,
    job: &TranscodeJob,
    rx: Receiver<AudioFrame>,
    mut enc: Box<dyn Encoder>,
    lane: usize,
    tx: &SyncSender<Msg>,
    flags: &Flags,
    counts: &Counts,
    cut: &AtomicBool,
) -> Result<()> {
    let mut chain: Vec<Box<dyn AudioFilter>> = audio_chain(job, Some(plan.loudnorm_db.unwrap_or(0.0)));
    let want = match enc.input() {
        InputFormat::Audio(f) => f,
        InputFormat::Video(_) => SampleFormat::F32,
    };
    let mut out = Outbox { lane, tx, first: true };
    let mut align = Aligner { origin: plan.origin, started: false, skip: 0 };
    let end_secs = job.max_frames.filter(|_| plan.vstream.is_some()).map(|m| plan.origin + m as f64 / plan.rate.as_f64());
    let feed = |frames: Vec<AudioFrame>, enc: &mut Box<dyn Encoder>, out: &mut Outbox| -> Result<()> {
        for a in frames {
            counts.audio_samples.fetch_add(a.samples as u64, AtomicOrdering::Relaxed);
            enc.send(Some(&Frame::Audio(convert_samples(&a, want))))?;
            out.drain(enc.as_mut())?;
        }
        Ok(())
    };
    for a in rx.iter() {
        if flags.halted() {
            return Err(Error::Cancelled);
        }
        if cut.load(AtomicOrdering::Relaxed) {
            break;
        }
        let a = convert_samples(&a, SampleFormat::F32);
        let mut over = false;
        for a in align.apply(a, plan.vstream.is_some()) {
            // Sound past the last picture isn't wanted (`--frames`): cut exactly at its end.
            let Some(a) = (match end_secs {
                Some(end) => trim_to(a, end, &mut over),
                None => Some(a),
            }) else {
                continue;
            };
            let frames = run_audio(&mut chain, a)?;
            feed(frames, &mut enc, &mut out)?;
        }
        if over {
            break;
        }
    }
    let tail = flush_audio(&mut chain)?;
    feed(tail, &mut enc, &mut out)?;
    out.finish(enc.as_mut())
}

/// The part of `a` before `end` seconds; `over` is set once the end has been reached.
fn trim_to(mut a: AudioFrame, end: f64, over: &mut bool) -> Option<AudioFrame> {
    let t0 = a.pts.map_or(0.0, |p| p.seconds());
    let allowed = ((end - t0) * a.sample_rate as f64).round();
    if allowed <= 0.0 {
        *over = true;
        return None;
    }
    if (allowed as usize) < a.samples {
        let keep = allowed as usize;
        a.data.truncate(keep * a.layout.channels() as usize * a.format.bytes());
        a.samples = keep;
        *over = true;
    }
    Some(a)
}

/// Lines the sound up with the first picture: silence is added when the sound starts later, and
/// the part that comes before the picture is dropped when it starts earlier.
struct Aligner {
    origin: f64,
    started: bool,
    skip: usize,
}

impl Aligner {
    fn apply(&mut self, mut a: AudioFrame, with_video: bool) -> Vec<AudioFrame> {
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            if with_video {
                let t = a.pts.map_or(self.origin, |p| p.seconds());
                let delta = t - self.origin;
                let rate = a.sample_rate as f64;
                if delta > 0.5 / rate {
                    let n = (delta * rate).round() as usize;
                    let mut s = AudioFrame::silence(SampleFormat::F32, a.layout.clone(), a.sample_rate, n);
                    s.pts = a.pts.map(|p| Timestamp::new((self.origin * p.time_base.recip().as_f64()).round() as i64, p.time_base));
                    out.push(s);
                } else if delta < -0.5 / rate {
                    self.skip = (-delta * rate).round() as usize;
                }
            }
        }
        if self.skip > 0 {
            let n = self.skip.min(a.samples);
            let bytes = n * a.layout.channels() as usize * a.format.bytes();
            a.data.drain(..bytes);
            a.samples -= n;
            self.skip -= n;
            if let Some(p) = a.pts {
                a.pts = Some(Timestamp::new(p.value + (n as f64 * p.time_base.recip().as_f64() / a.sample_rate as f64).round() as i64, p.time_base));
            }
        }
        if a.samples > 0 {
            out.push(a);
        }
        out
    }
}

struct LaneState {
    params: Option<StreamParams>,
    last: f64,
    done: bool,
    finals: Option<StreamParams>,
}

/// Puts the packets of all lanes in decode-time order and hands them to the sink. A packet can
/// go out once no lane that is still running can produce an earlier one.
fn write_loop(rx: Receiver<Msg>, nlanes: usize, sink: &mut dyn PacketSink, flags: &Flags) -> Result<()> {
    let mut lanes: Vec<LaneState> = (0..nlanes).map(|_| LaneState { params: None, last: f64::NEG_INFINITY, done: false, finals: None }).collect();
    let mut pending: Vec<(f64, usize, Packet)> = Vec::new();
    let mut started = false;
    let release = |lanes: &mut Vec<LaneState>, pending: &mut Vec<(f64, usize, Packet)>, started: &mut bool, sink: &mut dyn PacketSink| -> Result<()> {
        if !*started {
            if !lanes.iter().all(|l| l.params.is_some() || l.done) {
                return Ok(());
            }
            let ls: Vec<(usize, StreamParams)> = lanes.iter().enumerate().filter_map(|(i, l)| l.params.clone().map(|p| (i, p))).collect();
            if ls.is_empty() {
                return Ok(());
            }
            sink.start(&ls)?;
            *started = true;
        }
        let bound = lanes.iter().filter(|l| !l.done).map(|l| l.last).fold(f64::INFINITY, f64::min);
        pending.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
        let cut = pending.partition_point(|q| q.0 <= bound);
        for (_, lane, p) in pending.drain(..cut) {
            sink.write(lane, p)?;
        }
        Ok(())
    };
    for msg in rx.iter() {
        if flags.halted() {
            return Err(Error::Cancelled);
        }
        match msg {
            Msg::First { lane, params } => lanes[lane].params = Some(*params),
            Msg::Packet { lane, packet } => {
                let secs = packet.dts.or(packet.pts).map_or(0.0, |t| t.seconds());
                lanes[lane].last = lanes[lane].last.max(secs);
                pending.push((secs, lane, packet));
            }
            Msg::Done { lane, params } => {
                lanes[lane].done = true;
                lanes[lane].finals = Some(*params);
            }
        }
        release(&mut lanes, &mut pending, &mut started, sink)?;
    }
    if flags.halted() {
        return Err(Error::Cancelled);
    }
    if lanes.iter().any(|l| !l.done) {
        // A stage ended without saying so: it failed, and its error is reported by its thread.
        return Err(Error::Cancelled);
    }
    release(&mut lanes, &mut pending, &mut started, sink)?;
    if !started {
        // Nothing was produced (a segment past the end of the file, or no packets at all).
        let finals: Vec<(usize, StreamParams)> = lanes.iter().enumerate().filter_map(|(i, l)| l.finals.clone().map(|p| (i, p))).collect();
        if finals.is_empty() {
            return Err(Error::invalid("no packets were produced"));
        }
        return sink.finish(&finals).map(|_| ());
    }
    let finals: Vec<(usize, StreamParams)> = lanes.iter().enumerate().filter_map(|(i, l)| l.finals.clone().map(|p| (i, p))).collect();
    sink.finish(&finals).map(|_| ())
}
