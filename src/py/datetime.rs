//! The `time` and `datetime` calls of the source.
//!
//! Dates are kept as Python keeps them: the wall clock (proleptic Gregorian calendar, microseconds) and,
//! for an aware value, the fixed offset it is shown in. The system's time zone (naive local values,
//! `time.strftime`, `.timestamp()` of a naive value) comes from `jiff`.

use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use jiff::tz::TimeZone;
use jiff::Timestamp;

use crate::py::exceptions::BuiltinError;

const NANOS_PER_SECOND: i128 = 1_000_000_000;
const MICROS_PER_SECOND: i64 = 1_000_000;
const MICROS_PER_MINUTE: i64 = 60 * MICROS_PER_SECOND;
const MICROS_PER_HOUR: i64 = 60 * MICROS_PER_MINUTE;
const MICROS_PER_DAY: i64 = 24 * MICROS_PER_HOUR;
const MIN_YEAR: i64 = 1;
const MAX_YEAR: i64 = 9999;
/// Python's `date(1970, 1, 1).toordinal()`.
const EPOCH_ORDINAL: i64 = 719_163;

/// time.time()
pub fn time() -> f64 {
    nanos_to_seconds(now_nanos())
}

/// time.altzone: the offset (seconds WEST of UTC) of the local summer zone, found as CPython's
/// `init_timezone` finds it: the zones at the start and at the middle of the current year; the one
/// further east.
pub fn altzone() -> i64 {
    const YEAR: i64 = (365 * 24 + 6) * 3600;
    let (now, _) = now_seconds_micros();
    let start = now.div_euclid(YEAR) * YEAR;
    let january = -local_offset_info(start).0;
    let july = -local_offset_info(start + YEAR / 2).0;
    january.min(july)
}

/// time.monotonic(): seconds from a fixed start of the process
pub fn monotonic() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    let start = *START;
    nanos_to_seconds(Instant::now().duration_since(start).as_nanos() as i128)
}

/// Nanoseconds since the Unix epoch, from the system clock (negative before 1970).
fn now_nanos() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

/// CPython's `_PyTime_AsSecondsDouble`: whole seconds exactly, else nanoseconds / 1e9.
fn nanos_to_seconds(ns: i128) -> f64 {
    if ns % NANOS_PER_SECOND == 0 {
        (ns / NANOS_PER_SECOND) as f64
    } else {
        ns as f64 / 1e9
    }
}

/// Now as (seconds, microseconds) since the epoch, rounded down (CPython's `_PyTime_ROUND_FLOOR`).
fn now_seconds_micros() -> (i64, i64) {
    let ns = now_nanos();
    let secs = ns.div_euclid(NANOS_PER_SECOND);
    let micros = ns.rem_euclid(NANOS_PER_SECOND) / 1000;
    (secs as i64, micros as i64)
}

/// `timedelta.total_seconds()`: microseconds / 10**6 as Python's int true division gives it, the double
/// nearest to the exact quotient (ties to even). `micros as f64 / 1e6` rounds twice past 2**53.
fn micros_to_seconds(micros: i64) -> f64 {
    let approx = micros as f64 / 1e6;
    if micros == 0 || !approx.is_finite() {
        return approx;
    }
    // The exact quotient is within an ulp or two of `approx`: keep the nearest of it and its neighbours.
    let candidates = [approx.next_down(), approx, approx.next_up()];
    let decomposed: Vec<(i128, i32)> = candidates.iter().map(|&c| decompose(c)).collect();
    let low = decomposed.iter().map(|&(_, e)| e).min().unwrap_or(0).min(0);
    let target = i128::from(micros) << (-low).min(100);
    let mut best = 1;
    let mut best_error = i128::MAX;
    for (i, &(mantissa, exponent)) in decomposed.iter().enumerate() {
        // candidate * 10**6 * 2**-low, exactly
        let scaled = (mantissa * 1_000_000) << (exponent - low);
        let error = (scaled - target).abs();
        let even = mantissa % 2 == 0;
        if error < best_error || (error == best_error && even) {
            best = i;
            best_error = error;
        }
    }
    candidates[best]
}

/// A finite double as mantissa * 2**exponent (the mantissa signed).
fn decompose(x: f64) -> (i128, i32) {
    let bits = x.to_bits();
    let sign: i128 = if bits >> 63 == 1 { -1 } else { 1 };
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = i128::from(bits & ((1u64 << 52) - 1));
    if biased == 0 {
        (sign * fraction, -1074)
    } else {
        (sign * (fraction | (1i128 << 52)), biased - 1075)
    }
}

// ---- the calendar ----

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a date of the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day counted from 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Python's `date.toordinal()` (0001-01-01 is 1).
fn ordinal(year: i64, month: i64, day: i64) -> i64 {
    days_from_civil(year, month, day) + EPOCH_ORDINAL
}

/// CPython's `iso_week1_monday`: the ordinal of the Monday of ISO week 1.
fn iso_week1_monday(year: i64) -> i64 {
    let first_day = ordinal(year, 1, 1);
    let first_weekday = (first_day + 6) % 7;
    let mut monday = first_day - first_weekday;
    if first_weekday > 3 {
        monday += 7;
    }
    monday
}

/// The fields of a wall-clock time.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Civil {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    micro: i64,
}

impl Civil {
    fn from_micros(micros: i64) -> Civil {
        let days = micros.div_euclid(MICROS_PER_DAY);
        let rest = micros.rem_euclid(MICROS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        Civil {
            year,
            month,
            day,
            hour: rest / MICROS_PER_HOUR,
            minute: rest % MICROS_PER_HOUR / MICROS_PER_MINUTE,
            second: rest % MICROS_PER_MINUTE / MICROS_PER_SECOND,
            micro: rest % MICROS_PER_SECOND,
        }
    }

    fn to_micros(self) -> i64 {
        days_from_civil(self.year, self.month, self.day) * MICROS_PER_DAY
            + self.hour * MICROS_PER_HOUR
            + self.minute * MICROS_PER_MINUTE
            + self.second * MICROS_PER_SECOND
            + self.micro
    }

    fn ordinal(&self) -> i64 {
        ordinal(self.year, self.month, self.day)
    }

    /// tm_wday: 0 is Sunday.
    fn weekday_sunday0(&self) -> i64 {
        self.ordinal() % 7
    }

    /// tm_yday: 0 is the first of January.
    fn yday0(&self) -> i64 {
        self.ordinal() - ordinal(self.year, 1, 1)
    }

    /// date.isocalendar()[:2]: the ISO year and week.
    fn iso_year_week(&self) -> (i64, i64) {
        let ord = self.ordinal();
        let mut year = self.year;
        let mut week1 = iso_week1_monday(year);
        if ord < week1 {
            year -= 1;
            week1 = iso_week1_monday(year);
        } else {
            let next = iso_week1_monday(year + 1);
            if ord >= next {
                year += 1;
                week1 = next;
            }
        }
        (year, (ord - week1) / 7 + 1)
    }
}

// ---- the system's time zone ----

/// The offset (seconds east of UTC) and abbreviation of the system's time zone at a Unix time.
fn local_offset_info(unix_seconds: i64) -> (i64, String) {
    // Past the ends of jiff's range (the first and last day of years 1 and 9999 in some zones), the
    // offset at the nearest end is taken: the zone's rules do not change there.
    let clamped = unix_seconds.clamp(Timestamp::MIN.as_second(), Timestamp::MAX.as_second());
    let ts = Timestamp::from_second(clamped).unwrap_or(Timestamp::UNIX_EPOCH);
    let tz = TimeZone::system();
    let info = tz.to_offset_info(ts);
    (
        i64::from(info.offset().seconds()),
        info.abbreviation().to_string(),
    )
}

/// CPython's `local(u)` of `datetime._mktime`: the wall clock (seconds since 1970 as if UTC) at Unix time `u`.
fn local_wall_seconds(unix_seconds: i64) -> i64 {
    unix_seconds + local_offset_info(unix_seconds).0
}

/// CPython's `datetime._mktime` with fold 0: the Unix time of a naive local wall clock (whole seconds).
fn mktime(wall_seconds: i64) -> i64 {
    const MAX_FOLD_SECONDS: i64 = 24 * 3600;
    let t = wall_seconds;
    let a = local_wall_seconds(t) - t;
    let u1 = t - a;
    let t1 = local_wall_seconds(u1);
    let b = if t1 == t {
        let u2 = u1 - MAX_FOLD_SECONDS;
        let b = local_wall_seconds(u2) - u2;
        if a == b {
            return u1;
        }
        b
    } else {
        t1 - u1
    };
    let u2 = t - b;
    let t2 = local_wall_seconds(u2);
    if t2 == t {
        return u2;
    }
    if t1 == t {
        return u1;
    }
    // t is in a gap: fold 0 takes the later of the two.
    u1.max(u2)
}

// ---- datetime ----

/// A point in time with the offset it is shown in (None: a naive local time, as datetime.now()).
#[derive(Debug, Clone, Copy)]
pub struct DateTime {
    /// The wall clock: microseconds since 1970-01-01T00:00:00 of the proleptic Gregorian calendar.
    micros: i64,
    /// The fixed UTC offset of an aware value, in microseconds (`timezone(timedelta(..))`).
    offset_micros: Option<i64>,
}

/// `==` as Python's: two aware values are equal when they are the same instant, two naive ones when
/// their wall clocks are equal, and a naive value never equals an aware one.
impl PartialEq for DateTime {
    fn eq(&self, other: &DateTime) -> bool {
        match (self.offset_micros, other.offset_micros) {
            (None, None) => self.micros == other.micros,
            (Some(a), Some(b)) => self.micros - a == other.micros - b,
            _ => false,
        }
    }
}

impl DateTime {
    /// datetime.now(): local, naive
    pub fn now() -> DateTime {
        let (secs, micros) = now_seconds_micros();
        DateTime {
            micros: local_wall_seconds(secs) * MICROS_PER_SECOND + micros,
            offset_micros: None,
        }
    }

    /// datetime.now(UTC): aware, +00:00
    pub fn now_utc() -> DateTime {
        let (secs, micros) = now_seconds_micros();
        DateTime {
            micros: secs * MICROS_PER_SECOND + micros,
            offset_micros: Some(0),
        }
    }

    /// datetime.fromisoformat (CPython 3.12's forms). Err is ValueError `Invalid isoformat string: '..'`,
    /// or the text CPython gives for a field out of range (`month must be in 1..12`, ..).
    pub fn fromisoformat(text: &str) -> Result<DateTime, BuiltinError> {
        iso::parse(text)
    }

    /// .isoformat(): `2026-01-02T03:04:05.123456`, no fraction when the microseconds are 0, `+00:00` when aware.
    pub fn isoformat(&self) -> String {
        let c = Civil::from_micros(self.micros);
        let mut out = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            c.year, c.month, c.day, c.hour, c.minute, c.second
        );
        if c.micro != 0 {
            out.push_str(&format!(".{:06}", c.micro));
        }
        if let Some(offset) = self.offset_micros {
            out.push_str(&format_offset(offset, ":"));
        }
        out
    }

    /// .strftime(format) as CPython on glibc (C locale for the names): %z %:z %Z %f as datetime gives
    /// them, the other directives as the C library's strftime.
    pub fn strftime(&self, format: &str) -> String {
        let zone = match self.offset_micros {
            None => Zone::Naive,
            Some(offset) => Zone::Fixed(offset),
        };
        let wall_seconds = self.micros.div_euclid(MICROS_PER_SECOND);
        let epoch_seconds = mktime(wall_seconds);
        strftime::format(
            format,
            &Civil::from_micros(self.micros),
            &zone,
            epoch_seconds,
        )
    }

    /// .timestamp(): a naive value is local time
    pub fn timestamp(&self) -> f64 {
        match self.offset_micros {
            Some(offset) => micros_to_seconds(self.micros - offset),
            None => {
                let wall_seconds = self.micros.div_euclid(MICROS_PER_SECOND);
                let micro = self.micros.rem_euclid(MICROS_PER_SECOND);
                mktime(wall_seconds) as f64 + micro as f64 / 1e6
            }
        }
    }

    /// (a - b).total_seconds(). Python refuses to subtract a naive value from an aware one; here the
    /// naive side is taken as local time.
    pub fn seconds_since(&self, earlier: &DateTime) -> f64 {
        let micros = match (self.offset_micros, earlier.offset_micros) {
            (None, None) => self.micros - earlier.micros,
            _ => self.utc_micros() - earlier.utc_micros(),
        };
        micros_to_seconds(micros)
    }

    /// Microseconds since the Unix epoch of the instant (a naive value is local time).
    fn utc_micros(&self) -> i64 {
        match self.offset_micros {
            Some(offset) => self.micros - offset,
            None => {
                let wall_seconds = self.micros.div_euclid(MICROS_PER_SECOND);
                mktime(wall_seconds) * MICROS_PER_SECOND + self.micros.rem_euclid(MICROS_PER_SECOND)
            }
        }
    }
}

/// time.strftime(format): now, local, `%z` as +HHMM
pub fn strftime(format: &str) -> String {
    let (secs, _) = now_seconds_micros();
    let (offset, abbreviation) = local_offset_info(secs);
    let civil = Civil::from_micros((secs + offset) * MICROS_PER_SECOND);
    let zone = Zone::Local {
        offset_seconds: offset,
        abbreviation,
    };
    strftime::format(format, &civil, &zone, secs)
}

/// The offset as datetime writes it (`_format_offset`): `+HH<sep>MM`, then `<sep>SS` and `.ffffff`
/// when they are not zero.
fn format_offset(offset_micros: i64, sep: &str) -> String {
    let sign = if offset_micros < 0 { '-' } else { '+' };
    let off = offset_micros.abs();
    let hours = off / MICROS_PER_HOUR;
    let minutes = off % MICROS_PER_HOUR / MICROS_PER_MINUTE;
    let seconds = off % MICROS_PER_MINUTE / MICROS_PER_SECOND;
    let micros = off % MICROS_PER_SECOND;
    let mut out = format!("{sign}{hours:02}{sep}{minutes:02}");
    if seconds != 0 || micros != 0 {
        out.push_str(&format!("{sep}{seconds:02}"));
        if micros != 0 {
            out.push_str(&format!(".{micros:06}"));
        }
    }
    out
}

/// `timezone(offset).tzname(None)`: `UTC` for zero, else `UTC+HH:MM[:SS[.ffffff]]`.
fn timezone_name(offset_micros: i64) -> String {
    if offset_micros == 0 {
        return "UTC".to_string();
    }
    format!("UTC{}", format_offset(offset_micros, ":"))
}

/// What a strftime knows of the zone.
enum Zone {
    /// a naive datetime: %z, %:z and %Z are empty
    Naive,
    /// an aware datetime with a fixed offset (microseconds)
    Fixed(i64),
    /// time.strftime: the struct tm of localtime(), with tm_gmtoff and tm_zone
    Local {
        offset_seconds: i64,
        abbreviation: String,
    },
}

/// strftime as CPython 3.12 on glibc does it, in the C locale (Python never sets LC_TIME).
mod strftime {
    use super::{format_offset, timezone_name, Civil, Zone};

    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];

    /// How a directive's flags ask for padding and case.
    #[derive(Clone, Copy, Default)]
    struct Spec {
        /// '-', '_' or '0'
        pad: Option<char>,
        upcase: bool,
        swapcase: bool,
        width: Option<usize>,
    }

    impl Spec {
        fn plain(&self) -> bool {
            self.pad.is_none() && !self.upcase && !self.swapcase && self.width.is_none()
        }

        /// A number with `digits` digits padded with `fill` by default.
        fn number(&self, value: i64, digits: usize, fill: char) -> String {
            let negative = value < 0;
            let body = value.unsigned_abs().to_string();
            let (fill, width) = match self.pad {
                Some('-') => (fill, 0),
                Some('_') => (' ', self.width.unwrap_or(digits)),
                Some('0') => ('0', self.width.unwrap_or(digits)),
                _ => (fill, self.width.unwrap_or(digits)),
            };
            let sign = if negative { "-" } else { "" };
            let used = body.len() + sign.len();
            if used >= width {
                return format!("{sign}{body}");
            }
            let padding: String = std::iter::repeat_n(fill, width - used).collect();
            if fill == '0' {
                format!("{sign}{padding}{body}")
            } else {
                format!("{padding}{sign}{body}")
            }
        }

        /// A word (a name): case flags, then the width with spaces (zeros with '0').
        fn word(&self, text: &str, swap_lower: bool) -> String {
            let text = if self.upcase || (self.swapcase && !swap_lower) {
                text.to_uppercase()
            } else if self.swapcase {
                text.to_lowercase()
            } else {
                text.to_string()
            };
            let width = if self.pad == Some('-') {
                0
            } else {
                self.width.unwrap_or(0)
            };
            let used = text.chars().count();
            if used >= width {
                return text;
            }
            let fill = if self.pad == Some('0') { '0' } else { ' ' };
            let padding: String = std::iter::repeat_n(fill, width - used).collect();
            format!("{padding}{text}")
        }
    }

    /// Formats `format` for the wall clock `c`; `epoch_seconds` is what `%s` writes.
    pub(super) fn format(format: &str, c: &Civil, zone: &Zone, epoch_seconds: i64) -> String {
        let chars: Vec<char> = format.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '%' {
                out.push(chars[i]);
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            // datetime's own directives (`_wrap_strftime`): only right after the '%'.
            if !matches!(zone, Zone::Local { .. }) {
                let own = match (chars.get(i), chars.get(i + 1)) {
                    (Some('f'), _) => Some((1, format!("{:06}", c.micro))),
                    (Some('z'), _) => Some((1, zone_offset(zone, ""))),
                    (Some(':'), Some('z')) => Some((2, zone_offset(zone, ":"))),
                    (Some('Z'), _) => Some((1, zone_name(zone))),
                    _ => None,
                };
                if let Some((used, text)) = own {
                    out.push_str(&text);
                    i += used;
                    continue;
                }
            }
            let mut spec = Spec::default();
            while let Some(&flag) = chars.get(i) {
                match flag {
                    '-' | '_' | '0' => spec.pad = Some(flag),
                    '^' => spec.upcase = true,
                    '#' => spec.swapcase = true,
                    _ => break,
                }
                i += 1;
            }
            let mut width = None;
            while let Some(d) = chars.get(i).and_then(|ch| ch.to_digit(10)) {
                width = Some(
                    width
                        .unwrap_or(0usize)
                        .saturating_mul(10)
                        .saturating_add(d as usize),
                );
                i += 1;
            }
            spec.width = width;
            if matches!(chars.get(i), Some('E') | Some('O')) {
                i += 1;
            }
            let Some(&directive) = chars.get(i) else {
                // A '%' at the end of the format is written as it stands (glibc).
                out.extend(&chars[start..]);
                break;
            };
            i += 1;
            match directive_text(directive, &spec, c, zone, epoch_seconds) {
                Some(text) => out.push_str(&text),
                None => out.extend(&chars[start..i]),
            }
        }
        out
    }

    fn zone_offset(zone: &Zone, sep: &str) -> String {
        match zone {
            Zone::Fixed(offset) => format_offset(*offset, sep),
            _ => String::new(),
        }
    }

    fn zone_name(zone: &Zone) -> String {
        match zone {
            Zone::Fixed(offset) => timezone_name(*offset),
            _ => String::new(),
        }
    }

    /// glibc's text for one directive; None for one it does not know (written as it stands).
    fn directive_text(
        directive: char,
        spec: &Spec,
        c: &Civil,
        zone: &Zone,
        epoch_seconds: i64,
    ) -> Option<String> {
        let wday = c.weekday_sunday0();
        let yday = c.yday0();
        let hour12 = if c.hour % 12 == 0 { 12 } else { c.hour % 12 };
        let sub = |f: &str| format(f, c, zone, epoch_seconds);
        let text = match directive {
            'a' => spec.word(&DAYS[wday as usize][..3], false),
            'A' => spec.word(DAYS[wday as usize], false),
            'b' | 'h' => spec.word(&MONTHS[(c.month - 1) as usize][..3], false),
            'B' => spec.word(MONTHS[(c.month - 1) as usize], false),
            'c' => spec.word(&sub("%a %b %e %H:%M:%S %Y"), false),
            'C' => spec.number(c.year.div_euclid(100), 1, '0'),
            'd' => spec.number(c.day, 2, '0'),
            'D' => spec.word(&sub("%m/%d/%y"), false),
            'e' => spec.number(c.day, 2, ' '),
            'F' => spec.word(&sub("%Y-%m-%d"), false),
            'g' => spec.number(c.iso_year_week().0.rem_euclid(100), 2, '0'),
            'G' => spec.number(c.iso_year_week().0, 1, '0'),
            'H' => spec.number(c.hour, 2, '0'),
            'I' => spec.number(hour12, 2, '0'),
            'j' => spec.number(yday + 1, 3, '0'),
            'k' => spec.number(c.hour, 2, ' '),
            'l' => spec.number(hour12, 2, ' '),
            'm' => spec.number(c.month, 2, '0'),
            'M' => spec.number(c.minute, 2, '0'),
            'n' => "\n".to_string(),
            'p' => spec.word(if c.hour < 12 { "AM" } else { "PM" }, true),
            'P' => spec.word(if c.hour < 12 { "am" } else { "pm" }, false),
            'r' => spec.word(&sub("%I:%M:%S %p"), false),
            'R' => spec.word(&sub("%H:%M"), false),
            's' => spec.number(epoch_seconds, 1, '0'),
            'S' => spec.number(c.second, 2, '0'),
            't' => "\t".to_string(),
            'T' => spec.word(&sub("%H:%M:%S"), false),
            'u' => spec.number(if wday == 0 { 7 } else { wday }, 1, '0'),
            'U' => spec.number((yday - wday + 7) / 7, 2, '0'),
            'V' => spec.number(c.iso_year_week().1, 2, '0'),
            'w' => spec.number(wday, 1, '0'),
            'W' => spec.number((yday - (wday + 6) % 7 + 7) / 7, 2, '0'),
            'x' => spec.word(&sub("%m/%d/%y"), false),
            'X' => spec.word(&sub("%H:%M:%S"), false),
            'y' => spec.number(c.year.rem_euclid(100), 2, '0'),
            'Y' => spec.number(c.year, 1, '0'),
            'z' => match zone {
                Zone::Local { offset_seconds, .. } => {
                    let sign = if *offset_seconds < 0 { '-' } else { '+' };
                    let minutes = offset_seconds.abs() / 60;
                    format!("{sign}{:02}{:02}", minutes / 60, minutes % 60)
                }
                // datetime's %z with flags reaches the C library, which sees no offset in the time tuple.
                _ => "+0000".to_string(),
            },
            'Z' => match zone {
                Zone::Local { abbreviation, .. } => spec.word(abbreviation, true),
                _ => String::new(),
            },
            '%' if spec.plain() => "%".to_string(),
            _ => return None,
        };
        Some(text)
    }
}

/// `datetime.fromisoformat` as CPython 3.12's C code (`_datetimemodule.c`) parses it: on the UTF-8 bytes
/// of the text, with the same quirks, codes and messages.
mod iso {
    use super::{
        days_in_month, iso_week1_monday, ordinal, Civil, DateTime, MAX_YEAR, MICROS_PER_DAY,
        MICROS_PER_SECOND, MIN_YEAR,
    };
    use crate::py::exceptions::BuiltinError;

    /// The UTF-8 text with C's NUL after its end.
    struct Bytes<'a>(&'a [u8]);

    impl Bytes<'_> {
        fn at(&self, i: usize) -> u8 {
            self.0.get(i).copied().unwrap_or(0)
        }

        fn len(&self) -> usize {
            self.0.len()
        }

        /// `parse_digits`: exactly `n` ASCII digits from `*p`.
        fn digits(&self, p: &mut usize, n: usize) -> Option<i64> {
            let mut value = 0i64;
            for _ in 0..n {
                let c = self.at(*p);
                if !c.is_ascii_digit() {
                    return None;
                }
                value = value * 10 + i64::from(c - b'0');
                *p += 1;
            }
            Some(value)
        }
    }

    pub(super) fn parse(text: &str) -> Result<DateTime, BuiltinError> {
        let invalid = || {
            BuiltinError::ValueError(format!(
                "Invalid isoformat string: {}",
                crate::py::fmt::repr_str(text)
            ))
        };
        let clean = sanitize(text).ok_or_else(invalid)?;
        let b = Bytes(clean.as_bytes());
        let len = b.len();
        let separator = find_separator(&b).ok_or_else(invalid)?;
        let (year, month, day) = parse_date(&b, separator).ok_or_else(invalid)?;
        let mut time = Time::default();
        if len > separator {
            time = parse_time(&Bytes(&b.0[separator + 1..])).ok_or_else(invalid)?;
        }
        let offset = match time.offset {
            None => None,
            Some((0, _)) => Some(0),
            Some((seconds, micros)) => Some(timezone_offset(seconds * MICROS_PER_SECOND + micros)?),
        };
        check_fields(year, month, day, &time)?;
        let civil = Civil {
            year,
            month,
            day,
            hour: time.hour,
            minute: time.minute,
            second: time.second,
            micro: time.micro,
        };
        Ok(DateTime {
            micros: civil.to_micros(),
            offset_micros: offset,
        })
    }

    /// `_sanitize_isoformat_str`: None when shorter than 7 characters; a character that is not ASCII at
    /// one of the places a separator can be (7, 8, 10; the first one found) becomes `T`.
    fn sanitize(text: &str) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() < 7 {
            return None;
        }
        let mut chars = chars;
        if let Some(pos) = [7usize, 8, 10]
            .into_iter()
            .take_while(|&pos| pos < chars.len())
            .find(|&pos| !chars[pos].is_ascii())
        {
            chars[pos] = 'T';
        }
        Some(chars.into_iter().collect())
    }

    /// `_find_isoformat_datetime_separator`: where the date ends (None: -1, an invalid text).
    fn find_separator(b: &Bytes) -> Option<usize> {
        let len = b.len();
        if len == 7 {
            return Some(7);
        }
        if b.at(4) == b'-' {
            if b.at(5) == b'W' {
                if len < 8 {
                    return None;
                }
                if len > 8 && b.at(8) == b'-' {
                    if len == 9 {
                        return None;
                    }
                    if len > 10 && b.at(10).is_ascii_digit() {
                        return Some(8);
                    }
                    return Some(10);
                }
                return Some(8);
            }
            return Some(10);
        }
        if b.at(4) == b'W' {
            let mut idx = 7;
            while idx < len && b.at(idx).is_ascii_digit() {
                idx += 1;
            }
            if idx < 9 {
                return Some(idx);
            }
            return Some(if idx % 2 == 0 { 7 } else { 8 });
        }
        Some(8)
    }

    /// `parse_isoformat_date`: YYYY-MM-DD, YYYYMMDD, YYYY-Www[-D], YYYYWww[D].
    fn parse_date(b: &Bytes, len: usize) -> Option<(i64, i64, i64)> {
        let mut p = 0;
        let year = b.digits(&mut p, 4)?;
        let uses_separator = b.at(p) == b'-';
        if uses_separator {
            p += 1;
        }
        if b.at(p) == b'W' {
            p += 1;
            let week = b.digits(&mut p, 2)?;
            let weekday = if p < len {
                if uses_separator {
                    let c = b.at(p);
                    p += 1;
                    if c != b'-' {
                        return None;
                    }
                }
                b.digits(&mut p, 1)?
            } else {
                1
            };
            return iso_to_ymd(year, week, weekday);
        }
        let month = b.digits(&mut p, 2)?;
        if uses_separator {
            let c = b.at(p);
            p += 1;
            if c != b'-' {
                return None;
            }
        }
        let day = b.digits(&mut p, 2)?;
        Some((year, month, day))
    }

    /// `iso_to_ymd`: the date of an ISO year, week and weekday.
    fn iso_to_ymd(year: i64, week: i64, weekday: i64) -> Option<(i64, i64, i64)> {
        if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
            return None;
        }
        if week <= 0 || week >= 53 {
            let first_weekday = ordinal(year, 1, 1) % 7;
            let long_year = first_weekday == 4 || (first_weekday == 3 && super::is_leap(year));
            if !(week == 53 && long_year) {
                return None;
            }
        }
        if weekday <= 0 || weekday >= 8 {
            return None;
        }
        let ord = iso_week1_monday(year) + (week - 1) * 7 + weekday - 1;
        Some(super::civil_from_days(ord - super::EPOCH_ORDINAL))
    }

    /// What the time part gives: the fields and, when there is one, the offset (seconds, microseconds).
    #[derive(Default)]
    struct Time {
        hour: i64,
        minute: i64,
        second: i64,
        micro: i64,
        offset: Option<(i64, i64)>,
    }

    /// `parse_hh_mm_ss_ff` on `b[start..end]`: HH[:?MM[:?SS]][{.,}ffffff]. Ok(true) when the text goes
    /// on after the end (C's return code 1), Err on a malformed part.
    fn parse_hh_mm_ss_ff(b: &Bytes, start: usize, end: usize) -> Result<(bool, [i64; 4]), ()> {
        let mut values = [0i64; 4];
        let mut p = start;
        let mut has_separator = true;
        for (i, value) in values.iter_mut().take(3).enumerate() {
            *value = b.digits(&mut p, 2).ok_or(())?;
            let c = b.at(p);
            p += 1;
            if i == 0 {
                has_separator = c == b':';
            }
            if p >= end {
                return Ok((c != 0, values));
            } else if has_separator && c == b':' {
                continue;
            } else if c == b'.' || c == b',' {
                break;
            } else if !has_separator {
                p -= 1;
            } else {
                return Err(());
            }
        }
        let remains = end.saturating_sub(p);
        let to_parse = remains.min(6);
        if to_parse == 0 {
            return Err(());
        }
        let mut micro = b.digits(&mut p, to_parse).ok_or(())?;
        micro *= 10i64.pow((6 - to_parse) as u32);
        values[3] = micro;
        while b.at(p).is_ascii_digit() {
            p += 1;
        }
        Ok((b.at(p) != 0, values))
    }

    /// `parse_isoformat_time`: the time, then `Z` or `+`/`-` and an offset. None is an invalid text.
    fn parse_time(b: &Bytes) -> Option<Time> {
        let len = b.len();
        let mut tz = 0;
        loop {
            if matches!(b.at(tz), b'Z' | b'+' | b'-') {
                break;
            }
            tz += 1;
            if tz >= len {
                break;
            }
        }
        let (more, [hour, minute, second, micro]) = parse_hh_mm_ss_ff(b, 0, tz).ok()?;
        let mut time = Time {
            hour,
            minute,
            second,
            micro,
            offset: None,
        };
        if tz == len {
            return if more { None } else { Some(time) };
        }
        if b.at(tz) == b'Z' {
            if b.at(tz + 1) != 0 {
                return None;
            }
            time.offset = Some((0, 0));
            return Some(time);
        }
        let sign = if b.at(tz) == b'-' { -1 } else { 1 };
        let (more, [h, m, s, us]) = parse_hh_mm_ss_ff(b, tz + 1, len).ok()?;
        if more {
            return None;
        }
        time.offset = Some((sign * (h * 3600 + m * 60 + s), sign * us));
        Some(time)
    }

    /// `new_timezone`: the offset must be strictly within a day.
    fn timezone_offset(micros: i64) -> Result<i64, BuiltinError> {
        if micros <= -MICROS_PER_DAY || micros >= MICROS_PER_DAY {
            return Err(BuiltinError::ValueError(format!(
                "offset must be a timedelta strictly between -timedelta(hours=24) and \
                 timedelta(hours=24), not {}.",
                timedelta_repr(micros)
            )));
        }
        Ok(micros)
    }

    /// repr(timedelta(microseconds=micros)) as Python 3.12 writes it.
    fn timedelta_repr(micros: i64) -> String {
        let days = micros.div_euclid(MICROS_PER_DAY);
        let rest = micros.rem_euclid(MICROS_PER_DAY);
        let seconds = rest / MICROS_PER_SECOND;
        let us = rest % MICROS_PER_SECOND;
        let mut parts = Vec::new();
        if days != 0 {
            parts.push(format!("days={days}"));
        }
        if seconds != 0 {
            parts.push(format!("seconds={seconds}"));
        }
        if us != 0 {
            parts.push(format!("microseconds={us}"));
        }
        if parts.is_empty() {
            parts.push("0".to_string());
        }
        format!("datetime.timedelta({})", parts.join(", "))
    }

    /// `check_date_args` and `check_time_args` with CPython's messages.
    fn check_fields(year: i64, month: i64, day: i64, time: &Time) -> Result<(), BuiltinError> {
        let fail = |message: String| Err(BuiltinError::ValueError(message));
        if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
            return fail(format!("year {year} is out of range"));
        }
        if !(1..=12).contains(&month) {
            return fail("month must be in 1..12".to_string());
        }
        if day < 1 || day > days_in_month(year, month) {
            return fail("day is out of range for month".to_string());
        }
        if !(0..=23).contains(&time.hour) {
            return fail("hour must be in 0..23".to_string());
        }
        if !(0..=59).contains(&time.minute) {
            return fail("minute must be in 0..59".to_string());
        }
        if !(0..=59).contains(&time.second) {
            return fail("second must be in 0..59".to_string());
        }
        if !(0..=999_999).contains(&time.micro) {
            return fail("microsecond must be in 0..999999".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> DateTime {
        match DateTime::fromisoformat(text) {
            Ok(value) => value,
            Err(e) => panic!("{text}: {e}"),
        }
    }

    fn error(text: &str) -> String {
        match DateTime::fromisoformat(text) {
            Ok(value) => panic!("{text} parsed as {}", value.isoformat()),
            Err(e) => e.to_string(),
        }
    }

    // The expected texts below were made by CPython 3.12's datetime.fromisoformat / isoformat.
    #[test]
    fn test_fromisoformat_forms_as_cpython() {
        let cases = [
            ("2020-01-01", "2020-01-01T00:00:00"),
            ("20200101", "2020-01-01T00:00:00"),
            ("2020-W01", "2019-12-30T00:00:00"),
            ("2020W013", "2020-01-01T00:00:00"),
            ("2015-W53-7", "2016-01-03T00:00:00"),
            ("2020-01-01 12", "2020-01-01T12:00:00"),
            ("2020-01-01T12:34:56,7891234", "2020-01-01T12:34:56.789123"),
            ("2020-01-01T12.5", "2020-01-01T12:00:00.500000"),
            ("2020-01-01T12345678", "2020-01-01T12:34:56.780000"),
            ("2020-01-01é12:00", "2020-01-01T12:00:00"),
            ("2020-01-01T12:00:00Z", "2020-01-01T12:00:00+00:00"),
            ("2020-01-01T12+00:00:00.5", "2020-01-01T12:00:00+00:00"),
            (
                "2020-01-01T12:00:00.1234567+05:30",
                "2020-01-01T12:00:00.123456+05:30",
            ),
            (
                "2020-01-01T12:00-05:30:00.5",
                "2020-01-01T12:00:00-05:30:00.500000",
            ),
        ];
        for (text, iso) in cases {
            assert_eq!(parse(text).isoformat(), iso, "{text}");
        }
    }

    #[test]
    fn test_fromisoformat_errors_as_cpython() {
        assert_eq!(
            error("2020-01-01T"),
            "Invalid isoformat string: '2020-01-01T'"
        );
        assert_eq!(error("2020-1"), "Invalid isoformat string: '2020-1'");
        assert_eq!(
            error("2020-01-01T12:00:00Zx"),
            "Invalid isoformat string: '2020-01-01T12:00:00Zx'"
        );
        assert_eq!(error("2020-02-30"), "day is out of range for month");
        assert_eq!(error("2020-13-01"), "month must be in 1..12");
        assert_eq!(error("0000-01-01"), "year 0 is out of range");
        assert_eq!(error("9999-W52-6"), "year 10000 is out of range");
        assert_eq!(error("2020-01-01T24:00"), "hour must be in 0..23");
        assert_eq!(error("2020-01-01T12:00:60"), "second must be in 0..59");
        assert_eq!(
            error("2020-01-01T12+99:00"),
            "offset must be a timedelta strictly between -timedelta(hours=24) and \
             timedelta(hours=24), not datetime.timedelta(days=4, seconds=10800)."
        );
        assert!(matches!(
            DateTime::fromisoformat("x"),
            Err(BuiltinError::ValueError(_))
        ));
    }

    #[test]
    fn test_strftime_of_an_aware_value() {
        let value = parse("2024-03-05T07:08:09.000012+05:30");
        assert_eq!(
            value.strftime("%Y-%m-%d %H:%M:%S.%f %z %:z %Z %a %A %b %B %j %%"),
            "2024-03-05 07:08:09.000012 +0530 +05:30 UTC+05:30 Tue Tuesday Mar March 065 %"
        );
        assert_eq!(
            value.strftime("%-d|%_d|%5d|%^a|%#b|%C|%G|%V|%U|%W|%u|%w|%I|%p|%q|%"),
            "5| 5|00005|TUE|MAR|20|2024|10|09|10|2|2|07|AM|%q|%"
        );
        assert_eq!(
            parse("0001-01-01").strftime("%Y|%C|%F|%c"),
            "1|0|1-01-01|Mon Jan  1 00:00:00 1"
        );
        assert_eq!(parse("2020-01-01T00:00Z").strftime("%z %Z"), "+0000 UTC");
    }

    #[test]
    fn test_strftime_of_a_naive_value_has_no_zone() {
        assert_eq!(
            parse("2024-03-05T07:08:09").strftime("[%z][%:z][%Z]"),
            "[][][]"
        );
    }

    #[test]
    fn test_timestamp_and_seconds_since_of_aware_values() {
        assert_eq!(parse("1970-01-01T00:00:00Z").timestamp(), 0.0);
        assert_eq!(
            parse("2020-01-01T01:00:00+01:00").timestamp(),
            1_577_836_800.0
        );
        // Python's int true division, not two roundings.
        assert_eq!(
            parse("7026-01-01T12+05:30:15.25").timestamp(),
            159_551_965_784.75
        );
        let a = parse("2020-01-01T00:00:01.5+00:00");
        let b = parse("2020-01-01T01:00:00+01:00");
        assert_eq!(a.seconds_since(&b), 1.5);
        assert_eq!(b.seconds_since(&a), -1.5);
        assert_eq!(
            parse("2020-01-02").seconds_since(&parse("2020-01-01T12:00")),
            43_200.0
        );
    }

    #[test]
    fn test_equality_as_python() {
        assert_eq!(parse("2020-01-01T01:00+01:00"), parse("2020-01-01T00:00Z"));
        assert_ne!(parse("2020-01-01T00:00"), parse("2020-01-01T00:00Z"));
        assert_eq!(parse("2020-01-01T00:00"), parse("20200101T0000"));
    }

    #[test]
    fn test_naive_local_round_trip() {
        let now = DateTime::now();
        let back = parse(&now.isoformat());
        assert_eq!(now, back);
        let utc = DateTime::now_utc();
        assert!(utc.isoformat().ends_with("+00:00"));
        assert!((now.timestamp() - utc.timestamp()).abs() < 5.0);
        assert!((time() - utc.timestamp()).abs() < 5.0);
        let first = monotonic();
        assert!(monotonic() >= first);
        let stamp = strftime("%Y-%m-%dT%H:%M:%S%z");
        assert_eq!(stamp.len(), 24, "{stamp}");
    }
}
