//! Writes rows into a table with one prepared statement. SQLite takes any value in any column, so
//! each one gets the kind of its column here.

use querent_core::{Converted, Error, ErrorKind, LoadError, LoadRow, LoadTarget};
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

/// See `Session::structure`. Nobody else can change anything once `begin immediate` has run.
pub fn structure(connection: &Connection, target: &LoadTarget) -> Result<String, Error> {
    let schema = match target.schema.as_str() {
        "" => "main",
        schema => schema,
    };
    let text = format!(
        "select type, sql from \"{}\".sqlite_schema where tbl_name = ?1 order by type, name",
        schema.replace('"', "\"\"")
    );
    let sql_error = |error| from_sqlite(error, &text);
    let mut ask = connection.prepare(&text).map_err(sql_error)?;
    let rows = ask
        .query_map([&target.name], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(sql_error)?;
    let mut found = String::new();
    for row in rows {
        found += &format!("{:?}\n", row.map_err(sql_error)?);
    }
    Ok(found)
}

/// See `Session::convert`. What becomes of a value depends on the type as the table has it, so a
/// temporary copy without rows tells it.
pub fn convert(
    connection: &Connection,
    target: &LoadTarget,
    exists: bool,
    rows: &[LoadRow],
) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
    let columns: Vec<String> = target
        .columns
        .iter()
        .enumerate()
        .map(|(at, column)| {
            if exists {
                format!("{} as c{at}", column.written)
            } else {
                format!("c{at} {}", column.type_name)
            }
        })
        .collect();
    let columns = columns.join(", ");
    let make = if exists {
        format!(
            "create temp table querent_values as select {columns} from {} where 0",
            target.table
        )
    } else {
        format!("create temp table querent_values ({columns})")
    };
    connection
        .execute_batch(&make)
        .map_err(|error| from_sqlite(error, &make))?;
    let result = through(connection, target, rows);
    let drop = "drop table temp.querent_values";
    let dropped = connection.execute_batch(drop);
    let converted = result?;
    dropped.map_err(|error| from_sqlite(error, drop))?;
    Ok(converted)
}

fn through(
    connection: &Connection,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
    let places = vec!["?"; target.columns.len()].join(", ");
    let insert = format!("insert into temp.querent_values values ({places})");
    let read = "select * from temp.querent_values";
    let clear = "delete from temp.querent_values";
    let mut converted = Vec::with_capacity(rows.len());
    let sql_error = |error| from_sqlite(error, &insert);
    let mut insert_one = connection.prepare(&insert).map_err(sql_error)?;
    let mut read_one = connection.prepare(read).map_err(sql_error)?;
    let mut clear_all = connection.prepare(clear).map_err(sql_error)?;
    for (at, row) in rows.iter().enumerate() {
        let values = row
            .iter()
            .zip(&target.columns)
            .map(|(value, column)| match value {
                None => Value::Null,
                Some(text) => value_of(text, affinity(&column.type_name)),
            });
        insert_one
            .execute(rusqlite::params_from_iter(values))
            .map_err(|error| LoadError {
                row: Some(at),
                ..sql_error(error).into()
            })?;
        let stored = read_one
            .query_row([], |found| {
                let mut stored = Vec::with_capacity(row.len());
                for (at, given) in row.iter().enumerate() {
                    let value: Value = found.get(at)?;
                    stored.push(given.as_ref().map(|_| Converted {
                        stored: text_of(value),
                        unlimited: None,
                    }));
                }
                Ok(stored)
            })
            .map_err(sql_error)?;
        converted.push(stored);
        clear_all.execute([]).map_err(sql_error)?;
    }
    Ok(converted)
}

/// As a file would have it.
fn text_of(value: Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Integer(number) => Some(number.to_string()),
        Value::Real(number) => Some(format!("{number:?}")),
        Value::Text(text) => Some(text),
        Value::Blob(bytes) => {
            let digits: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
            Some(format!("X'{digits}'"))
        }
    }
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
