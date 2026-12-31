//! Values of a result as they are written in an `insert`.
//!
//! A file with statements can run in any session, so a value never leans on a setting: dates in
//! Oracle carry their form, and a backslash in PostgreSQL stands in an `E'...'`. Only MySQL has no
//! way to write a moment with its zone that all of its versions understand, so such a file has to
//! set `time_zone` and `sql_mode` first.

use super::{Field, Given, Misfit, Number, Reading, Shape};
use crate::Dialect;

/// Oracle takes only this many bytes in one text.
const ORACLE_TEXT: usize = 4000;

impl Field {
    /// `value` as `querent export` writes it into other files. `None` is NULL.
    pub fn literal(&self, value: Option<&str>) -> Result<String, Misfit> {
        let Some(value) = value else {
            return Ok("null".to_owned());
        };
        let quoted = || Ok(quoted(value, self.dialect));
        let is_number = Number::read(value).is_some() && !value.starts_with('+');
        match (&self.shape, self.dialect) {
            (Shape::Float { is_single, .. }, Dialect::Oracle) => {
                let (kind, mark) = if *is_single {
                    ("float", 'f')
                } else {
                    ("double", 'd')
                };
                match value.to_ascii_lowercase().as_str() {
                    "nan" => Ok(format!("binary_{kind}_nan")),
                    "inf" => Ok(format!("binary_{kind}_infinity")),
                    "-inf" => Ok(format!("-binary_{kind}_infinity")),
                    _ if is_number => Ok(format!("{value}{mark}")),
                    _ => Err(self.out_of_range(value)),
                }
            }
            (Shape::Float { .. }, Dialect::Sqlite) if matches!(value, "Inf" | "-Inf") => {
                Ok(value.replace("Inf", "9e999"))
            }
            // Also changes the largest one of a `float`, see `float`.
            (Shape::Float { .. }, Dialect::Mysql) => {
                let fitted = self.fit(Given::Text(value), &Reading::default())?;
                Ok(fitted.text.unwrap_or_default().into_owned())
            }
            (
                Shape::Integer { .. }
                | Shape::Decimal { .. }
                | Shape::Float { .. }
                | Shape::SqliteNumber(_),
                _,
            ) if is_number => Ok(value.to_owned()),
            (Shape::Boolean, _) => match value {
                "t" | "true" | "TRUE" => Ok("true".to_owned()),
                "f" | "false" | "FALSE" => Ok("false".to_owned()),
                _ => quoted(),
            },
            (Shape::Moment { fraction, has_zone }, Dialect::Oracle) => {
                let fitted = self.fit(Given::Text(value), &Reading::default())?;
                let text = fitted.text.unwrap_or_default();
                let form = "SYYYY-MM-DD HH24:MI:SS";
                Ok(match (has_zone, fraction) {
                    (true, _) => {
                        // The zone in which it is kept can be a region.
                        let (moment, zone) = match text.rsplit_once(' ') {
                            Some((_, zone)) if zone.starts_with(['+', '-']) => (&*text, None),
                            Some((moment, region)) => (moment, Some(region)),
                            None => (&*text, None),
                        };
                        let zone =
                            zone.map_or(String::new(), |zone| format!(" at time zone '{zone}'"));
                        format!("to_timestamp_tz('{moment}', '{form}.FF TZH:TZM'){zone}")
                    }
                    (false, 0) => format!("to_date('{text}', '{form}')"),
                    (false, _) => format!("to_timestamp('{text}', '{form}.FF')"),
                })
            }
            (Shape::Moment { has_zone: true, .. }, Dialect::Mysql) => {
                Ok(format!("'{}'", value.trim_end_matches("+00:00")))
            }
            (Shape::Bytes { .. } | Shape::Bits(_), dialect) => match dialect {
                Dialect::Postgres => quoted(),
                // Any column of SQLite can hold a text too.
                Dialect::Sqlite if !is_bytes(value) => quoted(),
                Dialect::Sqlite => Ok(value.to_owned()),
                Dialect::Mysql => Ok(format!("x'{}'", value.trim_start_matches("0x"))),
                Dialect::Oracle => {
                    let digits = value.trim_start_matches("0x");
                    if digits.len() > ORACLE_TEXT {
                        return Err(format!(
                            "a value of `{}` has {} bytes, and an `insert` of Oracle can hold {}. \
                             Another format has room for it",
                            self.type_name,
                            digits.len() / 2,
                            ORACLE_TEXT / 2
                        ));
                    }
                    let parts: Vec<String> =
                        pieces(digits).map(|part| format!("'{part}'")).collect();
                    Ok(format!("hextoraw({})", parts.join("\n || ")))
                }
            },
            (_, Dialect::Oracle) => Ok(self.oracle_text(value)),
            // Here the kind of a value is what it looks like.
            (Shape::Any, Dialect::Sqlite) if is_bytes(value) => Ok(value.to_owned()),
            (Shape::Any | Shape::Loose, Dialect::Sqlite) if is_number => Ok(value.to_owned()),
            _ => quoted(),
        }
    }

    fn oracle_text(&self, value: &str) -> String {
        let name = self.type_name.to_ascii_lowercase();
        let is_national = name.starts_with('n') && name.contains("char") || name == "nclob";
        let is_large = name.ends_with("clob") || self.shape == Shape::Json;
        let mark = if is_national { "n" } else { "" };
        let is_long = value.len() > ORACLE_TEXT;
        let convert = match (is_large || is_long, is_national) {
            (false, _) => None,
            (true, false) => Some("to_clob"),
            (true, true) => Some("to_nclob"),
        };
        let parts: Vec<String> = pieces(value)
            .map(|part| {
                let text = format!("{mark}{}", quoted(part, Dialect::Oracle));
                match convert {
                    Some(convert) => format!("{convert}({text})"),
                    None => text,
                }
            })
            .collect();
        let text = parts.join("\n || ");
        if self.shape == Shape::Json {
            format!("json({text})")
        } else if name.starts_with("interval day") {
            format!("to_dsinterval({text})")
        } else if name.starts_with("interval year") {
            format!("to_yminterval({text})")
        } else {
            text
        }
    }
}

/// SQL*Plus takes no line over 2,499 characters, so longer values stand on several lines.
const ORACLE_LINE: usize = 1000;

fn pieces(value: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let text = rest?;
        let end = text.char_indices().nth(ORACLE_LINE);
        let (piece, behind) = text.split_at(end.map_or(text.len(), |(at, _)| at));
        rest = Some(behind).filter(|behind| !behind.is_empty());
        Some(piece)
    })
}

/// `X'0AFF'`
fn is_bytes(value: &str) -> bool {
    let digits = value
        .strip_prefix("X'")
        .and_then(|rest| rest.strip_suffix('\''));
    digits.is_some_and(|digits| {
        digits.len().is_multiple_of(2) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn quoted(value: &str, dialect: Dialect) -> String {
    // Programs that run such a file go through it line by line, and some change the line breaks.
    let escapes =
        value.contains(['\\', '\n', '\r']) && matches!(dialect, Dialect::Postgres | Dialect::Mysql);
    let mut text = match dialect {
        Dialect::Postgres if escapes => "E'".to_owned(),
        _ => "'".to_owned(),
    };
    for char in value.chars() {
        match (char, dialect) {
            ('\'', _) => text.push_str("''"),
            ('\\', _) if escapes => text.push_str("\\\\"),
            ('\n', _) if escapes => text.push_str("\\n"),
            ('\r', _) if escapes => text.push_str("\\r"),
            ('\n', Dialect::Oracle) => text.push_str("' || chr(10) || '"),
            ('\r', Dialect::Oracle) => text.push_str("' || chr(13) || '"),
            ('\0', Dialect::Mysql) => text.push_str("\\0"),
            ('\0', Dialect::Oracle) => text.push_str("' || chr(0) || '"),
            ('\0', Dialect::Sqlite) => text.push_str("' || char(0) || '"),
            (char, _) => text.push(char),
        }
    }
    text.push('\'');
    text
}

#[cfg(test)]
mod tests {
    use querent_core::catalog::Catalog;

    use super::*;

    #[test]
    fn a_value_means_the_same_in_every_session() {
        for (dialect, type_name, value, expected) in [
            (Dialect::Postgres, "integer", "-5", "-5"),
            (Dialect::Postgres, "numeric", "NaN", "'NaN'"),
            (Dialect::Postgres, "text", "it's \\", "E'it''s \\\\'"),
            (Dialect::Postgres, "text", "5", "'5'"),
            (Dialect::Postgres, "bytea", "\\x0aff", "E'\\\\x0aff'"),
            (Dialect::Postgres, "boolean", "t", "true"),
            (Dialect::Mysql, "text", "a\\'", "'a\\\\'''"),
            (Dialect::Mysql, "text", "a\r\n", "'a\\r\\n'"),
            (
                Dialect::Oracle,
                "VARCHAR2(9)",
                "a\nb",
                "'a' || chr(10) || 'b'",
            ),
            (Dialect::Sqlite, "text", "a\nb", "'a\nb'"),
            (
                Dialect::Mysql,
                "timestamp(6)",
                "2024-01-01 00:00:00.5+00:00",
                "'2024-01-01 00:00:00.5'",
            ),
            (Dialect::Mysql, "blob", "0x0AFF", "x'0AFF'"),
            (Dialect::Mysql, "bit(9)", "0x0155", "x'0155'"),
            (
                Dialect::Mysql,
                "float",
                "3.4028235e38",
                "3.4028234663852886e38",
            ),
            (Dialect::Sqlite, "blob", "X'0AFF'", "X'0AFF'"),
            (Dialect::Sqlite, "blob", "text", "'text'"),
            (Dialect::Sqlite, "text", "X'0AFF'", "'X''0AFF'''"),
            (Dialect::Sqlite, "", "5", "5"),
            (Dialect::Sqlite, "", "05x", "'05x'"),
            (Dialect::Sqlite, "integer", "abc", "'abc'"),
            (
                Dialect::Oracle,
                "DATE",
                "2024-01-31 12:00:00",
                "to_date('2024-01-31 12:00:00', 'SYYYY-MM-DD HH24:MI:SS')",
            ),
            (
                Dialect::Oracle,
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-01-31 12:00:00.500000 +05:30",
                "to_timestamp_tz('2024-01-31 12:00:00.5 +05:30', 'SYYYY-MM-DD HH24:MI:SS.FF TZH:TZM')",
            ),
            (
                Dialect::Oracle,
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-10-27 02:30:00.000000 +02:00 EUROPE/BERLIN",
                "to_timestamp_tz('2024-10-27 02:30:00 +02:00', 'SYYYY-MM-DD HH24:MI:SS.FF TZH:TZM') \
                 at time zone 'EUROPE/BERLIN'",
            ),
            (Dialect::Oracle, "BINARY_DOUBLE", "1e308", "1e308d"),
            (
                Dialect::Oracle,
                "BINARY_FLOAT",
                "-Inf",
                "-binary_float_infinity",
            ),
            (Dialect::Oracle, "RAW(5)", "0x0A", "hextoraw('0A')"),
            (Dialect::Oracle, "NVARCHAR2(5)", "ü", "n'ü'"),
            (Dialect::Oracle, "CLOB", "x", "to_clob('x')"),
            (Dialect::Oracle, "JSON", "[1]", "json(to_clob('[1]'))"),
            (
                Dialect::Oracle,
                "INTERVAL DAY(2) TO SECOND(6)",
                "+01 00:00:00",
                "to_dsinterval('+01 00:00:00')",
            ),
        ] {
            let field = Field::new(&Catalog::default(), dialect, type_name).unwrap();
            assert_eq!(
                field.literal(Some(value)).as_deref(),
                Ok(expected),
                "{type_name}"
            );
            assert_eq!(field.literal(None).as_deref(), Ok("null"));
        }
        let clob = Field::new(&Catalog::default(), Dialect::Oracle, "CLOB").unwrap();
        let long = clob.literal(Some(&"ü".repeat(2001))).unwrap();
        assert_eq!(long.matches("to_clob(").count(), 3);
        let blob = Field::new(&Catalog::default(), Dialect::Oracle, "BLOB").unwrap();
        assert!(
            blob.literal(Some(&format!("0x{}", "0A".repeat(2001))))
                .is_err()
        );
    }
}
