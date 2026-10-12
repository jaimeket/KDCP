//! Zero-copy import of VideoToolbox surfaces into wgpu on Metal.
//!
//! A decoded `CVPixelBuffer` is backed by an `IOSurface`; `CVMetalTextureCache` wraps each of its
//! planes in a Metal texture over the same memory, and `wgpu::hal` turns those into wgpu textures.
//! No pixel is copied on the way from the decoder to the GPU. The same way, the planes of a
//! [`SurfacePool`](crate::SurfacePool) surface become render targets, so the GPU can draw a picture
//! straight into a buffer a VideoToolbox encoder takes.
#![allow(unsafe_code)]

use crate::VtSurface;
use ketkino_core::{Error, FrameData, PixelFormat, Result, VideoFrame};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVImageBuffer, CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidthOfPlane,
    kCVMetalTextureUsage,
};
use objc2_metal::{MTLPixelFormat, MTLTextureType, MTLTextureUsage};
use std::ptr::NonNull;

/// Keeps the CoreVideo objects behind an imported texture alive until wgpu drops it.
struct Keep {
    _texture: CFRetained<CVMetalTexture>,
    _buffer: CFRetained<CVImageBuffer>,
}

// SAFETY: both are reference-counted CoreFoundation objects, only released (never used) from the
// thread that drops the wgpu texture; CoreVideo allows that from any thread.
unsafe impl Send for Keep {}
// SAFETY: as above; `Keep` exposes no access to the objects.
unsafe impl Sync for Keep {}

/// A texture cache bound to one wgpu (Metal) device. Create once per device and reuse.
pub struct MetalImporter {
    cache: CFRetained<CVMetalTextureCache>,
    /// Textures that can also be drawn into.
    targets: CFRetained<CVMetalTextureCache>,
}

// SAFETY: CVMetalTextureCache is thread safe (Apple: "can be used from multiple threads").
unsafe impl Send for MetalImporter {}
// SAFETY: as above.
unsafe impl Sync for MetalImporter {}

/// The two planes of a decoded picture as wgpu textures: luma (`R8Unorm` or `R16Unorm`) and
/// interleaved chroma (`Rg8Unorm` or `Rg16Unorm`). The textures may be larger than the picture
/// (coded size); only `width` x `height` luma samples are meaningful.
pub struct ImportedPlanes {
    pub luma: wgpu::Texture,
    pub chroma: wgpu::Texture,
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
}

impl MetalImporter {
    /// Fails if `device` isn't a Metal device.
    pub fn new(device: &wgpu::Device) -> Result<Self> {
        // SAFETY: the hal device is only borrowed to read its MTLDevice, which the texture cache
        // retains; nothing is changed behind wgpu's back.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }.ok_or_else(|| Error::unsupported("not a Metal device"))?;
        let mtl = hal.raw_device();
        let make = |textures: Option<&CFDictionary>| -> Result<CFRetained<CVMetalTextureCache>> {
            let mut out: *mut CVMetalTextureCache = std::ptr::null_mut();
            // SAFETY: valid device, attributes and out-pointer; the cache is returned retained (+1).
            let status = unsafe { CVMetalTextureCache::create(None, None, mtl, textures, NonNull::from(&mut out)) };
            let cache = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| Error::invalid(format!("CVMetalTextureCacheCreate failed ({status})")))?;
            // SAFETY: created retained (+1); `CFRetained` takes that reference over.
            Ok(unsafe { CFRetained::from_raw(cache) })
        };
        let usage = CFNumber::new_i64((MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget).0 as i64);
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kCVMetalTextureUsage };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[key], &[usage.as_ref()]);
        Ok(MetalImporter { cache: make(None)?, targets: make(Some(attrs.as_opaque()))? })
    }

    /// Wraps a hardware frame's planes as wgpu textures. `device` must be the one this importer
    /// was created for.
    pub fn import(&self, device: &wgpu::Device, frame: &VideoFrame) -> Result<ImportedPlanes> {
        let FrameData::Surface(s) = &frame.data else { return Err(Error::invalid("not a hardware frame")) };
        let s = s.as_any().downcast_ref::<VtSurface>().ok_or_else(|| Error::invalid("not a VideoToolbox surface"))?;
        let wide = s.format.bytes_per_sample() == 2;
        let luma = self.plane(device, s, 0, wide, false)?;
        let chroma = self.plane(device, s, 1, wide, false)?;
        Ok(ImportedPlanes { luma, chroma, format: s.format, width: s.width, height: s.height })
    }

    /// Wraps a surface's planes as textures the GPU can render into (`RENDER_ATTACHMENT`), with
    /// no copy: what is drawn lands in the pixel buffer itself.
    pub fn import_target(&self, device: &wgpu::Device, s: &VtSurface) -> Result<ImportedPlanes> {
        let wide = s.format.bytes_per_sample() == 2;
        let luma = self.plane(device, s, 0, wide, true)?;
        let chroma = self.plane(device, s, 1, wide, true)?;
        Ok(ImportedPlanes { luma, chroma, format: s.format, width: s.width, height: s.height })
    }

    fn plane(&self, device: &wgpu::Device, s: &VtSurface, i: usize, wide: bool, target: bool) -> Result<wgpu::Texture> {
        let cache = if target { &self.targets } else { &self.cache };
        let (mtl_format, format) = match (i, wide) {
            (0, false) => (MTLPixelFormat::R8Unorm, wgpu::TextureFormat::R8Unorm),
            (0, true) => (MTLPixelFormat::R16Unorm, wgpu::TextureFormat::R16Unorm),
            (_, false) => (MTLPixelFormat::RG8Unorm, wgpu::TextureFormat::Rg8Unorm),
            (_, true) => (MTLPixelFormat::RG16Unorm, wgpu::TextureFormat::Rg16Unorm),
        };
        let (w, h) = (CVPixelBufferGetWidthOfPlane(&s.buffer, i), CVPixelBufferGetHeightOfPlane(&s.buffer, i));
        let mut out: *mut CVMetalTexture = std::ptr::null_mut();
        // SAFETY: the cache and pixel buffer are valid; the out-pointer receives a retained (+1)
        // texture that views the IOSurface plane `i` (no copy).
        let status = unsafe { CVMetalTextureCache::create_texture_from_image(None, cache, &s.buffer, None, mtl_format, w, h, i, NonNull::from(&mut out)) };
        let cv =
            NonNull::new(out).filter(|_| status == 0).ok_or_else(|| Error::invalid(format!("CVMetalTextureCacheCreateTextureFromImage failed ({status})")))?;
        // SAFETY: created retained (+1).
        let cv = unsafe { CFRetained::from_raw(cv) };
        let raw = CVMetalTextureGetTexture(&cv).ok_or_else(|| Error::invalid("CoreVideo gave no Metal texture"))?;
        let keep = Keep { _texture: cv, _buffer: s.buffer.clone() };
        let (w, h) = (w as u32, h as u32);
        // SAFETY: `raw` is a 2D, single-layer, single-mip texture of `format` and size w x h; the
        // drop callback keeps the CoreVideo objects (and so the IOSurface) alive while wgpu uses it.
        let hal = unsafe {
            wgpu::hal::metal::Device::texture_from_raw(
                raw,
                format,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width: w, height: h, depth: 1 },
                Some(Box::new(move || drop(keep))),
            )
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("vt plane"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: if target { wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT } else { wgpu::TextureUsages::TEXTURE_BINDING },
            view_formats: &[],
        };
        let uses = if target { wgpu::TextureUses::COLOR_TARGET } else { wgpu::TextureUses::RESOURCE };
        // SAFETY: `hal` was created for this device's Metal device and matches `desc`; a target's
        // Metal texture was made with render-target usage (the `targets` cache's attributes).
        Ok(unsafe { device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal, &desc, uses) })
    }
}
