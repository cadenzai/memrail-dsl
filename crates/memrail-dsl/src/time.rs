//! Timestamps and durations.
//!
//! A [`Timestamp`] is a UTC instant in microseconds since the Unix epoch, plus
//! whether the host value was a naive (offset-less) datetime. v2 treats naive
//! values as UTC for window checks but, like Python, refuses to order a naive
//! value against an aware one in `last_event_at`.

use std::fmt::Write as _;

/// Microseconds per second.
pub const MICROS: i64 = 1_000_000;

/// `datetime.min` / `datetime.max` as microseconds since the epoch (UTC).
pub const MIN_MICROS: i64 = -62_135_596_800 * MICROS;
pub const MAX_MICROS: i64 = 253_402_300_799 * MICROS + 999_999;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Timestamp {
    pub micros: i64,
    pub naive: bool,
}

impl Timestamp {
    pub fn utc(micros: i64) -> Self {
        Timestamp { micros, naive: false }
    }

    /// Parse an ISO 8601 / `datetime.isoformat()` string.
    pub fn parse_iso(s: &str) -> Option<Timestamp> {
        let s = s.trim();
        let (date, rest) = if s.is_char_boundary(10) && s.len() >= 10 { s.split_at(10) } else { return None };
        let mut dparts = date.split('-');
        let year: i64 = dparts.next()?.parse().ok()?;
        let month: i64 = dparts.next()?.parse().ok()?;
        let day: i64 = dparts.next()?.parse().ok()?;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        let mut micros_of_day: i64 = 0;
        let mut offset_secs: Option<i64> = None;
        let rest = rest.strip_prefix(['T', ' ']).unwrap_or(rest);
        if !rest.is_empty() {
            // Split off a timezone designator.
            let (time, tz) = match rest.find(['+', '-', 'Z']) {
                Some(i) => (&rest[..i], Some(&rest[i..])),
                None => (rest, None),
            };
            let (hms, frac) = match time.split_once('.') {
                Some((a, b)) => (a, Some(b)),
                None => (time, None),
            };
            let mut t = hms.split(':');
            let h: i64 = t.next().filter(|x| !x.is_empty()).map(|x| x.parse().ok()).unwrap_or(Some(0))?;
            let m: i64 = t.next().map(|x| x.parse().ok()).unwrap_or(Some(0))?;
            let sec: i64 = t.next().map(|x| x.parse().ok()).unwrap_or(Some(0))?;
            let mut us: i64 = 0;
            if let Some(f) = frac {
                let mut digits: String = f.chars().take(6).collect();
                while digits.len() < 6 {
                    digits.push('0');
                }
                us = digits.parse().ok()?;
            }
            micros_of_day = ((h * 60 + m) * 60 + sec) * MICROS + us;
            if let Some(tz) = tz {
                if tz == "Z" {
                    offset_secs = Some(0);
                } else {
                    let sign = if tz.starts_with('-') { -1 } else { 1 };
                    let body = &tz[1..];
                    let mut p = body.split(':');
                    let oh: i64 = p.next()?.parse().ok()?;
                    let om: i64 = p.next().map(|x| x.parse().ok()).unwrap_or(Some(0))?;
                    let os: f64 = p.next().map(|x| x.parse().ok()).unwrap_or(Some(0.0))?;
                    offset_secs = Some(sign * (oh * 3600 + om * 60 + os as i64));
                }
            }
        }
        let days = days_from_civil(year, month, day);
        let local = days * 86_400 * MICROS + micros_of_day;
        Some(match offset_secs {
            Some(off) => Timestamp { micros: local - off * MICROS, naive: false },
            None => Timestamp { micros: local, naive: true },
        })
    }

    /// `str(datetime)` (UTC rendering; offsets are not preserved).
    pub fn py_str(&self) -> String {
        let days = self.micros.div_euclid(86_400 * MICROS);
        let rem = self.micros.rem_euclid(86_400 * MICROS);
        let (y, m, d) = civil_from_days(days);
        let secs = rem / MICROS;
        let us = rem % MICROS;
        let mut out = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            y,
            m,
            d,
            secs / 3600,
            (secs / 60) % 60,
            secs % 60
        );
        if us != 0 {
            let _ = write!(out, ".{:06}", us);
        }
        if !self.naive {
            out.push_str("+00:00");
        }
        out
    }

    /// `self - delta`, failing like CPython when leaving the datetime range.
    pub fn checked_sub(&self, delta_micros: i128) -> Option<Timestamp> {
        let v = self.micros as i128 - delta_micros;
        if v < MIN_MICROS as i128 || v > MAX_MICROS as i128 {
            return None;
        }
        Some(Timestamp { micros: v as i64, naive: self.naive })
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Round half to even, as CPython's `timedelta` does for float seconds.
pub fn round_half_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 {
        2.0 * (x / 2.0).round()
    } else {
        r
    }
}
