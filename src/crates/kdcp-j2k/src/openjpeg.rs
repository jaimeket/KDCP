//! OpenJPEG backend (vendored OpenJPEG 2.5.3, built and linked statically by `openjpeg-sys`).
//!
//! This is the only `unsafe` code in the crate. Every OpenJPEG object is owned by a small
//! RAII guard so it is freed on every exit path, including errors.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use openjpeg_sys as opj;

use crate::{Chroma, Error, J2kDecoder, J2kEncoder, J2kParams, PlanarImage, Result, Xyz12Image};

/// The OpenJPEG JPEG2000 codec. Stateless and cheap; share one across threads.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenJpeg;

impl J2kEncoder for OpenJpeg {
    fn encode(&self, image: &Xyz12Image, params: &J2kParams) -> Result<Vec<u8>> {
        let (max_w, max_h) = params.profile.max_size();
        let (w, h) = (image.width(), image.height());
        if w > max_w || h > max_h {
            return Err(Error::TooLarge {
                width: w,
                height: h,
                profile: params.profile,
            });
        }
        // SAFETY: all pointers come from OpenJPEG constructors checked for null, are owned by
        // guards for their whole use, and the image buffers are sized from the same w/h.
        unsafe { encode(image, params) }
    }
}

impl J2kDecoder for OpenJpeg {
    fn decode(&self, codestream: &[u8], reduce: u8) -> Result<Xyz12Image> {
        // SAFETY: as for encode; the input slice outlives the stream that reads from it.
        unsafe { decode(codestream, reduce) }
    }
}

// ---------------------------------------------------------------------------------------------
// Encoding

unsafe fn encode(image: &Xyz12Image, params: &J2kParams) -> Result<Vec<u8>> {
    let (w, h) = (image.width(), image.height());

    let mut cp: opj::opj_cparameters_t = unsafe { std::mem::zeroed() };
    unsafe { opj::opj_set_default_encoder_parameters(&mut cp) };
    cp.rsiz = params.profile.rsiz();
    // OpenJPEG's rate control can overshoot its limits by a few bytes (measured: +4 bytes on
    // real footage), so aim slightly below the DCI budget.
    const MARGIN: usize = 1024;
    cp.max_cs_size = (params.max_codestream_bytes() - MARGIN) as i32;
    cp.max_comp_size = (params.max_component_bytes() - MARGIN) as i32;
    cp.tcp_numlayers = 1;
    cp.tcp_rates[0] = 0.0; // rate is driven by max_cs_size
    cp.cp_disto_alloc = 1;
    cp.numresolution = params.profile.decomposition_levels() as i32 + 1;
    cp.cblockw_init = 32;
    cp.cblockh_init = 32;
    cp.prog_order = opj::PROG_ORDER::OPJ_CPRL;
    cp.irreversible = 1;
    cp.tcp_mct = 1; // DCI: the irreversible component transform (ICT) is applied to X'Y'Z'
    cp.tile_size_on = 0;

    let mut comps: [opj::opj_image_cmptparm_t; 3] = unsafe { std::mem::zeroed() };
    for c in &mut comps {
        c.dx = 1;
        c.dy = 1;
        c.w = w;
        c.h = h;
        c.prec = 12;
        c.sgnd = 0;
    }
    let img = ImageGuard(unsafe {
        opj::opj_image_create(
            3,
            comps.as_mut_ptr(),
            opj::COLOR_SPACE::OPJ_CLRSPC_UNSPECIFIED,
        )
    });
    if img.0.is_null() {
        return Err(Error::OpenJpeg("opj_image_create failed".into()));
    }
    unsafe {
        (*img.0).x1 = w;
        (*img.0).y1 = h;
        let comps = std::slice::from_raw_parts_mut((*img.0).comps, 3);
        let n = w as usize * h as usize;
        for (c, comp) in comps.iter_mut().enumerate() {
            let dst = std::slice::from_raw_parts_mut(comp.data, n);
            for (d, px) in dst.iter_mut().zip(image.data().as_chunks::<3>().0.iter()) {
                *d = i32::from(px[c].min(4095));
            }
        }
    }

    // Declared before the codec so it outlives it (locals drop in reverse order).
    let mut messages = Messages::default();
    let codec = CodecGuard(unsafe { opj::opj_create_compress(opj::CODEC_FORMAT::OPJ_CODEC_J2K) });
    if codec.0.is_null() {
        return Err(Error::OpenJpeg("opj_create_compress failed".into()));
    }
    unsafe { messages.attach(codec.0) };
    if unsafe { opj::opj_setup_encoder(codec.0, &mut cp, img.0) } == 0 {
        return Err(messages.error("opj_setup_encoder"));
    }

    let mut sink = Box::new(Sink::default());
    let stream = StreamGuard(unsafe { opj::opj_stream_create(1 << 20, 0) });
    if stream.0.is_null() {
        return Err(Error::OpenJpeg("opj_stream_create failed".into()));
    }
    unsafe {
        opj::opj_stream_set_user_data(stream.0, (&mut *sink as *mut Sink).cast(), None);
        opj::opj_stream_set_write_function(stream.0, Some(sink_write));
        opj::opj_stream_set_skip_function(stream.0, Some(sink_skip));
        opj::opj_stream_set_seek_function(stream.0, Some(sink_seek));
    }

    let ok = unsafe {
        opj::opj_start_compress(codec.0, img.0, stream.0) != 0
            && opj::opj_encode(codec.0, stream.0) != 0
            && opj::opj_end_compress(codec.0, stream.0) != 0
    };
    // The stream must be destroyed (flushing it) before the sink is read.
    drop(stream);
    if !ok {
        return Err(messages.error("encode"));
    }
    Ok(sink.buf)
}

/// In-memory, seekable output for OpenJPEG.
#[derive(Default)]
struct Sink {
    buf: Vec<u8>,
    pos: usize,
}

unsafe extern "C" fn sink_write(data: *mut c_void, n: usize, user: *mut c_void) -> usize {
    let sink = unsafe { &mut *user.cast::<Sink>() };
    let src = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), n) };
    let end = sink.pos + n;
    if sink.buf.len() < end {
        sink.buf.resize(end, 0);
    }
    sink.buf[sink.pos..end].copy_from_slice(src);
    sink.pos = end;
    n
}

unsafe extern "C" fn sink_skip(n: i64, user: *mut c_void) -> i64 {
    let sink = unsafe { &mut *user.cast::<Sink>() };
    let Some(pos) = sink.pos.checked_add_signed(n as isize) else {
        return -1;
    };
    sink.pos = pos;
    if sink.buf.len() < pos {
        sink.buf.resize(pos, 0);
    }
    n
}

unsafe extern "C" fn sink_seek(n: i64, user: *mut c_void) -> i32 {
    let sink = unsafe { &mut *user.cast::<Sink>() };
    let Ok(pos) = usize::try_from(n) else {
        return 0;
    };
    sink.pos = pos;
    if sink.buf.len() < pos {
        sink.buf.resize(pos, 0);
    }
    1
}

// ---------------------------------------------------------------------------------------------
// Decoding

/// Decodes to OpenJPEG's own image: three components, each with data.
unsafe fn decode_image(codestream: &[u8], reduce: u8) -> Result<ImageGuard> {
    let mut messages = Messages::default();
    let codec = CodecGuard(unsafe { opj::opj_create_decompress(opj::CODEC_FORMAT::OPJ_CODEC_J2K) });
    if codec.0.is_null() {
        return Err(Error::OpenJpeg("opj_create_decompress failed".into()));
    }
    unsafe { messages.attach(codec.0) };
    let mut dp: opj::opj_dparameters_t = unsafe { std::mem::zeroed() };
    unsafe { opj::opj_set_default_decoder_parameters(&mut dp) };
    dp.cp_reduce = reduce as u32;
    if unsafe { opj::opj_setup_decoder(codec.0, &mut dp) } == 0 {
        return Err(messages.error("opj_setup_decoder"));
    }

    let mut source = Box::new(Source {
        data: codestream,
        pos: 0,
    });
    let stream = StreamGuard(unsafe { opj::opj_stream_create(1 << 20, 1) });
    if stream.0.is_null() {
        return Err(Error::OpenJpeg("opj_stream_create failed".into()));
    }
    unsafe {
        opj::opj_stream_set_user_data(stream.0, (&mut *source as *mut Source).cast(), None);
        opj::opj_stream_set_user_data_length(stream.0, codestream.len() as u64);
        opj::opj_stream_set_read_function(stream.0, Some(source_read));
        opj::opj_stream_set_skip_function(stream.0, Some(source_skip));
        opj::opj_stream_set_seek_function(stream.0, Some(source_seek));
    }

    let mut raw: *mut opj::opj_image_t = ptr::null_mut();
    let header_ok = unsafe { opj::opj_read_header(stream.0, codec.0, &mut raw) } != 0;
    let img = ImageGuard(raw);
    if !header_ok || img.0.is_null() {
        return Err(messages.error("opj_read_header"));
    }
    let ok = unsafe {
        opj::opj_decode(codec.0, stream.0, img.0) != 0
            && opj::opj_end_decompress(codec.0, stream.0) != 0
    };
    if !ok {
        return Err(messages.error("opj_decode"));
    }

    unsafe {
        if (*img.0).numcomps != 3 {
            return Err(Error::BadCodestream(format!(
                "{} components, expected 3",
                (*img.0).numcomps
            )));
        }
        let comps = std::slice::from_raw_parts((*img.0).comps, 3);
        if comps.iter().any(|c| c.data.is_null()) {
            return Err(Error::BadCodestream("a component has no data".into()));
        }
    }
    Ok(img)
}

unsafe fn decode(codestream: &[u8], reduce: u8) -> Result<Xyz12Image> {
    let img = unsafe { decode_image(codestream, reduce)? };
    // SAFETY: `decode_image` checked for three components with data, `w × h` samples each.
    unsafe {
        let comps = std::slice::from_raw_parts((*img.0).comps, 3);
        let (w, h) = (comps[0].w, comps[0].h);
        if comps.iter().any(|c| c.w != w || c.h != h) {
            return Err(Error::BadCodestream("components differ in size".into()));
        }
        let n = w as usize * h as usize;
        let planes = [0, 1, 2].map(|c| std::slice::from_raw_parts(comps[c].data, n));
        let mut out = Xyz12Image::new(w, h);
        for (i, px) in out.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
            for c in 0..3 {
                px[c] = planes[c][i].clamp(0, 4095) as u16;
            }
        }
        Ok(out)
    }
}

impl OpenJpeg {
    /// Decodes a master: any bit depth up to 16, 4:4:4 or 4:2:2, samples as they are.
    pub fn decode_planar(&self, codestream: &[u8]) -> Result<PlanarImage> {
        // SAFETY: as for `decode`.
        unsafe {
            let img = decode_image(codestream, 0)?;
            let comps = std::slice::from_raw_parts((*img.0).comps, 3);
            let (w, h, depth) = (comps[0].w, comps[0].h, comps[0].prec);
            let chroma = match (comps[1].dx, comps[1].dy) {
                (1, 1) => Chroma::Full,
                (2, 1) => Chroma::Half,
                (x, y) => {
                    return Err(Error::BadCodestream(format!(
                        "sub-sampling {x}×{y} isn't supported"
                    )));
                }
            };
            let mut out = PlanarImage {
                width: w,
                height: h,
                depth: depth as u8,
                chroma,
                planes: Default::default(),
            };
            let max = (1i32 << depth.min(16)) - 1;
            for (c, comp) in comps.iter().enumerate() {
                if comp.w != out.plane_width(c) || comp.h != h || comp.prec != depth || depth > 16 {
                    return Err(Error::BadCodestream("components don't match".into()));
                }
                let n = comp.w as usize * comp.h as usize;
                out.planes[c] = std::slice::from_raw_parts(comp.data, n)
                    .iter()
                    .map(|v| (*v).clamp(0, max) as u16)
                    .collect();
            }
            Ok(out)
        }
    }
}

struct Source<'a> {
    data: &'a [u8],
    pos: usize,
}

unsafe extern "C" fn source_read(buf: *mut c_void, n: usize, user: *mut c_void) -> usize {
    let src = unsafe { &mut *user.cast::<Source>() };
    let left = src.data.len() - src.pos;
    if left == 0 {
        return usize::MAX; // OpenJPEG's end-of-stream marker, (OPJ_SIZE_T)-1
    }
    let n = n.min(left);
    let dst = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), n) };
    dst.copy_from_slice(&src.data[src.pos..src.pos + n]);
    src.pos += n;
    n
}

unsafe extern "C" fn source_skip(n: i64, user: *mut c_void) -> i64 {
    let src = unsafe { &mut *user.cast::<Source>() };
    let target = (src.pos as i64 + n).clamp(0, src.data.len() as i64);
    let moved = target - src.pos as i64;
    src.pos = target as usize;
    moved
}

unsafe extern "C" fn source_seek(n: i64, user: *mut c_void) -> i32 {
    let src = unsafe { &mut *user.cast::<Source>() };
    match usize::try_from(n) {
        Ok(pos) if pos <= src.data.len() => {
            src.pos = pos;
            1
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------------------------
// Ownership guards and messages

struct ImageGuard(*mut opj::opj_image_t);
impl Drop for ImageGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { opj::opj_image_destroy(self.0) };
        }
    }
}

struct CodecGuard(*mut opj::opj_codec_t);
impl Drop for CodecGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { opj::opj_destroy_codec(self.0) };
        }
    }
}

struct StreamGuard(*mut opj::opj_stream_t);
impl Drop for StreamGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { opj::opj_stream_destroy(self.0) };
        }
    }
}

/// Collects OpenJPEG error messages so failures report something useful.
#[derive(Default)]
struct Messages(Vec<String>);

impl Messages {
    /// `self` must stay at the same address and outlive the codec: callers declare it before
    /// the codec guard on the same stack frame.
    unsafe fn attach(&mut self, codec: *mut opj::opj_codec_t) {
        unsafe {
            opj::opj_set_error_handler(codec, Some(collect_message), (self as *mut Self).cast());
        }
    }

    fn error(&self, stage: &str) -> Error {
        let detail = if self.0.is_empty() {
            "no details".to_string()
        } else {
            self.0.join("; ")
        };
        Error::OpenJpeg(format!("{stage} failed: {detail}"))
    }
}

unsafe extern "C" fn collect_message(msg: *const c_char, user: *mut c_void) {
    if msg.is_null() || user.is_null() {
        return;
    }
    let text = unsafe { CStr::from_ptr(msg) }
        .to_string_lossy()
        .trim()
        .to_string();
    unsafe { &mut *user.cast::<Messages>() }.0.push(text);
}
