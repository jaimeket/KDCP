//! `ketkino`: the Ketkino command line.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: ketkino probe [--json] <file>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe(&args[1..]),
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
