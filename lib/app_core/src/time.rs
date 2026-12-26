//! When entries happened, as people say it. An exact time is a date and a time to the second;
//! a time known only roughly (see `Entry::until`) is said by what its range lines up with in
//! local time: "around 14h" for 14:00 to 15:00, a day, a week, a month, a year, or else from
//! when until when.

use chrono::{
    Datelike, Duration, Locale, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Weekday,
};
use almanac_i18n::{Language, t};

/// When an event happened, in local time: at `when` exactly, or sometime from `when` until
/// `until` (seconds since the unix epoch).
pub fn label(when: u64, until: Option<u64>) -> String {
    label_in(&chrono::Local, when, until)
}

/// [`label`], in the time zone `tz`.
pub fn label_in<Tz: TimeZone>(tz: &Tz, when: u64, until: Option<u64>) -> String {
    // as the calendar and the clock there say it
    let at = |secs: u64| {
        tz.timestamp_opt(secs as i64, 0)
            .earliest()
            .map(|t| t.naive_local())
    };
    let Some(start) = at(when) else {
        return when.to_string();
    };
    let end = match until.map(at) {
        None => return start.format("%Y-%m-%d %H:%M:%S").to_string(),
        Some(Some(end)) if end > start => end,
        _ => return format!("{when}–{}", until.unwrap_or_default()),
    };
    calendar(&start, &end)
        .or_else(|| clock(&start, &end))
        .unwrap_or_else(|| span(&start, &end))
}

/// A value that's a time (seconds since the unix epoch), as a schema says to show it: its
/// local day, or to the minute (or the second, if it has some).
pub fn shown(secs: u64, how: almanac_common::schema::TimeShown) -> String {
    use almanac_common::schema::TimeShown;
    let Some(at) = chrono::Local.timestamp_opt(secs as i64, 0).earliest() else {
        return secs.to_string();
    };
    let format = match how {
        TimeShown::Date => "%Y-%m-%d",
        TimeShown::DateTime if at.second() == 0 => "%Y-%m-%d %H:%M",
        TimeShown::DateTime => "%Y-%m-%d %H:%M:%S",
    };
    at.format(format).to_string()
}

/// When the local day `date` (`yyyy-mm-dd`) starts, in seconds since the unix epoch.
pub fn day_start(date: &str) -> Option<u64> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let start = chrono::Local
        .from_local_datetime(&day.and_time(NaiveTime::MIN))
        .earliest()?;
    u64::try_from(start.timestamp()).ok()
}

/// A range of whole days, weeks, months or years, from midnight to midnight.
fn calendar(start: &NaiveDateTime, end: &NaiveDateTime) -> Option<String> {
    if start.time() != NaiveTime::MIN || end.time() != NaiveTime::MIN {
        return None;
    }
    let (first, after) = (start.date(), end.date());
    let last = after.pred_opt()?;
    let months = (after.year() - first.year()) * 12 + after.month() as i32 - first.month() as i32;
    let label = if first.day() == 1 && after.day() == 1 {
        if first.month() == 1 && after.month() == 1 {
            match after.year() - first.year() {
                1 => format!("{}", first.year()),
                _ => format!("{} – {}", first.year(), last.year()),
            }
        } else if months == 1 {
            month_year(first)
        } else if first.year() == last.year() {
            format!("{} – {}", month(first), month_year(last))
        } else {
            format!("{} – {}", month_year(first), month_year(last))
        }
    } else if after - first == Duration::days(1) {
        day(first)
    } else if after - first == Duration::days(7) && first.weekday() == Weekday::Mon {
        t!("time-week", day = day(first))
    } else if (first.year(), first.month()) == (last.year(), last.month()) {
        format!("{} – {}", first.format("%Y-%m-%d"), last.format("%d"))
    } else {
        format!("{} – {}", first.format("%Y-%m-%d"), last.format("%Y-%m-%d"))
    };
    Some(label)
}

/// A range of whole hours or minutes within a day (up to its end, the next midnight).
fn clock(start: &NaiveDateTime, end: &NaiveDateTime) -> Option<String> {
    if start.second() != 0 || end.second() != 0 {
        return None;
    }
    let date = start.date();
    // the day's end is 24h, not the next day's 0h
    let end_hour = match end.date() {
        d if d == date => end.hour(),
        d if Some(d) == date.succ_opt() && end.time() == NaiveTime::MIN => 24,
        _ => return None,
    };
    let label = if start.minute() == 0 && end.minute() == 0 {
        match end_hour - start.hour() {
            1 => t!("time-around", day = day(date), hour = start.hour()),
            _ => t!(
                "time-hours",
                day = day(date),
                from = start.hour(),
                to = end_hour
            ),
        }
    } else if *end - *start == Duration::minutes(1) {
        start.format("%Y-%m-%d %H:%M").to_string()
    } else {
        let end = if end_hour == 24 {
            "24:00".to_string()
        } else {
            end.format("%H:%M").to_string()
        };
        format!("{}, {} – {end}", day(date), start.format("%H:%M"))
    };
    Some(label)
}

/// Any other range, to the second, leaving out the day the end shares with the start.
fn span(start: &NaiveDateTime, end: &NaiveDateTime) -> String {
    let end = if end.date() == start.date() {
        end.format("%H:%M:%S")
    } else {
        end.format("%Y-%m-%d %H:%M:%S")
    };
    format!("{} – {end}", start.format("%Y-%m-%d %H:%M:%S"))
}

fn month(date: NaiveDate) -> String {
    let locale = match almanac_i18n::current() {
        Language::English => Locale::en_US,
        Language::Spanish => Locale::es_ES,
        Language::Portuguese => Locale::pt_BR,
        Language::Indonesian => Locale::id_ID,
    };
    date.format_localized("%B", locale).to_string()
}

fn month_year(date: NaiveDate) -> String {
    t!(
        "time-month",
        month = month(date),
        year = date.year().to_string()
    )
}

fn day(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    /// Seconds of a time in UTC+1, where the labels are said.
    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> u64 {
        zone()
            .with_ymd_and_hms(y, mo, d, h, mi, s)
            .unwrap()
            .timestamp() as u64
    }

    fn zone() -> FixedOffset {
        FixedOffset::east_opt(3600).unwrap()
    }

    fn label(from: u64, until: u64) -> String {
        label_in(&zone(), from, Some(until))
    }

    #[test]
    fn exact_times_are_to_the_second() {
        assert_eq!(
            label_in(&zone(), at(2026, 1, 5, 14, 3, 9), None),
            "2026-01-05 14:03:09"
        );
    }

    #[test]
    fn ranges_are_said_by_what_they_line_up_with() {
        let cases = [
            (
                at(2026, 1, 5, 14, 0, 0),
                at(2026, 1, 5, 15, 0, 0),
                "2026-01-05, around 14h",
            ),
            (
                at(2026, 1, 5, 13, 0, 0),
                at(2026, 1, 5, 16, 0, 0),
                "2026-01-05, 13–16h",
            ),
            (
                at(2026, 1, 5, 22, 0, 0),
                at(2026, 1, 6, 0, 0, 0),
                "2026-01-05, 22–24h",
            ),
            (
                at(2026, 1, 5, 14, 3, 0),
                at(2026, 1, 5, 14, 4, 0),
                "2026-01-05 14:03",
            ),
            (
                at(2026, 1, 5, 14, 20, 0),
                at(2026, 1, 5, 14, 50, 0),
                "2026-01-05, 14:20 – 14:50",
            ),
            (
                at(2026, 1, 5, 0, 0, 0),
                at(2026, 1, 6, 0, 0, 0),
                "2026-01-05",
            ),
            (
                at(2026, 1, 5, 0, 0, 0),
                at(2026, 1, 8, 0, 0, 0),
                "2026-01-05 – 07",
            ),
            (
                at(2026, 1, 30, 0, 0, 0),
                at(2026, 2, 2, 0, 0, 0),
                "2026-01-30 – 2026-02-01",
            ),
            (
                at(2026, 1, 5, 0, 0, 0),
                at(2026, 1, 12, 0, 0, 0),
                "the week of 2026-01-05",
            ),
            (
                at(2026, 1, 1, 0, 0, 0),
                at(2026, 2, 1, 0, 0, 0),
                "January 2026",
            ),
            (
                at(2026, 1, 1, 0, 0, 0),
                at(2026, 4, 1, 0, 0, 0),
                "January – March 2026",
            ),
            (
                at(2025, 11, 1, 0, 0, 0),
                at(2026, 2, 1, 0, 0, 0),
                "November 2025 – January 2026",
            ),
            (at(2026, 1, 1, 0, 0, 0), at(2027, 1, 1, 0, 0, 0), "2026"),
            (
                at(2024, 1, 1, 0, 0, 0),
                at(2026, 1, 1, 0, 0, 0),
                "2024 – 2025",
            ),
            (
                at(2026, 1, 5, 23, 30, 0),
                at(2026, 1, 6, 1, 0, 0),
                "2026-01-05 23:30:00 – 2026-01-06 01:00:00",
            ),
            (
                at(2026, 1, 5, 14, 0, 5),
                at(2026, 1, 5, 14, 0, 50),
                "2026-01-05 14:00:05 – 14:00:50",
            ),
        ];
        for (from, until, said) in cases {
            assert_eq!(label(from, until), said);
        }
    }

    #[test]
    fn they_follow_the_local_calendar() {
        // midnight to midnight in UTC is 1h to 1h here: not a day
        let utc_day = 1_767_571_200; // 2026-01-05 00:00 UTC
        assert_eq!(
            label(utc_day, utc_day + 86_400),
            "2026-01-05 01:00:00 – 2026-01-06 01:00:00"
        );
    }
}
