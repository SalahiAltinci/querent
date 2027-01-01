//! Puts a condition and an order around a statement that has run before, for somebody who filters or
//! sorts its result.
//!
//! The statement can be any query: with a `with` in front and a comment at the end, with an order
//! and a limit of its own, with two columns of the same name and some without any. So it stays as
//! it is, on lines of its own inside of another query, and that one gives its columns names that are
//! certain.

use std::{collections::HashSet, ops::Range, sync::Arc};

use querent_core::{Column, DatabaseKind, Error, ErrorKind, RowOrder, StatementClass, ValueKind};

use crate::{
    Completions, Dialect, Index, ItemKind, classify, complete,
    literal::{Class, class, quoted, still},
    possible_call,
    token::{Kind, Lexer, Token},
};

/// What the query around the statement is called. Error messages mention it.
const NAME: &str = "result";
/// Keeps an order in MariaDB and leaves out no row.
const ALL_ROWS: &str = "limit 18446744073709551615";
const INCOMPLETE: &str = "something is missing at the end";
/// Why the statement can't run again: somebody has changed a table since.
pub const OTHER_COLUMNS: &str =
    "the statement has other columns by now than when these rows were read. Run it again first";
/// Longer values don't become a part of a condition as a whole, because nobody could go on writing
/// behind them.
const LONGEST_VALUE: usize = 60;
const LONGEST_START: usize = 30;
/// What can follow a condition in a statement, but not in a line that is nothing else.
const CLAUSES: [&str; 11] = [
    "join",
    "left join",
    "where",
    "group by",
    "having",
    "order by",
    "limit",
    "union",
    "union all",
    "returning",
    "for update",
];

/// What goes around a statement.
#[derive(Debug, Clone, Copy, Default)]
pub struct Arrangement<'a> {
    pub condition: Option<&'a str>,
    pub order: Option<RowOrder>,
    /// How many rows somebody wants at most. The database can sort much faster when it knows.
    pub rows: Option<usize>,
    /// See [`forgets_order`].
    pub keep_order: bool,
}

/// A statement with a condition and an order around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Around {
    pub text: String,
    /// Where the condition is in it, as somebody has written it.
    condition: Range<usize>,
    /// Each column as the statement calls it, and as a condition does.
    names: Vec<(String, String)>,
    dialect: Dialect,
}

/// The names by which a condition finds the columns of a result: their own, or ones with their place
/// for those that have none, one that can't be written, or one that an earlier column has already.
fn names(columns: &[Column], dialect: Dialect) -> Vec<String> {
    let key = |name: &str| match dialect {
        Dialect::Mysql => name.to_lowercase(),
        Dialect::Sqlite => name.to_ascii_lowercase(),
        // Here the names of a result are exact.
        Dialect::Postgres | Dialect::Oracle => name.to_owned(),
    };
    let own: Vec<_> = columns
        .iter()
        .map(|column| Some(column.name.as_str()).filter(|name| is_usable(name, dialect)))
        .collect();
    let mut taken: HashSet<String> = own.iter().flatten().map(|name| key(name)).collect();
    let mut used = HashSet::new();
    let mut names = Vec::new();
    for (place, own) in (1..).zip(own) {
        if let Some(own) = own.filter(|own| used.insert(key(own))) {
            names.push(own.to_owned());
            continue;
        }
        let by_place = match dialect {
            Dialect::Oracle => format!("COLUMN_{place}"),
            _ => format!("column_{place}"),
        };
        let second = own.map(|own| (2..100).map(move |number| format!("{own}_{number}")));
        let others = (2..).map(|number| format!("{by_place}_{number}"));
        let is_short = |made: &String| own.is_none_or(|own| fits(made, own.len(), dialect));
        let made = second
            .into_iter()
            .flatten()
            .filter(is_short)
            .chain(std::iter::once(by_place.clone()))
            .chain(others)
            .find(|made| !taken.contains(&key(made)))
            // There is no end to them.
            .unwrap_or(by_place);
        taken.insert(key(&made));
        names.push(made);
    }
    names
}

fn is_usable(name: &str, dialect: Dialect) -> bool {
    fits(name, name.len(), dialect)
        // What PostgreSQL calls a column that has no name.
        && name != "?column?"
        // Such as `1` and `*`, which are no names but what was written.
        && name.contains(char::is_alphabetic)
        && !name.contains(char::is_control)
        && name.trim() == name
        && !(dialect == Dialect::Oracle && name.contains('"'))
}

/// Whether the database takes a name of this length. `own` is the length of the name that it is made
/// from.
fn fits(name: &str, own: usize, dialect: Dialect) -> bool {
    match dialect {
        Dialect::Postgres => name.len() <= 63,
        // Before version 12.2, only 30 bytes are allowed. No table has a longer name there, but the
        // column of `count(distinct ...)` can.
        Dialect::Oracle => {
            name.len() <= 30 || own > 30 && name.len() <= 128 && !dialect.needs_quotes(name)
        }
        Dialect::Mysql => name.chars().count() <= 64,
        Dialect::Sqlite => true,
    }
}

/// The same names as they are written in a statement.
pub fn written_names(columns: &[Column], dialect: Dialect) -> Vec<String> {
    let names = names(columns, dialect).into_iter();
    names
        .map(|name| match dialect {
            // As people write them, and as the completion does.
            Dialect::Oracle if !dialect.needs_quotes(&name) => name.to_ascii_lowercase(),
            _ => dialect.written(&name),
        })
        .collect()
}

/// The query in a statement, without a semicolon at its end, and its tokens without comments.
fn query(statement: &str, dialect: Dialect) -> Result<(&str, Vec<Token>), Error> {
    let mut lexer = Lexer::new(statement, 0, dialect);
    let mut tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
        .filter(|token| !token.is_comment())
        .collect();
    let mut end = statement.len();
    while let Some(last) = tokens.pop_if(|token| token.is(b';')) {
        end = last.start;
    }
    let first = tokens.iter().find(|token| !token.is(b'('));
    let word = first.map_or("", |first| &statement[first.start..first.end]);
    let is_query = ["select", "with", "values", "table"]
        .iter()
        .any(|query| word.eq_ignore_ascii_case(query));
    if !is_query {
        let what = word.to_lowercase();
        return Err(unsupported(format!(
            "only a query can have a condition or an order around it, and `{what}` is none"
        )));
    }
    Ok((&statement[..end], tokens))
}

fn unsupported(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message)
}

/// The text that reads the same as `statement`, with a condition and an order around it. The
/// columns are those of its result.
pub fn around(
    statement: &str,
    columns: &[Column],
    wanted: Arrangement<'_>,
    dialect: Dialect,
) -> Result<Around, Error> {
    if let Some(condition) = wanted.condition {
        check(condition, dialect)?;
    }
    let (query, tokens) = query(statement, dialect)?;
    let written = written_names(columns, dialect);
    let list = written.join(", ");
    let name = match dialect {
        // Nothing in the statement can see it there.
        Dialect::Postgres => NAME.to_owned(),
        _ => new_name(&[query, wanted.condition.unwrap_or_default()]),
    };
    let keep = if wanted.keep_order {
        format!("\n{ALL_ROWS}")
    } else {
        String::new()
    };
    let is_with = tokens
        .first()
        .is_some_and(|first| query[first.start..first.end].eq_ignore_ascii_case("with"));
    let mut text = match dialect {
        // Versions before 12 read all rows of a common table expression, whatever the condition says.
        Dialect::Postgres => format!("select * from (\n{query}\n) as {name} ({list})"),
        // A common table expression that uses itself can't be inside of another one, so they
        // stand in one list.
        Dialect::Oracle if is_with => {
            let (end, start) = behind_list(query, &tokens).ok_or_else(|| {
                unsupported(
                    "Querent doesn't understand the beginning of this statement well enough to put \
                     something around it",
                )
            })?;
            let (before, behind) = (&query[..end], &query[start..]);
            format!("{before},\n{name} ({list}) as (\n{behind}\n) select * from {name}")
        }
        _ => format!("with {name} ({list}) as (\n{query}{keep}\n) select * from {name}"),
    };
    let mut condition = text.len()..text.len();
    if let Some(typed) = wanted.condition {
        // On a line of its own, because it can end with a comment too.
        text.push_str(" where (\n");
        condition = text.len()..text.len() + typed.len();
        text.push_str(typed);
        text.push_str("\n)");
    }
    if let Some(order) = wanted.order {
        // By its place, which no name can hide.
        let direction = if order.descending { " desc" } else { "" };
        text.push_str(&format!(" order by {}{direction}", order.column + 1));
    }
    if let Some(rows) = wanted.rows {
        text.push_str(&match dialect {
            Dialect::Oracle => format!(" fetch first {rows} rows only"),
            _ => format!(" limit {rows}"),
        });
    }
    let own = columns.iter().map(|column| column.name.clone());
    Ok(Around {
        text,
        condition,
        names: own.zip(written).collect(),
        dialect,
    })
}

/// A name that none of the texts has. Otherwise the statement would read its own rows, or a condition
/// another table than it says.
fn new_name(texts: &[&str]) -> String {
    let texts: Vec<String> = texts.iter().map(|text| text.to_lowercase()).collect();
    let mut name = NAME.to_owned();
    let mut number = 1;
    while texts.iter().any(|text| text.contains(&name)) {
        number += 1;
        name = format!("{NAME}_{number}");
    }
    name
}

/// Where the list of a `with` ends in Oracle, and where the query behind it begins.
fn behind_list(text: &str, tokens: &[Token]) -> Option<(usize, usize)> {
    let is_word = |at: usize, wanted: &str| {
        tokens.get(at).is_some_and(|token| {
            token.kind == Kind::Word && text[token.start..token.end].eq_ignore_ascii_case(wanted)
        })
    };
    let opens = |at: usize| tokens.get(at).is_some_and(|token| token.is(b'('));
    // Behind the parenthesis that belongs to the one at this place.
    let close = |at: usize| {
        let mut depth = 0_usize;
        let length = tokens[at..].iter().position(|token| {
            depth += usize::from(token.is(b'('));
            depth -= usize::from(token.is(b')'));
            depth == 0
        });
        length.map(|length| at + length + 1)
    };
    let mut at = 1;
    loop {
        // Its name, and maybe its columns.
        at += 1;
        if opens(at) {
            at = close(at)?;
        }
        if !is_word(at, "as") || !opens(at + 1) {
            return None;
        }
        at = close(at + 1)?;
        // `search depth first by a, b set c` and `cycle a, b set c to 'y' default 'n'`
        while let Some(length) = match () {
            () if is_word(at, "search") => Some(2),
            () if is_word(at, "cycle") => Some(6),
            () => None,
        } {
            while !is_word(at, "set") {
                tokens.get(at)?;
                at += 1;
            }
            at += length;
        }
        if !tokens.get(at)?.is(b',') {
            return Some((tokens[at - 1].end, tokens[at].start));
        }
        at += 1;
    }
}

/// Whether MariaDB forgets the order of this statement as soon as there is a condition around it: it
/// has one and no limit, so the order has no say in which rows come out. MySQL looks the same and
/// keeps the order, and would take much longer with a limit.
pub fn forgets_order(statement: &str) -> bool {
    let dialect = Dialect::Mysql;
    let Ok((text, tokens)) = query(statement, dialect) else {
        return false;
    };
    let mut depth = 0_usize;
    let mut words = Vec::new();
    for token in inside(&tokens) {
        match token.kind {
            Kind::Symbol(b'(') => depth += 1,
            Kind::Symbol(b')') => depth = depth.saturating_sub(1),
            Kind::Word if depth == 0 => {
                words.push(text[token.start..token.end].to_ascii_lowercase());
            }
            _ => {}
        }
    }
    let order = words.windows(2).rposition(|pair| pair == ["order", "by"]);
    order.is_some_and(|at| {
        let limits = [
            "limit",
            "offset",
            "fetch",
            "for",
            "lock",
            "into",
            "procedure",
        ];
        !words[at..]
            .iter()
            .any(|word| limits.contains(&word.as_str()))
    })
}

/// The tokens of a query without the parentheses around all of it.
fn inside(mut tokens: &[Token]) -> &[Token] {
    while let [first, inner @ .., last] = tokens
        && first.is(b'(')
        && last.is(b')')
    {
        let mut depth = 1_usize;
        let ends_early = inner.iter().any(|token| {
            depth += usize::from(token.is(b'('));
            depth -= usize::from(token.is(b')'));
            depth == 0
        });
        if ends_early {
            break;
        }
        tokens = inner;
    }
    tokens
}

/// Refuses what would change the query around the condition, or what no server understands there.
fn check(condition: &str, dialect: Dialect) -> Result<(), Error> {
    let mistake = |message: String, at: usize| {
        let position = condition[..at].chars().count();
        Error::new(ErrorKind::Statement, message).position(position)
    };
    let mut lexer = Lexer::new(condition, 0, dialect);
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next()).collect();
    let text = |token: &Token| &condition[token.start..token.end];
    let mut open: Vec<&Token> = Vec::new();
    let mut last: Option<&Token> = None;
    for token in &tokens {
        // SQLite is fine with a comment that has no end, which would hide the rest of the query.
        let is_open_comment = token.kind == Kind::BlockComment
            && (token.end - token.start < 4 || !text(token).ends_with("*/"));
        if !token.closed || is_open_comment {
            let what = match token.kind {
                Kind::BlockComment | Kind::Executable => "a comment",
                _ => "a quote",
            };
            return Err(mistake(
                format!("{what} that begins here has no end"),
                token.start,
            ));
        }
        match token.kind {
            Kind::Executable => {
                let message = "the server would run what is in this comment";
                return Err(mistake(message.to_owned(), token.start));
            }
            Kind::Symbol(b';') => {
                let message = "a `;` can't be in a condition";
                return Err(mistake(message.to_owned(), token.start));
            }
            Kind::Symbol(b'(') => open.push(token),
            Kind::Symbol(b')') if open.pop().is_none() => {
                let message = "this `)` has no `(`";
                return Err(mistake(message.to_owned(), token.start));
            }
            // A variable of MySQL has a value.
            Kind::Param if !(dialect == Dialect::Mysql && text(token).starts_with('@')) => {
                let message = format!("write a value in place of `{}`", text(token));
                return Err(mistake(message, token.start));
            }
            // `order` can be a name in quotes, and nothing else.
            Kind::Word if open.is_empty() && text(token).eq_ignore_ascii_case("by") => {
                let before = last.filter(|last| {
                    last.kind == Kind::Word
                        && ["order", "group"]
                            .iter()
                            .any(|word| text(last).eq_ignore_ascii_case(word))
                });
                if let Some(before) = before {
                    let word = text(before).to_lowercase();
                    let message = format!("only a condition can be here, and no `{word} by`");
                    return Err(mistake(message, before.start));
                }
            }
            _ => {}
        }
        if !token.is_comment() {
            last = Some(token);
        }
    }
    if let Some(open) = open.last() {
        return Err(mistake("this `(` has no `)`".to_owned(), open.start));
    }
    let Some(last) = last else {
        return Err(mistake(
            "there is no condition here".to_owned(),
            condition.len(),
        ));
    };
    // The server would complain about the parenthesis that comes next, or in Oracle about
    // something in front of it.
    let goes_on = match last.kind {
        Kind::Symbol(symbol) => b"=<>+-*/|,.".contains(&symbol),
        Kind::Word => ["and", "or", "not", "in", "is", "between"]
            .iter()
            .any(|word| text(last).eq_ignore_ascii_case(word)),
        _ => false,
    };
    if goes_on {
        return Err(mistake(INCOMPLETE.to_owned(), condition.len()));
    }
    Ok(())
}

impl Around {
    /// For a statement that runs once more as it is.
    pub fn alone(statement: &str, dialect: Dialect) -> Self {
        Self {
            text: statement.to_owned(),
            condition: 0..0,
            names: Vec::new(),
            dialect,
        }
    }

    /// Makes an error of the database one about the condition: its place counts there, and it
    /// doesn't talk about what stands behind it.
    pub fn explain(&self, mut error: Error) -> Error {
        // Each server counts the names that the columns get here.
        let counts = match error.code.as_deref() {
            // MySQL, MariaDB and Oracle
            Some("1353" | "4002" | "ORA-32038") => true,
            Some("42P10") => error.message.ends_with("columns specified"),
            Some("SQLITE_ERROR") => {
                error.message.starts_with("table result") && error.message.contains(" values for ")
            }
            _ => false,
        };
        if counts {
            return Error::new(ErrorKind::Statement, OTHER_COLUMNS);
        }
        let typed = &self.text[self.condition.clone()];
        let before = self.text[..self.condition.start].chars().count();
        let length = typed.chars().count();
        if typed.is_empty() {
            error.position = None;
            return error;
        }
        let place = error.position.take().and_then(|at| at.checked_sub(before));
        // The line break, and the parenthesis that nobody has typed.
        let is_at_end = place.is_some_and(|at| (length..=length + 1).contains(&at));
        error.position = match place {
            Some(at) if at < length => Some(at),
            Some(_) if is_at_end => Some(length),
            _ => unknown_name(&error, typed),
        };
        let is_about_a_name = matches!(
            error.code.as_deref(),
            Some("42P01" | "42703" | "1054" | "ORA-00904")
        ) || error.message.starts_with("no such column");
        if is_about_a_name
            && let Some((message, place)) =
                self.without_table(typed, &error.message, error.position)
        {
            return Error::new(ErrorKind::Statement, message).position(place);
        }
        // `near ")": syntax error` in SQLite, and in the others with a code of its own.
        let is_about_syntax = matches!(error.code.as_deref(), Some("1064" | "42601"))
            || error.message.ends_with("syntax error");
        if is_about_syntax && error.message.contains("near ") {
            if is_at_end {
                INCOMPLETE.clone_into(&mut error.message);
            } else if let Some(at) = error
                .position
                .filter(|_| error.code.as_deref() == Some("1064"))
            {
                // `You have an error in your SQL syntax; check the manual that corresponds to your
                // MySQL server version for the right syntax to use near '...' at line 4`, with our
                // own text in it and our own lines.
                let rest: String = typed.chars().skip(at).take(40).collect();
                error.message = format!("syntax error near `{}`", rest.trim_end());
            }
        }
        error
    }

    /// What to write instead of a column with the name or the alias of its table, such as
    /// `o.status`: the condition is outside of the statement, where nobody knows that name. With the
    /// place of it. `position` is that of the error, and `words` are its message or the name that it
    /// is about.
    fn without_table(
        &self,
        typed: &str,
        words: &str,
        position: Option<usize>,
    ) -> Option<(String, usize)> {
        let tokens = tokens(typed, self.dialect);
        let text = |token: &Token| &typed[token.start..token.end];
        let is_select =
            |token: &Token| token.kind == Kind::Word && text(token).eq_ignore_ascii_case("select");
        if tokens.iter().any(is_select) {
            // A query in the condition has tables of its own.
            return None;
        }
        let bare = |text: &str| text.replace(['"', '`', '\''], "").to_lowercase();
        let words = bare(words);
        let is_name = |token: &Token| matches!(token.kind, Kind::Word | Kind::Quoted);
        let dot = |at: Option<usize>| {
            at.and_then(|at| tokens.get(at))
                .is_some_and(|it| it.is(b'.'))
        };
        let place = |at: usize| typed[..at].chars().count();
        let (table, column) = (0..tokens.len().saturating_sub(2)).find_map(|at| {
            let (table, column) = (&tokens[at], &tokens[at + 2]);
            let is_pair = is_name(table)
                && dot(Some(at + 1))
                && is_name(column)
                && !dot(at.checked_sub(1))
                && !dot(Some(at + 3));
            let is_meant = || {
                let places = place(table.start)..place(column.end);
                words.contains(&bare(&format!("{}.{}", text(table), text(column))))
                    || position.is_some_and(|at| places.contains(&at))
            };
            (is_pair && is_meant()).then_some((table, column))
        })?;
        let named = |wanted: &Token| -> Vec<String> {
            let wanted = bare(text(wanted));
            let names = self.names.iter();
            let same = names.filter(|(own, _)| own.to_lowercase() == wanted);
            same.map(|(_, written)| format!("`{written}`")).collect()
        };
        if !named(table).is_empty() {
            // A part of a value, which each database writes in its own way.
            return None;
        }
        let same = named(column);
        let (table_name, column_name) = (text(table), text(column));
        let about = "A condition is about the columns of the result";
        let message = match &same[..] {
            [] => {
                format!("this result has no column `{column_name}`. {about}, without their tables")
            }
            [one] => format!("write {one} without `{table_name}.`. {about}"),
            several => format!(
                "write {} in place of `{table_name}.{column_name}`. {about}",
                several.join(" or ")
            ),
        };
        Some((message, place(table.start)))
    }

    /// A column right behind a value, as in `status = 'open' total > 3`. Outside of parentheses nothing
    /// can have a name of its own, so an `and` is missing, or a sign.
    fn without_connection(&self, condition: &str, tokens: &[Token]) -> Option<(String, usize)> {
        // What goes on with the value in front of it, or begins one. A column can have most of these
        // names.
        const OTHERS: [&str; 34] = [
            "and",
            "or",
            "not",
            "is",
            "in",
            "like",
            "likec",
            "like2",
            "like4",
            "between",
            "escape",
            "collate",
            "at",
            "to",
            "year",
            "month",
            "day",
            "hour",
            "minute",
            "second",
            "multiset",
            "member",
            "submultiset",
            "of",
            "over",
            "within",
            "keep",
            "prior",
            "case",
            "when",
            "then",
            "else",
            "end",
            "any",
        ];
        let text = |token: &Token| &condition[token.start..token.end];
        let is_column = |token: &Token| {
            let word = text(token).to_lowercase();
            token.kind == Kind::Word
                && !OTHERS.contains(&word.as_str())
                && self
                    .names
                    .iter()
                    .any(|(_, name)| name.to_lowercase() == word)
        };
        let mut depth = 0;
        let mut ends_value = false;
        for token in tokens {
            if depth == 0 && ends_value && is_column(token) {
                let name = text(token);
                let message =
                    format!("something is missing in front of `{name}`, such as an `and`");
                return Some((message, condition[..token.start].chars().count()));
            }
            depth += i32::from(token.is(b'(')) - i32::from(token.is(b')'));
            ends_value = matches!(token.kind, Kind::String | Kind::Number)
                || token.is(b')')
                || text(token).eq_ignore_ascii_case("null")
                || is_column(token);
        }
        None
    }
}

/// The tokens of a condition without comments.
fn tokens(condition: &str, dialect: Dialect) -> Vec<Token> {
    let mut lexer = Lexer::new(condition, 0, dialect);
    std::iter::from_fn(|| lexer.next())
        .filter(|token| !token.is_comment())
        .collect()
}

/// An `and` or `or` with nothing in front of it, as in `a = 1 and and b = 2`. No function can be
/// called like that, so somebody has made a mistake.
fn without_condition(condition: &str, tokens: &[Token]) -> Option<(String, usize)> {
    let is = |token: &Token, words: &[&str]| {
        let text = &condition[token.start..token.end];
        token.kind == Kind::Word && words.iter().any(|word| text.eq_ignore_ascii_case(word))
    };
    let wrong = (0..tokens.len()).find(|&at| {
        let before = at.checked_sub(1).map(|before| &tokens[before]);
        is(&tokens[at], &["and", "or"])
            && before.is_none_or(|before| {
                is(before, &["and", "or", "not", "in", "like", "between"])
                    || b"(=<>".iter().any(|symbol| before.is(*symbol))
            })
    })?;
    let token = &tokens[wrong];
    let word = &condition[token.start..token.end];
    let message = format!("something is missing in front of this `{word}`");
    Some((message, condition[..token.start].chars().count()))
}

/// Where the name is that MySQL doesn't know, which doesn't tell the place.
fn unknown_name(error: &Error, typed: &str) -> Option<usize> {
    if error.code.as_deref() != Some("1054") {
        return None;
    }
    // `Unknown column 'result.nam' in 'where clause'`
    let path = error.message.split('\'').nth(1)?;
    place_of(typed, path.rsplit('.').next()?, Dialect::Mysql)
}

/// Where a name stands in a condition, in characters.
fn place_of(condition: &str, name: &str, dialect: Dialect) -> Option<usize> {
    let mut lexer = Lexer::new(condition, 0, dialect);
    let token = std::iter::from_fn(|| lexer.next()).find(|token| {
        matches!(token.kind, Kind::Word | Kind::Quoted)
            && condition[token.start..token.end]
                .trim_matches(['`', '"'])
                .eq_ignore_ascii_case(name)
    })?;
    Some(condition[..token.start].chars().count())
}

/// Says why a condition isn't certain to only read, and shows the place.
pub fn doubt(condition: &str, around: &Around, kind: DatabaseKind) -> Error {
    let dialect = Dialect::of(kind).unwrap_or(Dialect::Postgres);
    let tokens = tokens(condition, dialect);
    let calls = tokens
        .windows(2)
        .filter(|pair| matches!(pair[0].kind, Kind::Word | Kind::Quoted) && pair[1].is(b'('));
    // Each alone, as the whole was judged.
    let from = if dialect == Dialect::Oracle {
        " from dual"
    } else {
        ""
    };
    let unknown = calls
        .map(|pair| &condition[pair[0].start..pair[0].end])
        .find(|name| classify(&format!("select {name}(1){from}"), kind) != StatementClass::Read);
    let (name, message) = if let Some(name) = unknown {
        let name = name.trim_matches(['`', '"']).to_owned();
        let message = format!(
            "Querent doesn't know whether the function `{name}` only reads, so this can only run \
             in a file"
        );
        (Some(name), message)
    } else if let Some(name) = possible_call(&around.text, kind) {
        // Oracle calls functions without parentheses too.
        if let Some((message, place)) = around.without_table(condition, &name, None) {
            return Error::new(ErrorKind::Statement, message).position(place);
        }
        let message = format!("`{name}` is no column of this result");
        (Some(name), message)
    } else if let Some((message, place)) = without_condition(condition, &tokens)
        .or_else(|| around.without_connection(condition, &tokens))
    {
        // It doesn't run either, but for another reason.
        return Error::new(ErrorKind::Statement, message).position(place);
    } else {
        let message = "Querent can't tell whether this only reads, so it can only run in a file";
        (None, message.to_owned())
    };
    let error = unsupported(message);
    match name.and_then(|name| place_of(condition, &name, dialect)) {
        Some(place) => error.position(place),
        None => error,
    }
}

/// A condition that is true for a row with this value, for somebody who goes on writing behind it.
/// `name` is one of [`written_names`], `value` is as the result shows it, and `is_cut` says that it
/// is only the beginning.
pub fn condition(
    column: &Column,
    name: &str,
    value: Option<&str>,
    is_cut: bool,
    kind: DatabaseKind,
) -> Option<String> {
    let dialect = Dialect::of(kind)?;
    let Some(value) = value else {
        return Some(format!("{name} is null"));
    };
    let type_name = column.type_name.to_lowercase();
    let is = |names: &[&str]| {
        names.iter().any(|wanted| {
            type_name
                .strip_prefix(wanted)
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        })
    };
    // Filled with blanks, which don't count when such values are compared.
    let is_padded = is(&["char", "character", "nchar"]) && !type_name.contains("varying");
    let value = if is_padded {
        value.trim_end_matches(' ')
    } else {
        value
    };
    // Every date of Oracle has a time, which most people don't use.
    let value = match value.strip_suffix(" 00:00:00") {
        Some(day) if dialect == Dialect::Oracle && is(&["date"]) => day,
        _ => value,
    };
    // Without an operator that says whether two values are the same.
    let only_text = dialect == Dialect::Postgres
        && is(&[
            "json", "xml", "point", "polygon", "box", "circle", "line", "lseg", "path",
        ]);
    let expression = if only_text {
        format!("{name}::text")
    } else {
        name.to_owned()
    };
    let is_large = dialect == Dialect::Oracle && is(&["clob", "nclob", "long"]);
    let is_text = matches!(column.kind, ValueKind::Text | ValueKind::Json) || only_text;
    // What a backslash means there depends on the settings of the session.
    let is_doubtful = dialect == Dialect::Mysql && value.contains('\\');
    if is_cut
        || is_large
        || is_doubtful
        || value.chars().count() > LONGEST_VALUE
        || value.contains(char::is_control)
    {
        let start = beginning(value);
        return Some(if is_text && !start.is_empty() {
            let expression = match dialect {
                Dialect::Postgres if type_name.starts_with("jsonb") => format!("{name}::text"),
                _ => expression,
            };
            format!(
                "{expression} like {}",
                quoted(&format!("{start}%"), dialect)
            )
        } else {
            format!("{name} = ")
        });
    }
    let is_number = column.kind == ValueKind::Number
        && value.starts_with(|c: char| c.is_ascii_digit() || c == '-')
        && value.parse::<f64>().is_ok();
    Some(match dialect {
        // In quotes, the number becomes one of the same size as the column.
        Dialect::Postgres if is_number && !is(&["real"]) => format!("{name} = {value}"),
        Dialect::Postgres => match (column.kind, value) {
            (ValueKind::Boolean, "t" | "true") => format!("{name} = true"),
            (ValueKind::Boolean, "f" | "false") => format!("{name} = false"),
            _ => format!("{expression} = {}", quoted(value, dialect)),
        },
        // `0.1` is another number in a column of this size. As texts they are the same.
        Dialect::Mysql if is_number && is(&["float"]) => {
            format!("{name} like {}", quoted(value, dialect))
        }
        _ if is_number && !is(&["bit"]) => format!("{name} = {value}"),
        _ => {
            let index = Index::new(Arc::default(), kind)?;
            let class = match class(&index, &column.type_name) {
                // Without a type, a value of SQLite is only what it looks like.
                Class::Untyped => Class::Text,
                class => class,
            };
            let found = still(dialect, class, &column.type_name, name, Some(value));
            found.map_or_else(|| format!("{name} = "), |(condition, _)| condition)
        }
    })
}

/// The beginning of a long text that means itself in a pattern.
fn beginning(value: &str) -> &str {
    let end = value
        .char_indices()
        .take(LONGEST_START)
        .take_while(|(_, char)| !char.is_control() && *char != '\\')
        .last()
        .map_or(0, |(at, char)| at + char.len_utf8());
    &value[..end]
}

/// What can be typed at a position in a condition: the columns of the result first. `replace` counts
/// in the condition, and is the whole word there, also what stands behind the cursor.
pub fn complete_condition(
    statement: &str,
    columns: &[Column],
    condition: &str,
    cursor: usize,
    dialect: Dialect,
    index: Option<&Index>,
) -> Completions {
    let (query, _) = query(statement, dialect).unwrap_or(("select 1", Vec::new()));
    let names = written_names(columns, dialect);
    let name = new_name(&[query, condition]);
    let list = names.join(", ");
    let mut text = format!("with {name} ({list}) as (\n{query}\n) select * from {name} where\n");
    let start = text.len();
    text.push_str(condition);
    let mut found = complete(&text, start + cursor, dialect, index);
    found.replace = found.replace.start.max(start) - start..found.replace.end.max(start) - start;
    let is_around = |token: &&Token| token.start < cursor && cursor < token.end && token.closed;
    let word = tokens(condition, dialect);
    let word = word.iter().find(is_around);
    if let Some(word) = word.filter(|word| matches!(word.kind, Kind::Word | Kind::Quoted)) {
        found.replace.end = word.end;
    }
    let mut lexer = Lexer::new(&condition[..cursor], 0, dialect);
    let depth = std::iter::from_fn(|| lexer.next()).fold(0_usize, |depth, token| {
        (depth + usize::from(token.is(b'('))).saturating_sub(usize::from(token.is(b')')))
    });
    found.items.retain(|item| match item.kind {
        // Nobody knows that name.
        ItemKind::Alias => item.label != name,
        // In parentheses there can be a query.
        ItemKind::Keyword => {
            depth > 0 || !CLAUSES.contains(&item.label.to_ascii_lowercase().as_str())
        }
        _ => true,
    });
    let columns_there = found.items.iter_mut();
    for item in columns_there.filter(|item| item.kind == ItemKind::Column) {
        let is_it = |name: &String| *name == item.insert;
        // In Oracle the capitals are those of what is typed.
        let at = names.iter().position(is_it).or_else(|| {
            names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(&item.insert))
        });
        let type_name = at.map(|at| &columns[at].type_name);
        item.detail = type_name.filter(|name| !name.is_empty()).cloned();
    }
    found
}

#[cfg(test)]
mod tests {
    use querent_core::StatementClass;

    use super::*;
    use crate::classify;

    const KINDS: [DatabaseKind; 4] = [
        DatabaseKind::Postgres,
        DatabaseKind::Mysql,
        DatabaseKind::Oracle,
        DatabaseKind::Sqlite,
    ];

    fn column(name: &str) -> Column {
        typed(name, "integer", ValueKind::Number)
    }

    fn typed(name: &str, type_name: &str, kind: ValueKind) -> Column {
        Column {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            kind,
            source: None,
        }
    }

    fn columns(names: &[&str]) -> Vec<Column> {
        names.iter().map(|name| column(name)).collect()
    }

    fn filtered(statement: &str, condition: &str, dialect: Dialect) -> Result<Around, Error> {
        let wanted = Arrangement {
            condition: Some(condition),
            ..Arrangement::default()
        };
        around(statement, &columns(&["id", "name"]), wanted, dialect)
    }

    #[test]
    fn each_column_has_a_name_of_its_own() {
        for (dialect, given, expected) in [
            (
                Dialect::Postgres,
                &["id", "name", "id", "?column?", "ID"][..],
                &["id", "name", "id_2", "column_4", "ID"][..],
            ),
            (
                Dialect::Postgres,
                &["a", "a", "a_2", "a", "", ""],
                &["a", "a_3", "a_2", "a_4", "column_5", "column_6"],
            ),
            (
                Dialect::Mysql,
                &["id", "ID", "count(*)", "1", "column_4"],
                &["id", "ID_2", "count(*)", "column_4_2", "column_4"],
            ),
            (
                Dialect::Oracle,
                &["ID", "ID", "COUNT(*)", "SAY\"HI\"", "'X'"],
                &["ID", "ID_2", "COUNT(*)", "COLUMN_4", "'X'"],
            ),
            (
                Dialect::Sqlite,
                &["a\nb", " a", "é", "É"],
                &["column_1", "column_2", "é", "É"],
            ),
        ] {
            assert_eq!(names(&columns(given), dialect), expected);
        }
    }

    #[test]
    fn no_name_is_longer_than_the_database_allows() {
        let long = "a".repeat(63);
        let found = names(&columns(&[&long, &long]), Dialect::Postgres);
        assert_eq!(found, [long.as_str(), "column_2"]);
        let expression = "COUNT(DISTINCT CUSTOMER_ID||STATUS)";
        let own = "A_COLUMN_WITH_A_NAME_OF_MORE_THAN_30_BYTES";
        let found = names(&columns(&[expression, own, own]), Dialect::Oracle);
        assert_eq!(found, ["COLUMN_1", own, &format!("{own}_2")]);
        let most = "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234";
        let found = names(&columns(&[most, most]), Dialect::Oracle);
        assert_eq!(found, [most, "COLUMN_2"]);
    }

    #[test]
    fn the_statement_stays_as_it_is() {
        let wanted = Arrangement {
            condition: Some("id > 1 -- or so"),
            order: Some(RowOrder {
                column: 1,
                descending: true,
            }),
            rows: Some(5001),
            keep_order: false,
        };
        let around = |statement: &str, dialect: Dialect| {
            let found = around(statement, &columns(&["id", "order"]), wanted, dialect);
            found.unwrap().text
        };
        let statement = "select id, \"order\" from t -- all\n;";
        assert_eq!(
            around(statement, Dialect::Postgres),
            "select * from (\nselect id, \"order\" from t -- all\n\n) as result (id, \"order\") \
             where (\nid > 1 -- or so\n) order by 2 desc limit 5001"
        );
        assert_eq!(
            around(statement, Dialect::Sqlite),
            "with result (id, \"order\") as (\nselect id, \"order\" from t -- all\n\n) \
             select * from result where (\nid > 1 -- or so\n) order by 2 desc limit 5001"
        );
        assert_eq!(
            around(
                "with a (n) as (select 1 from dual) search depth first by n set o, b as \
                    (select ')' from dual) /* x */ (select * from a)",
                Dialect::Oracle
            ),
            "with a (n) as (select 1 from dual) search depth first by n set o, b as \
             (select ')' from dual),\nresult (\"id\", \"order\") as (\n(select * from a)\n) \
             select * from result where (\nid > 1 -- or so\n) order by 2 desc fetch first 5001 \
             rows only"
        );
    }

    #[test]
    fn a_statement_alone_has_nothing_around_it() {
        let statement = "select * from t order by id -- all\n;";
        let found = Around::alone(statement, Dialect::Mysql);
        assert_eq!(found.text, statement);
        let explained = found.explain(error(Some("1146"), "no such table", Some(14)));
        assert_eq!(explained.message, "no such table");
    }

    #[test]
    fn the_name_around_the_statement_is_new_in_it() {
        for (statement, condition, expected) in [
            ("select * from t", "id = 1", "result"),
            ("select * from Results", "id = 1", "result_2"),
            ("select result_2 from t", "id = 1", "result_3"),
            (
                "select * from t",
                "id in (select id from result)",
                "result_2",
            ),
        ] {
            let found = filtered(statement, condition, Dialect::Sqlite).unwrap();
            assert!(
                found.text.starts_with(&format!("with {expected} (")),
                "{}",
                found.text
            );
        }
    }

    #[test]
    fn the_engine_still_knows_that_it_only_reads() {
        let all = [
            "select * from orders",
            "select id, name from orders o where name like '%x%' order by name desc limit 10",
            "with a as (select * from orders), b (x) as (select id from a) select x, x from b",
            "select id, count(*) from orders group by id having count(*) > 1 -- many",
            "(select id from orders) union all (select id from customers) order by 1",
            "values (1, 2)",
        ];
        for kind in KINDS {
            let dialect = Dialect::of(kind).unwrap();
            for statement in all {
                // Oracle has no `limit`, and no `values` at the beginning.
                if classify(statement, kind) != StatementClass::Read {
                    assert_eq!(kind, DatabaseKind::Oracle, "{statement}");
                    continue;
                }
                let wanted = Arrangement {
                    condition: Some("lower(name) like 'a%' and (id > 5 or id is null)"),
                    order: Some(RowOrder {
                        column: 0,
                        descending: false,
                    }),
                    rows: Some(10),
                    keep_order: dialect == Dialect::Mysql && forgets_order(statement),
                };
                let given = match dialect {
                    Dialect::Oracle => columns(&["ID", "NAME", "COUNT(*)", "1", "ID"]),
                    _ => columns(&["id", "name", "count(*)", "?column?", "id"]),
                };
                let found = around(statement, &given, wanted, dialect).unwrap();
                assert_eq!(
                    classify(&found.text, kind),
                    StatementClass::Read,
                    "{kind:?}: {}",
                    found.text
                );
            }
        }
    }

    #[test]
    fn a_condition_that_writes_is_noticed() {
        for (kind, condition) in [
            (DatabaseKind::Postgres, "setval('numbers', 5) > id"),
            (DatabaseKind::Mysql, "my_function(id) = 1"),
            (DatabaseKind::Oracle, "wipe = 1"),
            (DatabaseKind::Sqlite, "load_extension('x') is null"),
        ] {
            let dialect = Dialect::of(kind).unwrap();
            // Also where the statement doesn't name the columns.
            for statement in ["select id, name from orders", "select * from orders"] {
                let found = filtered(statement, condition, dialect).unwrap();
                assert_eq!(
                    classify(&found.text, kind),
                    StatementClass::Unknown,
                    "{statement}: {condition}"
                );
            }
        }
    }

    #[test]
    fn what_could_write_is_named() {
        for (kind, condition, words, place) in [
            (
                DatabaseKind::Postgres,
                "ä = lower(name) and wipe (id) > 0",
                "the function `wipe` only reads",
                Some(20),
            ),
            (
                DatabaseKind::Mysql,
                "exists (select 1) and id in (1) and `f`(1) = 1",
                "the function `f` only reads",
                Some(36),
            ),
            (
                DatabaseKind::Oracle,
                "id = 1 and wipe = 1",
                "`wipe` is no column",
                Some(11),
            ),
            (
                DatabaseKind::Oracle,
                "ä = 1 and and id = 2",
                "something is missing in front of this `and`",
                Some(10),
            ),
            (
                DatabaseKind::Oracle,
                "id = 1 and o.name = 'x'",
                "write `name` without `o.`",
                Some(11),
            ),
            (
                DatabaseKind::Oracle,
                "name = 'ä' id > 3",
                "something is missing in front of `id`",
                Some(11),
            ),
            (
                DatabaseKind::Oracle,
                "id in (1, 2) name is null",
                "something is missing in front of `name`",
                Some(13),
            ),
            // `id` is the name of a query here, and what is wrong is something else.
            (
                DatabaseKind::Oracle,
                "id in (select 1 from (select 2 from dual) id) 5",
                "can't tell whether this only reads",
                None,
            ),
        ] {
            let dialect = Dialect::of(kind).unwrap();
            let names = match dialect {
                Dialect::Oracle => ["ID", "NAME"],
                _ => ["id", "name"],
            };
            let wanted = Arrangement {
                condition: Some(condition),
                ..Arrangement::default()
            };
            let statement = "select id, name from orders";
            let found = around(statement, &columns(&names), wanted, dialect).unwrap();
            let error = doubt(condition, &found, kind);
            assert!(error.message.contains(words), "{error}");
            assert_eq!(error.position, place, "{condition}");
        }
    }

    #[test]
    fn only_a_query_can_have_something_around_it() {
        for (dialect, statement) in [
            (Dialect::Mysql, "show tables"),
            (Dialect::Postgres, "explain select 1"),
            (Dialect::Sqlite, "pragma table_info(t)"),
            (Dialect::Mysql, "describe orders"),
        ] {
            let error = filtered(statement, "id = 1", dialect).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported);
            let word = statement.split(' ').next().unwrap();
            assert!(
                error.message.contains(&format!("`{word}` is none")),
                "{error}"
            );
        }
        let odd = "with function f return number is begin return 1; end; select f from dual";
        let error = filtered(odd, "id = 1", Dialect::Oracle).unwrap_err();
        assert!(
            error.message.contains("the beginning of this statement"),
            "{error}"
        );
    }

    #[test]
    fn a_condition_cant_change_the_query_around_it() {
        for (dialect, condition, message, position) in [
            (Dialect::Postgres, "id = 1) or (1 = 1", "has no `(`", 6),
            (Dialect::Postgres, "ä = (1", "has no `)`", 4),
            (Dialect::Postgres, "id = 1; select 2", "a `;`", 6),
            (Dialect::Postgres, "name = 'it", "a quote", 7),
            (Dialect::Sqlite, "id = 1 /* x", "a comment", 7),
            (Dialect::Sqlite, "id = 1 /*/", "a comment", 7),
            (Dialect::Mysql, "id = 1 /*! or 1 */", "would run", 7),
            (Dialect::Postgres, "id = $1", "`$1`", 5),
            (Dialect::Oracle, "id = :id", "`:id`", 5),
            (Dialect::Mysql, "id = ?", "`?`", 5),
            (Dialect::Postgres, "id = 1 order by id", "`order by`", 7),
            (Dialect::Postgres, " -- nothing", "no condition", 11),
            (Dialect::Postgres, "", "no condition", 0),
            (Dialect::Oracle, "ä = 1 AND -- x", INCOMPLETE, 14),
            (Dialect::Mysql, "x = ", INCOMPLETE, 4),
        ] {
            let error = filtered("select 1", condition, dialect).unwrap_err();
            assert!(error.message.contains(message), "{condition}: {error}");
            assert_eq!(error.position, Some(position), "{condition}");
        }
        for (dialect, condition) in [
            (Dialect::Postgres, "detail ? 'a' and name = ';)'"),
            (Dialect::Mysql, "id = @id"),
            (Dialect::Postgres, "row_number() over (order by id) = 1"),
            (Dialect::Mysql, "`order` = 1 # the order"),
        ] {
            assert!(
                filtered("select 1", condition, dialect).is_ok(),
                "{condition}"
            );
        }
    }

    #[test]
    fn an_order_without_a_limit_is_one_that_mariadb_forgets() {
        for (statement, expected) in [
            ("select * from t order by id", true),
            ("select * from t order by id, rand(); -- x", true),
            ("with a as (select 1) select * from a order by 1", true),
            ("(select * from t order by id desc)", true),
            ("((select * from t order by id)) -- x", true),
            ("(select 1 order by 1) union (select 2)", false),
            ("(select * from t order by id limit 5)", false),
            ("(select * from t) order by id", true),
            ("select * from t", false),
            ("select * from t order by id limit 5", false),
            ("select * from (select * from t order by id) x", false),
            ("select `order`, `by` from t", false),
            ("show tables", false),
        ] {
            assert_eq!(forgets_order(statement), expected, "{statement}");
        }
    }

    fn error(code: Option<&str>, message: &str, position: Option<usize>) -> Error {
        let error = Error::new(ErrorKind::Statement, message);
        Error {
            code: code.map(str::to_owned),
            position,
            ..error
        }
    }

    #[test]
    fn errors_are_about_the_condition() {
        let found = filtered("select 'ä' from t", "größe = nam", Dialect::Postgres).unwrap();
        let at = |text: &str| {
            let place = found.text.find(text).unwrap();
            found.text[..place].chars().count()
        };
        let message = "column \"nam\" does not exist";
        let explained = found.explain(error(Some("42703"), message, Some(at("nam\n"))));
        assert_eq!(
            (explained.position, &*explained.message),
            (Some(8), message)
        );
        // In the statement, which nobody sees at this moment.
        let explained = found.explain(error(Some("42P01"), "gone", Some(10)));
        assert_eq!(explained.position, None);
        let explained = found.explain(error(Some("42883"), "sort", Some(found.text.len())));
        assert_eq!(explained.position, None);

        for (code, message) in [
            (
                "42P10",
                "table \"result\" has 1 columns available but 2 columns specified",
            ),
            ("SQLITE_ERROR", "table result has 3 values for 2 columns"),
        ] {
            let explained = found.explain(error(Some(code), message, Some(0)));
            assert_eq!(
                (explained.message.as_str(), explained.position),
                (OTHER_COLUMNS, None)
            );
        }

        for (dialect, code, message) in [
            (Dialect::Postgres, "42601", "syntax error at or near \")\""),
            (Dialect::Sqlite, "SQLITE_ERROR", "near \")\": syntax error"),
        ] {
            let found = filtered("select 1", "name like", dialect).unwrap();
            let end = found.text.rfind(')').unwrap();
            let explained = found.explain(error(Some(code), message, Some(end)));
            assert_eq!(explained.position, Some(9));
            assert_eq!(explained.message, INCOMPLETE);
        }
    }

    #[test]
    fn a_column_with_the_alias_of_its_table_is_told_without() {
        let statement = "select o.id, o.status, c.id from orders o join customers c using (x)";
        let explained = |condition: &str, code: &str, message: &str, at: Option<usize>, dialect| {
            let given = columns(&match dialect {
                Dialect::Oracle => ["ID", "STATUS", "ID"],
                _ => ["id", "status", "id"],
            });
            let wanted = Arrangement {
                condition: Some(condition),
                ..Arrangement::default()
            };
            let found = around(statement, &given, wanted, dialect).unwrap();
            let before = found.text[..found.condition.start].chars().count();
            let at = at.map(|at| before + at);
            let explained = found.explain(error(Some(code), message, at));
            (explained.message, explained.position)
        };
        let unknown = "missing FROM-clause entry for table \"o\"";
        let condition = "ä = 1 and o.status = 'open'";
        let (message, position) =
            explained(condition, "42P01", unknown, Some(10), Dialect::Postgres);
        assert!(
            message.starts_with("write `status` without `o.`"),
            "{message}"
        );
        assert_eq!(position, Some(10));
        for (code, unknown, dialect) in [
            (
                "1054",
                "Unknown column 'o.status' in 'where clause'",
                Dialect::Mysql,
            ),
            (
                "ORA-00904",
                "\"O\".\"STATUS\": invalid identifier",
                Dialect::Oracle,
            ),
            ("SQLITE_ERROR", "no such column: o.status", Dialect::Sqlite),
        ] {
            let condition = "status <> '' and O.Status = 'open'";
            let (message, position) = explained(condition, code, unknown, None, dialect);
            assert!(
                message.starts_with("write `status` without `O.`"),
                "{message}"
            );
            assert_eq!(position, Some(17), "{dialect:?}");
        }
        let (message, _) = explained("c.id = 1", "42P01", unknown, Some(0), Dialect::Postgres);
        assert!(
            message.starts_with("write `id` or `id_2` in place of `c.id`"),
            "{message}"
        );
        let (message, _) = explained("o.total = 1", "42P01", unknown, Some(0), Dialect::Postgres);
        assert!(
            message.starts_with("this result has no column `total`"),
            "{message}"
        );
        // A query in there has tables of its own, a value can have parts, and another mistake can
        // be next to such a name.
        for (condition, code, at) in [
            ("id in (select o.status from x)", "42P01", 14),
            ("status.id = 1", "42P01", 0),
            ("o.status = 1", "42883", 9),
            ("nme = 1 or o.status = 1", "42703", 0),
            ("s.o.status = 1", "42P01", 0),
        ] {
            let (message, _) = explained(condition, code, "as it was", Some(at), Dialect::Postgres);
            assert_eq!(message, "as it was", "{condition}");
        }
    }

    #[test]
    fn mysql_talks_only_about_what_was_typed() {
        let found = filtered("select 1", "id == 5", Dialect::Mysql).unwrap();
        let message = "You have an error in your SQL syntax; check the manual that corresponds to \
                       your MySQL server version for the right syntax to use near '== 5\n)' at line 4";
        let place = found.text.find("== 5").unwrap();
        let explained = found.explain(error(Some("1064"), message, Some(place)));
        assert_eq!(explained.message, "syntax error near `== 5`");
        assert_eq!(explained.position, Some(3));

        let found = filtered("select 1", "id = 1 and `nam` = 2", Dialect::Mysql).unwrap();
        let message = "Unknown column 'nam' in 'where clause'";
        let explained = found.explain(error(Some("1054"), message, None));
        assert_eq!(explained.position, Some(11));
    }

    #[test]
    fn a_value_becomes_a_condition_that_finds_it() {
        use DatabaseKind::{Mysql, Oracle, Postgres, Sqlite};
        use ValueKind::{Binary, Boolean, Json, Number, Other, Text, Time};
        let long = "A text of more than thirty characters, and then it goes on and on and on.";
        for (kind, type_name, value_kind, value, expected) in [
            (Postgres, "text", Text, "it's", "x = 'it''s'"),
            (Postgres, "numeric(10,2)", Number, "1.50", "x = 1.50"),
            (Postgres, "numeric", Number, "NaN", "x = 'NaN'"),
            (Postgres, "real", Number, "0.1", "x = '0.1'"),
            (Postgres, "money", Number, "$1.50", "x = '$1.50'"),
            (Postgres, "boolean", Boolean, "t", "x = true"),
            (Postgres, "character(5)", Text, "ab   ", "x = 'ab'"),
            (
                Postgres,
                "json",
                Json,
                "{\"a\": 1}",
                "x::text = '{\"a\": 1}'",
            ),
            (Postgres, "jsonb", Json, "{\"a\": 1}", "x = '{\"a\": 1}'"),
            (Postgres, "integer[]", Other, "{1,2}", "x = '{1,2}'"),
            (Postgres, "date", Time, "2024-01-31", "x = '2024-01-31'"),
            (Postgres, "bytea", Binary, "\\x0a", "x = E'\\\\x0a'"),
            (
                Postgres,
                "text",
                Text,
                long,
                "x like 'A text of more than thirty cha%'",
            ),
            (
                Postgres,
                "jsonb",
                Json,
                long,
                "x::text like 'A text of more than thirty cha%'",
            ),
            (Postgres, "text", Text, "one\ntwo", "x like 'one%'"),
            (Postgres, "integer[]", Other, long, "x = "),
            (Mysql, "float", Number, "0.1", "x like '0.1'"),
            (Mysql, "double", Number, "0.1", "x = 0.1"),
            (Mysql, "varchar(20)", Text, "a b\\c", "x like 'a b%'"),
            (Mysql, "varchar(20)", Text, "\\c", "x = "),
            (Postgres, "text", Text, "a\\b", "x = E'a\\\\b'"),
            (Mysql, "varbinary(3)", Binary, "0x0AFF", "x = x'0AFF'"),
            (Mysql, "bit(3)", Binary, "0x05", "x = 5"),
            (
                Mysql,
                "datetime",
                Time,
                "2024-01-31 12:30:00",
                "x = '2024-01-31 12:30:00'",
            ),
            (Mysql, "json", Json, "[1, 2]", "cast(x as char) = '[1, 2]'"),
            (Mysql, "geometry", Binary, "0x00", "x = "),
            (Sqlite, "integer", Number, "5", "x = 5"),
            (Sqlite, "real", Number, "0.5", "x = 0.5"),
            (Sqlite, "", Other, "a", "x = 'a'"),
            (Sqlite, "blob", Binary, "X'0AFF'", "x = x'0AFF'"),
            (Oracle, "NUMBER(10,2)", Number, "1.5", "x = 1.5"),
            (Oracle, "VARCHAR2(20 BYTE)", Text, "it's", "x = 'it''s'"),
            (Oracle, "CLOB", Text, "short", "x like 'short%'"),
            (Oracle, "DATE", Time, "2024-01-31", "x = date '2024-01-31'"),
            (
                Oracle,
                "DATE",
                Time,
                "2024-01-31 00:00:00",
                "x = date '2024-01-31'",
            ),
            (
                Oracle,
                "DATE",
                Time,
                "2024-01-31 12:30:00",
                "x = to_date('2024-01-31 12:30:00', 'YYYY-MM-DD HH24:MI:SS')",
            ),
            (
                Oracle,
                "TIMESTAMP(6)",
                Time,
                "2024-01-31 12:30:00.5",
                "x = timestamp '2024-01-31 12:30:00.5'",
            ),
            (Oracle, "RAW(2)", Binary, "0AFF", "x = hextoraw('0AFF')"),
        ] {
            let column = typed("x", type_name, value_kind);
            let found = condition(&column, "x", Some(value), false, kind);
            assert_eq!(found.as_deref(), Some(expected), "{kind:?} {type_name}");
        }
        let text = typed("x", "text", Text);
        let found = |value, is_cut| condition(&text, "x", value, is_cut, Postgres).unwrap();
        assert_eq!(found(None, false), "x is null");
        assert_eq!(found(Some("begin"), true), "x like 'begin%'");
    }

    #[test]
    fn a_condition_completes_the_columns_of_the_result() {
        let statement = "select id, status, id, price * 2 from orders -- all";
        let mut given = columns(&["id", "status", "id", ""]);
        given[1] = typed("status", "text", ValueKind::Text);
        for kind in KINDS {
            let dialect = Dialect::of(kind).unwrap();
            let given: Vec<Column> = given
                .iter()
                .map(|column| match dialect {
                    Dialect::Oracle => {
                        typed(&column.name.to_uppercase(), &column.type_name, column.kind)
                    }
                    _ => column.clone(),
                })
                .collect();
            let complete = |typed: &str| {
                let cursor = typed.len();
                complete_condition(statement, &given, typed, cursor, dialect, None)
            };
            let found = complete("");
            let labels: Vec<String> = found
                .items
                .iter()
                .take(4)
                .map(|item| item.label.to_lowercase())
                .collect();
            assert_eq!(labels, ["id", "status", "id_2", "column_4"], "{kind:?}");
            assert_eq!(found.items[1].detail.as_deref(), Some("text"));
            let found = complete("id = 1 and sta");
            assert_eq!(found.items[0].label.to_lowercase(), "status");
            assert_eq!(found.replace, 11..14);
            // The word goes on behind the cursor.
            let found = complete_condition(statement, &given, "stxus = 1", 2, dialect, None);
            assert_eq!(found.replace, 0..5);
            let found = complete_condition(statement, &given, "st = 1", 2, dialect, None);
            assert_eq!(found.replace, 0..2);
            let names = complete("res").items;
            assert!(names.iter().all(|item| item.label != "result"));
            let offers = |typed: &str, wanted: &str| {
                let items = complete(typed).items;
                items.iter().any(|item| item.label == wanted)
            };
            assert!(offers("id ", "and") && offers("id ", "is null"));
            for clause in CLAUSES {
                assert!(!offers("id ", clause), "{kind:?}: {clause}");
            }
            assert!(offers("id in (select x from t where x ", "group by"));
            assert!(!offers("id in (select 1) or id ", "group by"));
        }
    }
}
