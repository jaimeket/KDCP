use crate::{ColourInfo, PixelFormat, Rational, Timestamp};
use std::sync::Arc;

/// One plane of pixel data. `stride` is in bytes.
#[derive(Clone, Debug)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Planes(pub Vec<Plane>);

/// Where a frame's pixels live. `Surface` is filled in by `ketkino-hw` (K2): an IOSurface-backed
/// buffer that stays on the GPU until a stage needs it on the CPU.
#[derive(Clone, Debug)]
pub enum FrameData {
    Cpu(Planes),
    Surface(Arc<dyn HwSurface>),
}

/// A hardware-resident frame. Implemented in `ketkino-hw`.
pub trait HwSurface: Send + Sync + std::fmt::Debug {
    /// Copies the pixels to CPU memory, in the layout of the frame's `format`.
    fn download(&self) -> crate::Result<Planes>;

    /// For the crates that know the concrete type (the GPU importer).
    fn as_any(&self) -> &dyn std::any::Any;
}

#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub colour: ColourInfo,
    pub pts: Option<Timestamp>,
    pub duration: Option<Timestamp>,
    /// Sample aspect ratio (1/1 = square).
    pub sar: Rational,
    /// True if the frame holds two interleaved fields.
    pub interlaced: bool,
    pub top_field_first: bool,
    pub data: FrameData,
}

impl VideoFrame {
    /// A zeroed CPU frame with tightly packed planes.
    pub fn alloc(width: u32, height: u32, format: PixelFormat, colour: ColourInfo) -> Self {
        let planes = (0..format.plane_count())
            .map(|i| {
                let (w, h) = format.plane_size(i, width, height);
                let stride = w as usize * format.bytes_per_sample() * format.channels_in_plane(i);
                Plane { data: vec![0; stride * h as usize], stride }
            })
            .collect();
        VideoFrame {
            width,
            height,
            format,
            colour,
            pts: None,
            duration: None,
            sar: Rational::new(1, 1),
            interlaced: false,
            top_field_first: false,
            data: FrameData::Cpu(Planes(planes)),
        }
    }

    /// Appends the pixels as tightly packed planes, the layout of ffmpeg's `rawvideo`. Returns
    /// false for frames that live on the GPU.
    pub fn write_raw(&self, out: &mut Vec<u8>) -> bool {
        let Some(planes) = self.cpu_planes() else { return false };
        for (i, p) in planes.0.iter().enumerate() {
            let (w, h) = self.format.plane_size(i, self.width, self.height);
            let row = w as usize * self.format.bytes_per_sample() * self.format.channels_in_plane(i);
            for y in 0..h as usize {
                out.extend_from_slice(&p.data[y * p.stride..y * p.stride + row]);
            }
        }
        true
    }

    /// [`write_raw`](Self::write_raw) into a new buffer (empty for GPU frames).
    pub fn write_raw_vec(&self) -> Vec<u8> {
        let mut v = Vec::new();
        self.write_raw(&mut v);
        v
    }

    /// The same frame with its pixels in CPU memory (a copy for hardware surfaces).
    pub fn to_cpu(&self) -> crate::Result<VideoFrame> {
        match &self.data {
            FrameData::Cpu(_) => Ok(self.clone()),
            FrameData::Surface(s) => Ok(VideoFrame { data: FrameData::Cpu(s.download()?), ..self.clone() }),
        }
    }

    pub fn cpu_planes(&self) -> Option<&Planes> {
        match &self.data {
            FrameData::Cpu(p) => Some(p),
            FrameData::Surface(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_sizes_planes() {
        let f = VideoFrame::alloc(1920, 1080, PixelFormat::Yuv420p10, ColourInfo::BT709_LIMITED);
        let p = f.cpu_planes().unwrap();
        assert_eq!(p.0.len(), 3);
        assert_eq!(p.0[0].stride, 3840);
        assert_eq!(p.0[1].data.len(), 1920 * 540);
        let nv = VideoFrame::alloc(4, 4, PixelFormat::Nv12, ColourInfo::default());
        assert_eq!(nv.cpu_planes().unwrap().0[1].stride, 4);
    }
}
