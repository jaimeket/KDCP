//! Burn-in: draws subtitle lines into the container-sized R'G'B' image before the X'Y'Z'
//! conversion, so the preview and the DCP show them identically.
//!
//! - Font size uses the DCP convention: points on a 792-point-high screen (42 pt ≈ 5.3% of the
//!   picture height).
//! - Text is filled in the span colour (white by default) with a black border, like
//!   DCP-o-matic's default appearance. The border is the glyph coverage dilated by about
//!   1/20 of the font size.
//! - Vertical positions are the line's baseline for bottom alignment, the top of the line for
//!   top alignment, and the line's centre for centre alignment.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use kdcp_image::RgbF32Image;

use crate::{HAlign, Line, Span, VAlign};

const REGULAR: &[u8] = include_bytes!("../../../assets/fonts/LiberationSans-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../../assets/fonts/LiberationSans-Bold.ttf");
const ITALIC: &[u8] = include_bytes!("../../../assets/fonts/LiberationSans-Italic.ttf");
const BOLD_ITALIC: &[u8] = include_bytes!("../../../assets/fonts/LiberationSans-BoldItalic.ttf");

/// The default subtitle font file (embedded in SMPTE timed-text MXFs).
pub const DEFAULT_FONT: &[u8] = REGULAR;

/// Renders subtitle lines with the bundled Liberation Sans faces.
pub struct Burner {
    fonts: [FontRef<'static>; 4],
    /// Font size in DCP points.
    pub size: f64,
}

impl Default for Burner {
    fn default() -> Self {
        Self::new(42.0)
    }
}

impl Burner {
    pub fn new(size: f64) -> Self {
        let f = |b: &'static [u8]| FontRef::try_from_slice(b).expect("bundled font parses");
        Burner {
            fonts: [f(REGULAR), f(BOLD), f(ITALIC), f(BOLD_ITALIC)],
            size,
        }
    }

    fn font(&self, s: &Span) -> &FontRef<'static> {
        &self.fonts[usize::from(s.bold) + 2 * usize::from(s.italic)]
    }

    /// Draws `lines` into `img` (R'G'B', 0–1, interleaved).
    pub fn burn(&self, img: &mut RgbF32Image, lines: &[Line]) {
        self.burn_faded(img, lines, 1.0);
    }

    /// Like [`Burner::burn`] with the text at `opacity` (0–1), for fading subtitles.
    pub fn burn_faded(&self, img: &mut RgbF32Image, lines: &[Line], opacity: f32) {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let data = img.data_mut();
        self.render(w, h, lines, &mut |ix, iy, a_out, a_fill, tint| {
            let (a_out, a_fill) = (a_out * opacity, a_fill * opacity);
            let p = (iy * w + ix) * 3;
            for c in 0..3 {
                let v = data[p + c] * (1.0 - a_out); // black border
                data[p + c] = v * (1.0 - a_fill) + tint[c] * a_fill;
            }
        });
    }

    /// Draws `lines` into an 8-bit RGBA image of `w × h` (the Player's display frames).
    pub fn burn_rgba8(&self, rgba: &mut [u8], w: usize, h: usize, lines: &[Line]) {
        self.render(w, h, lines, &mut |ix, iy, a_out, a_fill, tint| {
            let p = (iy * w + ix) * 4;
            for c in 0..3 {
                let v = rgba[p + c] as f32 * (1.0 - a_out);
                rgba[p + c] = (v * (1.0 - a_fill) + tint[c] * 255.0 * a_fill)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        });
    }

    /// Lays out and rasterises `lines` for a `w × h` picture, calling `put(x, y, border alpha,
    /// fill alpha, fill colour)` for every pixel the text touches.
    fn render(
        &self,
        w: usize,
        h: usize,
        lines: &[Line],
        put: &mut dyn FnMut(usize, usize, f32, f32, [f32; 3]),
    ) {
        let px = (self.size * h as f64 / 792.0) as f32;
        let scale = PxScale::from(px);
        let border = (px / 20.0).max(1.0).round() as i32;
        for line in lines {
            // Lay the spans out on one baseline.
            let mut glyphs: Vec<(ab_glyph::OutlinedGlyph, [f32; 3])> = Vec::new();
            let mut x = 0.0f32;
            let mut last: Option<(ab_glyph::GlyphId, usize)> = None;
            let (mut ascent, mut descent) = (0.0f32, 0.0f32);
            for span in &line.spans {
                let font = self.font(span);
                let sf = font.as_scaled(scale);
                ascent = ascent.max(sf.ascent());
                descent = descent.min(sf.descent());
                let colour = span
                    .colour
                    .map_or([1.0; 3], |c| c.map(|v| v as f32 / 255.0));
                let face = usize::from(span.bold) + 2 * usize::from(span.italic);
                for ch in span.text.chars() {
                    let id = sf.glyph_id(ch);
                    if let Some((prev, prev_face)) = last
                        && prev_face == face
                    {
                        x += sf.kern(prev, id);
                    }
                    let glyph = id.with_scale_and_position(scale, ab_glyph::point(x, 0.0));
                    x += sf.h_advance(id);
                    last = Some((id, face));
                    if let Some(o) = font.outline_glyph(glyph) {
                        glyphs.push((o, colour));
                    }
                }
            }
            if glyphs.is_empty() {
                continue;
            }
            let line_w = x;
            let line_h = ascent - descent;
            // Baseline position in image coordinates.
            let base_y = match line.v_align {
                VAlign::Bottom => h as f32 * (1.0 - line.v_position as f32),
                VAlign::Top => h as f32 * line.v_position as f32 + ascent,
                VAlign::Center => h as f32 * (0.5 - line.v_position as f32) + ascent - line_h / 2.0,
            };
            let left = match line.h_align {
                HAlign::Left => w as f32 * line.h_position as f32,
                HAlign::Center => (w as f32 - line_w) / 2.0 + w as f32 * line.h_position as f32,
                HAlign::Right => w as f32 * (1.0 - line.h_position as f32) - line_w,
            };

            // Coverage and colour for the line's box (with room for the border).
            let pad = border + 2;
            let bx0 = (left.floor() as i32) - pad;
            let by0 = (base_y - ascent).floor() as i32 - pad;
            let bw = (line_w.ceil() as i32 + 2 * pad).max(1) as usize;
            let bh = (line_h.ceil() as i32 + 2 * pad).max(1) as usize;
            let mut cover = vec![0f32; bw * bh];
            let mut tint = vec![[1f32; 3]; bw * bh];
            for (o, colour) in &glyphs {
                let b = o.px_bounds();
                let gx = left + b.min.x - bx0 as f32;
                let gy = base_y + b.min.y - by0 as f32;
                o.draw(|dx, dy, c| {
                    let (px, py) = (gx as i32 + dx as i32, gy as i32 + dy as i32);
                    if px >= 0 && py >= 0 && (px as usize) < bw && (py as usize) < bh {
                        let i = py as usize * bw + px as usize;
                        if c > cover[i] {
                            cover[i] = c;
                            tint[i] = *colour;
                        }
                    }
                });
            }
            let outline = dilate(&cover, bw, bh, border);
            for by in 0..bh {
                let iy = by0 + by as i32;
                if iy < 0 || iy as usize >= h {
                    continue;
                }
                for bx in 0..bw {
                    let ix = bx0 + bx as i32;
                    if ix < 0 || ix as usize >= w {
                        continue;
                    }
                    let i = by * bw + bx;
                    let (a_out, a_fill) = (outline[i], cover[i]);
                    if a_out <= 0.0 {
                        continue;
                    }
                    put(ix as usize, iy as usize, a_out, a_fill, tint[i]);
                }
            }
        }
    }
}

/// Max filter with a round kernel of radius `r` (the border's coverage).
fn dilate(src: &[f32], w: usize, h: usize, r: i32) -> Vec<f32> {
    let mut out = vec![0f32; src.len()];
    let offsets: Vec<(i32, i32)> = (-r..=r)
        .flat_map(|dy| (-r..=r).map(move |dx| (dx, dy)))
        .filter(|(dx, dy)| dx * dx + dy * dy <= r * r + r)
        .collect();
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut m = 0f32;
            for &(dx, dy) in &offsets {
                let (sx, sy) = (x + dx, y + dy);
                if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                    m = m.max(src[sy as usize * w + sx as usize]);
                }
            }
            out[y as usize * w + x as usize] = m;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_tags, stack_bottom};

    #[test]
    fn burns_white_text_with_a_border_near_the_bottom() {
        let (w, h) = (1998u32, 1080u32);
        let mut img = RgbF32Image::new(w, h);
        img.data_mut().iter_mut().for_each(|v| *v = 0.5);
        let lines = stack_bottom(vec![parse_tags("Hello <i>world</i>")], HAlign::Center);
        Burner::default().burn(&mut img, &lines);
        let px = |x: u32, y: u32| {
            let i = ((y * w + x) * 3) as usize;
            [img.data()[i], img.data()[i + 1], img.data()[i + 2]]
        };
        let (mut white, mut black, mut changed_rows) = (0, 0, Vec::new());
        for y in 0..h {
            let mut row_changed = false;
            for x in 0..w {
                let p = px(x, y);
                if p != [0.5; 3] {
                    row_changed = true;
                }
                if p.iter().all(|&v| v > 0.95) {
                    white += 1;
                }
                if p.iter().all(|&v| v < 0.05) {
                    black += 1;
                }
            }
            if row_changed {
                changed_rows.push(y);
            }
        }
        assert!(white > 500 && black > 500, "white {white}, black {black}");
        // Text sits in the bottom ~15% with its baseline 8% up.
        let (top, bottom) = (changed_rows[0], *changed_rows.last().unwrap());
        assert!(
            top > h * 80 / 100 && bottom < h * 96 / 100,
            "rows {top}..{bottom}"
        );
        // Centred horizontally (within a few pixels).
        let cols: Vec<u32> = (0..w)
            .filter(|&x| (top..=bottom).any(|y| px(x, y) != [0.5; 3]))
            .collect();
        let mid = (cols[0] + cols.last().unwrap()) / 2;
        assert!((mid as i32 - w as i32 / 2).abs() < 6, "centre {mid}");
    }
}
