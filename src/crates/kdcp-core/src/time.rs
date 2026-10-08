use std::fmt;
use std::ops::{Add, Sub};

use serde::{Deserialize, Serialize};

use crate::{Error, FrameRate, Result};

/// A position or duration on the DCP timeline, counted in frames at the DCP's frame rate.
///
/// The rate is not stored: a film has exactly one DCP rate, and keeping it out of this type
/// keeps arithmetic cheap. Convert with the rate at the boundaries (UI, XML, audio).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct DcpTime(i64);

impl DcpTime {
    pub const ZERO: DcpTime = DcpTime(0);

    pub const fn from_frames(frames: i64) -> Self {
        DcpTime(frames)
    }

    pub const fn frames(self) -> i64 {
        self.0
    }

    /// Nearest frame to `seconds` at `rate`.
    pub fn from_seconds(seconds: f64, rate: FrameRate) -> Self {
        DcpTime((seconds * rate.fps() as f64).round() as i64)
    }

    pub fn to_seconds(self, rate: FrameRate) -> f64 {
        self.0 as f64 / rate.fps() as f64
    }

    pub fn to_timecode(self, rate: FrameRate) -> Timecode {
        Timecode::from_dcp_time(self, rate)
    }
}

impl Add for DcpTime {
    type Output = DcpTime;
    fn add(self, rhs: DcpTime) -> DcpTime {
        DcpTime(self.0 + rhs.0)
    }
}

impl Sub for DcpTime {
    type Output = DcpTime;
    fn sub(self, rhs: DcpTime) -> DcpTime {
        DcpTime(self.0 - rhs.0)
    }
}

/// A non-drop-frame SMPTE timecode, `HH:MM:SS:FF`, at a DCP frame rate.
///
/// DCP rates are all integers, so drop-frame never applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Timecode {
    pub hours: u32,
    pub minutes: u32,
    pub seconds: u32,
    pub frames: u32,
    pub rate: FrameRate,
}

impl Timecode {
    /// Converts a non-negative time; negative times clamp to `00:00:00:00`.
    pub fn from_dcp_time(t: DcpTime, rate: FrameRate) -> Self {
        let fps = rate.fps() as i64;
        let total = t.frames().max(0);
        let secs = total / fps;
        Timecode {
            hours: (secs / 3600) as u32,
            minutes: (secs / 60 % 60) as u32,
            seconds: (secs % 60) as u32,
            frames: (total % fps) as u32,
            rate,
        }
    }

    pub fn to_dcp_time(self) -> DcpTime {
        let secs = self.hours as i64 * 3600 + self.minutes as i64 * 60 + self.seconds as i64;
        DcpTime(secs * self.rate.fps() as i64 + self.frames as i64)
    }

    /// Parses `HH:MM:SS:FF` (also accepts `;` or `.` before the frames field).
    pub fn parse(s: &str, rate: FrameRate) -> Result<Self> {
        let bad = || Error::InvalidTimecode(s.to_string());
        let parts: Vec<&str> = s.trim().split([':', ';', '.']).collect();
        let [h, m, sec, f] = parts.as_slice() else {
            return Err(bad());
        };
        let num = |p: &str| p.parse::<u32>().map_err(|_| bad());
        let tc = Timecode {
            hours: num(h)?,
            minutes: num(m)?,
            seconds: num(sec)?,
            frames: num(f)?,
            rate,
        };
        if tc.minutes >= 60 || tc.seconds >= 60 || tc.frames >= rate.fps() {
            return Err(bad());
        }
        Ok(tc)
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02}:{:02}:{:02}:{:02}",
            self.hours, self.minutes, self.seconds, self.frames
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecode_round_trips() {
        for rate in FrameRate::ALL {
            for frames in [0, 1, rate.fps() as i64 - 1, 86_399, 3_600 * 60 * 2 + 17] {
                let t = DcpTime::from_frames(frames);
                let tc = t.to_timecode(rate);
                assert_eq!(tc.to_dcp_time(), t, "{rate} fps, {frames} frames");
                assert_eq!(Timecode::parse(&tc.to_string(), rate).unwrap(), tc);
            }
        }
    }

    #[test]
    fn formats_timecode() {
        let tc = DcpTime::from_frames(24 * 3661 + 5).to_timecode(FrameRate::FPS_24);
        assert_eq!(tc.to_string(), "01:01:01:05");
    }

    #[test]
    fn rejects_bad_timecodes() {
        let r = FrameRate::FPS_25;
        for s in [
            "",
            "1:2:3",
            "00:00:00:25",
            "00:60:00:00",
            "aa:00:00:00",
            "00:00:00:00:00",
        ] {
            assert!(Timecode::parse(s, r).is_err(), "{s:?}");
        }
        assert!(Timecode::parse("00:00:10;12", r).is_ok());
    }

    #[test]
    fn seconds_conversion() {
        let t = DcpTime::from_seconds(2.5, FrameRate::FPS_24);
        assert_eq!(t.frames(), 60);
        assert_eq!(t.to_seconds(FrameRate::FPS_24), 2.5);
        assert_eq!((t - DcpTime::from_frames(10) + DcpTime::ZERO).frames(), 50);
    }
}
