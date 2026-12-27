//! Moments in the past, as written by and for people.

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};

use crate::tree::Moment;

/// The moment that a comparison starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Since {
    At(Moment),
}

const INVALID: &str =
    "use an age such as 12h, 7d or 2w, or a date such as 2026-12-20 or \"2026-12-20 17:30\"";
const FUTURE: &str = "this moment is not in the past";

/// Reads an age, a date or a time. A date is the start of that day.
pub(crate) fn parse(text: &str, now: Timestamp, zone: &TimeZone) -> Result<Since, &'static str> {
    let moment = age(text, now)
        .or_else(|| text.parse::<Timestamp>().ok())
        .or_else(|| {
            let time: DateTime = text.parse().ok()?;
            zone.to_timestamp(time).ok()
        })
        .ok_or(INVALID)?;
    if moment >= now {
        return Err(FUTURE);
    }
    Ok(Since::At(nanoseconds(moment)))
}

fn age(text: &str, now: Timestamp) -> Option<Timestamp> {
    let unit = text.chars().last()?;
    let number = &text[..text.len() - unit.len_utf8()];
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: i64 = number.parse().ok()?;
    let hours = match unit {
        'h' => number,
        'd' => number.checked_mul(24)?,
        'w' => number.checked_mul(24 * 7)?,
        _ => return None,
    };
    now.checked_sub(0.seconds().try_hours(hours).ok()?).ok()
}

pub(crate) fn nanoseconds(moment: Timestamp) -> Moment {
    Moment::try_from(moment.as_nanosecond()).unwrap_or(if moment < Timestamp::UNIX_EPOCH {
        Moment::MIN
    } else {
        Moment::MAX
    })
}

pub(crate) fn timestamp(moment: Moment) -> Timestamp {
    Timestamp::from_nanosecond(moment.into()).unwrap_or_default()
}

/// Writes a moment in the time zone of the reader, to the minute.
pub(crate) fn local(moment: Moment, zone: &TimeZone) -> String {
    let time = timestamp(moment);
    time.to_zoned_datetime(zone.clone())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-27 12:00 UTC.
    const NOW: Moment = 1_798_372_800_000_000_000;

    fn parsed(text: &str) -> Result<String, &'static str> {
        let zone = TimeZone::fixed(jiff::tz::offset(1));
        let Since::At(moment) = parse(text, timestamp(NOW), &zone)?;
        Ok(local(moment, &zone))
    }

    #[test]
    fn reads_ages_dates_and_times() {
        for (text, expected) in [
            ("7d", "2026-12-20 13:00"),
            ("2w", "2026-12-13 13:00"),
            ("12h", "2026-12-27 01:00"),
            ("2026-12-20", "2026-12-20 00:00"),
            ("2026-12-20 17:30", "2026-12-20 17:30"),
            ("2026-12-20T17:30:09", "2026-12-20 17:30"),
            ("2026-12-20T17:30:00Z", "2026-12-20 18:30"),
        ] {
            assert_eq!(parsed(text).as_deref(), Ok(expected), "{text}");
        }
    }

    #[test]
    fn refuses_what_is_not_a_moment_in_the_past() {
        for text in [
            "",
            "7",
            "d",
            "7m",
            "-7d",
            "+7d",
            "7 d",
            "99999999999999d",
            "1e9h",
            "\u{663}d",
            "last week",
            "2026-13-01",
        ] {
            assert_eq!(parsed(text), Err(INVALID), "{text}");
        }
        for text in ["0d", "2026-12-28", "2026-12-27T12:00:00Z"] {
            assert_eq!(parsed(text), Err(FUTURE), "{text}");
        }
    }
}
