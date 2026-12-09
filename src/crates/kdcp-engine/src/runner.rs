//! What actually runs a job. [`PipelineRunner`] makes DCPs; tests plug in fakes.

use std::path::Path;

use kdcp_pipeline::{CancelToken, MakeOptions, Progress, make_dcp};
use kdcp_project::Film;

use crate::{Command, CommandResult, JobSpec, JobState};

pub trait JobRunner: Send + Sync {
    /// Runs `spec` to the end (or until `cancel`), reporting progress. Returns the final state
    /// (`Done` or `Failed`; the engine turns a cancel into `Paused`/`Cancelled`).
    fn run(
        &self,
        spec: &JobSpec,
        cancel: &CancelToken,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> JobState;

    fn command(&self, cmd: &Command) -> anyhow::Result<CommandResult>;
}

/// The real runner: `kdcp-pipeline`, signing with the config folder's certificate chain.
pub struct PipelineRunner {
    pub config_dir: std::path::PathBuf,
    /// Encode threads (`None`: all cores).
    pub threads: Option<usize>,
}

impl PipelineRunner {
    fn make(
        &self,
        project: &Path,
        output: Option<std::path::PathBuf>,
        overwrite: bool,
        cancel: &CancelToken,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> anyhow::Result<JobState> {
        let film = Film::load(project)?;
        let signer = if film.dcp.signed {
            Some(kdcp_pipeline::certs::load_or_create_signer(
                &self.config_dir,
            )?)
        } else {
            None
        };
        let made = make_dcp(
            &film,
            &MakeOptions {
                project_dir: Some(project.to_path_buf()),
                output,
                threads: self.threads,
                signer: signer.as_ref(),
                overwrite,
                verify: true,
                cancel: cancel.clone(),
                progress: Some(progress),
            },
        )?;
        let secs = made.elapsed.as_secs_f64();
        let mut summary = format!(
            "{} frames, {} reel(s) in {:.0} s ({:.1} fps); {} from cache; picture {:.0} Mbit/s mean, {:.0} peak",
            made.frames,
            made.reels,
            secs,
            made.frames as f64 / secs.max(1e-9),
            made.cached,
            made.picture_mean_mbps,
            made.picture_peak_mbps
        );
        for w in &made.warnings {
            summary.push_str(&format!("; warning: {w}"));
        }
        if let Some(r) = &made.report {
            let errors = r.errors().count();
            if errors > 0 {
                return Ok(JobState::Failed {
                    error: format!(
                        "verification found {errors} error(s): {}",
                        r.errors()
                            .map(|f| f.message.as_str())
                            .collect::<Vec<_>>()
                            .join("; ")
                    ),
                });
            }
            let warnings = r.findings.len() - errors;
            if warnings > 0 {
                summary.push_str(&format!("; {warnings} verifier note(s)"));
            }
        }
        Ok(JobState::Done {
            output: Some(made.dir),
            summary,
        })
    }

    /// Creates `<parent>/<media stem>` (made unique if it exists) holding one film with the
    /// media as its only content and the template's settings.
    fn import(
        &self,
        media: &Path,
        template: Option<&Path>,
        parent: &Path,
    ) -> anyhow::Result<std::path::PathBuf> {
        let stem = media
            .file_stem()
            .map_or_else(|| "film".to_string(), |s| s.to_string_lossy().into_owned());
        let mut film = match template {
            Some(t) => Film::from_template(&Film::load(t)?, stem.clone()),
            None => {
                // No template: a short, which needs no end-credit markers.
                let mut f = Film::new(stem.clone());
                f.dcp.content_kind = kdcp_dcp::cpl::ContentKind::Short;
                f
            }
        };
        let mut dir = parent.join(kdcp_project::safe_name(&stem));
        let mut n = 2;
        while dir.exists() {
            dir = parent.join(format!("{}_{n}", kdcp_project::safe_name(&stem)));
            n += 1;
        }
        let mut content = kdcp_project::Content::new(std::fs::canonicalize(media)?);
        kdcp_pipeline::examine::examine_content(&mut content, film.audio.channels)?;
        film.content.push(content);
        film.save(&dir)?;
        Ok(dir)
    }

    fn examine(&self, project: &Path) -> anyhow::Result<JobState> {
        let mut film = Film::load(project)?;
        let channels = film.audio.channels;
        for c in &mut film.content {
            kdcp_pipeline::examine::examine_content(c, channels)?;
        }
        film.save(project)?;
        Ok(JobState::Done {
            output: None,
            summary: format!("{} item(s) examined", film.content.len()),
        })
    }
}

impl JobRunner for PipelineRunner {
    fn run(
        &self,
        spec: &JobSpec,
        cancel: &CancelToken,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> JobState {
        let result = match spec {
            JobSpec::MakeDcp {
                project,
                output,
                overwrite,
            } => self.make(project, output.clone(), *overwrite, cancel, progress),
            JobSpec::Examine { project } => self.examine(project),
            JobSpec::ImportAndMake {
                media,
                template,
                parent,
            } => self
                .import(media, template.as_deref(), parent)
                .and_then(|project| self.make(&project, None, true, cancel, progress)),
        };
        result.unwrap_or_else(|e| JobState::Failed {
            error: format!("{e:#}"),
        })
    }

    fn command(&self, cmd: &Command) -> anyhow::Result<CommandResult> {
        Ok(match cmd {
            Command::Examine { path } => {
                CommandResult::Examined(kdcp_pipeline::examine::examine(path)?)
            }
            Command::Verify {
                dir,
                references,
                check_hashes,
            } => CommandResult::Verified(kdcp_dcp::verify::verify_with_references(
                dir,
                references,
                &kdcp_dcp::verify::Options {
                    check_hashes: *check_hashes,
                    ..Default::default()
                },
            )),
        })
    }
}
