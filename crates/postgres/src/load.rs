//! Writes rows into a table with `copy`, which reads each value as the text that the server itself
//! would write for it.

use postgres_protocol::message::{
    backend::Message,
    frontend::{self, CopyData},
};
use querent_core::{Error, ErrorKind, LoadError, LoadRow, LoadTarget};

use crate::{
    error::Report,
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
    // The words between are translated, the name of the table isn't.
    let place = report
        .context
        .strip_prefix("COPY ")
        .and_then(|rest| rest.strip_prefix(target.name.as_str()))
        .unwrap_or_default();
    let digits = place.trim_start_matches(|c: char| !c.is_ascii_digit());
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    let line: Option<usize> = digits.parse().ok();
    // `, column price: "abc"`
    let named = target.columns.iter().find(|column| {
        let name = format!(" {}: ", column.name);
        let null = format!(" {}: null", column.name);
        place.contains(&name) || place.ends_with(&null)
    });
    LoadError {
        row: line.and_then(|line| line.checked_sub(1)),
        column: report
            .column
            .clone()
            .or_else(|| named.map(|column| column.name.clone())),
        error: Box::new(report.into_error()),
    }
}
