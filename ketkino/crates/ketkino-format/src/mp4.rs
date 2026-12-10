//! MP4 / MOV demuxer: an adapter over `filmcraft-isobmff`.

use crate::{AudioInfo, ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo, VideoInfo};
use filmcraft_isobmff as iso;
use ketkino_core::{ByteSource, CodecId, ColourInfo, ColourRange, Error, MasteringDisplay, Packet, Rational, Result, StreamKind, Timestamp};
use std::io;
use std::sync::Arc;

/// Lets the FilmCraft parser read from our source.
struct Src(Arc<dyn ByteSource>);

impl iso::ByteSource for Src {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_exact_at(offset, buf).map_err(|e| match e {
            Error::Io(e) => e,
            _ => io::Error::new(io::ErrorKind::UnexpectedEof, "read past end of byte source"),
        })
    }
}

pub struct Mp4Demuxer {
    src: Src,
    file: iso::Mp4File,
    info: MediaInfo,
    /// Next sample index per track.
    cursor: Vec<usize>,
    /// Tracks to read (all, until [`Demuxer::select`] narrows it).
    enabled: Vec<bool>,
}

fn map_err(e: iso::Error) -> Error {
    match e {
        iso::Error::Io(e) => Error::Io(e),
        iso::Error::Unsupported(m) => Error::Unsupported(m),
        other => Error::Invalid(other.to_string()),
    }
}

impl Mp4Demuxer {
    pub fn open(src: Arc<dyn ByteSource>) -> Result<Self> {
        let mut file = iso::open(Src(src.clone())).map_err(map_err)?;
        apply_itunsmpb(&mut file);
        let mut streams = file.tracks.iter().enumerate().map(|(i, t)| stream_info(i, t, file.timescale)).collect::<Vec<_>>();
        for (s, t) in streams.iter_mut().zip(&file.tracks) {
            ac3_details(src.as_ref(), s, t);
        }
        let movie_tb = Rational::new(1, file.timescale as i64);
        let info = MediaInfo {
            container: if file.is_quicktime { ContainerKind::Mov } else { ContainerKind::Mp4 },
            duration: (file.timescale > 0).then(|| Timestamp::new(file.duration as i64, movie_tb)),
            streams,
            metadata: file.metadata.entries.clone(),
        };
        let cursor = vec![0; file.tracks.len()];
        let enabled = vec![true; cursor.len()];
        Ok(Mp4Demuxer { src: Src(src), file, info, cursor, enabled })
    }

    /// Presentation-shifted decode time of a track's next sample, for interleaving.
    fn next_dts(&self, track: usize) -> Option<Timestamp> {
        if !self.enabled[track] {
            return None;
        }
        let t = &self.file.tracks[track];
        let s = t.samples.get(self.cursor[track])?;
        Some(Timestamp::new(s.dts + t.edit_offset, Rational::new(1, t.timescale.max(1) as i64)))
    }
}

impl Demuxer for Mp4Demuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn select(&mut self, streams: &[usize]) {
        self.enabled = (0..self.cursor.len()).map(|i| streams.contains(&i)).collect();
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let mut best: Option<(usize, Timestamp)> = None;
            for i in 0..self.cursor.len() {
                if let Some(t) = self.next_dts(i)
                    && best.is_none_or(|(_, b)| t < b)
                {
                    best = Some((i, t));
                }
            }
            let Some((track, _)) = best else { return Ok(None) };
            let index = self.cursor[track];
            let t = &self.file.tracks[track];
            let s = t.samples[index];
            let tb = Rational::new(1, t.timescale.max(1) as i64);
            let data = match self.file.read_sample(&self.src, track, index) {
                Ok(d) => d,
                // A sample cut off by a damaged file ends that track; others carry on.
                Err(iso::Error::Truncated(_)) => {
                    self.cursor[track] = t.samples.len();
                    continue;
                }
                Err(e) => return Err(map_err(e)),
            };
            self.cursor[track] += 1;
            let mut p = Packet::new(track, data);
            p.dts = Some(Timestamp::new(s.dts + t.edit_offset, tb));
            p.pts = Some(Timestamp::new(s.pts + t.edit_offset, tb));
            p.duration = Some(Timestamp::new(s.duration as i64, tb));
            p.keyframe = s.is_sync;
            return Ok(Some(p));
        }
    }

    fn seek(&mut self, stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let track = self.file.tracks.get(stream).ok_or_else(|| Error::invalid("no such stream"))?;
        let tb = Rational::new(1, track.timescale.max(1) as i64);
        let target = t.rescale(tb);
        let hit = track.sample_at_presentation_time(target.value).unwrap_or(0);
        let start = track.sync_sample_before(hit).saturating_sub(pre_roll(track));
        let start_time = track.samples.get(start).map(|s| Timestamp::new(s.dts + track.edit_offset, tb));
        self.cursor[stream] = start;
        // Other tracks restart at the same moment, at their own random-access points.
        let from = start_time.unwrap_or(target);
        for (i, other) in self.file.tracks.iter().enumerate() {
            if i == stream {
                continue;
            }
            let otb = Rational::new(1, other.timescale.max(1) as i64);
            let k = other.sample_at_presentation_time(from.rescale(otb).value).unwrap_or(0);
            self.cursor[i] = other.sync_sample_before(k).saturating_sub(pre_roll(other));
        }
        Ok(target)
    }
}

/// Packets an audio decoder needs before the seek target to produce it correctly: transform codecs
/// overlap each frame with the previous one (MP3 also borrows from earlier frames' bit
/// reservoir, HE-AAC's SBR state takes a frame more, Opus asks for 80 ms). Their output is before the target and the caller drops it.
fn pre_roll(t: &iso::Track) -> usize {
    use iso::CodecConfig as C;
    match t.codec() {
        Some(C::Ac3 { .. } | C::Eac3 { .. }) => 1,
        // HE-AAC's SBR needs a second frame to settle (measured: 20 dB after one, 96 after two).
        Some(C::Aac(_) | C::Mp3) => 2,
        Some(C::Opus(_)) => 4,
        _ => 0,
    }
}

fn stream_info(index: usize, t: &iso::Track, movie_timescale: u32) -> StreamInfo {
    let tb = Rational::new(1, t.timescale as i64);
    let codec = t.codec();
    let kind = match t.kind {
        iso::TrackKind::Video => StreamKind::Video,
        iso::TrackKind::Audio => StreamKind::Audio,
        iso::TrackKind::Timecode => StreamKind::Timecode,
        iso::TrackKind::Subtitle => StreamKind::Subtitle,
        iso::TrackKind::Other => StreamKind::Data,
    };
    let tag = t.entries.first().map(|e| e.format.to_string_lossy());
    let mut video = (kind == StreamKind::Video).then(|| video_info(t)).flatten();
    let extra = codec.map(extradata).unwrap_or_default();
    let id = codec.map(codec_id).unwrap_or_else(|| CodecId::Unknown("unknown".into()));
    if let (Some(v), Some(c)) = (video.as_mut(), crate::bitstream::sps_colour(&id, &extra)) {
        crate::bitstream::merge_colour(&mut v.colour, &c);
    }
    let audio = (kind == StreamKind::Audio).then(|| audio_info(t)).flatten();
    let start_timecode = match codec {
        Some(iso::CodecConfig::Timecode(c)) => c.start_frame.map(|f| c.format_frame(f)),
        _ => None,
    };
    StreamInfo {
        index,
        kind,
        codec: codec.map(codec_id).unwrap_or_else(|| CodecId::Unknown("unknown".into())),
        codec_tag: tag,
        time_base: tb,
        duration: presented_duration(t, movie_timescale),
        packets: Some(t.samples.len() as u64),
        extradata: codec.map(extradata).unwrap_or_default(),
        language: (t.language != "und" && !t.language.is_empty()).then(|| t.language.clone()),
        video,
        audio,
        start_timecode,
    }
}

/// AC-3 / E-AC-3: what the first sync frame says (dialogue level, Lt/Rt, dual mono) and the
/// speaker layout, read from the track's first sample. E-AC-3 samples hold a whole program, so
/// 7.1 (dependent substreams) counts all eight channels.
fn ac3_details(src: &dyn ByteSource, s: &mut StreamInfo, t: &iso::Track) {
    if !matches!(s.codec, CodecId::Ac3 | CodecId::Eac3) {
        return;
    }
    let (Some(first), Some(a)) = (t.samples.first(), s.audio.as_mut()) else { return };
    let mut data = vec![0u8; first.size.min(1 << 16) as usize];
    if src.read_exact_at(first.offset, &mut data).is_err() {
        return;
    }
    a.ac3 = crate::ac3_info(&data).map(|i| crate::Ac3Info { enhanced: s.codec == CodecId::Eac3, ..i });
    if s.codec == CodecId::Eac3 {
        if let Some((n, mask)) = crate::ac3info::program_layout(&data) {
            a.channels = n;
            a.channel_mask = mask;
        }
    } else {
        a.channel_mask = a.ac3.and_then(|i| crate::ac3_mask(i.acmod, i.lfeon)).filter(|m| m.count_ones() == a.channels as u32);
    }
}

/// iTunes gapless info (`iTunSMPB`: " 00000000 PRIMING PADDING TOTAL ..." in hex), as Apple's
/// encoders write it in place of an edit list: for an AAC track with no edit list, the priming
/// is cut from the start (as an edit would) and the track lasts the original sample count.
fn parse_itunsmpb(v: &str) -> Option<(u64, u64)> {
    let f: Vec<u64> = v.split_whitespace().take(4).map(|x| u64::from_str_radix(x, 16)).collect::<std::result::Result<_, _>>().ok()?;
    (f.len() == 4 && f[3] > 0).then(|| (f[1], f[3]))
}

fn apply_itunsmpb(file: &mut iso::Mp4File) {
    let Some((priming, total)) = file.metadata.get("iTunSMPB").and_then(parse_itunsmpb) else { return };
    let movie_ts = file.timescale.max(1) as u64;
    let audio: Vec<usize> = file.tracks.iter().enumerate().filter(|(_, t)| matches!(t.codec(), Some(iso::CodecConfig::Aac(_)))).map(|(i, _)| i).collect();
    if audio.len() != 1 {
        return; // the tag describes one stream
    }
    let t = &mut file.tracks[audio[0]];
    if !t.edits.is_empty() || t.timescale == 0 {
        return; // an edit list says it already
    }
    // The tag counts samples at the output rate; the track's timescale is usually that rate
    // (for HE-AAC, possibly the core's).
    let rate = t.audio().map_or(t.timescale as u64, |a| a.sample_rate as u64).max(1);
    let scale = |n: u64| n * t.timescale as u64 / rate;
    t.edit_offset = -(scale(priming) as i64);
    let shown = total * movie_ts / rate;
    t.edits.push(iso::Edit { segment_duration: shown, media_time: scale(priming) as i64, media_rate: 0x0001_0000 });
    if file.tracks.len() == 1 {
        file.duration = shown; // the movie is that one track, as presented
    }
}

/// The track's length as presented: the edit list's non-empty segments when there is one (this is
/// what trims AAC encoder delay), else the media duration.
fn presented_duration(t: &iso::Track, movie_timescale: u32) -> Option<Timestamp> {
    if t.timescale == 0 {
        return None;
    }
    let shown: u64 = t.edits.iter().filter(|e| e.media_time >= 0).map(|e| e.segment_duration).sum();
    if movie_timescale > 0 && shown > 0 {
        return Some(Timestamp::new(shown as i64, Rational::new(1, movie_timescale as i64)));
    }
    Some(Timestamp::new(t.duration as i64, Rational::new(1, t.timescale as i64)))
}

fn codec_id(c: &iso::CodecConfig) -> CodecId {
    use iso::CodecConfig as C;
    match c {
        C::Avc(_) => CodecId::H264,
        C::Hevc(_) => CodecId::Hevc,
        C::Av1(_) => CodecId::Av1,
        C::Vp9(_) => CodecId::Vp9,
        C::ProRes { .. } => CodecId::ProRes,
        C::Jpeg { .. } => CodecId::Mjpeg,
        C::Dnx { .. } => CodecId::Dnxhd,
        C::Apv(_) => CodecId::Apv,
        C::Aac(_) => CodecId::Aac,
        C::Mp3 => CodecId::Mp3,
        C::Pcm(p) => CodecId::Pcm { bits: p.bits as u8, float: p.float, big_endian: p.big_endian, signed: p.signed },
        C::Alac { .. } => CodecId::Alac,
        C::Opus(_) => CodecId::Opus,
        C::Flac(_) => CodecId::Flac,
        C::Ac3 { .. } => CodecId::Ac3,
        C::Eac3 { .. } => CodecId::Eac3,
        C::Timecode(_) => CodecId::Timecode,
        C::Unknown { fourcc, .. } => CodecId::Unknown(fourcc.to_string_lossy()),
    }
}

fn extradata(c: &iso::CodecConfig) -> Vec<u8> {
    use iso::CodecConfig as C;
    match c {
        C::Avc(a) => a.to_bytes(),
        C::Hevc(h) => h.to_bytes(),
        C::Av1(a) => a.to_bytes(),
        C::Vp9(v) => v.to_bytes(),
        C::Aac(a) => a.asc.clone(),
        C::Alac { cookie } => cookie.clone(),
        C::Opus(o) => o.to_bytes(),
        C::Flac(f) => f.metadata_blocks.clone(),
        C::Ac3 { dac3 } => dac3.clone(),
        C::Eac3 { dec3 } => dec3.clone(),
        C::Apv(a) => a.to_bytes(),
        _ => Vec::new(),
    }
}

fn video_info(t: &iso::Track) -> Option<VideoInfo> {
    let v = t.video()?;
    let frames = t.samples.len() as i64;
    let avg_frame_rate = if t.duration > 0 && frames > 0 { Rational::new(frames * t.timescale as i64, t.duration as i64) } else { Rational::ZERO };
    let sar = match v.pixel_aspect {
        Some((h, w)) if h > 0 && w > 0 => Rational::new(h as i64, w as i64),
        _ => Rational::new(1, 1),
    };
    let interlaced_tff = v.field_info.filter(|f| f.fields == 2).map(|f| f.detail != 6 && f.detail != 14);
    let mut colour = v.color.as_ref().map(colour_info).unwrap_or_default();
    if matches!(t.codec(), Some(iso::CodecConfig::Jpeg { .. })) {
        // JPEG frames are full range with the JFIF (BT.601) matrix, whatever the track says.
        colour.range = ColourRange::Full;
        if colour.matrix == ketkino_core::ColourMatrix::Unspecified {
            colour.matrix = ketkino_core::ColourMatrix::Bt601;
        }
    }
    colour.mastering = v.mastering_display.map(|m| MasteringDisplay {
        primaries: m.primaries.map(|(x, y)| [x, y]),
        white_point: [m.white_point.0, m.white_point.1],
        max_luminance: m.max_luminance,
        min_luminance: m.min_luminance,
    });
    colour.max_cll = v.content_light;
    Some(VideoInfo { width: v.width as u32, height: v.height as u32, sar, avg_frame_rate, colour, interlaced_tff, rotation: t.display_rotation().unwrap_or(0) })
}

/// The SBR (output) rate of an HE-AAC AudioSpecificConfig, and whether PS is signalled, or `None`
/// for plain AAC. Both explicit forms count (ISO/IEC 14496-3 §1.6.2.1, §1.6.6): hierarchical
/// (object type 5 or 29 first), and backward compatible (an AAC-LC config followed by sync
/// extension 0x2B7, object type 5 with `sbrPresentFlag`, then maybe 0x548 with `psPresentFlag`).
pub(crate) fn sbr_rate(asc: &[u8]) -> Option<(u32, bool)> {
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    let bits = |pos: &mut usize, n: usize| -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *asc.get(*pos / 8)?;
            v = (v << 1) | u32::from((byte >> (7 - *pos % 8)) & 1);
            *pos += 1;
        }
        Some(v)
    };
    let rate = |pos: &mut usize| -> Option<u32> {
        match bits(pos, 4)? {
            15 => bits(pos, 24),
            i => RATES.get(i as usize).copied(),
        }
    };
    let mut pos = 0usize;
    let aot = bits(&mut pos, 5)?;
    rate(&mut pos)?;
    let channel_config = bits(&mut pos, 4)?;
    if aot == 5 || aot == 29 {
        return Some((rate(&mut pos)?, aot == 29));
    }
    if aot != 2 || channel_config == 0 {
        return None; // a program config element would have to be parsed to find the extension
    }
    pos += 3; // GASpecificConfig: frameLengthFlag, dependsOnCoreCoder (0), extensionFlag (0)
    if bits(&mut pos, 11)? != 0x2B7 || bits(&mut pos, 5)? != 5 || bits(&mut pos, 1)? != 1 {
        return None;
    }
    let r = rate(&mut pos)?;
    let mut p2 = pos;
    let ps = bits(&mut p2, 11) == Some(0x548) && bits(&mut p2, 1) == Some(1);
    Some((r, ps))
}

fn audio_info(t: &iso::Track) -> Option<AudioInfo> {
    let a = t.audio()?;
    let (mut rate, mut channels, mut bits) = (a.sample_rate as u32, a.channels as u16, Some(a.sample_size).filter(|&b| b > 0));
    match t.codec() {
        Some(iso::CodecConfig::Aac(c)) => {
            if c.sample_rate > 0 {
                rate = c.sample_rate;
            }
            if c.channels() > 0 {
                channels = c.channels() as u16;
            }
            // Explicit HE-AAC: the output is at the SBR rate, and PS makes a mono core stereo.
            if let Some((r, ps)) = sbr_rate(&c.asc) {
                rate = r;
                if ps && channels == 1 {
                    channels = 2;
                }
            }
            bits = None;
        }
        Some(iso::CodecConfig::Pcm(p)) => {
            rate = p.sample_rate as u32;
            channels = p.channels as u16;
            bits = Some(p.bits);
        }
        Some(iso::CodecConfig::Flac(f)) if f.sample_rate > 0 => {
            rate = f.sample_rate;
            channels = f.channels as u16;
            bits = Some(f.bits_per_sample as u16);
        }
        Some(_) => bits = None,
        None => {}
    }
    Some(AudioInfo { sample_rate: rate, channels, bits_per_sample: bits, channel_mask: None, ac3: None })
}

fn colour_info(c: &iso::ColorInfo) -> ColourInfo {
    match c {
        iso::ColorInfo::Nclx { primaries, transfer, matrix, full_range } => ColourInfo::from_h273(*primaries, *transfer, *matrix, Some(*full_range)),
        iso::ColorInfo::Nclc { primaries, transfer, matrix } => ColourInfo::from_h273(*primaries, *transfer, *matrix, None),
        iso::ColorInfo::Icc { .. } => ColourInfo::default(),
    }
}

#[cfg(test)]
mod he_tests {
    #[test]
    fn explicit_he_aac_reports_the_sbr_rate() {
        assert_eq!(super::sbr_rate(&[0x2b, 0x11, 0x88, 0x00]), Some((48000, false)));
        // Backward compatible, as AudioToolbox writes it: LC 24 kHz stereo, then 0x2B7, SBR at 48 kHz.
        assert_eq!(super::sbr_rate(&[0x13, 0x10, 0x56, 0xe5, 0x98]), Some((48000, false)));
        assert_eq!(super::sbr_rate(&[0x11, 0x90]), None);
    }

    #[test]
    fn itunsmpb_gives_priming_and_length() {
        let v = " 00000000 00000840 000001E0 0000000000075300 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000";
        assert_eq!(super::parse_itunsmpb(v), Some((2112, 480000)));
        assert_eq!(super::parse_itunsmpb("junk"), None);
    }
}
