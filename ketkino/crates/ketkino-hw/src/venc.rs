//! VideoToolbox encoding: H.264 and HEVC on the media engine (8 and 10 bit, 4:2:0, with B-frames
//! and HDR static metadata), and Apple ProRes 422 (Proxy, LT, 422, HQ) through Apple's own encoder,
//! which uses the ProRes engine on chips that have one and Apple's accelerated encoder elsewhere. Adapted from the FilmCraft platform crate's session handling; this module is
//! FFI: every `unsafe` block has a `// SAFETY:` comment, no panic unwinds into VideoToolbox (the
//! output callback runs under `catch_unwind`), and every failure is an `Error` the caller answers
//! by using a software encoder (or reporting it).
//!
//! H.264 and HEVC sessions are created with a hardware encoder *required*. Pictures go in as NV12 /
//! P010 (ProRes: 4:2:2 10-bit biplanar) pixel buffers filled from planar CPU frames, or as the
//! decoder's own `CVPixelBuffer` when the frame is a [`VtSurface`](crate::VtSurface) of the right
//! size (no copy: VideoToolbox converts the layout itself), tagged with the stream's colour
//! (primaries, transfer, matrix) and, for HDR, the mastering display and content light level
//! attachments VideoToolbox turns into SEI messages and `mdcv` / `clli` data. The output callback
//! (on a VideoToolbox thread) copies each compressed frame into a queue that
//! [`VtEncoder::encode`] and [`VtEncoder::flush`] drain. Compressed frames come out in decode
//! order with their own decode times when B-frames are on.

#![allow(unsafe_code)]

use std::ffi::{c_int, c_void};
use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};

use ketkino_core::{ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, Error, FrameData, PixelFormat, Result, TransferFunction, VideoFrame};
use objc2_core_foundation::{CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMTimeFlags, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVAttachmentMode, CVImageBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidth, CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferPool, CVPixelBufferUnlockBaseAddress, kCVImageBufferChromaLocation_Left, kCVImageBufferChromaLocationBottomFieldKey,
    kCVImageBufferChromaLocationTopFieldKey, kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferColorPrimaries_ITU_R_2020,
    kCVImageBufferColorPrimaries_P3_D65, kCVImageBufferColorPrimaries_SMPTE_C, kCVImageBufferColorPrimariesKey, kCVImageBufferContentLightLevelInfoKey,
    kCVImageBufferMasteringDisplayColorVolumeKey, kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_2100_HLG,
    kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ, kCVImageBufferTransferFunction_sRGB, kCVImageBufferTransferFunctionKey,
    kCVImageBufferYCbCrMatrix_ITU_R_601_4, kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVImageBufferYCbCrMatrix_ITU_R_2020, kCVImageBufferYCbCrMatrixKey,
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionCopyProperty, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AllowOpenGOP, kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ColorPrimaries,
    kVTCompressionPropertyKey_ConstantBitRate, kVTCompressionPropertyKey_DataRateLimits, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_HDRMetadataInsertionMode, kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_Quality, kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_TransferFunction,
    kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, kVTCompressionPropertyKey_YCbCrMatrix, kVTHDRMetadataInsertionMode_Auto,
    kVTProfileLevel_H264_Baseline_AutoLevel, kVTProfileLevel_H264_High_AutoLevel, kVTProfileLevel_H264_Main_AutoLevel, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTProfileLevel_HEVC_Main10_AutoLevel, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};

use crate::HwCodec;

/// Largest compressed frame accepted from the callback (a sanity cap on a size we do not control).
const MAX_FRAME_BYTES: usize = 256 << 20;
/// Largest picture the hardware encoder is asked for.
const MAX_SIDE: u32 = 8192;
const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
const P010_VIDEO: u32 = u32::from_be_bytes(*b"x420");
const P210_VIDEO: u32 = u32::from_be_bytes(*b"x422");

/// What a compression session makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtCodec {
    H264,
    Hevc,
    /// Apple ProRes 422, by its codec type (`apco`, `apcs`, `apcn` or `apch`).
    ProRes([u8; 4]),
}

impl VtCodec {
    /// The ProRes 422 flavour for a profile name (`proxy`, `lt`, `standard`, `hq`).
    pub fn prores(profile: &str) -> Option<VtCodec> {
        Some(VtCodec::ProRes(match profile {
            "proxy" => *b"apco",
            "lt" => *b"apcs",
            "standard" => *b"apcn",
            "hq" => *b"apch",
            _ => return None,
        }))
    }

    fn codec_type(self) -> u32 {
        match self {
            VtCodec::H264 => kCMVideoCodecType_H264,
            VtCodec::Hevc => kCMVideoCodecType_HEVC,
            VtCodec::ProRes(f) => u32::from_be_bytes(f),
        }
    }

    fn is_prores(self) -> bool {
        matches!(self, VtCodec::ProRes(_))
    }
}

/// How the bitrate is controlled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HwRate {
    /// Constant quality, 0.0 (worst) to 1.0 (best).
    Quality(f32),
    Cbr {
        kbps: u32,
    },
    /// Average bitrate with a peak over one second.
    Vbr {
        target_kbps: u32,
        max_kbps: u32,
    },
}

/// What to encode and how.
#[derive(Clone, Debug)]
pub struct VtEncodeConfig {
    pub codec: VtCodec,
    pub width: u32,
    pub height: u32,
    /// Frame rate as `num / den`; packet times are in units of `1 / num` seconds.
    pub frame_rate: (u32, u32),
    /// Frames between keyframes.
    pub gop: u32,
    /// 8 or 10. 10 bit needs HEVC (H.264 stays 8 bit here); ProRes is always 10.
    pub bit_depth: u8,
    pub bframes: bool,
    /// H.264: `baseline`, `main` or `high` (default).
    pub profile: Option<String>,
    pub rate: HwRate,
    /// Written into the stream's VUI and, with the HDR metadata, the pixel buffers.
    pub colour: ColourInfo,
}

/// One compressed frame in decoding order, which is presentation order (times in the config's timescale).
#[derive(Clone, Debug)]
pub struct EncodedPacket {
    /// Length-prefixed NAL units (4-byte lengths, as in an `avcC` / `hvcC` MP4 sample).
    pub data: Vec<u8>,
    pub key: bool,
    pub pts: i64,
    pub dts: i64,
}

/// The parameter sets of the stream (NAL units without length prefix), for the `avcC` / `hvcC` box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamSets {
    /// HEVC only.
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    /// HEVC only: the `hvcC` record (HEVCDecoderConfigurationRecord) VideoToolbox wrote for the stream.
    pub hvcc: Option<Vec<u8>>,
}

/// One output-callback result.
enum Output {
    Packet(EncodedPacket),
    Failed(String),
}

/// State shared with the output callback (its `outputCallbackRefCon`). Boxed by the encoder and
/// kept alive until the session is invalidated.
struct Shared {
    codec: VtCodec,
    timescale: i64,
    out: Mutex<Vec<Output>>,
    params: Mutex<Option<ParamSets>>,
}

impl Shared {
    fn push(&self, o: Output) {
        self.out.lock().unwrap_or_else(PoisonError::into_inner).push(o);
    }
}

/// A compression session with its callback state. Dropping it completes the pending frames and
/// invalidates the session before the callback state is freed.
struct Session {
    session: CFRetained<VTCompressionSession>,
    /// Pointed to by the session's callback: must outlive `session`.
    shared: Box<Shared>,
}

// SAFETY: a VTCompressionSession and the CoreMedia / CoreVideo objects it uses may be used from
// any thread (Apple: "thread safe"); the encoder owning a `Session` is used by one thread at a time
// (`&mut self`), and the callback state is behind `Mutex`es.
unsafe impl Send for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is valid until released. Completing the frames lets any callback in
        // flight finish; invalidating guarantees none runs afterwards, so `shared` can be freed
        // when this function returns.
        unsafe {
            let _ = self.session.complete_frames(invalid_time());
            self.session.invalidate();
        }
    }
}

/// `kCMTimeInvalid`: "all pending frames" for `complete_frames`.
fn invalid_time() -> CMTime {
    CMTime { value: 0, timescale: 0, flags: CMTimeFlags(0), epoch: 0 }
}

fn cm_time(value: i64, timescale: u32) -> CMTime {
    CMTime { value, timescale: timescale.min(i32::MAX as u32) as i32, flags: CMTimeFlags::Valid, epoch: 0 }
}

/// `t` in units of `1 / timescale` s, rounded to nearest; None for an invalid or non-numeric time.
fn ticks(t: CMTime, timescale: i64) -> Option<i64> {
    let (value, scale, flags) = (t.value, t.timescale, t.flags);
    if !flags.contains(CMTimeFlags::Valid) || flags.contains(CMTimeFlags::PositiveInfinity) || flags.contains(CMTimeFlags::NegativeInfinity) || scale <= 0 {
        return None;
    }
    let (num, den) = (i128::from(value) * i128::from(timescale), i128::from(scale));
    i64::try_from((2 * num + den).div_euclid(2 * den)).ok()
}

/// Whether length-prefixed NAL units hold a random access point: an IDR slice (nal_unit_type 5) in
/// H.264; a BLA, IDR or CRA slice (types 16 to 21) in HEVC.
fn is_sync(data: &[u8], codec: HwCodec) -> Result<bool, String> {
    let mut pos = 0usize;
    let mut key = false;
    while pos < data.len() {
        let len_bytes = data.get(pos..pos + 4).ok_or("truncated NAL length")?;
        let len = u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        pos += 4;
        let end = pos.checked_add(len).filter(|e| *e <= data.len()).ok_or("NAL unit longer than the frame")?;
        let header = *data.get(pos).ok_or("empty NAL unit")?;
        key |= match codec {
            HwCodec::H264 => header & 0x1f == 5,
            HwCodec::Hevc => (16..=21).contains(&((header >> 1) & 0x3f)),
        };
        pos = end;
    }
    Ok(key)
}

/// The `hvcC` record VideoToolbox wrote among the sample description extension atoms of an HEVC
/// format description (the container's own codec configuration, exactly as QuickTime writes it).
fn hvcc_record(format: &CMFormatDescription) -> Option<Vec<u8>> {
    // SAFETY: `format` is valid; the key is an immutable framework constant; the result is a
    // retained property list (or none).
    let atoms = unsafe { format.extension(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms) }?;
    let atoms = atoms.downcast::<CFDictionary>().ok()?;
    // SAFETY: CoreMedia documents this extension as a dictionary from four-character-code strings
    // to property lists; every CoreFoundation object is a `CFType`.
    let atoms: &CFDictionary<CFString, CFType> = unsafe { atoms.cast_unchecked() };
    let data = atoms.get(&CFString::from_str("hvcC"))?.downcast::<CFData>().ok()?;
    let bytes = data.to_vec();
    (!bytes.is_empty() && bytes.len() <= 65_535).then_some(bytes)
}
/// The parameter sets of the first compressed frame's format description: SPS / PPS for H.264,
/// VPS / SPS / PPS and the `hvcC` record for HEVC.
fn read_param_sets(sample: &CMSampleBuffer, codec: HwCodec) -> Result<ParamSets, String> {
    // SAFETY: `sample` is a valid sample buffer for the duration of the callback.
    let format = unsafe { sample.format_description() }.ok_or("compressed frame without a format description")?;
    let (mut vps, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
    let (mut index, mut count) = (0usize, 1usize);
    while index < count && index < 16 {
        let (mut ptr, mut size, mut total, mut nal_len): (*const u8, usize, usize, c_int) = (std::ptr::null(), 0, 0, 0);
        // SAFETY: the out-pointers are valid for the call; the returned pointer is only read
        // while `format` (retained above) is alive.
        let status = unsafe {
            match codec {
                HwCodec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&format, index, &mut ptr, &mut size, &mut total, &mut nal_len),
                HwCodec::Hevc => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(&format, index, &mut ptr, &mut size, &mut total, &mut nal_len),
            }
        };
        if status != 0 {
            return Err(format!("cannot read the {codec:?} parameter sets ({status})"));
        }
        if nal_len != 4 {
            return Err(format!("unexpected NAL length size {nal_len}"));
        }
        count = total;
        if ptr.is_null() || size == 0 || size > 65_535 {
            return Err("empty or oversized parameter set".into());
        }
        // SAFETY: VideoToolbox returned `size` readable bytes at `ptr`, owned by `format`.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
        match (codec, bytes.first()) {
            (HwCodec::H264, Some(b)) => match b & 0x1f {
                7 => sps.push(bytes),
                8 => pps.push(bytes),
                _ => {}
            },
            (HwCodec::Hevc, Some(b)) => match (b >> 1) & 0x3f {
                32 => vps.push(bytes),
                33 => sps.push(bytes),
                34 => pps.push(bytes),
                _ => {}
            },
            _ => {}
        }
        index += 1;
    }
    let complete = !sps.is_empty() && !pps.is_empty() && (codec == HwCodec::H264 || !vps.is_empty());
    if !complete {
        return Err("the format description lacks parameter sets".into());
    }
    let hvcc = if codec == HwCodec::Hevc { hvcc_record(&format) } else { None };
    Ok(ParamSets { vps, sps, pps, hvcc })
}

/// One compressed frame: its bytes, key flag and timestamps (and, once, the parameter sets).
fn read_packet(sample: &CMSampleBuffer, shared: &Shared) -> Result<EncodedPacket, String> {
    // SAFETY: `sample` is a valid sample buffer for the duration of the callback.
    let block = unsafe { sample.data_buffer() }.ok_or("compressed frame without data")?;
    // SAFETY: `block` is a valid block buffer (retained above).
    let len = unsafe { block.data_length() };
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(format!("compressed frame of {len} bytes"));
    }
    let mut data = vec![0u8; len];
    let dest = NonNull::new(data.as_mut_ptr().cast::<c_void>()).ok_or("empty frame buffer")?;
    // SAFETY: `dest` points to `len` writable bytes, the buffer's own length.
    let status = unsafe { block.copy_data_bytes(0, len, dest) };
    if status != 0 {
        return Err(format!("cannot copy a compressed frame ({status})"));
    }
    // SAFETY: valid sample buffer, see above.
    let (pts, dts) = unsafe { (sample.presentation_time_stamp(), sample.decode_time_stamp()) };
    let pts = ticks(pts, shared.timescale).ok_or("compressed frame without a presentation time")?;
    let dts = ticks(dts, shared.timescale).unwrap_or(pts);
    let codec = match shared.codec {
        VtCodec::H264 => HwCodec::H264,
        VtCodec::Hevc => HwCodec::Hevc,
        // every ProRes frame is intra, with no parameter sets
        VtCodec::ProRes(_) => return Ok(EncodedPacket { data, key: true, pts, dts }),
    };
    let key = is_sync(&data, codec)?;
    {
        let mut params = shared.params.lock().unwrap_or_else(PoisonError::into_inner);
        if params.is_none() {
            *params = Some(read_param_sets(sample, codec)?);
        }
    }
    Ok(EncodedPacket { data, key, pts, dts })
}
/// The output callback. Never unwinds: panics are caught and reported as a failed frame.
unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    if refcon.is_null() {
        return;
    }
    // SAFETY: `refcon` is the `Shared` the session was created with; it lives in a `Box` owned by
    // the `Session`, which invalidates the session (no more callbacks) before freeing it.
    let shared = unsafe { &*(refcon as *const Shared) };
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if status != 0 {
            return Output::Failed(format!("VideoToolbox encode error {status}"));
        }
        if flags.contains(VTEncodeInfoFlags::FrameDropped) {
            return Output::Failed("VideoToolbox dropped a frame".into());
        }
        let Some(sample) = NonNull::new(sample) else {
            return Output::Failed("VideoToolbox returned no data for a frame".into());
        };
        // SAFETY: VideoToolbox passes a valid sample buffer that stays alive for the duration of
        // the callback; we only borrow it here.
        let sample = unsafe { sample.as_ref() };
        match read_packet(sample, shared) {
            Ok(p) => Output::Packet(p),
            Err(e) => Output::Failed(e),
        }
    }));
    shared.push(result.unwrap_or_else(|_| Output::Failed("panic while reading a compressed frame".into())));
}

/// Unlocks a pixel buffer's base address when dropped.
struct Locked<'a>(&'a CVImageBuffer);

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: `fill` locked the buffer with the same flags, and it is still alive (borrowed).
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags(0)) };
    }
}
/// One writable plane of a locked pixel buffer.
fn plane_mut<'l>(pb: &CVImageBuffer, _lock: &'l mut Locked<'_>, i: usize) -> Result<(&'l mut [u8], usize, usize, usize), String> {
    let base = CVPixelBufferGetBaseAddressOfPlane(pb, i) as *mut u8;
    let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, i);
    let (width, height) = (CVPixelBufferGetWidthOfPlane(pb, i), CVPixelBufferGetHeightOfPlane(pb, i));
    if base.is_null() || stride == 0 || height == 0 {
        return Err(format!("plane {i} of the input buffer is not mapped"));
    }
    let len = stride.checked_mul(height).ok_or("plane size overflows")?;
    // SAFETY: the buffer's base address is locked for writing while `_lock` lives and the returned
    // slice borrows it ('l); CoreVideo maps `bytes_per_row * height` bytes from each plane's base.
    let data = unsafe { std::slice::from_raw_parts_mut(base, len) };
    Ok((data, stride, width, height))
}
fn set_bool(session: &VTCompressionSession, key: &CFString, on: bool) -> i32 {
    set_value(session, key, CFBoolean::new(on).as_ref())
}

fn set_value(session: &VTCompressionSession, key: &CFString, value: &CFType) -> i32 {
    // SAFETY: the session is valid, `key` is a framework constant and `value` a live CF object.
    unsafe { VTSessionSetProperty(session.as_ref(), key, Some(value)) }
}

/// Fail with the property's name when VideoToolbox refuses it.
fn require(status: i32, what: &str) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("VideoToolbox refused {what} ({status})")) }
}

fn cv_err(what: &str, status: i32) -> Error {
    Error::unsupported(format!("VideoToolbox: {what} ({status})"))
}

/// A compression session with its callback state and the attributes of its input buffers.
pub struct VtEncoder {
    session: Session,
    config: VtEncodeConfig,
    pool: Option<CFRetained<CVPixelBufferPool>>,
    attrs: CFRetained<CFDictionary<CFString, CFType>>,
    pixel_format: u32,
    colour_tags: Vec<(&'static CFString, CFRetained<CFType>)>,
    submitted: u64,
}

// SAFETY: the session and its callback state are `Send` (see `Session`); the attribute dictionary
// and the colour tags are never mutated after creation and CoreFoundation dictionaries, strings,
// data and CoreVideo pixel buffer pools are thread-safe; the encoder is used by one thread at a
// time (`&mut self`).
unsafe impl Send for VtEncoder {}

impl VtEncoder {
    /// Creates the session, or says (as `Unsupported`) why hardware encoding is not used.
    pub fn new(config: VtEncodeConfig) -> Result<VtEncoder> {
        let (w, h) = (config.width, config.height);
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            return Err(Error::unsupported(format!("hardware encode of {w}x{h}")));
        }
        let (num, den) = config.frame_rate;
        if num == 0 || den == 0 || num > i32::MAX as u32 {
            return Err(Error::invalid("invalid frame rate"));
        }
        let bad_depth = match config.codec {
            VtCodec::H264 => config.bit_depth != 8,
            VtCodec::Hevc => !matches!(config.bit_depth, 8 | 10),
            VtCodec::ProRes(_) => config.bit_depth != 10,
        };
        if bad_depth {
            return Err(Error::unsupported(format!("{:?} at {} bits", config.codec, config.bit_depth)));
        }
        let codec = config.codec;
        let shared = Box::new(Shared { codec, timescale: i64::from(num), out: Mutex::new(Vec::new()), params: Mutex::new(None) });
        let pixel_format = match (codec, config.bit_depth) {
            (VtCodec::ProRes(_), _) => P210_VIDEO,
            (_, 10) => P010_VIDEO,
            _ => NV12_VIDEO,
        };

        // H.264 and HEVC must run on the media engine. ProRes takes Apple's encoder wherever it
        // runs: the ProRes engine on chips that have one, Apple's accelerated encoder elsewhere.
        // SAFETY: reading immutable framework constants.
        let require_key: &CFString = unsafe { kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder };
        let spec = CFDictionary::<CFString, CFType>::from_slices(&[require_key], &[CFBoolean::new(!codec.is_prores()).as_ref()]);
        let (pf, cw, ch) = (CFNumber::new_i32(pixel_format as i32), CFNumber::new_i32(w as i32), CFNumber::new_i32(h as i32));
        let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        // SAFETY: reading immutable framework constants.
        let (pf_key, w_key, h_key, io_key): (&CFString, &CFString, &CFString, &CFString) =
            unsafe { (kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey) };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[pf_key, w_key, h_key, io_key], &[pf.as_ref(), cw.as_ref(), ch.as_ref(), io.as_ref()]);

        let mut out: *mut VTCompressionSession = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call (VideoToolbox copies what it keeps); the
        // callback's refcon points into `shared`, which the returned `Session` keeps alive until
        // the session is invalidated.
        let status = unsafe {
            VTCompressionSession::create(
                None,
                w as i32,
                h as i32,
                codec.codec_type(),
                Some(spec.as_ref()),
                Some(attrs.as_ref()),
                None,
                Some(output_callback),
                &*shared as *const Shared as *mut c_void,
                NonNull::from(&mut out),
            )
        };
        let session = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| cv_err("no encoder for this configuration", status))?;
        // SAFETY: a created session is returned retained (+1); `CFRetained` takes that reference over.
        let session = Session { session: unsafe { CFRetained::from_raw(session) }, shared };
        let colour_tags = Self::configure(&session.session, &config).map_err(Error::unsupported)?;
        // SAFETY: the session is valid. Preparing allocates the encoder's resources now, so a
        // configuration the hardware cannot take fails here and not on the first frame.
        require(unsafe { session.session.prepare_to_encode_frames() }, "to prepare the encoder").map_err(Error::unsupported)?;
        // SAFETY: the session is valid; the pool (if any) is returned retained.
        let pool = unsafe { session.session.pixel_buffer_pool() };
        Ok(VtEncoder { session, config, pool, attrs, pixel_format, colour_tags, submitted: 0 })
    }

    fn configure(session: &VTCompressionSession, c: &VtEncodeConfig) -> std::result::Result<Vec<(&'static CFString, CFRetained<CFType>)>, String> {
        if c.codec.is_prores() {
            // ProRes has a fixed rate per flavour, no reordering and no GOP: only the colour tags.
            // SAFETY: reading an immutable framework constant.
            let _ = set_bool(session, unsafe { kVTCompressionPropertyKey_RealTime }, false);
            return Ok(Self::colour_tags(session, c));
        }
        // SAFETY: reading immutable framework constants.
        let (profile_key, profile) = unsafe {
            (
                kVTCompressionPropertyKey_ProfileLevel,
                match (c.codec, c.profile.as_deref(), c.bit_depth) {
                    (VtCodec::H264, Some("baseline"), _) => kVTProfileLevel_H264_Baseline_AutoLevel,
                    (VtCodec::H264, Some("main"), _) => kVTProfileLevel_H264_Main_AutoLevel,
                    (VtCodec::H264, Some("high") | None, _) => kVTProfileLevel_H264_High_AutoLevel,
                    (VtCodec::H264, Some(p), _) => return Err(format!("unknown H.264 profile {p}")),
                    (_, _, 10) => kVTProfileLevel_HEVC_Main10_AutoLevel,
                    (_, _, _) => kVTProfileLevel_HEVC_Main_AutoLevel,
                },
            )
        };
        require(set_value(session, profile_key, profile.as_ref()), "the profile")?;
        // SAFETY: reading immutable framework constants.
        let (realtime, reorder, open_gop) =
            unsafe { (kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AllowOpenGOP) };
        require(set_bool(session, realtime, false), "offline encoding")?;
        require(set_bool(session, reorder, c.bframes), "frame reordering")?;
        // closed GOPs: every keyframe is an IDR picture, so every sync sample is a clean seek point
        let _ = set_bool(session, open_gop, false);
        if c.gop > 0 {
            // SAFETY: reading an immutable framework constant.
            let key = unsafe { kVTCompressionPropertyKey_MaxKeyFrameInterval };
            require(set_value(session, key, CFNumber::new_i32(c.gop.min(i32::MAX as u32) as i32).as_ref()), "the keyframe interval")?;
        }
        // SAFETY: reading an immutable framework constant.
        let fps_key = unsafe { kVTCompressionPropertyKey_ExpectedFrameRate };
        let fps = f64::from(c.frame_rate.0) / f64::from(c.frame_rate.1);
        let _ = set_value(session, fps_key, CFNumber::new_f64(fps).as_ref());

        // SAFETY: reading immutable framework constants.
        let (avg_key, limits_key, cbr_key, quality_key) = unsafe {
            (
                kVTCompressionPropertyKey_AverageBitRate,
                kVTCompressionPropertyKey_DataRateLimits,
                kVTCompressionPropertyKey_ConstantBitRate,
                kVTCompressionPropertyKey_Quality,
            )
        };
        let bps = |kbps: u32| i32::try_from(u64::from(kbps).saturating_mul(1000)).unwrap_or(i32::MAX);
        match c.rate {
            HwRate::Quality(q) => {
                require(set_value(session, quality_key, CFNumber::new_f64(f64::from(q.clamp(0.0, 1.0))).as_ref()), "constant quality")?;
            }
            HwRate::Cbr { kbps } => {
                // true constant bitrate where the OS offers it (macOS 13+); otherwise an average
                // with a one-second ceiling at the same rate
                if set_value(session, cbr_key, CFNumber::new_i32(bps(kbps)).as_ref()) != 0 {
                    require(set_value(session, avg_key, CFNumber::new_i32(bps(kbps)).as_ref()), "the bitrate")?;
                    let limits = CFArray::<CFType>::from_objects(&[CFNumber::new_i32(bps(kbps) / 8).as_ref(), CFNumber::new_f64(1.0).as_ref()]);
                    let _ = set_value(session, limits_key, limits.as_ref());
                }
            }
            HwRate::Vbr { target_kbps, max_kbps } => {
                require(set_value(session, avg_key, CFNumber::new_i32(bps(target_kbps)).as_ref()), "the bitrate")?;
                let limits =
                    CFArray::<CFType>::from_objects(&[CFNumber::new_i32(bps(max_kbps.max(target_kbps)) / 8).as_ref(), CFNumber::new_f64(1.0).as_ref()]);
                let _ = set_value(session, limits_key, limits.as_ref());
            }
        }
        Ok(Self::colour_tags(session, c))
    }

    /// Sets the stream's colour on the session (written to the VUI or the ProRes frame header)
    /// and returns the same tags for every input buffer, with the HDR static metadata if any.
    fn colour_tags(session: &VTCompressionSession, c: &VtEncodeConfig) -> Vec<(&'static CFString, CFRetained<CFType>)> {
        let mut tags: Vec<(&'static CFString, CFRetained<CFType>)> = Vec::new();
        // SAFETY: reading immutable framework constants.
        let (pk, tk, mk, pbk, tbk, mbk) = unsafe {
            (
                kVTCompressionPropertyKey_ColorPrimaries,
                kVTCompressionPropertyKey_TransferFunction,
                kVTCompressionPropertyKey_YCbCrMatrix,
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferYCbCrMatrixKey,
            )
        };
        let (p, t, m) = cv_colour(&c.colour);
        for (session_key, buffer_key, value) in [(pk, pbk, p), (tk, tbk, t), (mk, mbk, m)] {
            if let Some(v) = value {
                let _ = set_value(session, session_key, v.as_ref());
                tags.push((buffer_key, AsRef::<CFType>::as_ref(&*v).retain()));
            }
        }
        // Ketkino's chroma is co-sited with the left luma sample (as in H.264 and ProRes).
        // Untagged buffers get resampled by VideoToolbox, which moved chroma by a quarter sample.
        tags.extend(chroma_left());
        if let Some(m) = c.colour.mastering {
            // ISO 14496-12 `mdcv` payload: G, B, R, white point (x, y, 0.00002), max and min luminance (0.0001 cd/m²)
            let mut b = Vec::with_capacity(24);
            for v in [
                m.primaries[0][0],
                m.primaries[0][1],
                m.primaries[1][0],
                m.primaries[1][1],
                m.primaries[2][0],
                m.primaries[2][1],
                m.white_point[0],
                m.white_point[1],
            ] {
                b.extend_from_slice(&v.to_be_bytes());
            }
            b.extend_from_slice(&m.max_luminance.to_be_bytes());
            b.extend_from_slice(&m.min_luminance.to_be_bytes());
            // SAFETY: reading an immutable framework constant.
            tags.push((unsafe { kCVImageBufferMasteringDisplayColorVolumeKey }, AsRef::<CFType>::as_ref(&*CFData::from_bytes(&b)).retain()));
        }
        if let Some((cll, fall)) = c.colour.max_cll {
            let mut b = Vec::with_capacity(4);
            b.extend_from_slice(&cll.to_be_bytes());
            b.extend_from_slice(&fall.to_be_bytes());
            // SAFETY: reading an immutable framework constant.
            tags.push((unsafe { kCVImageBufferContentLightLevelInfoKey }, AsRef::<CFType>::as_ref(&*CFData::from_bytes(&b)).retain()));
        }
        if c.colour.mastering.is_some() || c.colour.max_cll.is_some() {
            // SAFETY: reading immutable framework constants.
            let (k, v): (&CFString, &CFString) = unsafe { (kVTCompressionPropertyKey_HDRMetadataInsertionMode, kVTHDRMetadataInsertionMode_Auto) };
            let _ = set_value(session, k, v.as_ref());
        }
        tags
    }

    /// Whether VideoToolbox says this session runs on a hardware encoder (the session requires
    /// one, so a requirement dropped by accident could never turn into a silent software encode).
    pub fn uses_hardware(&self) -> bool {
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder };
        let mut value: *mut CFType = std::ptr::null_mut();
        // SAFETY: the session is valid and `value` is a valid out-pointer for the CFTypeRef the
        // property is copied to (returned retained, +1); it stays null when the call fails.
        let status = unsafe { VTSessionCopyProperty(self.session.session.as_ref(), key, None, (&raw mut value).cast()) };
        let Some(value) = NonNull::new(value).filter(|_| status == 0) else { return false };
        // SAFETY: a copied property is returned retained (+1); `CFRetained` takes that reference over.
        let value = unsafe { CFRetained::from_raw(value) };
        value.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool)
    }

    pub fn config(&self) -> &VtEncodeConfig {
        &self.config
    }

    /// The stream's parameter sets, known once the first compressed frame came out.
    pub fn parameter_sets(&self) -> Option<ParamSets> {
        self.session.shared.params.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The `avcC` / `hvcC` record for the container, known with the parameter sets.
    pub fn extradata(&self) -> Option<Vec<u8>> {
        let p = self.parameter_sets()?;
        match self.config.codec {
            VtCodec::H264 => Some(filmcraft_isobmff::AvcConfig::new(p.sps, p.pps, 4).to_bytes()),
            VtCodec::Hevc => p.hvcc,
            VtCodec::ProRes(_) => None,
        }
    }

    fn new_buffer(&self) -> Result<CFRetained<CVImageBuffer>> {
        let mut raw: *mut CVImageBuffer = std::ptr::null_mut();
        let status = match &self.pool {
            // SAFETY: the pool is valid and `raw` is a valid out-pointer.
            Some(pool) => unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut raw)) },
            // SAFETY: `attrs` is a valid dictionary of CF types and `raw` a valid out-pointer.
            None => unsafe {
                CVPixelBufferCreate(
                    None,
                    self.config.width as usize,
                    self.config.height as usize,
                    self.pixel_format,
                    Some(self.attrs.as_ref()),
                    NonNull::from(&mut raw),
                )
            },
        };
        let raw = NonNull::new(raw).filter(|_| status == 0).ok_or_else(|| Error::Invalid(format!("cannot allocate an input buffer ({status})")))?;
        // SAFETY: both creation functions return the buffer retained (+1).
        let buffer = unsafe { CFRetained::from_raw(raw) };
        for (key, value) in &self.colour_tags {
            // SAFETY: the buffer is valid and each value is a CF object of the type its key documents.
            unsafe { buffer.set_attachment(key, value, CVAttachmentMode::ShouldPropagate) };
        }
        Ok(buffer)
    }

    /// The planar CPU format [`encode`](Self::encode) takes: `Yuv420p8`, `Yuv420p10` (10-bit
    /// HEVC) or `Yuv422p10` (ProRes).
    pub fn input_format(&self) -> PixelFormat {
        match (self.config.codec, self.config.bit_depth) {
            (VtCodec::ProRes(_), _) => PixelFormat::Yuv422p10,
            (_, 10) => PixelFormat::Yuv420p10,
            _ => PixelFormat::Yuv420p8,
        }
    }

    /// Whether `frame` is a VideoToolbox surface this session can take as it is: a decoded
    /// picture whose buffer is exactly the encoded size (VideoToolbox converts its layout, bit
    /// depth and subsampling itself, on the media engine or GPU, with no CPU copy).
    pub fn takes_surface(&self, frame: &VideoFrame) -> bool {
        self.surface_buffer(frame).is_some()
    }

    fn surface_buffer<'f>(&self, frame: &'f VideoFrame) -> Option<&'f CVImageBuffer> {
        let FrameData::Surface(s) = &frame.data else { return None };
        let s = s.as_any().downcast_ref::<crate::VtSurface>()?;
        let size = (CVPixelBufferGetWidth(&s.buffer), CVPixelBufferGetHeight(&s.buffer));
        (size == (self.config.width as usize, self.config.height as usize) && s.size() == (self.config.width, self.config.height)).then_some(&*s.buffer)
    }

    /// Submits the next picture (CPU planes in [`input_format`](Self::input_format), or a surface
    /// [`takes_surface`](Self::takes_surface) accepts) and returns the compressed frames that came
    /// out meanwhile. Pictures must come in presentation order at the configured rate.
    pub fn encode(&mut self, frame: &VideoFrame) -> Result<Vec<EncodedPacket>> {
        let filled;
        let buffer: &CVImageBuffer = match self.surface_buffer(frame) {
            Some(b) => b,
            None => {
                let want = self.input_format();
                if frame.format != want || (frame.width, frame.height) != (self.config.width, self.config.height) {
                    return Err(Error::invalid(format!("the encoder takes {want:?} {}x{}", self.config.width, self.config.height)));
                }
                let FrameData::Cpu(planes) = &frame.data else { return Err(Error::invalid("the encoder needs a CPU frame")) };
                filled = self.new_buffer()?;
                fill(&filled, frame.width as usize, frame.height as usize, want, planes).map_err(Error::Invalid)?;
                &filled
            }
        };
        let (num, den) = self.config.frame_rate;
        let value = i64::try_from(self.submitted).ok().and_then(|i| i.checked_mul(i64::from(den))).ok_or_else(|| Error::invalid("frame index out of range"))?;
        let (pts, duration) = (cm_time(value, num), cm_time(i64::from(den), num));
        // SAFETY: the session and buffer are valid (VideoToolbox retains the buffer as long as it
        // needs it); no frame properties, refcon or info-flags out-pointer.
        let status = unsafe { self.session.session.encode_frame(buffer, pts, duration, None, std::ptr::null_mut(), std::ptr::null_mut()) };
        if status != 0 {
            return Err(Error::Invalid(format!("VTCompressionSessionEncodeFrame failed ({status})")));
        }
        self.submitted += 1;
        if self.submitted == 1 {
            // the first compressed frame carries the parameter sets the container needs
            // SAFETY: the session is valid.
            require(unsafe { self.session.session.complete_frames(pts) }, "to finish the first frame").map_err(Error::Invalid)?;
        }
        self.drain()
    }

    /// Finishes every pending frame and returns them.
    pub fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        // SAFETY: the session is valid; an invalid time means "all pending frames".
        require(unsafe { self.session.session.complete_frames(invalid_time()) }, "to finish the pending frames").map_err(Error::Invalid)?;
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<EncodedPacket>> {
        let outputs = std::mem::take(&mut *self.session.shared.out.lock().unwrap_or_else(PoisonError::into_inner));
        let mut packets = Vec::with_capacity(outputs.len());
        for o in outputs {
            match o {
                Output::Packet(p) => packets.push(p),
                Output::Failed(why) => return Err(Error::Invalid(why)),
            }
        }
        Ok(packets)
    }
}

type Tag = Option<CFRetained<CFString>>;

/// The attachments saying chroma is co-sited with the left luma sample, in both fields.
pub(crate) fn chroma_left() -> [(&'static CFString, CFRetained<CFType>); 2] {
    // SAFETY: reading immutable framework constants.
    let (top, bottom, left): (&'static CFString, &'static CFString, &CFString) =
        unsafe { (kCVImageBufferChromaLocationTopFieldKey, kCVImageBufferChromaLocationBottomFieldKey, kCVImageBufferChromaLocation_Left) };
    let value = || AsRef::<CFType>::as_ref(left).retain();
    [(top, value()), (bottom, value())]
}

/// The CoreVideo colour constants for a stream's colour description (None: leave untagged).
fn cv_colour(c: &ColourInfo) -> (Tag, Tag, Tag) {
    // SAFETY: reading immutable framework constants (retained here for the tags' lifetime).
    unsafe {
        let p = match c.primaries {
            ColourPrimaries::Bt709 => Some(kCVImageBufferColorPrimaries_ITU_R_709_2),
            ColourPrimaries::Bt2020 => Some(kCVImageBufferColorPrimaries_ITU_R_2020),
            ColourPrimaries::Smpte170m => Some(kCVImageBufferColorPrimaries_SMPTE_C),
            ColourPrimaries::DisplayP3 => Some(kCVImageBufferColorPrimaries_P3_D65),
            _ => None,
        };
        let t = match c.transfer {
            TransferFunction::Bt709 => Some(kCVImageBufferTransferFunction_ITU_R_709_2),
            TransferFunction::Srgb => Some(kCVImageBufferTransferFunction_sRGB),
            TransferFunction::Pq => Some(kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ),
            TransferFunction::Hlg => Some(kCVImageBufferTransferFunction_ITU_R_2100_HLG),
            _ => None,
        };
        let m = match c.matrix {
            ColourMatrix::Bt709 => Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2),
            ColourMatrix::Bt601 => Some(kCVImageBufferYCbCrMatrix_ITU_R_601_4),
            ColourMatrix::Bt2020Ncl => Some(kCVImageBufferYCbCrMatrix_ITU_R_2020),
            _ => None,
        };
        let _ = ColourRange::Limited;
        (p.map(Type::retain), t.map(Type::retain), m.map(Type::retain))
    }
}

/// Copies planar Y / U / V (8 bit, or 10 bit in the low bits of little-endian u16; 4:2:0, or 4:2:2
/// for `Yuv422p10`) into an NV12 / P010 / P210 buffer (10-bit samples go in the high bits).
fn fill(pb: &CVImageBuffer, w: usize, h: usize, format: PixelFormat, planes: &ketkino_core::Planes) -> std::result::Result<(), String> {
    let ten = format.bit_depth() > 8;
    let cw = w.div_ceil(2);
    let ch = if format == PixelFormat::Yuv422p10 { h } else { h.div_ceil(2) };
    let bytes = if ten { 2 } else { 1 };
    let [py, pu, pv] = planes.0.as_slice() else { return Err("the encoder needs three planes".into()) };
    if py.stride < w * bytes || pu.stride < cw * bytes || pv.stride < cw * bytes || py.data.len() < py.stride * (h - 1) + w * bytes {
        return Err("the Y'CbCr planes are smaller than the picture".into());
    }
    // SAFETY: `pb` is a valid pixel buffer (the caller holds it retained).
    if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags(0)) } != 0 {
        return Err("cannot lock the input buffer".into());
    }
    let mut lock = Locked(pb);
    let (luma, ls, lw, lh) = plane_mut(pb, &mut lock, 0)?;
    if lw < w || lh < h || ls < w * bytes {
        return Err("the input buffer's luma plane is smaller than the picture".into());
    }
    for (y, row) in luma.chunks_mut(ls).take(h).enumerate() {
        let src = &py.data[y * py.stride..];
        if ten {
            for (d, s) in row[..w * 2].as_chunks_mut::<2>().0.iter_mut().zip(src.as_chunks::<2>().0) {
                *d = (u16::from_le_bytes(*s) << 6).to_le_bytes();
            }
        } else {
            row[..w].copy_from_slice(&src[..w]);
        }
    }
    let (chroma, cs, cpw, cph) = plane_mut(pb, &mut lock, 1)?;
    if cpw < cw || cph < ch || cs < cw * 2 * bytes {
        return Err("the input buffer's chroma plane is smaller than the picture".into());
    }
    for (y, row) in chroma.chunks_mut(cs).take(ch).enumerate() {
        let (us, vs) = (&pu.data[y * pu.stride..], &pv.data[y * pv.stride..]);
        if ten {
            for ((d, u), v) in row[..cw * 4].as_chunks_mut::<4>().0.iter_mut().zip(us.as_chunks::<2>().0).zip(vs.as_chunks::<2>().0) {
                let (u, v) = ((u16::from_le_bytes(*u) << 6).to_le_bytes(), (u16::from_le_bytes(*v) << 6).to_le_bytes());
                *d = [u[0], u[1], v[0], v[1]];
            }
        } else {
            for ((d, &u), &v) in row[..cw * 2].as_chunks_mut::<2>().0.iter_mut().zip(&us[..cw]).zip(&vs[..cw]) {
                *d = [u, v];
            }
        }
    }
    drop(lock);
    Ok(())
}
