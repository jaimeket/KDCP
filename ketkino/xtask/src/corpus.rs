//! The corpus manifest (`testdata/corpus.toml`) and `fetch-corpus`.

use ketkino_testkit::{Tool, corpus_dir};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Deserialize)]
struct Manifest {
    file: Vec<Entry>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub name: String,
    kind: String,
    url: Option<String>,
    sha256: Option<String>,
    #[serde(default)]
    unzip: bool,
    #[serde(default)]
    args: Vec<String>,
    from: Option<String>,
    bytes: Option<u64>,
    /// For `generate`: the real output (a pattern such as `seq/f_%04d.png`) when `name` is just the first file.
    output: Option<String>,
    /// For `generate`: the program to run instead of ffmpeg (`lame`, for free-format MP3, which
    /// ffmpeg can't write). It gets `args` then the output path, and no ffmpeg options.
    tool: Option<String>,
    /// Part of the `bench` set.
    #[serde(default)]
    pub bench: bool,
}

impl Entry {
    /// Where the file ends up. A zip becomes a directory named after the entry.
    pub fn path(&self, dir: &Path) -> PathBuf {
        dir.join(&self.name)
    }
}

pub fn manifest_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../testdata/corpus.toml")
}

pub fn load() -> Result<Vec<Entry>, String> {
    let text = std::fs::read_to_string(manifest_path()).map_err(|e| e.to_string())?;
    Ok(toml::from_str::<Manifest>(&text).map_err(|e| e.to_string())?.file)
}

fn sha256_file(p: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(p).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match f.read(&mut buf).map_err(|e| e.to_string())? {
            0 => break,
            n => h.update(&buf[..n]),
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

pub fn fetch() -> Result<(), String> {
    let dir = corpus_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    println!("corpus: {}", dir.display());
    let entries = load()?;
    let mut failed = Vec::new();
    // Truncations need their sources, so make them last.
    let (derived, base): (Vec<_>, Vec<_>) = entries.iter().partition(|e| e.kind == "truncate");
    for e in base.into_iter().chain(derived) {
        let target = e.path(&dir);
        if target.exists() {
            println!("  have  {}", e.name);
            continue;
        }
        match make(e, &dir, &target) {
            Ok(()) => println!("  made  {}", e.name),
            Err(msg) => {
                println!("  FAIL  {}: {msg}", e.name);
                let _ = std::fs::remove_dir_all(&target).or_else(|_| std::fs::remove_file(&target));
                failed.push(e.name.clone());
            }
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(format!("{} entries failed: {}", failed.len(), failed.join(", "))) }
}

fn make(e: &Entry, dir: &Path, target: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    match e.kind.as_str() {
        "url" => {
            let url = e.url.as_deref().ok_or("missing url")?;
            let want = e.sha256.as_deref().ok_or("missing sha256")?;
            let tmp = target.with_extension("download");
            run(Command::new("curl").args(["-fsSL", "--max-time", "600", "-o"]).arg(&tmp).arg(url))?;
            let got = sha256_file(&tmp)?;
            if got != want {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("sha256 mismatch: got {got}"));
            }
            if e.unzip {
                std::fs::create_dir_all(target).map_err(|e| e.to_string())?;
                run(Command::new("unzip").args(["-q", "-o"]).arg(&tmp).arg("-d").arg(target))?;
                std::fs::remove_file(&tmp).map_err(|e| e.to_string())
            } else {
                std::fs::rename(&tmp, target).map_err(|e| e.to_string())
            }
        }
        "generate" => {
            if let Some(tool) = &e.tool {
                let corpus = dir.to_string_lossy();
                let args: Vec<String> = e.args.iter().map(|a| a.replace("{corpus}", &corpus)).collect();
                let path = std::env::var_os("PATH").unwrap_or_default();
                let exe = std::env::split_paths(&path)
                    .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
                    .map(|d| d.join(tool))
                    .find(|p| p.is_file())
                    .ok_or_else(|| format!("{tool} not found (needed to generate {})", e.name))?;
                let tmp = target.with_file_name(format!("tmp-{}", target.file_name().unwrap().to_string_lossy()));
                run(Command::new(exe).args(&args).arg(&tmp))?;
                return std::fs::rename(&tmp, target).map_err(|e| e.to_string());
            }
            let ffmpeg = Tool::Ffmpeg.find().ok_or("ffmpeg not found (needed to generate files)")?;
            // `{corpus}` in an argument is the corpus directory, so an entry can start from an
            // earlier one (entries are made in manifest order).
            let corpus = dir.to_string_lossy();
            let args: Vec<String> = e.args.iter().map(|a| a.replace("{corpus}", &corpus)).collect();
            if let Some(pattern) = &e.output {
                run(Command::new(ffmpeg).args(["-v", "error", "-y"]).args(&args).arg(dir.join(pattern)))?;
                return if target.exists() { Ok(()) } else { Err("the output pattern didn't produce the named file".into()) };
            }
            let tmp = target.with_file_name(format!("tmp-{}", target.file_name().unwrap().to_string_lossy()));
            run(Command::new(ffmpeg).args(["-v", "error", "-y"]).args(&args).arg(&tmp))?;
            std::fs::rename(&tmp, target).map_err(|e| e.to_string())
        }
        "truncate" => {
            let from = dir.join(e.from.as_deref().ok_or("missing from")?);
            let mut data = std::fs::read(&from).map_err(|e| format!("{}: {e}", from.display()))?;
            data.truncate(e.bytes.ok_or("missing bytes")? as usize);
            std::fs::write(target, data).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown kind {other}")),
    }
}
