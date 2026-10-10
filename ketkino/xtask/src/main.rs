//! `cargo xtask <bench|fetch-corpus>`: Ketkino's dev tasks.

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("bench") => todo_task("bench"),
        Some("fetch-corpus") => todo_task("fetch-corpus"),
        _ => {
            eprintln!("usage: cargo xtask <bench|fetch-corpus>");
            ExitCode::from(2)
        }
    }
}

fn todo_task(name: &str) -> ExitCode {
    eprintln!("xtask {name}: not implemented yet (ketkino.md phase K0)");
    ExitCode::from(1)
}
