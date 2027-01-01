//! Writes rows into a table with `copy`, which reads each value as the text that the server itself
//! would write for it.

use postgres_protocol::message::{
    backend::Message,
    frontend::{self, CopyData},
};
use querent_core::{Converted, Error, ErrorKind, LoadError, LoadRow, LoadTarget};

use crate::{
    error::Report,
    names::STRUCTURE,
    wire::{Wire, unsendable},
};

/// Of the data that goes out at once.
const PIECE: usize = 256 * 1024;

const NO_NOTICES: &str = "set local client_min_messages = 'error'";

/// The result of `run` and of `copy` depend on these settings, which anybody can set for a
/// database or a user.
pub const FOR_FILES: [&str; 5] = [
    "set datestyle = 'ISO, YMD'",
    "set intervalstyle = 'postgres'",
    "set bytea_output = 'hex'",
    // Before version 12 this many are needed to get the same number back.
    "set extra_float_digits = 3",
    "set xmloption = 'content'",
];

pub async fn load(
    wire: &mut Wire,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<u64, LoadError> {
    let columns: Vec<&str> = target.columns.iter().map(|c| c.written.as_str()).collect();
    // Only names that are quoted for this, so nobody else has a say in this text.
    let copy = format!("copy {} ({}) from stdin", target.table, columns.join(", "));
    // A trigger can write a notice for each row. With nobody reading them while the rows go out,
    // both sides would wait for each other.
    for text in [NO_NOTICES, &copy] {
        frontend::query(text, &mut wire.output).map_err(|error| unsendable(&error))?;
    }
    wire.send().await?;
    let mut answers = 2;
    let mut failure = None;
    let mut taken = None;
    loop {
        match wire.receive().await? {
            Message::CopyInResponse(_) => send_rows(wire, rows).await?,
            Message::CommandComplete(body) => {
                let count = body.tag().ok().and_then(|tag| tag.strip_prefix("COPY "));
                taken = count.and_then(|count| count.parse().ok()).or(taken);
            }
            Message::ErrorResponse(body) if failure.is_none() => {
                failure = Some(explain(Report::read(body.fields()), target));
            }
            Message::ReadyForQuery(_) => {
                answers -= 1;
                if answers == 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    match failure {
        Some(failure) => Err(failure),
        None => taken.ok_or_else(|| {
            let message = "the database doesn't say how many rows it has taken";
            Error::new(ErrorKind::Internal, message).into()
        }),
    }
}

async fn send_rows(wire: &mut Wire, rows: &[LoadRow]) -> Result<(), Error> {
    let mut text = Vec::with_capacity(PIECE + 1024);
    for row in rows {
        for (index, value) in row.iter().enumerate() {
            if index > 0 {
                text.push(b'\t');
            }
            match value {
                Some(value) => write_value(&mut text, value),
                None => text.extend_from_slice(b"\\N"),
            }
        }
        text.push(b'\n');
        if text.len() >= PIECE {
            send_piece(wire, &text).await?;
            text.clear();
        }
    }
    if !text.is_empty() {
        send_piece(wire, &text).await?;
    }
    frontend::copy_done(&mut wire.output);
    wire.send().await
}

async fn send_piece(wire: &mut Wire, text: &[u8]) -> Result<(), Error> {
    let data = CopyData::new(text).map_err(|error| unsendable(&error))?;
    data.write(&mut wire.output);
    wire.send().await
}

fn write_value(text: &mut Vec<u8>, value: &str) {
    for byte in value.bytes() {
        match byte {
            b'\\' => text.extend_from_slice(b"\\\\"),
            b'\t' => text.extend_from_slice(b"\\t"),
            b'\n' => text.extend_from_slice(b"\\n"),
            b'\r' => text.extend_from_slice(b"\\r"),
            byte => text.push(byte),
        }
    }
}

fn explain(report: Report, target: &LoadTarget) -> LoadError {
    let (line, named) = place(&report.context, target);
    LoadError {
        row: line.and_then(|line| line.checked_sub(1)),
        column: report.column.clone().or(named),
        error: Box::new(report.into_error()),
    }
}

/// Reads `COPY orders, line 3, column price: "abc"`. The words are translated, the names aren't, and
/// the value can hold anything.
fn place(context: &str, target: &LoadTarget) -> (Option<usize>, Option<String>) {
    let Some(rest) = context
        .strip_prefix("COPY ")
        .and_then(|rest| rest.strip_prefix(target.name.as_str()))
    else {
        return (None, None);
    };
    let rest = rest.trim_start_matches(|c: char| !c.is_ascii_digit());
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let (line, rest) = rest.split_at(digits);
    // Of two names that both fit, the longer one is meant: `id` and `order id`.
    let is_there = |name: &str| {
        rest.match_indices(name).next().is_some_and(|(at, _)| {
            let before = &rest[..at];
            before.ends_with(' ')
                && !before.contains(':')
                && rest[at + name.len()..].starts_with(": ")
        })
    };
    let names = target.columns.iter().map(|column| &column.name);
    let named = names
        .filter(|name| !name.is_empty() && is_there(name))
        .max_by_key(|name| name.len());
    (line.parse().ok(), named.cloned())
}

/// See `Session::structure`.
pub async fn structure(wire: &mut Wire, target: &LoadTarget, lock: bool) -> Result<String, Error> {
    let first = describe(wire, target).await?;
    // The server can't lock a foreign table.
    if !lock || first.starts_with("f ") {
        return Ok(first);
    }
    // What an `insert` takes too. It keeps everybody from changing the columns.
    let lock = format!("lock table {} in row exclusive mode", target.table);
    wire.simple(&[&lock]).await?;
    describe(wire, target).await
}

async fn describe(wire: &mut Wire, target: &LoadTarget) -> Result<String, Error> {
    let rows = wire.query_on_any_path(STRUCTURE, &[&target.table]).await?;
    let mut text = String::new();
    for row in &rows {
        let [Some(number), Some(kind), rest @ ..] = &row[..] else {
            continue;
        };
        if text.is_empty() {
            text = format!("{kind} ");
        }
        // The columns of the server itself.
        if !number.starts_with('-') {
            text += &format!("{number} {rest:?}\n");
        }
    }
    Ok(text)
}

/// See `Session::convert`. A cast runs whatever somebody has written for the type, such as the
/// check of a domain. Nothing can leave a transaction that only reads once a query runs in it.
pub async fn convert(
    wire: &mut Wire,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
    wire.simple(&["begin isolation level read committed read only"])
        .await?;
    let converted = casts(wire, target, rows).await;
    let undone = wire.simple(&["rollback"]).await;
    let converted = converted?;
    undone?;
    Ok(converted)
}

async fn casts(
    wire: &mut Wire,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
    let (mut shown, mut from, mut names) = (Vec::new(), Vec::new(), Vec::new());
    let mut lists = Vec::new();
    // Once more without its limits, for each column that has some.
    let mut has_limits = Vec::new();
    for (at, column) in target.columns.iter().enumerate() {
        let type_name = &column.type_name;
        // The server writes it as its country does. As a number it can be compared.
        let number = match builtin(type_name) {
            ("money", rest) => format!("::pg_catalog.numeric{rest}"),
            _ => String::new(),
        };
        shown.push(format!("v.c{at}::{type_name}{number}"));
        let unlimited = unlimited(type_name);
        has_limits.push(unlimited.is_some());
        shown.extend(unlimited.map(|type_name| format!("v.c{at}::{type_name}")));
        from.push(format!("pg_catalog.unnest(${}::pg_catalog.text[])", at + 1));
        names.push(format!("c{at}"));
        lists.push(list(rows.iter().map(|row| row[at].as_deref())));
    }
    let query = format!(
        "select v.n, {} from rows from ({}) with ordinality v ({}, n)",
        shown.join(", "),
        from.join(", "),
        names.join(", ")
    );
    let lists: Vec<&str> = lists.iter().map(String::as_str).collect();
    let mut converted = vec![Vec::new(); rows.len()];
    for row in wire.query_on_any_path(&query, &lists).await? {
        let mut values = row.into_iter();
        let number = values
            .next()
            .flatten()
            .and_then(|n| n.parse::<usize>().ok());
        let at = number.and_then(|number| number.checked_sub(1));
        let Some(place) = at.and_then(|at| converted.get_mut(at)) else {
            continue;
        };
        for has_limits in &has_limits {
            let stored = values.next().flatten();
            let unlimited = has_limits.then(|| values.next().flatten()).flatten();
            place.push(Some(Converted { stored, unlimited }));
        }
    }
    for (row, converted) in rows.iter().zip(&mut converted) {
        converted.resize(row.len(), None);
        for (value, converted) in row.iter().zip(converted) {
            if value.is_none() {
                *converted = None;
            }
        }
    }
    Ok(converted)
}

/// The first word of a type of the server itself, and the rest. The server puts the schema in front
/// of a type of the same name that is another one, or writes it in quotes.
fn builtin(type_name: &str) -> (&str, &str) {
    let end = type_name.find([' ', '(', '[']);
    type_name.split_at(end.unwrap_or(type_name.len()))
}

/// `numeric[]` for `numeric(5,2)[]`, and `interval` for `interval year to month`. Nothing for a
/// type without limits. Texts and bits without a length would have the length 1, so they don't
/// count.
fn unlimited(type_name: &str) -> Option<String> {
    let without = match builtin(type_name) {
        ("interval", rest) => {
            let list = if rest.ends_with("[]") { "[]" } else { "" };
            format!("interval{list}")
        }
        ("numeric" | "time" | "timestamp", _) => {
            let (start, rest) = type_name.split_once('(')?;
            let (_, end) = rest.split_once(')')?;
            format!("{start}{end}")
        }
        _ => return None,
    };
    (without != type_name).then_some(without)
}

/// A list of texts as PostgreSQL reads it.
fn list<'v>(values: impl Iterator<Item = Option<&'v str>>) -> String {
    let mut text = "{".to_owned();
    for (at, value) in values.enumerate() {
        if at > 0 {
            text.push(',');
        }
        let Some(value) = value else {
            text.push_str("NULL");
            continue;
        };
        text.push('"');
        for char in value.chars() {
            if matches!(char, '"' | '\\') {
                text.push('\\');
            }
            text.push(char);
        }
        text.push('"');
    }
    text.push('}');
    text
}

#[cfg(test)]
mod tests {
    use querent_core::LoadColumn;

    use super::*;

    #[test]
    fn the_column_of_an_error_is_not_looked_for_in_the_value() {
        let target = LoadTarget {
            table: "\"a, 1\"".to_owned(),
            schema: String::new(),
            name: "a, 1".to_owned(),
            columns: ["id", "order id", "b"]
                .map(|name| LoadColumn {
                    name: name.to_owned(),
                    written: name.to_owned(),
                    type_name: String::new(),
                })
                .to_vec(),
        };
        for (context, line, column) in [
            (
                "COPY a, 1, line 3, column b: \" id: 1\"",
                Some(3),
                Some("b"),
            ),
            (
                "COPY a, 1, Zeile 12, Spalte order id: \"x\"",
                Some(12),
                Some("order id"),
            ),
            (
                "COPY a, 1, line 2, column id: null input",
                Some(2),
                Some("id"),
            ),
            ("COPY a, 1, line 2: \"5, column id: x\"", Some(2), None),
            ("SQL function \"f\" statement 1", None, None),
        ] {
            let found = place(context, &target);
            assert_eq!((found.0, found.1.as_deref()), (line, column), "{context}");
        }
    }

    #[test]
    fn a_type_loses_only_the_limits_that_round() {
        for (name, without) in [
            ("numeric(5,2)[]", Some("numeric[]")),
            (
                "timestamp(0) with time zone[]",
                Some("timestamp with time zone[]"),
            ),
            ("interval year to month", Some("interval")),
            ("interval(0)[]", Some("interval[]")),
            ("interval", None),
            ("character(5)[]", None),
            ("jsonb", None),
            // Of somebody else.
            ("interval_x.j", None),
            ("intervals(3)", None),
            ("time_x(3)", None),
            ("shop.\"interval\"", None),
        ] {
            assert_eq!(unlimited(name).as_deref(), without, "{name}");
        }
        assert_eq!(builtin("money[]"), ("money", "[]"));
        assert_eq!(builtin("shop.money"), ("shop.money", ""));
        assert_eq!(
            list([Some("a\"\\"), None].into_iter()),
            "{\"a\\\"\\\\\",NULL}"
        );
    }
}
