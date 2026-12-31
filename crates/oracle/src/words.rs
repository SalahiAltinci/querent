//! What the driver has to know about a text before it runs it: which kind of statement it is, and
//! where it ends.
//!
//! The server takes one statement without the `;` at its end, but PL/SQL needs its own. Scripts
//! end PL/SQL with a line that has only a `/`, which is a command of `sqlplus`. This is not what
//! keeps an agent from writing, see `rights.rs` for that.

use querent_core::{Error, ErrorKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Query,
    /// `insert` and the like.
    Change,
    /// PL/SQL without a name.
    Block,
    /// `call`, which works like a block.
    Call,
    /// `create` for something that is written in PL/SQL.
    Unit,
    /// Commits what was open before it, and itself.
    Definition,
    /// Begins a transaction that lasts for several statements.
    Begin,
    /// `commit` and `rollback`.
    End,
    /// Everything else, such as `alter session`.
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Statement<'a> {
    /// What the server gets. It is the beginning of the text of the caller, so that positions in
    /// errors fit both.
    pub text: &'a str,
    pub kind: Kind,
    tokens: Vec<Token>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Word,
    /// A name in double quotes.
    Quoted,
    Literal,
    /// A `/` alone in its line.
    Run,
    Symbol(char),
    /// Nobody knows whether the server takes it for a space, a part of a name, or an error.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Token {
    shape: Shape,
    start: usize,
    end: usize,
}

/// A function, package or the like that a statement has created.
#[derive(Debug, PartialEq, Eq)]
pub struct Unit {
    /// As in `all_errors`, such as `PACKAGE BODY`.
    pub kind: String,
    /// Without one, it belongs to the current schema.
    pub schema: Option<String>,
    pub name: String,
    /// Where the server begins to count lines in its errors.
    pub start: usize,
}

const UNITS: [&str; 6] = [
    "function",
    "procedure",
    "package",
    "trigger",
    "type",
    "java",
];

impl<'a> Statement<'a> {
    /// Nothing for a text without a statement.
    pub fn read(text: &'a str) -> Result<Option<Self>, Error> {
        let tokens = scan(text);
        let ends = |token: &Token| matches!(token.shape, Shape::Run | Shape::Symbol(';'));
        // The server knows no empty statements before another one.
        let first = tokens.iter().position(|token| !ends(token));
        let Some(first) = first else {
            return Ok(None);
        };
        if first > 0 {
            return Err(Error::new(
                ErrorKind::Statement,
                "the statement begins with a `;` or `/`, which Oracle doesn't accept",
            )
            .position(char_position(text, tokens[0].start)));
        }
        let words = words(text, &tokens, 6);
        let kind = kind(text, &tokens, &words);
        if is_javascript(&words) {
            return Ok(Some(Self::javascript(text, tokens)));
        }
        let is_plsql = matches!(kind, Kind::Block | Kind::Unit);
        let run = tokens.iter().position(|token| token.shape == Shape::Run);
        let mut whole = Self { text, kind, tokens };
        let has_functions = whole.has_plsql();
        let tokens = &mut whole.tokens;
        let end = if is_plsql || has_functions {
            run
        } else {
            tokens.iter().position(ends)
        };
        if let Some(end) = end {
            if tokens[end..].iter().any(|token| !ends(token)) {
                return Err(several());
            }
            tokens.truncate(end);
        }
        if has_functions {
            while tokens.last().is_some_and(ends) {
                tokens.pop();
            }
        }
        let end = tokens.last().map_or(0, |token| token.end);
        whole.text = &text[..end];
        Ok(Some(whole))
    }

    /// The rest of it follows other rules than SQL, so only a `/` in the last line ends it.
    fn javascript(text: &'a str, mut tokens: Vec<Token>) -> Self {
        let whole = text.trim_end_matches(is_space);
        let last = whole.rfind('\n').map_or(0, |at| at + 1);
        let end = match whole[last..].trim_matches(is_space) {
            "/" => whole[..last].trim_end_matches(is_space).len(),
            _ => whole.len(),
        };
        tokens.retain(|token| token.end <= end);
        Self {
            text: &text[..end],
            kind: Kind::Unit,
            tokens,
        }
    }

    pub fn words(&self, count: usize) -> Vec<String> {
        words(self.text, &self.tokens, count)
    }

    /// `commit` or `rollback` and nothing else. True for the first one.
    pub fn ends_plainly(&self) -> Option<bool> {
        let words = self.words(3);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        match words[..] {
            ["commit"] | ["commit", "work"] if self.tokens.len() == words.len() => Some(true),
            ["rollback"] | ["rollback", "work"] if self.tokens.len() == words.len() => Some(false),
            _ => None,
        }
    }

    /// Whether functions written in PL/SQL are part of it. They can also be deep inside of a
    /// query.
    pub fn has_plsql(&self) -> bool {
        self.tokens.windows(2).any(|pair| {
            self.is(&pair[0], "with")
                && (self.is(&pair[1], "function") || self.is(&pair[1], "procedure"))
        })
    }

    /// Whether an execution plan goes into a table that the statement names.
    pub fn explains_into(&self) -> bool {
        self.words(1) == ["explain"]
            && self
                .tokens
                .iter()
                .take_while(|token| !self.is(token, "for"))
                .any(|token| self.is(token, "into"))
    }

    /// A character that this module might read in another way than the server.
    pub fn unknown_character(&self) -> Option<char> {
        let token = self
            .tokens
            .iter()
            .find(|token| token.shape == Shape::Unknown)?;
        self.text[token.start..].chars().next()
    }

    /// Whether it uses something of another database, such as `customers@sales`.
    pub fn has_link(&self) -> bool {
        self.tokens
            .iter()
            .any(|token| token.shape == Shape::Symbol('@'))
    }

    /// Finds the name of what `create` or `alter` is about, if it is written in PL/SQL.
    pub fn unit(&self) -> Option<Unit> {
        let at = self.tokens.iter().position(|token| {
            token.shape == Shape::Word && UNITS.contains(&self.lower(token).as_str())
        })?;
        let mut kind = self.lower(&self.tokens[at]).to_uppercase();
        let mut rest = self.tokens[at + 1..].iter().peekable();
        if rest.peek().is_some_and(|token| self.is(token, "body")) {
            kind.push_str(" BODY");
            rest.next();
        }
        if rest.peek().is_some_and(|token| self.is(token, "if")) {
            // `if not exists`, or `if exists`.
            while rest.next_if(|token| !self.is(token, "exists")).is_some() {}
            rest.next();
        }
        let first = self.name(rest.next()?)?;
        let dot = rest.next_if(|token| token.shape == Shape::Symbol('.'));
        let (schema, name) = match dot {
            Some(_) => (Some(first), self.name(rest.next()?)?),
            None => (None, first),
        };
        // `alter package p compile body`
        if self.words(1) == ["alter"] && rest.any(|token| self.is(token, "body")) {
            kind.push_str(" BODY");
        }
        Some(Unit {
            kind,
            schema,
            name,
            start: self.tokens[at].start,
        })
    }

    fn lower(&self, token: &Token) -> String {
        self.text[token.start..token.end].to_ascii_lowercase()
    }

    fn is(&self, token: &Token, word: &str) -> bool {
        token.shape == Shape::Word && self.lower(token) == word
    }

    fn name(&self, token: &Token) -> Option<String> {
        let text = &self.text[token.start..token.end];
        match token.shape {
            Shape::Word => Some(text.to_uppercase()),
            Shape::Quoted => Some(text.trim_matches('"').to_owned()),
            _ => None,
        }
    }
}

pub fn several() -> Error {
    Error::new(
        ErrorKind::SeveralStatements,
        "this text holds more than one statement, and only one can run at a time. Nothing was run",
    )
}

/// From a place in the bytes of a text to one in its characters.
pub fn char_position(text: &str, offset: usize) -> usize {
    text.char_indices()
        .take_while(|(at, _)| *at < offset)
        .count()
}

fn words(text: &str, tokens: &[Token], count: usize) -> Vec<String> {
    tokens
        .iter()
        .take_while(|token| token.shape == Shape::Word)
        .take(count)
        .map(|token| text[token.start..token.end].to_ascii_lowercase())
        .collect()
}

/// `create or replace mle module a language javascript as ...`
fn is_javascript(words: &[String]) -> bool {
    words.first().is_some_and(|word| word == "create")
        && words.windows(2).any(|pair| pair == ["mle", "module"])
}

fn kind(text: &str, tokens: &[Token], words: &[String]) -> Kind {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words[..] {
        ["select" | "with", ..] => Kind::Query,
        ["insert" | "update" | "delete" | "merge", ..] => Kind::Change,
        ["begin" | "declare", ..] => Kind::Block,
        ["call", ..] => Kind::Call,
        ["create", ref what @ ..] => {
            let what = what.iter().find(|word| {
                !matches!(
                    **word,
                    "or" | "replace"
                        | "and"
                        | "resolve"
                        | "compile"
                        | "noforce"
                        | "editionable"
                        | "noneditionable"
                )
            });
            if what.is_some_and(|what| UNITS.contains(what)) {
                Kind::Unit
            } else {
                Kind::Definition
            }
        }
        ["alter", "session" | "system", ..] => Kind::Other,
        [
            "alter" | "drop" | "truncate" | "grant" | "revoke" | "comment" | "rename" | "analyze"
            | "audit" | "noaudit" | "flashback" | "purge" | "associate" | "disassociate"
            | "administer",
            ..,
        ] => Kind::Definition,
        ["set", "transaction", ..] | ["savepoint", ..] | ["lock", "table", ..] => Kind::Begin,
        ["commit", ..] => Kind::End,
        ["rollback", ref rest @ ..] if !rest.contains(&"to") => Kind::End,
        [] => match tokens.first().map(|token| token.shape) {
            Some(Shape::Symbol('(')) => Kind::Query,
            Some(Shape::Symbol('<')) if text[tokens[0].start..].starts_with("<<") => Kind::Block,
            _ => Kind::Other,
        },
        _ => Kind::Other,
    }
}

fn scan(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut at = 0;
    while let Some(first) = text[at..].chars().next() {
        let rest = &text[at..];
        let (shape, length) = if is_space(first) {
            (None, first.len_utf8())
        } else if rest.starts_with("--") {
            (None, rest.find('\n').unwrap_or(rest.len()))
        } else if let Some(comment) = rest.strip_prefix("/*") {
            (None, comment.find("*/").map_or(rest.len(), |end| end + 4))
        } else if first == '"' {
            (Some(Shape::Quoted), closed_by(rest, 1, "\""))
        } else if let Some(length) = literal(rest) {
            (Some(Shape::Literal), length)
        } else if is_word(first) {
            let end = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            (Some(Shape::Word), end)
        } else if first == '/' && is_alone(text, at) {
            (Some(Shape::Run), 1)
        } else if first.is_ascii_punctuation() {
            (Some(Shape::Symbol(first)), 1)
        } else {
            (Some(Shape::Unknown), first.len_utf8())
        };
        if let Some(shape) = shape {
            tokens.push(Token {
                shape,
                start: at,
                end: at + length,
            });
        }
        at += length;
    }
    tokens
}

/// What the server skips between words, which a test asks it. It also takes a zero for a space.
fn is_space(c: char) -> bool {
    matches!(c, '\0' | '\t'..='\r' | ' ' | '\u{3000}')
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#')
}

/// The length of a text in quotes at the beginning of `rest`: `'a'`, `n'a'`, `q'[a]'`.
fn literal(rest: &str) -> Option<usize> {
    // Only so far, because this runs for every word of a text that may be long.
    let quote = rest.bytes().take(3).position(|byte| byte == b'\'')?;
    let mark = rest[..quote].to_ascii_lowercase();
    if matches!(mark.as_str(), "q" | "nq") {
        let open = rest[quote + 1..].chars().next()?;
        let close = match open {
            '[' => ']',
            '(' => ')',
            '{' => '}',
            '<' => '>',
            other => other,
        };
        let start = quote + 1 + open.len_utf8();
        return Some(closed_by(rest, start, &format!("{close}'")));
    }
    // Two quotes inside of a text are read as two texts, which makes no difference here.
    matches!(mark.as_str(), "" | "n" | "u" | "x").then(|| closed_by(rest, quote + 1, "'"))
}

/// A text without its end goes on until the last character, as it does for the server.
fn closed_by(rest: &str, start: usize, end: &str) -> usize {
    rest[start..]
        .find(end)
        .map_or(rest.len(), |at| start + at + end.len())
}

fn is_alone(text: &str, at: usize) -> bool {
    let blank = |c: char| is_space(c) && c != '\n';
    let before = text[..at].trim_end_matches(blank);
    let after = text[at + 1..].trim_start_matches(blank);
    (before.is_empty() || before.ends_with('\n')) && (after.is_empty() || after.starts_with('\n'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> (&str, Kind) {
        let statement = Statement::read(text).unwrap().unwrap();
        (statement.text, statement.kind)
    }

    #[test]
    fn sql_loses_its_semicolon_and_plsql_keeps_it() {
        assert_eq!(
            read("select 1 from dual ; "),
            ("select 1 from dual", Kind::Query)
        );
        assert_eq!(
            read("select ';' from dual"),
            ("select ';' from dual", Kind::Query)
        );
        assert_eq!(
            read("begin null; end;\n/\n"),
            ("begin null; end;", Kind::Block)
        );
        assert_eq!(
            read("<<a>> begin null; end;"),
            ("<<a>> begin null; end;", Kind::Block)
        );
        let create = "create or replace procedure p is begin null; end;";
        assert_eq!(read(create), (create, Kind::Unit));
        assert_eq!(read(&format!("{create}\n/")), (create, Kind::Unit));
        assert_eq!(
            read("drop table t;\n/\n"),
            ("drop table t", Kind::Definition)
        );
        let with = "with function f return number is begin return 1; end; select f from dual";
        assert_eq!(read(&format!("{with};\n/")), (with, Kind::Query));
        assert_eq!(read("(select 1 from dual)").1, Kind::Query);
    }

    #[test]
    fn comments_and_texts_hide_what_is_in_them() {
        let text = "select q'[;'\n/\n]' a, n'x;' b, \";\" /* ; */ from dual -- ;\n where 1 = 1";
        assert_eq!(read(text), (text, Kind::Query));
        assert_eq!(read("/* a */ -- b\n select 1 from dual").1, Kind::Query);
        assert_eq!(
            read("select 'it''s;' from dual;").0,
            "select 'it''s;' from dual"
        );
    }

    #[test]
    fn a_second_statement_is_refused() {
        for text in [
            "select 1 from dual; delete from t",
            "delete from a;\n-- b\ndelete from b;",
            "begin null; end;\n/\nselect 1 from dual",
            "create function f return number is begin return 1; end;\n/\nbegin null; end;",
        ] {
            let error = Statement::read(text).unwrap_err();
            assert_eq!(error.kind, ErrorKind::SeveralStatements, "{text}");
        }
    }

    #[test]
    fn a_module_in_javascript_is_one_statement() {
        let module = "create or replace mle module if not exists m language javascript as\n\
                      // don't; stop\nexport function f(a) { let b = a / 2; return b; }";
        assert_eq!(read(module), (module, Kind::Unit));
        assert_eq!(read(&format!("{module}\n / \n")), (module, Kind::Unit));
        assert_eq!(
            read("create table mle (module number);").1,
            Kind::Definition
        );
        let two = "create table mle (module number); drop table a";
        assert!(Statement::read(two).is_err());
    }

    /// Nothing can cancel this, because it happens before the statement is sent.
    #[test]
    fn a_long_text_is_read_quickly() {
        let started = std::time::Instant::now();
        for part in ["a + ", "q ", "( / ", "-", "\"a\"", "'a' "] {
            let text = format!("select {} 1 from dual", part.repeat(300_000));
            let _ = Statement::read(&text);
        }
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }

    #[test]
    fn a_text_can_be_without_a_statement() {
        for text in ["", " ", "-- a", ";", "/", "/* a"] {
            assert_eq!(Statement::read(text).unwrap(), None, "{text}");
        }
        assert_eq!(Statement::read("; select 1").unwrap_err().position, Some(0));
    }

    #[test]
    fn a_division_is_not_the_end() {
        assert_eq!(read("select 4\n/ 2 from dual").0, "select 4\n/ 2 from dual");
    }

    #[test]
    fn transactions_are_told_from_other_statements() {
        for (text, kind) in [
            ("set transaction read only", Kind::Begin),
            ("savepoint a", Kind::Begin),
            ("rollback to a", Kind::Other),
            ("rollback work to savepoint a", Kind::Other),
            ("rollback", Kind::End),
            ("commit work", Kind::End),
            ("set role all", Kind::Other),
            ("alter session set nls_date_format = 'YYYY'", Kind::Other),
            ("alter table t add a number", Kind::Definition),
            ("create table type (a number)", Kind::Definition),
            ("call p()", Kind::Call),
        ] {
            assert_eq!(read(text).1, kind, "{text}");
        }
        let plain = |text| Statement::read(text).unwrap().unwrap().ends_plainly();
        assert_eq!(plain("commit;"), Some(true));
        assert_eq!(plain("rollback work"), Some(false));
        assert_eq!(plain("commit comment 'a'"), None);
        assert_eq!(plain("commit write nowait"), None);
    }

    #[test]
    fn the_name_of_a_unit_is_found() {
        let unit = |text: &str| {
            let unit = Statement::read(text).unwrap().unwrap().unit().unwrap();
            (unit.kind, unit.schema, unit.name, unit.start)
        };
        assert_eq!(
            unit("create or replace package body a.\"b\" as end;"),
            (
                "PACKAGE BODY".to_owned(),
                Some("A".to_owned()),
                "b".to_owned(),
                18
            )
        );
        assert_eq!(
            unit("create function if not exists f return number is begin return 1; end;"),
            ("FUNCTION".to_owned(), None, "F".to_owned(), 7)
        );
        assert_eq!(unit("alter package p compile body").0, "PACKAGE BODY");
    }

    #[test]
    fn spaces_are_those_of_the_server() {
        fn read(text: &str) -> Statement<'_> {
            Statement::read(text).unwrap().unwrap()
        }
        for space in ["\0", "\u{b}", "\u{3000}", "/**/", "--\r\n"] {
            let text = format!("with{space}function f return number is begin return 1; end;");
            assert!(read(&text).has_plsql(), "{space:?}");
        }
        assert_eq!(read("select\u{a0}1").unknown_character(), Some('\u{a0}'));
        assert_eq!(read("select 'a\u{a0}' größe").unknown_character(), None);
    }

    #[test]
    fn a_plan_that_goes_into_a_table_is_noticed() {
        let into = |text| Statement::read(text).unwrap().unwrap().explains_into();
        assert!(into("explain plan into t for select 1 from dual"));
        assert!(into(
            "explain plan set statement_id = 'x' into t for select 1 from dual"
        ));
        assert!(!into("explain plan for insert into t values (1)"));
    }

    #[test]
    fn broken_texts_do_no_harm() {
        for text in [
            "q'", "nq'[", "'", "\"", "n'", "q'é", "/*", "é/", "<", "\u{0}",
        ] {
            let _ = Statement::read(text);
        }
    }
}
