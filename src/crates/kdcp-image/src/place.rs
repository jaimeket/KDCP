//! Compositing the scaled image into the black DCP container, and the whole per-frame chain.

use crate::colour::XyzConverter;
use crate::fit::{FitParams, Placement, compute_placement};
use crate::resize::resize;
use crate::{Crop, Result, Rgb16Image, RgbF32Image, Xyz12Image};

/// Copies the visible part of `scaled` into a black container-sized image.
pub fn place(scaled: &RgbF32Image, placement: &Placement) -> RgbF32Image {
    let mut out = RgbF32Image::new(placement.container_width, placement.container_height);
    if let Some(v) = placement.visible() {
        let (sx, cx, w) = (
            v.scaled_x as usize * 3,
            v.container_x as usize * 3,
            v.width as usize * 3,
        );
        for row in 0..v.height {
            let src = &scaled.row(v.scaled_y + row)[sx..sx + w];
            out.row_mut(v.container_y + row)[cx..cx + w].copy_from_slice(src);
        }
    }
    out
}

/// Video settings that affect the image, for one piece of content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSettings {
    pub crop: Crop,
    /// Source size and crop fields of `fit` are overwritten from the actual frame and `crop`.
    pub fit: FitParams,
}

/// The full image chain for one frame, up to (not including) burn-in and colour:
/// crop → fit → resize → place. Returns the container-sized R'G'B' image.
pub fn prepare_frame(src: &Rgb16Image, settings: &FrameSettings) -> Result<RgbF32Image> {
    let cropped = src.crop(settings.crop)?;
    let params = FitParams {
        source_width: cropped.width(),
        source_height: cropped.height(),
        ..settings.fit
    };
    let placement = compute_placement(&params);
    let scaled = resize(
        &cropped.to_f32(),
        placement.scaled_width,
        placement.scaled_height,
    )?;
    Ok(place(&scaled, &placement))
}

/// What a preview frame needs from the source: the part of it to use and the size to scale that
/// part to, then where the scaled image lands in the container.
#[derive(Clone, Debug)]
pub struct PreviewPlan {
    /// `(left, top, width, height)` of the source to use (after the crop).
    pub region: (u32, u32, u32, u32),
    /// Size to scale `region` to.
    pub scaled: (u32, u32),
    placement: Placement,
}

/// The geometry of [`prepare_frame_preview`] for a `src_width` x `src_height` source, without
/// touching pixels, so a decoder can produce the scaled region directly.
pub fn plan_preview(
    src_width: u32,
    src_height: u32,
    settings: &FrameSettings,
) -> Result<PreviewPlan> {
    let crop = settings.crop;
    let (cw, ch) = crop
        .apply(src_width, src_height)
        .ok_or(crate::Error::EmptyCrop {
            width: src_width,
            height: src_height,
            crop,
        })?;
    let params = FitParams {
        source_width: cw,
        source_height: ch,
        ..settings.fit
    };
    let placement = compute_placement(&params);
    Ok(PreviewPlan {
        region: (crop.left, crop.top, cw, ch),
        scaled: (placement.scaled_width, placement.scaled_height),
        placement,
    })
}

/// Puts a source region already scaled to `plan.scaled` into the container-sized image.
pub fn finish_preview(scaled: &Rgb16Image, plan: &PreviewPlan) -> RgbF32Image {
    place(&scaled.to_f32(), &plan.placement)
}

/// A faster [`prepare_frame`] for previews: the crop is a view (no copy), the resize works on
/// the 16-bit samples with a bilinear filter (no full-size float image), and only the small
/// result is converted to floats. Same geometry as [`prepare_frame`], slightly softer pixels.
pub fn prepare_frame_preview(src: &Rgb16Image, settings: &FrameSettings) -> Result<RgbF32Image> {
    let plan = plan_preview(src.width(), src.height(), settings)?;
    let scaled = crate::resize::resize_u16_region(src, plan.region, plan.scaled.0, plan.scaled.1)?;
    Ok(finish_preview(&scaled, &plan))
}

/// [`prepare_frame`] followed by conversion to 12-bit X'Y'Z', ready for JPEG2000.
pub fn process_frame(
    src: &Rgb16Image,
    settings: &FrameSettings,
    converter: &XyzConverter,
) -> Result<Xyz12Image> {
    Ok(converter.convert_f32(&prepare_frame(src, settings)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colour::ColourConversion;
    use crate::fit::FitMode;

    #[test]
    fn hd_frame_is_pillarboxed_in_flat() {
        let src = Rgb16Image::from_vec(1920, 1080, vec![u16::MAX; 1920 * 1080 * 3]).unwrap();
        let settings = FrameSettings {
            crop: Crop::default(),
            fit: FitParams::new((0, 0), (1998, 1080), FitMode::Fit),
        };
        let conv = XyzConverter::new(&ColourConversion::REC709);
        let xyz = process_frame(&src, &settings, &conv).unwrap();
        assert_eq!((xyz.width(), xyz.height()), (1998, 1080));
        assert_eq!(xyz.pixel(0, 500), [0, 0, 0], "left bar is black");
        assert_eq!(xyz.pixel(38, 500), [0, 0, 0]);
        assert_eq!(
            xyz.pixel(39, 500),
            [3883, 3960, 4092],
            "image starts at x = 39"
        );
        assert_eq!(xyz.pixel(1958, 500), [3883, 3960, 4092]);
        assert_eq!(xyz.pixel(1959, 500), [0, 0, 0], "right bar is black");
    }

    #[test]
    fn crop_happens_before_fit() {
        // A 2.39 image inside a 16:9 frame (letterboxed master): crop the bars, Fill Scope.
        let src = Rgb16Image::new(1920, 1080);
        let settings = FrameSettings {
            crop: Crop {
                top: 138,
                bottom: 138,
                ..Default::default()
            },
            fit: FitParams::new((0, 0), (2048, 858), FitMode::Fill),
        };
        let out = prepare_frame(&src, &settings).unwrap();
        assert_eq!((out.width(), out.height()), (2048, 858));
    }
}
