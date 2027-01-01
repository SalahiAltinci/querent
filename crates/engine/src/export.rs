//! Rows as text for other programs: CSV, JSON and `insert` statements.

use std::collections::HashSet;

use querent_core::{Cell, Column, DatabaseKind, Row, ValueKind};
use querent_protocol::{
    RpcError, code,
    methods::{ExportFormat, ExportParams, ExportResult},
};
use querent_sql::{Dialect, Insert};
use serde_json::value::RawValue;

use crate::results::StoredResult;

/// Nobody pastes more than this, and the editor would stand still while it reads the answer.
const MAX_TEXT: usize = 16 * 1024 * 1024;

pub fn export(
    result: &StoredResult,
    params: &ExportParams,
    kind: DatabaseKind,
) -> Result<ExportResult, RpcError> {
    let rows = result.rows(params.offset, params.limit.unwrap_or(usize::MAX));
    let columns = &result.columns;
    let mut text = String::new();
    match params.format {
        ExportFormat::Csv => {
            if !params.without_header {
                csv_line(&mut text, columns.iter().map(|column| Some(&*column.name)));
            }
            write_rows(&mut text, rows, |text, row| {
                csv_line(text, row.iter().map(Cell::as_str));
            })?;
        }
        ExportFormat::Json => {
            let names = json_names(columns);
            text.push('[');
            let mut first = true;
            write_rows(&mut text, rows, |text, row| {
                text.push_str(if first { "\n  {" } else { ",\n  {" });
                first = false;
                for (index, (name, (cell, column))) in
                    names.iter().zip(row.iter().zip(columns)).enumerate()
                {
                    if index > 0 {
                        text.push_str(", ");
                    }
                    text.push_str(name);
                    text.push_str(": ");
                    json_value(text, cell, column.kind);
                }
                text.push('}');
            })?;
            text.push_str(if rows.is_empty() { "]\n" } else { "\n]\n" });
        }
        ExportFormat::Insert => {
            let dialect = Dialect::of(kind).ok_or_else(|| {
                RpcError::new(
                    code::INVALID_PARAMS,
                    "this database has no `insert`. Copy the rows as CSV or JSON",
                )
            })?;
            let insert = Insert::new(columns, &result.statement, dialect).ok_or_else(|| {
                RpcError::new(
                    code::INVALID_PARAMS,
                    "these rows don't come from one table, so there is none to insert them into. \
                     Copy them as CSV or JSON",
                )
            })?;
            write_rows(&mut text, rows, |text, row| {
                insert.write(text, row.iter().map(Cell::as_str));
            })?;
        }
    }
    let cells = rows.iter().flatten();
    Ok(ExportResult {
        text,
        rows: rows.len(),
        cut: cells
            .filter(|cell| matches!(cell, Cell::Cut { .. }))
            .count(),
    })
}

fn write_rows(
    text: &mut String,
    rows: &[Row],
    mut write: impl FnMut(&mut String, &Row),
) -> Result<(), RpcError> {
    for (count, row) in rows.iter().enumerate() {
        write(text, row);
        if text.len() > MAX_TEXT {
            return Err(RpcError::new(
                code::INVALID_PARAMS,
                format!(
                    "this is too much to copy: the first {} of {} rows are already over {} MB. \
                     Copy fewer rows",
                    count + 1,
                    rows.len(),
                    MAX_TEXT / 1024 / 1024
                ),
            ));
        }
    }
    Ok(())
}

fn csv_line<'a>(text: &mut String, values: impl Iterator<Item = Option<&'a str>>) {
    for (index, value) in values.enumerate() {
        if index > 0 {
            text.push(',');
        }
        if let Some(value) = value {
            csv_value(text, value, ',');
        }
    }
    text.push('\n');
}

pub fn csv_value(text: &mut String, value: &str, separator: char) {
    // Quotes also around an empty text, because NULL is nothing at all.
    if value.is_empty() || value.contains([separator, '"', '\n', '\r']) {
        quoted(text, value);
    } else {
        text.push_str(value);
    }
}

pub fn quoted(text: &mut String, value: &str) {
    text.push('"');
    for (index, part) in value.split('"').enumerate() {
        if index > 0 {
            text.push_str("\"\"");
        }
        text.push_str(part);
    }
    text.push('"');
}

/// As JSON texts. A name that comes twice gets a number, because an object can't have both.
pub fn json_names(columns: &[Column]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    let names = columns.iter().map(|column| {
        let mut name = column.name.clone();
        let mut number = 1;
        while !used.insert(name.clone()) {
            number += 1;
            name = format!("{}_{number}", column.name);
        }
        json_text(&name)
    });
    names.collect()
}

fn json_text(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

pub fn json_value(text: &mut String, cell: &Cell, kind: ValueKind) {
    let Some(value) = cell.as_str() else {
        text.push_str("null");
        return;
    };
    let is_whole = !matches!(cell, Cell::Cut { .. });
    let is_json = || serde_json::from_str::<&RawValue>(value).is_ok();
    match (kind, value) {
        (ValueKind::Boolean, "t" | "true") => text.push_str("true"),
        (ValueKind::Boolean, "f" | "false") => text.push_str("false"),
        (ValueKind::Json, _) if is_whole && is_json() => text.push_str(value),
        // As it is, so that no digit gets lost. `NaN` is a text in JSON.
        (ValueKind::Number, _)
            if value.starts_with(|c: char| c == '-' || c.is_ascii_digit()) && is_json() =>
        {
            text.push_str(value);
        }
        _ => text.push_str(&json_text(value)),
    }
}
