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

    /// The default mapping DCP-o-matic would guess from the input channel count, assuming
    /// FFmpeg's channel order (L R C LFE BL BR SL SR for 7.1). Unknown layouts map 1:1.
    pub fn default_for(inputs: usize, outputs: usize) -> Self {
        use DcpChannel::*;
        let mut map = Self::silent(inputs, outputs);
        let route: Vec<DcpChannel> = match inputs {
            1 => vec![Centre],
            2 => vec![Left, Right],
            6 => vec![Left, Right, Centre, Lfe, LeftSurround, RightSurround],
            8 => vec![
                Left,
                Right,
                Centre,
                Lfe,
                LeftBackSurround,
                RightBackSurround,
                LeftSurround,
                RightSurround,
            ],
            _ => {
                for i in 0..inputs.min(outputs) {
                    map.set(i, i, 1.0);
                }
                return map;
            }
        };
        for (input, ch) in route.into_iter().enumerate() {
            if ch.index() < outputs {
                map.set(input, ch.index(), 1.0);
            }
        }
        map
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
