//! Which type a new column gets, by all of its values. A type that would change one of them is out,
//! so whatever isn't certain becomes a text.

use super::{
    Given, Reading,
    number::{Number, looks_like_one, plain},
    shortened,
    time::{DayOrder, Moment},
};
use crate::Dialect;

/// Watches the values of a column.
#[derive(Debug, Clone)]
pub struct Guess {
    values: u64,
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
    /// Values that people would call a number or an amount of money, in whatever form.
    numbers: u64,
    /// The same for dates.
    dates: u64,
    /// Why the column is none of numbers, with the line, and none of dates.
    no_number: Option<(Option<u64>, String)>,
    no_date: Option<(Option<u64>, String)>,
}

/// What most values of a column look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Like {
    Numbers,
    Dates,
}

/// Why a column became a text although most of its values look like something else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Odd {
    pub like: Like,
    /// Of the value that was the first in the way. Nothing when no single one was.
    pub line: Option<u64>,
    pub text: String,
}

impl Default for Guess {
    fn default() -> Self {
        Self {
            values: 0,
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
            numbers: 0,
            dates: 0,
            no_number: None,
            no_date: None,
        }
    }
}

/// Longer ones are neither numbers nor dates that somebody has typed.
const LONGEST_LIKE: usize = 40;

fn looks_like_date(value: &str, reading: &Reading) -> bool {
    let century = reading.century_from.or(Some(1950));
    [DayOrder::DayFirst, DayOrder::MonthFirst]
        .into_iter()
        .any(|order| Moment::read_with(value, Some(order), century).is_ok())
}

impl Guess {
    /// `is_text` for a text of a JSON file, which stays one whatever is in it, unless it is a date.
    pub fn add(&mut self, given: Given<'_>, line: u64, is_text: bool, reading: &Reading) {
        let value = given.text();
        self.values += 1;
        self.longest = self.longest.max(value.len());
        self.is_json &= matches!(given, Given::Json(text) if text.starts_with(['{', '[']));
        self.is_boolean &= !is_text && self.is_boolean && {
            let word = value.to_lowercase();
            word == "true"
                || word == "false"
                || reading.yes.contains(&word)
                || reading.no.contains(&word)
        };
        if value.len() <= LONGEST_LIKE && value.contains(|c: char| c.is_ascii_digit()) {
            self.numbers += u64::from(!is_text && looks_like_one(value));
            self.dates += u64::from(looks_like_date(value, reading));
        }
        if self.is_decimal {
            self.number(given, line, is_text, reading);
        }
        if self.is_date || self.is_moment {
            match Moment::read_with(value, reading.dates, reading.century_from) {
                Ok(moment) if moment.year > 0 && moment.year < 10_000 => {
                    self.is_date &= !moment.has_time;
                    let has_zone = moment.zone.or(reading.zone).is_some() && moment.has_time;
                    if *self.zone.get_or_insert(has_zone) != has_zone {
                        self.is_moment = false;
                        let text = format!(
                            "some of its times have a zone and others have none, such as `{}`",
                            shortened(value)
                        );
                        self.no_date.get_or_insert((None, text));
                    }
                    self.most_places = self.most_places.max(moment.fraction.len());
                    self.in_timestamps &= (1970..2038).contains(&moment.year);
                }
                read => {
                    (self.is_date, self.is_moment) = (false, false);
                    if let Err(misfit) = read {
                        self.no_date.get_or_insert((Some(line), misfit.text));
                    }
                }
            }
        }
    }

    fn number(&mut self, given: Given<'_>, line: u64, is_text: bool, reading: &Reading) {
        let value = given.text();
        let numbers = match given {
            Given::Json(_) => super::Numbers::Point,
            Given::Text(_) => reading.numbers,
        };
        let read = plain(value, numbers);
        let number = read
            .as_deref()
            .ok()
            .filter(|_| !is_text)
            .and_then(|text| Some((text, Number::read(text)?)));
        let Some((text, number)) = number else {
            (self.is_integer, self.is_decimal) = (false, false);
            self.is_float = false;
            self.no_number = read.err().map(|misfit| (Some(line), misfit.text));
            return;
        };
        // An article number or a telephone number, which isn't there to compute with.
        let has_mark = value.trim().starts_with('+');
        // Nobody knows the whole number behind `1.2E+11`.
        let is_cut = text.contains(['e', 'E']) && number.exponent > 0;
        if super::has_zeros_in_front(text) || has_mark || is_cut {
            let what = if is_cut {
                "an exponent, behind which digits can be missing"
            } else if has_mark {
                "a + in front"
            } else {
                "zeros in front"
            };
            let text = format!(
                "some of its numbers have {what}, such as `{}`",
                shortened(value)
            );
            self.no_number = Some((None, text));
            (self.is_integer, self.is_decimal) = (false, false);
            self.is_float = false;
            return;
        }
        self.is_integer &= !text.contains(['.', 'e', 'E']) && text.parse::<i64>().is_ok();
        self.most_whole = self.most_whole.max(number.whole());
        // As it is written: the next file with `99.90` can have a `12.34`.
        let written = text.split_once('.').map_or(0, |(_, behind)| behind.len());
        let written = if text.contains(['e', 'E']) {
            0
        } else {
            written.min(30) as i64
        };
        self.most_fraction = self.most_fraction.max(number.fraction()).max(written);
        let stored = text.parse::<f64>().ok().map(|number| format!("{number:e}"));
        self.is_float &= stored.and_then(|stored| Number::read(&stored)) == Some(number);
    }

    /// Whether the column gets another type than a text.
    pub fn is_known(&self, dialect: Dialect, version: u32) -> bool {
        self.known(dialect, version).is_some()
    }

    /// Why a text was the only way, if somebody would expect another type.
    pub fn odd(&self, dialect: Dialect, version: u32) -> Option<Odd> {
        if self.is_known(dialect, version) {
            return None;
        }
        let (like, why) = if self.numbers * 2 > self.values {
            (Like::Numbers, &self.no_number)
        } else if self.dates * 2 > self.values {
            (Like::Dates, &self.no_date)
        } else {
            return None;
        };
        let (line, text) = why.clone().unwrap_or_else(|| {
            let text = "no other type of this database keeps all of its values as they are";
            (None, text.to_owned())
        });
        Some(Odd { like, line, text })
    }

    /// Values that aren't null.
    pub fn count_all(&self) -> u64 {
        self.values
    }

    /// The type as it is written in `create table`. `version` is the number of the server.
    pub fn type_name(&self, dialect: Dialect, version: u32) -> String {
        self.known(dialect, version).unwrap_or_else(|| {
            let name = match dialect {
                Dialect::Mysql if self.longest > 65_535 => "longtext",
                Dialect::Oracle if self.longest > 4_000 => "clob",
                Dialect::Oracle => "varchar2(4000)",
                _ => "text",
            };
            name.to_owned()
        })
    }

    fn known(&self, dialect: Dialect, version: u32) -> Option<String> {
        if self.values == 0 {
            return None;
        }
        let name = |name: &str| Some(name.to_owned());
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
            return Some(found);
        }
        if self.is_date {
            return name("date");
        }
        if self.is_moment
            && let Some(found) = self.moment(dialect)
        {
            return Some(found);
        }
        if self.is_json {
            return match dialect {
                Dialect::Postgres => name("jsonb"),
                Dialect::Mysql => name("json"),
                Dialect::Oracle if version >= 21 => name("json"),
                _ => None,
            };
        }
        None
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
