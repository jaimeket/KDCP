//! Live hints, like DCP-o-matic's: things that will surprise the user or fail validation.

use kdcp_dcp::cpl::ContentKind;
use kdcp_project::playlist::{FrameRateChange, Playlist};
use kdcp_project::{ContentType, Film, NoteLevel};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
}

pub fn hints(film: &Film, playlist: &Playlist) -> Vec<(Level, String)> {
    let mut out = Vec::new();
    let fps = film.frame_rate();
    if film.content.is_empty() {
        out.push((
            Level::Info,
            "Add content to start: a film, sound or subtitle file.".into(),
        ));
    }
    for c in &film.content {
        let name = c
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into());
        if c.examined.is_none() {
            out.push((Level::Info, format!("{name}: examining…")));
            continue;
        }
        if c.has_video()
            && let Some(r) = c.frame_rate()
            && let Some(h) = FrameRateChange::new(r, film.edit_rate()).hint()
        {
            out.push((Level::Info, format!("{name}: {h}")));
        }
        if let Some(ex) = &c.examined
            && let Some(a) = ex.audio.get(c.audio.stream)
            && c.audio.use_audio
            && let Some(p) = &a.problem
        {
            out.push((
                Level::Warning,
                format!(
                    "{name}: its sound can't be used ({p}). Make DCP will stop; turn off \
                     \"Use audio\", choose another stream, or convert the file."
                ),
            ));
        }
        if let Some(ex) = &c.examined
            && let Some(a) = ex.audio.get(c.audio.stream)
            && c.has_audio()
        {
            // Details (dialnorm) are shown on the Audio tab only.
            for (level, note) in a.notes() {
                let level = match level {
                    NoteLevel::Detail => continue,
                    NoteLevel::Info => Level::Info,
                    NoteLevel::Warning => Level::Warning,
                };
                out.push((level, format!("{name}: {note}.")));
            }
        }
        if let Some(ex) = &c.examined
            && let Some(a) = ex.audio.get(c.audio.stream)
            && c.has_audio()
            && a.channels as usize > film.audio.channels as usize
        {
            out.push((
                Level::Warning,
                format!(
                    "{name}: {} audio channels but the DCP has {}; check the mapping.",
                    a.channels, film.audio.channels
                ),
            ));
        }
        if c.has_text()
            && c.examined
                .as_ref()
                .is_some_and(|e| e.kind == ContentType::Subtitles)
        {
            if let Ok(subs) = kdcp_subs::Subtitles::load(&c.path) {
                let start = c.timing.position.unwrap_or(0) as f64 / fps.fps() as f64;
                if let Some(first) = subs.entries.first()
                    && first.start + start < 4.0
                    && !c.text.burn_in
                {
                    out.push((Level::Warning, format!("{name}: the first subtitle starts before 4 s (Bv2.1 wants at least 4 s).")));
                }
                if subs.entries.iter().any(|e| e.lines.len() > 3) {
                    out.push((
                        Level::Warning,
                        format!("{name}: some subtitles have more than 3 lines."),
                    ));
                }
                if subs
                    .entries
                    .iter()
                    .flat_map(|e| &e.lines)
                    .any(|l| l.text().chars().count() > 52)
                {
                    out.push((
                        Level::Warning,
                        format!("{name}: some subtitle lines are longer than 52 characters."),
                    ));
                }
            }
            if c.text.language.is_none() {
                out.push((
                    Level::Info,
                    format!("{name}: set the subtitle language (Timed text tab)."),
                ));
            }
        }
    }
    if film.dcp.content_kind == ContentKind::Feature
        && !film.is_imf()
        && (film.markers.ffec.is_none() || film.markers.ffmc.is_none())
    {
        out.push((
            Level::Warning,
            "Features need FFEC and FFMC markers (start of end credits / moving credits): set them in DCP › Markers, or change the content type.".into(),
        ));
    }
    if film.is_imf() {
        if let Err(e) = film.check_imf() {
            out.push((Level::Warning, format!("{e}.")));
        }
    } else {
        for w in film.isdcf_name("20260101").warnings() {
            out.push((Level::Warning, w));
        }
    }
    if playlist.length > 0
        && playlist
            .reels(film)
            .iter()
            .any(|r| r.end - r.start < fps.fps() as u64)
    {
        out.push((Level::Warning, "A reel is shorter than 1 second.".into()));
    }
    out
}
