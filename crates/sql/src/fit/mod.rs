//! Whether a value of a file fits into a column, and how it is written for it.
//!
//! A database changes many values without a word: it rounds numbers, cuts blanks, drops time zones,
//! and SQLite takes anything anywhere. Here each value is looked at before anything runs. What the
//! database would make something else of is a misfit, and what only looks different is a note.
//!
//! The texts that come out go to `Session::load` of the drivers. They look like the values in
//! results of the same database, except that a `timestamp` of MySQL is in UTC and without a zone.

mod guess;
mod literal;
mod number;
mod same;
mod time;

use std::borrow::Cow;

use querent_core::catalog::{Catalog, TypeKind};

pub use guess::{Guess, Like, Odd};
pub use number::Numbers;
use number::{Number, plain};
pub use same::Kept;
pub use time::DayOrder;
use time::{Moment, time_of_day, zone_text};

use crate::Dialect;

/// How to read what can mean more than one thing.
#[derive(Debug, Clone, Default)]
pub struct Reading {
    pub numbers: Numbers,
    pub dates: Option<DayOrder>,
    /// A year with two digits is one of the hundred that begin with this one.
    pub century_from: Option<i64>,
    /// Seconds east of UTC, for times that don't say it.
    pub zone: Option<i32>,
    /// Numbers and times may lose digits that their column has no place for.
    pub round: bool,
    /// Words that mean true, and false, next to those that everybody knows. In small letters.
    pub yes: Vec<String>,
    pub no: Vec<String>,
}

impl Reading {
    /// `UTC`, `+01:00`
    pub fn zone_of(text: &str) -> Option<i32> {
        time::zone(text)
    }
}

/// A value of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Given<'v> {
    Text(&'v str),
    /// Anything but a text or null in a JSON file, as it stands there.
    Json(&'v str),
}

impl<'v> Given<'v> {
    pub fn text(self) -> &'v str {
        match self {
            Self::Text(text) | Self::Json(text) => text,
        }
    }
}

/// A value as `Session::load` takes it. `None` is NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fitted<'v> {
    pub text: Option<Cow<'v, str>>,
    pub note: Option<Note>,
    /// Only the database knows what it makes of this value, see `Field::compare`.
    pub is_open: bool,
}

/// What somebody should know about a value that the column takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Note {
    /// The file has more digits than a floating point number can hold.
    Digits,
    /// `007` in a column for numbers.
    ZerosInFront,
    Rounded,
    /// A date can't keep it.
    TimeLost,
    /// MySQL cuts blanks at the end of a `char`.
    Blanks,
    /// MySQL fills a `binary` with zeros.
    Filled,
    /// SQLite doesn't look at the length of its types.
    Longer,
    /// For Oracle, a text without letters is null.
    EmptyIsNull,
    /// SQLite keeps a text in a column for bytes as a text.
    TextAsBytes,
}

impl Note {
    /// What so many values have in common. `count` is a number for people.
    pub fn words(self, count: &str) -> String {
        let values = if count == "1" { "value" } else { "values" };
        let texts = if count == "1" { "text" } else { "texts" };
        match self {
            Self::EmptyIsNull => format!("{count} empty {texts}, which Oracle keeps as null"),
            Self::Rounded => format!("{count} {values} that will be rounded"),
            other => format!("{count} {values} {}", other.what()),
        }
    }

    fn what(self) -> &'static str {
        match self {
            Self::Digits => "with more digits than the column can hold, which loses the last ones",
            Self::ZerosInFront => "with zeros in front, which a number can't keep",
            Self::TimeLost => "with a time, which will be left out",
            Self::Blanks => "with blanks at the end, which the database cuts off",
            Self::Filled => "with fewer bytes than the column, which the database fills with zeros",
            Self::Longer => "longer than the type says, which SQLite doesn't mind",
            Self::TextAsBytes => "in another form than bytes, which SQLite keeps as a text",
            // With words of their own.
            Self::EmptyIsNull | Self::Rounded => "",
        }
    }
}

/// What is wrong with a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misfit {
    pub reason: Reason,
    /// For people. It names no option of a program: which one helps only the whole column can tell.
    pub text: String,
}

/// Values of a column with the same one have the same way out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    Number,
    /// It would be rounded, or lose its time.
    Digits,
    /// Too large, or too long.
    Range,
    /// No date, or one that isn't in the ISO form.
    Day,
    /// `0000-00-00`
    NoDay,
    /// A year with two digits.
    Century,
    /// A time without a zone in a column that needs one.
    Zone,
    Truth,
    Other,
}

impl Misfit {
    pub fn new(reason: Reason, text: String) -> Self {
        Self { reason, text }
    }
}

impl From<String> for Misfit {
    fn from(text: String) -> Self {
        Self::new(Reason::Other, text)
    }
}

pub(crate) fn shortened(value: &str) -> String {
    let mut text = String::new();
    for (at, char) in value.chars().enumerate() {
        if at == 60 {
            text.push('…');
            break;
        }
        text.push(char);
    }
    text
}

/// In what the length of a text is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Characters,
    Bytes,
    /// Two for a character outside of the basic plane.
    Utf16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    Integer {
        least: i128,
        most: i128,
        /// `true` and `false` are 1 and 0 here.
        is_boolean: bool,
        /// The database shows the zeros itself.
        keeps_zeros: bool,
    },
    /// Four digits, because MySQL makes 1970 of 70 and 2000 of 0. `0000` is a year of its own.
    Year,
    Decimal {
        /// Digits in front of the point.
        whole: Option<i64>,
        /// Digits behind it.
        fraction: Option<i64>,
        /// Digits that count.
        most: Option<usize>,
        is_unsigned: bool,
    },
    Float {
        is_single: bool,
        fraction: Option<i64>,
    },
    /// A number in SQLite, with the digits behind the point that its type names.
    SqliteNumber(Option<i64>),
    /// SQLite makes a number of whatever looks like one.
    Loose,
    Text {
        most: Option<usize>,
        unit: Unit,
        /// Cuts blanks at the end.
        cuts: bool,
    },
    Boolean,
    Date,
    /// `is_long` as in `time_of_day`.
    Time {
        fraction: usize,
        is_long: bool,
    },
    Moment {
        fraction: usize,
        has_zone: bool,
    },
    Bytes {
        most: Option<usize>,
        /// All values have the same length.
        is_fixed: bool,
    },
    Bits(u32),
    /// One of these, or a list of them.
    Words {
        words: Vec<String>,
        is_list: bool,
    },
    Json,
    /// In this session, a comma in an amount can be a point or stand between thousands.
    Money,
    /// A list or a range of dates or times, or a time of a day with its zone.
    Moments {
        has_zone: bool,
        /// Without a day.
        is_clock: bool,
    },
    /// The database looks at it, and refuses what it can't read.
    Any,
}

/// A column of a table, ready for values.
#[derive(Debug, Clone)]
pub struct Field {
    dialect: Dialect,
    type_name: String,
    shape: Shape,
}

/// `numeric(10,2) unsigned` as `numeric unsigned`, and 10 and 2.
fn parts(type_name: &str) -> (String, Vec<i64>) {
    let mut name = String::new();
    let mut numbers = Vec::new();
    let mut rest = type_name;
    while let Some((before, inside)) = rest.split_once('(') {
        name.push_str(before);
        let (inside, behind) = inside.split_once(')').unwrap_or((inside, ""));
        numbers.extend(inside.split(',').filter_map(|part| {
            let digits = part.split_whitespace().next()?;
            digits.parse::<i64>().ok()
        }));
        rest = behind;
    }
    name.push_str(rest);
    let words: Vec<String> = name.split_whitespace().map(str::to_lowercase).collect();
    (words.join(" "), numbers)
}

/// The words of `enum('a','it''s')`.
fn words_in(type_name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = type_name;
    while let Some((_, inside)) = rest.split_once('\'') {
        let mut word = String::new();
        let mut chars = inside.char_indices().peekable();
        let mut end = inside.len();
        while let Some((at, char)) = chars.next() {
            if char != '\'' {
                word.push(char);
            } else if chars.next_if(|(_, next)| *next == '\'').is_some() {
                word.push('\'');
            } else {
                end = at + 1;
                break;
            }
        }
        words.push(word);
        rest = &inside[end..];
    }
    words
}

fn integer(least: i128, most: i128) -> Shape {
    Shape::Integer {
        least,
        most,
        is_boolean: false,
        keeps_zeros: false,
    }
}

fn signed(bits: u32) -> Shape {
    integer(-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
}

fn decimal(numbers: &[i64]) -> Shape {
    let fraction = numbers
        .first()
        .map(|_| numbers.get(1).copied().unwrap_or(0));
    Shape::Decimal {
        whole: numbers
            .first()
            .zip(fraction)
            .map(|(all, behind)| all - behind),
        fraction,
        most: None,
        is_unsigned: false,
    }
}

fn text(most: Option<i64>, unit: Unit) -> Shape {
    Shape::Text {
        most: most.and_then(|most| usize::try_from(most).ok()),
        unit,
        cuts: false,
    }
}

impl Field {
    /// For a type as the catalog spells it. The error says why no file can have values for it.
    pub fn new(catalog: &Catalog, dialect: Dialect, type_name: &str) -> Result<Self, String> {
        let shape = match dialect {
            Dialect::Postgres => Some(postgres(catalog, type_name, 0)),
            Dialect::Mysql => Some(mysql(type_name)),
            Dialect::Sqlite => Some(sqlite(type_name)),
            Dialect::Oracle => oracle(type_name),
        };
        let shape =
            shape.ok_or_else(|| format!("Querent can't write a `{type_name}` from a file"))?;
        Ok(Self {
            dialect,
            type_name: type_name.to_owned(),
            shape,
        })
    }

    /// What kind of text has more than one form here, so that it depends on the `Reading`.
    pub fn like(&self) -> Option<Like> {
        match self.shape {
            Shape::Integer { .. }
            | Shape::Decimal { .. }
            | Shape::Float { .. }
            | Shape::SqliteNumber(_) => Some(Like::Numbers),
            Shape::Date | Shape::Moment { .. } => Some(Like::Dates),
            _ => None,
        }
    }

    /// Writes a value for the column, if the database would keep it as it is.
    pub fn fit<'v>(&self, given: Given<'v>, reading: &Reading) -> Result<Fitted<'v>, Misfit> {
        let mut fitted = self.fit_alone(given, reading)?;
        fitted.is_open |= fitted
            .text
            .as_deref()
            .is_some_and(|text| self.is_open(text));
        Ok(fitted)
    }

    /// Whether what `fit_alone` says about this type isn't all that there is to know.
    fn is_open(&self, text: &str) -> bool {
        match (&self.shape, self.dialect) {
            // It keeps the text as it is.
            (Shape::Json, Dialect::Postgres) => !self.type_name.eq_ignore_ascii_case("json"),
            (Shape::Any, Dialect::Postgres) if self.type_name == "uuid" => !is_usual_uuid(text),
            // Numbers and texts look alike there, and the type is only a word.
            (Shape::Moment { .. } | Shape::Loose, Dialect::Sqlite) => true,
            // A region has rules of its own.
            (Shape::Moment { has_zone, .. }, Dialect::Oracle) => {
                *has_zone && text.ends_with(|c: char| c.is_ascii_alphabetic())
            }
            // The database puts them into its own order, and each only once.
            (Shape::Words { words, is_list }, _) => {
                let places = text
                    .split(',')
                    .map(|part| words.iter().position(|word| word == part));
                *is_list && !text.is_empty() && !places.is_sorted_by(|one, other| one < other)
            }
            (Shape::Any | Shape::Json | Shape::Money | Shape::Moments { .. }, _) => true,
            _ => false,
        }
    }

    fn fit_alone<'v>(&self, given: Given<'v>, reading: &Reading) -> Result<Fitted<'v>, Misfit> {
        let value = given.text();
        // A number in JSON has a point, whatever the texts in the file have.
        let with_point;
        let reading = match given {
            Given::Json(_) if reading.numbers != Numbers::Point => {
                with_point = Reading {
                    numbers: Numbers::Point,
                    ..reading.clone()
                };
                &with_point
            }
            _ => reading,
        };
        if value.contains('\0') && self.dialect == Dialect::Postgres {
            let text = "it has a character with the number 0, which PostgreSQL can't store";
            return Err(text.to_owned().into());
        }
        if value.is_empty() && self.dialect == Dialect::Oracle {
            return Ok(Fitted {
                is_open: false,
                text: None,
                note: Some(Note::EmptyIsNull),
            });
        }
        let whole = |text: Cow<'v, str>| Fitted {
            is_open: false,
            text: Some(text),
            note: None,
        };
        match &self.shape {
            Shape::Integer {
                least,
                most,
                is_boolean,
                keeps_zeros,
            } => {
                if *is_boolean && let Some(truth) = truth(value, reading).filter(|_| is_word(value))
                {
                    return Ok(whole(Cow::Borrowed(if truth { "1" } else { "0" })));
                }
                let mut fitted = match self.integer(value, *least, *most, reading) {
                    Err(misfit) if *is_boolean && misfit.reason == Reason::Number => {
                        let text = format!("`{}` is neither true nor false", shortened(value));
                        return Err(Misfit::new(Reason::Truth, text));
                    }
                    fitted => fitted?,
                };
                if *keeps_zeros && fitted.note == Some(Note::ZerosInFront) {
                    fitted.note = None;
                }
                Ok(fitted)
            }
            Shape::Year => {
                let year = value.trim();
                let digits = year.parse::<u32>().ok().filter(|_| year.len() == 4);
                match digits {
                    Some(0 | 1901..=2155) => Ok(whole(Cow::Borrowed(year))),
                    _ => Err(self.out_of_range(value)),
                }
            }
            Shape::Decimal { .. } => self.decimal(value, reading),
            Shape::Float {
                is_single,
                fraction,
            } => self.float(value, *is_single, *fraction, reading),
            Shape::SqliteNumber(places) => self.sqlite_number(value, *places, reading),
            Shape::Loose => self.loose(value).map(whole),
            Shape::Text { most, unit, cuts } => self.text(value, *most, *unit, *cuts),
            Shape::Boolean => match truth(value, reading) {
                Some(truth) => Ok(whole(Cow::Borrowed(if truth { "true" } else { "false" }))),
                None => Err(Misfit::new(
                    Reason::Truth,
                    format!("`{}` is neither true nor false", shortened(value)),
                )),
            },
            Shape::Date => self.date(value, reading),
            Shape::Time { fraction, is_long } => {
                let digits = time_of_day(value, *is_long)
                    .ok_or_else(|| format!("`{}` is no time such as 12:30:00", shortened(value)))?;
                // Rounding could reach the next day.
                if digits.len() > *fraction {
                    let mut misfit = self.too_fine(value, *fraction, None);
                    misfit.reason = Reason::Range;
                    return Err(misfit);
                }
                Ok(whole(Cow::Borrowed(value.trim())))
            }
            Shape::Moment { fraction, has_zone } => {
                self.moment(value, *fraction, *has_zone, reading)
            }
            Shape::Bytes { most, is_fixed } => self.bytes(value, *most, *is_fixed),
            Shape::Bits(most) => self.bits(value, *most).map(whole),
            Shape::Words { words, is_list } => {
                let is_known = |word: &str| words.iter().any(|known| known == word);
                let fits = if *is_list {
                    value.is_empty() || value.split(',').all(is_known)
                } else {
                    is_known(value)
                };
                if fits {
                    return Ok(whole(Cow::Borrowed(value)));
                }
                let mut known = words.join(", ");
                if known.len() > 100 {
                    known = shortened(&known);
                }
                Err(format!(
                    "`{}` is no value of this type, which has: {known}",
                    shortened(value)
                )
                .into())
            }
            Shape::Json => match given {
                Given::Json(json) => Ok(whole(Cow::Borrowed(json))),
                Given::Text(text) if is_json(text) => Ok(whole(Cow::Borrowed(text))),
                Given::Text(text) => Err(format!("`{}` is not valid JSON", shortened(text)).into()),
            },
            Shape::Money => {
                let behind = value.rsplit_once(',').map(|(_, behind)| behind);
                let is_clear = behind.is_none_or(|behind| {
                    let digits = behind.bytes().take_while(u8::is_ascii_digit).count();
                    digits == 3
                });
                if is_clear {
                    Ok(whole(Cow::Borrowed(value)))
                } else {
                    Err(format!(
                        "the comma of `{}` can mean two things. Write the amount as 1234.50",
                        shortened(value)
                    )
                    .into())
                }
            }
            Shape::Moments { has_zone, is_clock } => {
                self.moments(value, *has_zone, *is_clock)?;
                Ok(whole(Cow::Borrowed(value)))
            }
            Shape::Any => Ok(whole(Cow::Borrowed(value))),
        }
    }

    /// The same for a text of a JSON file. In a column for JSON it is a JSON text.
    pub fn fit_json_text<'v>(
        &self,
        value: &'v str,
        reading: &Reading,
    ) -> Result<Fitted<'v>, Misfit> {
        if self.shape == Shape::Json && self.dialect != Dialect::Sqlite {
            return Ok(Fitted {
                is_open: self.is_open(value),
                text: Some(Cow::Owned(serde_json::Value::from(value).to_string())),
                note: None,
            });
        }
        self.fit(Given::Text(value), reading)
    }

    fn out_of_range(&self, value: &str) -> Misfit {
        let text = format!(
            "`{}` doesn't fit into `{}`",
            shortened(value),
            self.type_name
        );
        Misfit::new(Reason::Range, text)
    }

    /// `rounded` is what would be left of it.
    fn too_fine(&self, value: &str, places: usize, rounded: Option<&str>) -> Misfit {
        let place = match places {
            0 => "no digits behind the point".to_owned(),
            1 => "one digit behind the point".to_owned(),
            places => format!("{places} digits behind the point"),
        };
        let to = rounded.map_or(String::new(), |rounded| format!(" to {rounded}"));
        let text = format!(
            "`{}` would be rounded{to}, because `{}` has {place}",
            shortened(value),
            self.type_name
        );
        Misfit::new(Reason::Digits, text)
    }

    fn integer<'v>(
        &self,
        value: &'v str,
        least: i128,
        most: i128,
        reading: &Reading,
    ) -> Result<Fitted<'v>, Misfit> {
        let text = plain(value, reading.numbers)?;
        // The usual case, without any detour.
        if let Ok(number) = text.parse::<i128>() {
            if number < least || number > most {
                return Err(self.out_of_range(value));
            }
            return Ok(Fitted {
                is_open: false,
                note: has_zeros_in_front(&text).then_some(Note::ZerosInFront),
                text: Some(text),
            });
        }
        if text.contains(['e', 'E']) {
            return Err(has_exponent(value));
        }
        let number = Number::read(&text).ok_or_else(|| self.out_of_range(value))?;
        let (number, note) = if number.fraction() == 0 {
            (number, None)
        } else if reading.round {
            (number.rounded(0), Some(Note::Rounded))
        } else {
            return Err(self.too_fine(value, 0, Some(&number.rounded(0).plain())));
        };
        let text = number.plain();
        match text.parse::<i128>() {
            Ok(number) if (least..=most).contains(&number) => Ok(Fitted {
                is_open: false,
                text: Some(Cow::Owned(text)),
                note,
            }),
            _ => Err(self.out_of_range(value)),
        }
    }

    fn decimal<'v>(&self, value: &'v str, reading: &Reading) -> Result<Fitted<'v>, Misfit> {
        let Shape::Decimal {
            whole,
            fraction,
            most,
            is_unsigned,
        } = self.shape
        else {
            return Err(self.out_of_range(value));
        };
        // A number in PostgreSQL, but only without a limit for its digits.
        if self.dialect == Dialect::Postgres && value.trim() == "NaN" {
            return Ok(Fitted {
                is_open: false,
                text: Some(Cow::Borrowed("NaN")),
                note: None,
            });
        }
        let text = plain(value, reading.numbers)?;
        let mut number = Number::read(&text).ok_or_else(|| self.out_of_range(value))?;
        // `1.2E+11` in a column that can hold the whole number.
        if text.contains(['e', 'E']) && number.exponent > 0 {
            return Err(has_exponent(value));
        }
        let mut note = has_zeros_in_front(&text).then_some(Note::ZerosInFront);
        let mut result = text;
        let places = match (fraction, most) {
            (Some(places), _) => Some(places),
            // Digits that count, wherever the point is.
            (None, Some(most)) if number.digits.len() > most => Some(most as i64 - number.whole()),
            _ => None,
        };
        if let Some(places) = places
            && -number.exponent > places
        {
            if !reading.round {
                let rounded = number.rounded(places).plain();
                return Err(match most {
                    Some(most) => Misfit::new(
                        Reason::Digits,
                        format!(
                            "`{}` has {} digits, and `{}` keeps {most}",
                            shortened(value),
                            number.digits.len(),
                            self.type_name
                        ),
                    ),
                    None if places < 0 => Misfit::new(
                        Reason::Digits,
                        format!(
                            "`{}` would be rounded to {rounded}, because of the type `{}`",
                            shortened(value),
                            self.type_name
                        ),
                    ),
                    None => self.too_fine(value, places as usize, Some(&rounded)),
                });
            }
            number = number.rounded(places);
            note = Some(Note::Rounded);
            result = Cow::Owned(number.plain());
        }
        let is_too_large = whole.is_some_and(|whole| number.whole() > whole)
            || self.dialect == Dialect::Oracle
                && !number.digits.is_empty()
                // It would store 0, or refuse the number.
                && !(-129..=126).contains(&number.whole())
            // Far beyond what any of them can hold.
            || number.whole() > 131_072
            || number.fraction() > 16_383;
        if is_too_large || (is_unsigned && number.negative) {
            return Err(self.out_of_range(value));
        }
        Ok(Fitted {
            is_open: false,
            text: Some(result),
            note,
        })
    }

    fn float<'v>(
        &self,
        value: &'v str,
        is_single: bool,
        fraction: Option<i64>,
        reading: &Reading,
    ) -> Result<Fitted<'v>, Misfit> {
        let special = match value.trim().to_ascii_lowercase().as_str() {
            "nan" => Some("NaN"),
            "infinity" | "inf" | "+infinity" | "+inf" => Some("Infinity"),
            "-infinity" | "-inf" => Some("-Infinity"),
            _ => None,
        };
        if let Some(special) = special {
            let text = match (self.dialect, special) {
                (Dialect::Postgres, _) => special,
                (Dialect::Oracle, "NaN") => "nan",
                (Dialect::Oracle, "Infinity") => "inf",
                (Dialect::Oracle, _) => "-inf",
                // Neither has a way to keep these.
                (Dialect::Mysql | Dialect::Sqlite, _) => return Err(self.out_of_range(value)),
            };
            return Ok(Fitted {
                is_open: false,
                text: Some(Cow::Borrowed(text)),
                note: None,
            });
        }
        let text = plain(value, reading.numbers)?;
        let given = Number::read(&text).ok_or_else(|| self.out_of_range(value))?;
        if let Some(places) = fraction
            && given.fraction() > places
        {
            if !reading.round {
                let rounded = given.rounded(places).plain();
                let places = usize::try_from(places).unwrap_or(0);
                return Err(self.too_fine(value, places, Some(&rounded)));
            }
            return Ok(Fitted {
                is_open: false,
                text: Some(Cow::Owned(given.rounded(places).plain())),
                note: Some(Note::Rounded),
            });
        }
        // The shortest text of the number that is stored.
        let stored = if is_single {
            let number: f32 = text.parse().map_err(|_| self.out_of_range(value))?;
            number.is_finite().then(|| format!("{number:e}"))
        } else {
            let number: f64 = text.parse().map_err(|_| self.out_of_range(value))?;
            number.is_finite().then(|| format!("{number:e}"))
        };
        let stored = stored.ok_or_else(|| self.out_of_range(value))?;
        let is_same = Number::read(&stored).is_some_and(|stored| stored == given);
        if !is_same && stored.starts_with(['0', '-']) && stored.trim_start_matches('-') == "0e0" {
            return Err(format!(
                "`{}` is too small for `{}`, which would store 0",
                shortened(value),
                self.type_name
            )
            .into());
        }
        // It compares the text as a longer number with the largest one, which `3.4028235e38` is over.
        let text = match text.parse::<f32>() {
            Ok(number) if is_single && self.dialect == Dialect::Mysql && fraction.is_none() => {
                Cow::Owned(format!("{:?}", f64::from(number)))
            }
            _ => text,
        };
        Ok(Fitted {
            is_open: false,
            text: Some(text),
            note: (!is_same && !is_long_form(&given, is_single)).then_some(Note::Digits),
        })
    }

    /// A `numeric(10,2)` of SQLite, which it stores as a whole or a floating point number, whatever
    /// the type says about digits.
    fn sqlite_number<'v>(
        &self,
        value: &'v str,
        places: Option<i64>,
        reading: &Reading,
    ) -> Result<Fitted<'v>, Misfit> {
        let text = plain(value, reading.numbers)?;
        let given = Number::read(&text).ok_or_else(|| self.out_of_range(value))?;
        let stored = sqlite_text(&text);
        if Number::read(&stored).as_ref() != Some(&given) {
            return Err(format!(
                "SQLite would store {stored} instead of `{}`, because it has no numbers with this \
                 many digits",
                shortened(value)
            )
            .into());
        }
        let note = if places.is_some_and(|places| given.fraction() > places) {
            Some(Note::Longer)
        } else {
            has_zeros_in_front(&text).then_some(Note::ZerosInFront)
        };
        Ok(Fitted {
            is_open: false,
            text: Some(text),
            note,
        })
    }

    /// A column of SQLite with a type that it doesn't know, such as `string`, holds numbers.
    fn loose<'v>(&self, value: &'v str) -> Result<Cow<'v, str>, Misfit> {
        if Number::read(value.trim()).is_none() {
            return Ok(Cow::Borrowed(value));
        }
        let stored = sqlite_text(value.trim());
        if stored == value {
            return Ok(Cow::Borrowed(value));
        }
        Err(format!(
            "SQLite would store `{stored}` instead of `{}`, because it takes `{}` for a type of \
             numbers",
            shortened(value),
            self.type_name
        )
        .into())
    }

    fn text<'v>(
        &self,
        value: &'v str,
        most: Option<usize>,
        unit: Unit,
        cuts: bool,
    ) -> Result<Fitted<'v>, Misfit> {
        let mut note = None;
        if let Some(most) = most.filter(|most| value.len() > *most) {
            let (length, name) = match unit {
                Unit::Characters => (value.chars().count(), "characters"),
                Unit::Bytes => (value.len(), "bytes"),
                Unit::Utf16 => (value.encode_utf16().count(), "characters"),
            };
            if length > most && self.dialect == Dialect::Sqlite {
                note = Some(Note::Longer);
            } else if length > most {
                let text = format!(
                    "`{}` has {length} {name}, and there is room for {most}",
                    shortened(value)
                );
                return Err(Misfit::new(Reason::Range, text));
            }
        }
        if cuts && value.ends_with(' ') {
            note = Some(Note::Blanks);
        }
        Ok(Fitted {
            is_open: false,
            text: Some(Cow::Borrowed(value)),
            note,
        })
    }

    fn is_endless(&self, value: &str) -> bool {
        self.dialect == Dialect::Postgres && matches!(value.trim(), "infinity" | "-infinity")
    }

    fn date<'v>(&self, value: &'v str, reading: &Reading) -> Result<Fitted<'v>, Misfit> {
        let fitted = |text, note| Fitted {
            is_open: false,
            text: Some(text),
            note,
        };
        if self.is_endless(value) {
            return Ok(fitted(Cow::Borrowed(value.trim()), None));
        }
        let moment = Moment::read_with(value, reading.dates, reading.century_from)?;
        let is_cut = moment.has_clock();
        if moment.zone.is_some() || (is_cut && !reading.round) {
            let reason = if moment.zone.is_some() {
                Reason::Other
            } else {
                Reason::Digits
            };
            let text = format!(
                "`{}` has a time, which `{}` can't keep",
                shortened(value),
                self.type_name
            );
            return Err(Misfit::new(reason, text));
        }
        self.check_year(&moment, value)?;
        let text = format!("{}{}", moment.date(), self.era(&moment));
        Ok(fitted(Cow::Owned(text), is_cut.then_some(Note::TimeLost)))
    }

    fn era(&self, moment: &Moment) -> &'static str {
        if moment.year < 0 { " BC" } else { "" }
    }

    fn check_year(&self, moment: &Moment, value: &str) -> Result<(), Misfit> {
        let years = match self.dialect {
            Dialect::Postgres => -4713..=294_276,
            Dialect::Mysql => 1..=9999,
            Dialect::Oracle => -4712..=9999,
            Dialect::Sqlite => -4713..=9999,
        };
        // These days were left out in 1582, and Oracle makes the 15th of them.
        let never_was = self.dialect == Dialect::Oracle
            && (moment.year, moment.month) == (1582, 10)
            && (5..15).contains(&moment.day);
        if never_was {
            Err(format!(
                "there is no day `{}` for Oracle, which goes from the 4th to the 15th of October \
                 1582",
                shortened(value)
            )
            .into())
        } else if years.contains(&moment.year) {
            Ok(())
        } else {
            Err(self.out_of_range(value))
        }
    }

    fn moment<'v>(
        &self,
        value: &'v str,
        places: usize,
        has_zone: bool,
        reading: &Reading,
    ) -> Result<Fitted<'v>, Misfit> {
        if self.is_endless(value) {
            return Ok(Fitted {
                is_open: false,
                text: Some(Cow::Borrowed(value.trim())),
                note: None,
            });
        }
        // SQLite has no type for these, and many programs store them as numbers.
        if self.dialect == Dialect::Sqlite && Number::read(value.trim()).is_some() {
            return Ok(Fitted {
                is_open: false,
                text: Some(Cow::Borrowed(value.trim())),
                note: None,
            });
        }
        let mut moment = Moment::read_with(value, reading.dates, reading.century_from)?;
        self.check_year(&moment, value)?;
        if self.dialect == Dialect::Sqlite {
            // As it is, because nothing there expects another form.
            let is_changed = reading.dates.is_some() && Moment::read(value, None).is_err();
            let text = match (is_changed, moment.has_time) {
                (false, _) => Cow::Borrowed(value),
                (true, false) => Cow::Owned(moment.date()),
                (true, true) => Cow::Owned(format!("{} {}", moment.date(), moment.clock())),
            };
            return Ok(Fitted {
                is_open: false,
                text: Some(text),
                note: None,
            });
        }
        if has_zone && moment.zone.is_none() {
            moment.zone = Some(reading.zone.ok_or_else(|| {
                let text = format!(
                    "`{}` has no time zone, so nobody knows the moment",
                    shortened(value)
                );
                Misfit::new(Reason::Zone, text)
            })?);
        }
        if !has_zone && moment.zone.is_some() {
            return Err(format!(
                "`{}` has a time zone, which `{}` can't keep",
                shortened(value),
                self.type_name
            )
            .into());
        }
        let mut note = None;
        if moment.fraction.len() > places {
            if !reading.round {
                return Err(self.too_fine(value, places, None));
            }
            moment.rounded(places);
            note = Some(Note::Rounded);
        }
        let text = match (self.dialect, moment.zone) {
            (Dialect::Mysql, Some(zone)) => {
                moment.shifted(-i64::from(zone));
                // The range of the type, but for the last second or so.
                if !(1970..=2106).contains(&moment.year) {
                    return Err(self.out_of_range(value));
                }
                format!("{} {}", moment.date(), moment.clock())
            }
            (Dialect::Oracle, zone) => {
                let sign = if moment.year < 0 { "-" } else { "" };
                let mut place = String::new();
                if let Some(zone) = zone {
                    if zone % 60 != 0 {
                        return Err(self.out_of_range(value));
                    }
                    place = format!(" {}", zone_text(zone));
                }
                // The offset stays: once a year a region has the same time twice.
                if let Some(region) = &moment.region {
                    place += &format!(" {region}");
                }
                let zone = place;
                format!("{sign}{} {}{zone}", moment.date(), moment.clock())
            }
            (_, zone) => format!(
                "{} {}{}{}",
                moment.date(),
                moment.clock(),
                zone.map(zone_text).unwrap_or_default(),
                self.era(&moment)
            ),
        };
        Ok(Fitted {
            is_open: false,
            text: Some(Cow::Owned(text)),
            note,
        })
    }

    /// The database takes a time without a zone for one in the zone of its session, and a date in
    /// another form for whatever it likes.
    fn moments(&self, value: &str, has_zone: bool, is_clock: bool) -> Result<(), Misfit> {
        let parts = value.split([',', '"', '{', '}', '[', ']', '(', ')']);
        for part in parts.map(str::trim) {
            let is_other = matches!(part, "" | "NULL" | "empty" | "infinity" | "-infinity");
            if is_other {
                continue;
            }
            let has_its_zone = if is_clock {
                let at = part.find(['+', '-', 'Z']).unwrap_or(part.len());
                let (clock, zone) = part.split_at(at);
                time_of_day(clock, false).ok_or_else(|| {
                    format!("`{}` is no time such as 12:30:00+01", shortened(part))
                })?;
                time::zone(zone).is_some()
            } else {
                Moment::read(part, None)?.zone.is_some()
            };
            if has_zone && !has_its_zone {
                return Err(format!(
                    "`{}` has no time zone, so nobody knows the moment",
                    shortened(part)
                )
                .into());
            }
            if !has_zone && has_its_zone {
                return Err(format!(
                    "`{}` has a time zone, which `{}` can't keep",
                    shortened(part),
                    self.type_name
                )
                .into());
            }
        }
        Ok(())
    }

    fn bytes<'v>(
        &self,
        value: &'v str,
        most: Option<usize>,
        is_fixed: bool,
    ) -> Result<Fitted<'v>, Misfit> {
        let digits = bytes_in(value, self.dialect == Dialect::Oracle);
        if digits.is_none() && self.dialect == Dialect::Sqlite {
            return Ok(Fitted {
                is_open: true,
                text: Some(Cow::Borrowed(value)),
                note: Some(Note::TextAsBytes),
            });
        }
        let digits = digits.ok_or_else(|| {
            format!(
                "`{}` can't be read as bytes, which are hexadecimal digits such as 0x0AFF, \\x0aff \
                 or X'0AFF'",
                shortened(value)
            )
        })?;
        let length = digits.len() / 2;
        if let Some(most) = most.filter(|most| length > *most) {
            let text = format!("it has {length} bytes, and there is room for {most}");
            return Err(Misfit::new(Reason::Range, text));
        }
        let is_filled = is_fixed && most.is_some_and(|most| length < most);
        Ok(Fitted {
            is_open: false,
            text: match self.dialect {
                // An empty value is null there, as an empty text is.
                Dialect::Oracle if digits.is_empty() => None,
                Dialect::Oracle => Some(Cow::Borrowed(digits)),
                Dialect::Postgres => Some(Cow::Owned(format!("\\x{digits}"))),
                Dialect::Mysql => Some(Cow::Owned(format!("0x{digits}"))),
                Dialect::Sqlite => Some(Cow::Owned(format!("X'{}'", digits.to_ascii_uppercase()))),
            },
            note: match self.dialect {
                Dialect::Oracle if digits.is_empty() => Some(Note::EmptyIsNull),
                _ => is_filled.then_some(Note::Filled),
            },
        })
    }

    fn bits<'v>(&self, value: &'v str, most: u32) -> Result<Cow<'v, str>, Misfit> {
        let number = match bytes_in(value, false) {
            Some(digits) => u64::from_str_radix(digits, 16).ok(),
            None => value.trim().parse().ok(),
        };
        let number = number.ok_or_else(|| {
            format!(
                "`{}` can't be read as bits, which are a number or hexadecimal digits such as 0x05",
                shortened(value)
            )
        })?;
        if most < 64 && number >> most != 0 {
            return Err(self.out_of_range(value));
        }
        let digits = format!("{number:X}");
        let zero = if digits.len().is_multiple_of(2) {
            ""
        } else {
            "0"
        };
        Ok(Cow::Owned(format!("0x{zero}{digits}")))
    }
}

/// What SQLite makes of a number.
fn sqlite_text(number: &str) -> String {
    match number.parse::<i64>() {
        Ok(number) => number.to_string(),
        Err(_) => format!("{:?}", number.parse::<f64>().unwrap_or(f64::INFINITY)),
    }
}

/// `0.10000000149011612` is the exact form of a number that is also written as `0.1`. A file that
/// comes from such a column loses nothing.
fn is_long_form(given: &Number, is_single: bool) -> bool {
    is_single && {
        let text = given.plain();
        let exact = text.parse::<f64>().ok();
        exact.is_some_and(|exact| {
            f64::from(exact as f32) == exact
                && Number::read(&format!("{exact:e}")).as_ref() == Some(given)
        })
    }
}

fn has_exponent(value: &str) -> Misfit {
    let text = format!(
        "`{}` has an exponent. Spreadsheets write long numbers like this and leave out digits, so \
         nobody knows the whole number",
        shortened(value)
    );
    text.into()
}

fn is_usual_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

fn has_zeros_in_front(number: &str) -> bool {
    let digits = number.trim_start_matches('-').as_bytes();
    digits.first() == Some(&b'0') && digits.get(1).is_some_and(u8::is_ascii_digit)
}

fn truth(value: &str, reading: &Reading) -> Option<bool> {
    let word = value.trim().to_lowercase();
    match word.as_str() {
        _ if reading.yes.contains(&word) => Some(true),
        _ if reading.no.contains(&word) => Some(false),
        "true" | "t" | "yes" | "y" | "on" | "1" => Some(true),
        "false" | "f" | "no" | "n" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn is_word(value: &str) -> bool {
    !value
        .trim()
        .starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+')
}

fn is_json(text: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// The hexadecimal digits in what the databases write for bytes.
fn bytes_in(value: &str, may_be_bare: bool) -> Option<&str> {
    let value = value.trim();
    let marked = value
        .strip_prefix("\\x")
        .or_else(|| value.strip_prefix("0x"))
        .or_else(|| {
            let inside = value.strip_prefix(['X', 'x'])?;
            inside.strip_prefix('\'')?.strip_suffix('\'')
        });
    let digits = marked.or_else(|| may_be_bare.then_some(value))?;
    let fits = digits.len().is_multiple_of(2) && digits.bytes().all(|b| b.is_ascii_hexdigit());
    fits.then_some(digits)
}

fn postgres(catalog: &Catalog, type_name: &str, depth: usize) -> Shape {
    let (name, numbers) = parts(type_name);
    if let Some(element) = name.strip_suffix("[]") {
        let has_zone = element.ends_with(" with time zone");
        return match element.split(' ').next() {
            Some("date" | "timestamp") => Shape::Moments {
                has_zone,
                is_clock: false,
            },
            Some("time") => Shape::Moments {
                has_zone,
                is_clock: true,
            },
            _ => Shape::Any,
        };
    }
    let first = numbers.first().copied();
    let places = |all: i64| usize::try_from(first.unwrap_or(all)).unwrap_or(6);
    match name.as_str() {
        "smallint" => signed(16),
        "integer" => signed(32),
        "bigint" => signed(64),
        "oid" => integer(0, u32::MAX.into()),
        "numeric" => decimal(&numbers),
        "real" | "double precision" => Shape::Float {
            is_single: name == "real",
            fraction: None,
        },
        "money" => Shape::Money,
        "text" => text(None, Unit::Characters),
        "character varying" | "character" => text(first, Unit::Characters),
        "name" => text(Some(63), Unit::Bytes),
        "boolean" => Shape::Boolean,
        "date" => Shape::Date,
        "time" | "time without time zone" => Shape::Time {
            fraction: places(6),
            is_long: false,
        },
        "time with time zone" => Shape::Moments {
            has_zone: true,
            is_clock: true,
        },
        "daterange" | "datemultirange" | "tsrange" | "tsmultirange" => Shape::Moments {
            has_zone: false,
            is_clock: false,
        },
        "tstzrange" | "tstzmultirange" => Shape::Moments {
            has_zone: true,
            is_clock: false,
        },
        "timestamp" | "timestamp without time zone" => Shape::Moment {
            fraction: places(6),
            has_zone: false,
        },
        "timestamp with time zone" => Shape::Moment {
            fraction: places(6),
            has_zone: true,
        },
        "bytea" => Shape::Bytes {
            most: None,
            is_fixed: false,
        },
        "json" | "jsonb" => Shape::Json,
        _ => {
            let types = catalog
                .schemas
                .iter()
                .flat_map(|schema| schema.types.iter().map(move |found| (schema, found)));
            let mut same = types.filter(|(schema, found)| {
                let own = Dialect::Postgres.written(&found.name);
                type_name == own
                    || type_name == format!("{}.{own}", Dialect::Postgres.written(&schema.name))
            });
            match (same.next(), same.next()) {
                (Some((_, found)), None) => match (found.kind, &found.base) {
                    (TypeKind::Enum, _) => Shape::Words {
                        words: found.values.clone(),
                        is_list: false,
                    },
                    (TypeKind::Domain, Some(base)) if depth < 10 => {
                        postgres(catalog, base, depth + 1)
                    }
                    _ => Shape::Any,
                },
                _ => Shape::Any,
            }
        }
    }
}

fn mysql(type_name: &str) -> Shape {
    let lower = type_name.to_ascii_lowercase();
    for (start, is_list) in [("enum(", false), ("set(", true)] {
        if lower.starts_with(start) {
            let words = words_in(type_name);
            return Shape::Words { words, is_list };
        }
    }
    let (name, numbers) = parts(type_name);
    let mut words = name.split(' ');
    let kind = words.next().unwrap_or_default();
    let has = |wanted: &str| name.split(' ').any(|word| word == wanted);
    let is_unsigned = has("unsigned") || has("zerofill");
    let first = numbers.first().copied();
    let places = usize::try_from(first.unwrap_or(0)).unwrap_or(0);
    let bits = match kind {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "int" | "integer" => 32,
        "bigint" => 64,
        _ => 0,
    };
    let bytes = |most: Option<i64>| Shape::Bytes {
        most: most.and_then(|most| usize::try_from(most).ok()),
        is_fixed: false,
    };
    match kind {
        _ if bits > 0 => {
            let (least, most) = if is_unsigned {
                (0, (1 << bits) - 1)
            } else {
                (-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
            };
            Shape::Integer {
                least,
                most,
                is_boolean: bits == 8 && first == Some(1),
                keeps_zeros: has("zerofill"),
            }
        }
        "boolean" | "bool" => Shape::Integer {
            least: -128,
            most: 127,
            is_boolean: true,
            keeps_zeros: false,
        },
        "year" => Shape::Year,
        "decimal" | "numeric" => match decimal(&numbers) {
            Shape::Decimal {
                whole, fraction, ..
            } => Shape::Decimal {
                whole,
                fraction,
                most: None,
                is_unsigned,
            },
            other => other,
        },
        "float" | "double" | "real" => Shape::Float {
            is_single: kind == "float" && first.is_none_or(|bits| bits < 25 || numbers.len() > 1),
            fraction: numbers.get(1).copied(),
        },
        "char" => Shape::Text {
            most: Some(usize::try_from(first.unwrap_or(1)).unwrap_or(1)),
            unit: Unit::Characters,
            cuts: true,
        },
        "varchar" => text(first, Unit::Characters),
        "tinytext" => text(Some(255), Unit::Bytes),
        "text" => text(Some(65_535), Unit::Bytes),
        "mediumtext" => text(Some(16_777_215), Unit::Bytes),
        "longtext" => text(None, Unit::Bytes),
        "date" => Shape::Date,
        "time" => Shape::Time {
            fraction: places,
            is_long: true,
        },
        "datetime" => Shape::Moment {
            fraction: places,
            has_zone: false,
        },
        "timestamp" => Shape::Moment {
            fraction: places,
            has_zone: true,
        },
        "binary" => Shape::Bytes {
            most: Some(usize::try_from(first.unwrap_or(1)).unwrap_or(1)),
            is_fixed: true,
        },
        "varbinary" => bytes(first),
        "tinyblob" => bytes(Some(255)),
        "blob" => bytes(Some(65_535)),
        "mediumblob" => bytes(Some(16_777_215)),
        "longblob" => bytes(None),
        "bit" => Shape::Bits(u32::try_from(first.unwrap_or(1)).unwrap_or(64)),
        "json" => Shape::Json,
        "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
        | "multipolygon" | "geometrycollection" | "geomcollection" => bytes(None),
        _ => Shape::Any,
    }
}

/// By the rules of SQLite for the affinity of a column, and by what people mean with a name.
fn sqlite(type_name: &str) -> Shape {
    let (name, numbers) = parts(type_name);
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["bool"]) {
        Shape::Integer {
            least: 0,
            most: 1,
            is_boolean: true,
            keeps_zeros: false,
        }
    } else if has(&["int"]) {
        signed(64)
    } else if has(&["char", "clob", "text"]) {
        text(numbers.first().copied(), Unit::Characters)
    } else if name.is_empty() || name == "any" {
        Shape::Any
    } else if has(&["blob"]) {
        Shape::Bytes {
            most: None,
            is_fixed: false,
        }
    } else if has(&["real", "floa", "doub"]) {
        Shape::Float {
            is_single: false,
            fraction: None,
        }
    } else if has(&["date", "timestamp"]) {
        Shape::Moment {
            fraction: 9,
            has_zone: false,
        }
    } else if has(&["json"]) {
        Shape::Json
    } else if has(&["num", "dec", "money"]) {
        let places = numbers
            .first()
            .map(|_| numbers.get(1).copied().unwrap_or(0));
        Shape::SqliteNumber(places)
    } else {
        Shape::Loose
    }
}

fn oracle(type_name: &str) -> Option<Shape> {
    let (name, numbers) = parts(type_name);
    let first = numbers.first().copied();
    let is_characters = type_name.to_ascii_uppercase().contains(" CHAR)");
    let decimal_with = |whole, fraction, most| Shape::Decimal {
        whole,
        fraction,
        most: fraction.is_none().then_some(most),
        is_unsigned: false,
    };
    Some(match name.as_str() {
        // 38 digits are certain, and more only sometimes.
        "number" if type_name.contains("(*") => decimal_with(None, Some(first.unwrap_or(0)), 38),
        "number" if numbers.is_empty() => decimal_with(None, None, 38),
        "number" => decimal(&numbers),
        // Counted in bits.
        "float" => {
            let bits = first.unwrap_or(126);
            let digits = usize::try_from(bits * 30_103 / 100_000).unwrap_or(38);
            decimal_with(None, None, digits.clamp(1, 38))
        }
        "binary_float" | "binary_double" => Shape::Float {
            is_single: name == "binary_float",
            fraction: None,
        },
        "varchar2" | "char" => text(
            first,
            if is_characters {
                Unit::Characters
            } else {
                Unit::Bytes
            },
        ),
        "nvarchar2" | "nchar" => text(first, Unit::Utf16),
        "clob" | "nclob" => text(None, Unit::Characters),
        "date" => Shape::Moment {
            fraction: 0,
            has_zone: false,
        },
        "timestamp" => Shape::Moment {
            fraction: usize::try_from(first.unwrap_or(6)).unwrap_or(6),
            has_zone: false,
        },
        "timestamp with time zone" | "timestamp with local time zone" => Shape::Moment {
            fraction: usize::try_from(first.unwrap_or(6)).unwrap_or(6),
            has_zone: true,
        },
        "raw" => Shape::Bytes {
            most: first.and_then(|most| usize::try_from(most).ok()),
            is_fixed: false,
        },
        "blob" => Shape::Bytes {
            most: None,
            is_fixed: false,
        },
        "json" => Shape::Json,
        "boolean" => Shape::Boolean,
        "interval day to second" | "interval year to month" => Shape::Any,
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
