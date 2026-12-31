//! From the messages of the server to the errors and notices of Querent.

use fallible_iterator::FallibleIterator;
use postgres_protocol::message::backend::ErrorFields;
use querent_core::{Error, ErrorKind, Notice};

use crate::wire::decode;

pub const CANCELLED: &str = "57014";

/// An error or notice as the server sent it.
#[derive(Default)]
pub struct Report {
    severity: String,
    /// Not translated, unlike `severity`. Since PostgreSQL 9.6.
    severity_code: String,
    pub code: String,
    message: String,
    detail: Option<String>,
    hint: Option<String>,
    /// In characters, counted from 1.
    position: Option<usize>,
    /// Where it has happened, in words, such as `COPY orders, line 3, column id: "x"`.
    pub context: String,
    pub column: Option<String>,
    /// The function in the source code of the server.
    routine: String,
}

impl Report {
    pub fn read(mut fields: ErrorFields<'_>) -> Self {
        let mut report = Self::default();
        // A field that can't be read ends the list. What came before is still worth showing.
        let mut garbled = false;
        while let Ok(Some(field)) = fields.next() {
            // Before the session has begun, the server writes in an encoding of its own.
            let text = decode(field.value_bytes(), &mut garbled).into_owned();
            match field.type_() {
                b'S' => report.severity = text,
                b'V' => report.severity_code = text,
                b'C' => report.code = text,
                b'M' => report.message = text,
                b'D' => report.detail = Some(text),
                b'H' => report.hint = Some(text),
                b'P' => report.position = text.parse().ok(),
                b'W' => report.context = text,
                b'c' => report.column = Some(text),
                b'R' => report.routine = text,
                _ => {}
            }
        }
        if garbled {
            let note = "Characters in this message that are not UTF-8 are shown as \u{fffd}.";
            let detail = report.detail.take();
            report.detail = Some(detail.map_or(note.to_owned(), |text| format!("{text}\n{note}")));
        }
        report
    }

    /// The server ends the connection after such an error.
    pub fn is_fatal(&self) -> bool {
        let severity = match self.severity_code.as_str() {
            "" => &self.severity,
            code => code,
        };
        matches!(severity, "FATAL" | "PANIC")
    }

    pub fn into_error(self) -> Error {
        let kind = match self.code.as_str() {
            // The only way to refuse a text with several statements, and the only use of this
            // code in that function. The message can be in any language.
            "42601" if self.routine == "exec_parse_message" => ErrorKind::SeveralStatements,
            // The setting `statement_timeout` uses the same code as a request to cancel.
            CANCELLED if self.message.contains("statement timeout") => ErrorKind::Timeout,
            CANCELLED => ErrorKind::Cancelled,
            "25006" => ErrorKind::ReadOnly,
            _ => ErrorKind::Statement,
        };
        let message = match kind {
            ErrorKind::SeveralStatements => {
                "this text holds more than one statement, and only one can run at a time. Nothing \
                 was run"
                    .to_owned()
            }
            _ => self.message,
        };
        Error {
            kind,
            code: Some(self.code).filter(|code| !code.is_empty()),
            message,
            detail: self.detail,
            hint: self.hint,
            position: self.position.and_then(|position| position.checked_sub(1)),
        }
    }

    pub fn into_notice(self) -> Notice {
        Notice {
            severity: self.severity,
            code: Some(self.code).filter(|code| !code.is_empty()),
            message: self.message,
            detail: self.detail,
            hint: self.hint,
        }
    }

    /// For an error that came instead of a session.
    pub fn into_connect_error(self) -> Error {
        let kind = match self.code.as_str() {
            "28P01" | "28000" => ErrorKind::Authentication,
            // The second one: the user may not connect to this database.
            "3D000" | "42501" => ErrorKind::NoDatabase,
            // PgBouncer has one code for everything, and never translates its messages.
            "08P01" if self.message.contains("authentication failed") => ErrorKind::Authentication,
            "08P01" if self.message.contains("no such database") => ErrorKind::NoDatabase,
            // Too many connections, starting up, shutting down and so on.
            _ => ErrorKind::Unreachable,
        };
        Error {
            kind,
            position: None,
            ..self.into_error()
        }
    }
}

/// For errors before the statement of the caller has begun.
pub fn not_run(error: Error) -> Error {
    match error.kind {
        ErrorKind::Lost => Error {
            message: format!("{}. The statement was not run", error.message),
            ..error
        },
        _ => error,
    }
}
