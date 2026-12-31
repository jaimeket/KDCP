//! What actually runs a job. [`PipelineRunner`] makes DCPs; tests plug in fakes.

use std::path::Path;

use kdcp_pipeline::edit::EditJob;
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
    pub front_end: kdcp_pipeline::FrontEnd,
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
        let signer = if film.dcp.signed && !film.is_imf() {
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
                front_end: self.front_end,
                signer: signer.as_ref(),
                overwrite,
                verify: true,
                cancel: cancel.clone(),
                progress: Some(progress),
            },
        )?;
        let secs = made.elapsed.as_secs_f64();
        let mut summary = format!(
            "{} frames, {} {} in {:.0} s ({:.1} fps); {} from cache; picture {:.0} Mbit/s mean, {:.0} peak",
            made.frames,
            made.reels,
            if film.is_imf() {
                "segment(s)"
            } else {
                "reel(s)"
            },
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
            if let Some(failed) = verification_failure(r) {
                return Ok(failed);
            }
            let warnings = r.findings.iter().filter(|f| f.code != "ok").count();
            if warnings > 0 {
                summary.push_str(&format!("; {warnings} verifier note(s)"));
            }
        }
        Ok(JobState::Done {
            output: Some(made.dir),
            summary,
        })
    }

    fn edit(
        &self,
        project: &Path,
        cancel: &CancelToken,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> anyhow::Result<JobState> {
        let mut job = EditJob::load(project)?.resolved(project)?;
        // A result inside the project folder belongs to it: running it again replaces it. One
        // elsewhere is only replaced when the project says so.
        job.overwrite |= job.output.starts_with(project);
        let start = std::time::Instant::now();
        let done = job.run(&self.config_dir, self.threads, cancel, Some(progress))?;
        let mut summary = format!(
            "{} frames, {} reel(s) in {:.0} s",
            done.frames,
            done.reels,
            start.elapsed().as_secs_f64()
        );
        if done.encoded + done.cached > 0 {
            summary += &format!(
                "; {} pictures encoded, {} from an interrupted run",
                done.encoded, done.cached
            );
        }
        if let Some(d) = &done.dkdm {
            summary += &format!("; DKDM: {}", d.display());
        }
        for n in &done.notes {
            summary += &format!("; note: {n}");
        }
        if let Some(r) = &done.report {
            if let Some(failed) = verification_failure(r) {
                return Ok(failed);
            }
            let notes = r.findings.iter().filter(|f| f.code != "ok").count();
            if notes > 0 {
                summary += &format!("; {notes} verifier note(s)");
            }
        }
        Ok(JobState::Done {
            output: Some(done.dir),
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
        output_format: Option<kdcp_project::OutputFormat>,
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
        if let Some(f) = output_format {
            film.output_format = f;
        }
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

/// The failed state for a report with errors.
fn verification_failure(r: &kdcp_dcp::verify::Report) -> Option<JobState> {
    let errors: Vec<&str> = r.errors().map(|f| f.message.as_str()).collect();
    (!errors.is_empty()).then(|| JobState::Failed {
        error: format!(
            "verification found {} error(s): {}",
            errors.len(),
            errors.join("; ")
        ),
    })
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
            JobSpec::EditDcp { project } => self.edit(project, cancel, progress),
            JobSpec::Examine { project } => self.examine(project),
            JobSpec::ImportAndMake {
                media,
                template,
                parent,
                output_format,
            } => self
                .import(media, template.as_deref(), parent, *output_format)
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
            } => CommandResult::Verified(
                match kdcp_pipeline::check_imf(dir, references, *check_hashes) {
                    Some(report) => report?,
                    None => kdcp_dcp::verify::verify_with_references(
                        dir,
                        references,
                        &kdcp_dcp::verify::Options {
                            check_hashes: *check_hashes,
                            ..Default::default()
                        },
                    ),
                },
            ),
        })
    }
}
