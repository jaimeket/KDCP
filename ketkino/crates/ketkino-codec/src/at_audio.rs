//! Audio through the platform's decoder (AudioToolbox on macOS): AAC (LC, HE-AAC v1/v2, any
//! channel configuration) and ALAC, with Apple holding the licences. Packets map one to one onto frames,
//! which keep the packet's time; the container's edit list (or the gapless info) trims the
//! encoder's priming, as for every other codec.

use crate::{Decoder, Frame, packet_time};
use filmcraft_aac as fc;
use ketkino_core::{AudioFrame, ChannelLayout, CodecId, Error, Packet, Rational, Result, SampleFormat, Timestamp};
use ketkino_format::StreamInfo;
use ketkino_hw::audio::{AtAudioConfig, AtAudioDecoder, AtFormat, aac_esds};
use std::collections::VecDeque;

/// Whether `stream` goes to the platform decoder. On macOS that is every AAC and ALAC stream: our
/// own AAC decoder stays for other systems (and, in debug builds, `KETKINO_NATIVE_AUDIO=0` for
/// checking AAC against it).
pub(crate) fn applies(stream: &StreamInfo) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    match stream.codec {
        CodecId::Aac => !(cfg!(debug_assertions) && std::env::var("KETKINO_NATIVE_AUDIO").is_ok_and(|v| v.trim() == "0")),
        CodecId::Alac => true,
        // Our AC-3 decoder is the default; AudioToolbox's is the cross-check (`KETKINO_AC3=apple`).
        CodecId::Ac3 => std::env::var("KETKINO_AC3").is_ok_and(|v| v.trim() == "apple"),
        CodecId::Eac3 => true,
        _ => false,
    }
}

/// The 24-byte `ALACSpecificConfig` from a cookie in any of its forms: bare (MP4's `alac` box
/// payload), or inside `frma` + `alac` atoms (CAF's `kuki`, QuickTime's `wave`).
fn alac_config(cookie: &[u8]) -> Vec<u8> {
    let atom = (0..cookie.len().saturating_sub(36)).find(|&i| &cookie[i + 4..i + 8] == b"alac" && cookie[i..i + 4] == [0, 0, 0, 36]);
    match atom {
        Some(i) => cookie[i + 12..i + 36].to_vec(),
        None => cookie.to_vec(),
    }
}

/// The fields of an AudioSpecificConfig the platform decoder's setup depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AscHead {
    object_type: u8,
    sf_index: u8,
    channel_config: u8,
}

fn read_bits(data: &[u8], pos: &mut usize, n: usize) -> Option<u32> {
    let mut v = 0u32;
    for _ in 0..n {
        let byte = *data.get(*pos / 8)?;
        v = (v << 1) | u32::from((byte >> (7 - *pos % 8)) & 1);
        *pos += 1;
    }
    Some(v)
}

/// The object type, rate index and channel configuration at the start of an AudioSpecificConfig
/// (ISO/IEC 14496-3 §1.6.2.1). An explicit rate (index 15) has no index; `None` then.
fn asc_head(asc: &[u8]) -> Option<AscHead> {
    let mut pos = 0;
    let mut aot = read_bits(asc, &mut pos, 5)?;
    if aot == 31 {
        aot = 32 + read_bits(asc, &mut pos, 6)?;
    }
    let sf_index = read_bits(asc, &mut pos, 4)? as u8;
    if sf_index == 15 {
        return None;
    }
    let channel_config = read_bits(asc, &mut pos, 4)? as u8;
    Some(AscHead { object_type: aot as u8, sf_index, channel_config })
}

/// An explicit HE-AAC configuration (hierarchical signalling: SBR, or SBR + PS, over an AAC-LC
/// core at `head`'s rate), for a stream whose container only describes the core.
fn explicit_he(head: AscHead, ps: bool) -> Vec<u8> {
    let ext = head.sf_index.saturating_sub(3); // twice the core's rate
    let bits: [(u32, usize); 6] = [
        (if ps { 29 } else { 5 }, 5),
        (u32::from(head.sf_index), 4),
        (u32::from(head.channel_config), 4),
        (u32::from(ext), 4),
        (2, 5), // AAC LC core
        (0, 3), // frameLengthFlag, dependsOnCoreCoder, extensionFlag
    ];
    let mut out = vec![0u8; 4];
    let mut pos = 0usize;
    for (v, n) in bits {
        for i in (0..n).rev() {
            if (v >> i) & 1 == 1 {
                out[pos / 8] |= 0x80 >> (pos % 8);
            }
            pos += 1;
        }
    }
    out
}

/// Whether an AAC-LC stream carries SBR in its first access unit (implicit signalling: the
/// container says LC at the core rate, the data says HE-AAC).
fn implicit_sbr(asc: &[u8], access_unit: &[u8]) -> bool {
    let Ok(mut d) = fc::Decoder::new(asc) else { return false };
    let _ = d.decode(access_unit);
    d.sbr()
}

/// AAC through AudioToolbox. The converter opens at the first packet: for a stream that signals
/// AAC-LC at 24 kHz or less, that packet shows whether SBR follows (implicit HE-AAC), and ADTS
/// streams only describe themselves in their packets.
pub struct AtDecoder {
    format: AtFormat,
    dec: Option<AtAudioDecoder>,
    /// The container's codec configuration (for AAC, the AudioSpecificConfig; empty for ADTS).
    asc: Vec<u8>,
    stream_rate: u32,
    stream_channels: u32,
    /// AC-3/E-AC-3 with 3 to 5 channels: see [`five_one_picks`].
    pick: Option<Vec<Pick>>,
    time_base: Rational,
    out: VecDeque<Frame>,
    /// Where the last frame put out ends: the time of what the codec gives back when draining.
    next: Option<Timestamp>,
    /// AC-3/E-AC-3 only: see [`Ac3Timing`].
    ac3: Option<Ac3Timing>,
}

/// AudioToolbox's AC-3 and E-AC-3 decoders drop the stream's first [`AC3_TRIM`] sample frames
/// (taking them for encoder priming) and say nothing of it: their prime info reports no leading
/// frames. So the first packet gives 288 frames fewer than it holds, and every later packet's
/// output starts 32 frames before its own audio. ffmpeg and our decoder keep those frames, and so
/// must we: what a packet's time says is where its audio is. This puts the trimmed frames back as
/// silence and gives each packet exactly its own audio, at its own time (no arithmetic on times,
/// which a coarse time base, Matroska's milliseconds, would round).
const AC3_TRIM: usize = 256;
/// How far into the packet before it each later packet's output starts (288 − 256 of the first).
const AC3_LEAD: usize = 32;

#[derive(Default)]
struct Ac3Timing {
    /// Decoded audio from the start of the oldest packet in `queue` (interleaved).
    carry: Vec<f32>,
    /// Packets sent and not yet put out: time and sample frames.
    queue: VecDeque<(Option<Timestamp>, usize)>,
    /// Output frames still to throw away (after a packet the decoder skipped).
    discard: usize,
    /// No packet decoded since the decoder opened or was reset.
    fresh: bool,
    /// The last packet sent, sent again at the end to bring out the audio still held back.
    last: Vec<u8>,
}

/// Where one output channel comes from in a 5.1 decode (L R C LFE Ls Rs): a channel, or the
/// two surrounds, each at −3 dB (a back centre, which the decoder split between them).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pick {
    One(usize),
    Surrounds,
}

/// AudioToolbox decodes AC-3 to a layout of its own choosing for the channel count, and remixes
/// into it: 2/0 + LFE comes out as L R C with the LFE gone, 2/2 as L R C Cs with the surrounds
/// folded into Cs. Its 5.1 output carries every 3- to 5-channel layout intact (a back centre at
/// −3 dB in both surrounds), so those streams decode to 5.1 and keep their own channels. `None`
/// for a speaker 5.1 has no place for.
fn five_one_picks(mask: u32) -> Option<Vec<Pick>> {
    (0..32)
        .map(|b| 1u32 << b)
        .filter(|b| mask & b != 0)
        .map(|b| match b {
            0x1 => Some(Pick::One(0)),
            0x2 => Some(Pick::One(1)),
            0x4 => Some(Pick::One(2)),
            0x8 => Some(Pick::One(3)),
            0x10 | 0x200 => Some(Pick::One(4)),
            0x20 | 0x400 => Some(Pick::One(5)),
            0x100 => Some(Pick::Surrounds),
            _ => None,
        })
        .collect()
}

/// The stream's channels out of a 5.1 decode.
fn pick_channels(five_one: &[f32], picks: &[Pick]) -> Vec<f32> {
    let mut out = Vec::with_capacity(five_one.len() / 6 * picks.len());
    for f in five_one.as_chunks::<6>().0 {
        out.extend(picks.iter().map(|p| match *p {
            Pick::One(i) => f[i],
            Pick::Surrounds => (f[4] + f[5]) * std::f32::consts::FRAC_1_SQRT_2,
        }));
    }
    out
}

/// Sample frames in an AC-3 or E-AC-3 packet (independent substream 0's blocks × 256).
fn ac3_frames(p: &[u8]) -> usize {
    if p.len() < 6 || p[0] != 0x0B || p[1] != 0x77 {
        return 1536;
    }
    let bsid = p[5] >> 3;
    if bsid <= 10 || p[4] >> 6 == 3 {
        return 1536;
    }
    [1, 2, 3, 6][(p[4] >> 4 & 3) as usize] * 256
}

impl AtDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let (rate, channels) = s.audio.as_ref().map_or((0, 0), |a| (a.sample_rate, a.channels as u32));
        let format = match s.codec {
            CodecId::Alac => AtFormat::Alac,
            CodecId::Ac3 => AtFormat::Ac3,
            CodecId::Eac3 => AtFormat::Eac3,
            _ => AtFormat::Aac,
        };
        if s.audio.as_ref().and_then(|a| a.ac3).is_some_and(|i| i.objects) {
            log::warn!("E-AC-3 with object audio (JOC): the objects aren't rendered; the channel bed comes out");
        }
        Ok(AtDecoder {
            format,
            dec: None,
            asc: s.extradata.clone(),
            stream_rate: rate,
            stream_channels: channels,
            pick: if matches!(format, AtFormat::Ac3 | AtFormat::Eac3) && (3..=5).contains(&channels) {
                s.audio.as_ref().and_then(|a| a.channel_mask).filter(|m| m.count_ones() == channels).and_then(five_one_picks)
            } else {
                None
            },
            time_base: s.time_base,
            out: VecDeque::new(),
            next: None,
            ac3: matches!(format, AtFormat::Ac3 | AtFormat::Eac3).then(|| Ac3Timing { fresh: true, ..Ac3Timing::default() }),
        })
    }

    /// Opens the converter for `asc`, upgrading it to explicit HE-AAC when `first` shows SBR.
    fn open(&mut self, asc: &[u8], first: &[u8]) -> Result<()> {
        let mut cookie_asc = asc.to_vec();
        if let Some(h) = asc_head(asc)
            && h.object_type == 2
            && h.sf_index >= 6 // 24 kHz or less: room for SBR at twice the rate
            && implicit_sbr(asc, first)
        {
            // A mono core with SBR is HE-AAC v2 in practice (PS makes it stereo); signalling PS
            // when the stream has none gives the mono signal on both channels.
            let ps = h.channel_config == 1;
            log::debug!("AAC: implicit {} signalling", if ps { "HE-AAC v2" } else { "HE-AAC" });
            cookie_asc = explicit_he(h, ps);
        }
        let config = AtAudioConfig { format: AtFormat::Aac, cookie: aac_esds(&cookie_asc), sample_rate: self.stream_rate, channels: self.stream_channels };
        self.dec = Some(AtAudioDecoder::new(&config)?);
        Ok(())
    }

    fn decode(&mut self, data: Option<&[u8]>, pts: Option<Timestamp>) -> Result<()> {
        let Some(dec) = self.dec.as_mut() else { return Ok(()) };
        let got = dec.decode(data)?;
        if got.frames == 0 {
            // AudioToolbox puts out every packet as it comes (no delay), so a packet with no
            // audio once decoding is under way is damage it skipped without saying so: report it,
            // and the reader puts silence of its length in its place.
            if data.is_some() && self.next.is_some() {
                return Err(Error::invalid("damaged packet (AudioToolbox gave no audio for it)"));
            }
            return Ok(());
        }
        self.put(got, pts)
    }

    /// AC-3/E-AC-3 through AudioToolbox, with its trimmed start put back (see [`AC3_TRIM`]).
    fn decode_ac3(&mut self, data: Option<&[u8]>, pts: Option<Timestamp>) -> Result<()> {
        let (Some(dec), Some(t)) = (self.dec.as_mut(), self.ac3.as_mut()) else { return Ok(()) };
        let picking = self.pick.as_ref().filter(|_| dec.channels() == 6);
        let ch = picking.map_or((dec.channels() as usize).max(1), Vec::len);
        let got = match data {
            Some(d) => {
                if t.fresh {
                    t.carry = vec![0.0; AC3_TRIM * ch];
                }
                t.queue.push_back((pts, ac3_frames(d)));
                t.last = d.to_vec();
                dec.decode(Some(d))?
            }
            // The end: one more packet brings out what the decoder holds back.
            None if !t.last.is_empty() => {
                let last = std::mem::take(&mut t.last);
                dec.decode(Some(&last))?
            }
            None => ketkino_hw::audio::AtAudio::default(),
        };
        let got = match picking {
            Some(p) => ketkino_hw::audio::AtAudio { samples: pick_channels(&got.samples, p), frames: got.frames },
            None => got,
        };
        let fresh = std::mem::replace(&mut t.fresh, false);
        let mut damaged = false;
        if got.frames == 0 && data.is_some() && !fresh {
            // A packet the decoder skipped without saying so: finish the packet before it with
            // silence, leave this one to the reader to conceal, and drop the start of the next
            // output, which belongs to this one.
            t.queue.pop_back();
            let want = t.queue.front().map_or(0, |q| q.1) * ch;
            if t.carry.len() < want {
                t.carry.resize(want, 0.0);
            }
            t.discard = AC3_LEAD;
            damaged = true;
        } else {
            let skip = t.discard.min(got.frames);
            t.discard -= skip;
            t.carry.extend_from_slice(&got.samples[skip * ch..got.frames * ch]);
        }
        let mut ready = Vec::new();
        while let Some(&(at, n)) = t.queue.front() {
            if t.carry.len() < n * ch {
                if data.is_some() {
                    break;
                }
                // The end: what there is (the stream's last packet may be short of its tail).
                t.carry.resize(n * ch, 0.0);
            }
            t.queue.pop_front();
            let rest = t.carry.split_off(n * ch);
            let samples = std::mem::replace(&mut t.carry, rest);
            ready.push((ketkino_hw::audio::AtAudio { samples, frames: n }, at));
        }
        for (a, at) in ready {
            self.put(a, at)?;
        }
        if damaged {
            return Err(Error::invalid("damaged packet (AudioToolbox gave no audio for it)"));
        }
        Ok(())
    }

    fn put(&mut self, got: ketkino_hw::audio::AtAudio, pts: Option<Timestamp>) -> Result<()> {
        let Some(dec) = self.dec.as_ref() else { return Ok(()) };
        if got.frames == 0 {
            return Ok(());
        }
        let pts = pts.or(self.next);
        let ch = self.pick.as_ref().filter(|_| dec.channels() == 6).map_or(dec.channels() as usize, Vec::len);
        let rate = dec.sample_rate();
        self.next = pts.filter(|_| rate > 0).map(|t| {
            let tb = t.time_base;
            let ticks = (got.frames as f64 / rate as f64 / tb.as_f64()).round() as i64;
            Timestamp::new(t.value + ticks, tb)
        });
        let mut bytes = Vec::with_capacity(got.samples.len() * 4);
        for s in &got.samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        self.out.push_back(Frame::Audio(AudioFrame {
            format: SampleFormat::F32,
            layout: ChannelLayout::from_count(ch as u16),
            sample_rate: dec.sample_rate(),
            samples: got.frames,
            pts,
            data: bytes,
        }));
        Ok(())
    }
}

impl Decoder for AtDecoder {
    fn name(&self) -> &'static str {
        match self.format {
            AtFormat::Alac => "AudioToolbox ALAC",
            AtFormat::Ac3 => "AudioToolbox AC-3",
            AtFormat::Eac3 => "AudioToolbox E-AC-3",
            _ => "AudioToolbox AAC",
        }
    }

    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else {
            return if self.ac3.is_some() { self.decode_ac3(None, None) } else { self.decode(None, None) };
        };
        let pts = packet_time(p).map(|t| Timestamp::new(t.value, self.time_base));
        if self.format != AtFormat::Aac {
            if self.dec.is_none() {
                let config = AtAudioConfig {
                    format: self.format,
                    cookie: alac_config(&self.asc),
                    sample_rate: self.stream_rate,
                    channels: if self.pick.is_some() { 6 } else { self.stream_channels },
                };
                self.dec = Some(AtAudioDecoder::new(&config)?);
            }
            if self.ac3.is_some() {
                return self.decode_ac3(Some(&p.data), pts);
            }
            return self.decode(Some(&p.data), pts);
        }
        if !self.asc.is_empty() {
            if self.dec.is_none() {
                let asc = self.asc.clone();
                self.open(&asc, &p.data)?;
            }
            return self.decode(Some(&p.data), pts);
        }
        // ADTS: one packet may hold several frames, each with its own header.
        let frames = fc::split_adts(&p.data).map_err(|e| Error::invalid(format!("AAC: {e}")))?;
        for (i, (h, payload)) in frames.iter().enumerate() {
            if self.dec.is_none() {
                let asc = h.to_asc().to_bytes();
                if self.stream_rate == 0 {
                    self.stream_rate = fc::SAMPLE_RATES.get(h.sf_index as usize).copied().unwrap_or(0);
                }
                if self.stream_channels == 0 {
                    self.stream_channels = match h.channel_config {
                        7 => 8,
                        c => u32::from(c),
                    };
                }
                self.open(&asc, payload)?;
            }
            let t = pts.map(|t| {
                // The packet's time plus the frames already decoded from it (1024 core samples).
                let core = fc::SAMPLE_RATES.get(h.sf_index as usize).copied().unwrap_or(48000) as i64;
                Timestamp::new(t.value + i as i64 * 1024 * t.time_base.den / (core * t.time_base.num.max(1)), t.time_base)
            });
            self.decode(Some(payload), t)?;
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.next = None;
        if let Some(t) = self.ac3.as_mut() {
            *t = Ac3Timing { fresh: true, ..Ac3Timing::default() };
        }
        if let Some(d) = self.dec.as_mut() {
            d.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ac3_layouts_out_of_five_one() {
        use Pick::*;
        // 2/0 + LFE, 2/2 (side), 3/1 (back centre), 5.1: in the stream's own bit order.
        assert_eq!(five_one_picks(0xb), Some(vec![One(0), One(1), One(3)]));
        assert_eq!(five_one_picks(0x603), Some(vec![One(0), One(1), One(4), One(5)]));
        assert_eq!(five_one_picks(0x107), Some(vec![One(0), One(1), One(2), Surrounds]));
        assert_eq!(five_one_picks(0x60f), Some(vec![One(0), One(1), One(2), One(3), One(4), One(5)]));
        assert_eq!(five_one_picks(0xc3), None, "Lc/Rc have no place in 5.1");
        // A back centre split at −3 dB into both surrounds comes back whole.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let five_one = [0.1, 0.2, 0.3, 0.4, 0.5 * h, 0.5 * h];
        let out = pick_channels(&five_one, &five_one_picks(0x107).unwrap());
        assert_eq!(&out[..3], &[0.1, 0.2, 0.3]);
        assert!((out[3] - 0.5).abs() < 1e-6, "{out:?}");
    }

    #[test]
    fn ac3_packet_lengths() {
        // AC-3 (bsid 8): always 6 blocks.
        assert_eq!(ac3_frames(&[0x0B, 0x77, 0, 0, 0x14, 8 << 3]), 1536);
        // E-AC-3 (bsid 16), fscod 0, numblkscod 0..3 → 1, 2, 3, 6 blocks.
        for (code, n) in [(0u8, 256), (1, 512), (2, 768), (3, 1536)] {
            assert_eq!(ac3_frames(&[0x0B, 0x77, 0, 0, code << 4, 16 << 3]), n);
        }
        // fscod 3 (reduced rates): always 6 blocks.
        assert_eq!(ac3_frames(&[0x0B, 0x77, 0, 0, 0xC0, 16 << 3]), 1536);
    }

    #[test]
    fn explicit_he_config_round_trips() {
        // AAC-LC, 24 kHz (index 6), stereo.
        let head = asc_head(&[0x13, 0x10]).unwrap();
        assert_eq!(head, AscHead { object_type: 2, sf_index: 6, channel_config: 2 });
        let he = explicit_he(head, false);
        let h = asc_head(&he).unwrap();
        assert_eq!(h, AscHead { object_type: 5, sf_index: 6, channel_config: 2 });
        let c = fc::AudioSpecificConfig::parse(&he).unwrap();
        assert!(c.sbr && !c.ps);
        assert_eq!(c.extension_sample_rate, Some(48000));
        assert!(fc::AudioSpecificConfig::parse(&explicit_he(head, true)).unwrap().ps);
    }
}
