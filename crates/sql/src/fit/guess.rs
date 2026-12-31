//! Which type a new column gets, by all of its values. A type that would change one of them is out,
//! so whatever isn't certain becomes a text.

use super::{
    Given, Reading,
    number::{Number, plain},
    time::Moment,
};
use crate::Dialect;

/// Watches the values of a column.
#[derive(Debug, Clone)]
pub struct Guess {
    has_values: bool,
    is_boolean: bool,
    is_integer: bool,
    is_decimal: bool,
    /// All numbers come back from a floating point number as they were.
    is_float: bool,
    is_date: bool,
    is_moment: bool,
    /// Whether the times have a zone. Both kinds together make a text.
    zone: Option<bool>,
    is_json: bool,
    most_whole: i64,
    most_fraction: i64,
    /// Of the second.
    most_places: usize,
    in_timestamps: bool,
    longest: usize,
    /// Zeros in front made a text of a column with nothing but digits.
    pub kept_zeros: bool,
}

impl Default for Guess {
    fn default() -> Self {
        Self {
            has_values: false,
            is_boolean: true,
            is_integer: true,
            is_decimal: true,
            is_float: true,
            is_date: true,
            is_moment: true,
            zone: None,
            is_json: true,
            most_whole: 0,
            most_fraction: 0,
            most_places: 0,
            in_timestamps: true,
            longest: 0,
            kept_zeros: false,
        }
    }
}

impl Guess {
    /// `is_text` for a text of a JSON file, which stays one whatever is in it, unless it is a date.
    pub fn add(&mut self, given: Given<'_>, is_text: bool, reading: &Reading) {
        let value = given.text();
        self.has_values = true;
        self.longest = self.longest.max(value.len());
        self.is_json &= matches!(given, Given::Json(text) if text.starts_with(['{', '[']));
        self.is_boolean &=
            !is_text && (value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false"));
        if self.is_decimal {
            self.number(given, is_text, reading);
        }
        if self.is_date || self.is_moment {
            match Moment::read(value, reading.dates) {
                Ok(moment) if moment.year > 0 && moment.year < 10_000 => {
                    self.is_date &= !moment.has_time;
                    let has_zone = moment.zone.or(reading.zone).is_some() && moment.has_time;
                    self.is_moment &= *self.zone.get_or_insert(has_zone) == has_zone;
                    self.most_places = self.most_places.max(moment.fraction.len());
                    self.in_timestamps &= (1970..2038).contains(&moment.year);
                }
                _ => (self.is_date, self.is_moment) = (false, false),
            }
        }
    }

    fn number(&mut self, given: Given<'_>, is_text: bool, reading: &Reading) {
        let value = given.text();
        let decimal_comma = reading.decimal_comma && !matches!(given, Given::Json(_));
        let read = plain(value, decimal_comma).ok().filter(|_| !is_text);
        let number = read
            .as_deref()
            .and_then(|text| Some((text, Number::read(text)?)));
        let Some((text, number)) = number else {
            (self.is_integer, self.is_decimal) = (false, false);
            self.is_float = false;
            return;
        };
        // An article number or a telephone number, which isn't there to compute with.
        let has_mark = value.trim().starts_with('+');
        // Nobody knows the whole number behind `1.2E+11`.
        let is_cut = text.contains(['e', 'E']) && number.exponent > 0;
        if super::has_zeros_in_front(text) || has_mark || is_cut {
            self.kept_zeros |= !has_mark && !is_cut;
            (self.is_integer, self.is_decimal) = (false, false);
            self.is_float = false;
            return;
        }
        self.is_integer &= !text.contains(['.', 'e', 'E']) && text.parse::<i64>().is_ok();
        self.most_whole = self.most_whole.max(number.whole());
        self.most_fraction = self.most_fraction.max(number.fraction());
        let stored = text.parse::<f64>().ok().map(|number| format!("{number:e}"));
        self.is_float &= stored.and_then(|stored| Number::read(&stored)) == Some(number);
    }

    /// The type as it is written in `create table`. `version` is the number of the server.
    pub fn type_name(&self, dialect: Dialect, version: u32) -> String {
        let name = |name: &str| name.to_owned();
        if self.has_values {
            if self.is_boolean {
                match dialect {
                    // There is none before.
                    Dialect::Oracle if version < 23 => {}
                    _ => return name("boolean"),
                }
            }
            if self.is_integer {
                return name(match dialect {
                    Dialect::Oracle => "number(19)",
                    Dialect::Sqlite => "integer",
                    _ => "bigint",
                });
            }
            if self.is_decimal
                && let Some(found) = self.decimal(dialect)
            {
                return found;
            }
            if self.is_date {
                return name("date");
            }
            if self.is_moment
                && let Some(found) = self.moment(dialect)
            {
                return found;
            }
            if self.is_json {
                match dialect {
                    Dialect::Postgres => return name("jsonb"),
                    Dialect::Mysql => return name("json"),
                    Dialect::Oracle if version >= 21 => return name("json"),
                    _ => {}
                }
            }
        }
        name(match dialect {
            Dialect::Mysql if self.longest > 65_535 => "longtext",
            Dialect::Oracle if self.longest > 4_000 => "clob",
            Dialect::Oracle => "varchar2(4000)",
            _ => "text",
        })
    }

    fn decimal(&self, dialect: Dialect) -> Option<String> {
        let (whole, fraction) = (self.most_whole.max(1), self.most_fraction);
        match dialect {
            Dialect::Postgres if whole < 1_000 && fraction < 1_000 => Some("numeric".to_owned()),
            // It has to know the digits, and later rows may be a little larger.
            Dialect::Mysql if whole <= 35 && fraction <= 30 => {
                Some(format!("decimal({},{fraction})", whole.max(15) + fraction))
            }
            Dialect::Oracle if whole + fraction <= 38 => Some("number".to_owned()),
            // It has nothing else for numbers with a point.
            Dialect::Sqlite if self.is_float => Some("real".to_owned()),
            _ => None,
        }
    }

    fn moment(&self, dialect: Dialect) -> Option<String> {
        let has_zone = self.zone == Some(true);
        let places = match self.most_places {
            0 => "",
            1..=3 => "(3)",
            _ => "(6)",
        };
        match dialect {
            _ if self.most_places > 6 && dialect != Dialect::Oracle => None,
            Dialect::Postgres if has_zone => Some("timestamp with time zone".to_owned()),
            Dialect::Postgres => Some("timestamp".to_owned()),
            Dialect::Mysql if has_zone && !self.in_timestamps => None,
            Dialect::Mysql if has_zone => Some(format!("timestamp{places} null")),
            Dialect::Mysql => Some(format!("datetime{places}")),
            Dialect::Oracle => Some(format!(
                "timestamp({}){}",
                if self.most_places > 6 { 9 } else { 6 },
                if has_zone { " with time zone" } else { "" }
            )),
            Dialect::Sqlite => Some("datetime".to_owned()),
        }
    }
}
