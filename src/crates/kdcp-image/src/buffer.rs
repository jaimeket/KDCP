use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// A three-channel image stored interleaved (`RGBRGB…` or `XYZXYZ…`), row-major, no padding.
#[derive(Clone, Debug, PartialEq)]
pub struct Image<T> {
    width: u32,
    height: u32,
    data: Vec<T>,
}

/// Decoded source frame: full-range R'G'B', 16 bits per channel.
pub type Rgb16Image = Image<u16>;
/// Working format for scaling and compositing: R'G'B' (still gamma-encoded) in 0.0–1.0.
pub type RgbF32Image = Image<f32>;
/// DCDM output: X'Y'Z' code values 0–4095 in `u16`, ready for JPEG2000.
pub type Xyz12Image = Image<u16>;

impl<T: Copy + Default> Image<T> {
    /// A black (all-zero) image.
    pub fn new(width: u32, height: u32) -> Self {
        Image {
            width,
            height,
            data: vec![T::default(); width as usize * height as usize * 3],
        }
    }

    pub fn from_vec(width: u32, height: u32, data: Vec<T>) -> Result<Self> {
        if data.len() != width as usize * height as usize * 3 {
            return Err(Error::BadBufferLength {
                width,
                height,
                len: data.len(),
            });
        }
        Ok(Image {
            width,
            height,
            data,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn data(&self) -> &[T] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [T] {
        &mut self.data
    }

    pub fn into_vec(self) -> Vec<T> {
        self.data
    }

    /// One row of `width * 3` samples.
    pub fn row(&self, y: u32) -> &[T] {
        let stride = self.width as usize * 3;
        &self.data[y as usize * stride..(y as usize + 1) * stride]
    }

    pub fn row_mut(&mut self, y: u32) -> &mut [T] {
        let stride = self.width as usize * 3;
        &mut self.data[y as usize * stride..(y as usize + 1) * stride]
    }

    pub fn pixel(&self, x: u32, y: u32) -> [T; 3] {
        let i = (y as usize * self.width as usize + x as usize) * 3;
        [self.data[i], self.data[i + 1], self.data[i + 2]]
    }

    /// Removes `crop` pixels from each edge.
    pub fn crop(&self, crop: Crop) -> Result<Self> {
        let (w, h) = crop
            .apply(self.width, self.height)
            .ok_or(Error::EmptyCrop {
                width: self.width,
                height: self.height,
                crop,
            })?;
        let mut data = Vec::with_capacity(w as usize * h as usize * 3);
        for y in crop.top..crop.top + h {
            let row = self.row(y);
            data.extend_from_slice(&row[crop.left as usize * 3..(crop.left + w) as usize * 3]);
        }
        Ok(Image {
            width: w,
            height: h,
            data,
        })
    }
}

impl Rgb16Image {
    /// Converts to normalised floats (0.0–1.0), keeping the transfer curve as is.
    pub fn to_f32(&self) -> RgbF32Image {
        let data = self.data.iter().map(|&v| v as f32 / 65535.0).collect();
        Image {
            width: self.width,
            height: self.height,
            data,
        }
    }
}

/// Pixels removed from each edge of the source, as in DCP-o-matic's Video tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crop {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

impl Crop {
    /// Size remaining after cropping a `width`×`height` image, or `None` if nothing is left.
    pub fn apply(self, width: u32, height: u32) -> Option<(u32, u32)> {
        let w = width.checked_sub(self.left)?.checked_sub(self.right)?;
        let h = height.checked_sub(self.top)?.checked_sub(self.bottom)?;
        (w > 0 && h > 0).then_some((w, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(w: u32, h: u32) -> Image<u16> {
        let data = (0..w * h * 3).map(|v| v as u16).collect();
        Image::from_vec(w, h, data).unwrap()
    }

    #[test]
    fn rejects_wrong_length() {
        assert!(Image::<u16>::from_vec(2, 2, vec![0; 11]).is_err());
    }

    #[test]
    fn crops_edges() {
        let img = numbered(4, 3);
        let c = img
            .crop(Crop {
                left: 1,
                right: 2,
                top: 1,
                bottom: 1,
            })
            .unwrap();
        assert_eq!((c.width(), c.height()), (1, 1));
        assert_eq!(c.pixel(0, 0), img.pixel(1, 1));
    }

    #[test]
    fn rejects_crop_that_removes_everything() {
        let img = numbered(4, 3);
        assert!(
            img.crop(Crop {
                left: 2,
                right: 2,
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            img.crop(Crop {
                top: 5,
                ..Default::default()
            })
            .is_err()
        );
    }
}
