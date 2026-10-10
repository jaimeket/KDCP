use serde::{Deserialize, Serialize};

/// Memory layout of decoded video.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    Gray8,
    Gray16,
    Yuv420p8,
    Yuv422p8,
    Yuv444p8,
    /// 16-bit storage holding 9/10/12-bit samples, low bits (little-endian).
    Yuv420p10,
    Yuv422p10,
    Yuv444p10,
    Yuv420p12,
    Yuv422p12,
    Yuv444p12,
    /// 4:4:4 with an alpha plane (ProRes 4444): Y, U, V, then A, all 12-bit in 16.
    Yuva444p12,
    /// Biplanar 4:2:0 as VideoToolbox emits it.
    Nv12,
    P010,
    /// Biplanar 4:2:2 (VideoToolbox's `422v`).
    Nv16,
    /// Biplanar 4:2:2, 10-bit in the high bits (`x422`).
    P210,
    Rgb8,
    Rgba8,
    Rgb48,
    Rgba64,
    /// RGBA, IEEE half floats.
    RgbaF16,
}

impl PixelFormat {
    /// Significant bits per sample.
    pub fn bit_depth(self) -> u8 {
        use PixelFormat::*;
        match self {
            Gray8 | Yuv420p8 | Yuv422p8 | Yuv444p8 | Nv12 | Nv16 | Rgb8 | Rgba8 => 8,
            Yuv420p10 | Yuv422p10 | Yuv444p10 | P010 | P210 => 10,
            Yuv420p12 | Yuv422p12 | Yuv444p12 | Yuva444p12 => 12,
            Gray16 | Rgb48 | Rgba64 | RgbaF16 => 16,
        }
    }

    pub fn is_yuv(self) -> bool {
        use PixelFormat::*;
        !matches!(self, Gray8 | Gray16 | Rgb8 | Rgba8 | Rgb48 | Rgba64 | RgbaF16)
    }

    pub fn has_alpha(self) -> bool {
        matches!(self, PixelFormat::Rgba8 | PixelFormat::Rgba64 | PixelFormat::RgbaF16 | PixelFormat::Yuva444p12)
    }

    /// Number of memory planes.
    pub fn plane_count(self) -> usize {
        use PixelFormat::*;
        match self {
            Gray8 | Gray16 | Rgb8 | Rgba8 | Rgb48 | Rgba64 | RgbaF16 => 1,
            Nv12 | P010 | Nv16 | P210 => 2,
            Yuva444p12 => 4,
            _ => 3,
        }
    }

    /// Chroma subsampling shifts `(horizontal, vertical)`; `(0, 0)` for non-subsampled.
    pub fn chroma_shift(self) -> (u8, u8) {
        use PixelFormat::*;
        match self {
            Yuv420p8 | Yuv420p10 | Yuv420p12 | Nv12 | P010 => (1, 1),
            Yuv422p8 | Yuv422p10 | Yuv422p12 | Nv16 | P210 => (1, 0),
            _ => (0, 0),
        }
    }

    /// Bytes per sample (per channel for packed formats).
    pub fn bytes_per_sample(self) -> usize {
        if self.bit_depth() <= 8 { 1 } else { 2 }
    }

    /// Channels interleaved within plane `i` (2 for NV12's UV plane).
    pub fn channels_in_plane(self, i: usize) -> usize {
        use PixelFormat::*;
        match (self, i) {
            (Rgb8 | Rgb48, _) => 3,
            (Rgba8 | Rgba64 | RgbaF16, _) => 4,
            (Nv12 | P010 | Nv16 | P210, 1) => 2,
            _ => 1,
        }
    }

    /// Width and height of plane `i` for a `w × h` frame (chroma rounds up).
    pub fn plane_size(self, i: usize, w: u32, h: u32) -> (u32, u32) {
        if i == 0 || !self.is_yuv() {
            return (w, h);
        }
        let (sx, sy) = self.chroma_shift();
        (w.div_ceil(1 << sx), h.div_ceil(1 << sy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_sizes_round_up() {
        assert_eq!(PixelFormat::Yuv420p8.plane_size(1, 1921, 1081), (961, 541));
        assert_eq!(PixelFormat::Yuv422p10.plane_size(2, 1920, 1080), (960, 1080));
        assert_eq!(PixelFormat::Rgba8.plane_size(0, 7, 5), (7, 5));
    }

    #[test]
    fn biplanar_layout() {
        assert_eq!(PixelFormat::Nv12.plane_count(), 2);
        assert_eq!(PixelFormat::Nv12.channels_in_plane(1), 2);
        assert_eq!(PixelFormat::P010.bytes_per_sample(), 2);
    }
}
