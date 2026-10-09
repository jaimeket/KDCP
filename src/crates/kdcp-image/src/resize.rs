//! High-quality resizing (Lanczos3, SIMD via `fast_image_resize`).

use fast_image_resize::images::{Image as FirImage, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

use crate::{Error, Result, Rgb16Image, RgbF32Image};

/// Resizes to exactly `width`×`height`. Lanczos can overshoot slightly outside 0–1; the
/// colour conversion clamps, so callers don't need to.
pub fn resize(src: &RgbF32Image, width: u32, height: u32) -> Result<RgbF32Image> {
    if (src.width(), src.height()) == (width, height) {
        return Ok(src.clone());
    }
    let err = |e: &dyn std::fmt::Display| Error::Resize(e.to_string());
    // fast_image_resize takes byte buffers; bytemuck views our f32 samples without copying.
    let mut src_data = src.data().to_vec();
    let src_view = FirImage::from_slice_u8(
        src.width(),
        src.height(),
        bytemuck::cast_slice_mut(&mut src_data),
        PixelType::F32x3,
    )
    .map_err(|e| err(&e))?;
    let mut dst = RgbF32Image::new(width, height);
    let mut dst_view = FirImage::from_slice_u8(
        width,
        height,
        bytemuck::cast_slice_mut(dst.data_mut()),
        PixelType::F32x3,
    )
    .map_err(|e| err(&e))?;
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    Resizer::new()
        .resize(&src_view, &mut dst_view, &options)
        .map_err(|e| err(&e))?;
    Ok(dst)
}

/// Resizes the `(left, top, width, height)` region of a 16-bit image to `width`×`height` with
/// a bilinear filter (fast; for previews).
pub fn resize_u16_region(
    src: &Rgb16Image,
    region: (u32, u32, u32, u32),
    width: u32,
    height: u32,
) -> Result<Rgb16Image> {
    let err = |e: &dyn std::fmt::Display| Error::Resize(e.to_string());
    let (left, top, rw, rh) = region;
    let mut data = vec![0u16; width as usize * height as usize * 3];
    {
        let src_view = ImageRef::new(
            src.width(),
            src.height(),
            bytemuck::cast_slice(src.data()),
            PixelType::U16x3,
        )
        .map_err(|e| err(&e))?;
        let mut dst_view = FirImage::from_slice_u8(
            width,
            height,
            bytemuck::cast_slice_mut(&mut data),
            PixelType::U16x3,
        )
        .map_err(|e| err(&e))?;
        let options = ResizeOptions::new()
            .crop(left as f64, top as f64, rw as f64, rh as f64)
            .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
        Resizer::new()
            .resize(&src_view, &mut dst_view, &options)
            .map_err(|e| err(&e))?;
    }
    Rgb16Image::from_vec(width, height, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_colour_stays_flat() {
        let src = RgbF32Image::from_vec(8, 6, [0.25f32, 0.5, 0.75].repeat(48)).unwrap();
        let out = resize(&src, 20, 14).unwrap();
        assert_eq!((out.width(), out.height()), (20, 14));
        for px in out.data().as_chunks::<3>().0.iter() {
            for (v, e) in px.iter().zip([0.25, 0.5, 0.75]) {
                assert!((v - e).abs() < 1e-4, "{px:?}");
            }
        }
    }

    #[test]
    fn same_size_is_a_copy() {
        let src = RgbF32Image::from_vec(2, 1, vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6]).unwrap();
        assert_eq!(resize(&src, 2, 1).unwrap(), src);
    }
}
