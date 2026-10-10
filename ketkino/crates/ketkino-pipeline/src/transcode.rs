//! `transcode`: one input, one output, one job. With `resume` set the job is cut into pieces
//! that are kept until the end, so a cancelled or crashed run continues where it stopped.

use crate::engine::{self, Slice};
use crate::job::{Control, TranscodeJob, TranscodeReport};
use crate::parts::PartReader;
use crate::plan::{self, Plan};
use crate::sink::{MuxSink, PacketSink, PartSink};
use ketkino_core::{Error, Rational, Result, StreamKind, Timestamp};
use ketkino_format::StreamParams;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub fn transcode(input: &Path, output: &Path, job: &TranscodeJob) -> Result<TranscodeReport> {
    transcode_with(input, output, job, &Control::new())
}

/// Like [`transcode`], with a handle to cancel the job and to read its progress.
pub fn transcode_with(input: &Path, output: &Path, job: &TranscodeJob, ctl: &Control) -> Result<TranscodeReport> {
    let t0 = std::time::Instant::now();
    ctl.progress.set_stage("planning");
    let plan = plan::build(input, output, job, ctl)?;
    ctl.progress.set_total(plan.total_frames);
    let mut report = TranscodeReport::default();
    let result = match job.resume {
        Some(r) if plan.vstream.is_some() || plan.astream.is_some() => resumable(&plan, job, output, r.segment_seconds, ctl, &mut report),
        _ => single(&plan, job, output, ctl, &mut report),
    };
    if let Err(e) = result {
        // A half-written file is worse than none (image sequences are many files: left alone).
        if !job.video.as_ref().is_some_and(|(c, _)| plan::is_image_codec(c)) && job.resume.is_none() {
            let _ = std::fs::remove_file(output);
        }
        return Err(e);
    }
    report.seconds = t0.elapsed().as_secs_f64();
    report.bytes = std::fs::metadata(output).map(|m| m.len()).unwrap_or(0);
    ctl.progress.set_stage("done");
    Ok(report)
}

/// One decode, several outputs: each output has its own job (codec, size, filters) and file.
/// A source that is expensive to decode (4K HEVC) is read once for all of them. Resumable
/// encodes are for one output at a time.
pub fn transcode_multi(input: &Path, outputs: &[(PathBuf, TranscodeJob)], ctl: &Control) -> Result<Vec<TranscodeReport>> {
    let t0 = std::time::Instant::now();
    if outputs.is_empty() {
        return Err(Error::invalid("no outputs"));
    }
    if outputs.iter().any(|(_, j)| j.resume.is_some()) && outputs.len() > 1 {
        return Err(Error::unsupported("resumable encodes with several outputs"));
    }
    if let [(out, job)] = outputs {
        return transcode_with(input, out, job, ctl).map(|r| vec![r]);
    }
    ctl.progress.set_stage("planning");
    let plans: Vec<Plan> = outputs.iter().map(|(out, job)| plan::build(input, out, job, ctl)).collect::<Result<_>>()?;
    ctl.progress.set_total(plans.iter().map(|p| p.total_frames).sum());
    let mut sinks: Vec<MuxSink> = plans.iter().zip(outputs).map(|(p, (out, job))| mux_sink(p, job, out)).collect();
    ctl.progress.set_stage("encoding");
    let run = {
        let outs: Vec<engine::Output> =
            plans.iter().zip(outputs).zip(sinks.iter_mut()).map(|((plan, (_, job)), sink)| engine::Output { plan, job, slice: Slice::all(), sink }).collect();
        engine::run_outputs(outs, ctl)
    };
    match run {
        Ok(counts) => {
            let seconds = t0.elapsed().as_secs_f64();
            ctl.progress.set_stage("done");
            Ok(counts
                .into_iter()
                .zip(outputs)
                .map(|((v, a), (out, _))| TranscodeReport {
                    video_frames: v,
                    audio_samples: a,
                    seconds,
                    bytes: std::fs::metadata(out).map(|m| m.len()).unwrap_or(0),
                    ..Default::default()
                })
                .collect())
        }
        Err(e) => {
            for (out, job) in outputs {
                if !job.video.as_ref().is_some_and(|(c, _)| plan::is_image_codec(c)) {
                    let _ = std::fs::remove_file(out);
                }
            }
            Err(e)
        }
    }
}

fn mux_sink(plan: &Plan, job: &TranscodeJob, output: &Path) -> MuxSink {
    MuxSink::new(output, plan.kind, job.mux.clone(), plan.timecode.clone())
}

fn single(plan: &Plan, job: &TranscodeJob, output: &Path, ctl: &Control, report: &mut TranscodeReport) -> Result<()> {
    ctl.progress.set_stage("encoding");
    let mut sink = mux_sink(plan, job, output);
    let (v, a) = engine::run(plan, job, &Slice::all(), &mut sink, ctl)?;
    report.video_frames = v;
    report.audio_samples = a;
    Ok(())
}

// ------------------------------------------------------------------ resumable

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct Manifest {
    /// What the parts were made from and with. Parts of another job are not reused.
    fingerprint: String,
    segment_frames: u64,
}

fn parts_dir(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(".ketkino-parts");
    PathBuf::from(s)
}

fn fingerprint(plan: &Plan, job: &TranscodeJob, seg: u64) -> String {
    let meta = std::fs::metadata(&plan.input).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    // Everything that changes the encoded bytes; not how fast or how it is watched.
    let mut j = job.clone();
    j.limits = Default::default();
    j.mux = Default::default();
    j.container = None;
    format!("{:?}|{}|{}|{}|{:?}|{j:?}", plan.input, meta.map_or(0, |m| m.len()), mtime, seg, plan.loudnorm_db)
}

fn segment_path(dir: &Path, i: u32) -> PathBuf {
    dir.join(format!("video-{i:05}.part"))
}

fn resumable(plan: &Plan, job: &TranscodeJob, output: &Path, seconds: f64, ctl: &Control, report: &mut TranscodeReport) -> Result<()> {
    let dir = parts_dir(output);
    let seg_frames = ((seconds * plan.rate.as_f64()).round() as u64).max(1);
    let manifest = Manifest { fingerprint: fingerprint(plan, job, seg_frames), segment_frames: seg_frames };
    let mpath = dir.join("manifest.json");
    let same = std::fs::read(&mpath).ok().and_then(|b| serde_json::from_slice::<Manifest>(&b).ok()).is_some_and(|m| m == manifest);
    if !same {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&mpath, serde_json::to_vec_pretty(&manifest).map_err(|e| Error::invalid(e.to_string()))?)?;

    // Sound first, in one piece.
    let apath = dir.join("audio.part");
    if plan.astream.is_some() {
        if PartReader::open(&apath).is_some() {
            log::info!("resume: audio already done");
        } else {
            ctl.progress.set_stage("encoding audio");
            let mut sink = PartSink::new(&apath);
            let (_, a) = engine::run(plan, job, &Slice { video: false, audio: true, frames: None }, &mut sink, ctl)?;
            report.audio_samples = a;
        }
    }

    let mut segments = 0u32;
    if plan.vstream.is_some() {
        let total = plan.total_frames.max(1);
        let count = total.div_ceil(seg_frames).max(1) as u32;
        let mut reached_end = false;
        for i in 0..count {
            if ctl.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let path = segment_path(&dir, i);
            if let Some(r) = PartReader::open(&path) {
                report.segments_reused += 1;
                ctl.progress.add_skipped(r.trailer.packets);
                report.video_frames += r.trailer.packets;
                segments = i + 1;
                // A short piece before the planned last one means the file ended early.
                if r.trailer.packets < seg_frames {
                    reached_end = true;
                    break;
                }
                continue;
            }
            ctl.progress.set_stage(&format!("encoding segment {} of {count}", i + 1));
            let start = i as u64 * seg_frames;
            let last = i + 1 == count;
            let slice = Slice { video: true, audio: false, frames: Some((start, if last { None } else { Some(start + seg_frames) })) };
            let mut sink = PartSink::new(&path);
            let (v, _) = engine::run(plan, job, &slice, &mut sink, ctl)?;
            report.video_frames += v;
            report.segments_encoded += 1;
            segments = i + 1;
            if v < seg_frames {
                reached_end = true;
                break;
            }
        }
        let _ = reached_end;
    }

    ctl.progress.set_stage("joining");
    join(plan, job, output, &dir, segments, seg_frames)?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Writes the output from the finished parts: no encoding, only the muxer.
fn join(plan: &Plan, job: &TranscodeJob, output: &Path, dir: &Path, segments: u32, seg_frames: u64) -> Result<()> {
    let mut vparts: Vec<PartReader> = Vec::new();
    for i in 0..segments {
        vparts.push(PartReader::open(&segment_path(dir, i)).ok_or_else(|| Error::invalid("a finished segment is missing"))?);
    }
    let mut areader =
        if plan.astream.is_some() { Some(PartReader::open(&dir.join("audio.part")).ok_or_else(|| Error::invalid("the audio part is missing"))?) } else { None };
    // Lanes as the encoders described them: video from the first segment, with the whole
    // picture length; audio as is.
    let mut lanes: Vec<(usize, StreamParams)> = Vec::new();
    let mut finals: Vec<(usize, StreamParams)> = Vec::new();
    let rate: Rational = plan.rate;
    if let Some(first) = vparts.first() {
        let mut p = first.trailer.params.clone();
        let tb = first.trailer.time_base;
        let total: u64 = vparts.iter().map(|r| r.trailer.packets).sum();
        p.info.duration = Some(Timestamp::new((total as f64 / rate.as_f64() / tb.as_f64()).round() as i64, tb));
        lanes.push((0, first.trailer.params.clone()));
        finals.push((0, p));
    }
    if let Some(a) = &areader {
        let lane = lanes.len();
        lanes.push((lane, a.trailer.params.clone()));
        finals.push((lane, a.trailer.params.clone()));
    }
    let video_lane = lanes.iter().position(|(_, p)| p.info.kind == StreamKind::Video);
    let audio_lane = lanes.iter().position(|(_, p)| p.info.kind == StreamKind::Audio);
    let mut sink = mux_sink(plan, job, output);
    // Merge by time: the next video packet and the next audio packet, earlier first.
    let mut vi = 0usize;
    let mut vnext = next_video(&mut vparts, &mut vi, seg_frames, rate)?;
    let mut anext = match areader.as_mut() {
        Some(a) => a.next(0)?,
        None => None,
    };
    let key = |p: &ketkino_core::Packet| p.dts.or(p.pts).map_or(0.0, |t| t.seconds());
    let mut started = false;
    loop {
        let take_video = match (&vnext, &anext) {
            (None, None) => break,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(v), Some(a)) => key(v) <= key(a),
        };
        if !started {
            sink.start(&lanes)?;
            started = true;
        }
        if take_video {
            if let (Some(p), Some(l)) = (vnext.take(), video_lane) {
                sink.write(lanes[l].0, p)?;
            }
            vnext = next_video(&mut vparts, &mut vi, seg_frames, rate)?;
        } else {
            if let (Some(p), Some(l)) = (anext.take(), audio_lane) {
                sink.write(lanes[l].0, p)?;
            }
            anext = match areader.as_mut() {
                Some(a) => a.next(0)?,
                None => None,
            };
        }
    }
    if !started {
        return Err(Error::invalid("no packets were produced"));
    }
    sink.finish(&finals)?;
    Ok(())
}

/// The next video packet over all segments, moved to where its segment sits in the whole.
fn next_video(parts: &mut [PartReader], i: &mut usize, seg_frames: u64, rate: Rational) -> Result<Option<ketkino_core::Packet>> {
    while *i < parts.len() {
        let tb = parts[*i].trailer.time_base;
        let shift = ((*i as u64 * seg_frames) as f64 / rate.as_f64() / tb.as_f64()).round() as i64;
        if let Some(p) = parts[*i].next(shift)? {
            return Ok(Some(p));
        }
        *i += 1;
    }
    Ok(None)
}
