//! A statement as the server cuts it into words, as far as the driver is sure of it. It tells
//! what the driver has to treat differently, and which statements a read-only connection runs.
//!
//! The database is what prevents writes, but a read-only transaction of MySQL can be left, so
//! whatever this doesn't fully understand is refused there.

/// Something in a statement that is neither a blank nor a comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// In lower case.
    Word(String),
    /// Between `'`, `"` or `` ` ``, which is the mark. In lower case.
    Quoted(char, String),
    Symbol(char),
}

/// What could mean something else to the server: a comment that it may run, a character that may
/// be a blank there, a quote that may end elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unclear;

/// The blanks of the server with `utf8mb4`, found by trying all bytes on MySQL and MariaDB. Other
/// character sets have more, all outside of ASCII.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}')
}

pub fn tokens(statement: &str) -> impl Iterator<Item = Result<Token, Unclear>> {
    let mut rest = statement;
    std::iter::from_fn(move || {
        let token = next(&mut rest);
        if token == Some(Err(Unclear)) {
            rest = "";
        }
        token
    })
}

fn next(rest: &mut &str) -> Option<Result<Token, Unclear>> {
    loop {
        *rest = rest.trim_start_matches(is_blank);
        // `--` begins a comment before a blank or a control character, and else is two minuses.
        let dashes = rest.strip_prefix("--").is_some_and(|after| {
            after
                .chars()
                .next()
                .is_none_or(|c| c == ' ' || c.is_ascii_control())
        });
        if dashes || rest.starts_with('#') {
            *rest = rest.split_once('\n').map_or("", |(_, after)| after);
        } else if let Some(comment) = rest.strip_prefix("/*") {
            // `/*!` and `/*M!` run, depending on the version of the server.
            if comment.starts_with('!') || comment.to_ascii_lowercase().starts_with("m!") {
                return Some(Err(Unclear));
            }
            let Some((_, after)) = comment.split_once("*/") else {
                return Some(Err(Unclear));
            };
            *rest = after;
        } else {
            break;
        }
    }
    let first = rest.chars().next()?;
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let token = match first {
        // `$$` quotes a text in newer versions.
        '$' => return Some(Err(Unclear)),
        '\'' | '"' | '`' => {
            let Some((content, after)) = rest[1..].split_once(first) else {
                return Some(Err(Unclear));
            };
            // Whether it escapes the quote depends on `sql_mode`.
            if first != '`' && content.contains('\\') {
                return Some(Err(Unclear));
            }
            *rest = after;
            // A doubled quote makes two of these, one after the other.
            Token::Quoted(first, content.to_lowercase())
        }
        '@' | '.' | ',' | '=' | ':' | '(' | ')' | '+' | '-' | '*' | '/' | '%' | '<' | '>' | '!'
        | '&' | '|' | '^' | '~' | '?' | ';' => {
            *rest = &rest[1..];
            Token::Symbol(first)
        }
        c if is_word(c) => {
            let end = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            let word = rest[..end].to_ascii_lowercase();
            *rest = &rest[end..];
            Token::Word(word)
        }
        // Also everything outside of ASCII, and brackets, which quote names in MariaDB.
        _ => return Some(Err(Unclear)),
    };
    Some(Ok(token))
}

/// The word that a statement begins with, behind any parentheses.
pub fn first_word(statement: &str) -> Option<String> {
    let token = tokens(statement).find(|token| *token != Ok(Token::Symbol('(')));
    match token {
        Some(Ok(Token::Word(word))) => Some(word),
        _ => None,
    }
}

/// Whether a statement can run in a transaction of the driver without getting out of it, and
/// changes no setting of the server. A list of what is allowed, because MariaDB runs whole
/// programs as one statement, which can begin with `if`, `while` or a label.
pub fn only_reads(statement: &str) -> bool {
    let mut tokens = tokens(statement);
    let mut token = tokens.next();
    let mut parentheses = false;
    while token == Some(Ok(Token::Symbol('('))) {
        parentheses = true;
        token = tokens.next();
    }
    let Some(Ok(Token::Word(first))) = token else {
        return false;
    };
    match &*first {
        // Nothing that could follow gets out.
        "select" | "with" | "values" | "table" => true,
        _ if parentheses => false,
        "show" | "describe" | "desc" | "explain" | "use" | "commit" | "rollback" | "savepoint"
        | "release" | "do" | "help" | "kill" | "handler" | "checksum" => true,
        // MariaDB runs what follows. `analyze table` writes statistics.
        "analyze" => match tokens.next() {
            Some(Ok(Token::Word(second))) => !matches!(
                &*second,
                "table" | "tables" | "local" | "no_write_to_binlog"
            ),
            Some(Ok(Token::Symbol('('))) => true,
            _ => false,
        },
        "begin" | "start" | "set" => {
            let Ok(mut all) = tokens.collect::<Result<Vec<_>, _>>() else {
                return false;
            };
            if all.last() == Some(&Token::Symbol(';')) {
                all.pop();
            }
            match &*first {
                "begin" => matches!(words(&all).as_deref(), Some([] | ["work"])),
                "start" => starts_reading(&all),
                _ => sets_only_the_session(&all),
            }
        }
        _ => false,
    }
}

/// The words, if there is nothing else.
fn words(tokens: &[Token]) -> Option<Vec<&str>> {
    tokens
        .iter()
        .map(|token| match token {
            Token::Word(word) => Some(&**word),
            _ => None,
        })
        .collect()
}

/// `start transaction` without `read write`.
fn starts_reading(tokens: &[Token]) -> bool {
    let [Token::Word(first), options @ ..] = tokens else {
        return false;
    };
    first == "transaction"
        && (options.is_empty()
            || options
                .split(|token| *token == Token::Symbol(','))
                .all(|option| {
                    matches!(
                        words(option).as_deref(),
                        Some(["read", "only"] | ["with", "consistent", "snapshot"])
                    )
                }))
}

/// Names that no part of a `set` may have, however they are quoted: they change the server, the
/// rights of the user, or whether the next transaction can write.
const NEVER: [&str; 7] = [
    "global",
    "persist",
    "persist_only",
    "password",
    "statement",
    "transaction_read_only",
    "tx_read_only",
];

/// The forms of `set` that change the session and nothing else.
fn sets_only_the_session(tokens: &[Token]) -> bool {
    let forbidden = tokens.iter().any(|token| match token {
        Token::Word(name) | Token::Quoted('`' | '"', name) => NEVER.contains(&&**name),
        _ => false,
    });
    if forbidden {
        return false;
    }
    let rest = match tokens {
        [Token::Word(scope), rest @ ..] if scope == "session" || scope == "local" => rest,
        _ => tokens,
    };
    let plain = |tokens: &[Token]| {
        tokens.iter().all(|token| {
            matches!(
                token,
                Token::Word(_) | Token::Quoted(..) | Token::Symbol(',' | '@' | '%')
            )
        })
    };
    match rest {
        // Its commas separate characteristics.
        [Token::Word(word), characteristics @ ..] if word == "transaction" => {
            plain(characteristics) && !characteristics.contains(&Token::Word("write".to_owned()))
        }
        [Token::Word(word), roles @ ..] if word == "role" => plain(roles),
        _ => assignments(tokens),
    }
}

/// `set a = 1, @b = 2, names utf8mb4`
fn assignments(tokens: &[Token]) -> bool {
    let mut depth = 0u32;
    let mut start = 0;
    for (at, token) in tokens.iter().enumerate() {
        match token {
            Token::Symbol('(') => depth += 1,
            Token::Symbol(')') if depth == 0 => return false,
            Token::Symbol(')') => depth -= 1,
            Token::Symbol(';') => return false,
            Token::Symbol(',') if depth == 0 => {
                if !assignment(&tokens[start..at]) {
                    return false;
                }
                start = at + 1;
            }
            _ => {}
        }
    }
    depth == 0 && assignment(&tokens[start..])
}

fn assignment(tokens: &[Token]) -> bool {
    use Token::{Quoted, Symbol, Word};
    let is =
        |token: &Token, words: &[&str]| matches!(token, Word(word) if words.contains(&&**word));
    let scope = |token: &Token| is(token, &["session", "local"]);
    match tokens {
        [first, rest @ ..] if is(first, &["names", "charset"]) => charset(rest),
        [first, second, rest @ ..] if is(first, &["character"]) && is(second, &["set"]) => {
            charset(rest)
        }
        _ => {
            let value = match tokens {
                [
                    Symbol('@'),
                    Symbol('@'),
                    first,
                    Symbol('.'),
                    Word(_),
                    value @ ..,
                ] if scope(first) => value,
                [
                    Symbol('@'),
                    Symbol('@'),
                    Word(_) | Quoted('`', _),
                    value @ ..,
                ] => value,
                [Symbol('@'), Word(_) | Quoted(..), value @ ..] => value,
                // Behind the name of the scope, or without one.
                [first, Word(name) | Quoted('`', name), value @ ..] if scope(first) => {
                    if name == "default" {
                        return false;
                    }
                    value
                }
                // `set default role` changes the user. A name with a dot can belong to the
                // server, as `hot.key_buffer_size` does, and doesn't match here.
                [Word(name) | Quoted('`', name), value @ ..] if name != "default" => value,
                _ => return false,
            };
            matches!(
                value,
                [Symbol('='), _, ..] | [Symbol(':'), Symbol('='), _, ..]
            )
        }
    }
}

/// `utf8mb4`, `default`, `utf8mb4 collate utf8mb4_bin`
fn charset(tokens: &[Token]) -> bool {
    let name = |token: &Token| matches!(token, Token::Word(_) | Token::Quoted(..));
    match tokens {
        [first] => name(first),
        [first, Token::Word(collate), second] => {
            name(first) && collate == "collate" && name(second)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blanks_and_comments_dont_hide_the_first_word() {
        for text in [
            "call p()",
            "\u{b}\u{c}\r\n\tcall p()",
            "  /* a */ CALL p()",
            "-- a\ncall p()",
            "--\u{1}a\ncall p()",
            "--\u{7f}\ncall p()",
            "# a\n# b\ncall p()",
            "((call p()",
        ] {
            assert_eq!(first_word(text).as_deref(), Some("call"), "{text:?}");
        }
        for text in [
            "/*! call p() */",
            "/*!99999 select */ call p()",
            "/*M! x */ call p()",
            "/*m! x */ call p()",
            "--1",
            "\u{a0}select 1",
            "\u{1}select 1",
            "\0",
        ] {
            assert_eq!(first_word(text), None, "{text:?}");
        }
    }

    #[test]
    fn only_known_forms_count_as_reading() {
        for text in [
            "select 1",
            "(select 1) union (select 2)",
            "\u{b}select\u{b}'a\\b'",
            "analyze select 1",
            "begin",
            "BEGIN WORK;",
            "start transaction",
            "start transaction with consistent snapshot, read only",
            "set @a = 1",
            "set @a := concat('global', ','), @b = (select 2), autocommit = 0",
            "set session sql_mode = 'ANSI', @@session.time_zone = '+00:00'",
            "set @@max_join_size = 100, local sort_buffer_size = 100000",
            "set names utf8mb4 collate utf8mb4_general_ci",
            "set character set default",
            "set session transaction isolation level read committed, read only",
            "set role none",
            "set @name = 'Jürgen'",
        ] {
            assert!(only_reads(text), "{text:?}");
        }
        for text in [
            "call p()",
            "insert into t values (1)",
            "prepare p from 'select 1'",
            "execute immediate 'select 1'",
            "if 1 then select 1; end if",
            "x: begin select 1; end",
            "(set @a = 1)",
            "analyze table t",
            "analyze /*! table */ t",
            "start replica",
            "start transaction read write",
            "set statement max_statement_time = 0 for select 1",
            "set global max_connections = 1000",
            "SET PERSIST max_connections = 1000",
            "set persist_only max_connections = 1000",
            "set @@global.max_connections = 1000",
            "set @@GLOBAL . max_connections = 1000",
            "set @@persist.max_connections = 1000",
            "set @@persist_only.max_connections = 1000",
            "set @@`global`.max_connections = 1000",
            "set @a = 1, global max_connections = 1000",
            "set @a = (select 1), @@global.max_connections = 1000",
            "set session sql_mode = '', persist max_connections = 1000",
            "set/**/global max_connections = 1000",
            "set /*! global */ max_connections = 1000",
            "set @a = 'x\\', global max_connections = 1000 -- '",
            "set @a = [\"], global max_connections = 1000, @b = [\"]",
            "set @a = $$'$$, global max_connections = 1000, @b = $$'$$",
            "set hot.key_buffer_size = 1000",
            "set password = 'x'",
            "set password for current_user() = 'x'",
            "set @a = 1, password = 'x'",
            "set default role all to current_user()",
            "set session default role all",
            "set session transaction read write",
            "set transaction_read_only = 0",
            "set @@session.tx_read_only = 0",
            "set @a = 1; set @b = 2",
            "set @a = 1)",
            "set\u{a0}@a = 1",
        ] {
            assert!(!only_reads(text), "{text:?}");
        }
        // Each blank and comment, in each place where a block or a setting could hide.
        for blank in [
            " ",
            "\t",
            "\n",
            "\r",
            "\u{b}",
            "\u{c}",
            "/**/",
            "/*!*/",
            "/*M! */",
            "#\n",
            "-- \n",
            "--\u{1}\n",
        ] {
            for text in [
                format!("begin{blank}not atomic select 1; end"),
                format!("set{blank}statement max_statement_time = 0 for call p()"),
                format!("set{blank}global max_connections = 1"),
                format!("start{blank}transaction read write"),
                format!("{blank}begin not atomic select 1; end"),
            ] {
                assert!(!only_reads(&text), "{text:?}");
            }
        }
    }
}
