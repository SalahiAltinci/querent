//! Whether a database keeps a value. For most types that is known before, see `Field::fit`. For all
//! others the database is asked what it makes of the value, and the answer is compared here.

use querent_core::Converted;
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;

use super::{Field, Moment, Number, Shape};
use crate::Dialect;

/// What became of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    Same,
    /// The same value, written in another way.
    Respelled,
    Lost,
    /// It looks different, and nobody can say here whether that means something.
    Unclear,
}

impl Field {
    /// `given` is what `fit` has made of the value.
    pub fn compare(&self, given: &str, converted: &Converted) -> Kept {
        let Some(stored) = converted.stored.as_deref() else {
            return Kept::Lost;
        };
        if self.has_lost_limits(given, converted) {
            return Kept::Lost;
        } else if stored == given {
            return Kept::Same;
        }
        if self.shape == Shape::Json {
            return match (Json::read(given), Json::read(stored)) {
                (Some(given), Some(stored)) if given.is_kept_in(&stored) => Kept::Respelled,
                (Some(_), Some(_)) => Kept::Lost,
                _ => Kept::Unclear,
            };
        }
        if matches!(self.shape, Shape::Words { .. }) {
            let sorted = |text: &str| {
                let mut words: Vec<String> = text.split(',').map(str::to_owned).collect();
                words.sort();
                words
            };
            return if sorted(given) == sorted(stored) {
                Kept::Respelled
            } else {
                Kept::Lost
            };
        }
        // `1,234.50` has only one number.
        let is_money = self.shape == Shape::Money;
        let bare = |text: &str| text.replace(['$', ','], "");
        let (one, other) = if is_money {
            (tokens(&bare(given)), tokens(&bare(stored)))
        } else {
            (tokens(given), tokens(stored))
        };
        if one == other {
            return Kept::Respelled;
        }
        if matches!(self.shape, Shape::Moments { .. } | Shape::Moment { .. })
            && let Some(is_same) = same_moments(given, stored)
        {
            return if is_same { Kept::Respelled } else { Kept::Lost };
        }
        if (is_money || self.holds_only_numbers(given))
            && let (Some(one), Some(other)) = (numbers(&one), numbers(&other))
            && one.len() == other.len()
        {
            return if one == other {
                Kept::Unclear
            } else {
                Kept::Lost
            };
        }
        if given.trim().starts_with(stored) {
            return Kept::Lost;
        }
        Kept::Unclear
    }

    fn has_lost_limits(&self, given: &str, converted: &Converted) -> bool {
        let limited = converted.stored.as_deref().map(tokens);
        let differs = converted
            .unlimited
            .as_deref()
            .is_some_and(|unlimited| Some(tokens(unlimited)) != limited);
        // Also without limits, no server keeps more of a second.
        let is_interval =
            self.type_name.starts_with("interval") && self.dialect == Dialect::Postgres;
        differs
            || is_interval
                && tokens(given)
                    .iter()
                    .any(|token| matches!(token, Token::Number(number) if number.fraction() > 6))
    }

    /// A list or a range of numbers, or what is written with numbers at fixed places. In a range of
    /// whole numbers, the database moves the ends: `[1,5]` is `[1,6)`.
    fn holds_only_numbers(&self, given: &str) -> bool {
        let name = self.type_name.to_ascii_lowercase();
        match self.dialect {
            Dialect::Sqlite => Number::read(given.trim()).is_some(),
            // `-03 04:05:06.7`
            Dialect::Oracle => name.starts_with("interval"),
            Dialect::Mysql => false,
            Dialect::Postgres => {
                let element = name.trim_end_matches("[]");
                let is_list = element.len() < name.len();
                let element = element.split('(').next().unwrap_or_default();
                let numbers = [
                    "numeric",
                    "real",
                    "double precision",
                    "money",
                    "smallint",
                    "integer",
                    "bigint",
                ];
                is_list && numbers.contains(&element)
                    || ["numrange", "nummultirange", "point", "vector"].contains(&element)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Number(Number),
    /// In small letters.
    Word(String),
    Mark(char),
}

/// Without blanks and quotes, and with numbers by what they are worth.
fn tokens(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let bytes = rest.as_bytes();
        if first.is_ascii_digit() || (first == '.' && bytes.get(1).is_some_and(u8::is_ascii_digit))
        {
            let is_part = |at: usize| match bytes[at] {
                byte if byte.is_ascii_digit() || byte == b'.' => true,
                b'e' | b'E' => bytes
                    .get(at + 1)
                    .is_some_and(|next| next.is_ascii_digit() || b"+-".contains(next)),
                b'+' | b'-' => at > 0 && matches!(bytes[at - 1], b'e' | b'E'),
                _ => false,
            };
            let end = (0..bytes.len())
                .find(|at| !is_part(*at))
                .unwrap_or(bytes.len());
            tokens.push(match Number::read(&rest[..end]) {
                Some(number) => Token::Number(number),
                None => Token::Word(rest[..end].to_ascii_lowercase()),
            });
            rest = &rest[end..];
        } else if first.is_alphanumeric() {
            let end = rest
                .find(|c: char| !c.is_alphanumeric())
                .unwrap_or(rest.len());
            tokens.push(Token::Word(rest[..end].to_lowercase()));
            rest = &rest[end..];
        } else {
            if !first.is_whitespace() && first != '"' {
                tokens.push(Token::Mark(first));
            }
            rest = &rest[first.len_utf8()..];
        }
    }
    tokens
}

/// With their signs. `None` when there are words too.
fn numbers(tokens: &[Token]) -> Option<Vec<Number>> {
    let mut numbers = Vec::new();
    let mut is_negative = false;
    for token in tokens {
        match token {
            Token::Number(number) => numbers.push(Number {
                negative: is_negative && !number.digits.is_empty(),
                ..number.clone()
            }),
            Token::Word(word) if !["null", "nan", "infinity"].contains(&word.as_str()) => {
                return None;
            }
            _ => {}
        }
        is_negative = *token == Token::Mark('-');
    }
    Some(numbers)
}

/// Whether two lists or ranges have the same moments in the same order. `None` when they can't be
/// compared piece by piece.
fn same_moments(given: &str, stored: &str) -> Option<bool> {
    let marks = |text: &str| -> String {
        let is_mark = |c: &char| "[](){},".contains(*c);
        text.chars().filter(is_mark).collect()
    };
    if marks(given) != marks(stored) {
        return None;
    }
    let parts = |text: &str| -> Vec<String> {
        let parts = text.split([',', '"', '{', '}', '[', ']', '(', ')']);
        let parts = parts.map(str::trim).filter(|part| !part.is_empty());
        parts.map(str::to_owned).collect()
    };
    let (given, stored) = (parts(given), parts(stored));
    if given.len() != stored.len() {
        return None;
    }
    let mut is_same = true;
    for (one, other) in given.iter().zip(&stored) {
        if one == other {
            continue;
        }
        let one = Moment::read(one, None).ok()?;
        let other = Moment::read(other, None).ok()?;
        let regions = (&one.region, &other.region);
        let same_region = match regions {
            (Some(one), Some(other)) => one.eq_ignore_ascii_case(other),
            (None, None) => true,
            _ => false,
        };
        // With a region, the clock there has to show the same: another offset is another time.
        let same_clock =
            one.region.is_none() || (one.hour, one.minute) == (other.hour, other.minute);
        is_same &= same_region && same_clock && one.in_utc() == other.in_utc();
    }
    Some(is_same)
}

/// A JSON value with all digits of its numbers, and with names that come twice.
#[derive(Debug, PartialEq)]
enum Json {
    Word(String),
    Number(Number),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

struct Pairs;

impl<'de> Visitor<'de> for Pairs {
    type Value = Vec<(String, &'de RawValue)>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut pairs = Vec::new();
        while let Some(pair) = map.next_entry()? {
            pairs.push(pair);
        }
        Ok(pairs)
    }
}

impl Json {
    fn read(text: &str) -> Option<Self> {
        Self::read_to(text, 100)
    }

    fn read_to(text: &str, depth: usize) -> Option<Self> {
        let depth = depth.checked_sub(1)?;
        let text = text.trim();
        Some(match text.as_bytes().first()? {
            b'{' => {
                let mut deserializer = serde_json::Deserializer::from_str(text);
                let pairs = deserializer.deserialize_map(Pairs).ok()?;
                let pairs = pairs.into_iter();
                let read = |(name, raw): (String, &RawValue)| {
                    Some((name, Self::read_to(raw.get(), depth)?))
                };
                Self::Object(pairs.map(read).collect::<Option<_>>()?)
            }
            b'[' => {
                let mut deserializer = serde_json::Deserializer::from_str(text);
                let items = Vec::<&RawValue>::deserialize(&mut deserializer).ok()?;
                let items = items.into_iter().map(|raw| Self::read_to(raw.get(), depth));
                Self::List(items.collect::<Option<_>>()?)
            }
            b'"' => Self::Text(serde_json::from_str(text).ok()?),
            _ => match Number::read(text) {
                Some(number) => Self::Number(number),
                None => Self::Word(text.to_owned()),
            },
        })
    }

    /// Whether another one has all of this. The names of an object can be in another order there.
    fn is_kept_in(&self, stored: &Self) -> bool {
        match (self, stored) {
            (Self::List(given), Self::List(stored)) => {
                given.len() == stored.len()
                    && given
                        .iter()
                        .zip(stored)
                        .all(|(one, other)| one.is_kept_in(other))
            }
            (Self::Object(given), Self::Object(stored)) => {
                // With another number of names, one that came twice is gone.
                given.len() == stored.len()
                    && given.iter().all(|(name, value)| {
                        let mut same = stored.iter().filter(|(other, _)| other == name);
                        same.any(|(_, other)| value.is_kept_in(other))
                    })
            }
            _ => self == stored,
        }
    }
}

#[cfg(test)]
mod tests {
    use querent_core::catalog::Catalog;

    use super::*;

    #[test]
    fn a_change_is_told_from_another_spelling() {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        use Kept::{Lost, Respelled, Same, Unclear};
        for (dialect, type_name, given, stored, unlimited, kept) in [
            (
                Postgres,
                "numeric(5,2)[]",
                "{1.239}",
                "{1.24}",
                Some("{1.239}"),
                Lost,
            ),
            (
                Postgres,
                "numeric(5,2)[]",
                "{1.2, 3}",
                "{1.20,3.00}",
                Some("{1.2,3}"),
                Respelled,
            ),
            (
                Postgres,
                "real[]",
                "{16777217}",
                "{1.6777216e+07}",
                None,
                Lost,
            ),
            (
                Postgres,
                "real[]",
                "{16777216}",
                "{1.6777216e+07}",
                None,
                Respelled,
            ),
            (Postgres, "money", "1239.5", "$1,239.50", None, Respelled),
            (Postgres, "money", "$1,234.567", "$1,234.57", None, Lost),
            (Postgres, "money", "-5", "-$5.00", None, Respelled),
            (Postgres, "\"char\"", "abc", "a", None, Lost),
            (Postgres, "uuid", "A0EE-11", "a0ee-11", None, Respelled),
            (
                Postgres,
                "interval",
                "0.1234567 s",
                "00:00:00.123457",
                None,
                Lost,
            ),
            (
                Postgres,
                "interval",
                "90 minutes",
                "01:30:00",
                Some("01:30:00"),
                Unclear,
            ),
            (
                Postgres,
                "interval year",
                "1 year 11 mons",
                "1 year",
                Some("1 year 11 mons"),
                Lost,
            ),
            (Postgres, "int4range", "[1,5]", "[1,6)", None, Unclear),
            (
                Postgres,
                "jsonb",
                "{\"b\":1.0, \"a\":[\"x\"]}",
                "{\"a\": [\"x\"], \"b\": 1.0}",
                None,
                Respelled,
            ),
            (
                Postgres,
                "jsonb",
                "{\"a\":1,\"a\":2}",
                "{\"a\": 2}",
                None,
                Lost,
            ),
            (Postgres, "jsonb", "\"\\u00e9\"", "\"é\"", None, Respelled),
            (
                Mysql,
                "json",
                "12345678901234567890123.10",
                "1.2345678901234568e22",
                None,
                Lost,
            ),
            (Mysql, "json", "1.50", "1.5", None, Respelled),
            (
                Postgres,
                "tstzrange",
                "[2024-01-01 12:00:00+05,)",
                "[\"2024-01-01 07:00:00+00\",)",
                None,
                Respelled,
            ),
            (
                Sqlite,
                "any",
                "12345678901234567890",
                "1.2345678901234567e19",
                None,
                Lost,
            ),
            (Mysql, "set('x','y')", "y,x", "x,y", None, Respelled),
            (Mysql, "set('x','y')", "x,x", "x", None, Lost),
            (Sqlite, "any", "007", "7", None, Respelled),
            (Sqlite, "any", "text", "text", None, Same),
            (
                Oracle,
                "INTERVAL DAY(2) TO SECOND(2)",
                "0 00:00:00.129",
                "+00 00:00:00.130000",
                None,
                Lost,
            ),
            (
                Oracle,
                "INTERVAL DAY(2) TO SECOND(6)",
                "-03 04:05:06.7",
                "-03 04:05:06.700000",
                None,
                Respelled,
            ),
            (
                Oracle,
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-10-27 12:00:00 +05:00 EUROPE/BERLIN",
                "2024-10-27 08:00:00.000000 +01:00 EUROPE/BERLIN",
                None,
                Lost,
            ),
            (
                Oracle,
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-10-27 02:30:00 +02:00 Europe/Berlin",
                "2024-10-27 02:30:00.000000 +02:00 EUROPE/BERLIN",
                None,
                Respelled,
            ),
        ] {
            let field = Field::new(&Catalog::default(), dialect, type_name).unwrap();
            let converted = Converted {
                stored: Some(stored.to_owned()),
                unlimited: unlimited.map(str::to_owned),
            };
            assert_eq!(
                field.compare(given, &converted),
                kept,
                "{type_name}: {given}"
            );
        }
    }
}
