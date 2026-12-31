//! Where an edited composition's reels come from: each output reel is a list of [`Piece`]s of
//! source reels. Every position is a frame of the *source* composition, so a trim, a split and a
//! marker mean the same thing whether they are used together or alone.

use anyhow::bail;

/// Frames `from..from + len` of source reel `reel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub reel: usize,
    pub from: u64,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutReel {
    /// First source frame of the reel.
    pub start: u64,
    pub pieces: Vec<Piece>,
}

impl OutReel {
    pub fn len(&self) -> u64 {
        self.pieces.iter().map(|p| p.len).sum()
    }

    pub fn contains(&self, frame: u64) -> bool {
        (self.start..self.start + self.len()).contains(&frame)
    }
}

pub(crate) struct Cuts<'a> {
    pub trim_start: u64,
    pub trim_end: u64,
    pub split_at: &'a [u64],
    /// Runs of source reels to join, 1-based and inclusive.
    pub join: &'a [(usize, usize)],
    /// Replaces every reel boundary: reels of this many frames.
    pub reel_frames: Option<u64>,
}

/// Lays out the output reels over source reels of `durations` frames at `fps`.
pub(crate) fn plan(durations: &[u64], fps: u32, cuts: &Cuts) -> anyhow::Result<Vec<OutReel>> {
    let total: u64 = durations.iter().sum();
    let starts: Vec<u64> = durations
        .iter()
        .scan(0, |at, d| {
            let s = *at;
            *at += d;
            Some(s)
        })
        .collect();
    let min = fps as u64;
    if cuts.trim_start + cuts.trim_end + min > total {
        bail!(
            "trimming {} + {} frames leaves less than a second of the {total}-frame composition",
            cuts.trim_start,
            cuts.trim_end
        );
    }
    let (first, end) = (cuts.trim_start, total - cuts.trim_end);

    // Reel boundaries, as source frames.
    let mut bounds: Vec<u64> = match cuts.reel_frames {
        Some(n) => {
            if n < min {
                bail!("reels must be at least one second long");
            }
            if !cuts.split_at.is_empty() || !cuts.join.is_empty() {
                bail!("give either a reel length or splits and joins, not both");
            }
            let mut b: Vec<u64> = (1..)
                .map(|k| first + k * n)
                .take_while(|b| *b < end)
                .collect();
            // A last reel under a second goes into the one before.
            if b.last().is_some_and(|l| end - l < min) {
                b.pop();
            }
            b
        }
        None => starts[1.min(starts.len())..].to_vec(),
    };
    for &(a, b) in cuts.join {
        if a == 0 || a >= b || b > durations.len() {
            bail!(
                "can't join reels {a}-{b}: the composition has {} reel(s)",
                durations.len()
            );
        }
        bounds.retain(|x| !starts[a..b].contains(x));
    }
    for &s in cuts.split_at {
        if s <= first || s >= end {
            bail!("can't split at frame {s}: the result runs from frame {first} to {end}");
        }
        bounds.push(s);
    }
    bounds.retain(|b| (first + 1..end).contains(b));
    bounds.sort_unstable();
    bounds.dedup();
    bounds.insert(0, first);
    bounds.push(end);

    let mut out = Vec::new();
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b - a < min {
            bail!(
                "a reel of {} frame(s) (source frames {a} to {b}) would be shorter than one \
                 second, which servers may refuse: move the cut, or join it to its neighbour",
                b - a
            );
        }
        let pieces = starts
            .iter()
            .zip(durations)
            .enumerate()
            .filter_map(|(reel, (&s, &d))| {
                let (from, to) = (a.max(s), b.min(s + d));
                (to > from).then(|| Piece {
                    reel,
                    from: from - s,
                    len: to - from,
                })
            })
            .collect();
        out.push(OutReel { start: a, pieces });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Cuts = Cuts {
        trim_start: 0,
        trim_end: 0,
        split_at: &[],
        join: &[],
        reel_frames: None,
    };

    fn layout(durations: &[u64], cuts: &Cuts) -> Vec<Vec<(usize, u64, u64)>> {
        plan(durations, 24, cuts)
            .unwrap()
            .iter()
            .map(|r| r.pieces.iter().map(|p| (p.reel, p.from, p.len)).collect())
            .collect()
    }

    #[test]
    fn unchanged_and_trimmed() {
        assert_eq!(layout(&[48, 72], &NONE), [[(0, 0, 48)], [(1, 0, 72)]]);
        let c = Cuts {
            trim_start: 10,
            trim_end: 5,
            ..NONE
        };
        assert_eq!(layout(&[48, 72], &c), [[(0, 10, 38)], [(1, 0, 67)]]);
        // The first reel is trimmed to nothing.
        let c = Cuts {
            trim_start: 48,
            ..NONE
        };
        assert_eq!(layout(&[48, 72], &c), [[(1, 0, 72)]]);
    }

    #[test]
    fn short_remnants_are_refused() {
        let c = Cuts {
            trim_start: 30,
            ..NONE
        };
        let e = plan(&[48, 72], 24, &c).unwrap_err().to_string();
        assert!(e.contains("18 frame(s)"), "{e}");
        // Joined to its neighbour it is fine.
        let c = Cuts {
            trim_start: 30,
            join: &[(1, 2)],
            ..NONE
        };
        assert_eq!(layout(&[48, 72], &c), [[(0, 30, 18), (1, 0, 72)]]);
        let c = Cuts {
            trim_start: 60,
            trim_end: 60,
            ..NONE
        };
        assert!(plan(&[48, 72], 24, &c).is_err());
    }

    #[test]
    fn splits_joins_and_lengths() {
        let c = Cuts {
            split_at: &[72, 24],
            join: &[(1, 2)],
            ..NONE
        };
        assert_eq!(
            layout(&[48, 48, 48], &c),
            [
                vec![(0, 0, 24)],
                vec![(0, 24, 24), (1, 0, 24)],
                vec![(1, 24, 24)],
                vec![(2, 0, 48)]
            ]
        );
        let c = Cuts {
            reel_frames: Some(50),
            ..NONE
        };
        // 144 frames in 50s: 50, 50, 44.
        assert_eq!(
            layout(&[48, 48, 48], &c),
            [
                vec![(0, 0, 48), (1, 0, 2)],
                vec![(1, 2, 46), (2, 0, 4)],
                vec![(2, 4, 44)]
            ]
        );
        // The last 10 frames join the reel before.
        let c = Cuts {
            reel_frames: Some(67),
            ..NONE
        };
        assert_eq!(plan(&[48, 48, 48], 24, &c).unwrap().len(), 2);
        for bad in [
            Cuts {
                join: &[(2, 2)],
                ..NONE
            },
            Cuts {
                join: &[(1, 4)],
                ..NONE
            },
            Cuts {
                split_at: &[144],
                ..NONE
            },
            Cuts {
                split_at: &[60],
                ..NONE
            },
        ] {
            assert!(plan(&[48, 48, 48], 24, &bad).is_err());
        }
    }
}
