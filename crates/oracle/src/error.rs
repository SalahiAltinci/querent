//! From the errors of the server to those of Querent.

use querent_core::{Error, ErrorKind, Notice};

use crate::{call::ServerError, words::char_position};

pub const CANCELLED: &str = "ORA-01013";
/// A table was changed at about the time when the read-only transaction began.
pub const CHANGED_JUST_NOW: &str = "ORA-01466";
/// Read-only transactions, sessions, users and databases.
pub const READ_ONLY: [&str; 4] = ["ORA-01456", "ORA-16000", "ORA-28193", "ORA-28194"];
/// The server ends the session with these.
pub const LAST_WORDS: [&str; 8] = [
    "ORA-00028",
    "ORA-01012",
    "ORA-01041",
    "ORA-02396",
    "ORA-02399",
    "ORA-03113",
    "ORA-03114",
    "ORA-03135",
];
/// Also what comes when the current schema is set to one that doesn't exist.
pub const NO_SUCH_USER: &str = "ORA-01435";
/// How the server says that a query has no more rows.
pub const NO_MORE_ROWS: u32 = 1403;

pub fn notice(severity: &str, message: impl Into<String>) -> Notice {
    Notice {
        severity: severity.to_owned(),
        code: None,
        message: message.into(),
        detail: None,
        hint: None,
    }
}

/// Without a place in the statement. PL/SQL can fail with any of these numbers, so what they
/// say about the session is not known before `Server::judge` has looked.
pub fn plain(error: &ServerError) -> Error {
    let code = format!("ORA-{:05}", error.number);
    let mut lines = error.text.lines();
    if is_cancelled(error) && error.number != 1013 {
        lines.next();
        return plain(&ServerError {
            number: 1013,
            offset: 0,
            text: lines.collect::<Vec<_>>().join("\n"),
        });
    }
    let first = lines.next().unwrap_or_default();
    let message = first
        .strip_prefix(&code)
        .map_or(first, |rest| rest.trim_start_matches(':').trim_start());
    // Of a block that doesn't compile, the first line only says where.
    let message = match message.strip_suffix(':').filter(|_| error.number == 6550) {
        Some(place) => lines
            .next()
            .map_or(place.to_owned(), |reason| format!("{reason} ({place})")),
        None => message.to_owned(),
    };
    let (help, detail): (Vec<_>, Vec<_>) = lines.partition(|line| line.starts_with("Help: "));
    let mut result = Error::new(ErrorKind::Statement, message).code(code);
    if !detail.is_empty() {
        result = result.detail(detail.join("\n"));
    }
    // Whichever command was the one too many, also one of the driver's own.
    if error.number == 1000 {
        result = result.hint(
            "This session has too many open cursors, and a new one begins without them. In \
             Neovim, `:Querent disconnect` and then `:Querent connect` begin one.",
        );
    } else if let Some(help) = help.first() {
        result = result.hint((*help).to_owned());
    }
    result
}

/// For a statement of the caller, with the place in it.
pub fn of_statement(error: &ServerError, text: &str) -> Error {
    let mut result = plain(error);
    result.position = position(error, text);
    if result.hint.is_none() {
        result.hint = advice(error, text).map(str::to_owned);
    }
    result
}

/// Also when the server was busy with a statement of its own, such as looking up a name.
pub fn is_cancelled(error: &ServerError) -> bool {
    error.number == 1013 || error.number == 604 && error.text.contains("\nORA-01013:")
}

fn position(error: &ServerError, text: &str) -> Option<usize> {
    // Errors in PL/SQL have a line and a column instead.
    if let Some(offset) = line_and_column(&error.text).and_then(|(line, column)| {
        let start = line_start(text, line)?;
        let characters = text[start..].chars().take(column.checked_sub(1)?);
        Some(start + characters.map(char::len_utf8).sum::<usize>())
    }) {
        return Some(char_position(text, offset));
    }
    // Zero also stands for a place that isn't known. Only this error is about the first word.
    (error.offset > 0 && error.offset <= text.len() || error.number == 900)
        .then(|| char_position(text, error.offset))
}

/// From a text such as `ORA-06550: line 2, column 7:`.
fn line_and_column(text: &str) -> Option<(usize, usize)> {
    let rest = text.strip_prefix("ORA-06550: line ")?;
    let (line, rest) = rest.split_once(", column ")?;
    let column = rest.split(':').next()?;
    Some((line.parse().ok()?, column.trim().parse().ok()?))
}

/// Where a line begins, counted from 1.
pub fn line_start(text: &str, line: usize) -> Option<usize> {
    match line.checked_sub(2) {
        None => Some(0),
        Some(before) => text.match_indices('\n').nth(before).map(|(at, _)| at + 1),
    }
}

fn advice(error: &ServerError, text: &str) -> Option<&'static str> {
    let word = text.split_whitespace().next()?.to_ascii_lowercase();
    match (error.number, word.as_str()) {
        (900, "exec" | "execute") => Some(
            "`exec` is a command of SQL*Plus. Put the call between `begin` and `end` instead, \
             such as `begin p(1); end;`.",
        ),
        (900, "desc" | "describe") => Some(
            "`desc` is a command of SQL*Plus. The catalog of the connection shows the columns.",
        ),
        (922, "set") => Some(
            "Settings such as `set serveroutput on` belong to SQL*Plus. Querent always shows \
             what `dbms_output` prints.",
        ),
        (29481, _) => Some(
            "Querent can't show what `dbms_sql.return_result` returns. Print it with \
             `dbms_output`, or put the query into a function and select from that.",
        ),
        (1008, _) => {
            Some("The statement has variables such as `:a`, for which there are no values.")
        }
        _ => None,
    }
}

/// For an error that came instead of a session.
pub fn of_login(error: &ServerError) -> Error {
    let kind = match error.number {
        // Wrong password, no right to connect, locked, expired, and similar ones.
        1005 | 1017 | 1045 | 28000..=28003 | 28009 | 28040 => ErrorKind::Authentication,
        _ => ErrorKind::Unreachable,
    };
    let mut result = plain(error);
    result.kind = kind;
    if error.number == 28040 {
        result = result.hint(
            "The server accepts only older or newer ways to check a password than Querent has.",
        );
    }
    result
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

#[cfg(test)]
mod tests {
    use super::*;

    fn error(number: u32, offset: usize, text: &str) -> ServerError {
        ServerError {
            number,
            offset,
            text: text.to_owned(),
        }
    }

    #[test]
    fn the_parts_of_a_message_are_told_apart() {
        let text = "ORA-20001: broken\nORA-06512: at line 3\nHelp: https://docs.oracle.com/x";
        let result = plain(&error(20001, 0, text));
        assert_eq!(result.message, "broken");
        assert_eq!(result.code.as_deref(), Some("ORA-20001"));
        assert_eq!(result.detail.as_deref(), Some("ORA-06512: at line 3"));
        assert_eq!(
            result.hint.as_deref(),
            Some("Help: https://docs.oracle.com/x")
        );
        assert_eq!(result.position, None);
    }

    #[test]
    fn a_request_to_cancel_can_be_inside_of_another_error() {
        let text = "ORA-00604: Error at recursive SQL level 1.\nORA-01013: User requested cancel.";
        let result = plain(&error(604, 0, text));
        assert_eq!(result.code.as_deref(), Some(CANCELLED));
        assert_eq!(result.message, "User requested cancel.");
        let other = "ORA-00604: Error at recursive SQL level 1.\nORA-00942: no table";
        assert_eq!(plain(&error(604, 0, other)).code.unwrap(), "ORA-00604");
    }

    #[test]
    fn positions_count_characters() {
        let text = "select 'ä', nope from dual";
        let result = of_statement(&error(904, 13, "ORA-00904: x"), text);
        assert_eq!(result.position, Some(12));
        let block = "begin\n  äp;\n  nope;\nend;";
        let plsql = "ORA-06550: line 3, column 3:\nPLS-00201: identifier 'NOPE'";
        let result = of_statement(&error(6550, 0, plsql), block);
        assert_eq!(result.position, Some(14));
        let message = "PLS-00201: identifier 'NOPE' (line 3, column 3)";
        assert_eq!(result.message, message);
    }

    #[test]
    fn whoever_has_too_many_open_cursors_learns_the_way_out() {
        let error = error(1000, 0, "ORA-01000: x\nHelp: https://docs.oracle.com/x");
        let own = not_run(plain(&error));
        for result in [of_statement(&error, "select 1 from dual"), own] {
            assert!(result.hint.unwrap().contains(":Querent disconnect"));
        }
    }

    #[test]
    fn a_position_outside_of_the_statement_is_left_out() {
        assert_eq!(of_statement(&error(904, 99, "x"), "select").position, None);
        let plsql = error(6550, 0, "ORA-06550: line 9, column 3:");
        assert_eq!(of_statement(&plsql, "begin").position, None);
        let plsql = error(6550, 0, "ORA-06550: line 0, column 0:");
        assert_eq!(of_statement(&plsql, "begin").position, None);
    }
}
