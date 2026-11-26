//! Human-readable byte counts, rates, and durations.

use std::{cmp::Ordering, time::Duration};

const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
const COMPACT_UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
const STEP: f64 = 1024.0;
/// Values at or above this move up a unit, so rounding never prints "1024.0 KiB".
const ROLLOVER: f64 = 1023.95;

/// Scales a magnitude into the largest binary unit that keeps it at or above 1.
fn scale(value: f64) -> (f64, usize) {
    let mut scaled = value.abs();
    let mut unit = 0;
    while scaled >= ROLLOVER && unit < UNITS.len() - 1 {
        scaled /= STEP;
        unit += 1;
    }
    (scaled, unit)
}

/// Formats a byte count: `1536.0` becomes `"1.5 KiB"`.
#[must_use]
pub fn bytes(n: f64) -> String {
    let (scaled, unit) = scale(n);
    let sign = if n < 0.0 { "-" } else { "" };
    if unit == 0 {
        format!("{sign}{scaled:.0} B")
    } else {
        format!("{sign}{scaled:.1} {}", UNITS[unit])
    }
}

/// Formats a byte rate: `1536.0` becomes `"1.5 KiB/s"`.
#[must_use]
pub fn rate(bytes_per_sec: f64) -> String {
    format!("{}/s", bytes(bytes_per_sec))
}

/// Formats a magnitude in at most six characters for tight columns: `"1.5K"`, `"120M"`.
#[must_use]
pub fn compact(n: f64) -> String {
    let (scaled, unit) = scale(n);
    if unit == 0 {
        format!("{scaled:.0}B")
    } else if scaled >= 100.0 {
        format!("{scaled:.0}{}", COMPACT_UNITS[unit])
    } else {
        format!("{scaled:.1}{}", COMPACT_UNITS[unit])
    }
}

/// Formats a size change with an explicit sign: `"+4.0 KiB"`, `"-12 B"`, `"±0"`.
#[must_use]
pub fn signed_bytes(delta: i64) -> String {
    match delta.cmp(&0) {
        Ordering::Greater => format!("+{}", bytes(delta as f64)),
        Ordering::Less => bytes(delta as f64),
        Ordering::Equal => "±0".to_owned(),
    }
}

/// Formats how long ago something happened: `"now"`, `"42s"`, `"3m"`, `"2h"`.
#[must_use]
pub fn ago(elapsed: Duration) -> String {
    match elapsed.as_secs() {
        0 => "now".to_owned(),
        s @ 1..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m", s / 60),
        s => format!("{}h", s / 3600),
    }
}

/// Shortens `text` to at most `max` characters by eliding its start: `"…/deep/dir"`.
///
/// Paths are most recognisable by their tail, so that is the part kept.
#[must_use]
pub fn truncate_left(text: &str, max: usize) -> String {
    let len = text.chars().count();
    if len <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let tail: String = text.chars().skip(len - (max - 1)).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_picks_the_largest_unit_that_stays_above_one() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(1023.0), "1023 B");
        assert_eq!(bytes(1536.0), "1.5 KiB");
        assert_eq!(bytes(3.0 * 1024.0 * 1024.0), "3.0 MiB");
        assert_eq!(bytes(-2048.0), "-2.0 KiB");
        assert_eq!(bytes(1023.97 * 1024.0), "1.0 MiB");
    }

    #[test]
    fn rate_appends_per_second() {
        assert_eq!(rate(1536.0), "1.5 KiB/s");
    }

    #[test]
    fn compact_never_exceeds_six_characters() {
        for n in [
            0.0,
            9.0,
            999.0,
            1023.0,
            1536.0,
            99.9 * 1024.0,
            1023.9 * 1024.0,
            5e12,
            9e15,
        ] {
            let text = compact(n);
            assert!(text.chars().count() <= 6, "{n} formatted as {text:?}");
        }
        assert_eq!(compact(1536.0), "1.5K");
        assert_eq!(compact(150.0 * 1024.0 * 1024.0), "150M");
    }

    #[test]
    fn signed_bytes_always_shows_direction() {
        assert_eq!(signed_bytes(4096), "+4.0 KiB");
        assert_eq!(signed_bytes(-12), "-12 B");
        assert_eq!(signed_bytes(0), "±0");
    }

    #[test]
    fn ago_uses_the_coarsest_whole_unit() {
        assert_eq!(ago(Duration::from_millis(400)), "now");
        assert_eq!(ago(Duration::from_secs(42)), "42s");
        assert_eq!(ago(Duration::from_secs(185)), "3m");
        assert_eq!(ago(Duration::from_secs(7300)), "2h");
    }

    #[test]
    fn truncate_left_keeps_the_tail() {
        assert_eq!(truncate_left("src/ui", 10), "src/ui");
        assert_eq!(truncate_left("very/deep/directory", 10), "…directory");
        assert_eq!(truncate_left("ünïcødé/path", 5), "…path");
        assert_eq!(truncate_left("abc", 0), "");
        assert_eq!(truncate_left("very/deep/directory", 10).chars().count(), 10);
    }
}
