//! Timestamps, as microseconds since 1970-01-01 00:00:00. Years 1 to 9999, without leap seconds.

use crate::valid_date;

const SECOND: i64 = 1_000_000;
pub const HOUR: i64 = 3600 * SECOND;
pub const DAY: i64 = 24 * HOUR;

/// The days since 1970-01-01. The calculation treats March as the first month, so that a leap day is the last day of a year
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - (m <= 2) as i64;
    let (era, year) = (y.div_euclid(400), y.rem_euclid(400));
    let day = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + year * 365 + year / 4 - year / 100 + day - 719_468
}

/// The reverse of `days`
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let (era, day) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let m = (month + 2) % 12 + 1;
    (year + era * 400 + (m <= 2) as i64, m, day - (153 * month + 2) / 5 + 1)
}

/// A part of a date or time that is a number
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Year,
    Quarter,
    Month,
    Day,
    /// The day of the week, from 1 for Monday to 7 for Sunday
    Isodow,
}

impl Part {
    pub const ALL: [Part; 5] = [Part::Year, Part::Quarter, Part::Month, Part::Day, Part::Isodow];

    pub fn name(self) -> &'static str {
        match self {
            Part::Year => "year",
            Part::Quarter => "quarter",
            Part::Month => "month",
            Part::Day => "day",
            Part::Isodow => "isodow",
        }
    }

    /// The smallest and the largest value
    pub fn range(self) -> (i64, i64) {
        match self {
            Part::Year => (1, 9999),
            Part::Quarter => (1, 4),
            Part::Month => (1, 12),
            Part::Day => (1, 31),
            Part::Isodow => (1, 7),
        }
    }

    pub fn of(self, t: i64) -> i64 {
        let days = t.div_euclid(DAY);
        let (y, m, d) = civil(days);
        match self {
            Part::Year => y,
            Part::Quarter => (m - 1) / 3 + 1,
            Part::Month => m,
            Part::Day => d,
            // 1970-01-01 was a Thursday
            Part::Isodow => (days + 3).rem_euclid(7) + 1,
        }
    }
}

/// The start of a date in the form `YYYY-MM-DD`
pub fn start_of_date(s: &str) -> Option<i64> {
    let part = |r: std::ops::Range<usize>| s[r].parse::<i64>().ok();
    if !valid_date(s) {
        return None;
    }
    Some(days(part(0..4)?, part(5..7)?, part(8..10)?) * DAY)
}

pub fn in_range(t: i64) -> bool {
    (days(1, 1, 1) * DAY..days(10_000, 1, 1) * DAY).contains(&t)
}

/// `YYYY-MM-DD hh:mm:ss`, with up to 6 decimal places
pub fn parse_timestamp(s: &str) -> Option<i64> {
    let two = |s: &str, below: i64| {
        let ok = s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit());
        s.parse::<i64>().ok().filter(|n| ok && *n < below)
    };
    let (date, time) = s.split_once(' ')?;
    let (time, fraction) = time.split_once('.').map_or((time, None), |(t, f)| (t, Some(f)));
    let parts: Vec<&str> = time.split(':').collect();
    let [h, m, sec] = parts[..] else { return None };
    let micros = match fraction {
        None => 0,
        Some(f) if (1..=6).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => format!("{f:0<6}").parse().ok()?,
        Some(_) => return None,
    };
    Some(start_of_date(date)? + two(h, 24)? * HOUR + two(m, 60)? * 60 * SECOND + two(sec, 60)? * SECOND + micros)
}

/// The same with an offset from UTC at the end, such as `+09:00`
pub fn parse_timestamptz(s: &str) -> Option<i64> {
    let (local, offset) = s.split_at_checked(s.len().checked_sub(6)?)?;
    let sign = match offset.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hours = parse_timestamp(&format!("1970-01-01 {}:00", &offset[1..]))?;
    Some(parse_timestamp(local)? - sign * hours).filter(|t| hours <= 14 * HOUR && in_range(*t))
}

/// The date that contains a time
pub fn date_of(t: i64) -> String {
    let (y, m, d) = civil(t.div_euclid(DAY));
    format!("{y:04}-{m:02}-{d:02}")
}

/// What `date_trunc` keeps. The order is from the largest to the smallest
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Unit {
    Year,
    Quarter,
    Month,
    Week,
    Day,
    Hour,
    Minute,
}

impl Unit {
    pub const ALL: [Unit; 7] = [
        Unit::Year,
        Unit::Quarter,
        Unit::Month,
        Unit::Week,
        Unit::Day,
        Unit::Hour,
        Unit::Minute,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Unit::Year => "year",
            Unit::Quarter => "quarter",
            Unit::Month => "month",
            Unit::Week => "week",
            Unit::Day => "day",
            Unit::Hour => "hour",
            Unit::Minute => "minute",
        }
    }
}

/// The start of the year, month and so on that contains a time. Weeks start on Monday
pub fn truncate(t: i64, unit: Unit) -> i64 {
    let day = t.div_euclid(DAY);
    let (y, m, _) = civil(day);
    match unit {
        Unit::Year => days(y, 1, 1) * DAY,
        Unit::Quarter => days(y, (m - 1) / 3 * 3 + 1, 1) * DAY,
        Unit::Month => days(y, m, 1) * DAY,
        // 1970-01-01 is a Thursday
        Unit::Week => (day - (day + 3).rem_euclid(7)) * DAY,
        Unit::Day => day * DAY,
        Unit::Hour => t - t.rem_euclid(HOUR),
        Unit::Minute => t - t.rem_euclid(60 * SECOND),
    }
}

/// `YYYY-MM-DD hh:mm:ss`, with decimal places only if they are not 0
pub fn format_timestamp(t: i64) -> String {
    let (secs, micros) = (t.rem_euclid(DAY) / SECOND, t.rem_euclid(SECOND));
    let s = format!("{} {:02}:{:02}:{:02}", date_of(t), secs / 3600, secs / 60 % 60, secs % 60);
    if micros == 0 {
        s
    } else {
        format!("{s}.{micros:06}").trim_end_matches('0').to_string()
    }
}

/// The names of time zones that DuckDB and PostgreSQL both have.
/// Abbreviations and offsets are left out, because databases read some of them in different ways.
///
/// Next to each name is the first year from which every day starts at one clear point in time, in the past and by the current rules:
/// clocks are never set back over midnight, midnight never happens twice, and no day is skipped. `-` means that this still happens
fn zones() -> impl Iterator<Item = (&'static str, &'static str)> {
    include_str!("zones.txt")
        .lines()
        .map(|l| l.split_once('\t').expect("a name and a year"))
}

/// The first time (as a local time) from which every day in this zone starts at one clear point in time. None if there is none
pub fn clear_days_since(zone: &str) -> Option<i64> {
    let (_, year) = zones().find(|(z, _)| *z == zone)?;
    Some(days(year.parse().ok()?, 1, 1) * DAY)
}

/// Checks the name of a time zone. DuckDB creates a view with a wrong name and fails only when the view is read.
/// The error is the most similar name, if there is one
pub fn check_zone(name: &str) -> Result<(), Option<&'static str>> {
    if zones().any(|(z, _)| z == name) {
        return Ok(());
    }
    Err(nearest(name, zones().map(|(z, _)| z)))
}

/// The most similar one of the names, if there is one that the writer may have meant
pub fn nearest<'a>(name: &str, known: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let near = known.into_iter().map(|k| (edits(k, name), k)).min();
    near.filter(|(n, _)| n * 3 <= name.chars().count()).map(|(_, k)| k)
}

/// How many letters to add, remove or change to turn one name into the other, ignoring case
fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.to_lowercase().chars().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let best = (diagonal + (x != *y) as usize).min(row[j] + 1).min(row[j + 1] + 1);
            diagonal = std::mem::replace(&mut row[j + 1], best);
        }
    }
    row[b.len()]
}

/// The time that a clock in this time zone shows. None if this module does not know the rules of the zone at that time
pub fn local_time(t: i64, zone: &str) -> Option<i64> {
    // Zones whose offset has not changed since the start of this year
    let (minutes, since) = match zone {
        "UTC" => (0, 1),
        "Asia/Tokyo" => (9 * 60, 1952),
        "Asia/Seoul" => (9 * 60, 1989),
        "Asia/Shanghai" => (8 * 60, 1992),
        "Asia/Singapore" => (8 * 60, 1983),
        "Asia/Kolkata" => (5 * 60 + 30, 1946),
        _ => return None,
    };
    Some(t + minutes * 60 * SECOND).filter(|l| t >= days(since, 1, 1) * DAY && in_range(*l))
}

/// The point in time at which a clock in this zone shows this time. None if this module does not know the rules
pub fn from_local_time(local: i64, zone: &str) -> Option<i64> {
    let offset = local_time(local, zone)? - local;
    Some(local - offset).filter(|t| local_time(*t, zone) == Some(local))
}

/// The start of another month. `t` must be the start of a month
pub fn add_months(t: i64, n: i64) -> i64 {
    let (y, m, d) = civil(t.div_euclid(DAY));
    debug_assert!(d == 1 && t % DAY == 0, "not the start of a month");
    let months = y * 12 + m - 1 + n;
    days(months.div_euclid(12), months.rem_euclid(12) + 1, 1) * DAY
}

pub fn is_month_start(t: i64) -> bool {
    t % DAY == 0 && civil(t.div_euclid(DAY)).2 == 1
}

/// The start of the first period that does not start before this time
pub fn round_up(t: i64, unit: Unit) -> i64 {
    let start = truncate(t, unit);
    let longest = match unit {
        Unit::Year => 366 * DAY,
        Unit::Quarter => 92 * DAY,
        Unit::Month => 31 * DAY,
        Unit::Week => 7 * DAY,
        Unit::Day => DAY,
        Unit::Hour => HOUR,
        Unit::Minute => 60 * SECOND,
    };
    if start == t { t } else { truncate(start + longest, unit) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_days_agree() {
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(days(2000, 3, 1), 11_017);
        for d in days(1, 1, 1)..days(10_000, 1, 1) {
            let (y, m, day) = civil(d);
            assert_eq!(days(y, m, day), d);
            assert!((1..=12).contains(&m) && (1..=31).contains(&day), "{y}-{m}-{day}");
        }
        for s in [
            "0001-01-01",
            "1900-02-28",
            "1969-12-31",
            "2000-02-29",
            "2024-02-29",
            "2024-12-31",
            "9999-12-31",
        ] {
            assert_eq!(date_of(start_of_date(s).unwrap()), s);
        }
    }

    #[test]
    fn timestamps() {
        for s in [
            "2026-01-02 03:04:05",
            "1969-12-31 23:59:59.999999",
            "0001-01-01 00:00:00",
            "2026-01-02 03:04:05.5",
        ] {
            assert_eq!(format_timestamp(parse_timestamp(s).unwrap()), s);
        }
        for s in [
            "2026-01-02",
            "2026-01-02 03:04",
            "2026-01-02T03:04:05",
            "2026-01-02 24:00:00",
            "2026-01-02 03:04:60",
            "2026-02-29 03:04:05",
            "2026-01-02 3:04:05",
            "2026-01-02 03:04:+5",
            "2026-01-02 03:04:05.",
            "2026-01-02 03:04:05.1234567",
            "2026-01-02 03:04:05+09:00",
        ] {
            assert_eq!(parse_timestamp(s), None, "{s}");
        }
        let utc = parse_timestamp("2026-01-01 18:04:05");
        assert_eq!(parse_timestamptz("2026-01-02 03:04:05+09:00"), utc);
        assert_eq!(parse_timestamptz("2026-01-01 12:34:05-05:30"), utc);
        for s in [
            "2026-01-02 03:04:05",
            "2026-01-02 03:04:05Z",
            "2026-01-02 03:04:05+9",
            "2026-01-02 03:04:05+15:00",
            "0001-01-01 00:00:00+09:00",
            "日本語の文字列",
            "",
        ] {
            assert_eq!(parse_timestamptz(s), None, "{s}");
        }
    }

    #[test]
    fn truncated() {
        let t = parse_timestamp("2026-05-17 10:20:30.5").unwrap();
        let want = [
            "2026-01-01 00:00:00",
            "2026-04-01 00:00:00",
            "2026-05-01 00:00:00",
            "2026-05-11 00:00:00",
            "2026-05-17 00:00:00",
            "2026-05-17 10:00:00",
            "2026-05-17 10:20:00",
        ];
        for (unit, want) in Unit::ALL.into_iter().zip(want) {
            assert_eq!(format_timestamp(truncate(t, unit)), want);
        }
        for (unit, want) in [
            (Unit::Year, "2027-01-01"),
            (Unit::Quarter, "2026-07-01"),
            (Unit::Month, "2026-06-01"),
            (Unit::Week, "2026-05-18"),
            (Unit::Day, "2026-05-18"),
        ] {
            assert_eq!(date_of(round_up(t, unit)), want);
            assert_eq!(date_of(round_up(start_of_date(want).unwrap(), unit)), want);
        }
        let month = start_of_date("2024-03-01").unwrap();
        for (n, want) in [
            (-1, "2024-02-01"),
            (-3, "2023-12-01"),
            (0, "2024-03-01"),
            (10, "2025-01-01"),
            (-27, "2021-12-01"),
        ] {
            assert_eq!(date_of(add_months(month, n)), want);
        }
        for d in 0..1500 {
            let t = start_of_date("2023-01-01").unwrap() + d * DAY;
            for unit in Unit::ALL {
                let up = round_up(t + 1, unit);
                assert!(up > t && truncate(up, unit) == up && truncate(up - 1, unit) <= t, "{}", date_of(t));
            }
        }
        for (date, monday) in [
            ("2026-01-04", "2025-12-29"),
            ("2026-01-05", "2026-01-05"),
            ("0001-01-01", "0001-01-01"),
        ] {
            assert_eq!(date_of(truncate(start_of_date(date).unwrap(), Unit::Week)), monday);
        }
    }

    #[test]
    fn zones() {
        for z in ["UTC", "Asia/Tokyo", "America/Port-au-Prince", "America/Argentina/Buenos_Aires"] {
            assert_eq!(check_zone(z), Ok(()), "{z}");
        }
        for z in ["", "utc", "JST", "+09:00", "UTC+9", "Etc/GMT+9", "Asia/", "Asia/Tokyo'"] {
            assert!(check_zone(z).is_err(), "{z}");
        }
        assert_eq!(check_zone("Asia/Tokio"), Err(Some("Asia/Tokyo")));
        assert_eq!(check_zone("asia/tokyo"), Err(Some("Asia/Tokyo")));
        assert_eq!(check_zone("Asia/Yokohama"), Err(None));
        let t = parse_timestamp("2026-01-01 15:00:00").unwrap();
        assert_eq!(date_of(local_time(t, "Asia/Tokyo").unwrap()), "2026-01-02");
        assert_eq!(from_local_time(local_time(t, "Asia/Tokyo").unwrap(), "Asia/Tokyo"), Some(t));
        assert_eq!(clear_days_since("Asia/Tokyo"), start_of_date("1952-01-01"));
        assert_eq!(clear_days_since("America/Havana"), None);
        assert_eq!(local_time(t, "America/New_York"), None);
        assert_eq!(local_time(parse_timestamp("1950-06-01 00:00:00").unwrap(), "Asia/Tokyo"), None);
    }
}
