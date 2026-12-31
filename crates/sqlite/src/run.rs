//! Runs one statement and sends its rows, written as the `sqlite3` program writes them.

use std::{
    borrow::Cow,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::Ordering,
};

use querent_core::{
    Cell, Column, ColumnSource, Error, ErrorKind, Limits, Notice, Output, Row, Summary, ValueKind,
};
use rusqlite::{Connection, Statement, types::ValueRef};
use tokio::sync::mpsc;

use crate::connect::LONGEST_TABLE;
use crate::{
    error::{from_sqlite, several},
    session::{Control, Guard},
    text::{first_statement, is_blank},
};

/// A batch is sent when it has this many rows or bytes.
const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 512 * 1024;
/// How long the row behind the last one that is wanted may take.
const LAST_LOOK: std::time::Duration = std::time::Duration::from_millis(200);

pub fn statement(
    connection: &Connection,
    control: &Control,
    guard: &Guard,
    read_only: bool,
    text: &str,
    limits: Limits,
    output: &mpsc::Sender<Output>,
) -> Result<Summary, Error> {
    // SQLite stops reading at a zero byte, so what follows would be hidden.
    if text.contains('\0') {
        return Err(Error::new(
            ErrorKind::Statement,
            "the statement contains a zero byte",
        ));
    }
    let (first, more) = first_statement(text);
    if more {
        return Err(several());
    }
    if is_blank(first.as_bytes()) {
        return Ok(Summary::default());
    }
    guard.rows_changed.store(false, Ordering::Relaxed);
    guard.schema_changed.store(false, Ordering::Relaxed);
    guard.table_changed.store(false, Ordering::Relaxed);
    let sql_error = |error| from_sqlite(error, first);
    let mut statement = connection.prepare(first).map_err(sql_error)?;
    if statement.parameter_count() > 0 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "the statement has parameters, such as `?` or `:name`, which have no values here",
        ));
    }
    if read_only && !statement.readonly() {
        return Err(Error::new(
            ErrorKind::ReadOnly,
            "this connection is read-only, and the statement may write",
        ));
    }
    // Before it runs: SQLite compiles the generated columns of a new table at once.
    if guard.table_changed.load(Ordering::Relaxed)
        && first.len() > usize::try_from(LONGEST_TABLE).unwrap_or(usize::MAX)
    {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "a statement that creates or changes a table can't be longer than \
                 {LONGEST_TABLE} bytes here: generated columns in it could crash Querent"
            ),
        )
        .hint("Run it with the program `sqlite3`"));
    }
    if control.should_stop() {
        return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
    }
    let changed = || {
        let rows = guard.rows_changed.load(Ordering::Relaxed)
            && !guard.schema_changed.load(Ordering::Relaxed);
        rows.then(|| connection.changes())
    };
    if statement.column_count() == 0 {
        let mut rows = statement.raw_query();
        while rows.next().map_err(sql_error)?.is_some() {}
        return Ok(Summary {
            affected: changed(),
            truncated: false,
        });
    }
    let truncated = send_rows(connection, control, &mut statement, first, limits, output)?;
    Ok(Summary {
        affected: changed(),
        truncated,
    })
}

struct Header {
    name: String,
    declared: Option<String>,
    source: Option<ColumnSource>,
}

fn headers(statement: &Statement<'_>, text: &str) -> Result<Vec<Header>, Error> {
    // These panic on a name that isn't UTF-8, which only a damaged file can have.
    let sources = catch_unwind(AssertUnwindSafe(|| {
        statement
            .columns_with_metadata()
            .map(|column| {
                Some(ColumnSource {
                    schema: column.database_name()?.to_owned(),
                    relation: column.table_name()?.to_owned(),
                    column: column.origin_name()?.to_owned(),
                })
            })
            .collect::<Vec<_>>()
    }))
    .unwrap_or_default();
    let declared = catch_unwind(AssertUnwindSafe(|| {
        statement
            .columns()
            .map(|column| column.decl_type().map(str::to_owned))
            .collect::<Vec<_>>()
    }))
    .unwrap_or_default();
    (0..statement.column_count())
        .map(|at| {
            Ok(Header {
                name: statement
                    .column_name(at)
                    .map_err(|error| from_sqlite(error, text))?
                    .to_owned(),
                declared: declared.get(at).cloned().flatten(),
                source: sources.get(at).cloned().flatten(),
            })
        })
        .collect()
}

/// By the rules of SQLite for the affinity of a declared type, with the names that people use.
fn kind_of(declared: &str) -> Option<ValueKind> {
    let upper = declared.to_ascii_uppercase();
    let has = |words: &[&str]| words.iter().any(|word| upper.contains(word));
    Some(if has(&["BOOL"]) {
        ValueKind::Boolean
    } else if has(&["JSON"]) {
        ValueKind::Json
    } else if has(&["DATE", "TIME"]) {
        ValueKind::Time
    } else if has(&["INT", "REAL", "FLOA", "DOUB", "NUMERIC", "DECIMAL"]) {
        ValueKind::Number
    } else if has(&["CHAR", "CLOB", "TEXT"]) {
        ValueKind::Text
    } else if has(&["BLOB"]) {
        ValueKind::Binary
    } else {
        return None;
    })
}

fn column(header: Header, value: Option<ValueRef<'_>>) -> Column {
    let (storage, kind) = match value {
        Some(ValueRef::Integer(_)) => ("integer", ValueKind::Number),
        Some(ValueRef::Real(_)) => ("real", ValueKind::Number),
        Some(ValueRef::Text(_)) => ("text", ValueKind::Text),
        Some(ValueRef::Blob(_)) => ("blob", ValueKind::Binary),
        Some(ValueRef::Null) | None => ("", ValueKind::Other),
    };
    let declared = header.declared.filter(|declared| !declared.is_empty());
    Column {
        kind: declared.as_deref().and_then(kind_of).unwrap_or(kind),
        type_name: declared.unwrap_or_else(|| storage.to_owned()),
        name: header.name,
        source: header.source,
    }
}

/// Returns whether rows are left out.
fn send_rows(
    connection: &Connection,
    control: &Control,
    statement: &mut Statement<'_>,
    text: &str,
    limits: Limits,
    output: &mpsc::Sender<Output>,
) -> Result<bool, Error> {
    let sql_error = |error| from_sqlite(error, text);
    let headers = headers(statement, text)?;
    let width = headers.len();
    let reading = !limits.may_write && statement.readonly();
    let mut rows = statement.raw_query();
    let mut current = rows.next().map_err(sql_error)?;
    let columns = headers
        .into_iter()
        .enumerate()
        .map(|(at, header)| column(header, current.and_then(|row| row.get_ref(at).ok())))
        .collect();
    let mut open = output.blocking_send(Output::Columns(columns)).is_ok();
    let mut batch: Vec<Row> = Vec::new();
    let mut bytes = 0;
    let mut sent = 0;
    let mut truncated = false;
    let mut garbled = false;
    while let Some(row) = current {
        if open && sent < limits.rows {
            let mut cells = Vec::with_capacity(width);
            for at in 0..width {
                let value = row.get_ref(at).map_err(sql_error)?;
                let cell = cell(connection, value, limits.cell, &mut garbled).map_err(sql_error)?;
                bytes += cell.as_str().map_or(0, str::len) + 8;
                cells.push(cell);
            }
            batch.push(cells);
            sent += 1;
            if batch.len() >= BATCH_ROWS || bytes >= BATCH_BYTES {
                open = output
                    .blocking_send(Output::Rows(std::mem::take(&mut batch)))
                    .is_ok();
                bytes = 0;
            }
        } else {
            truncated = true;
            // What writes has to finish, or it is undone.
            if !limits.may_write {
                break;
            }
        }
        // One more row tells whether any are left out, but it may never come.
        let last_look = reading && sent == limits.rows && !truncated;
        if last_look {
            control.stop_within(LAST_LOOK);
        }
        current = match rows.next() {
            Err(_) if last_look && !control.was_cancelled() => {
                truncated = true;
                break;
            }
            next => next.map_err(sql_error)?,
        };
    }
    if open && !batch.is_empty() {
        open = output.blocking_send(Output::Rows(batch)).is_ok();
    }
    if garbled && open {
        let _ = output.blocking_send(Output::Notice(Notice {
            severity: "WARNING".to_owned(),
            code: None,
            message: "some texts aren't valid UTF-8, shown with `\u{fffd}`".to_owned(),
            detail: None,
            hint: Some("`hex(column)` shows the bytes".to_owned()),
        }));
    }
    Ok(truncated || !open)
}

fn cell(
    connection: &Connection,
    value: ValueRef<'_>,
    limit: usize,
    garbled: &mut bool,
) -> rusqlite::Result<Cell> {
    Ok(match value {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(number) => Cell::text(&number.to_string(), limit),
        // SQLite writes numbers in its own way, so it is asked.
        ValueRef::Real(number) => {
            let mut cast = connection.prepare_cached("select cast(?1 as text)")?;
            let text: String = cast.query_row([number], |row| row.get(0))?;
            Cell::text(&text, limit)
        }
        ValueRef::Text(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            *garbled |= matches!(text, Cow::Owned(_));
            Cell::text(&text, limit)
        }
        ValueRef::Blob(bytes) => blob(bytes, limit),
    })
}

/// As a literal of SQL, `X'0AFF'`.
fn blob(bytes: &[u8], limit: usize) -> Cell {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let length = bytes.len() * 2 + 3;
    let shown = bytes.len().min(limit / 2 + 1);
    let mut text = String::with_capacity(shown * 2 + 3);
    text.push_str("X'");
    for byte in &bytes[..shown] {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text.push('\'');
    if length <= limit {
        return Cell::Text(text);
    }
    text.truncate(limit);
    Cell::Cut {
        start: text,
        length,
    }
}
