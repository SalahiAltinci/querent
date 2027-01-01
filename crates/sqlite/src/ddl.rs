//! Reads from a `create` statement what SQLite has no pragma for: checks, the expressions of
//! generated columns and indexes, the condition of an index, and what a trigger does.

use std::ops::Range;

/// A word, a quoted name or string, or one other character. Comments and blanks are left out.
#[derive(Clone)]
struct Token {
    at: Range<usize>,
}

fn tokens(sql: &str) -> Vec<Token> {
    let bytes = sql.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80;
    let mut at = 0;
    let mut found = Vec::new();
    while at < bytes.len() {
        let start = at;
        let byte = bytes[at];
        let rest = &bytes[at..];
        if byte.is_ascii_whitespace() {
            at += 1;
            continue;
        }
        if rest.starts_with(b"--") {
            at += rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with(b"/*") {
            let end = rest[2..].windows(2).position(|pair| pair == b"*/");
            at += end.map_or(rest.len(), |end| end + 4);
            continue;
        }
        if matches!(byte, b'\'' | b'"' | b'`' | b'[') {
            let close = if byte == b'[' { b']' } else { byte };
            at += 1;
            while at < bytes.len() {
                at += 1;
                if bytes[at - 1] == close {
                    // Twice is one mark inside.
                    if bytes.get(at) == Some(&close) && close != b']' {
                        at += 1;
                    } else {
                        break;
                    }
                }
            }
        } else if is_word(byte) {
            while at < bytes.len() && is_word(bytes[at]) {
                at += 1;
            }
        } else {
            at += 1;
        }
        found.push(Token { at: start..at });
    }
    found
}

/// The statement with its tokens.
struct Text<'a> {
    sql: &'a str,
    tokens: Vec<Token>,
}

impl<'a> Text<'a> {
    fn new(sql: &'a str) -> Self {
        Self {
            sql,
            tokens: tokens(sql),
        }
    }

    fn word(&self, at: usize) -> &'a str {
        self.tokens
            .get(at)
            .map_or("", |token| &self.sql[token.at.clone()])
    }

    fn is(&self, at: usize, word: &str) -> bool {
        self.word(at).eq_ignore_ascii_case(word)
    }

    /// The `)` that closes the `(` at `open`, or the end.
    fn closing(&self, open: usize) -> usize {
        let mut depth = 0;
        for at in open..self.tokens.len() {
            match self.word(at) {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        return at;
                    }
                }
                _ => {}
            }
        }
        self.tokens.len()
    }

    /// The text between two tokens, without them.
    fn between(&self, open: usize, close: usize) -> String {
        let start = self.tokens.get(open).map_or(self.sql.len(), |t| t.at.end);
        let end = self
            .tokens
            .get(close)
            .map_or(self.sql.len(), |t| t.at.start);
        self.sql[start..end.max(start)].trim().to_owned()
    }

    /// What stands in the first parentheses, cut at its commas.
    fn items(&self) -> (Vec<Range<usize>>, usize) {
        let Some(open) = (0..self.tokens.len()).find(|&at| self.word(at) == "(") else {
            return (Vec::new(), self.tokens.len());
        };
        let close = self.closing(open);
        let mut items = Vec::new();
        let mut start = open + 1;
        let mut at = start;
        while at < close {
            match self.word(at) {
                "(" => at = self.closing(at),
                "," => {
                    items.push(start..at);
                    start = at + 1;
                }
                _ => {}
            }
            at += 1;
        }
        items.push(start..close);
        (items, close)
    }
}

/// A name without its quotes.
pub fn unquoted(name: &str) -> String {
    let mut chars = name.chars();
    let close = match chars.next() {
        Some(open @ ('"' | '\'' | '`')) => open,
        Some('[') => ']',
        _ => return name.to_owned(),
    };
    let inside = chars.as_str();
    let inside = inside.strip_suffix(close).unwrap_or(inside);
    inside.replace(&format!("{close}{close}"), &close.to_string())
}

#[derive(Default)]
pub struct Table {
    /// The names, if given, and the conditions.
    pub checks: Vec<(Option<String>, String)>,
    /// The names of columns and their expressions.
    pub generated: Vec<(String, String)>,
    pub autoincrement: bool,
}

pub fn table(sql: &str) -> Table {
    let text = Text::new(sql);
    let mut table = Table::default();
    for item in text.items().0 {
        let column = unquoted(text.word(item.start));
        let mut constraint = None;
        let mut at = item.start;
        while at < item.end {
            if text.is(at, "constraint") {
                constraint = Some(unquoted(text.word(at + 1)));
                at += 2;
                continue;
            }
            table.autoincrement |= text.is(at, "autoincrement");
            if text.word(at + 1) == "(" && (text.is(at, "check") || text.is(at, "as")) {
                let close = text.closing(at + 1);
                let inside = text.between(at + 1, close);
                if text.is(at, "check") {
                    table.checks.push((constraint.take(), inside));
                } else {
                    table.generated.push((column.clone(), inside));
                }
                at = close;
            } else if text.word(at) == "(" {
                at = text.closing(at);
            }
            at += 1;
        }
    }
    table
}

/// The parts of an index as written, without `asc`, `desc` and `collate`, and its condition.
pub fn index(sql: &str) -> (Vec<String>, Option<String>) {
    let text = Text::new(sql);
    let (items, close) = text.items();
    let parts = items
        .into_iter()
        .map(|item| {
            let end = (item.start..item.end)
                .find(|&at| ["asc", "desc", "collate"].iter().any(|w| text.is(at, w)))
                .unwrap_or(item.end);
            text.between(item.start.saturating_sub(1), end)
        })
        .collect();
    let condition = text
        .is(close + 1, "where")
        .then(|| text.between(close + 1, text.tokens.len()));
    (parts, condition)
}

/// What follows the name of a trigger.
pub fn trigger(sql: &str) -> String {
    let text = Text::new(sql);
    let Some(mut at) = (0..text.tokens.len()).find(|&at| text.is(at, "trigger")) else {
        return sql.to_owned();
    };
    at += 1;
    if text.is(at, "if") {
        at += 3;
    }
    if text.word(at + 1) == "." {
        at += 2;
    }
    text.between(at, text.tokens.len())
}

/// Which change runs a trigger, from what follows its name.
pub fn change(action: &str) -> Option<String> {
    let text = Text::new(action);
    let kinds = ["insert", "update", "delete"];
    let mut words = (0..text.tokens.len()).filter_map(|at| {
        let kind = kinds.into_iter().find(|kind| text.is(at, kind))?;
        Some(kind.to_owned())
    });
    words.next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_and_generated_columns_are_found() {
        let table = table(
            "create table t(\n  a integer primary key autoincrement, -- check (no)\n  \
             \"b c\" text default 'check (no)' constraint short check (length(\"b c\") < 3),\n  \
             d generated always as (a || ',' || \"b c\") virtual,\n  e as (a + (1)) stored,\n  \
             f numeric(10, 2),\n  check (a > 0)\n)",
        );
        assert!(table.autoincrement);
        assert_eq!(
            table.checks,
            [
                (Some("short".to_owned()), "length(\"b c\") < 3".to_owned()),
                (None, "a > 0".to_owned())
            ]
        );
        assert_eq!(
            table.generated,
            [
                ("d".to_owned(), "a || ',' || \"b c\"".to_owned()),
                ("e".to_owned(), "a + (1)".to_owned())
            ]
        );
    }

    #[test]
    fn the_parts_of_an_index_and_its_condition_are_found() {
        let (parts, condition) = index(
            "create unique index i on t (lower(name) collate nocase desc, [a b], substr(c, 1, 2)) \
             where name is not null",
        );
        assert_eq!(parts, ["lower(name)", "[a b]", "substr(c, 1, 2)"]);
        assert_eq!(condition.as_deref(), Some("name is not null"));
        assert_eq!(unquoted("[a b]"), "a b");
        assert_eq!(unquoted("\"a\"\"b\""), "a\"b");
    }

    #[test]
    fn a_trigger_is_told_without_its_name() {
        let action = trigger(
            "CREATE TRIGGER IF NOT EXISTS main.\"my t\" AFTER INSERT ON a BEGIN select 1; END",
        );
        assert_eq!(action, "AFTER INSERT ON a BEGIN select 1; END");
        assert_eq!(change(&action).as_deref(), Some("insert"));
        let odd = trigger("create trigger \"delete\" before /* insert */ update on a begin end");
        assert_eq!(change(&odd).as_deref(), Some("update"));
    }
}
