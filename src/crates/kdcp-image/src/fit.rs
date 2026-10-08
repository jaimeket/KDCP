//! Proportional fitting of the (cropped) source image into the DCP container (plan §7.3).
//!
//! This replaces DCP-o-matic's "scale to" ratio list with modes and percentages:
//!
//! - [`FitMode::Fit`]: the whole image is visible (letterbox or pillarbox). The default.
//! - [`FitMode::Fill`]: the container is completely covered; the excess is cropped.
//! - [`FitMode::Custom`]: a percentage of the Fit size (100% = Fit), optionally different per
//!   axis when the aspect lock is off.
//! - [`FitMode::Stretch`]: fill both axes ignoring aspect (legacy; the UI hides it).
//!
//! [`compute_placement`] is a pure function; the encoder and the Editor preview both use it.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum FitMode {
    Fit,
    Fill,
    /// Percent of the Fit scale on each axis. Equal values keep the aspect ratio.
    Custom {
        percent_x: f64,
        percent_y: f64,
    },
    Stretch,
}

impl FitMode {
    /// Custom scale with the aspect ratio locked.
    pub fn custom(percent: f64) -> Self {
        FitMode::Custom {
            percent_x: percent,
            percent_y: percent,
        }
    }
}

/// Smallest and largest custom percentages the UI accepts.
pub const CUSTOM_PERCENT_RANGE: std::ops::RangeInclusive<f64> = 10.0..=400.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FitParams {
    /// Source size after crop, in stored pixels.
    pub source_width: u32,
    pub source_height: u32,
    /// Sample (pixel) aspect ratio: 1.0 for square pixels, 2.0 for 2× anamorphic.
    pub sample_aspect: f64,
    /// DCP container size, e.g. 1998×1080 for Flat 2K.
    pub container_width: u32,
    pub container_height: u32,
    pub mode: FitMode,
    /// Position offsets in percent, −100 to +100. 0 is centred; +100 pushes the image as far
    /// right (or down) as it can go while still meeting the container edge.
    pub offset_x: f64,
    pub offset_y: f64,
}

impl FitParams {
    pub fn new(source: (u32, u32), container: (u32, u32), mode: FitMode) -> Self {
        FitParams {
            source_width: source.0,
            source_height: source.1,
            sample_aspect: 1.0,
            container_width: container.0,
            container_height: container.1,
            mode,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }

    /// Display width of the source: stored width × sample aspect.
    fn display_width(&self) -> f64 {
        self.source_width as f64 * self.sample_aspect
    }

    /// Scale (container pixels per source line) that makes the image just fit.
    pub fn fit_scale(&self) -> f64 {
        let sx = self.container_width as f64 / self.display_width();
        let sy = self.container_height as f64 / self.source_height as f64;
        sx.min(sy)
    }

    /// Scale that makes the image just cover the container.
    pub fn fill_scale(&self) -> f64 {
        let sx = self.container_width as f64 / self.display_width();
        let sy = self.container_height as f64 / self.source_height as f64;
        sx.max(sy)
    }

    /// The custom percentage that equals Fill, shown next to the percentage field.
    pub fn fill_percent(&self) -> f64 {
        self.fill_scale() / self.fit_scale() * 100.0
    }
}

/// Where the scaled image goes in the container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Size the source is resized to (always even, at least 2).
    pub scaled_width: u32,
    pub scaled_height: u32,
    /// Top-left of the scaled image in container coordinates. Negative when it overhangs.
    pub x: i64,
    pub y: i64,
    pub container_width: u32,
    pub container_height: u32,
}

/// The part of the container covered by the image, and the matching part of the scaled image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visible {
    pub container_x: u32,
    pub container_y: u32,
    pub scaled_x: u32,
    pub scaled_y: u32,
    pub width: u32,
    pub height: u32,
}

impl Placement {
    /// Intersection of the scaled image with the container, or `None` if it is off-screen.
    pub fn visible(&self) -> Option<Visible> {
        let (cw, ch) = (self.container_width as i64, self.container_height as i64);
        let left = self.x.max(0);
        let top = self.y.max(0);
        let right = (self.x + self.scaled_width as i64).min(cw);
        let bottom = (self.y + self.scaled_height as i64).min(ch);
        (right > left && bottom > top).then(|| Visible {
            container_x: left as u32,
            container_y: top as u32,
            scaled_x: (left - self.x) as u32,
            scaled_y: (top - self.y) as u32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        })
    }

    /// Live readouts for the Editor's fit panel.
    pub fn readouts(&self) -> Readouts {
        let vis = self.visible();
        let (vw, vh) = vis.map_or((0, 0), |v| (v.width, v.height));
        let scaled_area = self.scaled_width as f64 * self.scaled_height as f64;
        Readouts {
            fills_width_percent: vw as f64 / self.container_width as f64 * 100.0,
            fills_height_percent: vh as f64 / self.container_height as f64 * 100.0,
            source_cropped_percent: (1.0 - (vw as f64 * vh as f64) / scaled_area) * 100.0,
            aspect: self.scaled_width as f64 / self.scaled_height as f64,
        }
    }

    /// True when the image covers every container pixel.
    pub fn covers_container(&self) -> bool {
        self.visible()
            .is_some_and(|v| v.width == self.container_width && v.height == self.container_height)
    }
}

/// Numbers shown under the fit controls ("Fills 100% of width, 87% of height").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Readouts {
    pub fills_width_percent: f64,
    pub fills_height_percent: f64,
    /// How much of the scaled source falls outside the container.
    pub source_cropped_percent: f64,
    /// Displayed aspect ratio of the scaled image.
    pub aspect: f64,
}

/// Computes the scaled size and position of the source in the container.
pub fn compute_placement(p: &FitParams) -> Placement {
    let (cw, ch) = (p.container_width as f64, p.container_height as f64);
    let (scale_x, scale_y) = match p.mode {
        FitMode::Fit => (p.fit_scale(), p.fit_scale()),
        FitMode::Fill => (p.fill_scale(), p.fill_scale()),
        FitMode::Custom {
            percent_x,
            percent_y,
        } => {
            let clamp =
                |v: f64| v.clamp(*CUSTOM_PERCENT_RANGE.start(), *CUSTOM_PERCENT_RANGE.end());
            (
                p.fit_scale() * clamp(percent_x) / 100.0,
                p.fit_scale() * clamp(percent_y) / 100.0,
            )
        }
        FitMode::Stretch => (cw / p.display_width(), ch / p.source_height as f64),
    };
    let scaled_width = round_to_even(p.display_width() * scale_x);
    let scaled_height = round_to_even(p.source_height as f64 * scale_y);
    Placement {
        scaled_width,
        scaled_height,
        x: position(p.container_width, scaled_width, p.offset_x),
        y: position(p.container_height, scaled_height, p.offset_y),
        container_width: p.container_width,
        container_height: p.container_height,
    }
}

/// `x = (C − S)/2 + o·|C − S|/2`, with `o` the offset as a fraction in −1..=1.
fn position(container: u32, scaled: u32, offset_percent: f64) -> i64 {
    let slack = container as f64 - scaled as f64;
    let o = (offset_percent / 100.0).clamp(-1.0, 1.0);
    (slack / 2.0 + o * slack.abs() / 2.0).round() as i64
}

/// Nearest even integer, at least 2. Even sizes keep 4:2:0 sources and centring exact.
fn round_to_even(v: f64) -> u32 {
    // The epsilon absorbs float noise such as 1998.0000000002 without moving real halves.
    (((v - 1e-9) / 2.0).round() as u32 * 2).max(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const FLAT: (u32, u32) = (1998, 1080);
    const SCOPE: (u32, u32) = (2048, 858);

    fn place(source: (u32, u32), container: (u32, u32), mode: FitMode) -> Placement {
        compute_placement(&FitParams::new(source, container, mode))
    }

    #[test]
    fn hd_into_flat_fits_by_width() {
        // 16:9 is narrower than 1.85, so Fit is limited by height: pillarbox.
        let p = place((1920, 1080), FLAT, FitMode::Fit);
        assert_eq!((p.scaled_width, p.scaled_height), (1920, 1080));
        assert_eq!((p.x, p.y), (39, 0));
        let r = p.readouts();
        assert!((r.fills_width_percent - 96.1).abs() < 0.1);
        assert_eq!(r.fills_height_percent, 100.0);
        assert_eq!(r.source_cropped_percent, 0.0);
    }

    #[test]
    fn hd_into_scope_fill_crops_top_and_bottom() {
        let p = place((1920, 1080), SCOPE, FitMode::Fill);
        assert_eq!((p.scaled_width, p.scaled_height), (2048, 1152));
        assert_eq!((p.x, p.y), (0, -147));
        assert!(p.covers_container());
        let r = p.readouts();
        assert!((r.source_cropped_percent - 25.5).abs() < 0.1, "{r:?}");
    }

    #[test]
    fn custom_100_percent_equals_fit() {
        let fit = place((1920, 1080), SCOPE, FitMode::Fit);
        assert_eq!(place((1920, 1080), SCOPE, FitMode::custom(100.0)), fit);
    }

    #[test]
    fn fill_percent_matches_fill_mode() {
        let params = FitParams::new((1920, 1080), SCOPE, FitMode::Fit);
        let pct = params.fill_percent();
        let custom = compute_placement(&FitParams {
            mode: FitMode::custom(pct),
            ..params
        });
        let fill = compute_placement(&FitParams {
            mode: FitMode::Fill,
            ..params
        });
        assert_eq!(custom, fill);
    }

    #[test]
    fn anamorphic_sample_aspect_widens_the_image() {
        // 2× anamorphic 1024×858 displays as 2048×858: exactly Scope.
        let params = FitParams {
            sample_aspect: 2.0,
            ..FitParams::new((1024, 858), SCOPE, FitMode::Fit)
        };
        let p = compute_placement(&params);
        assert_eq!(
            (p.scaled_width, p.scaled_height, p.x, p.y),
            (2048, 858, 0, 0)
        );
    }

    #[test]
    fn offsets_pin_to_edges() {
        let mut params = FitParams::new((1920, 1080), FLAT, FitMode::Fit);
        params.offset_x = 100.0;
        assert_eq!(compute_placement(&params).x, 78); // pillarboxed: pushed to the right edge
        params.offset_x = -100.0;
        assert_eq!(compute_placement(&params).x, 0);

        let mut params = FitParams::new((1920, 1080), SCOPE, FitMode::Fill);
        params.offset_y = 100.0; // overhanging, pushed down: image top meets container top
        assert_eq!(compute_placement(&params).y, 0);
        params.offset_y = -100.0; // pushed up: image bottom meets container bottom
        assert_eq!(compute_placement(&params).y, -294);
    }

    #[test]
    fn stretch_fills_exactly() {
        let p = place((720, 576), FLAT, FitMode::Stretch);
        assert_eq!(
            (p.scaled_width, p.scaled_height, p.x, p.y),
            (1998, 1080, 0, 0)
        );
    }

    #[test]
    fn custom_percent_is_clamped() {
        let small = place((1920, 1080), FLAT, FitMode::custom(1.0));
        assert_eq!(small, place((1920, 1080), FLAT, FitMode::custom(10.0)));
    }

    #[test]
    fn offscreen_image_has_no_visible_area() {
        let p = Placement {
            scaled_width: 10,
            scaled_height: 10,
            x: 5000,
            y: 0,
            container_width: 1998,
            container_height: 1080,
        };
        assert_eq!(p.visible(), None);
        assert_eq!(p.readouts().fills_width_percent, 0.0);
    }

    fn containers() -> impl Strategy<Value = (u32, u32)> {
        prop::sample::select(vec![
            (1998, 1080),
            (2048, 858),
            (2048, 1080),
            (3996, 2160),
            (4096, 1716),
            (4096, 2160),
        ])
    }

    proptest! {
        #[test]
        fn fit_never_exceeds_and_touches_an_edge(
            w in 16u32..8192, h in 16u32..8192, sar in 0.5f64..2.5, c in containers(),
        ) {
            let params = FitParams { sample_aspect: sar, ..FitParams::new((w, h), c, FitMode::Fit) };
            let p = compute_placement(&params);
            prop_assert!(p.scaled_width <= c.0 && p.scaled_height <= c.1, "{p:?}");
            prop_assert!(p.scaled_width >= c.0 - 2 || p.scaled_height >= c.1 - 2, "{p:?}");
            prop_assert!(p.x >= 0 && p.y >= 0);
            prop_assert_eq!(p.readouts().source_cropped_percent, 0.0);
        }

        #[test]
        fn fill_always_covers(
            w in 16u32..8192, h in 16u32..8192, sar in 0.5f64..2.5, c in containers(),
            ox in -100f64..100.0, oy in -100f64..100.0,
        ) {
            let params = FitParams {
                sample_aspect: sar, offset_x: ox, offset_y: oy,
                ..FitParams::new((w, h), c, FitMode::Fill)
            };
            prop_assert!(compute_placement(&params).covers_container());
        }

        #[test]
        fn locked_modes_keep_aspect_and_even_sizes(
            w in 16u32..8192, h in 16u32..8192, sar in 0.5f64..2.5, c in containers(),
            pct in 10f64..400.0, mode in 0u8..3,
        ) {
            // Real footage is between about 1:4 and 8:1; beyond that the 2 px minimum dominates.
            prop_assume!((0.25..8.0).contains(&(w as f64 * sar / h as f64)));
            let mode = match mode { 0 => FitMode::Fit, 1 => FitMode::Fill, _ => FitMode::custom(pct) };
            let params = FitParams { sample_aspect: sar, ..FitParams::new((w, h), c, mode) };
            let p = compute_placement(&params);
            prop_assert!(p.scaled_width.is_multiple_of(2) && p.scaled_height.is_multiple_of(2));
            // Each side is rounded by at most 1 px (plus the minimum-size clamp of 2 px).
            let want = w as f64 * sar / h as f64;
            let expected_w = p.scaled_height as f64 * want;
            prop_assert!(
                (p.scaled_width as f64 - expected_w).abs() <= 1.0 + want + 2.0,
                "{p:?} want aspect {want}"
            );
        }
    }
}
