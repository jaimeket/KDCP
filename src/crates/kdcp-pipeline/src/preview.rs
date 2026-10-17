//! Preview frames for the Editor, made by the same code as the DCP's picture (decoder, crop,
//! fit, placement, fades, burn-in), so preview equals output. Stops before X'Y'Z' and JPEG2000:
//! the result is the container-sized R'G'B' image.

use std::collections::HashMap;

use kdcp_image::RgbF32Image;
use kdcp_image::place::{finish_preview, plan_preview, prepare_frame, prepare_frame_preview};
use kdcp_media::FitRequest;
use kdcp_project::Film;
use kdcp_project::playlist::Playlist;

use crate::text::BurnIn;
use crate::video::{Reader, fade_factor, frame_settings};

pub struct Previewer {
    film: Film,
    playlist: Playlist,
    readers: HashMap<std::path::PathBuf, Reader>,
    burn: Option<BurnIn>,
    /// `Some(w)`: frames come out at most `w` wide (the container halved or quartered), made
    /// by the faster preview resize. `None`: full container size, the DCP's own code path.
    max_width: Option<u32>,
}

impl Previewer {
    /// Full-size frames, made by exactly the code that makes the DCP.
    pub fn new(film: &Film) -> Self {
        Self::build(film, None)
    }

    /// Frames at most `max_width` wide (a power-of-two fraction of the container, same
    /// geometry), several times faster: for playing in the Editor.
    pub fn new_scaled(film: &Film, max_width: u32) -> Self {
        Self::build(film, Some(max_width))
    }

    fn build(film: &Film, max_width: Option<u32>) -> Self {
        let mut p = Previewer {
            film: film.clone(),
            playlist: Playlist::new(film),
            readers: HashMap::new(),
            burn: None,
            max_width,
        };
        p.reload_text();
        p
    }

    /// The size frames come out at.
    pub fn output_size(&self) -> (u32, u32) {
        let (w, h) = self.film.container_size();
        let Some(max) = self.max_width else {
            return (w, h);
        };
        let mut f = 1;
        while w / f > max && f < 8 {
            f *= 2;
        }
        ((w / f).max(2), (h / f).max(2))
    }

    /// Takes new settings. Decoders of files still in use are kept.
    pub fn update(&mut self, film: &Film) {
        if *film == self.film {
            return;
        }
        let text_changed = film
            .content
            .iter()
            .map(|c| (&c.path, &c.text, &c.timing))
            .ne(self
                .film
                .content
                .iter()
                .map(|c| (&c.path, &c.text, &c.timing)));
        self.film = film.clone();
        self.playlist = Playlist::new(film);
        let paths: Vec<_> = film.content.iter().map(|c| c.path.clone()).collect();
        self.readers.retain(|p, _| paths.contains(p));
        if text_changed {
            self.reload_text();
        }
    }

    fn reload_text(&mut self) {
        self.burn = crate::text::load(&self.film, &self.playlist)
            .ok()
            .and_then(|t| BurnIn::new(&t, self.playlist.frame_rate));
    }

    pub fn playlist(&self) -> &Playlist {
        &self.playlist
    }

    /// The picture at DCP frame `index` (black where there is no video).
    pub fn frame(&mut self, index: u64) -> anyhow::Result<RgbF32Image> {
        let container = self.output_size();
        let scaled = self.max_width.is_some();
        let mut rgb = match self.playlist.video_at(index) {
            None => RgbF32Image::new(container.0, container.1),
            Some((piece, frame)) => {
                let c = &self.film.content[piece.content];
                let reader = match self.readers.entry(c.path.clone()) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(Reader::open(&self.film, piece, self.max_width.is_some())?)
                    }
                };
                let (settings, _) =
                    frame_settings(c, container).ok_or_else(|| anyhow::anyhow!("not examined"))?;
                let size = c
                    .examined
                    .as_ref()
                    .and_then(|e| e.video.as_ref())
                    .map(|v| (v.width, v.height));
                let mut rgb = match (scaled, size) {
                    // Previews: the decoder cuts out the crop and scales it straight to the
                    // size it is shown at, so no full-size RGB image is made.
                    (true, Some((w, h))) => {
                        let plan = plan_preview(w, h, &settings)?;
                        let img = reader.fitted(
                            frame,
                            FitRequest {
                                region: plan.region,
                                size: plan.scaled,
                            },
                        )?;
                        finish_preview(&img, &plan)
                    }
                    _ => {
                        let img = reader.frame(frame)?;
                        if scaled {
                            prepare_frame_preview(&img, &settings)?
                        } else {
                            prepare_frame(&img, &settings)?
                        }
                    }
                };
                let used = c
                    .examined
                    .as_ref()
                    .and_then(|e| e.video.as_ref())
                    .map_or(0, |v| {
                        v.frames
                            .saturating_sub(c.timing.trim_start + c.timing.trim_end)
                    });
                let fade = fade_factor(
                    frame - piece.trim_start,
                    used,
                    c.video.fade_in,
                    c.video.fade_out,
                );
                if fade < 1.0 {
                    rgb.data_mut().iter_mut().for_each(|v| *v *= fade);
                }
                rgb
            }
        };
        if let Some(b) = &self.burn {
            for (i, opacity) in b.at(index) {
                let (lines, size) = b.lines(i);
                kdcp_subs::Burner::new(size as f64).burn_faded(&mut rgb, lines, opacity);
            }
        }
        Ok(rgb)
    }
}
