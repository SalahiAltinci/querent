//! Writes rows into a table, many with each `insert`. Never with `load data local infile`: a server
//! can use that to ask for any file of this computer.

use querent_core::{Error, ErrorKind, LoadError, LoadRow, LoadTarget};

use crate::{connect::Canceler, error::cancelled, wire::Wire};

/// Of one statement, unless a single row is longer. All servers take this much.
const STATEMENT: usize = 1024 * 1024;

/// How values look in results. `timestamp` is a moment that the server shows in the time zone of
/// the session, without a word about it. And a file can take long to write, while the server gives
/// up on a client that doesn't read for a minute.
pub const FOR_FILES: &str = "set session time_zone = '+00:00', net_write_timeout = 86400";

/// Otherwise the server stores something else than it was given, and only warns: numbers at the end
/// of their range, cut texts, and `0000-00-00` for a day that doesn't exist. And without
/// `no_auto_value_on_zero`, a 0 in a numbered column becomes the next number.
pub const STRICT: &str = "set session sql_mode = 'STRICT_ALL_TABLES,STRICT_TRANS_TABLES,\
     NO_ZERO_DATE,NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_VALUE_ON_ZERO'";

/// What the server says when it has changed a value all the same, such as a number with too many
/// digits behind the point.
const LOSSES: [&str; 8] = [
    "1048", "1264", "1265", "1292", "1364", "1366", "1406", "1411",
];

pub async fn load(
    wire: &mut Wire,
    canceler: &Canceler,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<u64, LoadError> {
    let names: Vec<&str> = target.columns.iter().map(|c| c.written.as_str()).collect();
    let start = format!(
        "insert into {} ({}) values ",
        target.table,
        names.join(", ")
    );
    let hex: Vec<bool> = target
        .columns
        .iter()
        .map(|c| is_hex(&c.type_name))
        .collect();
    let mut taken = 0;
    let mut first = 0;
    let mut text = start.clone();
    for (at, row) in rows.iter().enumerate() {
        if at > first {
            text.push(',');
        }
        write_row(&mut text, row, &hex);
        if text.len() >= STATEMENT || at + 1 == rows.len() {
            taken += insert(wire, &text, at + 1 - first)
                .await
                .map_err(|mut error| {
                    error.row = error.row.map(|row| row + first);
                    if canceler.asked.load(std::sync::atomic::Ordering::SeqCst) {
                        error.error = Box::new(cancelled(*error.error));
                    }
                    error
                })?;
            text.truncate(start.len());
            first = at + 1;
        }
    }
    Ok(taken)
}

async fn insert(wire: &mut Wire, text: &str, rows: usize) -> Result<u64, LoadError> {
    let done = wire
        .execute(text)
        .await
        .map_err(|error| place(error, rows))?;
    if done.warnings > 0 {
        for warning in wire.query("show warnings limit 1000").await? {
            let mut parts = warning.into_iter().map(Option::unwrap_or_default);
            let (Some(_), Some(code), Some(message)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if LOSSES.contains(&&*code) {
                let error = Error::new(ErrorKind::Statement, message)
                    .code(code)
                    .detail("The database would have stored something else than the file has.");
                return Err(place(error, rows));
            }
        }
    }
    Ok(done.affected)
}

/// The server names the place in its message: `Data too long for column 'name' at row 3`.
fn place(error: Error, rows: usize) -> LoadError {
    let message = &error.message;
    let row = message.rsplit_once(" at row ").and_then(|(_, number)| {
        let number: usize = number.trim().parse().ok()?;
        number.checked_sub(1).filter(|row| *row < rows)
    });
    let column = message
        .to_ascii_lowercase()
        .find("column '")
        .and_then(|at| message[at + "column '".len()..].split_once('\''))
        .map(|(name, _)| name.to_owned());
    LoadError {
        row,
        column,
        error: Box::new(error),
    }
}

/// Whether the driver shows values of this type as `0x0AFF`.
fn is_hex(type_name: &str) -> bool {
    let name = type_name.to_ascii_lowercase();
    let word = name.split(|c: char| !c.is_ascii_alphanumeric()).next();
    let word = word.unwrap_or_default();
    matches!(
        word,
        "binary" | "varbinary" | "bit" | "tinyblob" | "blob" | "mediumblob" | "longblob"
            // Shapes, in the form in which the server keeps them.
            | "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
            | "multipolygon" | "geometrycollection" | "geomcollection"
    )
}

fn write_row(text: &mut String, row: &LoadRow, hex: &[bool]) {
    text.push('(');
    for (at, (value, is_hex)) in row.iter().zip(hex).enumerate() {
        if at > 0 {
            text.push(',');
        }
        match value {
            None => text.push_str("null"),
            Some(value) => match value.strip_prefix("0x").filter(|_| *is_hex) {
                Some(digits) if digits.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
                    text.push_str("x'");
                    text.push_str(digits);
                    text.push('\'');
                }
                _ => write_text(text, value),
            },
        }
    }
    text.push(')');
}

/// Numbers and dates too: the column makes of the text what it is.
fn write_text(text: &mut String, value: &str) {
    text.push('\'');
    for char in value.chars() {
        match char {
            '\'' => text.push_str("''"),
            // `STRICT` lets backslashes escape.
            '\\' => text.push_str("\\\\"),
            '\0' => text.push_str("\\0"),
            char => text.push(char),
        }
    }
    text.push('\'');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_cannot_end_its_quotes() {
        let mut text = String::new();
        let row = ["a'b", "\\", "\\'); drop table t; --", "x\0"].map(|v| Some(v.to_owned()));
        write_row(&mut text, &row.to_vec(), &[false; 4]);
        assert_eq!(text, "('a''b','\\\\','\\\\''); drop table t; --','x\\0')");
        let row = vec![Some("0x0aFF".to_owned()), Some("0x'".to_owned()), None];
        text.clear();
        write_row(&mut text, &row, &[true; 3]);
        assert_eq!(text, "(x'0aFF','0x''',null)");
    }

    #[test]
    fn the_place_of_an_error_is_read_from_its_message() {
        let error = |text: &str| place(Error::new(ErrorKind::Statement, text), 5);
        let found = error("Data too long for column 'Größe' at row 3");
        assert_eq!(
            (found.row, found.column.as_deref()),
            (Some(2), Some("Größe"))
        );
        let found = error("Duplicate entry 'x at row 2 y' for key 't.a'");
        assert_eq!((found.row, found.column), (None, None));
        assert_eq!(error("Out of range at row 9").row, None);
    }
}
