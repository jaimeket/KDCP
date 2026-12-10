//! Audio decoding through AudioToolbox's `AudioConverter` (macOS): AAC (LC, HE-AAC v1/v2),
//! ALAC and E-AC-3, with Apple holding the codec licences. Packets go in one at a time; interleaved
//! `f32` comes out, reordered to Ketkino's channel order (the WAVE_FORMAT_EXTENSIBLE speaker order,
//! as in FFmpeg) together with the speaker mask of that order.

use ketkino_core::Result;

/// The compressed formats this path decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtFormat {
    /// MPEG-4 AAC; the cookie is an `esds` ES_Descriptor carrying the AudioSpecificConfig.
    Aac,
    /// Apple Lossless; the cookie is the `alac` configuration (the `ALACSpecificConfig`).
    Alac,
    /// AC-3; no cookie needed.
    Ac3,
    /// E-AC-3; whole sync frames (independent plus dependent substreams) per packet.
    Eac3,
}

/// What the decoder needs to know about a stream.
#[derive(Clone, Debug)]
pub struct AtAudioConfig {
    pub format: AtFormat,
    /// The magic cookie (see [`AtFormat`]); may be empty for AC-3 / E-AC-3.
    pub cookie: Vec<u8>,
    /// The container's sample rate and channel count, used when the cookie doesn't say.
    pub sample_rate: u32,
    pub channels: u32,
}

/// What came out of the decoder: interleaved `f32` in Ketkino's channel order.
#[derive(Clone, Debug, Default)]
pub struct AtAudio {
    pub samples: Vec<f32>,
    /// Sample frames (per channel).
    pub frames: usize,
}

/// An AudioToolbox audio decoder. Everywhere but macOS, [`AtAudioDecoder::new`] says it isn't
/// available.
pub struct AtAudioDecoder {
    #[cfg(target_os = "macos")]
    inner: mac::Converter,
}

impl AtAudioDecoder {
    pub fn new(config: &AtAudioConfig) -> Result<Self> {
        #[cfg(target_os = "macos")]
        {
            Ok(AtAudioDecoder { inner: mac::Converter::new(config)? })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = config;
            Err(ketkino_core::Error::unsupported("AudioToolbox is only available on macOS"))
        }
    }

    /// The output sample rate (for HE-AAC, the SBR rate: twice the core's).
    pub fn sample_rate(&self) -> u32 {
        #[cfg(target_os = "macos")]
        {
            self.inner.rate
        }
        #[cfg(not(target_os = "macos"))]
        0
    }

    pub fn channels(&self) -> u32 {
        #[cfg(target_os = "macos")]
        {
            self.inner.channels
        }
        #[cfg(not(target_os = "macos"))]
        0
    }

    /// The speakers of the output channels (WAVE_FORMAT_EXTENSIBLE bits), when AudioToolbox
    /// reports a layout whose speakers all have a bit.
    pub fn channel_mask(&self) -> Option<u32> {
        #[cfg(target_os = "macos")]
        {
            self.inner.mask
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Decodes one packet (`None` drains what the codec holds back).
    pub fn decode(&mut self, packet: Option<&[u8]>) -> Result<AtAudio> {
        #[cfg(target_os = "macos")]
        {
            self.inner.decode(packet)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = packet;
            Err(ketkino_core::Error::unsupported("AudioToolbox is only available on macOS"))
        }
    }

    /// Forgets the codec's state (after a seek).
    pub fn reset(&mut self) {
        #[cfg(target_os = "macos")]
        self.inner.reset();
    }
}

/// How the AAC encoder spends bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtRate {
    /// True VBR at this quality, 0–127 (Apple's scale).
    Quality(u32),
    /// Constant bit rate, bit/s.
    Constant(u32),
    /// Variable around this average, bit/s.
    Average(u32),
}

#[derive(Clone, Debug)]
pub struct AtAacEncodeConfig {
    pub sample_rate: u32,
    /// Input channels, in Ketkino's order (mono, stereo, 5.1 or 7.1 as `L R C LFE Lb Rb Ls Rs`).
    pub channels: u32,
    pub rate: AtRate,
}

/// CoreAudio labels for Ketkino's channel order with this many channels (`None`: no layout to
/// set, as for mono and stereo, or a count with no standard order).
fn input_labels(channels: u32) -> Option<Vec<u32>> {
    match channels {
        3 => Some(vec![1, 2, 3]),
        4 => Some(vec![1, 2, 5, 6]),
        5 => Some(vec![1, 2, 3, 5, 6]),
        6 => Some(vec![1, 2, 3, 4, 5, 6]),
        8 => Some(vec![1, 2, 3, 4, 33, 34, 5, 6]),
        _ => None,
    }
}

/// AAC-LC encoding through AudioToolbox: interleaved `f32` in, access units out. The first
/// [`priming`](Self::priming) samples of the output are encoder delay; a container's edit list
/// should start after them.
pub struct AtAacEncoder {
    #[cfg(target_os = "macos")]
    inner: mac::Encoder,
}

impl AtAacEncoder {
    pub fn new(config: &AtAacEncodeConfig) -> Result<Self> {
        #[cfg(target_os = "macos")]
        {
            Ok(AtAacEncoder { inner: mac::Encoder::new(config)? })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = config;
            Err(ketkino_core::Error::unsupported("AudioToolbox is only available on macOS"))
        }
    }

    /// Encoder delay in samples (2112 for Apple's AAC-LC).
    pub fn priming(&self) -> u32 {
        #[cfg(target_os = "macos")]
        {
            self.inner.priming
        }
        #[cfg(not(target_os = "macos"))]
        0
    }

    /// The AudioSpecificConfig, taken from the encoder's `esds` cookie.
    pub fn audio_specific_config(&self) -> Vec<u8> {
        #[cfg(target_os = "macos")]
        {
            esds_asc(&self.inner.cookie).unwrap_or_default()
        }
        #[cfg(not(target_os = "macos"))]
        Vec::new()
    }

    /// Feeds interleaved samples; returns the access units now complete.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<Vec<u8>>> {
        #[cfg(target_os = "macos")]
        {
            self.inner.encode(pcm)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = pcm;
            Ok(Vec::new())
        }
    }

    /// Ends the stream: the rest of the access units.
    pub fn finish(&mut self) -> Result<Vec<Vec<u8>>> {
        #[cfg(target_os = "macos")]
        {
            self.inner.finish()
        }
        #[cfg(not(target_os = "macos"))]
        Ok(Vec::new())
    }
}

/// The DecoderSpecificInfo (AudioSpecificConfig) inside an `esds` ES_Descriptor, or the bytes as
/// they are when they don't start with one (some cookies are the bare config).
pub fn esds_asc(cookie: &[u8]) -> Option<Vec<u8>> {
    fn read(d: &[u8], at: &mut usize) -> Option<(u8, usize)> {
        let tag = *d.get(*at)?;
        *at += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let b = *d.get(*at)?;
            *at += 1;
            len = (len << 7) | (b & 0x7f) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        Some((tag, len))
    }
    // Some cookies come wrapped in a full `esds` box (size, type, version/flags).
    let mut d = cookie;
    if d.len() > 12 && &d[4..8] == b"esds" {
        d = &d[12..];
    }
    if d.first() != Some(&0x03) {
        return (!d.is_empty()).then(|| d.to_vec());
    }
    let mut at = 0;
    let (_, _) = read(d, &mut at)?;
    let flags = *d.get(at + 2)?;
    at += 3;
    if flags & 0x80 != 0 {
        at += 2;
    }
    if flags & 0x40 != 0 {
        at += 1 + *d.get(at)? as usize;
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    let (tag, _) = read(d, &mut at)?;
    if tag != 0x04 {
        return None;
    }
    at += 13;
    let (tag, len) = read(d, &mut at)?;
    (tag == 0x05).then(|| d.get(at..at + len).map(<[u8]>::to_vec)).flatten()
}

/// CoreAudio channel labels to speaker bits (WAVE_FORMAT_EXTENSIBLE). Labels 5/6 ("surround") are
/// the back pair unless the layout also has rear surrounds (33/34), in which case they are the
/// sides. `None` for a label with no bit.
pub fn speaker_bits(labels: &[u32]) -> Vec<Option<u32>> {
    let rears = labels.iter().any(|&l| l == 33 || l == 34);
    labels
        .iter()
        .map(|&l| match l {
            1 => Some(0),
            2 => Some(1),
            3 => Some(2),
            4 => Some(3),
            5 if rears => Some(9),
            6 if rears => Some(10),
            5 | 33 => Some(4),
            6 | 34 => Some(5),
            7 => Some(6),
            8 => Some(7),
            9 => Some(8),
            10 => Some(9),
            11 => Some(10),
            12 => Some(11),
            13 => Some(12),
            14 => Some(13),
            15 => Some(14),
            16 => Some(15),
            17 => Some(16),
            18 => Some(17),
            42 => Some(0), // mono
            _ => None,
        })
        .collect()
}

/// The output order for channels with these bits: by speaker bit (FFmpeg's order), channels with
/// no bit after, as they came. Returns the source index for each output channel and the mask
/// (`None` if some channel has no bit or two share one).
pub fn order_by_bits(bits: &[Option<u32>]) -> (Vec<usize>, Option<u32>) {
    let mut idx: Vec<usize> = (0..bits.len()).collect();
    idx.sort_by_key(|&i| (bits[i].is_none(), bits[i].unwrap_or(0), i));
    let mut mask = 0u32;
    let mut ok = true;
    for b in bits {
        match b {
            Some(b) if mask & (1 << b) == 0 => mask |= 1 << b,
            _ => ok = false,
        }
    }
    (idx, ok.then_some(mask))
}

/// Wraps an AudioSpecificConfig in the MPEG-4 Systems `ES_Descriptor` AudioToolbox takes as an AAC
/// magic cookie (ISO/IEC 14496-1 §7.2.6.5: ES_Descriptor > DecoderConfigDescriptor >
/// DecoderSpecificInfo, then an SLConfigDescriptor).
pub fn aac_esds(asc: &[u8]) -> Vec<u8> {
    fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
        let n = body.len() as u32;
        let mut v = vec![tag, 0x80 | (n >> 21) as u8 & 0x7f, 0x80 | (n >> 14) as u8 & 0x7f, 0x80 | (n >> 7) as u8 & 0x7f, n as u8 & 0x7f];
        v.extend_from_slice(body);
        v
    }
    let dsi = descriptor(0x05, asc);
    // objectTypeIndication 0x40 (MPEG-4 Audio), streamType 5 (audio) << 2 | upstream 0 | reserved 1.
    let mut dcd = vec![0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    dcd.extend_from_slice(&dsi);
    let mut es = vec![0, 0, 0]; // ES_ID 0, no flags
    es.extend_from_slice(&descriptor(0x04, &dcd));
    es.extend_from_slice(&descriptor(0x06, &[0x02]));
    descriptor(0x03, &es)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use super::{AtAudio, AtAudioConfig, AtFormat, order_by_bits, speaker_bits};
    use core::ffi::c_void;
    use core::ptr::NonNull;
    use ketkino_core::{Error, Result};
    use objc2_audio_toolbox::{
        AudioConverterDispose, AudioConverterFillComplexBuffer, AudioConverterGetProperty, AudioConverterGetPropertyInfo, AudioConverterNew, AudioConverterRef,
        AudioConverterReset, AudioConverterSetProperty, AudioFormatGetProperty, AudioFormatGetPropertyInfo, kAudioCodecBitRateControlMode_Constant,
        kAudioCodecBitRateControlMode_Variable, kAudioCodecBitRateControlMode_VariableConstrained, kAudioCodecPropertyBitRateControlMode,
        kAudioCodecPropertySoundQualityForVBR, kAudioConverterCodecQuality, kAudioConverterCompressionMagicCookie, kAudioConverterDecompressionMagicCookie,
        kAudioConverterEncodeBitRate, kAudioConverterInputChannelLayout, kAudioConverterOutputChannelLayout, kAudioConverterPrimeInfo,
        kAudioConverterPropertyMaximumOutputPacketSize, kAudioConverterQuality_Max, kAudioFormatProperty_ChannelLayoutForTag, kAudioFormatProperty_FormatInfo,
        kAudioFormatProperty_FormatList,
    };
    use objc2_core_audio_types::{
        AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioStreamPacketDescription, kAudioFormatAC3, kAudioFormatAppleLossless,
        kAudioFormatEnhancedAC3, kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC,
    };

    /// Our input callback's "nothing more until the next packet" status ('ktmo').
    const NEED_MORE: i32 = 0x6b74_6d6f;
    /// `AudioFormatListItem`: an ASBD (40 bytes) and a channel layout tag.
    const LIST_ITEM: usize = 44;
    /// `kAudioCodecPropertyDynamicRangeControlMode` ('mdrc') and its "none" value.
    const DRC_MODE: u32 = 0x6d64_7263;

    fn fourcc(s: i32) -> String {
        let b = s.to_be_bytes();
        if b.iter().all(|c| c.is_ascii_graphic()) { format!("'{}'", String::from_utf8_lossy(&b)) } else { s.to_string() }
    }

    fn check(what: &str, status: i32) -> Result<()> {
        if status == 0 { Ok(()) } else { Err(Error::unsupported(format!("AudioToolbox: {what} failed ({})", fourcc(status)))) }
    }

    /// The packet the input callback hands over next. Boxed, so its address is stable while the
    /// converter holds it as user data.
    struct Feed {
        data: Vec<u8>,
        desc: AudioStreamPacketDescription,
        pending: bool,
        /// Draining: report end of stream instead of "need more".
        eof: bool,
        channels: u32,
    }

    pub(super) struct Converter {
        conv: AudioConverterRef,
        feed: Box<Feed>,
        pub(super) rate: u32,
        pub(super) channels: u32,
        pub(super) mask: Option<u32>,
        /// Source channel for each output channel.
        order: Vec<usize>,
        /// Room in one output call, in sample frames.
        chunk: usize,
    }

    // SAFETY: an AudioConverter has no thread affinity; `Converter` owns it exclusively and only
    // touches it through `&mut self`.
    unsafe impl Send for Converter {}

    unsafe extern "C-unwind" fn input(
        _conv: AudioConverterRef,
        io_packets: NonNull<u32>,
        io_data: NonNull<AudioBufferList>,
        out_desc: *mut *mut AudioStreamPacketDescription,
        user: *mut c_void,
    ) -> i32 {
        // SAFETY: `user` is the `Feed` box passed to AudioConverterFillComplexBuffer by
        // `Converter::fill`, which holds `&mut self` (so nothing else touches the feed) for the
        // whole call, during which AudioToolbox calls back synchronously on the same thread.
        let feed = unsafe { &mut *(user as *mut Feed) };
        // SAFETY: AudioToolbox passes valid, writable pointers for the packet count and buffer
        // list (a list with room for at least one buffer, which is all a packetized format needs).
        unsafe {
            if !feed.pending {
                *io_packets.as_ptr() = 0;
                return if feed.eof { 0 } else { NEED_MORE };
            }
            feed.pending = false;
            let list = io_data.as_ptr();
            (*list).mNumberBuffers = 1;
            (*list).mBuffers[0] = AudioBuffer { mNumberChannels: feed.channels, mDataByteSize: feed.data.len() as u32, mData: feed.data.as_mut_ptr().cast() };
            *io_packets.as_ptr() = 1;
            if !out_desc.is_null() {
                feed.desc = AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: feed.data.len() as u32 };
                *out_desc = &mut feed.desc;
            }
        }
        0
    }

    /// Fills `asbd` from the cookie: the highest layer AudioToolbox can decode (HE-AAC v2 over
    /// HE-AAC over AAC-LC) from the format list, else the plain format info.
    fn source_format(config: &AtAudioConfig, asbd: &mut AudioStreamBasicDescription) -> Result<()> {
        if config.cookie.is_empty() {
            return Ok(());
        }
        let cookie = config.cookie.as_ptr().cast::<c_void>();
        let cookie_len = config.cookie.len() as u32;
        if config.format == AtFormat::Aac {
            let info = FormatInfo { asbd: *asbd, cookie, cookie_len };
            let spec = (&info as *const FormatInfo).cast::<c_void>();
            let spec_len = size_of::<FormatInfo>() as u32;
            let mut size = 0u32;
            // SAFETY: the specifier is an `AudioFormatInfo` whose cookie pointer is valid for
            // `cookie_len` bytes while `config` lives; `size` is a valid out pointer.
            let st = unsafe { AudioFormatGetPropertyInfo(kAudioFormatProperty_FormatList, spec_len, spec, NonNull::from(&mut size)) };
            if st == 0 && size as usize >= LIST_ITEM {
                let mut buf = vec![0u8; size as usize];
                // SAFETY: as above; `buf` has the `size` writable bytes AudioToolbox asked for.
                let st = unsafe { AudioFormatGetProperty(kAudioFormatProperty_FormatList, spec_len, spec, &mut size, buf.as_mut_ptr().cast()) };
                if st == 0 && size as usize >= LIST_ITEM {
                    // SAFETY: the first item starts with an AudioStreamBasicDescription (40 bytes,
                    // in bounds); the read is unaligned-safe.
                    *asbd = unsafe { buf.as_ptr().cast::<AudioStreamBasicDescription>().read_unaligned() };
                    return Ok(());
                }
            }
        }
        let mut size = size_of::<AudioStreamBasicDescription>() as u32;
        // SAFETY: the specifier is the cookie; `asbd` is a valid ASBD of `size` bytes.
        let st = unsafe {
            AudioFormatGetProperty(kAudioFormatProperty_FormatInfo, cookie_len, cookie, &mut size, (asbd as *mut AudioStreamBasicDescription).cast())
        };
        check("reading the stream format", st)
    }

    /// `AudioFormatInfo`: the specifier of `kAudioFormatProperty_FormatList`.
    #[repr(C)]
    struct FormatInfo {
        asbd: AudioStreamBasicDescription,
        cookie: *const c_void,
        cookie_len: u32,
    }

    /// Channel labels from an `AudioChannelLayout` held in `buf` (tag, bitmap, count, descriptions).
    fn labels(buf: &[u8], channels: u32) -> Option<Vec<u32>> {
        let word = |i: usize| buf.get(i..i + 4).map(|b| u32::from_ne_bytes(b.try_into().unwrap()));
        let tag = word(0)?;
        match tag {
            0 => {
                let n = word(8)? as usize;
                (0..n).map(|i| word(12 + i * 20)).collect()
            }
            0x1_0000 => {
                // A bitmap: CoreAudio's channel bits are the WAVE bits, in bit order.
                let bitmap = word(4)?;
                let labels: Vec<u32> = (0..18).filter(|b| bitmap & (1 << b) != 0).map(|b| b + 1).collect();
                (labels.len() == channels as usize).then_some(labels)
            }
            _ => {
                let mut size = 0u32;
                let spec = (&tag as *const u32).cast::<c_void>();
                // SAFETY: the specifier is a 4-byte layout tag; `size` is a valid out pointer.
                let st = unsafe { AudioFormatGetPropertyInfo(kAudioFormatProperty_ChannelLayoutForTag, 4, spec, NonNull::from(&mut size)) };
                if st != 0 || size < 12 {
                    return None;
                }
                let mut out = vec![0u8; size as usize];
                // SAFETY: `out` has the `size` writable bytes AudioToolbox asked for.
                let st = unsafe { AudioFormatGetProperty(kAudioFormatProperty_ChannelLayoutForTag, 4, spec, &mut size, out.as_mut_ptr().cast()) };
                if st != 0 {
                    return None;
                }
                let w = |i: usize| out.get(i..i + 4).map(|b| u32::from_ne_bytes(b.try_into().unwrap()));
                let n = w(8)? as usize;
                (0..n).map(|i| w(12 + i * 20)).collect()
            }
        }
    }

    impl Converter {
        pub(super) fn new(config: &AtAudioConfig) -> Result<Self> {
            let (format_id, frames) = match config.format {
                AtFormat::Aac => (kAudioFormatMPEG4AAC, 1024),
                AtFormat::Alac => (kAudioFormatAppleLossless, 4096),
                AtFormat::Ac3 => (kAudioFormatAC3, 1536),
                AtFormat::Eac3 => (kAudioFormatEnhancedAC3, 1536),
            };
            let mut src = AudioStreamBasicDescription {
                mSampleRate: config.sample_rate as f64,
                mFormatID: format_id,
                mFormatFlags: 0,
                mBytesPerPacket: 0,
                mFramesPerPacket: frames,
                mBytesPerFrame: 0,
                mChannelsPerFrame: config.channels,
                mBitsPerChannel: 0,
                mReserved: 0,
            };
            source_format(config, &mut src)?;
            if src.mSampleRate <= 0.0 || src.mChannelsPerFrame == 0 {
                return Err(Error::unsupported("AudioToolbox: the stream's rate or channel count is unknown"));
            }
            let channels = src.mChannelsPerFrame;
            let rate = src.mSampleRate.round() as u32;
            let mut dst = AudioStreamBasicDescription {
                mSampleRate: src.mSampleRate,
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                mBytesPerPacket: 4 * channels,
                mFramesPerPacket: 1,
                mBytesPerFrame: 4 * channels,
                mChannelsPerFrame: channels,
                mBitsPerChannel: 32,
                mReserved: 0,
            };
            let mut conv: AudioConverterRef = core::ptr::null_mut();
            // SAFETY: both descriptions are valid and live for the call; `conv` is a valid out
            // pointer.
            let st = unsafe { AudioConverterNew(NonNull::from(&mut src), NonNull::from(&mut dst), NonNull::from(&mut conv)) };
            check("opening the decoder", st)?;
            let mut me = Converter {
                conv,
                feed: Box::new(Feed {
                    data: Vec::new(),
                    desc: AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: 0 },
                    pending: false,
                    eof: false,
                    channels,
                }),
                rate,
                channels,
                mask: None,
                order: (0..channels as usize).collect(),
                chunk: (src.mFramesPerPacket.max(frames) as usize * 2).max(4096),
            };
            if !config.cookie.is_empty() {
                let mut cookie = config.cookie.clone();
                // SAFETY: `conv` is open; the cookie buffer is valid for its length.
                let st = unsafe {
                    AudioConverterSetProperty(
                        me.conv,
                        kAudioConverterDecompressionMagicCookie,
                        cookie.len() as u32,
                        NonNull::new_unchecked(cookie.as_mut_ptr().cast()),
                    )
                };
                check("setting the codec configuration", st)?;
            }
            if matches!(config.format, AtFormat::Ac3 | AtFormat::Eac3) {
                let none = 0u32;
                // SAFETY: `conv` is open; the value is a valid u32. Converters that don't know the
                // property refuse it, which is fine (no compression to turn off).
                let _ = unsafe { AudioConverterSetProperty(me.conv, DRC_MODE, 4, NonNull::from(&none).cast()) };
            }
            me.read_layout();
            Ok(me)
        }

        fn read_layout(&mut self) {
            let mut size = 0u32;
            // SAFETY: `conv` is open; `size` is a valid out pointer and the writable flag may be null.
            let st = unsafe { AudioConverterGetPropertyInfo(self.conv, kAudioConverterOutputChannelLayout, &mut size, core::ptr::null_mut()) };
            if st != 0 || size < 12 {
                return;
            }
            let mut buf = vec![0u8; size as usize];
            // SAFETY: `buf` has the `size` writable bytes the converter asked for.
            let st = unsafe {
                AudioConverterGetProperty(
                    self.conv,
                    kAudioConverterOutputChannelLayout,
                    NonNull::from(&mut size),
                    NonNull::new_unchecked(buf.as_mut_ptr().cast()),
                )
            };
            if st != 0 {
                return;
            }
            let Some(labels) = labels(&buf, self.channels) else { return };
            if labels.len() != self.channels as usize {
                return;
            }
            let (order, mask) = order_by_bits(&speaker_bits(&labels));
            self.order = order;
            self.mask = mask;
        }

        /// Runs the converter until it wants another packet (or, draining, until it is empty).
        fn fill(&mut self) -> Result<AtAudio> {
            let ch = self.channels as usize;
            let mut raw: Vec<f32> = Vec::new();
            loop {
                let start = raw.len();
                raw.resize(start + self.chunk * ch, 0.0);
                let mut list = AudioBufferList {
                    mNumberBuffers: 1,
                    mBuffers: [AudioBuffer {
                        mNumberChannels: self.channels,
                        mDataByteSize: (self.chunk * ch * 4) as u32,
                        mData: raw[start..].as_mut_ptr().cast(),
                    }],
                };
                let mut frames = self.chunk as u32;
                let user = (&mut *self.feed as *mut Feed).cast::<c_void>();
                // SAFETY: `conv` is open; the callback and its user data (the boxed feed, which
                // `&mut self` keeps exclusive) are valid for the call; `list` points at `raw`'s
                // `chunk * ch` floats; no packet descriptions are wanted for PCM output.
                let st = unsafe {
                    AudioConverterFillComplexBuffer(self.conv, Some(input), user, NonNull::from(&mut frames), NonNull::from(&mut list), core::ptr::null_mut())
                };
                let got = (frames as usize).min(self.chunk);
                raw.truncate(start + got * ch);
                if st != 0 && st != NEED_MORE {
                    self.feed.pending = false;
                    return Err(Error::invalid(format!("AudioToolbox: decoding failed ({})", fourcc(st))));
                }
                if st == NEED_MORE || got < self.chunk {
                    break;
                }
            }
            let n = raw.len() / ch.max(1);
            let samples = if self.order.iter().enumerate().all(|(i, &s)| i == s) {
                raw
            } else {
                let mut out = Vec::with_capacity(raw.len());
                for f in raw.chunks_exact(ch) {
                    out.extend(self.order.iter().map(|&s| f[s]));
                }
                out
            };
            Ok(AtAudio { samples, frames: n })
        }

        pub(super) fn decode(&mut self, packet: Option<&[u8]>) -> Result<AtAudio> {
            match packet {
                Some([]) => Ok(AtAudio::default()),
                Some(p) => {
                    self.feed.data.clear();
                    self.feed.data.extend_from_slice(p);
                    self.feed.pending = true;
                    self.feed.eof = false;
                    self.fill()
                }
                None => {
                    self.feed.pending = false;
                    self.feed.eof = true;
                    let out = self.fill();
                    self.feed.eof = false;
                    out
                }
            }
        }

        pub(super) fn reset(&mut self) {
            self.feed.pending = false;
            self.feed.eof = false;
            // SAFETY: `conv` is open.
            unsafe { AudioConverterReset(self.conv) };
        }
    }

    impl Drop for Converter {
        fn drop(&mut self) {
            // SAFETY: `conv` was opened by AudioConverterNew and is disposed of once, here.
            unsafe { AudioConverterDispose(self.conv) };
        }
    }
    /// PCM waiting for the encoder: interleaved `f32`, `taken` frames of which it has read.
    struct PcmFeed {
        data: Vec<f32>,
        taken: usize,
        channels: usize,
        eof: bool,
    }

    unsafe extern "C-unwind" fn pcm_input(
        _conv: AudioConverterRef,
        io_packets: NonNull<u32>,
        io_data: NonNull<AudioBufferList>,
        _out_desc: *mut *mut AudioStreamPacketDescription,
        user: *mut c_void,
    ) -> i32 {
        // SAFETY: `user` is the `PcmFeed` box passed by `Encoder::pull`, which holds `&mut self`
        // for the whole synchronous call.
        let feed = unsafe { &mut *(user as *mut PcmFeed) };
        let left = feed.data.len() / feed.channels - feed.taken;
        // SAFETY: AudioToolbox passes valid, writable pointers for the count and a buffer list with
        // room for one buffer (interleaved PCM). The data handed over stays in `feed.data`, which
        // isn't touched until the converter has asked for more (and so is done with it).
        unsafe {
            let want = *io_packets.as_ptr() as usize;
            let n = want.min(left);
            if n == 0 {
                *io_packets.as_ptr() = 0;
                return if feed.eof { 0 } else { NEED_MORE };
            }
            let start = feed.taken * feed.channels;
            let list = io_data.as_ptr();
            (*list).mNumberBuffers = 1;
            (*list).mBuffers[0] = AudioBuffer {
                mNumberChannels: feed.channels as u32,
                mDataByteSize: (n * feed.channels * 4) as u32,
                mData: feed.data[start..].as_mut_ptr().cast(),
            };
            *io_packets.as_ptr() = n as u32;
            feed.taken += n;
        }
        0
    }

    pub(super) struct Encoder {
        conv: AudioConverterRef,
        feed: Box<PcmFeed>,
        max_packet: usize,
        pub(super) priming: u32,
        pub(super) cookie: Vec<u8>,
    }

    // SAFETY: as for `Converter`: owned exclusively, used through `&mut self` only.
    unsafe impl Send for Encoder {}

    /// `AudioConverterPrimeInfo`.
    #[repr(C)]
    #[derive(Default)]
    struct PrimeInfo {
        leading: u32,
        trailing: u32,
    }

    impl Encoder {
        fn set_u32(&self, id: u32, v: u32) -> i32 {
            // SAFETY: `conv` is open; the value is a valid u32 for the call.
            unsafe { AudioConverterSetProperty(self.conv, id, 4, NonNull::from(&v).cast()) }
        }

        fn get(&self, id: u32) -> Option<Vec<u8>> {
            let mut size = 0u32;
            // SAFETY: `conv` is open; `size` is a valid out pointer; the writable flag may be null.
            let st = unsafe { AudioConverterGetPropertyInfo(self.conv, id, &mut size, core::ptr::null_mut()) };
            if st != 0 || size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            // SAFETY: `buf` has the `size` writable bytes the converter asked for.
            let st = unsafe { AudioConverterGetProperty(self.conv, id, NonNull::from(&mut size), NonNull::new_unchecked(buf.as_mut_ptr().cast())) };
            (st == 0).then(|| {
                buf.truncate(size as usize);
                buf
            })
        }

        pub(super) fn new(c: &super::AtAacEncodeConfig) -> Result<Self> {
            let ch = c.channels;
            let mut src = AudioStreamBasicDescription {
                mSampleRate: c.sample_rate as f64,
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                mBytesPerPacket: 4 * ch,
                mFramesPerPacket: 1,
                mBytesPerFrame: 4 * ch,
                mChannelsPerFrame: ch,
                mBitsPerChannel: 32,
                mReserved: 0,
            };
            let mut dst = AudioStreamBasicDescription {
                mSampleRate: c.sample_rate as f64,
                mFormatID: kAudioFormatMPEG4AAC,
                mFormatFlags: 0,
                mBytesPerPacket: 0,
                mFramesPerPacket: 1024,
                mBytesPerFrame: 0,
                mChannelsPerFrame: ch,
                mBitsPerChannel: 0,
                mReserved: 0,
            };
            let mut conv: AudioConverterRef = core::ptr::null_mut();
            // SAFETY: both descriptions are valid for the call; `conv` is a valid out pointer.
            let st = unsafe { AudioConverterNew(NonNull::from(&mut src), NonNull::from(&mut dst), NonNull::from(&mut conv)) };
            check("opening the AAC encoder", st)?;
            let mut me = Encoder {
                conv,
                feed: Box::new(PcmFeed { data: Vec::new(), taken: 0, channels: ch as usize, eof: false }),
                max_packet: 0,
                priming: 0,
                cookie: Vec::new(),
            };
            // The input's speakers, in Ketkino's order, so the encoder puts each where AAC wants it.
            if let Some(labels) = super::input_labels(ch) {
                let mut layout: Vec<u32> = vec![0, 0, labels.len() as u32];
                for l in labels {
                    layout.extend_from_slice(&[l, 0, 0, 0, 0]);
                }
                // SAFETY: `conv` is open; `layout` is an AudioChannelLayout with descriptions
                // (tag 0, bitmap, count, then 20-byte descriptions), valid for the call.
                let st = unsafe {
                    AudioConverterSetProperty(
                        conv,
                        kAudioConverterInputChannelLayout,
                        (layout.len() * 4) as u32,
                        NonNull::new_unchecked(layout.as_mut_ptr().cast()),
                    )
                };
                check("setting the input channel layout", st)?;
            }
            let _ = me.set_u32(kAudioConverterCodecQuality, kAudioConverterQuality_Max);
            match c.rate {
                super::AtRate::Quality(q) => {
                    check("setting VBR", me.set_u32(kAudioCodecPropertyBitRateControlMode, kAudioCodecBitRateControlMode_Variable))?;
                    check("setting the VBR quality", me.set_u32(kAudioCodecPropertySoundQualityForVBR, q.min(127)))?;
                }
                super::AtRate::Constant(bps) | super::AtRate::Average(bps) => {
                    let mode = if matches!(c.rate, super::AtRate::Constant(_)) {
                        kAudioCodecBitRateControlMode_Constant
                    } else {
                        kAudioCodecBitRateControlMode_VariableConstrained
                    };
                    check("setting the bit-rate mode", me.set_u32(kAudioCodecPropertyBitRateControlMode, mode))?;
                    check(&format!("setting the bit rate to {bps} bit/s"), me.set_u32(kAudioConverterEncodeBitRate, bps))?;
                }
            }
            me.max_packet =
                me.get(kAudioConverterPropertyMaximumOutputPacketSize).map_or(6144 * ch as usize, |b| u32::from_ne_bytes(b[..4].try_into().unwrap()) as usize);
            if let Some(b) = me.get(kAudioConverterPrimeInfo)
                && b.len() >= 8
            {
                let p = PrimeInfo { leading: u32::from_ne_bytes(b[..4].try_into().unwrap()), trailing: u32::from_ne_bytes(b[4..8].try_into().unwrap()) };
                me.priming = p.leading;
                let _ = p.trailing;
            }
            me.cookie = me.get(kAudioConverterCompressionMagicCookie).unwrap_or_default();
            Ok(me)
        }

        /// Encodes what the converter can from the feed: whole packets.
        fn pull(&mut self) -> Result<Vec<Vec<u8>>> {
            let mut out = Vec::new();
            loop {
                let mut buf = vec![0u8; self.max_packet.max(1)];
                let mut list = AudioBufferList {
                    mNumberBuffers: 1,
                    mBuffers: [AudioBuffer { mNumberChannels: 0, mDataByteSize: buf.len() as u32, mData: buf.as_mut_ptr().cast() }],
                };
                let mut packets = 1u32;
                let mut desc = AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: 0 };
                let user = (&mut *self.feed as *mut PcmFeed).cast::<c_void>();
                // SAFETY: `conv` is open; the callback's user data is the boxed feed, exclusive
                // through `&mut self`; `list` points at `buf` (room for one packet of the largest
                // size the encoder makes) and `desc` has room for that one packet's description.
                let st = unsafe {
                    AudioConverterFillComplexBuffer(self.conv, Some(pcm_input), user, NonNull::from(&mut packets), NonNull::from(&mut list), &mut desc)
                };
                if st != 0 && st != NEED_MORE {
                    return Err(Error::invalid(format!("AudioToolbox: AAC encoding failed ({})", fourcc(st))));
                }
                if packets == 0 {
                    break;
                }
                let size = if desc.mDataByteSize > 0 { desc.mDataByteSize } else { list.mBuffers[0].mDataByteSize } as usize;
                buf.truncate(size);
                out.push(buf);
                if st == NEED_MORE {
                    break;
                }
            }
            Ok(out)
        }

        pub(super) fn encode(&mut self, pcm: &[f32]) -> Result<Vec<Vec<u8>>> {
            let f = &mut self.feed;
            f.data.drain(..f.taken * f.channels);
            f.taken = 0;
            f.data.extend_from_slice(pcm);
            self.pull()
        }

        pub(super) fn finish(&mut self) -> Result<Vec<Vec<u8>>> {
            self.feed.eof = true;
            let mut out = Vec::new();
            loop {
                let got = self.pull()?;
                if got.is_empty() {
                    break;
                }
                out.extend(got);
            }
            Ok(out)
        }
    }

    impl Drop for Encoder {
        fn drop(&mut self) {
            // SAFETY: `conv` was opened by AudioConverterNew and is disposed of once, here.
            unsafe { AudioConverterDispose(self.conv) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_one_rear_layout_orders_like_wave() {
        // MPEG 7.1 C: L R C LFE Ls Rs Rls Rrs.
        let (order, mask) = order_by_bits(&speaker_bits(&[1, 2, 3, 4, 5, 6, 33, 34]));
        assert_eq!(order, vec![0, 1, 2, 3, 6, 7, 4, 5]);
        assert_eq!(mask, Some(0x63f));
        // AAC 5.1: C L R Ls Rs LFE.
        let (order, mask) = order_by_bits(&speaker_bits(&[3, 1, 2, 5, 6, 4]));
        assert_eq!(order, vec![1, 2, 0, 5, 3, 4]);
        assert_eq!(mask, Some(0x3f));
    }

    #[test]
    fn esds_wraps_the_config() {
        let e = aac_esds(&[0x11, 0x90]);
        assert_eq!(e[0], 0x03);
        assert_eq!(&e[e.len() - 8..e.len() - 6], &[0x11, 0x90]);
        assert_eq!(&e[e.len() - 6..], &[0x06, 0x80, 0x80, 0x80, 0x01, 0x02]);
        assert_eq!(esds_asc(&e), Some(vec![0x11, 0x90]));
    }
}
