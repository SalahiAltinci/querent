//! A statement in a few words, for a place that has no room for all of it.

use querent_core::DatabaseKind;

use crate::{Dialect, token::Lexer};

/// The statement on one line and without its comments, which run nothing and could stand in front
/// of what does. What MySQL runs although it looks like a comment stays.
pub fn on_one_line(statement: &str, kind: DatabaseKind) -> String {
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(dialect) = Dialect::of(kind) else {
        return words(statement);
    };
    // Whether a backslash belongs to a quote is a setting of the server. With the other one, what
    // looks like a comment here can be a part that runs.
    if statement.contains('\\') {
        return words(statement);
    }
    let mut lexer = Lexer::new(statement, 0, dialect);
    let mut line = String::new();
    let mut end = 0;
    while let Some(token) = lexer.next() {
        if token.is_comment() {
            continue;
        }
        if token.start > end && !line.is_empty() {
            line.push(' ');
        }
        line += &words(&statement[token.start..token.end]);
        end = token.end;
    }
    line
}

/// What a statement begins with: `update`, or `drop table`. Empty when that is no word.
pub fn first_words(statement: &str, kind: DatabaseKind) -> String {
    let line = on_one_line(statement, kind).to_lowercase();
    let mut words = line
        .split(' ')
        .take_while(|word| word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    let first = words.next().unwrap_or_default();
    match words.next() {
        Some(second) if matches!(first, "create" | "alter" | "drop") => {
            format!("{first} {second}")
        }
        _ => first.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis};

    use super::*;

    #[test]
    fn a_comment_does_not_hide_what_runs() {
        for (kind, statement, expected) in [
            (
                Postgres,
                "update /* only\none row */ orders -- where id = 1\n  set\tstatus = 1",
                "update orders set status = 1",
            ),
            (Mysql, "delete /*! from */ t # x", "delete /*! from */ t"),
            (Oracle, "delete/**/t", "delete t"),
            (
                Postgres,
                "insert into t values ('a  /* b */')",
                "insert into t values ('a /* b */')",
            ),
            // The server may see the end of the text at another place.
            (
                Mysql,
                "update t set a = '\\' /* ', b = 2 -- */",
                "update t set a = '\\' /* ', b = 2 -- */",
            ),
            (Redis, "set  a\t1", "set a 1"),
        ] {
            assert_eq!(on_one_line(statement, kind), expected);
        }
    }

    #[test]
    fn the_first_words_name_what_a_statement_does() {
        for (statement, expected) in [
            ("DELETE from orders", "delete"),
            ("/* x */ Drop /* y */ TABLE orders", "drop table"),
            ("truncate orders", "truncate"),
            ("(select 1)", ""),
            ("", ""),
        ] {
            assert_eq!(first_words(statement, Postgres), expected);
        }
    }
}
