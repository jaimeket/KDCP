//! Working out what a job does to a particular file: which streams, the encoders' input
//! description, the converters, and the filter chains.

use crate::job::{AudioFilterSpec, Control, TranscodeJob, VideoFilterSpec};
use ketkino_codec::{AudioSpec, DecoderOptions, Frame, MediaReader, VideoSpec, convert_samples};
use ketkino_core::{ChannelLayout, CodecId, ColourInfo, Error, Rational, Result, SampleFormat, StreamKind};
use ketkino_filter::{
    AudioFilter, Burnin, Crop, Deinterlace, Fit, Gain, LoudnessMeter, Pad, Remix, Resample, Scale, Tonemap, VideoFilter, flush_audio, run_audio,
};
use ketkino_format::{ContainerKind, MediaInfo, StreamInfo, VideoInfo, container_for_extension};
use ketkino_scale::{ChromaSiting, ConvertOptions};
use std::path::{Path, PathBuf};

pub(crate) struct Plan {
    pub input: PathBuf,
    pub info: MediaInfo,
    pub kind: ContainerKind,
    pub vstream: Option<usize>,
    pub astream: Option<usize>,
    pub vspec: Option<VideoSpec>,
    pub vconv: Option<ConvertOptions>,
    /// Decoded hardware surfaces can go straight to the video encoder (a VideoToolbox encoder and
    /// no picture filters but a fit): as they are when the size is right, else scaled and placed
    /// on the GPU into a surface the encoder takes. No CPU copy either way.
    pub surfaces: bool,
    /// Output frame rate.
    pub rate: Rational,
    /// Time of the first picture (or first audio sample if there is none), in seconds.
    pub origin: f64,
    pub aspec: Option<AudioSpec>,
    /// The gain `loudnorm` calls for, in dB.
    pub loudnorm_db: Option<f32>,
    /// Start timecode to write, from the source, in the output frame rate.
    pub timecode: Option<String>,
    /// Estimated number of output pictures (0 when the source doesn't say how long it is).
    pub total_frames: u64,
}

pub(crate) fn video_info(s: &StreamInfo) -> Result<&VideoInfo> {
    s.video.as_ref().ok_or_else(|| Error::invalid("video stream without video info"))
}

/// The colour tags to write: the source's, with anything unspecified filled in by size.
pub(crate) fn encoded_colour(c: &ColourInfo, height: u32) -> ColourInfo {
    use ketkino_core::{ColourMatrix, ColourPrimaries, ColourRange, TransferFunction};
    let mut c = *c;
    if c.matrix == ColourMatrix::Unspecified || c.matrix == ColourMatrix::Identity {
        c.matrix = if height >= 720 { ColourMatrix::Bt709 } else { ColourMatrix::Bt601 };
    }
    if c.primaries == ColourPrimaries::Unspecified {
        c.primaries = if height >= 720 { ColourPrimaries::Bt709 } else { ColourPrimaries::Smpte170m };
    }
    if c.transfer == TransferFunction::Unspecified {
        c.transfer = TransferFunction::Bt709;
    }
    if c.range == ColourRange::Unspecified {
        c.range = ColourRange::Limited;
    }
    c
}

/// Builds the video filters a job lists (and the fit to a size, if asked), in order.
/// The picture filters. With `fit` false the closing `Fit` (from `job.size` and `job.fit`) is
/// left out, for a caller that places pictures itself ([`fit_of`]).
pub(crate) fn video_chain(job: &TranscodeJob, rate: Rational, origin: f64, fit: bool) -> Vec<Box<dyn VideoFilter>> {
    let mut chain: Vec<Box<dyn VideoFilter>> = Vec::new();
    for spec in &job.video_filters {
        chain.push(match spec {
            VideoFilterSpec::Crop { x, y, width, height } => Box::new(Crop::new(*x, *y, *width, *height)),
            VideoFilterSpec::Pad { width, height, rgb } => Box::new(Pad { width: *width, height: *height, at: None, rgb: *rgb }),
            VideoFilterSpec::Scale { width, height } => Box::new(Scale::new(*width, *height, job.filter)),
            VideoFilterSpec::Deinterlace { mode, tff, all_frames } => {
                let d = Deinterlace::new((*mode).into());
                let d = if *all_frames { d.all_frames() } else { d };
                Box::new(match tff {
                    Some(t) => d.top_field_first(*t),
                    None => d,
                })
            }
            VideoFilterSpec::Tonemap { curve, knee, peak_nits } => {
                let t = Tonemap::new(curve.curve(*knee));
                Box::new(match peak_nits {
                    Some(p) => t.with_peak(*p),
                    None => t,
                })
            }
            VideoFilterSpec::Burnin { text, position, size, start_frame } => {
                let mut b = Burnin::new(text.clone(), (rate.num as u32, rate.den as u32)).at((*position).into()).starting_at(*start_frame).with_origin(origin);
                b.size = *size;
                Box::new(b)
            }
        });
    }
    if let Some(f) = fit.then(|| fit_of(job)).flatten() {
        chain.push(Box::new(f));
    }
    chain
}

/// The `Fit` that closes the picture chain, if the job has one.
pub(crate) fn fit_of(job: &TranscodeJob) -> Option<Fit> {
    let ((w, h), mode) = (job.size?, job.fit.mode()?);
    Some(Fit::new(w & !1, h & !1, mode, job.filter))
}

/// Builds the audio filters; `loudnorm_db` is what a `loudnorm` step applies (`None`: stop the
/// chain at the first `loudnorm`, which is how it is measured).
pub(crate) fn audio_chain(job: &TranscodeJob, loudnorm_db: Option<f32>) -> Vec<Box<dyn AudioFilter>> {
    let mut chain: Vec<Box<dyn AudioFilter>> = Vec::new();
    // Resample needs the input rate, which is known only when frames arrive: `Lazy` waits for it.
    for spec in &job.audio_filters {
        match spec {
            AudioFilterSpec::Resample { rate } => chain.push(Box::new(LazyResample { out: *rate, inner: None })),
            AudioFilterSpec::Remix { channels } => chain.push(Box::new(Remix::new(ChannelLayout::from_count(*channels)))),
            AudioFilterSpec::Gain { db } => chain.push(Box::new(Gain::db(*db))),
            AudioFilterSpec::Loudnorm { .. } => match loudnorm_db {
                Some(db) => chain.push(Box::new(Gain::db(db))),
                None => break,
            },
        }
    }
    chain
}

/// A resampler that learns the input rate from the first frame.
struct LazyResample {
    out: u32,
    inner: Option<Resample>,
}

impl AudioFilter for LazyResample {
    fn name(&self) -> &'static str {
        "resample"
    }
    fn process(&mut self, f: ketkino_core::AudioFrame) -> Result<Vec<ketkino_core::AudioFrame>> {
        let r = self.inner.get_or_insert_with(|| Resample::new(f.sample_rate, self.out));
        r.process(f)
    }
    fn flush(&mut self) -> Result<Vec<ketkino_core::AudioFrame>> {
        self.inner.as_mut().map_or(Ok(Vec::new()), |r| r.flush())
    }
}

/// Integrated loudness of the audio after the filters that come before `loudnorm`, and the gain
/// in dB that reaches the target within the true-peak ceiling.
fn measure_loudnorm(input: &Path, info: &MediaInfo, astream: usize, job: &TranscodeJob, target: f64, ceiling: f64, ctl: &Control) -> Result<Option<f32>> {
    let demux = ketkino_format::open_path(input)?;
    let mut reader = MediaReader::new(demux, &[astream], DecoderOptions { hw: job.hw, gpu_surfaces: false })?;
    let _ = info;
    let mut chain = audio_chain(job, None);
    let mut meter: Option<LoudnessMeter> = None;
    let feed = |frames: Vec<ketkino_core::AudioFrame>, meter: &mut Option<LoudnessMeter>| -> Result<()> {
        for f in frames {
            let m = meter.get_or_insert_with(|| LoudnessMeter::new(f.sample_rate, &f.layout));
            m.add(&f)?;
        }
        Ok(())
    };
    while let Some(fr) = reader.next_frame(astream)? {
        if ctl.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Frame::Audio(a) = fr {
            let out = run_audio(&mut chain, convert_samples(&a, SampleFormat::F32))?;
            feed(out, &mut meter)?;
        }
    }
    let tail = flush_audio(&mut chain)?;
    feed(tail, &mut meter)?;
    Ok(meter.and_then(|m| m.report().gain_for(target, ceiling)).map(|g| 20.0 * g.log10()))
}

/// The start timecode in the output frame rate: the time of day it stands for stays the same.
pub fn retime_timecode(tc: &str, from: Rational, to: Rational) -> Option<String> {
    let drop_in = tc.contains(';');
    let parts: Vec<i64> = tc.split([':', ';']).map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [h, m, s, f] = parts[..] else { return None };
    if from.num <= 0 || to.num <= 0 {
        return None;
    }
    let nominal = |r: Rational| ((r.num + r.den / 2) / r.den).max(1);
    let n_in = nominal(from);
    let mut frames = ((h * 60 + m) * 60 + s) * n_in + f;
    if drop_in && n_in >= 30 {
        let minutes = h * 60 + m;
        frames -= (n_in / 30) * 2 * (minutes - minutes / 10);
    }
    let secs = frames as f64 / from.as_f64();
    let n_out = nominal(to);
    let drop_out = n_out >= 30 && to.den == 1001;
    let mut out = (secs * to.as_f64()).round() as i64;
    if drop_out {
        // Drop-frame numbering: skip two (or four) frame numbers each minute except every tenth.
        let drop = n_out / 30 * 2;
        let per_min = n_out * 60 - drop;
        let per_10 = n_out * 600 - drop * 9;
        let (d, m) = (out / per_10, out % per_10);
        out += 9 * drop * d + if m < drop { 0 } else { drop * ((m - drop) / per_min) };
    }
    let sep = if drop_out { ';' } else { ':' };
    Some(format!("{:02}:{:02}:{:02}{}{:02}", out / (n_out * 3600), out / (n_out * 60) % 60, out / n_out % 60, sep, out % n_out))
}

/// A rate that is a hair off a standard one (a Matroska file's millisecond clock gives
/// 24.0000002) becomes the standard one.
pub(crate) fn snap_rate(r: Rational) -> Rational {
    const STANDARD: &[(i64, i64)] = &[
        (10, 1),
        (12, 1),
        (15, 1),
        (24, 1),
        (25, 1),
        (30, 1),
        (48, 1),
        (50, 1),
        (60, 1),
        (100, 1),
        (120, 1),
        (24000, 1001),
        (30000, 1001),
        (48000, 1001),
        (60000, 1001),
        (120000, 1001),
    ];
    let v = r.as_f64();
    STANDARD.iter().map(|&(n, d)| Rational::new(n, d)).find(|s| (s.as_f64() - v).abs() / v < 0.0005).unwrap_or(r)
}

pub(crate) fn build(input: &Path, output: &Path, job: &TranscodeJob, ctl: &Control) -> Result<Plan> {
    let demux = ketkino_format::open_path(input)?;
    let info = demux.info().clone();
    drop(demux);
    let kind =
        job.container.or_else(|| container_for_extension(output)).ok_or_else(|| Error::unsupported("can't tell the output container from the file name"))?;
    let vs = info.streams.iter().find(|s| s.kind == StreamKind::Video && s.video.is_some()).filter(|_| job.video.is_some());
    let as_ = info.streams.iter().find(|s| s.kind == StreamKind::Audio && s.audio.is_some()).filter(|_| job.audio.is_some());
    if vs.is_none() && as_.is_none() {
        return Err(Error::invalid("nothing to encode: the file has none of the requested streams"));
    }
    let mut plan = Plan {
        input: input.to_path_buf(),
        kind,
        vstream: vs.map(|s| s.index),
        astream: as_.map(|s| s.index),
        vspec: None,
        vconv: None,
        surfaces: false,
        rate: Rational::new(24, 1),
        origin: 0.0,
        aspec: None,
        loudnorm_db: None,
        timecode: None,
        total_frames: 0,
        info: info.clone(),
    };

    if let Some(s) = vs {
        let v = video_info(s)?;
        let src_rate = Some(v.avg_frame_rate).filter(|r| r.num > 0).map_or(Rational::new(24, 1), snap_rate);
        let mut rate = job.frame_rate.unwrap_or(src_rate);
        if let (None, Some(max)) = (job.frame_rate, job.max_frame_rate) {
            // The smallest whole division that gets under the ceiling.
            let n = (1..=8).find(|n| rate.as_f64() / *n as f64 <= max + 1e-3).unwrap_or(1);
            rate = Rational::new(rate.num, rate.den * n);
        }
        plan.rate = rate;
        let chain = video_chain(job, rate, 0.0, true);
        let mut size = (v.width, v.height);
        let mut colour = job.colour.unwrap_or_else(|| encoded_colour(&v.colour, v.height));
        let mut sar = v.sar;
        let mut c_in = encoded_colour(&v.colour, v.height);
        for f in &chain {
            size = f.output_size(size);
            sar = f.output_sar(sar);
            c_in = f.output_colour(c_in);
        }
        if job.colour.is_none() {
            // The filters' result, with the matrix and range the encoders want.
            colour = if chain.iter().any(|f| f.name() == "tonemap") { c_in } else { colour };
        }
        let (w, h) = job.size.unwrap_or(size);
        let spec = VideoSpec { width: w & !1, height: h & !1, frame_rate: rate, sar, colour };
        plan.vspec = Some(spec);
        // The first picture's time: what the clock counts from.
        let mut reader = MediaReader::new(ketkino_format::open_path(input)?, &[s.index], DecoderOptions { hw: job.hw, gpu_surfaces: false })?;
        plan.origin = match reader.next_frame(s.index)? {
            Some(Frame::Video(f)) => f.pts.map_or(0.0, |p| p.seconds()),
            _ => 0.0,
        };
        let secs = s.duration.or(info.duration).map(|d| d.seconds()).filter(|d| *d > 0.0);
        plan.total_frames = secs.map_or(0, |d| (d * rate.as_f64()).round() as u64);
        if let Some(m) = job.max_frames {
            plan.total_frames = if plan.total_frames == 0 { m } else { plan.total_frames.min(m) };
        }
        // Timecode: a timecode track, or the video's own.
        let tc = info.streams.iter().find(|t| t.kind == StreamKind::Timecode).and_then(|t| t.start_timecode.clone()).or_else(|| s.start_timecode.clone());
        plan.timecode = tc.and_then(|t| retime_timecode(&t, src_rate, rate));
    }
    if let Some(s) = as_ {
        let a = s.audio.as_ref().ok_or_else(|| Error::invalid("audio stream without audio info"))?;
        let (mut rate, mut channels) = (a.sample_rate, a.channels);
        for f in &job.audio_filters {
            match f {
                AudioFilterSpec::Resample { rate: r } => rate = *r,
                AudioFilterSpec::Remix { channels: c } => channels = *c,
                _ => {}
            }
        }
        plan.aspec = Some(AudioSpec { sample_rate: rate, channels });
        if vs.is_none() {
            let mut reader = MediaReader::new(ketkino_format::open_path(input)?, &[s.index], DecoderOptions { hw: job.hw, gpu_surfaces: false })?;
            plan.origin = match reader.next_frame(s.index)? {
                Some(Frame::Audio(f)) => f.pts.map_or(0.0, |p| p.seconds()),
                _ => 0.0,
            };
        }
        if let Some(AudioFilterSpec::Loudnorm { target_lufs, true_peak_db }) = job.audio_filters.iter().find(|f| matches!(f, AudioFilterSpec::Loudnorm { .. }))
        {
            ctl.progress.set_stage("measuring loudness");
            plan.loudnorm_db = measure_loudnorm(input, &info, s.index, job, *target_lufs, *true_peak_db, ctl)?;
            log::info!("loudnorm: {:?} dB", plan.loudnorm_db);
        }
    }

    // The converter from the filtered picture to what the encoder takes.
    if let (Some(spec), Some((codec, settings))) = (&plan.vspec, &job.video) {
        let enc = ketkino_codec::open_encoder(codec, &ketkino_codec::StreamSpec::Video(spec.clone()), settings)?;
        let ketkino_codec::InputFormat::Video(fmt) = enc.input() else { return Err(Error::invalid("video encoder without a pixel format")) };
        plan.surfaces = enc.surface_format().is_some() && job.video_filters.is_empty();
        plan.vconv = Some(ConvertOptions {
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
    }
    Ok(plan)
}

pub(crate) fn is_image_codec(c: &CodecId) -> bool {
    matches!(c, CodecId::Png | CodecId::Tiff | CodecId::Dpx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecode_keeps_the_time_of_day() {
        let r = |n, d| Rational::new(n, d);
        assert_eq!(retime_timecode("01:00:00:00", r(25, 1), r(25, 1)).as_deref(), Some("01:00:00:00"));
        assert_eq!(retime_timecode("01:00:00:06", r(24, 1), r(25, 1)).as_deref(), Some("01:00:00:06"));
        assert_eq!(retime_timecode("00:00:10:12", r(24, 1), r(48, 1)).as_deref(), Some("00:00:10:24"));
        assert_eq!(retime_timecode("00:00:01:00", r(25, 1), r(24, 1)).as_deref(), Some("00:00:01:00"));
    }

    #[test]
    fn rates_near_a_standard_one_snap_to_it() {
        assert_eq!(snap_rate(Rational::new(500000000, 20833333)), Rational::new(24, 1));
        assert_eq!(snap_rate(Rational::new(2997, 100)), Rational::new(30000, 1001));
        assert_eq!(snap_rate(Rational::new(24000, 1001)), Rational::new(24000, 1001));
        assert_eq!(snap_rate(Rational::new(2555, 100)), Rational::new(2555, 100));
    }

    #[test]
    fn drop_frame_timecode() {
        let r = |n, d| Rational::new(n, d);
        // Drop-frame to drop-frame is the identity.
        for tc in ["00:00:59;29", "00:01:00;02", "00:09:59;29", "00:10:00;00", "01:00:00;00", "00:01:59;29"] {
            assert_eq!(retime_timecode(tc, r(30000, 1001), r(30000, 1001)).as_deref(), Some(tc), "{tc}");
        }
        // One hour of 29.97 drop-frame is 107892 frames (3600 s x 29.97 = 107892).
        assert_eq!(retime_timecode("01:00:00;00", r(30000, 1001), r(25, 1)).as_deref(), Some("01:00:00:00"));
    }
}
