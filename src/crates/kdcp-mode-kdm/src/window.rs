//! KDM validity windows typed in a screen's local time.

use kdcp_core::Timestamp;

/// Parses `YYYY-MM-DD HH:MM` (or `YYYY-MM-DD`, meaning 00:00) as local time at
/// `offset_minutes` east of UTC and returns the UTC instant.
pub fn parse_local(text: &str, offset_minutes: i32) -> Option<Timestamp> {
    let t = text.trim().replace('T', " ");
    let (date, time) = t.split_once(' ').unwrap_or((t.as_str(), "00:00"));
    let time = if time.len() == 5 {
        format!("{time}:00")
    } else {
        time.to_string()
    };
    let utc = Timestamp::parse_iso8601(&format!("{date}T{time}+00:00"))?;
    Some(utc.add_seconds(-(offset_minutes as i64) * 60))
}

/// The inverse: a UTC instant shown as local `YYYY-MM-DD HH:MM`.
pub fn format_local(t: Timestamp, offset_minutes: i32) -> String {
    let (y, mo, d, h, mi, _) = t.add_seconds(offset_minutes as i64 * 60).to_utc();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// `+HH:MM` style label for an offset.
pub fn offset_label(offset_minutes: i32) -> String {
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let m = offset_minutes.abs();
    format!("UTC{sign}{:02}:{:02}", m / 60, m % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_times_convert_both_ways() {
        // 09:00 in Paris (UTC+2 in summer) is 07:00 UTC.
        let t = parse_local("2026-07-01 09:00", 120).unwrap();
        assert_eq!(t, Timestamp::from_utc(2026, 7, 1, 7, 0, 0));
        assert_eq!(format_local(t, 120), "2026-07-01 09:00");
        // Date only is local midnight; west-of-UTC offsets work too.
        assert_eq!(
            parse_local("2026-07-01", -300).unwrap(),
            Timestamp::from_utc(2026, 7, 1, 5, 0, 0)
        );
        assert!(parse_local("tomorrow", 0).is_none());
        assert_eq!(offset_label(-210), "UTC-03:30");
        assert_eq!(offset_label(0), "UTC+00:00");
    }
}
