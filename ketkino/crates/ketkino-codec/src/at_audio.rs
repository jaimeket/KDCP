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
    time_base: Rational,
    out: VecDeque<Frame>,
    /// Where the last frame put out ends: the time of what the codec gives back when draining.
    next: Option<Timestamp>,
}

impl AtDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let (rate, channels) = s.audio.as_ref().map_or((0, 0), |a| (a.sample_rate, a.channels as u32));
        let format = match s.codec {
            CodecId::Alac => AtFormat::Alac,
            CodecId::Ac3 => AtFormat::Ac3,
            _ => AtFormat::Aac,
        };
        Ok(AtDecoder {
            format,
            dec: None,
            asc: s.extradata.clone(),
            stream_rate: rate,
            stream_channels: channels,
            time_base: s.time_base,
            out: VecDeque::new(),
            next: None,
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
        let pts = pts.or(self.next);
        let ch = dec.channels() as usize;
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
            _ => "AudioToolbox AAC",
        }
    }

    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return self.decode(None, None) };
        let pts = packet_time(p).map(|t| Timestamp::new(t.value, self.time_base));
        if self.format != AtFormat::Aac {
            if self.dec.is_none() {
                let config =
                    AtAudioConfig { format: self.format, cookie: alac_config(&self.asc), sample_rate: self.stream_rate, channels: self.stream_channels };
                self.dec = Some(AtAudioDecoder::new(&config)?);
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
        if let Some(d) = self.dec.as_mut() {
            d.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
