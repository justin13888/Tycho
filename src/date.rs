//! Calendar days and UTC timestamps, enough for Tycho without a dependency.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DAY_SECS: i64 = 86_400;
/// Runs start at 09:00 UTC, one or two hours into GitHub's (Pacific) day.
pub const RUN_HOUR_SECS: i64 = 9 * 3600;

/// Days since 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(pub i32);

impl Day {
    /// Howard Hinnant's `days_from_civil`; `None` if the date does not exist.
    pub fn new(y: i32, m: u32, d: u32) -> Option<Day> {
        if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return None;
        }
        let ys = if m <= 2 { y - 1 } else { y };
        let era = ys.div_euclid(400);
        let yoe = ys.rem_euclid(400);
        let mp = (m as i32 + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d as i32 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let day = Day(era * 146_097 + doe - 719_468);
        (day.ymd() == (y, m, d)).then_some(day)
    }

    pub fn ymd(self) -> (i32, u32, u32) {
        let z = self.0 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        (yoe + era * 400 + i32::from(m <= 2), m, d)
    }

    pub fn of(ts: i64) -> Day {
        Day(ts.div_euclid(DAY_SECS) as i32)
    }

    /// The run date a moment belongs to.
    pub fn run_of(ts: i64) -> Day {
        Day::of(ts - RUN_HOUR_SECS)
    }

    /// Accepts `2026-12-28` and `20261228`.
    pub fn parse(s: &str) -> Option<Day> {
        let b = s.as_bytes();
        let digits: String = match b.len() {
            8 => s.into(),
            10 if b[4] == b'-' && b[7] == b'-' => s.replace('-', ""),
            _ => return None,
        };
        if digits.len() != 8 || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Day::new(
            digits[..4].parse().ok()?,
            digits[4..6].parse().ok()?,
            digits[6..].parse().ok()?,
        )
    }

    pub fn compact(self) -> String {
        let (y, m, d) = self.ymd();
        format!("{y:04}{m:02}{d:02}")
    }
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (y, m, d) = self.ymd();
        write!(f, "{y:04}-{m:02}-{d:02}")
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn format_time(ts: i64) -> String {
    let s = ts.rem_euclid(DAY_SECS);
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    format!("{}T{h:02}:{m:02}:{s:02}Z", Day::of(ts))
}

/// Parses `2026-12-28T09:00:04Z`.
pub fn parse_time(s: &str) -> Option<i64> {
    let (date, time) = s.strip_suffix('Z')?.split_once('T')?;
    let mut parts = time.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || !(0..24).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    Some(i64::from(Day::parse(date)?.0) * DAY_SECS + h * 3600 + m * 60 + s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_day_round_trips() {
        let mut previous = Day::new(1969, 12, 31).unwrap();
        for n in 0..60_000 {
            let day = Day(n);
            let (y, m, d) = day.ymd();
            assert_eq!(Day::new(y, m, d), Some(day));
            assert_eq!(Day::parse(&day.to_string()), Some(day));
            assert_eq!(Day::parse(&day.compact()), Some(day));
            assert_eq!(day.0, previous.0 + 1);
            previous = day;
        }
    }

    #[test]
    fn known_dates() {
        assert_eq!(Day::of(1_798_329_600).to_string(), "2026-12-27");
        assert_eq!(Day::new(2000, 2, 29).unwrap().0, 11_016);
        for bad in [
            "2026-02-29",
            "2026-13-01",
            "2026-1-01",
            "20261",
            "2026-12-2é",
            "",
        ] {
            assert_eq!(Day::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn times() {
        let ts = parse_time("2026-12-28T09:00:04Z").unwrap();
        assert_eq!(format_time(ts), "2026-12-28T09:00:04Z");
        assert_eq!(parse_time("2026-12-28 09:00:04"), None);
        assert_eq!(Day::run_of(ts).to_string(), "2026-12-28");
        assert_eq!(Day::run_of(ts - 5).to_string(), "2026-12-27");
    }
}
