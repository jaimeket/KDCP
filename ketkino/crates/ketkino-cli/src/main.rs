//! `ketkino`: the Ketkino command line.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: ketkino probe [--json] <file>
       ketkino decode <file> [--stream N] [--hw auto|off|required] [-o out.raw]
       ketkino transcode <in> <out> [--vcodec h264|hevc|prores|dnxhr|png|tiff|dpx|none] [--acodec aac|pcm16|pcm24|pcm32|none]
                         [--profile P] [--crf Q | --bitrate KBPS] [--size WxH] [--gop N] [--bframes N] [--fps N/D]
                         [--frames N] [--faststart] [--hardware] [--vbr TARGET_KBPS:MAX_KBPS]
                         [--hdr pq|hlg]   (tags BT.2020 and the transfer; no tone mapping)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe(&args[1..]),
        Some("decode") => decode(&args[1..]),
        Some("transcode") => transcode(&args[1..]),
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

fn transcode(args: &[String]) -> ExitCode {
    use ketkino_cli::transcode::{TranscodeJob, transcode};
    use ketkino_codec::{EncoderSettings, RateControl};
    use ketkino_core::{CodecId, Rational};
    let mut files = Vec::new();
    let (mut vcodec, mut acodec) = (Some("h264".to_string()), Some("aac".to_string()));
    let mut settings = EncoderSettings::default();
    let mut job = TranscodeJob::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().unwrap_or_default();
        match a.as_str() {
            "--vcodec" => vcodec = Some(val()).filter(|v| v != "none"),
            "--acodec" => acodec = Some(val()).filter(|v| v != "none"),
            "--profile" => settings.profile = Some(val()),
            "--crf" => settings.rate = RateControl::Quality(val().parse().unwrap_or(23.0)),
            "--bitrate" => settings.rate = RateControl::Cbr { kbps: val().parse().unwrap_or(5000) },
            "--gop" => settings.gop = val().parse().unwrap_or(0),
            "--bframes" => settings.bframes = val().parse().unwrap_or(2),
            "--frames" => job.max_frames = val().parse().ok(),
            "--faststart" => job.mux.faststart = true,
            "--hardware" => settings.hardware = true,
            "--vbr" => {
                let v = val();
                if let Some((t, m)) = v.split_once(':').and_then(|(t, m)| Some((t.parse().ok()?, m.parse().ok()?))) {
                    settings.rate = RateControl::Vbr { target_kbps: t, max_kbps: m };
                }
            }
            "--hdr" => {
                use ketkino_core::{ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, TransferFunction};
                let transfer = if val() == "hlg" { TransferFunction::Hlg } else { TransferFunction::Pq };
                job.colour = Some(ColourInfo {
                    primaries: ColourPrimaries::Bt2020,
                    transfer,
                    matrix: ColourMatrix::Bt2020Ncl,
                    range: ColourRange::Limited,
                    mastering: None,
                    max_cll: None,
                });
            }
            "--size" => {
                let v = val();
                job.size = v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
            }
            "--fps" => {
                let v = val();
                job.frame_rate = v
                    .split_once('/')
                    .map_or_else(|| v.parse().ok().map(|n: i64| Rational::new(n, 1)), |(n, d)| Some(Rational::new(n.parse().ok()?, d.parse().ok()?)));
            }
            other if !other.starts_with("--") => files.push(PathBuf::from(other)),
            other => {
                eprintln!("unknown option {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let [input, output] = files.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let pcm = |bits, float| CodecId::Pcm { bits, float, big_endian: false, signed: bits > 8 };
    job.video = vcodec
        .as_deref()
        .map(|v| match v {
            "prores" => CodecId::ProRes,
            "dnxhr" | "dnxhd" => CodecId::Dnxhd,
            "hevc" | "h265" => CodecId::Hevc,
            "png" => CodecId::Png,
            "tiff" => CodecId::Tiff,
            "dpx" => CodecId::Dpx,
            _ => CodecId::H264,
        })
        .map(|c| (c, settings.clone()));
    job.audio = acodec
        .as_deref()
        .map(|a| match a {
            "pcm16" => pcm(16, false),
            "pcm24" => pcm(24, false),
            "pcm32" => pcm(32, false),
            "pcmf32" => pcm(32, true),
            _ => CodecId::Aac,
        })
        .map(|c| (c, EncoderSettings::default()));
    match transcode(input, output, &job) {
        Ok(r) => {
            println!(
                "{} video frames, {} audio samples in {:.2} s ({:.1} fps); {} bytes",
                r.video_frames,
                r.audio_samples,
                r.seconds,
                r.video_frames as f64 / r.seconds.max(1e-9),
                r.bytes
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ketkino: {e}");
            ExitCode::FAILURE
        }
    }
}
