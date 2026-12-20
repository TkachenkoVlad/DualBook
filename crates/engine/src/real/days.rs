//! The company's days, in its cut-off time zone: when a day ends, and which
//! day a moment falls on. Every date in the books comes from here (the
//! period's start and end, the daily rebases and interest, the reporting
//! dates, a journal's date), so a change of zone moves them all together.
//!
//! The zone is the company setting in force; the books set it when they
//! open, rebuild or sync. UTC until then, and in tests.

use std::sync::RwLock;

use chrono::{Datelike, NaiveDate};
use jiff::Timestamp;
use jiff::civil;
use jiff::tz::{self, TimeZone};

static ZONE: RwLock<Option<TimeZone>> = RwLock::new(None);

/// The zone of the given IANA name, such as "Europe/Berlin".
pub fn zone(name: &str) -> Result<TimeZone, String> {
    if name == "UTC" {
        return Ok(TimeZone::UTC);
    }
    TimeZone::get(name).map_err(|_| format!("{name} isn't a time zone this Mac knows."))
}

/// Makes the named zone the one every date follows.
pub fn set_zone(name: &str) -> Result<(), String> {
    let z = zone(name)?;
    *ZONE.write().unwrap_or_else(|p| p.into_inner()) = Some(z);
    Ok(())
}

fn current() -> TimeZone {
    ZONE.read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .unwrap_or(TimeZone::UTC)
}

/// The last second of the day, as a Unix time.
pub fn day_end(day: NaiveDate) -> i64 {
    day_end_in(&current(), day)
}

/// The day a Unix time falls on.
pub fn date_of(unix: i64) -> NaiveDate {
    date_in(&current(), unix)
}

pub fn day_end_in(z: &TimeZone, day: NaiveDate) -> i64 {
    let dt = civil::date(day.year() as i16, day.month() as i8, day.day() as i8).at(23, 59, 59, 0);
    match z.to_timestamp(dt) {
        Ok(t) => t.as_second(),
        // Outside jiff's range: the UTC day, as before zones.
        Err(_) => day
            .and_hms_opt(23, 59, 59)
            .expect("valid time")
            .and_utc()
            .timestamp(),
    }
}

pub fn date_in(z: &TimeZone, unix: i64) -> NaiveDate {
    let Ok(t) = Timestamp::from_second(unix) else {
        return NaiveDate::default();
    };
    let d = z.to_datetime(t).date();
    NaiveDate::from_ymd_opt(d.year().into(), d.month() as u32, d.day() as u32).unwrap_or_default()
}

/// The zones offered on the Setup screen: UTC, then every place name in the
/// Mac's time zone database (Europe/Berlin, America/New_York…), sorted.
pub fn zones() -> Vec<String> {
    const REGIONS: [&str; 9] = [
        "Africa/",
        "America/",
        "Antarctica/",
        "Asia/",
        "Atlantic/",
        "Australia/",
        "Europe/",
        "Indian/",
        "Pacific/",
    ];
    let mut out: Vec<String> = tz::db()
        .available()
        .map(|n| n.as_str().to_string())
        .filter(|n| REGIONS.iter().any(|r| n.starts_with(r)))
        .collect();
    out.sort();
    out.dedup();
    out.insert(0, "UTC".into());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn utc_days_are_as_before() {
        // 31 Dec 2025 23:59:59 UTC.
        assert_eq!(day_end_in(&TimeZone::UTC, d(2025, 12, 31)), 1_767_225_599);
        assert_eq!(date_in(&TimeZone::UTC, 1_767_225_599), d(2025, 12, 31));
        assert_eq!(date_in(&TimeZone::UTC, 1_767_225_600), d(2026, 1, 1));
    }

    #[test]
    fn a_zone_moves_the_day_end() {
        // Berlin is an hour ahead of UTC in winter: its year ends at 22:59:59 UTC.
        let berlin = zone("Europe/Berlin").unwrap();
        assert_eq!(day_end_in(&berlin, d(2025, 12, 31)), 1_767_225_599 - 3600);
        // 23:30 UTC on 31 Dec is already 1 Jan in Berlin.
        assert_eq!(date_in(&berlin, 1_767_225_599 - 1800), d(2026, 1, 1));
        // New York is five hours behind: 1 Jan 03:00 UTC is still 31 Dec.
        let ny = zone("America/New_York").unwrap();
        assert_eq!(date_in(&ny, 1_767_225_600 + 3 * 3600), d(2025, 12, 31));
        // Summer time: Berlin is two hours ahead on 30 Jun.
        let june = d(2026, 6, 30)
            .and_hms_opt(23, 59, 59)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(day_end_in(&berlin, d(2026, 6, 30)), june - 7200);
    }

    #[test]
    fn unknown_zones_are_refused_and_the_list_is_usable() {
        assert!(zone("Mars/Olympus").is_err());
        let all = zones();
        assert_eq!(all[0], "UTC");
        assert!(all.iter().any(|z| z == "Europe/Berlin"));
        assert!(all.iter().any(|z| z == "America/New_York"));
    }
}
