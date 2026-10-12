//! VideoToolbox sessions. Adapted from FilmCraft's `platform` crate (MIT OR Apache-2.0): a session
//! is created from the stream's parameter sets with hardware decoding required, so streams the
//! chip can't take are declined up front. Samples go in as `CMSampleBuffer`s with asynchronous
//! decompression and temporal processing on, so pictures come out in display order.
#![allow(unsafe_code)]

use crate::{HwCodec, HwStream, annexb};
use filmcraft_isobmff as iso;
use ketkino_core::{ColourInfo, ColourRange, Error, FrameData, Packet, PixelFormat, Plane, Planes, Result, Timestamp, VideoFrame};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags, CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, kCMBlockBufferAssureMemoryNowFlag,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferPool, CVPixelBufferUnlockBaseAddress, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord, VTDecompressionSession,
    kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};

const fn fourcc(b: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*b)
}

/// One decoded picture handed over by the callback, still owned by CoreVideo.
struct Picture {
    pts: i64,
    buffer: CFRetained<CVImageBuffer>,
}

// SAFETY: a CVPixelBuffer is reference counted and safe to move between threads; we only read it
// (locked read-only) from the thread that owns the decoder.
unsafe impl Send for Picture {}

enum Output {
    Picture(Picture),
    Failed(String),
}

/// State shared with the output callback (its `decompressionOutputRefCon`).
struct Shared {
    out: Mutex<VecDeque<Output>>,
}

pub struct Session {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    /// Pointed to by the session's callback record: must outlive `session`.
    shared: Box<Shared>,
    stream: HwStream,
    length_size: usize,
    /// Decoded pictures ready to hand out, in display order.
    ready: VecDeque<VideoFrame>,
    /// Decoded pictures waiting for their turn, sorted by pts. VideoToolbox emits in decode order.
    pending: Vec<VideoFrame>,
    /// Presentation times of packets sent whose picture hasn't come back yet.
    in_flight: Vec<i64>,
    /// Latest decode time sent. No later packet can be presented before it (pts >= dts).
    last_dts: i64,
    /// The container gave real decode times (MP4, MOV, TS); without them the reorder depth is guessed.
    real_dts: Option<bool>,
    /// Presentation times of every packet sent, sorted, to measure how far frames jump back.
    sent: Vec<i64>,
    depth: usize,
    fed: u64,
    /// The stream ended: everything pending is due.
    drain: bool,
}

/// Reorder depth assumed until the stream shows a deeper one (H.264/HEVC streams rarely exceed 4).
const MIN_DEPTH: usize = 4;

// SAFETY: a VTDecompressionSession and the CoreMedia objects it uses may be used from any thread;
// the decoder is used by one thread at a time (`&mut self`), and callback state is behind a Mutex.
unsafe impl Send for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is valid until released; invalidating it guarantees no callback runs
        // afterwards, so `shared` can be freed when this function returns.
        unsafe {
            self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}

/// The output callback. Never unwinds: panics are caught and reported as a failed frame.
unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    pts: CMTime,
    _duration: CMTime,
) {
    if refcon.is_null() {
        return;
    }
    // SAFETY: `refcon` is the `Shared` the session was created with; it lives in a `Box` owned by
    // the `Session`, which invalidates the session (no more callbacks) before freeing it.
    let shared = unsafe { &*(refcon as *const Shared) };
    let r = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if status != 0 {
            return Output::Failed(format!("VideoToolbox decode error {status}"));
        }
        let Some(image) = NonNull::new(image) else {
            return Output::Failed("VideoToolbox dropped a picture".into());
        };
        // SAFETY: VideoToolbox passes a valid image buffer for the duration of the callback; taking
        // a retain keeps it alive afterwards.
        let buffer = unsafe { CFRetained::retain(image) };
        Output::Picture(Picture { pts: pts.value, buffer })
    }));
    shared.out.lock().unwrap_or_else(PoisonError::into_inner).push_back(r.unwrap_or_else(|_| Output::Failed("panic in the output callback".into())));
}

pub fn hardware_available(codec: HwCodec) -> bool {
    let t = match codec {
        HwCodec::H264 => fourcc(b"avc1"),
        HwCodec::Hevc => fourcc(b"hvc1"),
    };
    // SAFETY: a pure query with no pointer arguments.
    unsafe { objc2_video_toolbox::VTIsHardwareDecodeSupported(t) }
}

/// The biplanar pixel format to request: 8 or 10 bits, 4:2:0 or 4:2:2, video or full range. Without
/// a request VideoToolbox may pick a packed, bandwidth-optimised layout we can't read.
fn pixel_format(stream: &HwStream) -> Result<u32> {
    let (chroma, depth) = match stream.codec {
        HwCodec::H264 => {
            let c = iso::AvcConfig::parse(&stream.extradata).map_err(|e| Error::invalid(format!("avcC: {e}")))?;
            // High profiles carry chroma_format_idc and the bit depths after the parameter sets.
            match c.ext.as_slice() {
                [c0, d0, d1, ..] => (c0 & 3, 8 + (d0 & 7).max(d1 & 7)),
                _ => (1, 8),
            }
        }
        HwCodec::Hevc => {
            let c = iso::HevcConfig::parse(&stream.extradata).map_err(|e| Error::invalid(format!("hvcC: {e}")))?;
            (c.chroma_format_idc, c.bit_depth_luma.max(c.bit_depth_chroma))
        }
    };
    let full = stream.colour.range == ColourRange::Full;
    Ok(match (chroma, depth, full) {
        (1, 8, false) => fourcc(b"420v"),
        (1, 8, true) => fourcc(b"420f"),
        (1, 10, false) => fourcc(b"x420"),
        (1, 10, true) => fourcc(b"xf20"),
        (2, 8, false) => fourcc(b"422v"),
        (2, 8, true) => fourcc(b"422f"),
        (2, 10, false) => fourcc(b"x422"),
        (2, 10, true) => fourcc(b"xf22"),
        (c, d, _) => return Err(Error::unsupported(format!("hardware decoding of chroma format {c} at {d} bits"))),
    })
}

/// Parameter sets (NAL units without start codes) and the NAL length size from a configuration record.
fn parameter_sets(stream: &HwStream) -> Result<(Vec<Vec<u8>>, usize)> {
    match stream.codec {
        HwCodec::H264 => {
            let c = iso::AvcConfig::parse(&stream.extradata).map_err(|e| Error::invalid(format!("avcC: {e}")))?;
            let sets = c.sps.iter().chain(&c.pps).cloned().collect();
            Ok((sets, c.length_size as usize))
        }
        HwCodec::Hevc => {
            let c = iso::HevcConfig::parse(&stream.extradata).map_err(|e| Error::invalid(format!("hvcC: {e}")))?;
            let sets = c.vps().into_iter().chain(c.sps()).chain(c.pps()).map(<[u8]>::to_vec).collect();
            Ok((sets, c.length_size as usize))
        }
    }
}

fn format_description(codec: HwCodec, sets: &[Vec<u8>], length_size: usize) -> Result<CFRetained<CMFormatDescription>> {
    let mut ptrs: Vec<NonNull<u8>> = Vec::with_capacity(sets.len());
    let mut sizes: Vec<usize> = Vec::with_capacity(sets.len());
    for p in sets {
        ptrs.push(NonNull::new(p.as_ptr() as *mut u8).ok_or_else(|| Error::invalid("empty parameter set"))?);
        sizes.push(p.len());
    }
    let ptr_array = NonNull::new(ptrs.as_mut_ptr()).ok_or_else(|| Error::invalid("no parameter sets"))?;
    let size_array = NonNull::new(sizes.as_mut_ptr()).ok_or_else(|| Error::invalid("no parameter sets"))?;
    let mut out: *const CMFormatDescription = std::ptr::null();
    let ls = length_size as i32;
    // SAFETY: `ptrs` / `sizes` hold `len` valid (pointer, size) pairs into `sets`, which outlive the
    // call; CoreMedia copies the parameter sets.
    let status = unsafe {
        match codec {
            HwCodec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(None, ptrs.len(), ptr_array, size_array, ls, NonNull::from(&mut out)),
            HwCodec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(None, ptrs.len(), ptr_array, size_array, ls, None, NonNull::from(&mut out)),
        }
    };
    let fd = NonNull::new(out as *mut CMFormatDescription)
        .filter(|_| status == 0)
        .ok_or_else(|| Error::unsupported(format!("VideoToolbox rejected the parameter sets ({status})")))?;
    // SAFETY: a "Create" function returns the description retained (+1); `CFRetained` takes it over.
    Ok(unsafe { CFRetained::from_raw(fd) })
}

fn cm_time(v: i64) -> CMTime {
    CMTime { value: v, timescale: 1, flags: CMTimeFlags::Valid, epoch: 0 }
}

fn sample_buffer(sample: &[u8], pts: i64, dts: i64, format: &CMFormatDescription) -> Result<CFRetained<CMSampleBuffer>> {
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    // SAFETY: CoreMedia allocates (AssureMemoryNow) a block of `len` bytes with the default
    // allocator; no external memory is referenced.
    let status = unsafe {
        CMBlockBuffer::create_with_memory_block(
            None,
            std::ptr::null_mut(),
            sample.len(),
            None,
            std::ptr::null(),
            0,
            sample.len(),
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        )
    };
    let block = NonNull::new(block).filter(|_| status == 0).ok_or_else(|| Error::invalid(format!("CMBlockBufferCreateWithMemoryBlock failed ({status})")))?;
    // SAFETY: created retained (+1).
    let block = unsafe { CFRetained::from_raw(block) };
    let src = NonNull::new(sample.as_ptr() as *mut c_void).ok_or_else(|| Error::invalid("empty sample"))?;
    // SAFETY: copies `len` bytes from `sample` into the block, which holds exactly `len` bytes.
    let status = unsafe { CMBlockBuffer::replace_data_bytes(src, &block, 0, sample.len()) };
    if status != 0 {
        return Err(Error::invalid(format!("CMBlockBufferReplaceDataBytes failed ({status})")));
    }
    let timing = CMSampleTimingInfo {
        duration: CMTime { value: 0, timescale: 0, flags: CMTimeFlags(0), epoch: 0 },
        presentationTimeStamp: cm_time(pts),
        decodeTimeStamp: cm_time(dts),
    };
    let size = sample.len();
    let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
    // SAFETY: one sample with one timing entry and one size entry, all pointing at locals that
    // outlive the call; the sample buffer retains the block buffer and format description.
    let status = unsafe { CMSampleBuffer::create_ready(None, Some(&block), Some(format), 1, 1, &timing, 1, &size, NonNull::from(&mut out)) };
    let out = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| Error::invalid(format!("CMSampleBufferCreateReady failed ({status})")))?;
    // SAFETY: created retained (+1).
    Ok(unsafe { CFRetained::from_raw(out) })
}

impl Session {
    pub fn new(stream: &HwStream) -> Result<Session> {
        if !hardware_available(stream.codec) {
            return Err(Error::unsupported("no hardware decoder for this codec"));
        }
        let (sets, length_size) = parameter_sets(stream)?;
        let format = format_description(stream.codec, &sets, length_size)?;
        Self::create(stream, format, length_size)
    }

    fn create(stream: &HwStream, format: CFRetained<CMFormatDescription>, length_size: usize) -> Result<Session> {
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder };
        let spec = CFDictionary::<CFString, CFType>::from_slices(&[key], &[CFBoolean::new(true).as_ref()]);
        let pf = CFNumber::new_i32(pixel_format(stream)? as i32);
        // SAFETY: reading an immutable framework constant.
        let pf_key: &CFString = unsafe { kCVPixelBufferPixelFormatTypeKey };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[pf_key], &[pf.as_ref()]);
        let shared = Box::new(Shared { out: Mutex::new(VecDeque::new()) });
        let record = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(output_callback),
            decompressionOutputRefCon: &*shared as *const Shared as *mut c_void,
        };
        let mut out: *mut VTDecompressionSession = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call (VideoToolbox copies the callback record); the
        // refcon points into `shared`, which the returned `Session` keeps alive until the session is
        // invalidated.
        let status = unsafe { VTDecompressionSession::create(None, &format, Some(spec.as_ref()), Some(attrs.as_ref()), &record, NonNull::from(&mut out)) };
        let session = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| Error::unsupported(format!("VTDecompressionSessionCreate failed ({status})")))?;
        // SAFETY: a created session is returned retained (+1); `CFRetained` takes that reference over.
        let session = unsafe { CFRetained::from_raw(session) };
        Ok(Session {
            session,
            format,
            shared,
            stream: stream.clone(),
            length_size,
            ready: VecDeque::new(),
            pending: Vec::new(),
            in_flight: Vec::new(),
            last_dts: i64::MIN,
            real_dts: None,
            sent: Vec::new(),
            depth: MIN_DEPTH,
            fed: 0,
            drain: false,
        })
    }

    pub fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        match packet {
            Some(p) => {
                let pts = p.pts.or(p.dts).ok_or_else(|| Error::unsupported("hardware decoding needs packet timestamps"))?.value;
                let dts = p.dts.map_or(pts, |d| d.value);
                self.real_dts.get_or_insert(p.dts.is_some());
                self.last_dts = self.last_dts.max(dts);
                let at = self.sent.partition_point(|&x| x <= pts);
                self.depth = self.depth.max(self.sent.len() - at);
                self.sent.insert(at, pts);
                self.in_flight.push(pts);
                if annexb::nal_units(&p.data, self.length_size).is_none() {
                    return Err(Error::unsupported("packet isn't length-prefixed (raw Annex B streams use the software decoder)"));
                }
                let buffer = sample_buffer(&p.data, pts, dts, &self.format)?;
                let mut info = VTDecodeInfoFlags(0);
                // SAFETY: the session and sample buffer are valid (VideoToolbox retains the sample
                // buffer for as long as it needs it); the frame refcon is unused.
                let status =
                    unsafe { self.session.decode_frame(&buffer, VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression, std::ptr::null_mut(), &mut info) };
                if status != 0 {
                    return Err(Error::Invalid(format!("VTDecompressionSessionDecodeFrame failed ({status})")));
                }
                self.fed += 1;
            }
            None => {
                // SAFETY: the session is valid.
                unsafe {
                    self.session.finish_delayed_frames();
                    self.session.wait_for_asynchronous_frames();
                }
                self.drain = true;
            }
        }
        self.collect()
    }

    /// Moves what the callback produced into the reorder buffer and releases what is due.
    fn collect(&mut self) -> Result<()> {
        let outputs = std::mem::take(&mut *self.shared.out.lock().unwrap_or_else(PoisonError::into_inner));
        for o in outputs {
            match o {
                Output::Picture(p) => {
                    if let Some(i) = self.in_flight.iter().position(|&x| x == p.pts) {
                        self.in_flight.swap_remove(i);
                    }
                    let pts = p.pts;
                    let f = make_frame(p, &self.stream)?;
                    let at = self.pending.partition_point(|x| x.pts.map_or(0, |t| t.value) <= pts);
                    self.pending.insert(at, f);
                }
                Output::Failed(e) => return Err(Error::Invalid(e)),
            }
        }
        self.release();
        Ok(())
    }

    fn release(&mut self) {
        let blocked_by = self.in_flight.iter().copied().min();
        while let Some(first) = self.pending.first() {
            let pts = first.pts.map_or(0, |t| t.value);
            let due = self.drain
                || (blocked_by.is_none_or(|m| m > pts) && if self.real_dts == Some(true) { pts <= self.last_dts } else { self.pending.len() > self.depth });
            if !due {
                break;
            }
            self.ready.push_back(self.pending.remove(0));
        }
    }

    pub fn receive(&mut self) -> Result<Option<VideoFrame>> {
        if self.ready.is_empty() {
            self.collect()?;
        }
        Ok(self.ready.pop_front())
    }

    /// A fresh session: no reference pictures survive a seek.
    pub fn reset(&mut self) {
        let fresh = Self::create(&self.stream, self.format.clone(), self.length_size);
        if let Ok(f) = fresh {
            *self = f;
        } else {
            self.ready.clear();
        }
    }
}

/// Unlocks a pixel buffer's base address when dropped.
struct Locked<'a>(&'a CVImageBuffer);

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: `copy_out` locked the buffer with the same flags, and it is still alive (borrowed).
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly) };
    }
}

/// The layout of a decoded buffer: our pixel format and whether it is full range.
fn layout_of(pb: &CVImageBuffer) -> Result<(PixelFormat, bool)> {
    let fmt = CVPixelBufferGetPixelFormatType(pb);
    let l = match &fmt.to_be_bytes() {
        b"420v" => (PixelFormat::Nv12, false),
        b"420f" => (PixelFormat::Nv12, true),
        b"x420" => (PixelFormat::P010, false),
        b"xf20" => (PixelFormat::P010, true),
        b"422v" => (PixelFormat::Nv16, false),
        b"422f" => (PixelFormat::Nv16, true),
        b"x422" => (PixelFormat::P210, false),
        b"xf22" => (PixelFormat::P210, true),
        other => return Err(Error::unsupported(format!("VideoToolbox pixel format {}", String::from_utf8_lossy(other)))),
    };
    if CVPixelBufferGetPlaneCount(pb) != 2 {
        return Err(Error::invalid("decoded picture isn't biplanar"));
    }
    Ok(l)
}

/// A decoded picture left where VideoToolbox put it (an IOSurface-backed `CVPixelBuffer`). The
/// GPU reads it without a copy (see `ketkino_hw::metal`); [`HwSurface::download`] copies it out.
pub struct VtSurface {
    pub(crate) buffer: CFRetained<CVImageBuffer>,
    pub(crate) format: PixelFormat,
    /// The picture size (the buffer may be larger: coded size before cropping).
    pub(crate) width: u32,
    pub(crate) height: u32,
}

// SAFETY: a CVPixelBuffer is reference counted and immutable once decoded; reading it from any
// thread is allowed (CoreVideo locks the base address per call).
unsafe impl Send for VtSurface {}
// SAFETY: as above; `&VtSurface` only allows reads.
unsafe impl Sync for VtSurface {}

impl std::fmt::Debug for VtSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VtSurface({:?} {}x{})", self.format, self.width, self.height)
    }
}

impl VtSurface {
    pub fn format(&self) -> PixelFormat {
        self.format
    }
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

impl ketkino_core::HwSurface for VtSurface {
    fn download(&self) -> Result<Planes> {
        download(&self.buffer, self.format, self.width, self.height)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Copies a locked biplanar buffer's picture area into tightly packed planes.
fn download(pb: &CVImageBuffer, format: PixelFormat, w: u32, h: u32) -> Result<Planes> {
    // SAFETY: `pb` is valid for this call (the caller holds a retain).
    if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) } != 0 {
        return Err(Error::invalid("cannot lock the decoded picture"));
    }
    let lock = Locked(pb);
    let mut planes = Vec::with_capacity(2);
    for i in 0..2usize {
        let (pw, ph) = format.plane_size(i, w, h);
        let row_bytes = pw as usize * format.bytes_per_sample() * format.channels_in_plane(i);
        let base = CVPixelBufferGetBaseAddressOfPlane(pb, i) as *const u8;
        let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, i);
        let rows = CVPixelBufferGetHeightOfPlane(pb, i);
        if base.is_null() || stride < row_bytes || rows < ph as usize {
            return Err(Error::invalid(format!("decoded picture plane {i} is smaller than the picture")));
        }
        // SAFETY: the base address is locked while `lock` lives; CoreVideo maps `stride * rows`
        // bytes from each plane's base address, and the slice is copied before the unlock.
        let data = unsafe { std::slice::from_raw_parts(base, stride * rows) };
        let mut out = Vec::with_capacity(row_bytes * ph as usize);
        for y in 0..ph as usize {
            out.extend_from_slice(&data[y * stride..y * stride + row_bytes]);
        }
        planes.push(Plane { data: out, stride: row_bytes });
    }
    drop(lock);
    Ok(Planes(planes))
}

/// A frame for a decoded picture: a surface, or a CPU copy.
fn make_frame(p: Picture, stream: &HwStream) -> Result<VideoFrame> {
    let (format, full) = layout_of(&p.buffer)?;
    let (bw, bh) = (CVPixelBufferGetWidth(&p.buffer) as u32, CVPixelBufferGetHeight(&p.buffer) as u32);
    let (w, h) = (stream.width.min(bw), stream.height.min(bh));
    let mut colour: ColourInfo = stream.colour;
    if full {
        colour.range = ColourRange::Full;
    } else if colour.range == ColourRange::Unspecified {
        colour.range = ColourRange::Limited;
    }
    let pts = Some(Timestamp::new(p.pts, stream.time_base));
    let data = if stream.surfaces {
        FrameData::Surface(std::sync::Arc::new(VtSurface { buffer: p.buffer, format, width: w, height: h }))
    } else {
        FrameData::Cpu(download(&p.buffer, format, w, h)?)
    };
    Ok(VideoFrame { width: w, height: h, format, colour, pts, duration: None, sar: stream.sar, interlaced: false, top_field_first: false, data })
}

/// IOSurface-backed, Metal-compatible pixel buffers for pictures made on the GPU (scaled, placed)
/// and handed to a VideoToolbox encoder: biplanar `Nv12`, `P010` or `P210`, video range or full.
pub struct SurfacePool {
    pool: CFRetained<CVPixelBufferPool>,
    format: PixelFormat,
    width: u32,
    height: u32,
}

// SAFETY: CVPixelBufferPool is thread safe (Apple: buffers may be created from any thread).
unsafe impl Send for SurfacePool {}
// SAFETY: as above; `&SurfacePool` only creates buffers.
unsafe impl Sync for SurfacePool {}

impl SurfacePool {
    pub fn new(format: PixelFormat, full_range: bool, width: u32, height: u32) -> Result<Self> {
        let code = match (format, full_range) {
            (PixelFormat::Nv12, false) => b"420v",
            (PixelFormat::Nv12, true) => b"420f",
            (PixelFormat::P010, false) => b"x420",
            (PixelFormat::P010, true) => b"xf20",
            (PixelFormat::P210, false) => b"x422",
            (PixelFormat::P210, true) => b"xf22",
            (f, _) => return Err(Error::unsupported(format!("surfaces in {f:?}"))),
        };
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(Error::invalid(format!("a {width}x{height} surface")));
        }
        let (pf, w, h) = (CFNumber::new_i32(fourcc(code) as i32), CFNumber::new_i32(width as i32), CFNumber::new_i32(height as i32));
        let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        // SAFETY: reading immutable framework constants.
        let keys: [&CFString; 5] = unsafe {
            [
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferWidthKey,
                kCVPixelBufferHeightKey,
                kCVPixelBufferIOSurfacePropertiesKey,
                kCVPixelBufferMetalCompatibilityKey,
            ]
        };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&keys, &[pf.as_ref(), w.as_ref(), h.as_ref(), io.as_ref(), CFBoolean::new(true).as_ref()]);
        let mut out: *mut CVPixelBufferPool = std::ptr::null_mut();
        // SAFETY: valid attribute dictionary and out-pointer; the pool is returned retained (+1).
        let status = unsafe { CVPixelBufferPool::create(None, None, Some(attrs.as_opaque()), NonNull::from(&mut out)) };
        let pool = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| Error::invalid(format!("CVPixelBufferPoolCreate failed ({status})")))?;
        // SAFETY: created retained (+1); `CFRetained` takes that reference over.
        Ok(SurfacePool { pool: unsafe { CFRetained::from_raw(pool) }, format, width, height })
    }

    /// A fresh surface (contents undefined) for the GPU to fill.
    pub fn surface(&self) -> Result<VtSurface> {
        let mut raw: *mut CVImageBuffer = std::ptr::null_mut();
        // SAFETY: the pool is valid and `raw` a valid out-pointer.
        let status = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &self.pool, NonNull::from(&mut raw)) };
        let raw = NonNull::new(raw).filter(|_| status == 0).ok_or_else(|| Error::invalid(format!("no pixel buffer from the pool ({status})")))?;
        // SAFETY: returned retained (+1).
        let buffer = unsafe { CFRetained::from_raw(raw) };
        for (key, value) in crate::venc::chroma_left() {
            // SAFETY: the buffer is valid and the value is a chroma location string, as the key documents.
            unsafe { buffer.set_attachment(key, &value, objc2_core_video::CVAttachmentMode::ShouldPropagate) };
        }
        Ok(VtSurface { buffer, format: self.format, width: self.width, height: self.height })
    }
}
