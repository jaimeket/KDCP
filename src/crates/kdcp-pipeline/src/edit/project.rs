//! Edit projects: a folder with an `edit.kdcp` file that describes an [`EditJob`]. The Editor
//! saves them, Batch queues them, and `kdcp make` and `kdcp info` read them.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use super::{EditJob, EditOptions, OutReel, layout};

pub const EDIT_FILE: &str = "edit.kdcp";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct EditFile {
    version: u32,
    #[serde(flatten)]
    job: EditJob,
}

/// Whether `path` is an edit project (its folder, or the file itself).
pub fn is_edit_project(path: &Path) -> bool {
    edit_file(path).is_file()
}

fn edit_file(path: &Path) -> PathBuf {
    if path.file_name().is_some_and(|n| n == EDIT_FILE) {
        path.to_path_buf()
    } else {
        path.join(EDIT_FILE)
    }
}

impl EditJob {
    /// Reads the edit project at `path`.
    pub fn load(path: &Path) -> anyhow::Result<EditJob> {
        let file = edit_file(path);
        let text = std::fs::read_to_string(&file).with_context(|| file.display().to_string())?;
        let e: EditFile =
            serde_json::from_str(&text).with_context(|| file.display().to_string())?;
        if e.version > VERSION {
            bail!("{} was saved by a newer KDCP", file.display());
        }
        Ok(e.job)
    }

    /// Writes the edit project into the folder `dir` (a temporary file, then a rename).
    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
        let file = dir.join(EDIT_FILE);
        let tmp = dir.join(format!("{EDIT_FILE}.tmp"));
        let json = serde_json::to_string_pretty(&EditFile {
            version: VERSION,
            job: self.clone(),
        })?;
        std::fs::write(&tmp, json + "\n").with_context(|| tmp.display().to_string())?;
        std::fs::rename(&tmp, &file).with_context(|| file.display().to_string())
    }

    /// The job of the project in `dir`, ready to run: without an output folder of its own, the
    /// DCP goes into the project folder, named after its title.
    pub fn resolved(mut self, dir: &Path) -> anyhow::Result<EditJob> {
        if self.output.as_os_str().is_empty() {
            let title = match &self.options.title {
                Some(t) => t.clone(),
                None => {
                    let dcp = kdcp_dcp::reader::Dcp::open(&self.dcp)
                        .with_context(|| self.dcp.display().to_string())?;
                    dcp.cpls
                        .get(self.cpl)
                        .with_context(|| format!("the DCP has no composition #{}", self.cpl))?
                        .cpl
                        .content_title
                        .clone()
                }
            };
            self.output = dir.join(kdcp_project::safe_name(&title));
        }
        Ok(self)
    }
}

/// The reels an edit makes from source reels of `durations` frames, as (first, end) frames of
/// the source; an error says why the cuts can't work.
pub fn reel_layout(
    durations: &[u64],
    fps: u32,
    opts: &EditOptions,
) -> anyhow::Result<Vec<(u64, u64)>> {
    Ok(layout(durations, fps, opts)?
        .iter()
        .map(|r: &OutReel| (r.start, r.start + r.len()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_round_trip_and_name_their_output() {
        let dir = tempfile::tempdir().unwrap();
        let job = EditJob {
            dcp: "/x/source".into(),
            options: EditOptions {
                title: Some("A: new cut".into()),
                trim_start: 24,
                join: vec![(1, 2)],
                ..EditOptions::default()
            },
            ..EditJob::default()
        };
        assert!(!is_edit_project(dir.path()));
        job.save(dir.path()).unwrap();
        assert!(is_edit_project(dir.path()));
        assert_eq!(EditJob::load(dir.path()).unwrap(), job);
        assert_eq!(EditJob::load(&dir.path().join(EDIT_FILE)).unwrap(), job);
        let out = job.resolved(dir.path()).unwrap().output;
        assert_eq!(out, dir.path().join("A_ new cut"));

        std::fs::write(dir.path().join(EDIT_FILE), r#"{"version":9}"#).unwrap();
        assert!(EditJob::load(dir.path()).is_err());
    }
}
