//! The clock and the sleep of caw: the seams of the usage-limit wait (`datetime`, `time.sleep`).
//!
//! Python reads the reset time of a limit message as a wall clock of a zone (`datetime.now(ZoneInfo(..))`)
//! and subtracts two datetimes of that one zone, which is plain wall-clock arithmetic (no DST rule). The
//! code here does the same with naive times: chrono-tz gives the zone's wall clock of the instant.

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};

use crate::deps::caw::CawError;

/// A wall clock reading (a naive `datetime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WallTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub microsecond: u32,
}

impl WallTime {
    fn from_naive(naive: NaiveDateTime) -> WallTime {
        WallTime {
            year: naive.year(),
            month: naive.month(),
            day: naive.day(),
            hour: naive.hour(),
            minute: naive.minute(),
            second: naive.second(),
            // A leap second (nanos past 1e9) is not a datetime value: Python never shows one.
            microsecond: (naive.nanosecond() / 1_000).min(999_999),
        }
    }

    /// The same reading as a chrono value; Err with Python's words when a field is out of range.
    fn to_naive(self) -> Result<NaiveDateTime, CawError> {
        if !(1..=12).contains(&self.month) {
            return Err(CawError::Value("month must be in 1..12".to_string()));
        }
        let date = NaiveDate::from_ymd_opt(self.year, self.month, self.day)
            .ok_or_else(|| CawError::Value("day is out of range for month".to_string()))?;
        check_time(self.hour, self.minute)?;
        if self.second > 59 {
            return Err(CawError::Value("second must be in 0..59".to_string()));
        }
        if self.microsecond > 999_999 {
            return Err(CawError::Value(
                "microsecond must be in 0..999999".to_string(),
            ));
        }
        date.and_hms_micro_opt(self.hour, self.minute, self.second, self.microsecond)
            .ok_or_else(|| CawError::Value("hour must be in 0..23".to_string()))
    }
}

/// `datetime.replace(hour=.., minute=..)` checks the hour first, then the minute.
fn check_time(hour: u32, minute: u32) -> Result<(), CawError> {
    if hour > 23 {
        return Err(CawError::Value("hour must be in 0..23".to_string()));
    }
    if minute > 59 {
        return Err(CawError::Value("minute must be in 0..59".to_string()));
    }
    Ok(())
}

/// What caw asks of `datetime`.
pub trait Clock: Send + Sync {
    /// `datetime.now(timezone.utc)`: (seconds since 1970-01-01 UTC, microseconds).
    fn now_utc(&self) -> (i64, u32);
    /// `datetime.now()`: the wall clock of the system's zone.
    fn now_local(&self) -> WallTime;
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_utc(&self) -> (i64, u32) {
        let now = std::time::SystemTime::now();
        match now.duration_since(std::time::UNIX_EPOCH) {
            Ok(since) => (since.as_secs() as i64, since.subsec_micros()),
            Err(before) => {
                // A clock set before 1970: count back, with the microseconds kept positive.
                let back = before.duration();
                let micros = back.subsec_micros();
                if micros == 0 {
                    (-(back.as_secs() as i64), 0)
                } else {
                    (-(back.as_secs() as i64) - 1, 1_000_000 - micros)
                }
            }
        }
    }

    fn now_local(&self) -> WallTime {
        WallTime::from_naive(chrono::Local::now().naive_local())
    }
}

/// Tests: a clock that stands still.
#[derive(Debug, Clone, Copy)]
pub struct FixedClock {
    pub utc: (i64, u32),
    pub local: WallTime,
}

impl Clock for FixedClock {
    fn now_utc(&self) -> (i64, u32) {
        self.utc
    }

    fn now_local(&self) -> WallTime {
        self.local
    }
}

/// The instant as a chrono UTC value; None outside chrono's range (Python's datetime range is smaller still).
fn utc_instant(utc: (i64, u32)) -> Option<chrono::DateTime<chrono::Utc>> {
    let micros = utc.1.min(999_999);
    chrono::DateTime::from_timestamp(utc.0, micros * 1_000)
}

/// CPython's `zoneinfo._tzpath._validate_tzfile_path`: the key checks made before any file is looked up.
fn validate_zone_key(key: &str) -> Result<(), CawError> {
    if crate::py::path::isabs(key) {
        return Err(CawError::Value(format!(
            "ZoneInfo keys may not be absolute paths, got: {key}"
        )));
    }
    let normalized = crate::py::path::normpath(key);
    if normalized.chars().count() != key.chars().count() {
        return Err(CawError::Value(format!(
            "ZoneInfo keys must be normalized relative paths, got: {key}"
        )));
    }
    let resolved = crate::py::path::normpath(&format!("_/{normalized}"));
    if !resolved.starts_with("_/") {
        return Err(CawError::Value(format!(
            "ZoneInfo keys must refer to subdirectories of TZPATH, got: {key}"
        )));
    }
    Ok(())
}

/// The wall clock of an instant in a zone, as `datetime.now(ZoneInfo(name))`. "UTC" in any letter case is
/// UTC. Ok(None): no zone of that name (names are case-sensitive).
pub fn wall_time_in_zone(utc: (i64, u32), zone: &str) -> Result<Option<WallTime>, CawError> {
    let Some(instant) = utc_instant(utc) else {
        return Err(CawError::Value("year is out of range".to_string()));
    };
    // caw: `if tz_label.upper() == "UTC": tz = timezone.utc`.
    if zone.to_uppercase() == "UTC" {
        return Ok(Some(WallTime::from_naive(instant.naive_utc())));
    }
    validate_zone_key(zone)?;
    // The system's own zone file of that name (ZoneInfo("localtime") reads /etc/localtime's copy).
    if zone == "localtime" {
        let local = instant.with_timezone(&chrono::Local);
        return Ok(Some(WallTime::from_naive(local.naive_local())));
    }
    match zone.parse::<chrono_tz::Tz>() {
        Ok(tz) => Ok(Some(WallTime::from_naive(
            instant.with_timezone(&tz).naive_local(),
        ))),
        // ZoneInfoNotFoundError: caw gives up on the reset time.
        Err(_) => Ok(None),
    }
}

/// The minutes caw waits: from `now` to the next wall time `hour:minute:00` (tomorrow's when today's is not
/// after `now`), `int(seconds / 60) + 5`, at least 1.
pub fn minutes_until(now: WallTime, hour: u32, minute: u32) -> Result<i64, CawError> {
    let now = now.to_naive()?;
    // `now.replace(hour=hour, minute=minute, second=0, microsecond=0)`.
    check_time(hour, minute)?;
    let mut reset = now
        .date()
        .and_hms_opt(hour, minute, 0)
        .ok_or_else(|| CawError::Value("hour must be in 0..23".to_string()))?;
    if reset <= now {
        reset = reset
            .checked_add_signed(chrono::TimeDelta::days(1))
            .ok_or_else(|| overflow_error())?;
    }
    // `delta.total_seconds()`: the microseconds of the difference over 10**6, as a float.
    let micros = (reset - now)
        .num_microseconds()
        .ok_or_else(|| overflow_error())?;
    let seconds = micros as f64 / 1_000_000.0;
    let wait_minutes = (seconds / 60.0) as i64 + 5;
    Ok(wait_minutes.max(1))
}

/// Python's `OverflowError: date value out of range` (a reset day past year 9999); `BuiltinError` has no
/// OverflowError, so it travels with the text and the nearest class.
fn overflow_error() -> CawError {
    CawError::Value("date value out of range".to_string())
}

/// `datetime.now(timezone.utc).isoformat()`: `2026-03-10T14:20:30.123456+00:00`, no fraction when it is 0.
pub fn isoformat_utc(utc: (i64, u32)) -> String {
    let micros = utc.1.min(999_999);
    let Some(instant) = utc_instant(utc) else {
        return String::new();
    };
    let naive = instant.naive_utc();
    let mut text = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        naive.year(),
        naive.month(),
        naive.day(),
        naive.hour(),
        naive.minute(),
        naive.second()
    );
    if micros != 0 {
        text.push_str(&format!(".{micros:06}"));
    }
    text.push_str("+00:00");
    text
}

/// `time.sleep`.
pub type SleepFn = std::sync::Arc<dyn Fn(std::time::Duration) + Send + Sync>;

/// `std::thread::sleep`.
pub fn thread_sleep() -> SleepFn {
    std::sync::Arc::new(std::thread::sleep)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message of an error, without the facade's Display.
    fn message(err: &CawError) -> String {
        match err {
            CawError::Runtime(text) | CawError::Value(text) => text.clone(),
            CawError::Other(inner) => inner.to_string(),
        }
    }

    /// Probe 03's fixed clock: 2026-03-10 14:20:30 UTC.
    const NOW: (i64, u32) = (1_773_152_430, 0);

    fn minutes_in(zone: &str, hour: u32, minute: u32) -> Option<i64> {
        let now = wall_time_in_zone(NOW, zone).expect("a valid key")?;
        Some(minutes_until(now, hour, minute).expect("a valid time"))
    }

    #[test]
    fn test_minutes_of_probe_03() {
        assert_eq!(minutes_in("UTC", 15, 0), Some(44));
        assert_eq!(minutes_in("UTC", 14, 20), Some(1444));
        assert_eq!(minutes_in("UTC", 14, 21), Some(5));
        assert_eq!(minutes_in("utc", 0, 0), Some(584));
        assert_eq!(minutes_in("UTC", 12, 0), Some(1304));
        assert_eq!(minutes_in("America/Los_Angeles", 15, 30), Some(494));
        assert_eq!(minutes_in("Asia/Tokyo", 9, 0), Some(584));
        assert_eq!(minutes_in("UTC", 16, 0), Some(104));
        assert_eq!(minutes_in("Europe/Paris", 16, 5), Some(49));
        assert_eq!(minutes_in("Not/AZone", 15, 0), None);
        assert_eq!(minutes_in("europe/paris", 15, 0), None);
    }

    #[test]
    fn test_wall_time_in_zone() {
        let paris = wall_time_in_zone(NOW, "Europe/Paris")
            .expect("valid")
            .expect("known");
        assert_eq!(
            paris,
            WallTime {
                year: 2026,
                month: 3,
                day: 10,
                hour: 15,
                minute: 20,
                second: 30,
                microsecond: 0
            }
        );
        let tokyo = wall_time_in_zone((NOW.0, 250), "Asia/Tokyo")
            .expect("valid")
            .expect("known");
        assert_eq!((tokyo.day, tokyo.hour, tokyo.microsecond), (10, 23, 250));
    }

    #[test]
    fn test_zone_keys_zoneinfo_refuses() {
        let text = |zone: &str| message(&wall_time_in_zone(NOW, zone).map(|_| ()).unwrap_err());
        assert_eq!(
            text("/etc"),
            "ZoneInfo keys may not be absolute paths, got: /etc"
        );
        assert_eq!(
            text("a/../b"),
            "ZoneInfo keys must be normalized relative paths, got: a/../b"
        );
        assert_eq!(
            text(""),
            "ZoneInfo keys must be normalized relative paths, got: "
        );
        assert_eq!(
            text("Europe/Paris/"),
            "ZoneInfo keys must be normalized relative paths, got: Europe/Paris/"
        );
        assert_eq!(
            text(".."),
            "ZoneInfo keys must refer to subdirectories of TZPATH, got: .."
        );
    }

    #[test]
    fn test_minutes_until_bad_time() {
        let now = WallTime {
            year: 2026,
            month: 3,
            day: 10,
            hour: 14,
            minute: 20,
            second: 30,
            microsecond: 0,
        };
        assert_eq!(
            message(&minutes_until(now, 25, 0).unwrap_err()),
            "hour must be in 0..23"
        );
        assert_eq!(
            message(&minutes_until(now, 3, 60).unwrap_err()),
            "minute must be in 0..59"
        );
        // Less than a minute left: int(0.5) + 5.
        let late = WallTime {
            second: 59,
            microsecond: 999_999,
            ..now
        };
        assert_eq!(minutes_until(late, 14, 21).ok(), Some(5));
    }

    #[test]
    fn test_isoformat_utc() {
        assert_eq!(isoformat_utc(NOW), "2026-03-10T14:20:30+00:00");
        assert_eq!(
            isoformat_utc((NOW.0, 123_456)),
            "2026-03-10T14:20:30.123456+00:00"
        );
        assert_eq!(isoformat_utc((0, 5)), "1970-01-01T00:00:00.000005+00:00");
    }

    #[test]
    fn test_fixed_clock() {
        let local = WallTime {
            year: 2026,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
            microsecond: 6,
        };
        let clock = FixedClock { utc: NOW, local };
        assert_eq!(clock.now_utc(), NOW);
        assert_eq!(clock.now_local(), local);
        let (seconds, micros) = SystemClock.now_utc();
        assert!(seconds > NOW.0 - 86_400 * 365 * 10 && micros < 1_000_000);
    }
}
