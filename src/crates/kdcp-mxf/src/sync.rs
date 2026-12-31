//! The synchronisation signal of immersive audio DCPs (SMPTE ST 430-12): a tone in sound
//! channel 14 that tells an outside processor which edit unit of which sound file is playing.
//!
//! Every edit unit holds one to four 125-bit (24 fps) packets. A 0 is half a sine cycle at
//! 6 kHz and a 1 a whole cycle at 12 kHz, so all bits last equally long and the wave never jumps.
//!
//! ST 430-12 (6.2.6) counts the sync word in the CRC; asdcplib and libdcp, which DCPs in cinemas
//! are made with, start after it. We write what they write and read both.
//!
//! The signal names the sound file it is in, so a new file made from an old one's samples
//! needs a new signal: see [`SyncSignal::fill`].

use kdcp_core::{FrameRate, Uuid};

use crate::iab::rate_code;

/// 0-based sound channel (channel 14).
pub const CHANNEL: usize = 13;
const SYNC_WORD: u16 = 0x4d56;
const BITS_PER_SECOND: u32 = 12_000;
/// Sync word, codes, id part, edit unit index and CRC.
const PACKET_BYTES: usize = 12;
const PEAK: f64 = 0.1;

/// Packets per edit unit: a whole id (four packets) takes 1/24 to 1/30 s at any rate.
fn packets_per_unit(fps: u32) -> usize {
    match fps {
        ..=30 => 4,
        31..=60 => 2,
        _ => 1,
    }
}

/// x¹⁶ + x¹² + x⁵ + 1, from zero.
fn crc(data: &[u8]) -> u16 {
    data.iter().fold(0, |mut c, b| {
        c ^= u16::from(*b) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                c << 1 ^ 0x1021
            } else {
                c << 1
            };
        }
        c
    })
}

fn packet(rate: u8, id: Uuid, unit: u64, part: usize) -> [u8; PACKET_BYTES] {
    let mut p = [0; PACKET_BYTES];
    p[..2].copy_from_slice(&SYNC_WORD.to_be_bytes());
    p[2] = rate << 4 | part as u8;
    p[3..7].copy_from_slice(&id.as_bytes()[part * 4..][..4]);
    p[7..10].copy_from_slice(&(unit as u32).to_be_bytes()[1..]);
    let c = crc(&p[2..10]);
    p[10..].copy_from_slice(&c.to_be_bytes());
    p
}

/// Generates the signal of one sound file, edit unit by edit unit from its first.
pub struct SyncSignal {
    id: Uuid,
    fps: u32,
    rate: u8,
    /// Samples per bit: 4 at 48 kHz, 8 at 96 kHz.
    step: usize,
    unit: u64,
    /// The next bit starts with a negative half.
    negative: bool,
}

impl SyncSignal {
    /// For the sound file `id`. `None` if the standard has no signal at this rate.
    pub fn new(id: Uuid, fps: FrameRate, sample_rate: u32) -> Option<Self> {
        Some(SyncSignal {
            id,
            fps: fps.fps(),
            rate: rate_code(fps)?,
            step: match sample_rate {
                48_000 | 96_000 => (sample_rate / BITS_PER_SECOND) as usize,
                _ => return None,
            },
            unit: 0,
            negative: false,
        })
    }

    /// The next edit unit's samples, as fractions of full scale.
    fn next_unit(&mut self) -> Vec<f64> {
        let packets = packets_per_unit(self.fps);
        let bits = (BITS_PER_SECOND / self.fps) as usize / packets;
        let mut out = Vec::with_capacity(packets * bits * self.step);
        for n in 0..packets {
            let part = (self.unit as usize * packets + n) % 4;
            let data = packet(self.rate, self.id, self.unit, part);
            for i in 0..bits {
                // Reserved and remaining bits are zero.
                let one = data.get(i / 8).is_some_and(|b| b >> (7 - i % 8) & 1 == 1);
                let halves = if one { 2.0 } else { 1.0 };
                let sign = if self.negative { -PEAK } else { PEAK };
                out.extend((0..self.step).map(|s| {
                    let t = (s as f64 + 0.5) / self.step as f64;
                    sign * (std::f64::consts::PI * halves * t).sin()
                }));
                self.negative ^= !one;
            }
        }
        self.unit += 1;
        out
    }

    /// Writes the next edit unit into channel 14 of `pcm`: one edit unit of interleaved 24-bit
    /// little-endian samples.
    pub fn fill(&mut self, pcm: &mut [u8], channels: usize) {
        let samples = self.next_unit();
        debug_assert_eq!(pcm.len(), samples.len() * channels * 3);
        for (frame, v) in pcm.chunks_exact_mut(channels * 3).zip(samples) {
            let v = (v * 8_388_607.0).round() as i32;
            frame[CHANNEL * 3..][..3].copy_from_slice(&v.to_le_bytes()[..3]);
        }
    }
}

/// What one edit unit's signal says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncUnit {
    pub fps_code: u8,
    /// The edit unit's number in its sound file (modulo 2²⁴).
    pub unit: u32,
    /// Which quarter of the sound file's id the first packet holds, and that quarter.
    pub part: usize,
    pub id_part: [u8; 4],
}

impl SyncUnit {
    /// Reads the packet at the start of one edit unit of interleaved 24-bit little-endian `pcm`.
    /// `None` if channel 14 has no intact sync packet there.
    pub fn read(pcm: &[u8], channels: usize, sample_rate: u32) -> Option<SyncUnit> {
        let step = (sample_rate / BITS_PER_SECOND) as usize;
        if channels <= CHANNEL || step < 4 {
            return None;
        }
        // The first and last quarters of a bit: the same sign for a 0, opposite for a 1.
        let sample = |i: usize| -> Option<i32> {
            let b = pcm.get((i * channels + CHANNEL) * 3..)?.get(..3)?;
            Some(i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8)
        };
        let mut data = [0u8; PACKET_BYTES];
        for bit in 0..PACKET_BYTES * 8 {
            let (a, z) = (sample(bit * step)?, sample((bit + 1) * step - 1)?);
            if a == 0 || z == 0 {
                return None;
            }
            data[bit / 8] |= u8::from((a < 0) != (z < 0)) << (7 - bit % 8);
        }
        let ok = data[..2] == SYNC_WORD.to_be_bytes()
            && [2, 0]
                .iter()
                .any(|from| data[10..] == crc(&data[*from..10]).to_be_bytes());
        ok.then(|| SyncUnit {
            fps_code: data[2] >> 4,
            unit: u32::from_be_bytes([0, data[7], data[8], data[9]]),
            part: (data[2] & 3) as usize,
            id_part: [data[3], data[4], data[5], data[6]],
        })
    }

    /// Whether this is what edit unit `unit` of the sound file `id` should carry.
    pub fn matches(&self, id: Uuid, unit: u64, fps: FrameRate) -> bool {
        Some(self.fps_code) == rate_code(fps)
            && u64::from(self.unit) == unit & 0xff_ffff
            && id.as_bytes()[self.part * 4..][..4] == self.id_part
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_is_the_xmodem_one() {
        assert_eq!(crc(b"123456789"), 0x31c3);
    }

    #[test]
    fn samples_are_the_standards_table() {
        // "0100 1101…": the first bits of the sync word, ST 430-12 figure 2.
        let mut s = SyncSignal::new(Uuid::nil(), FrameRate::FPS_24, 48_000).unwrap();
        let got: Vec<f64> = s.next_unit()[..12]
            .iter()
            .map(|v| (v * 1000.0).round() / 1000.0)
            .collect();
        let zero = [0.038, 0.092, 0.092, 0.038];
        let one = [-0.071, -0.071, 0.071, 0.071];
        let next = [-0.038, -0.092, -0.092, -0.038];
        assert_eq!(got, [zero, one, next].concat());
        let mut s = SyncSignal::new(Uuid::nil(), FrameRate::FPS_24, 96_000).unwrap();
        assert!((s.next_unit()[3] - 0.098).abs() < 0.0005);
    }

    #[test]
    fn reads_what_it_writes_at_every_rate() {
        let id = Uuid::from_u128(0x0123_4567_89ab_cdef_0f1e_2d3c_4b5a_6978);
        for fps in [24, 25, 30, 48, 50, 60] {
            let fps = FrameRate::new(fps).unwrap();
            for rate in [48_000, 96_000] {
                let n = fps.samples_per_frame(rate).unwrap() as usize;
                let mut s = SyncSignal::new(id, fps, rate).unwrap();
                let mut seen = [false; 4];
                for unit in 0..8 {
                    let mut pcm = vec![7u8; n * 16 * 3];
                    s.fill(&mut pcm, 16);
                    let got = SyncUnit::read(&pcm, 16, rate).unwrap();
                    assert!(got.matches(id, unit, fps), "{got:?}");
                    assert!(!got.matches(id, unit + 1, fps));
                    assert!(!got.matches(Uuid::nil(), unit, fps));
                    seen[got.part] = true;
                    // The other channels are untouched.
                    assert!(
                        pcm.chunks(48)
                            .all(|f| f[..39] == [7; 39] && f[42..] == [7; 6])
                    );
                    pcm[(rate as usize / 12_000 * 16 + CHANNEL) * 3 + 2] ^= 0x80;
                    assert_eq!(SyncUnit::read(&pcm, 16, rate), None, "damaged");
                }
                // Up to 30 fps every unit starts with part 0; from 48 fps with 0 or 2.
                assert_eq!(seen, [true, false, fps.fps() > 30, false]);
            }
        }
        assert_eq!(SyncUnit::read(&vec![0; 2000 * 48], 16, 48_000), None);
        assert_eq!(SyncUnit::read(&[1; 9000], 6, 48_000), None);
    }
}
