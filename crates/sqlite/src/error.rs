//! Turns what SQLite reports into errors of Querent.

use querent_core::{Error, ErrorKind};
use rusqlite::ffi::{self, ErrorCode};

const LOCKED: &str = "the database is locked: another program is writing to it, or has a \
                      transaction open";

/// `statement` is the text that was prepared, to count the position in characters.
pub fn from_sqlite(error: rusqlite::Error, statement: &str) -> Error {
    let (code, message, offset) = match error {
        rusqlite::Error::SqliteFailure(code, message) => {
            let message =
                message.unwrap_or_else(|| ffi::code_to_str(code.extended_code.get()).into());
            (Some(code), message, None)
        }
        rusqlite::Error::SqlInputError {
            error, msg, offset, ..
        } => (Some(error), msg, usize::try_from(offset).ok()),
        rusqlite::Error::MultipleStatement => return several(),
        other => (None, other.to_string(), None),
    };
    let Some(code) = code else {
        return Error::new(ErrorKind::Statement, message);
    };
    let primary = code.extended_code.get() & 0xff;
    let mut result = match code.code {
        // In WAL mode. No waiting helps: what the transaction has read is no longer true.
        ErrorCode::DatabaseBusy if code.extended_code.get() == ffi::SQLITE_BUSY_SNAPSHOT => {
            let message = "another program has written to the database since this transaction \
                           read it, so the transaction can't write any more";
            Error::new(ErrorKind::Statement, message)
                .hint("Run `rollback`, then the whole transaction again")
        }
        ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => {
            Error::new(ErrorKind::Statement, LOCKED)
                .detail(message)
                .hint("Try again when the other program is done")
        }
        ErrorCode::ReadOnly => Error::new(ErrorKind::ReadOnly, message),
        ErrorCode::AuthorizationForStatementDenied => Error::new(ErrorKind::ReadOnly, message),
        ErrorCode::OperationInterrupted => Error::new(ErrorKind::Cancelled, message),
        ErrorCode::NotADatabase => Error::new(ErrorKind::NoDatabase, message)
            .hint("The file isn't a SQLite database, or it is encrypted"),
        ErrorCode::DatabaseCorrupt => Error::new(ErrorKind::Statement, message)
            .hint("The file is damaged. `pragma integrity_check` says where"),
        // What the parser says when parentheses, `case` and the like are too deep.
        _ if message == "Recursion limit" => Error::new(
            ErrorKind::Statement,
            "the statement is nested too deeply for SQLite",
        )
        .detail(message),
        _ => Error::new(ErrorKind::Statement, message),
    };
    result = result.code(code_name(primary));
    if let Some(offset) = offset
        && let Some(before) = statement.get(..offset)
    {
        result = result.position(before.chars().count());
    }
    result
}

pub fn several() -> Error {
    Error::new(
        ErrorKind::SeveralStatements,
        "the text holds more than one statement. Run one at a time",
    )
}

pub fn internal(message: &str) -> Error {
    Error::new(ErrorKind::Internal, message)
}

fn code_name(primary: i32) -> &'static str {
    match primary {
        ffi::SQLITE_ERROR => "SQLITE_ERROR",
        ffi::SQLITE_PERM => "SQLITE_PERM",
        ffi::SQLITE_BUSY => "SQLITE_BUSY",
        ffi::SQLITE_LOCKED => "SQLITE_LOCKED",
        ffi::SQLITE_NOMEM => "SQLITE_NOMEM",
        ffi::SQLITE_READONLY => "SQLITE_READONLY",
        ffi::SQLITE_INTERRUPT => "SQLITE_INTERRUPT",
        ffi::SQLITE_IOERR => "SQLITE_IOERR",
        ffi::SQLITE_CORRUPT => "SQLITE_CORRUPT",
        ffi::SQLITE_FULL => "SQLITE_FULL",
        ffi::SQLITE_CANTOPEN => "SQLITE_CANTOPEN",
        ffi::SQLITE_TOOBIG => "SQLITE_TOOBIG",
        ffi::SQLITE_CONSTRAINT => "SQLITE_CONSTRAINT",
        ffi::SQLITE_MISMATCH => "SQLITE_MISMATCH",
        ffi::SQLITE_AUTH => "SQLITE_AUTH",
        ffi::SQLITE_NOTADB => "SQLITE_NOTADB",
        _ => "SQLITE",
    }
}
