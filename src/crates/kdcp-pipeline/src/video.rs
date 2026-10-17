//! Picture: plan each DCP frame (black, cached, a repeat of the previous frame, or decode +
//! encode), run the decode thread and encode workers, and write the frames in order into one
//! picture MXF per reel.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, anyhow};
use crossbeam_channel::{Receiver, Sender, bounded};
use kdcp_core::{Rational, Uuid};
use kdcp_dcp::Standard;
use kdcp_image::colour::XyzConverter;
use kdcp_image::fit::FitParams;
use kdcp_image::place::{FrameSettings, prepare_frame};
use kdcp_image::{Rgb16Image, Xyz12Image};
use kdcp_j2k::{J2kEncoder, J2kParams};
use kdcp_media::{FitRequest, ImageSequenceBackend, MediaBackend, MediaSource, StreamSelection};
use kdcp_mxf::{ContentKey, Essence, PictureInfo, TrackFileWriter, WriterOptions};
use kdcp_project::playlist::{Piece, Playlist};
use kdcp_project::{ContentType, Film};

use crate::cache::{CACHE_VERSION, FrameCache, Key, file_identity};
use crate::{CancelToken, Cancelled, Progress, Stage};

/// One written picture track file.
pub(crate) struct PictureReel {
    pub id: Uuid,
    pub file_name: String,
    pub frames: u64,
}

pub(crate) struct VideoJob<'a> {
    pub film: &'a Film,
    pub playlist: &'a Playlist,
    pub reels: &'a [Range<u64>],
    pub dir: &'a Path,
    pub cache: &'a FrameCache,
    pub encoder: &'a dyn J2kEncoder,
    pub encoder_name: &'a str,
    pub params: J2kParams,
    pub key: Option<ContentKey>,
    pub threads: usize,
    pub cancel: &'a CancelToken,
    pub progress: &'a (dyn Fn(Progress) + Sync),
    /// Subtitles to burn into the picture.
    pub burn: Option<&'a crate::text::BurnIn>,
}

pub(crate) struct VideoResult {
    pub reels: Vec<PictureReel>,
    /// Frames encoded now / taken from the cache / repeats of the previous frame.
    pub encoded: u64,
    pub cached: u64,
    /// Picture bytes written (every frame, repeats included) and the largest single frame.
    pub bytes: u64,
    pub peak_frame_bytes: u64,
}

/// Per-piece image settings, shared by the decode thread (keys) and the workers.
struct PieceVideo {
    settings: FrameSettings,
    converter: XyzConverter,
    /// Hash state over everything but the frame number and fade.
    key_base: blake3::Hasher,
    /// Content frames used (after trims), for fades.
    used_frames: u64,
    fade_in: u64,
    fade_out: u64,
}

enum Work {
    Encode {
        index: u64,
        /// `None` is a black frame.
        image: Option<(Arc<Rgb16Image>, usize)>,
        fade: f32,
        /// Burn-in subtitles showing on this frame.
        burn: Vec<usize>,
        key: Key,
    },
    Cached {
        index: u64,
        key: Key,
    },
}

enum Done {
    Frame {
        index: u64,
        data: Vec<u8>,
        encoded: bool,
    },
    /// Same picture as the previous frame (repeats, consecutive black).
    Same(u64),
    Failed(anyhow::Error),
}

pub(crate) fn write_picture(job: &VideoJob) -> anyhow::Result<VideoResult> {
    let film = job.film;
    let container = film.container_size();
    let pieces = &job.playlist.pieces;

    let base = |extra: &[u8]| {
        let mut h = blake3::Hasher::new();
        h.update(CACHE_VERSION.as_bytes());
        h.update(job.encoder_name.as_bytes());
        h.update(format!("{:?}", job.params).as_bytes());
        h.update(format!("{container:?}").as_bytes());
        h.update(extra);
        h
    };
    let piece_video: Vec<Option<PieceVideo>> = pieces
        .iter()
        .map(|p| {
            if !p.has_video {
                return None;
            }
            let c = &film.content[p.content];
            let v = &c.video;
            let ex = c.examined.as_ref()?.video.as_ref()?;
            let (settings, sar) = frame_settings(c, container)?;
            let image_settings =
                serde_json::to_vec(&(v.crop, v.fit, v.offset_x, v.offset_y, sar, v.colour))
                    .expect("settings serialise");
            let mut key_base = base(file_identity(&c.path).as_bytes());
            key_base.update(&image_settings);
            Some(PieceVideo {
                settings,
                converter: XyzConverter::new(&v.colour),
                key_base,
                used_frames: ex
                    .frames
                    .saturating_sub(c.timing.trim_start + c.timing.trim_end),
                fade_in: v.fade_in,
                fade_out: v.fade_out,
            })
        })
        .collect();
    let black_key: Key = *base(b"black").finalize().as_bytes();

    let threads = job.threads.max(1);
    let abort = AtomicBool::new(false);
    let stop = || abort.load(Ordering::Relaxed) || job.cancel.is_cancelled();

    std::thread::scope(|s| {
        let (work_tx, work_rx) = bounded::<Work>(threads * 2);
        let (done_tx, done_rx) = bounded::<Done>(threads * 4);

        // Decode thread: plans every frame in order and decodes what must be encoded.
        {
            let done_tx = done_tx.clone();
            let piece_video = &piece_video;
            let stop = &stop;
            s.spawn(move || {
                let result = decode_all(job, piece_video, black_key, &work_tx, &done_tx, stop);
                if let Err(e) = result {
                    let _ = done_tx.send(Done::Failed(e));
                }
            });
        }
        for _ in 0..threads {
            let (work_rx, done_tx) = (work_rx.clone(), done_tx.clone());
            let piece_video = &piece_video;
            s.spawn(move || worker(job, piece_video, container, &work_rx, &done_tx));
        }
        drop((done_tx, work_rx));

        let result = writer(job, &done_rx);
        if result.is_err() {
            abort.store(true, Ordering::Relaxed);
        }
        drop(done_rx); // unblocks any thread still sending
        result
    })
}

/// The image settings of a video content item in a `container` (and its sample aspect).
pub(crate) fn frame_settings(
    c: &kdcp_project::Content,
    container: (u32, u32),
) -> Option<(FrameSettings, f64)> {
    let v = &c.video;
    let ex = c.examined.as_ref()?.video.as_ref()?;
    let sar = v
        .sample_aspect_override
        .unwrap_or_else(|| ex.sample_aspect.to_f64());
    let mut fit = FitParams::new((0, 0), container, v.fit);
    fit.sample_aspect = sar;
    fit.offset_x = v.offset_x;
    fit.offset_y = v.offset_y;
    Some((FrameSettings { crop: v.crop, fit }, sar))
}

/// Brightness for frame `k` of `used` frames with fades of `fade_in`/`fade_out` frames.
pub(crate) fn fade_factor(k: u64, used: u64, fade_in: u64, fade_out: u64) -> f32 {
    let mut fade = 1.0f32;
    if fade_in > 0 {
        fade = fade.min(k as f32 / fade_in as f32);
    }
    if fade_out > 0 {
        let left = used.saturating_sub(k + 1);
        fade = fade.min(left as f32 / fade_out as f32);
    }
    fade.clamp(0.0, 1.0)
}

/// A content item's video decoder, positioned by frame number.
pub(crate) enum Reader {
    Still(Arc<Rgb16Image>),
    Stream {
        src: Box<dyn MediaSource>,
        fps: f64,
        /// Index of the frame the next `next_video` returns.
        pos: u64,
        last: Option<Arc<Rgb16Image>>,
        /// The last frame made by [`Reader::fitted`], with what it was made for.
        last_fit: Option<(FitRequest, Arc<Rgb16Image>)>,
    },
}

impl Reader {
    /// `fast`: quick colour conversion (previews only; encodes must pass `false`).
    pub(crate) fn open(film: &Film, piece: &Piece, fast: bool) -> anyhow::Result<Reader> {
        let c = &film.content[piece.content];
        let ex = c.examined.as_ref().context("content not examined")?;
        let rate = ex
            .video
            .as_ref()
            .map_or(Rational::integer(24), |v| v.frame_rate);
        let select = StreamSelection {
            video: true,
            audio: None,
        };
        let src = match ex.kind {
            ContentType::Still => {
                let img = kdcp_media::load_image(&c.path)
                    .with_context(|| format!("{}", c.path.display()))?;
                return Ok(Reader::Still(Arc::new(img)));
            }
            ContentType::ImageSequence => {
                ImageSequenceBackend { frame_rate: rate }.open(&c.path, select)
            }
            ContentType::Movie if fast => kdcp_media::open_movie_preview(&c.path, select),
            ContentType::Movie => kdcp_media::open_movie(&c.path, select),
            ContentType::Subtitles => return Err(anyhow!("subtitle content has no video")),
        }
        .with_context(|| format!("{}", c.path.display()))?;
        Ok(Reader::Stream {
            src,
            fps: rate.to_f64(),
            pos: 0,
            last: None,
            last_fit: None,
        })
    }

    /// Content frame `n` (from the file's start).
    pub(crate) fn frame(&mut self, n: u64) -> anyhow::Result<Arc<Rgb16Image>> {
        let Reader::Stream {
            src,
            fps,
            pos,
            last,
            ..
        } = self
        else {
            let Reader::Still(img) = self else {
                unreachable!()
            };
            return Ok(img.clone());
        };
        if let Some(l) = last
            && n + 1 == *pos
        {
            return Ok(l.clone());
        }
        // Backwards, or far ahead (e.g. after cached frames): seek instead of decoding through.
        if n < *pos || n > *pos + 48 {
            src.seek(n as f64 / *fps)?;
            *pos = n;
        }
        while *pos <= n {
            match src.next_video()? {
                Some(f) => *last = Some(Arc::new(f.image)),
                // Shorter than the container said: hold the last frame.
                None if last.is_some() => {}
                None => return Err(anyhow!("no video frame {n}")),
            }
            *pos += 1;
        }
        Ok(last.clone().expect("decoded at least one frame"))
    }

    /// Content frame `n` with `req.region` cut out and scaled to `req.size` (for previews): the
    /// decoder scales while converting where it can, so no full-size RGB image is made.
    pub(crate) fn fitted(&mut self, n: u64, req: FitRequest) -> anyhow::Result<Arc<Rgb16Image>> {
        let Reader::Stream {
            src,
            fps,
            pos,
            last_fit,
            ..
        } = self
        else {
            let Reader::Still(img) = self else {
                unreachable!()
            };
            let scaled =
                kdcp_image::resize::resize_u16_region(img, req.region, req.size.0, req.size.1)?;
            return Ok(Arc::new(scaled));
        };
        if let Some((r, l)) = last_fit
            && *r == req
            && n + 1 == *pos
        {
            return Ok(l.clone());
        }
        if n < *pos || n > *pos + 48 {
            src.seek(n as f64 / *fps)?;
            *pos = n;
        }
        // Frames before `n` are only decoded.
        while *pos < n {
            if !src.skip_video()? {
                break;
            }
            *pos += 1;
        }
        match src.next_video_fitted(req)? {
            Some(f) => *last_fit = Some((req, Arc::new(f.image))),
            // Shorter than the container said: hold the last frame.
            None if last_fit.as_ref().is_some_and(|(r, _)| *r == req) => {}
            None => return Err(anyhow!("no video frame {n}")),
        }
        *pos = n + 1;
        Ok(last_fit
            .as_ref()
            .map(|(_, i)| i.clone())
            .expect("decoded a frame"))
    }
}

fn decode_all(
    job: &VideoJob,
    piece_video: &[Option<PieceVideo>],
    black_key: Key,
    work_tx: &Sender<Work>,
    done_tx: &Sender<Done>,
    stop: &dyn Fn() -> bool,
) -> anyhow::Result<()> {
    let mut readers: HashMap<usize, Reader> = HashMap::new();
    let mut prev: Option<Key> = None;
    let piece_index = |p: &Piece| {
        job.playlist
            .pieces
            .iter()
            .position(|q| std::ptr::eq(q, p))
            .expect("piece from this playlist")
    };
    for index in 0..job.playlist.length {
        if stop() {
            return Ok(());
        }
        let (key, source) = match job.playlist.video_at(index) {
            None => (black_key, None),
            Some((piece, frame)) => {
                let pi = piece_index(piece);
                let pv = piece_video[pi].as_ref().expect("video piece");
                let fade = fade_factor(
                    frame - piece.trim_start,
                    pv.used_frames,
                    pv.fade_in,
                    pv.fade_out,
                );
                let mut h = pv.key_base.clone();
                h.update(&frame.to_le_bytes());
                h.update(&fade.to_bits().to_le_bytes());
                (*h.finalize().as_bytes(), Some((piece, pi, frame, fade)))
            }
        };
        let burn = job.burn.map_or_else(Vec::new, |b| b.at(index));
        let key = if burn.is_empty() {
            key
        } else {
            let mut h = blake3::Hasher::new();
            h.update(&key);
            h.update(&job.burn.expect("non-empty").fingerprint);
            h.update(format!("{burn:?}").as_bytes());
            *h.finalize().as_bytes()
        };
        let sent = if prev == Some(key) {
            done_tx.send(Done::Same(index)).is_ok()
        } else if job.cache.contains(&key) {
            work_tx.send(Work::Cached { index, key }).is_ok()
        } else {
            let (image, fade) = match source {
                None => (None, 1.0),
                Some((piece, pi, frame, fade)) => {
                    let reader = match readers.entry(piece.content) {
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert(Reader::open(job.film, piece, false)?)
                        }
                    };
                    (Some((reader.frame(frame)?, pi)), fade)
                }
            };
            work_tx
                .send(Work::Encode {
                    index,
                    image,
                    fade,
                    burn,
                    key,
                })
                .is_ok()
        };
        if !sent {
            return Ok(()); // the writer stopped
        }
        prev = Some(key);
    }
    Ok(())
}

fn worker(
    job: &VideoJob,
    piece_video: &[Option<PieceVideo>],
    container: (u32, u32),
    work_rx: &Receiver<Work>,
    done_tx: &Sender<Done>,
) {
    for work in work_rx {
        let done = match work {
            Work::Cached { index, key } => match job.cache.get(&key) {
                Some(data) => Done::Frame {
                    index,
                    data,
                    encoded: false,
                },
                None => Done::Failed(anyhow!("cached frame {index} disappeared; re-run make")),
            },
            Work::Encode {
                index,
                image,
                fade,
                burn,
                key,
            } => match encode(job, piece_video, container, image, fade, &burn) {
                Ok(data) => {
                    job.cache.put(&key, &data);
                    Done::Frame {
                        index,
                        data,
                        encoded: true,
                    }
                }
                Err(e) => Done::Failed(e.context(format!("frame {index}"))),
            },
        };
        if done_tx.send(done).is_err() {
            return;
        }
    }
}

fn encode(
    job: &VideoJob,
    piece_video: &[Option<PieceVideo>],
    container: (u32, u32),
    image: Option<(Arc<Rgb16Image>, usize)>,
    fade: f32,
    burn: &[usize],
) -> anyhow::Result<Vec<u8>> {
    let burn_into = |rgb: &mut kdcp_image::RgbF32Image| {
        if let Some(b) = job.burn {
            for &i in burn {
                let (lines, size) = b.lines(i);
                kdcp_subs::Burner::new(size as f64).burn(rgb, lines);
            }
        }
    };
    let xyz = match image {
        None if burn.is_empty() => Xyz12Image::new(container.0, container.1),
        None => {
            // Black with subtitles; black R'G'B' converts to X'Y'Z' code 0 like an empty frame.
            let mut rgb = kdcp_image::RgbF32Image::new(container.0, container.1);
            burn_into(&mut rgb);
            black_converter().convert_f32(&rgb)
        }
        Some((img, pi)) => {
            let pv = piece_video[pi].as_ref().expect("video piece");
            let mut rgb = prepare_frame(&img, &pv.settings)?;
            if fade < 1.0 {
                rgb.data_mut().iter_mut().for_each(|v| *v *= fade);
            }
            burn_into(&mut rgb);
            pv.converter.convert_f32(&rgb)
        }
    };
    Ok(job.encoder.encode(&xyz, &job.params)?)
}

/// The converter for subtitles on black (gaps): the default Rec. 709 conversion.
fn black_converter() -> &'static XyzConverter {
    static C: std::sync::OnceLock<XyzConverter> = std::sync::OnceLock::new();
    C.get_or_init(|| XyzConverter::new(&kdcp_image::colour::ColourConversion::REC709))
}

/// Receives frames in any order and writes them in order, one MXF per reel.
fn writer(job: &VideoJob, done_rx: &Receiver<Done>) -> anyhow::Result<VideoResult> {
    let total = job.playlist.length;
    let mut pending: BTreeMap<u64, Option<Vec<u8>>> = BTreeMap::new();
    let mut next = 0u64;
    let mut last: Vec<u8> = Vec::new();
    let mut reels = Vec::new();
    let mut current: Option<(TrackFileWriter, PictureReel)> = None;
    let (mut encoded, mut cached) = (0u64, 0u64);
    let (mut bytes, mut peak_frame_bytes) = (0u64, 0u64);
    let start = Instant::now();
    let fps = job.film.frame_rate();

    for done in done_rx {
        match done {
            Done::Failed(e) => return Err(e),
            Done::Same(index) => {
                pending.insert(index, None);
            }
            Done::Frame {
                index,
                data,
                encoded: e,
            } => {
                if e {
                    encoded += 1;
                } else {
                    cached += 1;
                }
                pending.insert(index, Some(data));
            }
        }
        while let Some(data) = pending.remove(&next) {
            if let Some(d) = data {
                last = d;
            }
            if current.is_none() {
                let reel = job
                    .reels
                    .iter()
                    .position(|r| r.contains(&next))
                    .expect("reels cover the timeline");
                let id = Uuid::new_v4();
                let file_name = format!("j2c_{id}.mxf");
                let w = TrackFileWriter::create(
                    &job.dir.join(&file_name),
                    Essence::Picture(PictureInfo { edit_rate: fps }),
                    WriterOptions {
                        asset_id: id,
                        key: job.key.clone(),
                        interop: job.film.dcp.standard == Standard::Interop,
                        ..WriterOptions::default()
                    },
                )?;
                let frames = job.reels[reel].end - job.reels[reel].start;
                current = Some((
                    w,
                    PictureReel {
                        id,
                        file_name,
                        frames,
                    },
                ));
            }
            let (w, _) = current.as_mut().expect("open reel");
            w.write_frame(&last)?;
            bytes += last.len() as u64;
            peak_frame_bytes = peak_frame_bytes.max(last.len() as u64);
            next += 1;
            if job.reels.iter().any(|r| r.end == next) {
                let (w, reel) = current.take().expect("open reel");
                w.finish()?;
                reels.push(reel);
            }
            let secs = start.elapsed().as_secs_f64();
            (job.progress)(Progress {
                stage: Stage::Video,
                done: next,
                total,
                fps: (secs > 0.0).then(|| next as f64 / secs),
            });
        }
    }
    if next < total {
        return Err(if job.cancel.is_cancelled() {
            Cancelled.into()
        } else {
            anyhow!("picture stopped at frame {next} of {total}")
        });
    }
    Ok(VideoResult {
        reels,
        encoded,
        cached,
        bytes,
        peak_frame_bytes,
    })
}
