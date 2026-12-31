//! Writes rows into a table with one prepared statement. SQLite takes any value in any column, so
//! each one gets the kind of its column here.

use querent_core::{Error, ErrorKind, LoadError, LoadRow, LoadTarget};
use rusqlite::{Connection, types::Value};

use crate::{error::from_sqlite, session::Control};

/// What a column makes of its values, by the rules of SQLite for the declared type.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Affinity {
    Text,
    /// Also whole numbers.
    Number,
    Real,
    /// Takes everything as it comes.
    None,
}

fn affinity(declared: &str) -> Affinity {
    let name = declared.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["int"]) {
        Affinity::Number
    } else if has(&["char", "clob", "text"]) {
        Affinity::Text
    } else if name.is_empty() || name == "any" || has(&["blob"]) {
        Affinity::None
    } else if has(&["real", "floa", "doub"]) {
        Affinity::Real
    } else {
        Affinity::Number
    }
}

pub fn load(
    connection: &Connection,
    control: &Control,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<u64, LoadError> {
    let names: Vec<&str> = target.columns.iter().map(|c| c.written.as_str()).collect();
    let places = vec!["?"; names.len()].join(", ");
    // Not what the table says about conflicts: `on conflict replace` would delete other rows.
    let text = format!(
        "insert or abort into {} ({}) values ({places})",
        target.table,
        names.join(", ")
    );
    let sql_error = |error| from_sqlite(error, &text);
    let mut insert = connection.prepare_cached(&text).map_err(sql_error)?;
    let kinds: Vec<Affinity> = target
        .columns
        .iter()
        .map(|column| affinity(&column.type_name))
        .collect();
    let mut taken = 0;
    for (at, row) in rows.iter().enumerate() {
        if control.should_stop() {
            return Err(Error::new(ErrorKind::Cancelled, "cancelled").into());
        }
        let values = row.iter().zip(&kinds).map(|(value, kind)| match value {
            None => Value::Null,
            Some(text) => value_of(text, *kind),
        });
        taken += insert
            .execute(rusqlite::params_from_iter(values))
            .map_err(|error| LoadError {
                row: Some(at),
                ..sql_error(error).into()
            })?;
    }
    Ok(taken as u64)
}

fn value_of(text: &str, affinity: Affinity) -> Value {
    let whole = || text.parse::<i64>().ok().map(Value::Integer);
    let real = || {
        let looks_like_one = text.starts_with(|c: char| c == '-' || c.is_ascii_digit());
        let number = text.parse::<f64>().ok().filter(|_| looks_like_one)?;
        number.is_finite().then_some(Value::Real(number))
    };
    let value = match affinity {
        Affinity::Text => None,
        Affinity::Number => whole().or_else(real),
        Affinity::Real => real(),
        // Only what looks exactly like the number that a file would have for it.
        Affinity::None => whole()
            .filter(|value| matches!(value, Value::Integer(number) if number.to_string() == text))
            .or_else(|| {
                real().filter(
                    |value| matches!(value, Value::Real(number) if format!("{number:?}") == text),
                )
            }),
    };
    // Also in a column for texts: only bytes look like this in a file from here.
    value
        .or_else(|| {
            bytes(text)
                .filter(|_| affinity == Affinity::None)
                .map(Value::Blob)
        })
        .unwrap_or_else(|| Value::Text(text.to_owned()))
}

/// `X'0AFF'`
fn bytes(text: &str) -> Option<Vec<u8>> {
    let digits = text.strip_prefix("X'")?.strip_suffix('\'')?.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let digit = |byte: u8| char::from(byte).to_digit(16);
    digits
        .chunks(2)
        .map(|pair| u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).ok())
        .collect()
}
