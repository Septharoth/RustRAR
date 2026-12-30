//! Conversions between the clocks archives use.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn from_unix(seconds: i64, nanos: u32) -> Option<SystemTime> {
    let base = if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    };
    base?.checked_add(Duration::from_nanos(nanos as u64))
}

pub fn to_unix(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs_f64().ceil() as i64),
    }
}

const FILETIME_EPOCH: i64 = 11_644_473_600;

pub fn from_filetime(ticks: u64) -> Option<SystemTime> {
    if ticks == 0 {
        return None;
    }
    from_unix((ticks / 10_000_000) as i64 - FILETIME_EPOCH, (ticks % 10_000_000) as u32 * 100)
}

pub fn to_filetime(time: SystemTime) -> u64 {
    let ticks = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128 / 100,
        Err(e) => -(e.duration().as_nanos() as i128 / 100),
    };
    (ticks + FILETIME_EPOCH as i128 * 10_000_000).max(0) as u64
}

/// DOS date and time, which are local.
pub fn from_dos(date: u16, time: u16) -> Option<SystemTime> {
    let day = NaiveDate::from_ymd_opt(1980 + (date >> 9) as i32, (date >> 5 & 15) as u32, (date & 31) as u32)?;
    let naive = day.and_hms_opt((time >> 11) as u32, (time >> 5 & 63) as u32, (time & 31) as u32 * 2)?;
    from_local(naive)
}

pub fn from_local(naive: NaiveDateTime) -> Option<SystemTime> {
    // Skipped by a daylight saving change: read it as standard time.
    let local = Local.from_local_datetime(&naive);
    local
        .earliest()
        .or_else(|| Local.from_local_datetime(&(naive + chrono::Duration::hours(1))).earliest())
        // Not `SystemTime::from`, which panics before 1601 on Windows.
        .and_then(|t| from_unix(t.timestamp(), t.timestamp_subsec_nanos()))
}

pub fn local(time: SystemTime) -> DateTime<Local> {
    DateTime::<Utc>::from(time).with_timezone(&Local)
}

/// `2026-12-29 17:03`, or blank.
pub fn short(time: Option<SystemTime>) -> String {
    time.map(|t| local(t).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

pub fn long(time: Option<SystemTime>) -> String {
    time.map(|t| local(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

/// Parses the `YYYYMMDDHHMMSS` of `-ta`/`-tb`, where the time and any separators are optional.
pub fn parse_date(text: &str) -> Option<SystemTime> {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    let num = |range: std::ops::Range<usize>, default: u32| match digits.get(range) {
        Some(s) => s.parse().ok(),
        None => Some(default),
    };
    let day = NaiveDate::from_ymd_opt(num(0..4, 0).filter(|y| *y >= 1601)? as i32, num(4..6, 1)?, num(6..8, 1)?)?;
    from_local(day.and_hms_opt(num(8..10, 0)?, num(10..12, 0)?, num(12..14, 0)?)?)
}

/// Parses the `<n>d<n>h<n>m<n>s` of `-tn`/`-to`.
pub fn parse_age(text: &str) -> Option<Duration> {
    let mut seconds = 0u64;
    let mut number = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c.to_ascii_lowercase() {
            'd' => 86400,
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        seconds = number.parse::<u64>().ok()?.checked_mul(unit)?.checked_add(seconds)?;
        number.clear();
    }
    number.is_empty().then(|| Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_round_trips() {
        let t = from_unix(1_700_000_000, 123_456_700).unwrap();
        assert_eq!(from_filetime(to_filetime(t)), Some(t));
    }
    #[test]
    fn dates_and_ages() {
        assert_eq!(local(parse_date("20240229").unwrap()).format("%F %T").to_string(), "2024-02-29 00:00:00");
        assert_eq!(parse_date("20241301"), None);
        assert_eq!(parse_date("x"), None);
        assert_eq!(parse_age("99999999999999999999d"), None);
        assert_eq!(parse_age("999999999999999999d"), None);
        assert_eq!(parse_age("1d2h"), Some(Duration::from_secs(93600)));
        assert_eq!(parse_age("5"), None);
    }
}
