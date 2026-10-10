//! `ketkino`: the Ketkino command line.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: ketkino probe [--json] <file>\n       ketkino decode <file> [--stream N] [-o out.raw]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe(&args[1..]),
        Some("decode") => decode(&args[1..]),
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
    let (mut stream, mut out) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--stream" => stream = it.next().and_then(|v| v.parse::<usize>().ok()),
            "-o" => out = it.next().map(PathBuf::from),
            _ => file = Some(PathBuf::from(a)),
        }
    }
    let Some(file) = file else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match ketkino_cli::decode::decode_file(&file, stream, out.as_deref()) {
        Ok(r) => {
            println!("{} frames in {:.3} s ({:.1} fps)", r.frames, r.seconds, r.frames as f64 / r.seconds.max(1e-9));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ketkino: {}: {e}", file.display());
            ExitCode::FAILURE
        }
    }
}
