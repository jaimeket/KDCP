//! Preferences shared by every mode (plan §5.5, one dialog with a section per mode). Stored as
//! `config.json` in the config folder; missing or unknown fields fall back to defaults.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONFIG_FILE: &str = "config.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// Where "New film" creates projects by default.
    pub projects_folder: Option<PathBuf>,
    /// Encode threads (`None`: all cores).
    pub encode_threads: Option<usize>,
    /// What prepares the picture for the encoder: `auto`, `gpu` or `cpu`.
    pub front_end: String,
    /// Jobs run at the same time (each already uses every core).
    pub max_parallel_jobs: usize,
    /// Default JPEG2000 bandwidth for new films, Mbit/s.
    pub default_bandwidth_mbps: u32,
    /// Default JPEG2000 quality for new films: `standard`, `high` or `maximum`.
    pub default_quality: String,
    /// Issuer/creator written into CPLs of new films.
    pub issuer: String,
    /// Mode open at launch (restored from last time).
    pub last_mode: String,
    pub recent_projects: Vec<PathBuf>,
    /// Show a macOS notification when a job finishes or fails.
    pub notify_jobs: bool,
    /// Defaults for new films.
    pub default_container: String,
    pub default_resolution: String,
    pub default_audio_language: String,
    pub default_territory: String,
    pub default_studio: String,
    pub default_facility: String,
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences {
            projects_folder: dirs_movies(),
            encode_threads: None,
            front_end: "auto".into(),
            max_parallel_jobs: 1,
            default_bandwidth_mbps: 250,
            default_quality: "standard".into(),
            issuer: "KDCP".into(),
            last_mode: "Editor".into(),
            recent_projects: Vec::new(),
            notify_jobs: true,
            default_container: "flat".into(),
            default_resolution: "2k".into(),
            default_audio_language: "EN".into(),
            default_territory: "US".into(),
            default_studio: "KET".into(),
            default_facility: "KET".into(),
        }
    }
}

fn dirs_movies() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Movies"))
}

impl Preferences {
    pub fn load(config_dir: &Path) -> Preferences {
        std::fs::read_to_string(config_dir.join(CONFIG_FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, config_dir: &Path) {
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(config_dir)?;
            let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
            std::fs::write(config_dir.join(CONFIG_FILE), json)
        };
        if let Err(e) = write() {
            tracing::warn!("could not save preferences: {e}");
        }
    }

    /// Moves `path` to the front of the recent list (at most 10).
    pub fn add_recent(&mut self, path: &Path) {
        self.recent_projects.retain(|p| p != path);
        self.recent_projects.insert(0, path.to_path_buf());
        self.recent_projects.truncate(10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_recent_list() {
        let dir = std::env::temp_dir().join(format!("kdcp-prefs-{}", std::process::id()));
        let mut p = Preferences::default();
        for i in 0..12 {
            p.add_recent(Path::new(&format!("/p{i}")));
        }
        p.add_recent(Path::new("/p5"));
        assert_eq!(p.recent_projects.len(), 10);
        assert_eq!(p.recent_projects[0], Path::new("/p5"));
        p.save(&dir);
        assert_eq!(Preferences::load(&dir), p);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
