//! KDCP logos, rendered from the SVGs in `assets/brand/` (originals in the repo's `image/`).

use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use resvg::{tiny_skia, usvg};

/// Full logo: black mark on a yellow circle. Used for the app icon and About/empty states.
pub const LOGO_SVG: &str = include_str!("../../../assets/brand/logo.svg");
/// Mark only, filled with brand black. Re-tinted before drawing on dark UI.
pub const LOGO_SIMPLE_SVG: &str = include_str!("../../../assets/brand/logo-simple.svg");

/// The fill colour used by `logo-simple.svg`, replaced when tinting.
const SIMPLE_FILL: &str = "#1A171B";

/// Rasterises an SVG so that its longer side is `max_side` pixels.
///
/// Returns `None` if the SVG fails to parse (the bundled ones never do; a test checks this).
pub fn rasterize(svg: &str, max_side: u32) -> Option<ColorImage> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = max_side as f32 / size.width().max(size.height());
    let w = (size.width() * scale).round().max(1.0) as u32;
    let h = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // tiny-skia stores premultiplied RGBA, which is what egui expects here.
    Some(ColorImage::from_rgba_premultiplied(
        [w as usize, h as usize],
        pixmap.data(),
    ))
}

/// The simple mark recoloured to `tint`, at `max_side` pixels.
pub fn simple_mark(tint: Color32, max_side: u32) -> Option<ColorImage> {
    let hex = format!("#{:02X}{:02X}{:02X}", tint.r(), tint.g(), tint.b());
    rasterize(&LOGO_SIMPLE_SVG.replace(SIMPLE_FILL, &hex), max_side)
}

/// Window/Dock icon data for eframe: the full logo at 256 px, straight (unmultiplied) RGBA.
pub fn app_icon_rgba(side: u32) -> Option<(Vec<u8>, u32, u32)> {
    let tree = usvg::Tree::from_str(LOGO_SVG, &usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = side as f32 / size.width().max(size.height());
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Some((rgba, side, side))
}

/// Logo textures uploaded once at startup.
pub struct BrandTextures {
    /// Yellow mark for the header bar.
    pub mark: TextureHandle,
    /// Full logo for empty states.
    pub logo: TextureHandle,
}

impl BrandTextures {
    pub fn load(ctx: &egui::Context, tint: Color32) -> Self {
        // Rendered at 4× the largest on-screen size so they stay crisp on Retina displays.
        let mark = simple_mark(tint, 128).expect("bundled logo-simple.svg parses");
        let logo = rasterize(LOGO_SVG, 512).expect("bundled logo.svg parses");
        BrandTextures {
            mark: ctx.load_texture("kdcp-mark", mark, TextureOptions::LINEAR),
            logo: ctx.load_texture("kdcp-logo", logo, TextureOptions::LINEAR),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_logos_rasterize() {
        let logo = rasterize(LOGO_SVG, 64).unwrap();
        assert_eq!(logo.size, [64, 64]);
        let mark = simple_mark(Color32::from_rgb(0xEF, 0xC0, 0x41), 64).unwrap();
        assert_eq!(mark.size[1], 64, "mark is taller than wide");
        assert!(mark.size[0] < 64);
    }

    #[test]
    fn tint_replaces_the_mark_colour() {
        assert!(
            LOGO_SIMPLE_SVG.contains(SIMPLE_FILL),
            "logo-simple.svg fill changed"
        );
        let mark = simple_mark(Color32::from_rgb(0xEF, 0xC0, 0x41), 64).unwrap();
        // The centre column crosses the mark, so some pixel there must be fully yellow.
        let x = mark.size[0] / 2;
        let found = (0..mark.size[1]).any(|y| {
            let p = mark.pixels[y * mark.size[0] + x];
            p.a() == 255 && (p.r(), p.g(), p.b()) == (0xEF, 0xC0, 0x41)
        });
        assert!(found);
    }

    #[test]
    fn app_icon_is_square() {
        let (rgba, w, h) = app_icon_rgba(256).unwrap();
        assert_eq!((w, h, rgba.len()), (256, 256, 256 * 256 * 4));
    }
}
