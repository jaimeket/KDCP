use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// DCP channel slots, SMPTE ST 428-12 / Bv2.1 order (plan §4). Index = slot − 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DcpChannel {
    Left = 0,
    Right = 1,
    Centre = 2,
    Lfe = 3,
    LeftSurround = 4,
    RightSurround = 5,
    HearingImpaired = 6,
    VisuallyImpairedNarration = 7,
    LeftBackSurround = 10,
    RightBackSurround = 11,
    MotionData = 12,
    SyncSignal = 13,
    SignLanguage = 14,
}

impl DcpChannel {
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Speaker position bits of a WAVE_FORMAT_EXTENSIBLE channel mask (the convention Ketkino and
/// FFmpeg use too). Channels appear in a stream in ascending bit order.
pub mod speaker {
    pub const FL: u32 = 0x1;
    pub const FR: u32 = 0x2;
    pub const FC: u32 = 0x4;
    pub const LFE: u32 = 0x8;
    pub const BL: u32 = 0x10;
    pub const BR: u32 = 0x20;
    pub const FLC: u32 = 0x40;
    pub const FRC: u32 = 0x80;
    pub const BC: u32 = 0x100;
    pub const SL: u32 = 0x200;
    pub const SR: u32 = 0x400;
}

/// −3 dB, for a channel split in two or two channels sharing one.
const HALF_POWER: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// The mask FFmpeg assumes for a bare channel count, if it's a usual one.
fn standard_mask(channels: usize) -> Option<u32> {
    use speaker::*;
    Some(match channels {
        1 => FC,
        2 => FL | FR,
        6 => FL | FR | FC | LFE | SL | SR,
        8 => FL | FR | FC | LFE | BL | BR | SL | SR,
        _ => return None,
    })
}

/// A short name for a speaker mask ("5.1", "quad", "7.1"…), or `None` for an unusual one.
pub fn layout_name(mask: u32) -> Option<&'static str> {
    use speaker::*;
    Some(match mask {
        FC => "mono",
        m if m == FL | FR => "stereo",
        m if m == FL | FR | LFE => "2.1",
        m if m == FL | FR | FC => "3.0",
        m if m == FL | FR | BL | BR => "quad",
        m if m == FL | FR | SL | SR => "quad (side)",
        m if m == FL | FR | FC | BL | BR => "5.0 (back)",
        m if m == FL | FR | FC | SL | SR => "5.0",
        m if m == FL | FR | FC | LFE | BL | BR => "5.1 (back)",
        m if m == FL | FR | FC | LFE | SL | SR => "5.1",
        m if m == FL | FR | FC | LFE | BC | SL | SR => "6.1",
        m if m == FL | FR | FC | LFE | BL | BR | SL | SR => "7.1",
        m if m == FL | FR | FC | LFE | FLC | FRC | SL | SR => "7.1 (wide)",
        _ => return None,
    })
}

/// The Audio tab's mapping matrix: `gains[input][output]` (linear), N inputs × M DCP outputs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelMap {
    inputs: usize,
    outputs: usize,
    gains: Vec<f32>,
}

impl ChannelMap {
    /// All-zero matrix: every input muted.
    pub fn silent(inputs: usize, outputs: usize) -> Self {
        ChannelMap {
            inputs,
            outputs,
            gains: vec![0.0; inputs * outputs],
        }
    }

    /// The default mapping from the input channel count alone, assuming FFmpeg's channel order
    /// for the usual counts (mono = C; L R; L R C LFE Ls Rs; L R C LFE BL BR SL SR for 7.1).
    /// Other counts map 1:1.
    pub fn default_for(inputs: usize, outputs: usize) -> Self {
        match standard_mask(inputs) {
            Some(mask) => Self::from_mask(mask, outputs).expect("standard masks are valid"),
            None => {
                let mut map = Self::silent(inputs, outputs);
                for i in 0..inputs.min(outputs) {
                    map.set(i, i, 1.0);
                }
                map
            }
        }
    }

    /// The default mapping for `inputs` channels whose positions may be known (a
    /// WAVE_FORMAT_EXTENSIBLE speaker mask, see [`speaker`]); without a usable mask, by count.
    pub fn for_layout(inputs: usize, mask: Option<u32>, outputs: usize) -> Self {
        mask.filter(|m| m.count_ones() as usize == inputs)
            .and_then(|m| Self::from_mask(m, outputs))
            .unwrap_or_else(|| Self::default_for(inputs, outputs))
    }

    /// Routes each speaker of `mask` (channels in ascending bit order) to its DCP channel: front
    /// to L/C/R, LFE, side to Ls/Rs, back to Lrs/Rrs when there are side channels too (to Ls/Rs
    /// when there are not: quad, 5.1 "back"), back centre to both surrounds at −3 dB. When the
    /// DCP has no slot for the rear surrounds, they fold into Ls/Rs and both halves get −3 dB.
    /// Positions a DCP has no place for (top channels) stay silent. `None` for an empty mask.
    pub fn from_mask(mask: u32, outputs: usize) -> Option<Self> {
        use DcpChannel::*;
        use speaker::*;
        if mask == 0 {
            return None;
        }
        let inputs = mask.count_ones() as usize;
        let mut map = Self::silent(inputs, outputs);
        let sides = mask & (SL | SR) != 0;
        let backs = mask & (BL | BR | BC) != 0;
        let rear_slots = RightBackSurround.index() < outputs;
        // Side and back sharing one surround slot: each gets −3 dB.
        let fold = if sides && backs && !rear_slots {
            HALF_POWER
        } else {
            1.0
        };
        let mut route = |input: usize, ch: DcpChannel, gain: f32| {
            if ch.index() < outputs {
                map.set(input, ch.index(), gain);
            }
        };
        let bits = (0..32).map(|b| 1u32 << b).filter(|b| mask & b != 0);
        for (input, bit) in bits.enumerate() {
            match bit {
                FL | FLC => route(input, Left, 1.0),
                FR | FRC => route(input, Right, 1.0),
                FC => route(input, Centre, 1.0),
                LFE => route(input, Lfe, 1.0),
                SL => route(input, LeftSurround, fold),
                SR => route(input, RightSurround, fold),
                BL if sides && rear_slots => route(input, LeftBackSurround, 1.0),
                BR if sides && rear_slots => route(input, RightBackSurround, 1.0),
                BL => route(input, LeftSurround, fold),
                BR => route(input, RightSurround, fold),
                BC if rear_slots && sides => {
                    route(input, LeftBackSurround, HALF_POWER);
                    route(input, RightBackSurround, HALF_POWER);
                }
                BC => {
                    route(input, LeftSurround, HALF_POWER * fold);
                    route(input, RightSurround, HALF_POWER * fold);
                }
                _ => {}
            }
        }
        Some(map)
    }

    pub fn inputs(&self) -> usize {
        self.inputs
    }

    pub fn outputs(&self) -> usize {
        self.outputs
    }

    pub fn get(&self, input: usize, output: usize) -> f32 {
        self.gains[input * self.outputs + output]
    }

    pub fn set(&mut self, input: usize, output: usize, gain: f32) {
        self.gains[input * self.outputs + output] = gain;
    }

    /// Mixes interleaved `input` (this map's input count) into interleaved DCP channels,
    /// applying an overall `gain` (linear) on top of the matrix.
    pub fn apply(&self, input: &[f32], gain: f32) -> Result<Vec<f32>> {
        if !input.len().is_multiple_of(self.inputs) {
            return Err(Error::Misaligned {
                len: input.len(),
                channels: self.inputs,
            });
        }
        let frames = input.len() / self.inputs;
        let mut out = vec![0.0f32; frames * self.outputs];
        for (src, dst) in input
            .chunks_exact(self.inputs)
            .zip(out.chunks_exact_mut(self.outputs))
        {
            for (i, &s) in src.iter().enumerate() {
                if s == 0.0 {
                    continue;
                }
                let row = &self.gains[i * self.outputs..(i + 1) * self.outputs];
                for (d, &g) in dst.iter_mut().zip(row) {
                    *d += s * g * gain;
                }
            }
        }
        Ok(out)
    }
}

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_maps_to_left_right() {
        let map = ChannelMap::default_for(2, 6);
        let out = map.apply(&[0.5, -0.25], 1.0).unwrap();
        assert_eq!(out, vec![0.5, -0.25, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn mono_goes_to_centre() {
        let out = ChannelMap::default_for(1, 6).apply(&[0.3], 1.0).unwrap();
        assert_eq!(out[DcpChannel::Centre.index()], 0.3);
    }

    #[test]
    fn ffmpeg_71_uses_side_channels_as_surrounds() {
        let map = ChannelMap::default_for(8, 16);
        assert_eq!(map.get(6, DcpChannel::LeftSurround.index()), 1.0); // SL
        assert_eq!(map.get(4, DcpChannel::LeftBackSurround.index()), 1.0); // BL
    }

    #[test]
    fn masks_route_by_position_not_count() {
        use speaker::*;
        // Quad: the back pair are the surrounds (by count, they'd land on C and LFE).
        let quad = ChannelMap::for_layout(4, Some(FL | FR | BL | BR), 6);
        assert_eq!(quad.get(2, DcpChannel::LeftSurround.index()), 1.0);
        assert_eq!(quad.get(3, DcpChannel::RightSurround.index()), 1.0);
        assert_eq!(quad.get(2, DcpChannel::Centre.index()), 0.0);
        // 5.0: no LFE, so Ls/Rs are inputs 3 and 4.
        let five = ChannelMap::for_layout(5, Some(FL | FR | FC | SL | SR), 6);
        assert_eq!(five.get(3, DcpChannel::LeftSurround.index()), 1.0);
        assert_eq!(five.get(3, DcpChannel::Lfe.index()), 0.0);
        // A mask that doesn't fit the count is ignored.
        assert_eq!(
            ChannelMap::for_layout(2, Some(FC), 6),
            ChannelMap::default_for(2, 6)
        );
        assert_eq!(layout_name(FL | FR | BL | BR), Some("quad"));
    }

    #[test]
    fn seven_one_into_five_one_folds_the_rear_surrounds() {
        // A 6-channel DCP has no rear-surround slots: back and side share Ls/Rs at −3 dB each
        // (they used to be dropped).
        let map = ChannelMap::default_for(8, 6);
        let ls = DcpChannel::LeftSurround.index();
        assert!((map.get(4, ls) - HALF_POWER).abs() < 1e-6); // BL
        assert!((map.get(6, ls) - HALF_POWER).abs() < 1e-6); // SL
    }

    #[test]
    fn matrix_mixes_and_applies_gain() {
        let mut map = ChannelMap::silent(2, 3);
        map.set(0, 2, 0.5);
        map.set(1, 2, 0.5); // fold L+R into centre
        let out = map.apply(&[1.0, 0.5], db_to_gain(-6.0206)).unwrap();
        assert!((out[2] - 0.375).abs() < 1e-4, "{out:?}");
    }

    #[test]
    fn rejects_misaligned_input() {
        assert!(ChannelMap::default_for(2, 6).apply(&[0.0; 3], 1.0).is_err());
    }

    #[test]
    fn db_round_trip() {
        assert!((gain_to_db(db_to_gain(-3.0)) + 3.0).abs() < 1e-5);
    }
}
