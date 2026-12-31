//! What a driver reports when something went wrong.

use serde::{Deserialize, Serialize};

/// An error from a database or from the way to it. It must never contain a password. Its texts
/// can contain values from the database, so they don't belong in a log; `kind` and `code` do.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[error("{message}")]
pub struct Error {
    pub kind: ErrorKind,
    /// The code of the database, such as `42P01` or `ORA-00942`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Where in the statement, in characters (not bytes), counted from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorKind {
    /// No answer from the host: unknown name, refused, or no reply in time.
    Unreachable,
    /// The SSH server on the way to the database can't be reached, isn't known, or refuses the
    /// user.
    Tunnel,
    /// The database refused the user or password.
    Authentication,
    /// No agreement on TLS, or a certificate that isn't trusted.
    Tls,
    /// The server answers, but the database doesn't exist there.
    NoDatabase,
    /// The profile can't work as it is, for example because the host is missing.
    Profile,
    /// The database refused the statement.
    Statement,
    /// The text holds more than one statement. Nothing was run.
    SeveralStatements,
    /// A write in a session that may only read.
    ReadOnly,
    /// Querent or the driver can't do this.
    Unsupported,
    /// The object asked for doesn't exist.
    NotFound,
    Cancelled,
    Timeout,
    /// The connection broke. Whether the statement took effect is unknown.
    Lost,
    /// A mistake in Querent.
    Internal,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            code: None,
            message: message.into(),
            detail: None,
            hint: None,
            position: None,
        }
    }

    pub fn code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn position(mut self, position: usize) -> Self {
        self.position = Some(position);
        self
    }

    /// For what a session reports, which is there and signed in. A function in the database can
    /// fail with any code and a text of its own. If a driver takes the kind from the code, that
    /// text would look like an explanation of Querent why there is no connection.
    pub fn while_connected(mut self) -> Self {
        if matches!(
            self.kind,
            ErrorKind::Tunnel
                | ErrorKind::Unreachable
                | ErrorKind::Authentication
                | ErrorKind::Tls
                | ErrorKind::NoDatabase
        ) {
            self.kind = ErrorKind::Statement;
        }
        self
    }
}
