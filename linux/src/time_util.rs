//! Wall-clock helpers without external date dependencies.
//!
//! The dependency budget forbids a date-time crate, so UTC civil dates are
//! computed from Unix milliseconds with Howard Hinnant's `civil_from_days`
//! algorithm. File names and log stamps use UTC and say so; local time would
//! require parsing `TZ`, which is out of scope for v1.

/// Broken-down UTC date and time.
///
/// Field names carry the units because the values are used in strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CivilDateTime {
    /// Year, for example `2026`.
    pub year: i64,
    /// Month, 1..=12.
    pub month: u32,
    /// Day of month, 1..=31.
    pub day: u32,
    /// Hour, 0..=23.
    pub hour: u32,
    /// Minute, 0..=59.
    pub minute: u32,
    /// Second, 0..=59.
    pub second: u32,
    /// Millisecond, 0..=999.
    pub millisecond: u32,
}

/// Converts days since the Unix epoch to a civil (year, month, day) triple.
///
/// See Howard Hinnant, "chrono-Compatible Low-Level Date Algorithms".
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Converts a Unix time in milliseconds to a UTC civil date and time.
///
/// # Panics
///
/// Panics only on internal arithmetic failure, which cannot happen for any
/// timestamp representable in `i64` milliseconds.
#[must_use]
pub fn civil_from_epoch_millis(epoch_millis: i64) -> CivilDateTime {
    assert!(epoch_millis >= 0, "pre-1970 timestamps are unsupported");
    let days = epoch_millis / 86_400_000;
    let millis_of_day = epoch_millis % 86_400_000;
    let (year, month, day) = civil_from_days(days);
    CivilDateTime {
        year,
        month,
        day,
        hour: (millis_of_day / 3_600_000) as u32,
        minute: (millis_of_day % 3_600_000 / 60_000) as u32,
        second: (millis_of_day % 60_000 / 1000) as u32,
        millisecond: (millis_of_day % 1000) as u32,
    }
}

/// Reads the wall clock as Unix milliseconds.
///
/// Returns `None` if the system clock is before the Unix epoch, which would
/// indicate a broken host; callers log and fall back to zero.
#[must_use]
pub fn epoch_millis_now() -> Option<i64> {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
}

/// Formats a civil date and time as `YYYYMMDD_HHMMSS`, used by file names.
#[must_use]
pub fn format_compact(date_time: &CivilDateTime) -> String {
    format!(
        "{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}",
        year = date_time.year,
        month = date_time.month,
        day = date_time.day,
        hour = date_time.hour,
        minute = date_time.minute,
        second = date_time.second
    )
}

/// Formats a civil date and time as `HH:MM:SS.mmm`, used by log stamps.
#[must_use]
pub fn format_clock(date_time: &CivilDateTime) -> String {
    format!(
        "{hour:02}:{minute:02}:{second:02}.{millisecond:03}",
        hour = date_time.hour,
        minute = date_time.minute,
        second = date_time.second,
        millisecond = date_time.millisecond
    )
}

#[cfg(test)]
mod tests {
    use super::{civil_from_epoch_millis, format_clock, format_compact};

    #[test]
    fn epoch_zero_is_1970() {
        let date_time = civil_from_epoch_millis(0);
        assert_eq!(date_time.year, 1970);
        assert_eq!(date_time.month, 1);
        assert_eq!(date_time.day, 1);
    }

    #[test]
    fn known_timestamp_matches_utc() {
        // 2026-11-27 13:45:06.250 UTC.
        let date_time = civil_from_epoch_millis(1_798_525_506_250);
        assert_eq!(date_time.year, 2026);
        assert_eq!(date_time.month, 11);
        assert_eq!(date_time.day, 27);
        assert_eq!(date_time.hour, 13);
        assert_eq!(date_time.minute, 45);
        assert_eq!(date_time.second, 6);
        assert_eq!(date_time.millisecond, 250);
        assert_eq!(format_compact(&date_time), "20261127_134506");
        assert_eq!(format_clock(&date_time), "13:45:06.250");
    }

    #[test]
    fn leap_day_round_trips() {
        // 2024-02-29 23:59:59 UTC.
        let date_time = civil_from_epoch_millis(1_709_251_199_000);
        assert_eq!(date_time.month, 2);
        assert_eq!(date_time.day, 29);
        assert_eq!(date_time.hour, 23);
        assert_eq!(date_time.minute, 59);
    }
}
