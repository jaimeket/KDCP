//! Codestream geometry for a single tile at the origin (ISO/IEC 15444-1 Annex B): resolution
//! levels, subbands, precincts and code-blocks.

/// Subband orientation, in QCD order within a resolution (LL only at resolution 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orient {
    Ll,
    /// Horizontally high-pass.
    Hl,
    /// Vertically high-pass.
    Lh,
    Hh,
}

impl Orient {
    /// Index into the 9/7 norm table (0 LL, 1 HL, 2 LH, 3 HH).
    pub fn index(self) -> usize {
        match self {
            Orient::Ll => 0,
            Orient::Hl => 1,
            Orient::Lh => 2,
            Orient::Hh => 3,
        }
    }
}

/// A rectangle `[x0, x1) × [y0, y1)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Rect {
    pub fn width(&self) -> u32 {
        self.x1 - self.x0
    }
    pub fn height(&self) -> u32 {
        self.y1 - self.y0
    }
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }
}

/// One subband of one resolution, in subband coordinates (origin 0 for our single tile).
#[derive(Clone, Debug)]
pub struct Band {
    pub orient: Orient,
    /// Decomposition level this band comes from (NL for LL; NL - r + 1 for resolution r > 0).
    pub level: u32,
    /// Index in QCD order (0 = LL, then HL/LH/HH per resolution from coarse to fine).
    pub qcd_index: usize,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct Resolution {
    /// Size of the image at this resolution.
    pub rect: Rect,
    pub bands: Vec<Band>,
    /// Precinct size exponents (PPx, PPy) at this resolution.
    pub ppx: u32,
    pub ppy: u32,
    /// Number of precincts across and down.
    pub pw: u32,
    pub ph: u32,
    /// Code-block size exponents used in this resolution's subbands.
    pub cbw: u32,
    pub cbh: u32,
}

/// `ceil(a / 2^b)`
pub fn ceil_div_pow2(a: u32, b: u32) -> u32 {
    ((a as u64 + (1u64 << b) - 1) >> b) as u32
}

/// Builds the resolution/subband structure for a `w × h` tile with `levels` decompositions,
/// precinct exponents per resolution and nominal code-block exponents (xcb, ycb).
pub fn resolutions(
    w: u32,
    h: u32,
    levels: u32,
    precincts: &[(u32, u32)],
    cb: (u32, u32),
) -> Vec<Resolution> {
    let mut out = Vec::new();
    let mut qcd = 0;
    for r in 0..=levels {
        let d = levels - r; // number of decompositions below this resolution
        let rect = Rect {
            x0: 0,
            y0: 0,
            x1: ceil_div_pow2(w, d),
            y1: ceil_div_pow2(h, d),
        };
        let (ppx, ppy) = precincts[r as usize];
        let mut bands = Vec::new();
        if r == 0 {
            bands.push(Band {
                orient: Orient::Ll,
                level: levels,
                qcd_index: qcd,
                rect,
            });
            qcd += 1;
        } else {
            // Bands at decomposition level n = d + 1, sizes from the next-finer resolution grid
            // (B-15): low-pass gets ceil, high-pass floor, of the resolution's dimensions / 2.
            let level = d + 1;
            let lw = ceil_div_pow2(w, level);
            let lh = ceil_div_pow2(h, level);
            let hw = ceil_div_pow2(w, d) - lw;
            let hh = ceil_div_pow2(h, d) - lh;
            for (orient, bw, bh) in [
                (Orient::Hl, hw, lh),
                (Orient::Lh, lw, hh),
                (Orient::Hh, hw, hh),
            ] {
                bands.push(Band {
                    orient,
                    level,
                    qcd_index: qcd,
                    rect: Rect {
                        x0: 0,
                        y0: 0,
                        x1: bw,
                        y1: bh,
                    },
                });
                qcd += 1;
            }
        }
        // Code-block size is limited by the precinct size (in subband terms, one smaller for r > 0).
        let (cbw, cbh) = if r == 0 {
            (cb.0.min(ppx), cb.1.min(ppy))
        } else {
            (cb.0.min(ppx - 1), cb.1.min(ppy - 1))
        };
        let pw = if rect.width() == 0 {
            0
        } else {
            ceil_div_pow2(rect.x1, ppx)
        };
        let ph = if rect.height() == 0 {
            0
        } else {
            ceil_div_pow2(rect.y1, ppy)
        };
        out.push(Resolution {
            rect,
            bands,
            ppx,
            ppy,
            pw,
            ph,
            cbw,
            cbh,
        });
    }
    out
}

impl Resolution {
    /// The part of a band covered by precinct `(px, py)` (subband coordinates).
    pub fn precinct_in_band(&self, band: &Band, r: u32, px: u32, py: u32) -> Rect {
        // Precincts are defined on the resolution grid; for r > 0 a band is half the size.
        let (sx, sy) = if r == 0 {
            (self.ppx, self.ppy)
        } else {
            (self.ppx - 1, self.ppy - 1)
        };
        let p = Rect {
            x0: px << sx,
            y0: py << sy,
            x1: (px + 1) << sx,
            y1: (py + 1) << sy,
        };
        p.intersect(&band.rect)
    }
}

/// Code-blocks of `region` (a precinct's part of a band) on the band's code-block grid,
/// in raster order: `(cb_x, cb_y, rect)`.
pub fn codeblocks(region: Rect, cbw: u32, cbh: u32) -> Vec<(u32, u32, Rect)> {
    if region.is_empty() {
        return Vec::new();
    }
    let (gx0, gy0) = (region.x0 >> cbw, region.y0 >> cbh);
    let (gx1, gy1) = (ceil_div_pow2(region.x1, cbw), ceil_div_pow2(region.y1, cbh));
    let mut out = Vec::new();
    for gy in gy0..gy1 {
        for gx in gx0..gx1 {
            let r = Rect {
                x0: gx << cbw,
                y0: gy << cbh,
                x1: (gx + 1) << cbw,
                y1: (gy + 1) << cbh,
            }
            .intersect(&region);
            out.push((gx - gx0, gy - gy0, r));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_2k_resolutions() {
        let pp = [(7, 7), (8, 8), (8, 8), (8, 8), (8, 8), (8, 8)];
        let res = resolutions(2048, 858, 5, &pp, (5, 5));
        assert_eq!(res.len(), 6);
        assert_eq!((res[0].rect.x1, res[0].rect.y1), (64, 27));
        assert_eq!((res[5].rect.x1, res[5].rect.y1), (2048, 858));
        // Finest bands: HL is 1024×429, LH 1024×429, HH 1024×429.
        let b = &res[5].bands;
        assert_eq!((b[0].rect.width(), b[0].rect.height()), (1024, 429));
        assert_eq!(b[2].qcd_index, 15);
        assert_eq!((res[5].pw, res[5].ph), (8, 4));
        assert_eq!((res[0].cbw, res[5].cbw), (5, 5));
    }

    #[test]
    fn odd_sizes_split_ceil_floor() {
        let res = resolutions(
            1998,
            1080,
            5,
            &[(7, 7), (8, 8), (8, 8), (8, 8), (8, 8), (8, 8)],
            (5, 5),
        );
        // 1998 → low 999, high 999; 999 → low 500, high 499.
        assert_eq!(res[5].bands[0].rect.width(), 999);
        assert_eq!(res[4].bands[0].rect.width(), 499);
        assert_eq!(res[4].bands[1].rect.width(), 500);
    }

    #[test]
    fn codeblocks_cover_region() {
        let cbs = codeblocks(
            Rect {
                x0: 0,
                y0: 0,
                x1: 70,
                y1: 40,
            },
            5,
            5,
        );
        assert_eq!(cbs.len(), 3 * 2);
        let area: u32 = cbs.iter().map(|c| c.2.width() * c.2.height()).sum();
        assert_eq!(area, 70 * 40);
    }
}
