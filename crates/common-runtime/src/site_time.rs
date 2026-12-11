//! The building's local time. Schedules (the nightly trunk to the partner's hub, the hub's
//! route plan, the first delivery of the day) are set in local time of day, "HH:MM", and follow
//! the clocks going forward and back. The site is in the UK (`Europe/London`); `SITE_TIMEZONE`
//! names another IANA zone.

use std::sync::OnceLock;

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;

/// The site's time zone.
pub fn zone() -> Tz {
    static ZONE: OnceLock<Tz> = OnceLock::new();
    *ZONE.get_or_init(|| {
        std::env::var("SITE_TIMEZONE")
            .ok()
            .and_then(|z| z.trim().parse().ok())
            .unwrap_or(chrono_tz::Europe::London)
    })
}

/// "HH:MM" as a time of day.
pub fn parse_time(s: &str) -> Result<NaiveTime, String> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").map_err(|_| format!("time {s:?} isn't HH:MM"))
}

/// A comma-separated list of "HH:MM" times, e.g. "14:00, 20:00".
pub fn parse_times(s: &str) -> Result<Vec<NaiveTime>, String> {
    let mut times = s
        .split(',')
        .filter(|t| !t.trim().is_empty())
        .map(parse_time)
        .collect::<Result<Vec<_>, _>>()?;
    times.sort();
    times.dedup();
    Ok(times)
}

/// The local date at an instant.
pub fn local_date(at: DateTime<Utc>) -> NaiveDate {
    at.with_timezone(&zone()).date_naive()
}

/// The local time of day at an instant.
pub fn local_time(at: DateTime<Utc>) -> NaiveTime {
    at.with_timezone(&zone()).time()
}

/// The instant a local date and time of day happen. A time skipped when the clocks go forward
/// is taken an hour later; one that happens twice when they go back, the first time.
pub fn at_local(date: NaiveDate, time: NaiveTime) -> DateTime<Utc> {
    let zone = zone();
    let naive = date.and_time(time);
    zone.from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            zone.from_local_datetime(&(naive + Duration::hours(1)))
                .earliest()
        })
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&naive))
}

/// The first of `times` (local times of day) strictly after `after`; `None` if there are none.
pub fn next_at(after: DateTime<Utc>, times: &[NaiveTime]) -> Option<DateTime<Utc>> {
    let today = local_date(after);
    (0..=2)
        .flat_map(|d| {
            times
                .iter()
                .map(move |t| at_local(today + Duration::days(d), *t))
        })
        .filter(|t| *t > after)
        .min()
}

/// "Thu 10 Dec".
pub fn day_label(date: NaiveDate) -> String {
    date.format("%a %-d %b").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn next_departure_is_later_today_or_tomorrow() {
        let times = parse_times("20:00").unwrap();
        // 9 Dec is GMT: local = UTC.
        assert_eq!(
            next_at(utc("2026-12-09T14:00:00Z"), &times),
            Some(utc("2026-12-09T20:00:00Z"))
        );
        assert_eq!(
            next_at(utc("2026-12-09T20:00:00Z"), &times),
            Some(utc("2026-12-10T20:00:00Z"))
        );
        // 1 Jul is BST: 20:00 local is 19:00 UTC.
        assert_eq!(
            next_at(utc("2026-07-01T12:00:00Z"), &times),
            Some(utc("2026-07-01T19:00:00Z"))
        );
        assert_eq!(next_at(utc("2026-07-01T12:00:00Z"), &[]), None);
    }

    #[test]
    fn times_parse_and_sort() {
        let times = parse_times(" 20:00,14:00 ,20:00").unwrap();
        assert_eq!(
            times,
            vec![parse_time("14:00").unwrap(), parse_time("20:00").unwrap()]
        );
        assert!(parse_time("8").is_err());
        assert!(parse_time("24:00").is_err());
    }

    #[test]
    fn the_clocks_going_forward() {
        // 29 Mar 2026: 01:00 GMT jumps to 02:00 BST, so 01:30 doesn't happen.
        let date = NaiveDate::from_ymd_opt(2026, 3, 29).unwrap();
        assert_eq!(
            at_local(date, parse_time("01:30").unwrap()),
            utc("2026-03-29T01:30:00Z")
        );
        assert_eq!(day_label(date), "Sun 29 Mar");
    }
}
