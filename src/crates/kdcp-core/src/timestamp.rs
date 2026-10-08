use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// A UTC date and time to the second: MXF timestamps, CPL/PKL `IssueDate`, KDM windows.
///
/// Kept dependency-free on purpose. Tests pass fixed values so output is reproducible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    /// Seconds since 1970-01-01T00:00:00Z.
    unix: i64,
}

impl Timestamp {
    pub fn now() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Timestamp { unix: secs }
    }

    pub const fn from_unix(unix: i64) -> Self {
        Timestamp { unix }
    }

    pub const fn unix(self) -> i64 {
        self.unix
    }

    /// Builds from calendar fields (proleptic Gregorian, UTC). No validation beyond ranges.
    pub fn from_utc(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> Self {
        let days = days_from_civil(year, month, day);
        Timestamp {
            unix: days * 86_400 + (hour * 3600 + min * 60 + sec) as i64,
        }
    }

    /// `(year, month, day, hour, minute, second)` in UTC.
    pub fn to_utc(self) -> (i32, u32, u32, u32, u32, u32) {
        let days = self.unix.div_euclid(86_400);
        let secs = self.unix.rem_euclid(86_400) as u32;
        let (y, m, d) = civil_from_days(days);
        (y, m, d, secs / 3600, secs / 60 % 60, secs % 60)
    }

    pub fn add_seconds(self, seconds: i64) -> Self {
        Timestamp {
            unix: self.unix + seconds,
        }
    }
}

impl Timestamp {
    /// Parses ISO 8601 as DCP XML uses it: `YYYY-MM-DDTHH:MM:SS` plus `Z` or `±HH:MM`,
    /// with optional fractional seconds (ignored).
    pub fn parse_iso8601(s: &str) -> Option<Self> {
        let s = s.trim();
        let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<u32>().ok();
        let (y, mo, d) = (s.get(0..4)?.parse::<i32>().ok()?, num(5..7)?, num(8..10)?);
        let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
        if s.get(4..5)? != "-"
            || !s.get(10..11)?.eq_ignore_ascii_case("T")
            || mo == 0
            || mo > 12
            || d == 0
            || d > 31
        {
            return None;
        }
        let mut rest = &s[19..];
        if let Some(frac) = rest.strip_prefix('.') {
            rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
        }
        let offset = match rest {
            "" | "Z" | "z" => 0,
            _ => {
                let sign = match rest.get(0..1)? {
                    "+" => 1,
                    "-" => -1,
                    _ => return None,
                };
                let oh: i64 = rest.get(1..3)?.parse().ok()?;
                let om: i64 = rest.get(4..6)?.parse().ok()?;
                sign * (oh * 3600 + om * 60)
            }
        };
        Some(Timestamp::from_utc(y, mo, d, h, mi, sec).add_seconds(-offset))
    }
}

impl serde::Serialize for Timestamp {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Timestamp {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Timestamp::parse_iso8601(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid timestamp {s:?}")))
    }
}

impl fmt::Display for Timestamp {
    /// ISO 8601 with an explicit offset, as DCP XML uses: `2026-10-08T14:35:40+00:00`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (y, mo, d, h, mi, s) = self.to_utc();
        write!(f, "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+00:00")
    }
}

// Howard Hinnant's civil-date algorithms (public domain).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as i32, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_formats() {
        let t = Timestamp::from_utc(2026, 10, 8, 14, 35, 40);
        assert_eq!(t.to_string(), "2026-10-08T14:35:40+00:00");
        assert_eq!(t.to_utc(), (2026, 10, 8, 14, 35, 40));
        assert_eq!(
            Timestamp::from_unix(0).to_string(),
            "1970-01-01T00:00:00+00:00"
        );
        assert_eq!(
            Timestamp::from_utc(2000, 2, 29, 0, 0, 0)
                .add_seconds(86_400)
                .to_utc()
                .1,
            3
        );
    }

    #[test]
    fn parses_iso8601_with_offsets() {
        let t = Timestamp::from_utc(2026, 10, 8, 14, 35, 40);
        assert_eq!(
            Timestamp::parse_iso8601("2026-10-08T14:35:40+00:00"),
            Some(t)
        );
        assert_eq!(Timestamp::parse_iso8601("2026-10-08T14:35:40Z"), Some(t));
        assert_eq!(
            Timestamp::parse_iso8601("2026-10-08T16:35:40.123+02:00"),
            Some(t)
        );
        assert_eq!(
            Timestamp::parse_iso8601("2026-10-08T09:35:40-05:00"),
            Some(t)
        );
        assert_eq!(Timestamp::parse_iso8601("2026-13-08T09:35:40Z"), None);
        assert_eq!(Timestamp::parse_iso8601("garbage"), None);
    }

    #[test]
    fn known_unix_time() {
        assert_eq!(
            Timestamp::from_utc(2026, 1, 1, 0, 0, 0).unix(),
            1_767_225_600
        );
    }
}
