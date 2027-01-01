//! Dates and times as texts.

use super::{Misfit, Reason, shortened};

/// In which order a date such as `03/02/2024` has its parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayOrder {
    DayFirst,
    MonthFirst,
}

/// A date with a time, or without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moment {
    /// 1 before Christ is -1, as people count.
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub has_time: bool,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// The digits behind the point, without zeros at the end.
    pub fraction: String,
    /// Seconds east of UTC.
    pub zone: Option<i32>,
    /// Such as `EUROPE/BERLIN`, which Oracle writes behind the zone.
    pub region: Option<String>,
}

fn digits(text: &str, lengths: std::ops::RangeInclusive<usize>) -> Option<u32> {
    let fits = lengths.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
    fits.then(|| text.parse().ok()).flatten()
}

fn is_leap(year: i64) -> bool {
    // There is no year 0, so 1 before Christ is a leap year.
    let year = if year < 0 { year + 1 } else { year };
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_of(year: i64, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 31,
    }
}

/// `12:30`, `12:30:05` or `12:30:05.25`, and in another form also `1:30 PM`.
fn clock(text: &str, is_free: bool) -> Option<(u32, u32, u32, String)> {
    let (text, half) = match text.rsplit_once(' ') {
        Some((text, "AM" | "am" | "a.m.")) if is_free => (text, Some(0)),
        Some((text, "PM" | "pm" | "p.m.")) if is_free => (text, Some(12)),
        _ => (text, None),
    };
    let mut parts = text.split(':');
    let hour = digits(parts.next()?, if is_free { 1..=2 } else { 2..=2 })?;
    let minute = digits(parts.next()?, 2..=2)?;
    let (second, fraction) = match parts.next() {
        None => (0, String::new()),
        Some(second) => {
            let (second, fraction) = second.split_once('.').unwrap_or((second, "0"));
            digits(fraction, 1..=9)?;
            (
                digits(second, 2..=2)?,
                fraction.trim_end_matches('0').to_owned(),
            )
        }
    };
    let hour = match half {
        None => hour,
        Some(_) if !(1..=12).contains(&hour) => return None,
        Some(half) => hour % 12 + half,
    };
    let fits = parts.next().is_none() && hour < 24 && minute < 60 && second < 60;
    fits.then_some((hour, minute, second, fraction))
}

/// `Z`, `+01`, `+01:00`, `+0100` or `+00:53:28`.
pub fn zone(text: &str) -> Option<i32> {
    if matches!(text, "Z" | "z" | "UTC" | "GMT") {
        return Some(0);
    }
    let (sign, rest) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let two = |at: usize| rest.get(at..at + 2).and_then(|part| digits(part, 2..=2));
    let bytes = rest.as_bytes();
    let (hours, minutes, seconds) = match rest.len() {
        2 => (two(0)?, 0, 0),
        4 => (two(0)?, two(2)?, 0),
        5 if bytes[2] == b':' => (two(0)?, two(3)?, 0),
        8 if bytes[2] == b':' && bytes[5] == b':' => (two(0)?, two(3)?, two(6)?),
        _ => return None,
    };
    if hours > 15 || minutes > 59 || seconds > 59 {
        return None;
    }
    i32::try_from(hours * 3600 + minutes * 60 + seconds)
        .ok()
        .map(|seconds| sign * seconds)
}

impl Moment {
    /// Reads the ISO form, and with an order also the forms that people write.
    pub fn read(value: &str, order: Option<DayOrder>) -> Result<Self, Misfit> {
        Self::read_with(value, order, None)
    }

    /// A year with two digits is one of the hundred that begin with `century_from`.
    pub fn read_with(
        value: &str,
        order: Option<DayOrder>,
        century_from: Option<i64>,
    ) -> Result<Self, Misfit> {
        let text = value.trim();
        let (text, before_christ) = match text.strip_suffix(" BC") {
            Some(text) => (text, true),
            None => (text, false),
        };
        let (minus, text) = match text.strip_prefix('-') {
            Some(text) => (true, text),
            None => (false, text),
        };
        let (date, time) = match text.find([' ', 'T']) {
            Some(at) => (&text[..at], text[at + 1..].trim()),
            None => (text, ""),
        };
        let iso = Self::iso_date(date);
        let is_free = iso.is_none();
        let (year, month, day) = match iso {
            Some(date) => date,
            None => Self::free_date(date, order, century_from).map_err(|problem| {
                problem.unwrap_or_else(|| {
                    let form = if time.is_empty() {
                        "2024-01-31"
                    } else {
                        "2024-01-31 12:30:00"
                    };
                    let text = format!("`{}` is no date such as {form}", shortened(value));
                    Misfit::new(Reason::Day, text)
                })
            })?,
        };
        if month == 0 || day == 0 {
            let text = format!(
                "`{}` is no day. MySQL writes it when there is none",
                shortened(value)
            );
            return Err(Misfit::new(Reason::NoDay, text));
        }
        let year = if minus || before_christ { -year } else { year };
        if year == 0 || month > 12 || day > days_of(year, month) {
            let order = match order.filter(|_| is_free) {
                None => "",
                Some(DayOrder::DayFirst) => " with the day first",
                Some(DayOrder::MonthFirst) => " with the month first",
            };
            let text = format!("there is no day `{}`{order}", shortened(value));
            return Err(Misfit::new(Reason::Day, text));
        }
        let mut moment = Self {
            year,
            month,
            day,
            has_time: false,
            hour: 0,
            minute: 0,
            second: 0,
            fraction: String::new(),
            zone: None,
            region: None,
        };
        if time.is_empty() {
            return if text.len() > date.len() {
                Err(format!("`{}` has no time behind the date", shortened(value)).into())
            } else {
                Ok(moment)
            };
        }
        let wrong = || {
            Misfit::from(format!(
                "`{}` has no time that can be read",
                shortened(value)
            ))
        };
        // `12:30:00 +01:00 EUROPE/BERLIN`, `12:30:00+01`, `12:30:00Z`
        let mut rest = time;
        if let Some((before, region)) = time.rsplit_once(' ')
            && region.starts_with(|c: char| c.is_ascii_alphabetic())
            && !matches!(region, "AM" | "PM" | "am" | "pm" | "a.m." | "p.m.")
            && (region.contains('/') || before.contains(['+', '-']))
            && region
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b))
        {
            moment.region = Some(region.to_owned());
            rest = before.trim_end();
        }
        let at = rest.find(['+', '-', 'Z', 'z', 'U', 'G']);
        if let Some(at) = at {
            moment.zone = Some(zone(&rest[at..]).ok_or_else(wrong)?);
            rest = rest[..at].trim_end();
        } else if moment.region.is_some() {
            return Err(wrong());
        }
        let (hour, minute, second, fraction) = clock(rest, is_free).ok_or_else(wrong)?;
        (moment.hour, moment.minute, moment.second) = (hour, minute, second);
        moment.fraction = fraction;
        moment.has_time = true;
        Ok(moment)
    }

    fn iso_date(date: &str) -> Option<(i64, u32, u32)> {
        let mut parts = date.split('-');
        let year = digits(parts.next()?, 4..=6)?;
        let month = digits(parts.next()?, 2..=2)?;
        let day = digits(parts.next()?, 2..=2)?;
        parts
            .next()
            .is_none()
            .then_some((i64::from(year), month, day))
    }

    /// `31.12.2024` or `12/31/2024`. The error is `None` when it doesn't even look like that.
    fn free_date(
        date: &str,
        order: Option<DayOrder>,
        century_from: Option<i64>,
    ) -> Result<(i64, u32, u32), Option<Misfit>> {
        let mark = date
            .chars()
            .find(|c| matches!(c, '/' | '.' | '-'))
            .ok_or(None)?;
        let parts: Vec<&str> = date.split(mark).collect();
        let [first, second, year] = parts[..] else {
            return Err(None);
        };
        let (Some(first), Some(second)) = (digits(first, 1..=2), digits(second, 1..=2)) else {
            return Err(None);
        };
        let short = digits(year, 2..=2).map(i64::from);
        let year = digits(year, 4..=4).map(i64::from);
        if year.or(short).is_none() {
            return Err(None);
        }
        let Some(order) = order else {
            return Err(Some(Misfit::new(
                Reason::Day,
                format!("`{}` isn't in the form 2024-01-31", shortened(date)),
            )));
        };
        let in_century =
            |(short, from): (i64, i64)| from + (short - from.rem_euclid(100)).rem_euclid(100);
        let year = year.or_else(|| short.zip(century_from).map(in_century));
        let Some(year) = year else {
            return Err(Some(Misfit::new(
                Reason::Century,
                format!(
                    "the year of `{}` has only two digits, so nobody knows the century",
                    shortened(date)
                ),
            )));
        };
        Ok(match order {
            DayOrder::DayFirst => (year, second, first),
            DayOrder::MonthFirst => (year, first, second),
        })
    }

    /// The same moment without a zone, for comparing two of them.
    pub fn in_utc(&self) -> Self {
        let mut moment = Self {
            zone: None,
            region: None,
            has_time: true,
            ..self.clone()
        };
        moment.shifted(-i64::from(self.zone.unwrap_or(0)));
        moment
    }

    pub fn has_clock(&self) -> bool {
        self.hour + self.minute + self.second > 0 || !self.fraction.is_empty()
    }

    /// The same moment in another zone, or a little later in the same one.
    pub fn shifted(&mut self, seconds: i64) {
        let clock = i64::from(self.hour * 3600 + self.minute * 60 + self.second) + seconds;
        let mut days = clock.div_euclid(86_400);
        let clock = clock.rem_euclid(86_400) as u32;
        (self.hour, self.minute, self.second) = (clock / 3600, clock / 60 % 60, clock % 60);
        while days > 0 {
            days -= 1;
            self.day += 1;
            if self.day > days_of(self.year, self.month) {
                (self.day, self.month) = (1, self.month + 1);
                if self.month > 12 {
                    self.month = 1;
                    self.year += if self.year == -1 { 2 } else { 1 };
                }
            }
        }
        while days < 0 {
            days += 1;
            self.day -= 1;
            if self.day == 0 {
                self.month -= 1;
                if self.month == 0 {
                    self.month = 12;
                    self.year -= if self.year == 1 { 2 } else { 1 };
                }
                self.day = days_of(self.year, self.month);
            }
        }
    }

    /// Rounds the fraction of the second to this many digits.
    pub fn rounded(&mut self, places: usize) {
        let Some((kept, rest)) = self.fraction.split_at_checked(places) else {
            return;
        };
        if rest.as_bytes().first().is_none_or(|digit| *digit < b'5') {
            self.fraction = kept.trim_end_matches('0').to_owned();
            return;
        }
        let up = kept.parse::<u64>().unwrap_or(0) + 1;
        let text = format!("{up:0places$}");
        if text.len() > places {
            self.fraction = String::new();
            self.shifted(1);
        } else {
            self.fraction = text.trim_end_matches('0').to_owned();
        }
    }

    /// `2024-01-31`, without a word about the era.
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year.abs(), self.month, self.day)
    }

    /// `12:30:05.25`
    pub fn clock(&self) -> String {
        let point = if self.fraction.is_empty() { "" } else { "." };
        format!(
            "{:02}:{:02}:{:02}{point}{}",
            self.hour, self.minute, self.second, self.fraction
        )
    }
}

/// `+01:00`, with seconds only where there are some.
pub fn zone_text(zone: i32) -> String {
    let sign = if zone < 0 { '-' } else { '+' };
    let zone = zone.abs();
    let seconds = match zone % 60 {
        0 => String::new(),
        seconds => format!(":{seconds:02}"),
    };
    format!("{sign}{:02}:{:02}{seconds}", zone / 3600, zone / 60 % 60)
}

/// A time of a day, or with `is_long` the time of MySQL, which can be negative and over 800 hours.
/// Returns the digits behind the point.
pub fn time_of_day(value: &str, is_long: bool) -> Option<&str> {
    let text = value.trim();
    let text = match text.strip_prefix('-') {
        Some(rest) if is_long => rest,
        Some(_) => return None,
        None => text,
    };
    let (text, fraction) = text.split_once('.').unwrap_or((text, "0"));
    digits(fraction, 1..=9)?;
    let mut parts = text.split(':');
    let hour = digits(parts.next()?, if is_long { 2..=3 } else { 2..=2 })?;
    let minute = digits(parts.next()?, 2..=2)?;
    let second = match parts.next() {
        Some(second) => digits(second, 2..=2)?,
        None => 0,
    };
    let is_midnight = hour == 24 && minute + second == 0;
    let hours = if is_long { 838 } else { 23 };
    let fits =
        parts.next().is_none() && (hour <= hours || is_midnight) && minute < 60 && second < 60;
    fits.then(|| fraction.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str, order: Option<DayOrder>) -> Result<String, String> {
        let read = Moment::read(text, order).map_err(|misfit| misfit.text);
        read.map(|moment| {
            let zone = moment.zone.map(zone_text).unwrap_or_default();
            let era = if moment.year < 0 { " BC" } else { "" };
            format!("{} {}{zone}{era}", moment.date(), moment.clock())
        })
    }

    #[test]
    fn a_date_is_read_only_when_it_can_mean_one_day() {
        for (text, meant) in [
            ("2024-02-29", "2024-02-29 00:00:00"),
            ("2024-01-31T12:30:00Z", "2024-01-31 12:30:00+00:00"),
            (
                "2024-01-31 12:30:00.1200+05:30",
                "2024-01-31 12:30:00.12+05:30",
            ),
            ("2024-01-31 12:30", "2024-01-31 12:30:00"),
            (
                "2024-01-31 12:30:00 +00:00 UTC",
                "2024-01-31 12:30:00+00:00",
            ),
            ("0044-03-15 BC", "0044-03-15 00:00:00 BC"),
            ("-0044-03-15 00:00:00", "0044-03-15 00:00:00 BC"),
            ("12024-01-01", "12024-01-01 00:00:00"),
            (
                "2024-07-01 12:00:00.000000 +02:00 EUROPE/BERLIN",
                "2024-07-01 12:00:00+02:00",
            ),
        ] {
            assert_eq!(read(text, None).as_deref(), Ok(meant), "{text}");
        }
        for text in [
            "2023-02-29",
            "2024-13-01",
            "0000-00-00",
            "2024-01-00",
            "24-01-31",
            "20240131",
            "2024-01-31 25:00:00",
            "2024-01-31 12",
            "2024-01-31T",
            "2024-1-31",
            "today",
            "45000",
            "2024-01-31 12:30:00 EUROPE/BERLIN",
            "2024-01-31 12:30:00 CET",
            "",
            "2024-01-31 1:30 PM",
        ] {
            assert!(read(text, None).is_err(), "{text}");
        }
        let error = read("03/02/2024", None).unwrap_err();
        assert_eq!(error, "`03/02/2024` isn't in the form 2024-01-31");
    }

    #[test]
    fn other_forms_need_somebody_who_says_what_they_mean() {
        for (text, day_first, month_first) in [
            ("03/02/2024", Ok("2024-02-03"), Ok("2024-03-02")),
            ("31.12.2024", Ok("2024-12-31"), Err(())),
            ("12/31/2024", Err(()), Ok("2024-12-31")),
            ("2024-02-03", Ok("2024-02-03"), Ok("2024-02-03")),
            ("3-2-24", Err(()), Err(())),
        ] {
            for (order, meant) in [
                (DayOrder::DayFirst, day_first),
                (DayOrder::MonthFirst, month_first),
            ] {
                let day = Moment::read(text, Some(order)).map(|moment| moment.date());
                assert_eq!(day.as_deref().map_err(|_| ()), meant, "{text}");
            }
        }
        let read = |text| read(text, Some(DayOrder::MonthFirst));
        assert_eq!(
            read("1/2/2024 1:30 PM").as_deref(),
            Ok("2024-01-02 13:30:00")
        );
        assert_eq!(
            read("1/2/2024 12:05:09 AM").as_deref(),
            Ok("2024-01-02 00:05:09")
        );
        assert!(read("1/2/2024 13:30 PM").is_err());
    }

    #[test]
    fn a_shift_goes_over_the_ends_of_months_and_years() {
        for (text, seconds, after) in [
            ("2024-12-31 23:30:00", 3600, "2025-01-01 00:30:00"),
            ("2024-03-01 00:30:00", -3600, "2024-02-29 23:30:00"),
            ("0001-01-01 00:00:00", -1, "0001-12-31 23:59:59 BC"),
            ("0001-12-31 23:59:59 BC", 1, "0001-01-01 00:00:00"),
        ] {
            let mut moment = Moment::read(text, None).unwrap();
            moment.shifted(seconds);
            let era = if moment.year < 0 { " BC" } else { "" };
            assert_eq!(format!("{} {}{era}", moment.date(), moment.clock()), after);
        }
        for (text, places, after) in [
            ("2024-12-31 23:59:59.9996", 3, "2025-01-01 00:00:00"),
            ("2024-12-31 23:59:59.0995", 3, "2024-12-31 23:59:59.1"),
            ("2024-12-31 23:59:58.5", 0, "2024-12-31 23:59:59"),
            ("2024-12-31 23:59:58.4", 0, "2024-12-31 23:59:58"),
        ] {
            let mut moment = Moment::read(text, None).unwrap();
            moment.rounded(places);
            assert_eq!(format!("{} {}", moment.date(), moment.clock()), after);
        }
    }

    #[test]
    fn times_without_a_day_have_the_range_of_their_database() {
        assert_eq!(time_of_day("12:30:05.250", false), Some("25"));
        assert_eq!(time_of_day("24:00:00", false), Some(""));
        assert_eq!(time_of_day("-838:59:59", true), Some(""));
        for text in ["-01:00:00", "24:00:01", "100:00:00", "1:30", "12", "12:60"] {
            assert_eq!(time_of_day(text, false), None, "{text}");
        }
        assert_eq!(time_of_day("839:00:00", true), None);
    }
}
