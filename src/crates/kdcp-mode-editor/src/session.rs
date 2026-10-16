//! The open project: the film being edited, where it lives, whether it is saved, and undo.
//!
//! Undo is snapshot-based: every frame the editor compares the film with the previous frame's
//! copy and, if anything changed, pushes that copy. Changes within half a second of each other
//! (dragging a value, typing a name) merge into one step.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kdcp_project::Film;

const MERGE: Duration = Duration::from_millis(500);
const MAX_UNDO: usize = 200;

pub struct Session {
    pub dir: PathBuf,
    pub film: Film,
    /// As last saved (or loaded).
    saved: Film,
    /// As at the start of this frame.
    before: Film,
    undo: Vec<Film>,
    redo: Vec<Film>,
    last_change: Option<Instant>,
}

impl Session {
    pub fn new(dir: PathBuf, film: Film) -> Self {
        Session {
            dir,
            saved: film.clone(),
            before: film.clone(),
            film,
            undo: Vec::new(),
            redo: Vec::new(),
            last_change: None,
        }
    }

    pub fn open(dir: &Path) -> kdcp_project::Result<Self> {
        Ok(Self::new(dir.to_path_buf(), Film::load(dir)?))
    }

    pub fn save(&mut self) -> kdcp_project::Result<()> {
        self.film.save(&self.dir)?;
        self.saved = self.film.clone();
        Ok(())
    }

    pub fn dirty(&self) -> bool {
        self.film != self.saved
    }

    /// Call once per frame after the UI ran: records an undo step if the film changed.
    pub fn end_frame(&mut self) {
        if self.film == self.before {
            return;
        }
        let merge = self.last_change.is_some_and(|t| t.elapsed() < MERGE);
        if !merge {
            self.undo.push(self.before.clone());
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last_change = Some(Instant::now());
        self.before = self.film.clone();
    }

    /// Applies a change that isn't an edit (an examine result arriving): no undo step.
    pub fn apply_external(&mut self, f: impl Fn(&mut Film)) {
        f(&mut self.film);
        f(&mut self.before);
        for u in &mut self.undo {
            f(u);
        }
    }

    /// A change that must be its own undo step (e.g. adding content).
    pub fn checkpoint(&mut self) {
        self.end_frame();
        self.last_change = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        self.end_frame();
        if let Some(prev) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.film, prev));
            self.before = self.film.clone();
            self.last_change = None;
        }
    }

    pub fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.film, next));
            self.before = self.film.clone();
            self.last_change = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_merge_and_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::new(dir.path().into(), Film::new("A"));
        assert!(!s.dirty());
        s.film.name = "AB".into();
        s.end_frame();
        s.film.name = "ABC".into(); // merged with the previous change
        s.end_frame();
        assert!(s.dirty());
        s.checkpoint();
        s.film.dcp.bandwidth_mbps = 180;
        s.checkpoint();
        s.undo();
        assert_eq!(s.film.dcp.bandwidth_mbps, 250);
        s.undo();
        assert_eq!(s.film.name, "A", "typing merged into one step");
        assert!(!s.can_undo());
        s.redo();
        s.redo();
        assert_eq!(
            (s.film.name.as_str(), s.film.dcp.bandwidth_mbps),
            ("ABC", 180)
        );
        s.save().unwrap();
        assert!(!s.dirty());
        assert_eq!(Session::open(dir.path()).unwrap().film, s.film);
    }
}
