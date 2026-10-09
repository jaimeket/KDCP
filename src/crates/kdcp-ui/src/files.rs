//! Native file and folder choosers (AppleScript via `osascript`, so no extra dependency and
//! the standard macOS panels). All return `None`/empty when cancelled.

use std::path::PathBuf;

/// Choose a folder.
pub fn choose_folder(prompt: &str) -> Option<PathBuf> {
    osascript(&format!(
        "POSIX path of (choose folder with prompt \"{}\")",
        esc(prompt)
    ))
    .map(PathBuf::from)
}

/// Choose one or more files.
pub fn choose_files(prompt: &str) -> Vec<PathBuf> {
    let script = format!(
        "set fs to choose file with prompt \"{}\" with multiple selections allowed\n\
         set out to \"\"\nrepeat with f in fs\nset out to out & POSIX path of f & linefeed\nend repeat\nreturn out",
        esc(prompt)
    );
    osascript(&script)
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

/// A save panel: returns the chosen path.
pub fn save_file(prompt: &str, default_name: &str) -> Option<PathBuf> {
    osascript(&format!(
        "POSIX path of (choose file name with prompt \"{}\" default name \"{}\")",
        esc(prompt),
        esc(default_name)
    ))
    .map(PathBuf::from)
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn osascript(script: &str) -> Option<String> {
    let out = std::process::Command::new("osascript")
        .args(["-e", script])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}
