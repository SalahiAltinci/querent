//! Turns the errors of the server into those of Querent.

use querent_core::{Error, ErrorKind};

use crate::wire::Reader;

pub const INTERRUPTED: &str = "1317";
/// `max_execution_time` of MySQL and `max_statement_time` of MariaDB.
pub const TOO_LONG: [&str; 2] = ["3024", "1969"];

/// From a packet that begins with `0xff`.
pub fn server_error(packet: &[u8]) -> Error {
    let mut reader = Reader::new(packet.get(1..).unwrap_or_default());
    let code = reader.u16().unwrap_or_default();
    let mut message = reader.rest();
    // `#42000` in front of the text, which errors before the handshake don't have.
    if message.first() == Some(&b'#') && message.len() >= 6 {
        message = &message[6..];
    }
    let kind = match code {
        1045 | 1251 | 1698 | 1820 | 1862 | 3118 => ErrorKind::Authentication,
        1044 | 1049 => ErrorKind::NoDatabase,
        1290 | 1792 | 1836 => ErrorKind::ReadOnly,
        1317 => ErrorKind::Cancelled,
        1969 | 3024 => ErrorKind::Timeout,
        _ => ErrorKind::Statement,
    };
    Error::new(kind, String::from_utf8_lossy(message)).code(code.to_string())
}

/// Where in the statement a syntax error is. The server only says what follows, and in which
/// line: `... near 'from t' at line 3`.
pub fn locate(mut error: Error, statement: &str) -> Error {
    if error.code.as_deref() != Some("1064") {
        return error;
    }
    let Some(position) = position(&error.message, statement) else {
        return error;
    };
    let before: String = statement.chars().take(position).collect();
    // The connection doesn't allow a second statement, so the server sees a mistake there.
    if before.trim_end().ends_with(';') && position < statement.chars().count() {
        error.kind = ErrorKind::SeveralStatements;
        error.detail = Some(std::mem::replace(
            &mut error.message,
            "only one statement can run at a time".to_owned(),
        ));
    }
    error.position(position)
}

fn position(message: &str, statement: &str) -> Option<usize> {
    let (_, rest) = message.split_once("near '")?;
    let (near, line) = rest.rsplit_once("' at line ")?;
    let line: usize = line.trim().parse().ok()?;
    let start: usize = statement
        .split_inclusive('\n')
        .take(line.checked_sub(1)?)
        .map(str::len)
        .sum();
    let found = if near.is_empty() {
        statement.len()
    } else {
        start + statement.get(start..)?.find(near)?
    };
    Some(statement.get(..found)?.chars().count())
}

/// An error of one of the driver's own commands, which has kept the statement from running.
pub fn not_run(mut error: Error) -> Error {
    if error.kind != ErrorKind::Lost {
        error.detail = Some("The statement was not run.".to_owned());
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syntax(near: &str, line: usize) -> Error {
        let message = format!("You have an error near '{near}' at line {line}");
        Error::new(ErrorKind::Statement, message).code("1064")
    }

    #[test]
    fn a_syntax_error_has_the_position_in_characters() {
        let error = locate(syntax("frm t", 2), "select 'é'\nfrm t");
        assert_eq!(error.position, Some(11));
        assert_eq!(locate(syntax("", 1), "select").position, Some(6));
    }

    #[test]
    fn a_second_statement_is_named_as_that() {
        let error = locate(syntax("select 2", 1), "select 1; select 2");
        assert_eq!(error.kind, ErrorKind::SeveralStatements);
        assert_eq!(error.position, Some(10));
    }
}
