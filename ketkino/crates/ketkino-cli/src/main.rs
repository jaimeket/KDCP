//! `ketkino`: the Ketkino command line.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: ketkino probe [--json] <file>
       ketkino decode <file> [--stream N] [--hw auto|off|required] [-o out.raw]
       ketkino transcode <in> <out> [--preset NAME|FILE.toml] [options]
       ketkino presets [--dir DIR] [--show NAME]
       ketkino batch --out DIR --preset NAME|FILE.toml [--preset ...] [--jobs N] <inputs...>
       ketkino watch <dir> --out DIR --preset NAME|FILE.toml [--preset ...] [--settle SECONDS] [--jobs N]

transcode options (they override the preset):
  codecs     --vcodec h264|hevc|prores|dnxhr|png|tiff|dpx|none   --acodec aac|pcm16|pcm24|pcm32|pcmf32|none
  rate       --crf Q | --bitrate KBPS | --vbr TARGET_KBPS:MAX_KBPS   --profile P   --speed S   --gop N   --bframes N   --software
  picture    --size WxH [--fit letterbox|fill|stretch]   --fps N|N/D   --max-fps N   --frames N
             --crop X,Y,W,H   --pad WxH   --deinterlace [field]   --tonemap   --burnin TEXT ({tc} {frame} {time})
  colour     --hdr pq|hlg|sdr   (tags only; --tonemap changes the picture)
  sound      --ar HZ   --ac CHANNELS   --gain DB   --loudnorm [LUFS]
  file       --faststart   --resume [SEGMENT_SECONDS]   --quiet";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe(&args[1..]),
        Some("decode") => decode(&args[1..]),
        Some("transcode") => transcode(&args[1..]),
        Some("presets") => presets(&args[1..]),
        Some("batch") => batch(&args[1..]),
        Some("watch") => watch(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn probe(args: &[String]) -> ExitCode {
    let json = args.iter().any(|a| a == "--json");
    let Some(file) = args.iter().find(|a| !a.starts_with("--")).map(PathBuf::from) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match ketkino_cli::probe::probe_file(&file) {
        Ok(info) if json => {
            println!("{}", serde_json::to_string_pretty(&ketkino_cli::probe::to_json(&info)).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Ok(info) => {
            print!("{}", ketkino_cli::probe::to_text(&file, &info));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ketkino: {}: {e}", file.display());
            ExitCode::FAILURE
        }
    }
}

/// Decodes one stream and reports the speed; `-o` writes video as raw planes or audio as f32/PCM bytes.
fn decode(args: &[String]) -> ExitCode {
    let mut file = None;
    let (mut stream, mut out, mut hw) = (None, None, ketkino_codec::HwPolicy::Auto);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--stream" => stream = it.next().and_then(|v| v.parse::<usize>().ok()),
            "-o" => out = it.next().map(PathBuf::from),
            "--hw" => {
                hw = match it.next().map(String::as_str) {
                    Some("off") => ketkino_codec::HwPolicy::Off,
                    Some("required") => ketkino_codec::HwPolicy::Required,
                    _ => ketkino_codec::HwPolicy::Auto,
                }
            }
            _ => file = Some(PathBuf::from(a)),
        }
    }
    let Some(file) = file else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match ketkino_cli::decode::decode_file(&file, stream, out.as_deref(), hw) {
        Ok(r) => {
            println!("{} frames in {:.3} s ({:.1} fps) [{}]", r.frames, r.seconds, r.frames as f64 / r.seconds.max(1e-9), r.decoder);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ketkino: {}: {e}", file.display());
            ExitCode::FAILURE
        }
    }
}

/// The options that change a job, as the command line gives them.
#[derive(Default)]
struct Flags {
    files: Vec<PathBuf>,
    presets: Vec<String>,
    vcodec: Option<String>,
    acodec: Option<String>,
    profile: Option<String>,
    speed: Option<String>,
    crf: Option<f32>,
    bitrate: Option<u32>,
    vbr: Option<(u32, u32)>,
    gop: Option<u32>,
    bframes: Option<u8>,
    frames: Option<u64>,
    faststart: bool,
    hardware: bool,
    software: bool,
    size: Option<(u32, u32)>,
    fit: Option<ketkino_pipeline::Fit>,
    fps: Option<ketkino_core::Rational>,
    max_fps: Option<f64>,
    hdr: Option<String>,
    crop: Option<(u32, u32, u32, u32)>,
    pad: Option<(u32, u32)>,
    deinterlace: Option<ketkino_pipeline::DeintModeSpec>,
    tonemap: bool,
    burnin: Option<String>,
    ar: Option<u32>,
    ac: Option<u16>,
    gain: Option<f32>,
    loudnorm: Option<f64>,
    resume: Option<f64>,
    quiet: bool,
    out: Option<PathBuf>,
    jobs: Option<usize>,
    settle: Option<f64>,
    dir: Option<PathBuf>,
    show: Option<String>,
}

fn parse_flags(args: &[String]) -> Result<Flags, String> {
    use ketkino_pipeline::{DeintModeSpec, Fit};
    let mut f = Flags::default();
    let mut it = args.iter().peekable();
    let num = |s: &str, what: &str| -> Result<f64, String> { s.parse::<f64>().map_err(|_| format!("{what}: \"{s}\" is not a number")) };
    while let Some(a) = it.next() {
        let mut val = |what: &str| it.next().cloned().ok_or_else(|| format!("{what} needs a value"));
        match a.as_str() {
            "--preset" => f.presets.push(val("--preset")?),
            "--vcodec" => f.vcodec = Some(val("--vcodec")?),
            "--acodec" => f.acodec = Some(val("--acodec")?),
            "--profile" => f.profile = Some(val("--profile")?),
            "--speed" => f.speed = Some(val("--speed")?),
            "--crf" => f.crf = Some(num(&val("--crf")?, "--crf")? as f32),
            "--bitrate" => f.bitrate = Some(num(&val("--bitrate")?, "--bitrate")? as u32),
            "--gop" => f.gop = Some(num(&val("--gop")?, "--gop")? as u32),
            "--bframes" => f.bframes = Some(num(&val("--bframes")?, "--bframes")? as u8),
            "--frames" => f.frames = Some(num(&val("--frames")?, "--frames")? as u64),
            "--faststart" => f.faststart = true,
            "--hardware" => f.hardware = true,
            "--software" => f.software = true,
            "--quiet" => f.quiet = true,
            "--tonemap" => f.tonemap = true,
            "--hdr" => f.hdr = Some(val("--hdr")?),
            "--vbr" => {
                let v = val("--vbr")?;
                f.vbr = Some(v.split_once(':').and_then(|(t, m)| Some((t.parse().ok()?, m.parse().ok()?))).ok_or("--vbr wants TARGET_KBPS:MAX_KBPS")?);
            }
            "--size" => {
                let v = val("--size")?;
                f.size = Some(v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).ok_or("--size wants WIDTHxHEIGHT")?);
            }
            "--fit" => {
                f.fit = Some(match val("--fit")?.as_str() {
                    "letterbox" | "fit" => Fit::Letterbox,
                    "fill" | "crop" => Fit::Fill,
                    "stretch" => Fit::Stretch,
                    o => return Err(format!("--fit: letterbox, fill or stretch, not \"{o}\"")),
                })
            }
            "--fps" => {
                let v = val("--fps")?;
                f.fps = Some(ketkino_pipeline::parse_rate(&v).ok_or_else(|| format!("--fps: \"{v}\" is not a frame rate"))?);
            }
            "--max-fps" => f.max_fps = Some(num(&val("--max-fps")?, "--max-fps")?),
            "--crop" => {
                let v = val("--crop")?;
                let p: Vec<u32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                let [x, y, w, h] = p[..] else { return Err("--crop wants X,Y,WIDTH,HEIGHT".into()) };
                f.crop = Some((x, y, w, h));
            }
            "--pad" => {
                let v = val("--pad")?;
                f.pad = Some(v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).ok_or("--pad wants WIDTHxHEIGHT")?);
            }
            "--deinterlace" => {
                f.deinterlace = Some(if it.peek().is_some_and(|n| n.as_str() == "field") {
                    it.next();
                    DeintModeSpec::Field
                } else {
                    DeintModeSpec::Frame
                })
            }
            "--burnin" => f.burnin = Some(val("--burnin")?),
            "--ar" => f.ar = Some(num(&val("--ar")?, "--ar")? as u32),
            "--ac" => f.ac = Some(num(&val("--ac")?, "--ac")? as u16),
            "--gain" => f.gain = Some(num(&val("--gain")?, "--gain")? as f32),
            "--loudnorm" => {
                f.loudnorm = Some(match it.peek().and_then(|n| n.parse::<f64>().ok()) {
                    Some(v) => {
                        it.next();
                        v
                    }
                    None => -23.0,
                })
            }
            "--resume" => {
                f.resume = Some(match it.peek().and_then(|n| n.parse::<f64>().ok()) {
                    Some(v) => {
                        it.next();
                        v
                    }
                    None => 60.0,
                })
            }
            "--out" | "-o" => f.out = Some(PathBuf::from(val("--out")?)),
            "--jobs" => f.jobs = Some(num(&val("--jobs")?, "--jobs")? as usize),
            "--settle" => f.settle = Some(num(&val("--settle")?, "--settle")?),
            "--dir" => f.dir = Some(PathBuf::from(val("--dir")?)),
            "--show" => f.show = Some(val("--show")?),
            other if other.starts_with("--") => return Err(format!("unknown option {other}")),
            other => f.files.push(PathBuf::from(other)),
        }
    }
    Ok(f)
}

/// The job: the preset's (or h264 + aac), changed by whatever the command line says.
fn build_job(f: &Flags) -> Result<ketkino_pipeline::TranscodeJob, String> {
    use ketkino_codec::{EncoderSettings, RateControl};
    use ketkino_pipeline::{AudioFilterSpec, Resume, TranscodeJob, VideoFilterSpec, audio_codec, find_preset, video_codec};
    let mut job = match f.presets.first() {
        Some(p) => find_preset(p).and_then(|p| p.job()).map_err(|e| e.to_string())?,
        None => TranscodeJob {
            video: Some((ketkino_core::CodecId::H264, EncoderSettings::default())),
            audio: Some((ketkino_core::CodecId::Aac, EncoderSettings::default())),
            ..Default::default()
        },
    };
    match f.vcodec.as_deref() {
        Some("none") => job.video = None,
        Some(c) => {
            let settings = job.video.take().map(|v| v.1).unwrap_or_default();
            job.video = Some((video_codec(c).map_err(|e| e.to_string())?, settings));
        }
        None => {}
    }
    match f.acodec.as_deref() {
        Some("none") => job.audio = None,
        Some(c) => {
            let settings = job.audio.take().map(|v| v.1).unwrap_or_default();
            job.audio = Some((audio_codec(c).map_err(|e| e.to_string())?, settings));
        }
        None => {}
    }
    if let Some((_, s)) = job.video.as_mut() {
        if let Some(p) = &f.profile {
            s.profile = Some(p.clone());
        }
        if let Some(p) = &f.speed {
            s.preset = Some(p.clone());
        }
        if let Some(q) = f.crf {
            s.rate = RateControl::Quality(q);
        }
        if let Some(k) = f.bitrate {
            s.rate = RateControl::Cbr { kbps: k };
        }
        if let Some((t, m)) = f.vbr {
            s.rate = RateControl::Vbr { target_kbps: t, max_kbps: m };
        }
        if let Some(g) = f.gop {
            s.gop = g;
        }
        if let Some(b) = f.bframes {
            s.bframes = b;
        }
        s.hardware = (s.hardware || f.hardware) && !f.software;
    }
    job.max_frames = f.frames.or(job.max_frames);
    job.mux.faststart |= f.faststart;
    if let Some(s) = f.size {
        job.size = Some(s);
    }
    if let Some(x) = f.fit {
        job.fit = x;
    }
    if let Some(r) = f.fps {
        job.frame_rate = Some(r);
    }
    if let Some(m) = f.max_fps {
        job.max_frame_rate = Some(m);
    }
    if let Some(h) = &f.hdr {
        job.colour = Some(ketkino_pipeline::colour_tags(h).map_err(|e| e.to_string())?);
    }
    // Filters from the command line come after the preset's, in a fixed order.
    if let Some(m) = f.deinterlace {
        job.video_filters.push(VideoFilterSpec::Deinterlace { mode: m, tff: None, all_frames: false });
    }
    if let Some((x, y, w, h)) = f.crop {
        job.video_filters.push(VideoFilterSpec::Crop { x, y, width: w, height: h });
    }
    if let Some((w, h)) = f.pad {
        job.video_filters.push(VideoFilterSpec::Pad { width: w, height: h, rgb: [0, 0, 0] });
    }
    if f.tonemap {
        job.video_filters.push(VideoFilterSpec::Tonemap { curve: Default::default(), knee: None, peak_nits: None });
    }
    if let Some(t) = &f.burnin {
        job.video_filters.push(VideoFilterSpec::Burnin { text: t.clone(), position: ketkino_pipeline::PositionSpec::BottomLeft, size: 0.04, start_frame: 0 });
    }
    // Rate and channels go before the preset's sound filters, the way a preset's own do.
    let mut head = Vec::new();
    if let Some(c) = f.ac {
        head.push(AudioFilterSpec::Remix { channels: c });
    }
    if let Some(r) = f.ar {
        head.push(AudioFilterSpec::Resample { rate: r });
    }
    head.append(&mut job.audio_filters);
    job.audio_filters = head;
    if let Some(db) = f.gain {
        job.audio_filters.push(AudioFilterSpec::Gain { db });
    }
    if let Some(l) = f.loudnorm {
        job.audio_filters.retain(|a| !matches!(a, AudioFilterSpec::Loudnorm { .. }));
        job.audio_filters.push(AudioFilterSpec::Loudnorm { target_lufs: l, true_peak_db: -1.0 });
    }
    if let Some(s) = f.resume {
        job.resume = Some(Resume { segment_seconds: s });
    }
    Ok(job)
}

fn say(r: &ketkino_pipeline::TranscodeReport) {
    println!(
        "{} video frames, {} audio samples in {:.2} s ({:.1} fps); {} bytes",
        r.video_frames,
        r.audio_samples,
        r.seconds,
        r.video_frames as f64 / r.seconds.max(1e-9),
        r.bytes
    );
    if r.segments_reused > 0 {
        println!("{} segments reused from an earlier run, {} encoded now", r.segments_reused, r.segments_encoded);
    }
}

/// One status line on stderr; Ctrl-C cancels the job. Returns when `done` is set.
fn watch_progress(ctl: ketkino_pipeline::Control, quiet: bool, done: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::io::{IsTerminal, Write};
    use std::sync::atomic::Ordering;
    let show = !quiet && std::io::stderr().is_terminal();
    while !done.load(Ordering::Relaxed) {
        if ketkino_hw::interrupted() {
            ctl.cancel.cancel();
        }
        if show {
            let p = ctl.progress.snapshot();
            let pct = p.fraction.map_or(String::new(), |f| format!(" {:5.1}%", f * 100.0));
            let eta = p.eta_seconds.map_or(String::new(), |e| format!("  eta {}:{:02}", (e / 60.0) as u64, (e % 60.0) as u64));
            eprint!("\r\x1b[K{}: {} frames{pct}  {:.1} fps{eta}", p.stage, p.frames, p.fps);
            let _ = std::io::stderr().flush();
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    if show {
        eprint!("\r\x1b[K");
    }
}

fn transcode(args: &[String]) -> ExitCode {
    let f = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ketkino: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let [input, output] = f.files.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let job = match build_job(&f) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("ketkino: {e}");
            return ExitCode::from(2);
        }
    };
    ketkino_hw::install_interrupt_handler();
    let ctl = ketkino_pipeline::Control::new();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = {
        let (c, d) = (ctl.clone(), done.clone());
        let q = f.quiet;
        std::thread::spawn(move || watch_progress(c, q, d))
    };
    let r = ketkino_pipeline::transcode_with(input, output, &job, &ctl);
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = watcher.join();
    match r {
        Ok(r) => {
            say(&r);
            ExitCode::SUCCESS
        }
        Err(ketkino_core::Error::Cancelled) => {
            if job.resume.is_some() {
                eprintln!("ketkino: cancelled; run the same command again to continue");
            } else {
                eprintln!("ketkino: cancelled");
            }
            ExitCode::from(130)
        }
        Err(e) => {
            eprintln!("ketkino: {e}");
            ExitCode::FAILURE
        }
    }
}

fn presets(args: &[String]) -> ExitCode {
    let f = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ketkino: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if let Some(name) = &f.show {
        return match ketkino_pipeline::find_preset(name) {
            Ok(p) => {
                print!("{}", p.to_toml());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("ketkino: {e}");
                ExitCode::FAILURE
            }
        };
    }
    for p in ketkino_pipeline::builtin_presets() {
        println!("{:<26} .{:<5} {}", p.name, p.extension, p.description);
    }
    if let Some(dir) = &f.dir {
        for (path, p) in ketkino_pipeline::load_dir(dir) {
            match p {
                Ok(p) => println!("{:<26} .{:<5} {}  ({})", p.name, p.extension, p.description, path.display()),
                Err(e) => eprintln!("ketkino: {}: {e}", path.display()),
            }
        }
    }
    ExitCode::SUCCESS
}

fn load_presets(names: &[String]) -> Result<Vec<ketkino_pipeline::Preset>, String> {
    if names.is_empty() {
        return Err("at least one --preset is needed".into());
    }
    names.iter().map(|n| ketkino_pipeline::find_preset(n).map_err(|e| e.to_string())).collect()
}

fn batch(args: &[String]) -> ExitCode {
    use ketkino_pipeline::{Batch, BatchConfig, Event, JobState};
    let f = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ketkino: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let (Some(out), false) = (f.out.clone(), f.files.is_empty()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let presets = match load_presets(&f.presets) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("ketkino: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("ketkino: {}: {e}", out.display());
        return ExitCode::FAILURE;
    }
    ketkino_hw::install_interrupt_handler();
    let mut cfg = BatchConfig::default();
    if let Some(j) = f.jobs {
        cfg.max_jobs = j.max(1);
    }
    let batch = Batch::new(cfg);
    batch.on_event(|e| match e {
        Event::Started(id) => eprintln!("job {}: started", id.0),
        Event::Finished(id, JobState::Done(r)) => eprintln!("job {}: done, {} frames in {:.1} s", id.0, r.video_frames, r.seconds),
        Event::Finished(id, JobState::Failed(m)) => eprintln!("job {}: FAILED: {m}", id.0),
        Event::Finished(id, _) => eprintln!("job {}: cancelled", id.0),
        Event::Queued(_) => {}
    });
    let ids = match batch.add_matrix(&f.files, &presets, &out) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("ketkino: {e}");
            return ExitCode::FAILURE;
        }
    };
    std::thread::scope(|s| {
        let h = s.spawn(|| batch.wait_idle());
        while !h.is_finished() {
            if ketkino_hw::interrupted() {
                batch.cancel_all();
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    let failed = ids.iter().filter(|id| batch.info(**id).is_some_and(|i| matches!(i.state, JobState::Failed(_)))).count();
    let cancelled = ids.iter().filter(|id| batch.info(**id).is_some_and(|i| matches!(i.state, JobState::Cancelled))).count();
    println!("{} jobs: {} done, {failed} failed, {cancelled} cancelled", ids.len(), ids.len() - failed - cancelled);
    if failed > 0 {
        ExitCode::FAILURE
    } else if cancelled > 0 {
        ExitCode::from(130)
    } else {
        ExitCode::SUCCESS
    }
}

fn watch(args: &[String]) -> ExitCode {
    use ketkino_pipeline::{Batch, BatchConfig, Event, JobState, WatchFolder};
    let f = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ketkino: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let ([dir], Some(out)) = (f.files.as_slice(), f.out.clone()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let presets = match load_presets(&f.presets) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("ketkino: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("ketkino: {}: {e}", out.display());
        return ExitCode::FAILURE;
    }
    ketkino_hw::install_interrupt_handler();
    let mut cfg = BatchConfig::default();
    if let Some(j) = f.jobs {
        cfg.max_jobs = j.max(1);
    }
    let batch = std::sync::Arc::new(Batch::new(cfg));
    batch.on_event(|e| match e {
        Event::Queued(id) => eprintln!("job {}: queued", id.0),
        Event::Finished(id, JobState::Done(r)) => eprintln!("job {}: done, {} frames in {:.1} s", id.0, r.video_frames, r.seconds),
        Event::Finished(id, JobState::Failed(m)) => eprintln!("job {}: FAILED: {m}", id.0),
        Event::Finished(id, _) => eprintln!("job {}: cancelled", id.0),
        Event::Started(_) => {}
    });
    let settle = std::time::Duration::from_secs_f64(f.settle.unwrap_or(3.0));
    eprintln!("watching {} (Ctrl-C to stop)", dir.display());
    let handle = WatchFolder::new(dir, &out, presets).settle(settle).spawn(batch.clone(), std::time::Duration::from_secs(1));
    while !ketkino_hw::interrupted() {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    handle.stop();
    batch.cancel_all();
    batch.wait_idle();
    ExitCode::SUCCESS
}
