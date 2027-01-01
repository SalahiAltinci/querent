//! Puts the values of a column in order as a person expects it: numbers by their value, times by
//! time, texts without a look at capitals and accents, and null where the database has it.
//!
//! The engine has each value only as the text that the database shows, so it is read again here.

use std::{borrow::Cow, cmp::Ordering, net::IpAddr};

use querent_core::{Cell, Column, DatabaseKind, Row, RowOrder, ValueKind};
use querent_sql::{OwnOrder, compare_numbers};
use unicode_normalization::UnicodeNormalization;

const SECOND: i128 = 1_000_000_000;
const DAY: i128 = 24 * 60 * 60 * SECOND;

/// The numbers of the rows in their new order. Rows with the same value keep the order that `place`
/// has for them. `None` when a time is written in a way that can mean several, as PostgreSQL does
/// with some settings, or when `own` doesn't say where a value belongs. Then only the database can
/// sort.
pub fn sorted(
    rows: &[Row],
    column: &Column,
    own: &OwnOrder,
    order: RowOrder,
    kind: DatabaseKind,
    place: impl Fn(usize) -> usize,
) -> Option<Vec<usize>> {
    let mut keys = Vec::with_capacity(rows.len());
    for (at, row) in rows.iter().enumerate() {
        let text = row.get(order.column).and_then(Cell::as_str);
        let key = match text {
            Some(text) if *own == OwnOrder::Usual => Some(key(text, column, kind)?),
            Some(text) => Some(Key::Place(own.place(text)?)),
            None => None,
        };
        keys.push((key, place(at), at));
    }
    // Elsewhere it is the smallest.
    let null_is_largest = matches!(
        kind,
        DatabaseKind::Postgres | DatabaseKind::Oracle | DatabaseKind::Demo
    );
    let null_first = null_is_largest == order.descending;
    keys.sort_unstable_by(|(one, one_place, _), (other, other_place, _)| {
        let by_value = match (one, other) {
            (Some(one), Some(other)) if order.descending => other.compare(one),
            (Some(one), Some(other)) => one.compare(other),
            (one, other) if null_first => one.is_some().cmp(&other.is_some()),
            (one, other) => one.is_none().cmp(&other.is_none()),
        };
        by_value.then(one_place.cmp(other_place))
    });
    Some(keys.into_iter().map(|(.., at)| at).collect())
}

/// A value as it is compared. Those of different kinds stand in the order of this list.
enum Key<'a> {
    /// In a type with an order of its own.
    Place(u64),
    Number {
        value: f64,
        text: Cow<'a, str>,
        /// It has so few digits that no other number with so few has the same `value`.
        is_short: bool,
    },
    /// In billionths of a second.
    Time(i128),
    Address(IpAddr, u8),
    /// Without capitals and accents, and as it is.
    Text(Cow<'a, str>, &'a str),
    /// An array or a range.
    List(Vec<Key<'a>>),
}

impl<'a> Key<'a> {
    fn number(value: f64, text: Cow<'a, str>) -> Self {
        // An `f64` tells 15 digits apart, but not with an exponent such as in `1e-400`.
        let is_short = text.len() <= 15 && !text.bytes().any(|byte| byte.is_ascii_alphabetic());
        Self::Number {
            value,
            text,
            is_short,
        }
    }

    /// With many rows, reading the texts is what takes time. So they are only read when nothing else
    /// tells two values apart.
    fn compare(&self, other: &Self) -> Ordering {
        let rank = |key: &Self| match key {
            Self::Place(_) => 0,
            Self::Number { .. } => 1,
            Self::Time(_) => 2,
            Self::Address(..) => 3,
            Self::Text(..) => 4,
            Self::List(_) => 5,
        };
        match (self, other) {
            // Different numbers can become the same `f64`, but never change their order.
            (
                Self::Number {
                    value,
                    text,
                    is_short,
                },
                Self::Number {
                    value: other,
                    text: other_text,
                    is_short: other_is_short,
                },
            ) => value.total_cmp(other).then_with(|| {
                if *is_short && *other_is_short || text == other_text {
                    return Ordering::Equal;
                }
                compare_numbers(text, other_text).unwrap_or(Ordering::Equal)
            }),
            (Self::Place(one), Self::Place(other)) => one.cmp(other),
            (Self::Time(one), Self::Time(other)) => one.cmp(other),
            (Self::Address(one, size), Self::Address(other, other_size)) => {
                (one, size).cmp(&(other, other_size))
            }
            (Self::Text(one, text), Self::Text(other, other_text)) => {
                one.cmp(other).then_with(|| {
                    if text == other_text {
                        return Ordering::Equal;
                    }
                    letters(text).cmp(letters(other_text))
                })
            }
            (Self::List(one), Self::List(other)) => {
                let mut pairs = one.iter().zip(other);
                let different = pairs.find_map(|(one, other)| {
                    Some(one.compare(other)).filter(|order| *order != Ordering::Equal)
                });
                different.unwrap_or_else(|| one.len().cmp(&other.len()))
            }
            _ => rank(self).cmp(&rank(other)),
        }
    }
}

/// `a` comes before `A`, and both before `á`.
fn letters(text: &str) -> impl Iterator<Item = (String, bool)> {
    text.chars()
        .map(|char| (char.to_lowercase().collect(), char.is_uppercase()))
}

fn key<'a>(text: &'a str, column: &Column, kind: DatabaseKind) -> Option<Key<'a>> {
    let found = match column.kind {
        ValueKind::Number if is(column, "money") => money(text),
        ValueKind::Number | ValueKind::Json => number(text),
        // Everything is a text there.
        ValueKind::Text if kind == DatabaseKind::Redis => number(text),
        // Those of Oracle count as something else.
        ValueKind::Time | ValueKind::Other
            if column.kind == ValueKind::Time || is(column, "interval") =>
        {
            match time(text) {
                Some(time) => Some(Key::Time(time)),
                None if kind == DatabaseKind::Postgres => return None,
                // SQLite has no type for times, and some programs count seconds.
                None => number(text),
            }
        }
        ValueKind::Text | ValueKind::Other if is(column, "inet") || is(column, "cidr") => {
            address(text)
        }
        ValueKind::Other if is(column, "uuid") => None,
        ValueKind::Time | ValueKind::Other => number(text).or_else(|| list(text)),
        ValueKind::Text | ValueKind::Boolean | ValueKind::Binary => None,
    };
    Some(found.unwrap_or_else(|| as_text(text)))
}

fn is(column: &Column, name: &str) -> bool {
    column.type_name.to_ascii_lowercase().starts_with(name)
}

fn as_text(text: &str) -> Key<'_> {
    Key::Text(plain(text), text)
}

/// `NaN` comes last, as the databases have it.
fn number(text: &str) -> Option<Key<'_>> {
    // Most texts that are no number show it here.
    let first = text.bytes().next()?;
    if first.is_ascii_alphabetic() && !matches!(first, b'i' | b'I' | b'n' | b'N') {
        return None;
    }
    let value: f64 = text.parse().ok()?;
    let value = match value {
        value if value.is_nan() => f64::NAN,
        // Otherwise `-0` would be smaller than `0`.
        value => value + 0.0,
    };
    Some(Key::number(value, Cow::Borrowed(text)))
}

/// `-$1,234.50`. All values have the same digits behind the point, which can also be a comma.
fn money(text: &str) -> Option<Key<'_>> {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    let sign = if text.contains(['-', '(']) { "-" } else { "" };
    let number = format!("{sign}{digits}");
    Some(Key::number(number.parse().ok()?, Cow::Owned(number)))
}

fn address(text: &str) -> Option<Key<'_>> {
    let (address, size) = match text.split_once('/') {
        Some((address, size)) => (address, size.parse().ok()?),
        None => (text, u8::MAX),
    };
    Some(Key::Address(address.parse().ok()?, size))
}

/// `{1,2}`, `[1,5)` and `(1.5,2)`.
fn list(text: &str) -> Option<Key<'_>> {
    let inside = text.strip_prefix(['{', '[', '('])?;
    let inside = inside.trim_end_matches(['}', ']', ')']);
    if inside.is_empty() {
        return Some(Key::List(Vec::new()));
    }
    let parts = inside.split(',').enumerate();
    let keys = parts.map(|(at, part)| match (at, part) {
        // A range without a beginning.
        (0, "") => Key::number(f64::NEG_INFINITY, Cow::Borrowed("")),
        (_, part) => number(part).unwrap_or_else(|| as_text(part)),
    });
    Some(Key::List(keys.collect()))
}

/// Without capitals and accents.
fn plain(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return if text.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(text.to_ascii_lowercase())
        } else {
            Cow::Borrowed(text)
        };
    }
    let mut plain = String::with_capacity(text.len());
    for char in text.nfd() {
        match char {
            // The accents, each behind its letter. Other writings have marks that are letters.
            '\u{300}'..='\u{36f}' => {}
            'ß' | 'ẞ' => plain.push_str("ss"),
            'æ' | 'Æ' => plain.push_str("ae"),
            'œ' | 'Œ' => plain.push_str("oe"),
            'þ' | 'Þ' => plain.push_str("th"),
            'ø' | 'Ø' => plain.push('o'),
            'đ' | 'Đ' | 'ð' | 'Ð' => plain.push('d'),
            'ł' | 'Ł' => plain.push('l'),
            'ı' => plain.push('i'),
            char => plain.extend(char.to_lowercase()),
        }
    }
    Cow::Owned(plain)
}

/// A date, a time, both with or without a zone, or an interval.
fn time(text: &str) -> Option<i128> {
    match text {
        "infinity" => return Some(i128::MAX),
        "-infinity" => return Some(i128::MIN),
        _ => {}
    }
    date(text)
        .or_else(|| clock(text))
        .or_else(|| interval(text))
}

/// A part of a time. None has more digits than this, but in SQLite any text can look like one, and
/// its nanoseconds wouldn't fit.
fn digits(text: &str) -> Option<i128> {
    let all = matches!(text.len(), 1..=12) && text.bytes().all(|byte| byte.is_ascii_digit());
    all.then(|| text.parse().ok())?
}

/// `2024-01-31`, `2024-01-31 12:30:00.5+02`, `0044-03-15 BC` in PostgreSQL, and `-0044-03-15` in
/// Oracle.
fn date(text: &str) -> Option<i128> {
    let (text, is_before) = match text.strip_suffix(" BC") {
        Some(text) => (text, true),
        None => match text.strip_prefix('-') {
            Some(text) => (text, true),
            None => (text, false),
        },
    };
    let (day, time) = text.split_once([' ', 'T']).unwrap_or((text, ""));
    let mut parts = day.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || year.len() < 4 || month.len() != 2 || day.len() != 2 {
        return None;
    }
    let (year, month, day) = (digits(year)?, digits(month)?, digits(day)?);
    // MySQL has months and days with the number 0.
    let (month, day) = if month == 0 { (1, 0) } else { (month, day) };
    if month > 12 || day > 31 {
        return None;
    }
    // The year 1 comes right after the year 1 before Christ.
    let year = if is_before { 1 - year } else { year };
    let time = if time.is_empty() { 0 } else { clock(time)? };
    Some(days(year, month, day) * DAY + time)
}

/// Since a day in the year 0, with the calendar of today for all times.
fn days(year: i128, month: i128, day: i128) -> i128 {
    // The year begins in March here, so that a day more in February changes only its end.
    let year = if month <= 2 { year - 1 } else { year };
    let in_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let leap_days = year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    year * 365 + leap_days + in_year
}

/// `12:30:00.5+02`, and in MySQL also `-100:00:00`.
fn clock(text: &str) -> Option<i128> {
    let (rest, is_negative) = match text.strip_prefix('-') {
        Some(rest) => (rest, true),
        None => (text, false),
    };
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != ':' && c != '.');
    let (time, zone) = rest.split_at(end.unwrap_or(rest.len()));
    let time = hours(time)?;
    Some(if is_negative { -time } else { time } - zone_of(zone)?)
}

/// `12:30` or `12:30:00.5`
fn hours(text: &str) -> Option<i128> {
    let mut parts = text.split(':');
    let hours = digits(parts.next()?)?;
    let minutes = digits(parts.next()?)?;
    let (seconds, fraction) = match parts.next() {
        Some(seconds) => seconds.split_once('.').unwrap_or((seconds, "0")),
        None => ("0", "0"),
    };
    if parts.next().is_some() || fraction.len() > 9 {
        return None;
    }
    let seconds = (hours * 60 + minutes) * 60 + digits(seconds)?;
    Some(seconds * SECOND + digits(&format!("{fraction:0<9}"))?)
}

/// `+02`, `-03:30` or ` +02:00 Europe/Berlin`. Names alone can mean several zones.
fn zone_of(text: &str) -> Option<i128> {
    let text = text.trim_start();
    let text = text.split(' ').next().unwrap_or_default();
    let (sign, rest) = match text.split_at_checked(1) {
        None => return Some(0),
        Some(("Z", "")) => return Some(0),
        Some(("+", rest)) => (1, rest),
        Some(("-", rest)) => (-1, rest),
        Some(_) => return None,
    };
    if rest.contains(':') {
        return Some(sign * hours(rest)?);
    }
    Some(sign * digits(rest)? * 60 * 60 * SECOND)
}

/// `1 year 2 mons -3 days 04:05:06` in PostgreSQL, where a month has 30 days when intervals are
/// compared. `+01 02:03:04.5` and `+01-02` in Oracle.
fn interval(text: &str) -> Option<i128> {
    let (sign, rest) = match text.split_at_checked(1)? {
        ("+", rest) => (1, rest),
        ("-", rest) => (-1, rest),
        _ => (1, text),
    };
    if rest.len() < text.len() {
        let parts = rest.split_once(' ').map(|(days, time)| (days, hours(time)));
        if let Some((days, Some(time))) = parts {
            return Some(sign * (digits(days)? * DAY + time));
        } else if let Some((years, months)) = rest.split_once('-') {
            return Some(sign * (digits(years)? * 12 + digits(months)?) * 30 * DAY);
        }
    }
    let mut words = text.split(' ');
    let mut total = 0;
    while let Some(word) = words.next() {
        if word.contains(':') {
            total += clock(word.strip_prefix('+').unwrap_or(word))?;
            continue;
        }
        let number: i128 = word.parse().ok()?;
        total += number
            * match words.next()? {
                "year" | "years" => 360 * DAY,
                "mon" | "mons" => 30 * DAY,
                "day" | "days" => DAY,
                _ => return None,
            };
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(type_name: &str, kind: ValueKind) -> Column {
        Column {
            name: "x".to_owned(),
            type_name: type_name.to_owned(),
            kind,
            source: None,
        }
    }

    fn rows(values: &[Option<&str>]) -> Vec<Row> {
        let cell = |value: &Option<&str>| match value {
            Some(text) => Cell::Text((*text).to_owned()),
            None => Cell::Null,
        };
        values.iter().map(|value| vec![cell(value)]).collect()
    }

    fn order(
        kind: DatabaseKind,
        column: &Column,
        values: &[Option<&str>],
        descending: bool,
    ) -> Option<Vec<usize>> {
        let wanted = RowOrder {
            column: 0,
            descending,
        };
        sorted(
            &rows(values),
            column,
            &OwnOrder::Usual,
            wanted,
            kind,
            |at| at,
        )
    }

    /// Each of these lists is in order, and comes out of it from any other one.
    fn stays(kind: DatabaseKind, type_name: &str, value_kind: ValueKind, values: &[&str]) {
        let column = column(type_name, value_kind);
        let count = values.len();
        for step in 1..count.max(2) {
            // Turned around, and with the others mixed in.
            let mixed: Vec<usize> = (0..step)
                .flat_map(|first| (first..count).step_by(step))
                .rev()
                .collect();
            let given: Vec<_> = mixed.iter().map(|at| Some(values[*at])).collect();
            let found = order(kind, &column, &given, false).unwrap();
            let found: Vec<&str> = found.iter().map(|at| given[*at].unwrap()).collect();
            assert_eq!(found, values, "{type_name}");
        }
    }

    #[test]
    fn numbers_go_by_their_value() {
        use DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};
        let number = ValueKind::Number;
        stays(
            Postgres,
            "numeric",
            number,
            &[
                "-Infinity",
                "-10",
                "-9.5",
                "0",
                "0.1",
                "0.1000000000000000055",
                "2",
                "10",
                "9007199254740992",
                "9007199254740993",
                "1e+20",
                "Infinity",
                "NaN",
            ],
        );
        stays(
            Postgres,
            "money",
            number,
            &["-$1,234.50", "-$1.00", "$0.99", "$9.00", "$1,234.50"],
        );
        stays(Mysql, "year", number, &["1999", "2024"]);
        stays(
            Oracle,
            "BINARY_DOUBLE",
            number,
            &["-Inf", "0", "1e-401", "1e-400", "0.1", "1e20", "Inf", "Nan"],
        );
        // SQLite keeps whatever somebody has written into the column.
        stays(
            Sqlite,
            "INTEGER",
            number,
            &["-3", "9", "10", "007a", "many"],
        );
        stays(Redis, "double", number, &["-inf", "1.5", "inf"]);
        stays(Redis, "string", ValueKind::Text, &["9", "10", "A", "b"]);
    }

    #[test]
    fn times_go_by_time() {
        use DatabaseKind::{Mysql, Oracle, Postgres, Sqlite};
        let time = ValueKind::Time;
        stays(
            Postgres,
            "date",
            time,
            &[
                "-infinity",
                "0044-03-15 BC",
                "0001-12-31 BC",
                "0001-01-01",
                "1999-12-31",
                "2000-02-29",
                "2000-03-01",
                "12024-01-01",
                "infinity",
            ],
        );
        stays(
            Postgres,
            "timestamp with time zone",
            time,
            &[
                "0044-03-15 00:00:00+00 BC",
                "2024-10-27 00:15:00+00",
                "2024-10-27 02:30:00+02",
                "2024-10-27 02:30:00+01",
                "2024-10-27 02:30:00-03:30",
                "2024-10-27 23:59:59.123456+00",
            ],
        );
        stays(
            Postgres,
            "interval",
            time,
            &[
                "-1 years",
                "-1 days +02:03:00",
                "-00:00:01",
                "00:00:00",
                "23:59:59.5",
                "1 day",
                "3 days 04:05:06",
                "1 mon",
                "1 mon 2 days 03:04:05",
                "1 year 2 mons",
            ],
        );
        stays(
            Mysql,
            "time",
            time,
            &["-23:59:59", "00:00:00", "09:00:00", "100:00:00"],
        );
        stays(
            Mysql,
            "datetime",
            time,
            &[
                "0000-00-00 00:00:00",
                "1000-01-01 00:00:00",
                "2024-01-31 23:00:00.5",
            ],
        );
        stays(
            Oracle,
            "TIMESTAMP(6) WITH TIME ZONE",
            time,
            &[
                "-0044-03-15 00:00:00.000000 +00:00",
                "2024-02-29 12:00:00.000000 +02:00 Europe/Berlin",
                "2024-02-29 11:00:00.000000 +00:00",
                "2024-02-29 11:00:00.000000 -05:30",
            ],
        );
        stays(
            Oracle,
            "INTERVAL DAY(2) TO SECOND(6)",
            ValueKind::Other,
            &[
                "-01 00:00:00.000000",
                "-00 00:00:01.000000",
                "+00 23:00:00.000000",
                "+09 00:00:00.000000",
                "+10 00:00:00.000000",
            ],
        );
        stays(
            Oracle,
            "INTERVAL YEAR(2) TO MONTH",
            ValueKind::Other,
            &["-03-00", "+01-02", "+01-11", "+10-00"],
        );
        // As numbers, as texts, and what is none.
        stays(
            Sqlite,
            "DATE",
            time,
            &["1700000000", "1999-12-31", "2024-01-31T10:00", "soon"],
        );
    }

    #[test]
    fn times_that_can_mean_several_are_left_to_the_database() {
        let time = column("timestamp", ValueKind::Time);
        for text in ["02/03/2024", "2024-01-31 12:00:00 CET", "@ 1 day", "1-2"] {
            let found = order(DatabaseKind::Postgres, &time, &[Some(text)], false);
            assert_eq!(found, None, "{text}");
        }
        // No clock, but it has the form of one.
        let text = format!("{}:00", "9".repeat(38));
        let found = order(DatabaseKind::Postgres, &time, &[Some(&text)], false);
        assert_eq!(found, None);
    }

    #[test]
    fn texts_go_by_their_letters() {
        stays(
            DatabaseKind::Postgres,
            "text",
            ValueKind::Text,
            &[
                "",
                "10",
                "9",
                "a",
                "A",
                "á",
                "ab",
                "AB",
                "Äpfel",
                "apple",
                "Åsa",
                "b",
                "Eclair",
                "éclair",
                "Øre",
                "Straße",
                "strasse x",
                "Zebra",
                "яблоко",
                "日本",
            ],
        );
        stays(
            DatabaseKind::Mysql,
            "varbinary(3)",
            ValueKind::Binary,
            &["0x", "0x00", "0x00FF", "0x0A"],
        );
        stays(
            DatabaseKind::Postgres,
            "boolean",
            ValueKind::Boolean,
            &["f", "t"],
        );
    }

    #[test]
    fn other_values_go_by_their_parts() {
        let other = ValueKind::Other;
        let kind = DatabaseKind::Postgres;
        stays(
            kind,
            "integer[]",
            other,
            &["{}", "{-2,5}", "{9}", "{9,1}", "{10,1}"],
        );
        stays(
            kind,
            "int4range",
            other,
            &["(,3)", "[1,5)", "[1,10)", "[1,)", "[2,3)", "[10,11)"],
        );
        stays(
            kind,
            "inet",
            other,
            &["9.0.0.1", "10.0.0.0/8", "10.0.0.9", "10.0.0.10", "::1"],
        );
        stays(
            kind,
            "uuid",
            other,
            &[
                "00000000-0000-0000-0000-00000000000a",
                "1e000000-0000-0000-0000-000000000000",
            ],
        );
        // A column of SQLite without a type.
        stays(DatabaseKind::Sqlite, "", other, &["2", "10", "a", "B"]);
    }

    #[test]
    fn a_type_can_have_an_order_of_its_own() {
        let column = column("priority", ValueKind::Text);
        let own = OwnOrder::Enum(["low", "normal", "high"].map(str::to_owned).into());
        let sorted = |values: &[Option<&str>], descending| {
            let wanted = RowOrder {
                column: 0,
                descending,
            };
            let kind = DatabaseKind::Postgres;
            sorted(&rows(values), &column, &own, wanted, kind, |at| at)
        };
        let values = [Some("high"), None, Some("low"), Some("normal")];
        assert_eq!(sorted(&values, false), Some(vec![2, 3, 0, 1]));
        assert_eq!(sorted(&values, true), Some(vec![1, 0, 3, 2]));
        // Nobody here knows where it belongs.
        assert_eq!(sorted(&[Some("low"), Some("urgent")], false), None);
    }

    #[test]
    fn null_stands_where_the_database_has_it() {
        let column = column("integer", ValueKind::Number);
        let values = [Some("2"), None, Some("1"), None];
        for (kind, up, down) in [
            (DatabaseKind::Postgres, [2, 0, 1, 3], [1, 3, 0, 2]),
            (DatabaseKind::Oracle, [2, 0, 1, 3], [1, 3, 0, 2]),
            (DatabaseKind::Mysql, [1, 3, 2, 0], [0, 2, 1, 3]),
            (DatabaseKind::Sqlite, [1, 3, 2, 0], [0, 2, 1, 3]),
            (DatabaseKind::Redis, [1, 3, 2, 0], [0, 2, 1, 3]),
        ] {
            assert_eq!(
                order(kind, &column, &values, false).unwrap(),
                up,
                "{kind:?}"
            );
            assert_eq!(
                order(kind, &column, &values, true).unwrap(),
                down,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn rows_with_the_same_value_keep_their_order_in_both_directions() {
        let column = column("integer", ValueKind::Number);
        let rows = rows(&[Some("1"), Some("2"), Some("1.0"), Some("2")]);
        for (descending, expected) in [(false, [2, 0, 3, 1]), (true, [3, 1, 2, 0])] {
            let order = RowOrder {
                column: 0,
                descending,
            };
            // The last one was the first before.
            let found = sorted(
                &rows,
                &column,
                &OwnOrder::Usual,
                order,
                DatabaseKind::Mysql,
                |at| 9 - at,
            );
            assert_eq!(found.unwrap(), expected);
        }
    }
}
