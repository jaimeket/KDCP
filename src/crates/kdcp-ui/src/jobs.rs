//! Job views shared by the header indicator, the Editor's jobs panel and Batch mode.

use egui::{Align, Layout, RichText, Sense, Ui, vec2};
use kdcp_engine::{JobState, JobStatus, Stage};

use crate::{AppContext, NavRequest, Tokens};

/// A thin progress bar in the accent colour.
pub fn progress_bar(ui: &mut Ui, t: &Tokens, fraction: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, 2.0, t.pressed);
    let mut done = rect;
    done.set_width(rect.width() * fraction.clamp(0.0, 1.0));
    ui.painter().rect_filled(done, 2.0, t.accent);
}

/// "picture 120/721 · 19.7 fps · 0:31 left" style detail for a running job.
pub fn detail(job: &JobStatus) -> String {
    match &job.state {
        JobState::Queued => "Queued".into(),
        JobState::Running => match job.progress {
            None => "Starting…".into(),
            Some(p) => {
                let stage = match p.stage {
                    Stage::Video => "Picture",
                    Stage::Audio => "Sound",
                    Stage::Hashing => "Hashing",
                    Stage::Verifying => "Verifying",
                };
                let mut s = if p.stage == Stage::Hashing {
                    format!(
                        "{stage} {:.0}%",
                        p.done as f64 * 100.0 / p.total.max(1) as f64
                    )
                } else {
                    format!("{stage} {}/{}", p.done, p.total)
                };
                if let Some(fps) = p.fps.filter(|f| *f > 0.0) {
                    let left = (p.total.saturating_sub(p.done)) as f64 / fps;
                    s += &format!(
                        " · {fps:.1} fps · {}:{:02} left",
                        (left / 60.0) as u64,
                        (left % 60.0) as u64
                    );
                }
                s
            }
        },
        JobState::Paused { interrupted: true } => "Interrupted (paused)".into(),
        JobState::Paused { .. } => "Paused".into(),
        JobState::Done { summary, .. } => format!("Done · {summary}"),
        JobState::Failed { error } => format!("Failed · {error}"),
        JobState::Cancelled => "Cancelled".into(),
    }
}

/// The header's jobs mini-indicator. Click to open the job list as a popup.
pub fn indicator(ui: &mut Ui, ctx: &mut AppContext) {
    let t = ctx.tokens;
    let running: Vec<&JobStatus> = ctx
        .jobs
        .iter()
        .filter(|j| j.state == JobState::Running)
        .collect();
    let queued = ctx
        .jobs
        .iter()
        .filter(|j| j.state == JobState::Queued)
        .count();
    let id = ui.make_persistent_id("jobs-popup");
    let resp = ui
        .scope(|ui| {
            ui.set_min_width(200.0);
            if let Some(job) = running.first() {
                // An explicit box: a bare `ui.vertical` in the header's right-to-left layout
                // would start at the left edge of the free space, over the logo.
                let size = vec2(200.0, ui.available_height());
                let layout = Layout::top_down(Align::Min).with_main_align(Align::Center);
                ui.allocate_ui_with_layout(size, layout, |ui| {
                    ui.label(RichText::new(job.spec.title()).small().color(t.text));
                    progress_bar(ui, &t, job.fraction().unwrap_or(0.0) as f32, 200.0);
                    let more = running.len() - 1 + queued;
                    let tail = if more > 0 {
                        format!(" · +{more} more")
                    } else {
                        String::new()
                    };
                    ui.label(
                        RichText::new(format!("{}{tail}", detail(job)))
                            .small()
                            .color(t.text_dim),
                    );
                });
            } else {
                let text = match (ctx.jobs.len(), queued) {
                    (0, _) => "No jobs".to_string(),
                    (_, 0) => format!("{} job(s)", ctx.jobs.len()),
                    (_, q) => format!("{q} queued"),
                };
                ui.label(RichText::new(text).color(t.text_faint));
            }
        })
        .response
        .interact(Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    egui::Popup::from_toggle_button_response(&resp)
        .id(id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(460.0);
            if ctx.jobs.is_empty() {
                ui.label(
                    RichText::new("No jobs yet. Make a DCP from the Editor.").color(t.text_dim),
                );
            } else {
                job_list(ui, ctx);
            }
        });
}

/// Every job with its controls. Shared by the indicator popup, the Editor and Batch mode.
pub fn job_list(ui: &mut Ui, ctx: &mut AppContext) {
    let t = ctx.tokens;
    let jobs = ctx.jobs.clone();
    for (i, job) in jobs.iter().enumerate() {
        let fill = if i % 2 == 1 { t.row_alt } else { t.panel_bg };
        egui::Frame::NONE
            .fill(fill)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - 150.0).max(120.0));
                        ui.label(RichText::new(job.spec.title()).color(t.text_strong));
                        if job.state == JobState::Running {
                            progress_bar(
                                ui,
                                &t,
                                job.fraction().unwrap_or(0.0) as f32,
                                ui.available_width(),
                            );
                        }
                        let colour = match job.state {
                            JobState::Failed { .. } => t.danger,
                            JobState::Done { .. } => t.success,
                            JobState::Paused { .. } => t.warning,
                            _ => t.text_dim,
                        };
                        ui.label(RichText::new(detail(job)).small().color(colour));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        job_buttons(ui, ctx, job);
                    });
                });
            });
    }
}

fn job_buttons(ui: &mut Ui, ctx: &mut AppContext, job: &JobStatus) {
    let engine = ctx.engine.clone();
    match &job.state {
        JobState::Running | JobState::Queued => {
            if ui.small_button("Cancel").clicked() {
                engine.cancel(job.id);
            }
            if ui.small_button("Pause").clicked() {
                engine.pause(job.id);
            }
        }
        JobState::Paused { .. } | JobState::Failed { .. } | JobState::Cancelled => {
            if ui.small_button("Remove").clicked() {
                engine.remove(job.id);
            }
            let label = if matches!(job.state, JobState::Paused { .. }) {
                "Resume"
            } else {
                "Retry"
            };
            if ui.small_button(label).clicked() {
                engine.resume(job.id);
            }
        }
        JobState::Done { output, .. } => {
            if ui.small_button("Remove").clicked() {
                engine.remove(job.id);
            }
            if let Some(dir) = output {
                if ui
                    .small_button("Show")
                    .on_hover_text("Show in Finder")
                    .clicked()
                {
                    reveal(dir);
                }
                if ui.small_button("Play").clicked() {
                    ctx.nav.push(NavRequest::OpenDcp(vec![dir.clone()]));
                }
            }
        }
    }
}

/// Shows a file or folder in Finder.
pub fn reveal(path: &std::path::Path) {
    let _ = std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn();
}
