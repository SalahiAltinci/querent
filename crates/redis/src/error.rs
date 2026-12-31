//! The errors of the server and of the way to it.

use querent_core::{Error, ErrorKind};

/// An error reply. Its first word is a code, such as `WRONGTYPE`.
pub fn server(message: &str) -> Error {
    let code = message.split(' ').next().unwrap_or_default();
    let kind = match code {
        "NOAUTH" | "WRONGPASS" => ErrorKind::Authentication,
        "READONLY" => ErrorKind::ReadOnly,
        _ => ErrorKind::Statement,
    };
    let error = Error::new(kind, message);
    if !code.is_empty() && code.chars().all(|c| c.is_ascii_uppercase()) {
        error.code(code)
    } else {
        error
    }
}

pub fn lost(what: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorKind::Lost,
        format!(
            "the connection to Redis broke: {what}. Whether the command took effect is unknown"
        ),
    )
}

pub fn protocol(what: &str) -> Error {
    Error::new(
        ErrorKind::Lost,
        format!("the server doesn't speak the protocol of Redis: {what}"),
    )
}
