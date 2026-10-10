//! `cargo xtask <fetch-corpus|bench>`: Ketkino's dev tasks (ketkino.md §8).

mod bench;
mod corpus;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("fetch-corpus") => corpus::fetch(),
        Some("bench") => bench::run(&args[1..]),
        _ => Err("usage: cargo xtask <fetch-corpus|bench [--runs N]>".to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}
