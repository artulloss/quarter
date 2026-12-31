//! Display formatting for durations and timestamps.

use crate::{HOUR, MINUTE, Millis, SECOND};

/// `1:05` (hours:minutes). Used in the menu bar, which updates once a minute.
pub fn hm(ms: Millis) -> String {
    let ms = ms.max(0);
    format!("{}:{:02}", ms / HOUR, (ms % HOUR) / MINUTE)
}

/// `1h 05m`, `12m`, `45s` — compact human duration for tables.
pub fn human(ms: Millis) -> String {
    let ms = ms.max(0);
    let (h, m, s) = (ms / HOUR, (ms % HOUR) / MINUTE, (ms % MINUTE) / SECOND);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m:02}m"),
    }
}

/// Time of day for an offset from local midnight, as shown to people:
/// `2:05 PM`, or `14:05` when not `twelve_hour`. Wraps past midnight.
pub fn time_of_day(since_midnight: Millis, twelve_hour: bool) -> String {
    let minutes = since_midnight.div_euclid(MINUTE).rem_euclid(24 * 60);
    let (h, m) = (minutes / 60, minutes % 60);
    if !twelve_hour {
        return format!("{h:02}:{m:02}");
    }
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    format!("{h12}:{m:02} {}", if h < 12 { "AM" } else { "PM" })
}

/// [`time_of_day`] for a UTC timestamp shifted by `offset_secs`.
pub fn local_time(ts: Millis, offset_secs: i32, twelve_hour: bool) -> String {
    time_of_day(ts + i64::from(offset_secs) * SECOND, twelve_hour)
}

/// `HH:MM` wall-clock time for a UTC timestamp shifted by `offset_secs`.
/// For machine-read output (CSV, APIs); use [`local_time`] for display.
pub fn local_hm(ts: Millis, offset_secs: i32) -> String {
    let secs = ts.div_euclid(1000) + offset_secs as i64;
    let day_secs = secs.rem_euclid(86_400);
    format!("{:02}:{:02}", day_secs / 3600, (day_secs % 3600) / 60)
}

/// `YYYY-MM-DD` for a UTC timestamp shifted by `offset_secs`.
pub fn local_date(ts: Millis, offset_secs: i32) -> String {
    let days = (ts.div_euclid(1000) + offset_secs as i64).div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `Fri 4 Dec` for a UTC timestamp shifted by `offset_secs`.
pub fn local_day_label(ts: Millis, offset_secs: i32) -> String {
    day_label(local_days(ts, offset_secs))
}

/// Local calendar day (days since 1970-01-01) of a UTC timestamp.
pub fn local_days(ts: Millis, offset_secs: i32) -> i64 {
    (ts.div_euclid(1000) + offset_secs as i64).div_euclid(86_400)
}

/// `Fri 4 Dec` for a day number (days since 1970-01-01).
pub fn day_label(days: i64) -> String {
    let (_, m, d) = civil_from_days(days);
    // 1970-01-01 was a Thursday.
    let weekday = WEEKDAYS[(days + 4).rem_euclid(7) as usize];
    format!("{weekday} {d} {}", MONTHS[m as usize - 1])
}

/// `YYYY-MM-DD` for a day number.
pub fn iso_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The day number of `YYYY-MM-DD`, exactly so.
pub fn parse_iso_date(s: &str) -> Option<i64> {
    let [y, m, d] = s.split('-').collect::<Vec<_>>()[..] else { return None };
    if (y.len(), m.len(), d.len()) != (4, 2, 2) {
        return None;
    }
    days_from_civil(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?)
}

/// Parses a date typed by the user, relative to `today` (a day number):
/// `2026-12-15`, `12/15` or `12/15/2026` (month first), `15 Dec`, `Dec 15`,
/// `today`, `tomorrow`, a weekday (`fri`, `friday`: the next one, never
/// today), `next fri` (a week later still), `+3`, `3d`, `+2w`. A date
/// without a year that has already passed means next year.
pub fn parse_date(input: &str, today: i64) -> Option<i64> {
    let s = input.trim().to_ascii_lowercase();
    let s = s.trim_end_matches('.');
    match s {
        "" => return None,
        "today" | "tod" | "now" => return Some(today),
        "tomorrow" | "tmrw" | "tom" | "tmr" => return Some(today + 1),
        _ => {}
    }
    let weekday = |w: &str| {
        const NAMES: [&str; 7] =
            ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
        NAMES.iter().position(|n| w.len() >= 3 && n.starts_with(w))
    };
    let next_weekday = |w: usize| {
        let now = (today + 4).rem_euclid(7);
        let ahead = (w as i64 - now).rem_euclid(7);
        today + if ahead == 0 { 7 } else { ahead }
    };
    if let Some(w) = weekday(s) {
        return Some(next_weekday(w));
    }
    if let Some(w) = s.strip_prefix("next ").and_then(|w| weekday(w.trim())) {
        return Some(next_weekday(w) + 7);
    }
    // Offsets: +3, 3d, +2w.
    let offset = s.strip_prefix('+').unwrap_or(s);
    if let Some(n) = offset.strip_suffix('w').and_then(|n| n.trim().parse::<i64>().ok()) {
        return (n <= 520).then_some(today + 7 * n);
    }
    let days = offset.strip_suffix('d').unwrap_or(if s.starts_with('+') { offset } else { "" });
    if let Ok(n) = days.trim().parse::<i64>() {
        return (n <= 3650).then_some(today + n);
    }
    let (y_today, ..) = civil_from_days(today);
    // Without a year: this year, or next if it has passed.
    let upcoming = |m: u32, d: u32| {
        let this = days_from_civil(y_today, m, d)?;
        if this >= today { Some(this) } else { days_from_civil(y_today + 1, m, d) }
    };
    // ISO.
    if let [y, m, d] = s.split('-').collect::<Vec<_>>()[..] {
        return days_from_civil(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    }
    // Month first: 12/15, 12/15/2026, 12/15/26.
    if let Some(parts) = Some(s.split('/').collect::<Vec<_>>()).filter(|p| p.len() > 1) {
        let m = parts[0].parse().ok()?;
        let d = parts[1].parse().ok()?;
        return match parts[2..] {
            [] => upcoming(m, d),
            [y] => {
                let y: i64 = y.parse().ok()?;
                days_from_civil(if y < 100 { 2000 + y } else { y }, m, d)
            }
            _ => None,
        };
    }
    // `15 Dec`, `Dec 15`, `December 15th`, optionally with a year.
    let words: Vec<&str> = s.split([' ', ',']).filter(|w| !w.is_empty()).collect();
    let month = |w: &str| {
        let w = w.trim_end_matches('.');
        (w.len() >= 3)
            .then(|| MONTHS.iter().position(|n| n.to_ascii_lowercase().starts_with(&w[..3])))
            .flatten()
            .filter(|_| {
                const FULL: [&str; 12] = [
                    "january",
                    "february",
                    "march",
                    "april",
                    "may",
                    "june",
                    "july",
                    "august",
                    "september",
                    "october",
                    "november",
                    "december",
                ];
                FULL.iter().any(|f| f.starts_with(w)) || w == "sept"
            })
            .map(|i| i as u32 + 1)
    };
    let day = |w: &str| -> Option<u32> {
        w.trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse().ok()
    };
    let (m, d, rest) = match words[..] {
        [a, b, ref rest @ ..] => match (month(a), month(b)) {
            (Some(m), _) => (m, day(b)?, rest),
            (_, Some(m)) => (m, day(a)?, rest),
            _ => return None,
        },
        _ => return None,
    };
    match rest {
        [] => upcoming(m, d),
        [y] => days_from_civil(y.parse().ok()?, m, d),
        _ => None,
    }
}

/// Parses a duration typed by the user: `1:15`, `75`, `75m`, `1h`, `1.25h`,
/// `1.25`, `1h 15m`, `1h15`. A bare whole number means minutes, one with a
/// decimal point hours. Returns `None` for anything else or for negative
/// values; the result is rounded to whole minutes.
pub fn parse_duration(input: &str) -> Option<Millis> {
    let s: String = input.trim().to_ascii_lowercase().split_whitespace().collect();
    // Only digits, '.', ':' and unit letters; this also rejects any sign.
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit() || ".:hmin".contains(c)) {
        return None;
    }
    let minutes: f64 = if let Some((h, m)) = s.split_once(':') {
        let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
        if m >= 60 {
            return None;
        }
        f64::from(h * 60 + m)
    } else if let Some((h, rest)) = s.split_once('h') {
        let h: f64 = h.parse().ok()?;
        let m: f64 = match rest.trim_end_matches("min").trim_end_matches('m') {
            "" => 0.0,
            m => m.parse().ok()?,
        };
        h * 60.0 + m
    } else if s.contains('.') && !s.contains('m') {
        s.parse::<f64>().ok()? * 60.0
    } else {
        s.trim_end_matches("min").trim_end_matches('m').parse().ok()?
    };
    (minutes.is_finite() && minutes >= 0.0).then(|| (minutes.round() as Millis) * MINUTE)
}

/// Day number for a calendar date, or `None` if the date doesn't exist.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    let max = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=max).contains(&d) || !(1..=9999).contains(&y) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Howard Hinnant's days-to-civil algorithm (proleptic Gregorian calendar).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(hm(0), "0:00");
        assert_eq!(hm(65 * MINUTE + 59 * SECOND), "1:05");
        assert_eq!(hm(-5), "0:00");
        assert_eq!(human(45 * SECOND), "45s");
        assert_eq!(human(12 * MINUTE), "12m");
        assert_eq!(human(HOUR + 5 * MINUTE), "1h 05m");
    }

    #[test]
    fn local_times() {
        // 2026-12-03T14:05:00Z
        let ts = 1_796_306_700_000;
        assert_eq!(local_hm(ts, 0), "14:05");
        assert_eq!(local_hm(ts, -5 * 3600), "09:05");
        assert_eq!(local_date(ts, 0), "2026-12-03");
        assert_eq!(local_date(ts, 11 * 3600), "2026-12-04");
        assert_eq!(local_date(0, 0), "1970-01-01");
        assert_eq!(local_date(951_782_400_000, 0), "2000-02-29");
    }

    #[test]
    fn time_of_day_follows_the_clock_setting() {
        let at = |h: i64, m: i64| h * HOUR + m * MINUTE;
        for (ms, twelve, twenty_four) in [
            (at(0, 0), "12:00 AM", "00:00"),
            (at(9, 5), "9:05 AM", "09:05"),
            (at(11, 59), "11:59 AM", "11:59"),
            (at(12, 0), "12:00 PM", "12:00"),
            (at(23, 59), "11:59 PM", "23:59"),
            (at(24, 30), "12:30 AM", "00:30"),
        ] {
            assert_eq!(time_of_day(ms, true), twelve);
            assert_eq!(time_of_day(ms, false), twenty_four);
        }
        // 2026-12-03T14:05:00Z
        let ts = 1_796_306_700_000;
        assert_eq!(local_time(ts, 0, true), "2:05 PM");
        assert_eq!(local_time(ts, -5 * 3600, true), "9:05 AM");
        assert_eq!(local_time(ts, -5 * 3600, false), "09:05");
    }

    #[test]
    fn parses_user_durations() {
        let m = |n: i64| Some(n * MINUTE);
        assert_eq!(parse_duration("1:15"), m(75));
        assert_eq!(parse_duration("0:05"), m(5));
        assert_eq!(parse_duration("75"), m(75));
        assert_eq!(parse_duration("75m"), m(75));
        assert_eq!(parse_duration("45 min"), m(45));
        assert_eq!(parse_duration("1h"), m(60));
        assert_eq!(parse_duration("1.25h"), m(75));
        assert_eq!(parse_duration("1.25"), m(75));
        assert_eq!(parse_duration(".5"), m(30));
        assert_eq!(parse_duration("1.5m"), m(2));
        assert_eq!(parse_duration("1h 15m"), m(75));
        assert_eq!(parse_duration("1H15"), m(75));
        assert_eq!(parse_duration(" 0 "), m(0));
        for bad in ["", "abc", "1:75", "-5", "1:xx", "h", "1h-5m"] {
            assert_eq!(parse_duration(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn parses_user_dates() {
        // Friday 2026-12-04.
        let today = days_from_civil(2026, 12, 4).unwrap();
        let d = |y, m, d| days_from_civil(y, m, d);
        assert_eq!(iso_date(today), "2026-12-04");
        assert_eq!(day_label(today), "Fri 4 Dec");
        for (input, want) in [
            ("2026-12-15", d(2026, 12, 15)),
            ("today", Some(today)),
            ("Tomorrow", Some(today + 1)),
            ("mon", d(2026, 12, 7)),
            ("friday", d(2026, 12, 11)),
            ("thu", d(2026, 12, 10)),
            ("next tue", d(2026, 12, 15)),
            ("+3", Some(today + 3)),
            ("3d", Some(today + 3)),
            ("2w", Some(today + 14)),
            ("12/15", d(2026, 12, 15)),
            ("1/5", d(2027, 1, 5)),
            ("12/3", d(2027, 12, 3)),
            ("2/28/27", d(2027, 2, 28)),
            ("15 Dec", d(2026, 12, 15)),
            ("Jan 9th", d(2027, 1, 9)),
            ("December 31, 2027", d(2027, 12, 31)),
            ("sept 1", d(2027, 9, 1)),
        ] {
            assert_eq!(parse_date(input, today), want, "{input:?}");
        }
        for bad in ["", "soon", "2026-02-30", "13/1", "f", "+", "decx 5", "5"] {
            assert_eq!(parse_date(bad, today), None, "{bad:?}");
        }
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(days_from_civil(2000, 2, 29).map(iso_date).as_deref(), Some("2000-02-29"));
    }

    #[test]
    fn day_label_names_weekday_day_month() {
        assert_eq!(local_day_label(0, 0), "Thu 1 Jan"); // 1970-01-01
        assert_eq!(local_day_label(1_796_385_600_000, 0), "Fri 4 Dec"); // 2026-12-04 12:00Z
        assert_eq!(local_day_label(1_796_385_600_000, -13 * 3600), "Thu 3 Dec");
    }
}
