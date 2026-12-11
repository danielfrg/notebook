//! Times as the app writes them: file times in UTC, to the nanosecond.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A moment as whole seconds since 1970 and the nanoseconds after them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Moment {
    pub seconds: i64,
    pub nanos: u32,
}

impl From<SystemTime> for Moment {
    fn from(time: SystemTime) -> Self {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Self {
                seconds: after.as_secs().cast_signed(),
                nanos: after.subsec_nanos(),
            },
            Err(before) => {
                let before = before.duration();
                if before.subsec_nanos() == 0 {
                    Self {
                        seconds: -before.as_secs().cast_signed(),
                        nanos: 0,
                    }
                } else {
                    Self {
                        seconds: -before.as_secs().cast_signed() - 1,
                        nanos: 1_000_000_000 - before.subsec_nanos(),
                    }
                }
            }
        }
    }
}

impl From<Moment> for SystemTime {
    fn from(moment: Moment) -> Self {
        if moment.seconds >= 0 {
            UNIX_EPOCH + Duration::new(moment.seconds.cast_unsigned(), moment.nanos)
        } else {
            UNIX_EPOCH - Duration::from_secs(moment.seconds.unsigned_abs()) + Duration::from_nanos(moment.nanos.into())
        }
    }
}

impl serde::Serialize for Moment {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.rfc3339())
    }
}

const SECONDS_PER_DAY: i64 = 86_400;

/// The year, month and day of a number of days since 1970-01-01.
const fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };

    (year, month, day)
}

impl Moment {
    pub const fn from_seconds(seconds: i64) -> Self {
        Self { seconds, nanos: 0 }
    }

    /// Nanoseconds since 1970.
    pub fn unix_nanos(self) -> i128 {
        i128::from(self.seconds) * 1_000_000_000 + i128::from(self.nanos)
    }

    /// Without what is less than a second.
    pub const fn to_the_second(self) -> Self {
        Self::from_seconds(self.seconds)
    }

    fn fields(self) -> (i64, u32, u32, i64, i64, i64) {
        let (year, month, day) = civil(self.seconds.div_euclid(SECONDS_PER_DAY));
        let seconds = self.seconds.rem_euclid(SECONDS_PER_DAY);

        (year, month, day, seconds / 3600, seconds / 60 % 60, seconds % 60)
    }

    /// RFC 3339 in UTC, with as many digits of a second as the time has: `2026-07-10T12:00:20.5Z`.
    pub fn rfc3339(self) -> String {
        let (year, month, day, hour, minute, second) = self.fields();
        let mut text = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
        if self.nanos != 0 {
            let fraction = format!("{:09}", self.nanos);
            text.push('.');
            text.push_str(fraction.trim_end_matches('0'));
        }
        text.push('Z');

        text
    }

    /// `yyyymmdd-hhmmss` in UTC, which starts the name of a trashed entry.
    pub fn trash_stamp(self) -> String {
        let (year, month, day, hour, minute, second) = self.fields();

        format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
    }

    /// The date of an HTTP header: `Fri, 10 Jul 2026 12:00:00 GMT`.
    pub fn http_date(self) -> String {
        const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
        let (year, month, day, hour, minute, second) = self.fields();
        let weekday = DAYS[self.seconds.div_euclid(SECONDS_PER_DAY).rem_euclid(7) as usize];

        format!(
            "{weekday}, {day:02} {} {year:04} {hour:02}:{minute:02}:{second:02} GMT",
            MONTHS[month as usize - 1]
        )
    }

    /// The date of an HTTP header, in the one format browsers send.
    pub fn parse_http_date(text: &str) -> Option<Self> {
        let text = text.as_bytes();
        if text.len() != 29 || &text[3..5] != b", " || &text[25..] != b" GMT" {
            return None;
        }
        let day = digits(&text[5..], 2)?;
        let month = MONTHS.iter().position(|name| name.as_bytes() == &text[8..11])? as u32 + 1;
        let year = i64::from(digits(&text[12..], 4)?);
        let (hour, minute, second) = (
            digits(&text[17..], 2)?,
            digits(&text[20..], 2)?,
            digits(&text[23..], 2)?,
        );
        let separators = [text[7], text[11], text[16], text[19], text[22]];
        if separators != *b"   ::" || day < 1 || day > days_in(month, year) || hour > 23 || minute > 59 || second > 59 {
            return None;
        }

        Some(Self::from_seconds(
            days_from_civil(year, month, day) * SECONDS_PER_DAY + i64::from(hour * 3600 + minute * 60 + second),
        ))
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn digits(text: &[u8], count: usize) -> Option<u32> {
    let text = text.get(..count)?;
    if !text.iter().all(u8::is_ascii_digit) {
        return None;
    }

    std::str::from_utf8(text).ok()?.parse().ok()
}

pub const fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub const fn days_in(month: u32, year: i64) -> u32 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a date.
pub const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = if month > 2 { month - 3 } else { month + 9 } as i64;
    let day_of_year = (153 * shifted_month + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;

    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_written_as_go_wrote_them() {
        let moment = Moment {
            seconds: 1_783_684_820,
            nanos: 500_000_000,
        };
        assert_eq!(moment.rfc3339(), "2026-07-10T12:00:20.5Z");
        assert_eq!(moment.to_the_second().rfc3339(), "2026-07-10T12:00:20Z");
        assert_eq!(moment.trash_stamp(), "20260710-120020");
        assert_eq!(moment.http_date(), "Fri, 10 Jul 2026 12:00:20 GMT");
        assert_eq!(
            Moment {
                seconds: 0,
                nanos: 123_456_789
            }
            .rfc3339(),
            "1970-01-01T00:00:00.123456789Z"
        );
        assert_eq!(Moment::from_seconds(-1).rfc3339(), "1969-12-31T23:59:59Z");
        assert_eq!(
            Moment::parse_http_date("Fri, 10 Jul 2026 12:00:20 GMT"),
            Some(Moment::from_seconds(1_783_684_820))
        );
        assert_eq!(Moment::parse_http_date("Fri, 31 Feb 2026 12:00:20 GMT"), None);
        assert_eq!(Moment::parse_http_date("yesterday"), None);
    }

    #[test]
    fn system_times_round_trip() {
        for moment in [
            Moment { seconds: 5, nanos: 7 },
            Moment { seconds: -5, nanos: 7 },
            Moment { seconds: -5, nanos: 0 },
        ] {
            assert_eq!(Moment::from(SystemTime::from(moment)), moment);
        }
    }
}
