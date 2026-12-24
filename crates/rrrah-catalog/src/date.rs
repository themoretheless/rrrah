//! Bounded RFC 3339 parsing and civil-date arithmetic.
//!
//! Apple Photos dates are local wall-clock timestamps with an explicit UTC
//! offset (`2023-05-17T09:30:00-04:00`). The catalog stores the UTC instant,
//! the capture offset and the capture-local date, because "which year does
//! this photo belong to" is a question about local time: `23:30 -04:00` is
//! next year in UTC but this year where the photo was taken.
//!
//! The conversion is Howard Hinnant's `days_from_civil` / `civil_from_days`
//! pair, which is exact for the whole `i64` day range we accept (years
//! 1..=9999). Out-of-range input is rejected instead of saturating.
#![allow(clippy::missing_errors_doc)]

use crate::{error::CatalogError, error::manifest_error};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CivilDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl CivilDate {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let year = text.get(0..4)?.parse::<i32>().ok()?;
        let month = text.get(5..7)?.parse::<u8>().ok()?;
        let day = text.get(8..10)?.parse::<u8>().ok()?;
        if !(1..=12).contains(&month) || !(1..=9999).contains(&year) {
            return None;
        }
        if day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Self { year, month, day })
    }

    #[must_use]
    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    #[must_use]
    pub fn days_since_epoch(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    #[must_use]
    pub fn from_days_since_epoch(days: i64) -> Self {
        civil_from_days(days)
    }
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
#[must_use]
pub fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let y = i64::from(y);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
#[must_use]
pub fn civil_from_days(days: i64) -> CivilDate {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    CivilDate {
        year: i32::try_from(y + i64::from(month <= 2)).unwrap_or(0),
        month: u8::try_from(month).unwrap_or(1),
        day: u8::try_from(day).unwrap_or(1),
    }
}

/// A capture instant with the offset that was in force where it was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureTime {
    pub utc_seconds: i64,
    pub offset_seconds: i32,
    pub local: CivilDate,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl CaptureTime {
    /// Parses `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM[:SS[.fff]]Z`,
    /// `...±HH:MM` and `...±HHMM`. A datetime without an offset uses
    /// `fallback_offset_seconds` (Apple's `tzoffset`) so a naive local
    /// timestamp still maps to the right instant.
    pub fn parse(text: &str, fallback_offset_seconds: Option<i64>) -> Option<Self> {
        let text = text.trim();
        let local = CivilDate::parse(text.get(0..10)?)?;
        let rest = &text[10..];
        if rest.is_empty() {
            let offset_clamped = clamp_offset(fallback_offset_seconds.unwrap_or(0));
            let utc_seconds = local.days_since_epoch() * 86_400 - i64::from(offset_clamped);
            return Some(Self {
                utc_seconds,
                offset_seconds: offset_clamped,
                local,
                hour: 0,
                minute: 0,
                second: 0,
            });
        }
        let rest = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
        let (time_part, offset) = split_offset(rest)?;
        let offset_clamped = clamp_offset(match offset {
            Some(value) => value,
            None => fallback_offset_seconds.unwrap_or(0),
        });
        let (hour, minute, second) = parse_time(time_part)?;
        let local_seconds = local.days_since_epoch() * 86_400
            + i64::from(hour) * 3600
            + i64::from(minute) * 60
            + i64::from(second);
        Some(Self {
            utc_seconds: local_seconds - i64::from(offset_clamped),
            offset_seconds: offset_clamped,
            local,
            hour,
            minute,
            second,
        })
    }

    #[must_use]
    pub fn from_utc_seconds(utc_seconds: i64) -> Self {
        let days = utc_seconds.div_euclid(86_400);
        let rest = utc_seconds.rem_euclid(86_400);
        let local = civil_from_days(days);
        let hour = u8::try_from(rest / 3600).unwrap_or(0);
        let minute = u8::try_from(rest % 3600 / 60).unwrap_or(0);
        let second = u8::try_from(rest % 60).unwrap_or(0);
        Self {
            utc_seconds,
            offset_seconds: 0,
            local,
            hour,
            minute,
            second,
        }
    }

    #[must_use]
    pub fn local_date_iso(&self) -> String {
        self.local.iso()
    }

    /// `2023-05-17T09:30:00-04:00`, the form XMP `exif:DateTimeOriginal` uses.
    #[must_use]
    pub fn local_iso(&self) -> String {
        format!(
            "{}T{:02}:{:02}:{:02}{}",
            self.local.iso(),
            self.hour,
            self.minute,
            self.second,
            offset_iso(self.offset_seconds)
        )
    }

    #[must_use]
    pub fn utc_iso(&self) -> String {
        iso_from_utc_seconds(self.utc_seconds)
    }

    #[must_use]
    pub fn year(&self) -> i32 {
        self.local.year
    }

    /// Same wall-clock month/day/time and offset, different year. February 29
    /// clamps to February 28 in a non-leap year; years outside 1..=9999 are
    /// rejected rather than saturating.
    #[must_use]
    pub fn with_year(self, year: i32) -> Option<Self> {
        if !(1..=9999).contains(&year) {
            return None;
        }
        let day = self.local.day.min(days_in_month(year, self.local.month));
        let local = CivilDate {
            year,
            month: self.local.month,
            day,
        };
        let local_seconds = local.days_since_epoch() * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second);
        Some(Self {
            utc_seconds: local_seconds - i64::from(self.offset_seconds),
            offset_seconds: self.offset_seconds,
            local,
            hour: self.hour,
            minute: self.minute,
            second: self.second,
        })
    }
}

fn clamp_offset(seconds: i64) -> i32 {
    i32::try_from(seconds.clamp(-86_400, 86_400)).unwrap_or(0)
}

fn split_offset(rest: &str) -> Option<(&str, Option<i64>)> {
    if let Some(time) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
        return Some((time, Some(0)));
    }
    let Some(position) = rest
        .char_indices()
        .rev()
        .find(|(index, ch)| *index > 0 && (*ch == '+' || *ch == '-'))
        .map(|(index, _)| index)
    else {
        return Some((rest, None));
    };
    let (time, offset) = rest.split_at(position);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let digits = offset.get(1..)?.replace(':', "");
    let (hours, minutes) = match digits.len() {
        2 => (digits.parse::<i64>().ok()?, 0),
        4 => (
            digits.get(0..2)?.parse::<i64>().ok()?,
            digits.get(2..4)?.parse::<i64>().ok()?,
        ),
        _ => return None,
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some((time, Some(sign * (hours * 3600 + minutes * 60))))
}

fn parse_time(text: &str) -> Option<(u8, u8, u8)> {
    let mut parts = text.split(':');
    let hour = parts.next()?.parse::<u8>().ok()?;
    let minute = parts.next()?.parse::<u8>().ok()?;
    let seconds = parts.next()?;
    if parts.next().is_some() || hour > 23 || minute > 59 {
        return None;
    }
    let second = match seconds.split_once('.') {
        Some((whole, fraction)) => {
            if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            whole.parse::<u8>().ok()?
        }
        None => seconds.parse::<u8>().ok()?,
    };
    if second > 59 {
        return None;
    }
    Some((hour, minute, second))
}

#[must_use]
pub fn offset_iso(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let total = i64::from(seconds).abs();
    let hours = total / 3600;
    let minutes = total % 3600 / 60;
    format!("{sign}{hours:02}:{minutes:02}")
}

#[must_use]
pub fn iso_from_utc_seconds(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let date = civil_from_days(days);
    let hour = rest / 3600;
    let minute = rest % 3600 / 60;
    let second = rest % 60;
    format!("{}T{hour:02}:{minute:02}:{second:02}Z", date.iso())
}

/// Wall-clock UTC now, e.g. `2026-12-14T08:15:00Z`.
#[must_use]
pub fn utc_now_iso() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| i64::try_from(duration.as_secs()).unwrap_or(0));
    iso_from_utc_seconds(seconds)
}

/// Parses Apple's `date` and reports the failure against the manifest path.
pub fn parse_manifest_date(
    manifest: &Path,
    uuid: &str,
    date: &str,
    tz_offset: Option<i64>,
) -> Result<CaptureTime, CatalogError> {
    CaptureTime::parse(date, tz_offset).ok_or_else(|| {
        manifest_error(
            manifest,
            format!("asset {uuid}: unsupported capture date {date:?}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip_covers_leap_boundaries() {
        for (year, month, day) in [
            (1970, 1, 1),
            (2000, 2, 29),
            (2023, 12, 31),
            (2024, 3, 1),
            (1900, 3, 1),
            (9999, 12, 31),
        ] {
            let days = days_from_civil(year, month, day);
            let back = civil_from_days(days);
            assert_eq!(back, CivilDate { year, month, day });
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn rejects_impossible_dates() {
        assert!(CivilDate::parse("2023-02-29").is_none());
        assert!(CivilDate::parse("2024-02-29").is_some());
        assert!(CivilDate::parse("2023-13-01").is_none());
        assert!(CivilDate::parse("2023-00-10").is_none());
        assert!(CivilDate::parse("2023-04-31").is_none());
        assert!(CivilDate::parse("23-04-01").is_none());
        assert!(CivilDate::parse("0000-04-01").is_none());
    }

    #[test]
    fn parses_apple_offset_date() {
        let capture = CaptureTime::parse("2023-05-17T09:30:00-04:00", None).unwrap();
        assert_eq!(capture.local.iso(), "2023-05-17");
        assert_eq!(capture.local_iso(), "2023-05-17T09:30:00-04:00");
        assert_eq!(capture.utc_iso(), "2023-05-17T13:30:00Z");
        assert_eq!(capture.offset_seconds, -4 * 3600);
    }

    #[test]
    fn local_year_survives_utc_crossing() {
        let capture = CaptureTime::parse("2023-12-31T23:30:00-05:00", None).unwrap();
        assert_eq!(capture.year(), 2023);
        assert_eq!(capture.utc_iso(), "2024-01-01T04:30:00Z");
        assert_eq!(capture.local_date_iso(), "2023-12-31");
    }

    #[test]
    fn naive_timestamp_uses_manifest_offset() {
        let capture = CaptureTime::parse("2023-05-17T09:30:00", Some(7200)).unwrap();
        assert_eq!(capture.utc_iso(), "2023-05-17T07:30:00Z");
        assert_eq!(capture.offset_seconds, 7200);
        assert_eq!(capture.local_iso(), "2023-05-17T09:30:00+02:00");
    }

    #[test]
    fn accepts_date_only_and_fractional_seconds() {
        let date_only = CaptureTime::parse("1998-07-04", Some(0)).unwrap();
        assert_eq!(date_only.utc_iso(), "1998-07-04T00:00:00Z");
        let fractional = CaptureTime::parse("2021-01-02T03:04:05.987Z", None).unwrap();
        assert_eq!(fractional.second, 5);
        assert_eq!(fractional.utc_iso(), "2021-01-02T03:04:05Z");
        let compact = CaptureTime::parse("2021-01-02T03:04:05+0330", None).unwrap();
        assert_eq!(compact.offset_seconds, 3 * 3600 + 30 * 60);
    }

    #[test]
    fn rejects_malformed_times() {
        assert!(CaptureTime::parse("2023-05-17T25:00:00Z", None).is_none());
        assert!(CaptureTime::parse("2023-05-17T10:61:00Z", None).is_none());
        assert!(CaptureTime::parse("2023-05-17T10:00:60Z", None).is_none());
        assert!(CaptureTime::parse("2023-05-17T10:00:00+99:00", None).is_none());
        assert!(CaptureTime::parse("2023-05-17 10:00:00.", None).is_none());
        assert!(CaptureTime::parse("2023-05-17 T10:00:00Z", None).is_none());
    }

    #[test]
    fn utc_now_is_parseable() {
        let now = utc_now_iso();
        let parsed = CaptureTime::parse(&now, None).unwrap();
        assert_eq!(parsed.offset_seconds, 0);
        assert!(parsed.year() >= 2024);
    }

    #[test]
    fn changing_the_year_keeps_local_time_and_offset() {
        let capture = CaptureTime::parse("2024-02-29T23:30:00-05:00", None).unwrap();
        let moved = capture.with_year(2023).unwrap();
        assert_eq!(moved.local.iso(), "2023-02-28", "leap day clamps");
        assert_eq!(moved.hour, 23);
        assert_eq!(moved.offset_seconds, -5 * 3600);
        assert_eq!(moved.utc_iso(), "2023-03-01T04:30:00Z");
        let moved = capture.with_year(2020).unwrap();
        assert_eq!(moved.local.iso(), "2020-02-29");
        assert!(capture.with_year(0).is_none());
        assert!(capture.with_year(10_000).is_none());
    }

    #[test]
    fn extreme_tzoffset_clamps_before_subtraction() {
        let dt = CaptureTime::parse("2023-05-17T12:00:00", Some(i64::MIN)).unwrap();
        assert_eq!(dt.offset_seconds, -86_400);
        let d = CaptureTime::parse("2023-05-17", Some(i64::MIN)).unwrap();
        assert_eq!(d.offset_seconds, -86_400);
    }
}
