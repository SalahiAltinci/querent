//! Cuts a text into statements. Every byte belongs to exactly one [`Piece`], so nothing is
//! ever lost or changed.

use std::{ops::Range, sync::Arc};

use crate::{
    Dialect,
    document::floor,
    token::{Kind, Lexer, Token},
};

/// A part of a text: one statement with everything around it up to the next one, or a part that
/// holds no statement, such as the end of a file or a line with `delimiter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// Where the piece before ends.
    pub start: usize,
    pub end: usize,
    /// What to send to the database: without the delimiter, and without comments before and
    /// after. Empty when there is no statement.
    pub body: Range<usize>,
    /// Only the text before this decides where the piece ends. A change at or after it changes
    /// nothing here.
    pub(crate) reach: usize,
    /// What ends a statement from here on, in MySQL. `None` is a semicolon.
    delimiter: Option<Arc<str>>,
    /// The data of a `copy ... from stdin` before this has no end, so nobody has to look for one
    /// again.
    endless_copy: bool,
    /// The piece is a line, as in Redis, where each line is a command.
    whole_line: bool,
    /// The statement is a command of a command line client, which ends with its line.
    pub(crate) command: bool,
}

impl Piece {
    pub fn is_empty(&self) -> bool {
        self.body.is_empty()
    }

    pub(crate) fn shift(&mut self, by: isize) {
        let moved = |at: usize| at.saturating_add_signed(by);
        self.start = moved(self.start);
        self.end = moved(self.end);
        self.body = moved(self.body.start)..moved(self.body.end);
        if self.reach != usize::MAX {
            self.reach = moved(self.reach);
        }
    }

    /// Whether splitting goes on in the same way behind this place.
    pub(crate) fn begins_like(&self, other: &Self) -> bool {
        self.start == other.start
            && self.delimiter == other.delimiter
            && self.endless_copy == other.endless_copy
    }
}

/// `None` as the dialect is for databases without SQL, where each line is a command.
pub fn split(text: &str, dialect: Option<Dialect>) -> Vec<Piece> {
    std::iter::successors(first_piece(text, dialect), |last| {
        next_piece(text, dialect, last)
    })
    .collect()
}

/// The statements of a text that is read as PostgreSQL only because nobody knows its database.
/// Lines that no database takes for SQL, such as `system ls` and `.print x`, are commands here too.
pub(crate) fn split_guessing(text: &str) -> Vec<Piece> {
    let dialect = Some(Dialect::Postgres);
    let next = |last: &Piece| {
        let endless_copy = last.endless_copy || last.reach == usize::MAX;
        piece(text, dialect, last.end, None, endless_copy, true)
    };
    std::iter::successors(piece(text, dialect, 0, None, false, true), next).collect()
}

pub(crate) fn first_piece(text: &str, dialect: Option<Dialect>) -> Option<Piece> {
    piece(text, dialect, 0, None, false, false)
}

pub(crate) fn next_piece(text: &str, dialect: Option<Dialect>, last: &Piece) -> Option<Piece> {
    let delimiter = match dialect {
        Some(Dialect::Mysql) => new_delimiter(text, last).unwrap_or(last.delimiter.clone()),
        _ => None,
    };
    // Only the search for the end of the data looks at everything and still leaves a next piece.
    let endless_copy = last.endless_copy || last.reach == usize::MAX;
    piece(text, dialect, last.end, delimiter, endless_copy, false)
}

/// The statement at a position: the one around it, else the one before it on the same line,
/// else the one that begins below without an empty line between. Where each line is a command,
/// only the one on the same line: what stands above or below is never meant.
pub fn piece_at(text: &str, pieces: &[Piece], offset: usize) -> Option<usize> {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let statement = |index: usize| (!pieces.get(index)?.is_empty()).then_some(index);
    if pieces.first().is_some_and(|piece| piece.whole_line) {
        let index = pieces.partition_point(|piece| piece.end <= offset);
        return match pieces.get(index) {
            Some(_) => statement(index),
            // At the very end, which is on the last line unless that one has ended.
            None if !text.ends_with('\n') => statement(index.checked_sub(1)?),
            None => None,
        };
    }
    // The first one that ends at or behind the position. Right behind a semicolon still
    // belongs to it, unless the next statement begins there.
    let index = pieces.partition_point(|piece| piece.end < offset);
    let piece = pieces.get(index)?;
    if piece.end == offset
        && let Some(next) = statement(index + 1)
        && pieces[next].body.start == offset
    {
        return Some(next);
    }
    if offset >= piece.body.start && !piece.is_empty() {
        // Without a delimiter, a piece reaches to the end of the file.
        let behind = &text[piece.body.end..offset.max(piece.body.end)];
        return (!has_empty_line(behind)).then_some(index);
    }
    // In what stands between two statements.
    let before = index.checked_sub(1).and_then(statement);
    if let Some(before) = before
        && !text[pieces[before].end..offset].contains('\n')
    {
        return Some(before);
    }
    let next = statement(index)?;
    let between = &text[offset..piece.body.start];
    let line = text[..offset].rfind('\n').map_or(0, |at| at + 1);
    let on_empty_line = between.contains('\n') && is_blank(text[line..].lines().next()?);
    (!on_empty_line && !has_empty_line(between)).then_some(next)
}

fn is_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// Whether there is a line with nothing on it. The first and the last line of the text can be
/// parts of lines.
fn has_empty_line(text: &str) -> bool {
    let lines: Vec<&str> = text.split('\n').collect();
    lines.len() > 2 && lines[1..lines.len() - 1].iter().any(|line| is_blank(line))
}

/// How a statement ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// At the next delimiter.
    Plain,
    /// At a delimiter outside of parentheses: the rules of PostgreSQL hold statements in them.
    Parens,
    /// At a delimiter outside of a block.
    Block,
    /// The same, but a query has to follow the block: `with function` in Oracle.
    BlockThenQuery,
    /// Only at a line with a slash. For Java in Oracle.
    Slash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    Begin,
    /// A package or a type body, whose own `begin` needs no other `end`.
    Package,
    /// The same for a trigger with several parts.
    Compound,
    /// `case` in an expression, where `then` and `else` begin no statement.
    CaseExpression,
    /// `if`, `loop` and so on.
    Other,
}

/// Follows the blocks of procedural code.
struct Blocks {
    open: Vec<Open>,
    /// Declarations whose `begin` is still to come.
    pending: usize,
    /// Behind `procedure` or `function`, before its `is`.
    subprogram: bool,
    parens: usize,
    /// The next word begins a statement.
    fresh: bool,
    /// Just behind `end`, where `if` and the like open nothing.
    ended: bool,
    /// Behind `is` of a subprogram.
    body: bool,
    /// A query began outside of all blocks.
    query: bool,
    /// The last token was a dot, so a keyword is a name.
    dot: bool,
    last: String,
}

impl Blocks {
    fn new() -> Self {
        Self {
            open: Vec::new(),
            pending: 0,
            subprogram: false,
            parens: 0,
            fresh: true,
            ended: false,
            body: false,
            query: false,
            dot: false,
            last: String::new(),
        }
    }

    fn is_outside(&self) -> bool {
        self.open.is_empty() && self.pending == 0
    }

    fn symbol(&mut self, symbol: u8) {
        match symbol {
            b'(' => self.parens += 1,
            b')' => self.parens = self.parens.saturating_sub(1),
            b';' => {
                self.subprogram = false;
                self.query = false;
            }
            _ => {}
        }
        // Behind a statement or a label.
        self.fresh = matches!(symbol, b';' | b':' | b'>');
        self.ended = false;
        self.body = false;
        self.dot = symbol == b'.';
        self.last.clear();
    }

    fn other(&mut self) {
        self.fresh = false;
        self.ended = false;
        self.body = false;
        self.dot = false;
        self.last.clear();
    }

    fn word(&mut self, word: &str, dialect: Dialect) {
        if std::mem::take(&mut self.dot) {
            self.other();
            return;
        }
        let fresh = std::mem::take(&mut self.fresh);
        let ended = std::mem::take(&mut self.ended);
        let body = std::mem::take(&mut self.body);
        let oracle = dialect == Dialect::Oracle;
        let mysql = dialect == Dialect::Mysql;
        match word {
            "end" => {
                self.open.pop();
                self.ended = true;
            }
            "if" | "loop" | "case" | "while" | "repeat" | "for" if ended => {}
            // PostgreSQL has blocks only in the bodies that begin with `begin atomic`.
            "atomic" if dialect == Dialect::Postgres && self.last == "begin" => {
                self.open.push(Open::Begin);
                self.fresh = true;
            }
            "begin" if dialect != Dialect::Postgres => {
                self.fresh = true;
                if self.pending > 0 {
                    self.pending -= 1;
                    self.open.push(Open::Begin);
                } else if self.open != [Open::Package] {
                    self.open.push(Open::Begin);
                }
            }
            "case" if dialect != Dialect::Postgres || !self.open.is_empty() => {
                let statement = fresh && (oracle || mysql);
                self.open.push(if statement {
                    Open::Other
                } else {
                    Open::CaseExpression
                });
            }
            "if" if fresh && (oracle || mysql) => self.open.push(Open::Other),
            "loop" if oracle || (mysql && fresh) => {
                self.open.push(Open::Other);
                self.fresh = true;
            }
            "while" | "repeat" if mysql && fresh => {
                self.open.push(Open::Other);
                self.fresh = word == "repeat";
            }
            "then" | "else" | "do" => {
                self.fresh = self.open.last() != Some(&Open::CaseExpression);
            }
            // `for each row if ...` in a trigger.
            "row" if mysql => self.fresh = true,
            "declare" if oracle => self.pending += 1,
            "procedure" | "function" if oracle => self.subprogram = true,
            "is" | "as" if self.subprogram && self.parens == 0 => {
                self.subprogram = false;
                self.pending += 1;
                self.body = true;
            }
            // The body is somewhere else.
            "language" | "external" | "mle" if body => self.pending -= 1,
            "trigger" if self.last == "compound" => self.open.push(Open::Compound),
            "select" | "with" if self.is_outside() => self.query = true,
            _ => {}
        }
        self.last.clear();
        self.last.push_str(word);
    }
}

/// Finds out how a statement ends from the words at its beginning.
struct Head {
    words: usize,
    mode: Mode,
    /// Nothing that follows can change the mode.
    decided: bool,
    /// The word before named the owner of the object, whose name comes now.
    skip: bool,
}

impl Head {
    fn decide(&mut self, mode: Mode) {
        self.mode = mode;
        self.decided = true;
    }

    fn word(&mut self, word: &str, dialect: Dialect, blocks: &mut Blocks) {
        if self.decided {
            return;
        }
        self.words += 1;
        if self.words == 1 {
            match (word, dialect) {
                ("create", _) | ("with", Dialect::Oracle) => {}
                ("begin" | "declare", Dialect::Oracle) => self.decide(Mode::Block),
                _ => self.decide(Mode::Plain),
            }
            return;
        }
        if std::mem::take(&mut self.skip) {
            return;
        }
        match (word, dialect) {
            // `create or replace`, `create definer = x@y`, `create temp trigger` and so on.
            (
                "or" | "replace" | "aggregate" | "editionable" | "noneditionable" | "force"
                | "temp" | "temporary" | "constraint" | "resolve" | "compile" | "noforce",
                _,
            ) => {}
            ("and", Dialect::Oracle) => {}
            ("definer", Dialect::Mysql) => self.skip = true,
            ("java", Dialect::Oracle) => self.decide(Mode::Slash),
            ("function" | "procedure", Dialect::Oracle) => {
                // `with` before it is the only other way to get here.
                let query = blocks.last == "with";
                self.decide(if query {
                    Mode::BlockThenQuery
                } else {
                    Mode::Block
                });
            }
            ("package", Dialect::Oracle) => {
                blocks.open.push(Open::Package);
                self.decide(Mode::Block);
            }
            ("type", Dialect::Oracle) => {}
            ("body", Dialect::Oracle) if blocks.last == "type" => {
                blocks.open.push(Open::Package);
                self.decide(Mode::Block);
            }
            ("trigger", Dialect::Oracle | Dialect::Mysql | Dialect::Sqlite)
            | ("function" | "procedure", Dialect::Mysql | Dialect::Postgres)
            | ("event", Dialect::Mysql) => self.decide(Mode::Block),
            ("rule", Dialect::Postgres) => self.decide(Mode::Parens),
            _ => self.decide(Mode::Plain),
        }
    }
}

/// Commands of SQL*Plus that begin with a word that no statement begins with. They end with the
/// line. `set` needs a second look.
const SQLPLUS: [&str; 54] = [
    "acc",
    "accept",
    "bre",
    "break",
    "bti",
    "btitle",
    "cl",
    "clear",
    "col",
    "column",
    "comp",
    "compute",
    "conn",
    "connect",
    "def",
    "define",
    "desc",
    "describe",
    "disc",
    "disconnect",
    "ed",
    "edit",
    "exec",
    "execute",
    "exit",
    "get",
    "ho",
    "host",
    "passw",
    "password",
    "pau",
    "pause",
    "print",
    "prompt",
    "quit",
    "rem",
    "remark",
    "repfooter",
    "repheader",
    "save",
    "sho",
    "show",
    "spo",
    "spool",
    "sta",
    "start",
    "store",
    "timing",
    "ttitle",
    "undef",
    "undefine",
    "var",
    "variable",
    "whenever",
];

pub(crate) fn is_sqlplus(word: &str) -> bool {
    SQLPLUS.contains(&word)
}

/// Commands of `mysql` that take what follows them on the line, and begin with a word that no
/// statement of a server begins with, but for `help`. `use` is missing, as it often shares its
/// line with statements.
const MYSQL: [&str; 14] = [
    "?",
    "charset",
    "connect",
    "help",
    "nopager",
    "notee",
    "pager",
    "prompt",
    "query_attributes",
    "source",
    "ssl_session_data_print",
    "system",
    "tee",
    "warnings",
];

pub(crate) fn is_mysql_line(word: &str) -> bool {
    MYSQL.contains(&word)
}

fn piece(
    text: &str,
    dialect: Option<Dialect>,
    start: usize,
    delimiter: Option<Arc<str>>,
    endless_copy: bool,
    // The database isn't known, and `dialect` is only a guess.
    guess: bool,
) -> Option<Piece> {
    if start >= text.len() {
        return None;
    }
    let Some(dialect) = dialect else {
        return Some(line(text, start));
    };
    let mut lexer = Lexer::new(text, start, dialect);
    let mut piece = Piece {
        start,
        end: text.len(),
        body: start..start,
        reach: usize::MAX,
        delimiter: delimiter.clone(),
        endless_copy,
        whole_line: false,
        command: false,
    };
    let mut blocks = Blocks::new();
    let mut head = Head {
        words: 0,
        mode: Mode::Plain,
        decided: false,
        skip: false,
    };
    let mut first: Option<Token> = None;
    let mut copy = Copy::default();
    while let Some(mut token) = lexer.next() {
        if token.is_comment() {
            continue;
        }
        if let Some(delimiter) = &delimiter {
            let limit = text.ceil_char_boundary(token.end + delimiter.len() - 1);
            let quoted = matches!(token.kind, Kind::String | Kind::Quoted | Kind::Executable);
            let found = match (quoted, text.get(token.start..limit)) {
                (false, Some(part)) => part.find(&**delimiter),
                _ => None,
            };
            if let Some(at) = found {
                let at = token.start + at;
                if at > token.start {
                    token.end = at;
                    piece.extend(&token);
                }
                piece.end = at + delimiter.len();
                piece.reach = lexer.reach.max(limit + 1);
                return Some(piece);
            }
            lexer.reach = lexer.reach.max(limit + 1);
        }
        let word = match token.kind {
            Kind::Word => text[token.start..token.end].to_ascii_lowercase(),
            _ => String::new(),
        };
        if first.is_none() {
            first = Some(token);
            if let Some(whole_line) = command_line(text, dialect, guess, &word, &token, &mut lexer)
            {
                if whole_line == Command::Delimiter {
                    // Not a statement, but it decides how the next ones end.
                    piece.body = token.start..token.start;
                } else {
                    let line = text[token.start..lexer.pos].trim_end();
                    piece.body = token.start..token.start + line.len();
                    piece.command = true;
                }
                piece.end = lexer.pos;
                piece.reach = lexer.reach;
                return Some(piece);
            }
            if token.is(b'<') && dialect == Dialect::Oracle {
                // A label in front of a block.
                head.decide(Mode::Block);
            }
        }
        match token.kind {
            Kind::Symbol(b';') if delimiter.is_none() => {
                // What it says of the parentheses is from before.
                let ends = match head.mode {
                    Mode::Plain => true,
                    Mode::Parens => blocks.parens == 0,
                    Mode::Block => blocks.is_outside(),
                    Mode::BlockThenQuery => blocks.is_outside() && blocks.query,
                    Mode::Slash => false,
                };
                blocks.symbol(b';');
                let oracle_block = dialect == Dialect::Oracle && head.mode != Mode::Plain;
                if oracle_block && head.mode != Mode::BlockThenQuery {
                    piece.extend(&token);
                }
                if ends {
                    if dialect == Dialect::Oracle {
                        skip_slash_line(text, &mut lexer);
                    } else if copy.is_from_stdin() && !endless_copy {
                        skip_copy_data(text, &mut lexer);
                    }
                    piece.end = lexer.pos;
                    piece.reach = lexer.reach;
                    return Some(piece);
                }
                continue;
            }
            Kind::Symbol(b'/')
                if dialect == Dialect::Oracle && is_alone_on_line(text, &token, &mut lexer) =>
            {
                piece.end = token.end;
                piece.reach = lexer.reach;
                return Some(piece);
            }
            // `\gx` and other commands of psql, up to the end of the line.
            Kind::Symbol(b'\\') if dialect == Dialect::Postgres => {
                lexer.skip_line();
                piece.end = lexer.pos;
                piece.reach = lexer.reach;
                return Some(piece);
            }
            // `\G` and `\g` of the command line client end a statement like a delimiter.
            Kind::Symbol(b'\\')
                if dialect == Dialect::Mysql
                    && text[token.end..].starts_with(['G', 'g'])
                    && first.is_some_and(|first| first.start < token.start) =>
            {
                piece.end = token.end + 1;
                piece.reach = lexer.reach.max(piece.end);
                return Some(piece);
            }
            Kind::Symbol(symbol) => blocks.symbol(symbol),
            Kind::Word => {
                head.word(&word, dialect, &mut blocks);
                blocks.word(&word, dialect);
                copy.word(&word);
            }
            _ => {
                head.skip = false;
                blocks.other();
            }
        }
        piece.extend(&token);
    }
    // Everything up to the end was looked at.
    Some(piece)
}

impl Piece {
    fn extend(&mut self, token: &Token) {
        if self.body.is_empty() {
            self.body.start = token.start;
        }
        self.body.end = token.end;
    }
}

fn line(text: &str, start: usize) -> Piece {
    let rest = &text[start..];
    let length = rest.find('\n').map_or(rest.len(), |at| at + 1);
    let mut content = rest[..length].trim();
    let from = start + (rest.len() - rest.trim_start().len()).min(length);
    // A comment.
    if content.starts_with('#') {
        content = "";
    }
    Piece {
        start,
        end: start + length,
        body: from..from + content.len(),
        reach: start + length + 1,
        delimiter: None,
        endless_copy: false,
        whole_line: true,
        command: false,
    }
}

#[derive(PartialEq)]
enum Command {
    Delimiter,
    /// Of a command line client. Goes to the database, which says that it doesn't know it.
    Other,
}

/// Commands that end with the line instead of a delimiter. Moves the lexer to its end.
fn command_line(
    text: &str,
    dialect: Dialect,
    guess: bool,
    word: &str,
    token: &Token,
    lexer: &mut Lexer,
) -> Option<Command> {
    // Not `\'` and the like: `mysql` skips those two and reads on.
    let backslash = || token.is(b'\\') && !text[token.end..].starts_with(['\'', '"', '`']);
    // `?` is no word.
    let of_mysql = || is_mysql_line(word) || is_mysql_line(&text[token.start..token.end]);
    let command = match dialect {
        Dialect::Mysql if word == "delimiter" => Command::Delimiter,
        Dialect::Mysql if backslash() || of_mysql() => Command::Other,
        Dialect::Sqlite if token.is(b'.') => Command::Other,
        Dialect::Postgres if token.is(b'\\') => Command::Other,
        Dialect::Postgres if guess && (token.is(b'.') || token.is(b'!') || of_mysql()) => {
            Command::Other
        }
        Dialect::Oracle if token.is(b'@') || token.is(b'!') || is_sqlplus(word) => Command::Other,
        Dialect::Oracle if word == "set" => {
            // Not the whole line, because it can have many statements.
            let at = skip_blanks(text, token.end);
            let rest = &text.as_bytes()[at..];
            let longest = "transaction".len();
            lexer.reach = lexer.reach.max(at + longest + 1);
            let sql = ["transaction", "role", "constraint"];
            let begins = |word: &str| {
                let part = rest.get(..word.len());
                part.is_some_and(|part| part.eq_ignore_ascii_case(word.as_bytes()))
            };
            let nothing = rest.first().is_none_or(|&byte| byte == b'\n');
            if nothing || sql.iter().any(|word| begins(word)) {
                return None;
            }
            Command::Other
        }
        _ => return None,
    };
    lexer.skip_line();
    // The line goes on below when it ends with a dash.
    while dialect == Dialect::Oracle
        && text[token.start..lexer.pos].trim_end().ends_with('-')
        && lexer.pos < text.len()
    {
        lexer.pos += 1;
        lexer.skip_line();
    }
    Some(command)
}

/// What the line with `delimiter` in this piece says, if it is one.
fn new_delimiter(text: &str, piece: &Piece) -> Option<Option<Arc<str>>> {
    if !piece.is_empty() {
        return None;
    }
    let line = &text[piece.body.start..piece.end];
    let mut words = line.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("delimiter") {
        return None;
    }
    let delimiter = words.next()?;
    // The command line client takes no more than this either.
    let delimiter = &delimiter[..floor(delimiter, 15)];
    Some((delimiter != ";").then(|| delimiter.into()))
}

/// Whether the token is the only thing on its line, as SQL*Plus wants it.
fn is_alone_on_line(text: &str, token: &Token, lexer: &mut Lexer) -> bool {
    // Only the blanks around it, because a long line can have many slashes.
    let before = text[..token.start].trim_end_matches(is_blank_char);
    if !before.is_empty() && !before.ends_with('\n') {
        return false;
    }
    let end = skip_blanks(text, token.end);
    lexer.reach = lexer.reach.max(end + 1);
    text[end..].is_empty() || text[end..].starts_with('\n')
}

fn is_blank_char(char: char) -> bool {
    char != '\n' && char.is_whitespace()
}

/// Where the blanks on this line end.
fn skip_blanks(text: &str, at: usize) -> usize {
    text.len() - text[at..].trim_start_matches(is_blank_char).len()
}

/// Behind the end of a block, a line with a slash belongs to it.
fn skip_slash_line(text: &str, lexer: &mut Lexer) {
    let mut ahead = lexer.clone();
    let next = ahead.next();
    if let Some(token) = next
        && token.is(b'/')
        && is_alone_on_line(text, &token, &mut ahead)
    {
        *lexer = ahead;
        lexer.pos = token.end;
    } else {
        lexer.reach = lexer.reach.max(ahead.reach);
    }
}

/// Recognizes `copy ... from stdin`, whose data follows in the text.
#[derive(Default)]
struct Copy {
    words: usize,
    begins: bool,
    from: bool,
    stdin: bool,
}

impl Copy {
    fn word(&mut self, word: &str) {
        self.words += 1;
        self.begins |= self.words == 1 && word == "copy";
        self.stdin |= self.from && word == "stdin";
        self.from = word == "from";
    }

    fn is_from_stdin(&self) -> bool {
        self.begins && self.stdin
    }
}

/// Goes behind the line `\.`, if there is one.
fn skip_copy_data(text: &str, lexer: &mut Lexer) {
    let mut at = lexer.pos;
    while let Some(line) = text[at..].find('\n') {
        at += line + 1;
        let line = text[at..].split('\n').next().unwrap_or_default();
        if line.trim_end() == "\\." {
            lexer.pos = at + 2;
            lexer.reach = lexer.reach.max(at + line.len() + 1);
            return;
        }
    }
    lexer.reach = usize::MAX;
}

#[cfg(test)]
pub(crate) mod tests {
    use proptest::prelude::*;
    use querent_core::{DatabaseKind, StatementClass};

    use super::*;
    use crate::classify;

    fn bodies(text: &str, dialect: Dialect) -> Vec<&str> {
        split(text, Some(dialect))
            .into_iter()
            .filter(|piece| !piece.is_empty())
            .map(|piece| &text[piece.body])
            .collect()
    }

    #[test]
    fn a_line_command_ends_with_its_line() {
        use Dialect::{Mysql, Oracle, Sqlite};
        for (dialect, command) in [
            (Mysql, "prompt it's>"),
            (Mysql, "system echo Don't"),
            (Mysql, "source it's.sql"),
            (Mysql, "tee it's.log"),
            (Mysql, "pager echo it's"),
            (Mysql, "NoTee it's"),
            (Mysql, "warnings it's"),
            (Mysql, "help Don't"),
            (Mysql, r"\! echo it's"),
            (Mysql, r"\. it's.sql"),
            (Mysql, r"\T it's.log"),
            (Mysql, r"\C it's"),
            (Mysql, r"\R it's>"),
            (Sqlite, ".print Don't worry"),
            (Sqlite, ".read it's.sql"),
            (Oracle, "! echo it's"),
        ] {
            for newline in ["\n", "\r\n"] {
                let text = format!("{command}{newline}select 1;{newline}{command}");
                let found = bodies(&text, dialect);
                assert_eq!(
                    found,
                    [command, "select 1", command],
                    "{dialect:?} {text:?}"
                );
                // Sent to a server, it isn't a read, so no agent gets it past the one who
                // has to allow writes.
                let kind = match dialect {
                    Mysql => DatabaseKind::Mysql,
                    Sqlite => DatabaseKind::Sqlite,
                    _ => DatabaseKind::Oracle,
                };
                assert_ne!(classify(command, kind), StatementClass::Read, "{command}");
            }
        }
        // `mysql` skips a `\` and the quote behind it, and reads on in the same line.
        assert_eq!(
            bodies("\\' select 1; select 2", Mysql),
            ["\\' select 1; select 2"]
        );
    }

    #[test]
    fn statements_end_where_their_database_says() {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        let cases: &[(Dialect, &str, &[&str])] = &[
            (Postgres, "", &[]),
            (Postgres, " -- nothing\n", &[]),
            (Postgres, ";;", &[]),
            (Postgres, "select 1", &["select 1"]),
            (
                Postgres,
                "-- a\nselect ';' /* ; */; -- b;\n select 2 ;",
                &["select ';'", "select 2"],
            ),
            (
                Postgres,
                "create function f() returns int as $f$ begin; end; $f$ language plpgsql; select 1",
                &[
                    "create function f() returns int as $f$ begin; end; $f$ language plpgsql",
                    "select 1",
                ],
            ),
            (
                Postgres,
                "create function f() returns int begin atomic select case when true then 1 end; \
                 select 2; end; begin; select 1; end;",
                &[
                    "create function f() returns int begin atomic select case when true then 1 \
                     end; select 2; end",
                    "begin",
                    "select 1",
                    "end",
                ],
            ),
            (
                Postgres,
                "create rule r as on insert to t do also (delete from a; delete from b); select 1",
                &[
                    "create rule r as on insert to t do also (delete from a; delete from b)",
                    "select 1",
                ],
            ),
            // An open parenthesis takes only its own statement down.
            (Postgres, "select (1; select 2", &["select (1", "select 2"]),
            (
                Postgres,
                "\\set x 1\nselect 1 \\gx\nselect 2",
                &["\\set x 1", "select 1", "select 2"],
            ),
            (
                Postgres,
                "copy t from stdin;\n1\tit's\n\\.\nselect 1;",
                &["copy t from stdin", "select 1"],
            ),
            (
                Postgres,
                "copy t from stdin; select 1;",
                &["copy t from stdin", "select 1"],
            ),
            (
                Oracle,
                "select 1 from dual;\nbegin\n  if a then b; end if;\n  c := case when d then 1 \
                 end;\nend;\n/\nselect 2 / 3 from dual\n/\n",
                &[
                    "select 1 from dual",
                    "begin\n  if a then b; end if;\n  c := case when d then 1 end;\nend;",
                    "select 2 / 3 from dual",
                ],
            ),
            (
                Mysql,
                "select 1\\G\nselect 2\\g select '\\G';select 3",
                &["select 1", "select 2", "select '\\G'", "select 3"],
            ),
            (
                Mysql,
                "create function f(a int) returns int language javascript as $$ let x = 1; \
                 return x; $$; select 1;",
                &[
                    "create function f(a int) returns int language javascript as $$ let x = 1; \
                     return x; $$",
                    "select 1",
                ],
            ),
            // The delimiter can end within a word, right in front of a longer character.
            (Mysql, "delimiter éa\nxéa日;", &["x", "日;"]),
            (
                Mysql,
                "delimiter $$\ncreate procedure p() begin select 1; end $$\ndelimiter ;\nselect 9;",
                &["create procedure p() begin select 1; end", "select 9"],
            ),
            (
                Oracle,
                "col name format a30\nselect 1 from dual;\nvar x number\nvariable y number;\n\
                 exec :x := 1\nstart x.sql\nselect 2 from dual;",
                &[
                    "col name format a30",
                    "select 1 from dual",
                    "var x number",
                    "variable y number;",
                    "exec :x := 1",
                    "start x.sql",
                    "select 2 from dual",
                ],
            ),
            (
                Oracle,
                "set role none; set transaction read only; select 1 from dual;\nset pages 9\n\
                 select 2 from dual;",
                &[
                    "set role none",
                    "set transaction read only",
                    "select 1 from dual",
                    "set pages 9",
                    "select 2 from dual",
                ],
            ),
            (
                Oracle,
                "declare procedure p is begin null; end; begin p; end; select 1 from dual;",
                &[
                    "declare procedure p is begin null; end; begin p; end;",
                    "select 1 from dual",
                ],
            ),
            (
                Oracle,
                "create or replace function f(a number) return number is b number; begin for i in \
                 1..3 loop b := i; end loop; return b; end f; commit;",
                &[
                    "create or replace function f(a number) return number is b number; begin for \
                     i in 1..3 loop b := i; end loop; return b; end f;",
                    "commit",
                ],
            ),
            (
                Oracle,
                "create package body p as procedure a is begin null; end; procedure b; begin a; \
                 end p; select 1 from dual;",
                &[
                    "create package body p as procedure a is begin null; end; procedure b; begin \
                     a; end p;",
                    "select 1 from dual",
                ],
            ),
            (
                Oracle,
                "create package p as procedure a; type t is table of number; end; select 1 from \
                 dual;",
                &[
                    "create package p as procedure a; type t is table of number; end;",
                    "select 1 from dual",
                ],
            ),
            (
                Oracle,
                "create trigger t for insert on x compound trigger before statement is begin \
                 null; end before statement; after statement is begin null; end after statement; \
                 end t; select 1 from dual;",
                &[
                    "create trigger t for insert on x compound trigger before statement is begin \
                     null; end before statement; after statement is begin null; end after \
                     statement; end t;",
                    "select 1 from dual",
                ],
            ),
            (
                Oracle,
                "create function f return number as language java name 'x'; select 1 from dual;",
                &[
                    "create function f return number as language java name 'x';",
                    "select 1 from dual",
                ],
            ),
            (
                Oracle,
                "with function f return number is begin return 1; end; select f from dual; commit",
                &[
                    "with function f return number is begin return 1; end; select f from dual",
                    "commit",
                ],
            ),
            (
                Oracle,
                "create type t as object (a number, member function f return number); select 1 \
                 from dual;",
                &[
                    "create type t as object (a number, member function f return number)",
                    "select 1 from dual",
                ],
            ),
            (
                Oracle,
                "set define off\nprompt it's\nset transaction read only;\nselect q'[;']' from \
                 dual;",
                &[
                    "set define off",
                    "prompt it's",
                    "set transaction read only",
                    "select q'[;']' from dual",
                ],
            ),
            (
                Oracle,
                "create and compile java source named x as class A { int b; }\n/\nselect 1 from \
                 dual;",
                &[
                    "create and compile java source named x as class A { int b; }",
                    "select 1 from dual",
                ],
            ),
            (
                Mysql,
                "delimiter //\ncreate procedure p() begin select 1; select '//'; end//\n\
                 DELIMITER ;\nselect 2;",
                &[
                    "create procedure p() begin select 1; select '//'; end",
                    "select 2",
                ],
            ),
            (
                Mysql,
                "delimiter $$\nselect 1; end$$select 2$$",
                &["select 1; end", "select 2"],
            ),
            (
                Mysql,
                "create definer=`a`@`b` procedure p() begin if x then select if(a, b, c); elseif \
                 y then select 2; else while z do set z = 1; end while; end if; repeat set a = \
                 repeat('x', 3); until true end repeat; end; select 3;",
                &[
                    "create definer=`a`@`b` procedure p() begin if x then select if(a, b, c); \
                     elseif y then select 2; else while z do set z = 1; end while; end if; repeat \
                     set a = repeat('x', 3); until true end repeat; end",
                    "select 3",
                ],
            ),
            (
                Mysql,
                "create trigger t before insert on x for each row set new.a = if(new.b, 1, 2); \
                 select 1; begin; commit;",
                &[
                    "create trigger t before insert on x for each row set new.a = if(new.b, 1, 2)",
                    "select 1",
                    "begin",
                    "commit",
                ],
            ),
            (
                Mysql,
                "select 'a\\';b'; select 2",
                &["select 'a\\';b'", "select 2"],
            ),
            (
                Sqlite,
                "create temp trigger t after insert on x begin update y set a = case when 1 then \
                 2 end; delete from z; end; begin; end;",
                &[
                    "create temp trigger t after insert on x begin update y set a = case when 1 \
                     then 2 end; delete from z; end",
                    "begin",
                    "end",
                ],
            ),
        ];
        for (dialect, text, expected) in cases {
            assert_eq!(bodies(text, *dialect), *expected, "{dialect:?} {text}");
        }
    }

    #[test]
    fn commands_of_databases_without_sql_end_with_the_line() {
        let text = "get a\n\n  set b 'c;d' \nkeys *";
        let pieces = split(text, None);
        let bodies: Vec<_> = pieces.iter().map(|p| &text[p.body.clone()]).collect();
        assert_eq!(bodies, ["get a", "", "set b 'c;d'", "keys *"]);
    }

    #[test]
    fn a_line_that_starts_with_a_hash_is_a_comment() {
        let text = "# flushdb\n  #\nget a # not one\n\t# x";
        let found: Vec<_> = split(text, None)
            .into_iter()
            .filter(|piece| !piece.is_empty())
            .map(|piece| &text[piece.body])
            .collect();
        assert_eq!(found, ["get a # not one"]);
    }

    /// Running the line at the cursor must never run another one.
    #[test]
    fn where_lines_are_commands_only_the_line_at_the_position_is_meant() {
        for (text, expected) in [
            ("|flushdb\n  get b", Some("flushdb")),
            ("flushdb|\n  get b", Some("flushdb")),
            ("flushdb\n|  get b", Some("get b")),
            ("flushdb\n  get b|", Some("get b")),
            ("flushdb\n|", None),
            ("flushdb\n|\nget b", None),
            ("flushdb\n|# get b", None),
            ("flushdb\n# get b|", None),
            ("flushdb\n# get b|\n", None),
            ("flushdb\n   |", None),
            ("flushdb\r\n|\r\n", None),
            ("|", None),
        ] {
            let offset = text.find('|').unwrap();
            let text = text.replacen('|', "", 1);
            let pieces = split(&text, None);
            let found = piece_at(&text, &pieces, offset).map(|at| &text[pieces[at].body.clone()]);
            assert_eq!(found, expected, "{text:?} at {offset}");
            let document = crate::Document::new(text.clone(), None);
            let found = document.statement_at(offset).map(|p| &text[p.body.clone()]);
            assert_eq!(found, expected, "as a document: {text:?} at {offset}");
        }
    }

    #[test]
    fn the_statement_at_a_position_is_the_one_the_user_means() {
        for (text, expected) in [
            ("sel|ect 1; select 2", Some("select 1")),
            ("|select 1; select 2", Some("select 1")),
            ("select 1|; select 2", Some("select 1")),
            ("select 1;| select 2", Some("select 1")),
            ("select 1; |select 2", Some("select 2")),
            ("select 1;|select 2", Some("select 2")),
            ("select 1; select 2|", Some("select 2")),
            ("select 1; -- a|b\nselect 2", Some("select 1")),
            ("select 1;\n-- a|b\nselect 2", Some("select 2")),
            ("select 1;\n|\nselect 2", None),
            ("select 1;\n-- a|b\n\nselect 2", None),
            ("select 1\n\n|\n\n+ 1;", Some("select 1\n\n\n\n+ 1")),
            ("select 1;\n|", None),
            ("select 1  |", Some("select 1")),
            ("select 1\n|", Some("select 1")),
            ("select 1\n\n|", None),
            ("|", None),
            ("|\n\nselect 1", None),
            ("|\nselect 1", None),
            ("  | select 1", Some("select 1")),
        ] {
            let offset = text.find('|').unwrap();
            let text = text.replacen('|', "", 1);
            let pieces = split(&text, Some(Dialect::Postgres));
            let found = piece_at(&text, &pieces, offset);
            let found = found.map(|index| &text[pieces[index].body.clone()]);
            assert_eq!(found, expected, "{text:?} at {offset}");
        }
        // In the middle of a character.
        let text = "select 'é'";
        let pieces = split(text, Some(Dialect::Postgres));
        for offset in 0..20 {
            assert_eq!(piece_at(text, &pieces, offset), Some(0));
        }
    }

    pub fn any_dialect() -> impl Strategy<Value = Option<Dialect>> {
        prop::sample::select(vec![
            Some(Dialect::Postgres),
            Some(Dialect::Oracle),
            Some(Dialect::Mysql),
            Some(Dialect::Sqlite),
            None,
        ])
    }

    /// Text made of everything that matters to the splitter, and of anything else.
    pub fn sql_like() -> impl Strategy<Value = String> {
        let parts = prop::sample::select(vec![
            ";",
            ";",
            "'",
            "\"",
            "`",
            "[",
            "]",
            "(",
            ")",
            "$$",
            "$a$",
            "$",
            "/",
            "\n/\n",
            "\n",
            "\r",
            " ",
            " ",
            "--",
            "-- ",
            "#",
            "/*",
            "*/",
            "/*!",
            "\\",
            "\\.",
            "\n\\.\n",
            "\\G",
            "set ",
            "transaction ",
            "e'",
            "q'[",
            "]'",
            "q'é",
            "é'",
            "é",
            "日",
            "1.5",
            "1e",
            ".",
            ":",
            "@",
            "select ",
            "begin ",
            "end ",
            "end;",
            "case ",
            "if ",
            "then ",
            "loop ",
            "declare ",
            "create ",
            "function ",
            "package ",
            "body ",
            "trigger ",
            "or replace ",
            "is ",
            "as ",
            "atomic ",
            "rule ",
            "delimiter //\n",
            "//",
            "delimiter ;\n",
            "delimiter é\n",
            "copy t from stdin;",
            "java ",
            "with ",
            "set x\n",
            "prompt ",
            "-\n",
            "x",
        ]);
        prop_oneof![
            4 => prop::collection::vec(parts, 0..40).prop_map(|parts| parts.concat()),
            1 => any::<String>(),
        ]
    }

    /// Without files for the failures: a case that matters becomes a test of its own.
    pub fn config() -> ProptestConfig {
        ProptestConfig {
            failure_persistence: None,
            ..ProptestConfig::default()
        }
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn nothing_is_ever_lost(text in sql_like(), dialect in any_dialect()) {
            let pieces = split(&text, dialect);
            let mut at = 0;
            let mut joined = String::new();
            for piece in &pieces {
                prop_assert_eq!(piece.start, at);
                prop_assert!(piece.end > piece.start);
                prop_assert!(piece.start <= piece.body.start && piece.body.end <= piece.end);
                joined += &text[piece.start..piece.body.start];
                joined += &text[piece.body.clone()];
                joined += &text[piece.body.end..piece.end];
                at = piece.end;
            }
            prop_assert_eq!(joined, text.clone());
            for offset in 0..text.len() + 2 {
                piece_at(&text, &pieces, offset);
            }
        }

        /// What the driver gets must not split into more.
        #[test]
        fn a_statement_on_its_own_stays_one(text in sql_like(), dialect in any_dialect()) {
            // With another delimiter, a statement may hold semicolons.
            let text = text.replace("delimiter", "x");
            for piece in split(&text, dialect) {
                let body = &text[piece.body];
                let again = split(body, dialect);
                let statements = again.iter().filter(|piece| !piece.is_empty()).count();
                prop_assert!(statements <= 1, "{:?}", body);
            }
        }
    }
}
