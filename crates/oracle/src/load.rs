//! Writes rows into a table with one `insert` that runs once for each row, all in one request.
//! The values travel as texts, and the statement names the form that each of them has.

use querent_core::{Error, ErrorKind, LoadError, LoadRow, LoadTarget};

use crate::{
    call::{self, BoundColumn, Many},
    capabilities,
    column::Travel,
    error,
    server::{Server, Whose},
};

/// Longer texts can only go into the types for large values.
const LONGEST_SHORT: usize = 4000;

/// `to_number` has no way to say what the point means, so the session has to know.
pub const FOR_FILES: &str = "alter session set nls_numeric_characters = '.,'";

struct Column {
    /// Its place in the rows.
    at: usize,
    written: String,
    /// What the statement makes of the text, with `?` for it.
    form: &'static str,
    /// Hexadecimal digits that travel as bytes.
    is_bytes: bool,
    longest: usize,
}

fn form(type_name: &str) -> &'static str {
    let name = type_name.to_ascii_uppercase();
    let is = |start: &str| name.starts_with(start);
    if name == "DATE" {
        "to_date(?, 'SYYYY-MM-DD HH24:MI:SS')"
    } else if is("TIMESTAMP") && name.contains("ZONE") {
        "to_timestamp_tz(?, 'SYYYY-MM-DD HH24:MI:SS.FF TZR')"
    } else if is("TIMESTAMP") {
        "to_timestamp(?, 'SYYYY-MM-DD HH24:MI:SS.FF')"
    } else if is("INTERVAL DAY") {
        "to_dsinterval(?)"
    } else if is("INTERVAL YEAR") {
        "to_yminterval(?)"
    } else if is("BINARY_FLOAT") {
        "to_binary_float(?)"
    } else if is("BINARY_DOUBLE") {
        "to_binary_double(?)"
    } else if is("BOOLEAN") {
        "to_boolean(?)"
    } else if is("NUMBER") || is("FLOAT") {
        "to_number(?)"
    } else {
        "?"
    }
}

pub async fn load(
    server: &mut Server,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<u64, LoadError> {
    check_characters(server, target, rows).await?;
    let longest = |at: usize| {
        let values = rows.iter().filter_map(|row| row.get(at)?.as_deref());
        values.map(str::len).max().unwrap_or(0)
    };
    let mut columns: Vec<Column> = target
        .columns
        .iter()
        .enumerate()
        .map(|(at, column)| {
            let name = column.type_name.to_ascii_uppercase();
            let is_bytes = name.starts_with("RAW") || name == "BLOB" || name == "LONG RAW";
            Column {
                at,
                written: column.written.clone(),
                form: form(&column.type_name),
                is_bytes,
                longest: longest(at) / if is_bytes { 2 } else { 1 },
            }
        })
        .collect();
    // The server wants the long values behind all others.
    columns.sort_by_key(|column| column.longest > LONGEST_SHORT);
    let names: Vec<&str> = columns.iter().map(|c| c.written.as_str()).collect();
    let values: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(number, column)| column.form.replace('?', &format!(":{}", number + 1)))
        .collect();
    let text = format!(
        "insert into {} ({}) values ({})",
        target.table,
        names.join(", "),
        values.join(", ")
    );
    let bound: Vec<BoundColumn> = columns
        .iter()
        .map(|column| BoundColumn {
            travel: match (column.is_bytes, column.longest > LONGEST_SHORT) {
                (false, false) => Travel::VARCHAR,
                (false, true) => Travel::LONG,
                (true, false) => Travel::RAW,
                (true, true) => Travel::LONG_RAW,
            },
            size: column.longest.max(1) as u64,
        })
        .collect();
    let mut packed = Vec::with_capacity(rows.len());
    for (number, row) in rows.iter().enumerate() {
        let mut values = Vec::with_capacity(columns.len());
        for column in &columns {
            let value = row.get(column.at).and_then(Option::as_deref);
            values.push(match value {
                Some(digits) if column.is_bytes => {
                    Some(bytes(digits).ok_or_else(|| LoadError {
                        row: Some(number),
                        column: Some(target.columns[column.at].name.clone()),
                        error: Box::new(Error::new(
                            ErrorKind::Statement,
                            "these are no hexadecimal digits",
                        )),
                    })?)
                }
                value => value.map(|value| value.as_bytes().to_vec()),
            });
        }
        packed.push(values);
    }
    let request = call::execute_many(
        server.wire.fields,
        &Many {
            text: &text,
            columns: &bound,
            rows: &packed,
        },
    );
    let done = server.try_simple(Whose::Caller, &request).await?;
    server.close_later(done.cursor);
    let Some(failure) = &done.error else {
        return Ok(done.rows);
    };
    let column = name_in(&failure.text);
    let error = server.judge(error::plain(failure)).await;
    // The rows before it are in the table.
    let row = usize::try_from(done.rows)
        .ok()
        .filter(|row| *row < rows.len());
    Err(LoadError {
        error: Box::new(error),
        row,
        column,
    })
}

/// From `value too large for column "SHOP"."ORDERS"."NOTE" (actual: 30, maximum: 20)`.
fn name_in(text: &str) -> Option<String> {
    let mut parts = text.lines().next()?.split("\".\"");
    let (_, table, column) = (parts.next()?, parts.next()?, parts.next()?);
    let (name, _) = column.split_once('"')?;
    (!table.contains('"')).then(|| name.to_owned())
}

fn bytes(digits: &str) -> Option<Vec<u8>> {
    let digits = digits.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let digit = |byte: u8| char::from(byte).to_digit(16);
    digits
        .chunks(2)
        .map(|pair| u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).ok())
        .collect()
}

/// A database that doesn't store Unicode would put another character in the place of one that it
/// doesn't have, without a word.
async fn check_characters(
    server: &mut Server,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<(), LoadError> {
    if server.wire.charset == capabilities::UTF8 {
        return Ok(());
    }
    for (number, row) in rows.iter().enumerate() {
        for (value, column) in row.iter().zip(&target.columns) {
            let new = value.iter().flat_map(|value| value.chars());
            let new: String = new
                .filter(|c| !c.is_ascii() && !server.stored_characters.contains(c))
                .collect();
            if new.is_empty() {
                continue;
            }
            if let Some(bad) = server.first_not_stored(&new).await? {
                return Err(LoadError {
                    row: Some(number),
                    column: Some(column.name.clone()),
                    error: Box::new(Error::new(
                        ErrorKind::Statement,
                        format!("this database can't store the character `{bad}`"),
                    )),
                });
            }
            server.stored_characters.extend(new.chars());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_column_of_an_error_is_read_from_its_message() {
        for (text, name) in [
            (
                "ORA-12899: value too large for column \"SHOP\".\"T\".\"NOTE\" (actual: 3, maximum: 2)",
                Some("NOTE"),
            ),
            (
                "ORA-01400: cannot insert NULL into (\"SHOP\".\"T\".\"Order No\")\nHelp: x",
                Some("Order No"),
            ),
            ("ORA-00001: unique constraint (SHOP.PK) violated", None),
        ] {
            assert_eq!(name_in(text).as_deref(), name);
        }
    }
}
