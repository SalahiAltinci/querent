//! Cuts SQL into tokens, by the rules that each database has for quotes and comments. Any text
//! works, also half a statement.

use crate::Dialect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A name without quotes, or a keyword.
    Word,
    /// A name in quotes.
    Quoted,
    /// Also dollar quotes and `q'[...]'`.
    String,
    Number,
    /// A placeholder such as `$1`, `:name` or `?`, or a variable such as `@x`.
    Param,
    /// One ASCII character.
    Symbol(u8),
    LineComment,
    BlockComment,
    /// `/*! ... */`, which MySQL executes.
    Executable,
    /// Where the user is typing. Never comes from the lexer.
    Cursor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    /// False when the text ends inside of a quote or comment.
    pub closed: bool,
}

impl Token {
    pub fn is_comment(&self) -> bool {
        matches!(self.kind, Kind::LineComment | Kind::BlockComment)
    }

    pub fn is(&self, symbol: u8) -> bool {
        self.kind == Kind::Symbol(symbol)
    }
}

#[derive(Clone)]
pub(crate) struct Lexer<'a> {
    text: &'a str,
    bytes: &'a [u8],
    dialect: Dialect,
    pub pos: usize,
    /// All bytes before this one have been looked at, and none behind it.
    pub reach: usize,
    /// Whether `\'` in an ordinary string is a quote. Servers can be set to the other way.
    pub backslash: bool,
    /// Whether `"` surrounds a name. In MySQL it is a string, unless the server is set to this.
    pub quoted_names: bool,
    /// Whether `$$` is a quote in MySQL. MariaDB reads it as a name.
    pub dollar_quotes: bool,
    /// Nothing behind here ends a `$$`, so nobody has to look again.
    no_dollars: bool,
}

pub(crate) fn is_word_start(byte: u8) -> bool {
    // Letters beyond ASCII are fine everywhere, and so is, in PostgreSQL, anything else there.
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

pub(crate) fn is_word_part(byte: u8, dialect: Dialect) -> bool {
    is_word_start(byte)
        || byte.is_ascii_digit()
        || byte == b'$'
        || (byte == b'#' && dialect == Dialect::Oracle)
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

impl<'a> Lexer<'a> {
    /// `start` has to be at the beginning of a character.
    pub fn new(text: &'a str, start: usize, dialect: Dialect) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            dialect,
            pos: start,
            reach: start,
            backslash: dialect == Dialect::Mysql,
            quoted_names: dialect != Dialect::Mysql,
            dollar_quotes: true,
            no_dollars: false,
        }
    }

    fn peek(&mut self, ahead: usize) -> Option<u8> {
        let at = self.pos + ahead;
        self.reach = self.reach.max(at + 1);
        self.bytes.get(at).copied()
    }

    fn rest_starts_with(&mut self, symbols: &[u8]) -> bool {
        self.reach = self.reach.max(self.pos + symbols.len());
        self.bytes[self.pos..].starts_with(symbols)
    }

    pub fn skip_space(&mut self) {
        while self.peek(0).is_some_and(is_space) {
            self.pos += 1;
        }
    }

    /// Goes to the end of the line, before the line break.
    pub fn skip_line(&mut self) {
        while self.peek(0).is_some_and(|byte| byte != b'\n') {
            self.pos += 1;
        }
    }

    pub fn next(&mut self) -> Option<Token> {
        self.skip_space();
        let start = self.pos;
        let first = self.peek(0)?;
        let (kind, closed) = self.token(first);
        // Whatever comes next can depend on this.
        self.peek(0);
        debug_assert!(self.pos > start && self.text.is_char_boundary(self.pos));
        Some(Token {
            kind,
            start,
            end: self.pos,
            closed,
        })
    }

    fn token(&mut self, first: u8) -> (Kind, bool) {
        let dialect = self.dialect;
        match first {
            b'-' if self.rest_starts_with(b"--") && self.dashes_are_a_comment() => {
                (Kind::LineComment, self.line_comment())
            }
            b'#' if dialect == Dialect::Mysql => (Kind::LineComment, self.line_comment()),
            b'/' if self.rest_starts_with(b"/*") => self.block_comment(),
            b'\'' => (Kind::String, self.string(self.backslash)),
            b'"' if !self.quoted_names => (Kind::String, self.quoted(b'"', self.backslash)),
            b'"' => (Kind::Quoted, self.quoted(b'"', false)),
            b'`' if matches!(dialect, Dialect::Mysql | Dialect::Sqlite) => {
                (Kind::Quoted, self.quoted(b'`', false))
            }
            b'[' if dialect == Dialect::Sqlite => {
                let closed = self.until(b"]");
                (Kind::Quoted, closed)
            }
            b'$' if dialect == Dialect::Postgres => self.dollar(),
            // The body of a function in another language, since version 9.
            b'$' if dialect == Dialect::Mysql && self.dollar_quotes && self.dollar_quote_ends() => {
                self.pos += 2;
                (Kind::String, self.until(b"$$"))
            }
            b'$' if self.peek(1).is_some_and(|b| b == b'$' || is_word_start(b)) => {
                // `$if` in Oracle, a parameter in SQLite, a name in MySQL.
                self.pos += 1;
                self.word_rest();
                let kind = match dialect {
                    Dialect::Mysql => Kind::Word,
                    _ => Kind::Param,
                };
                (kind, true)
            }
            b':' if self.is_parameter() => self.parameter(),
            b'?' if matches!(dialect, Dialect::Mysql | Dialect::Sqlite) => {
                self.pos += 1;
                self.digits();
                (Kind::Param, true)
            }
            b'@' if matches!(dialect, Dialect::Mysql | Dialect::Sqlite) => {
                self.pos += 1;
                if self.peek(0) == Some(b'@') {
                    self.pos += 1;
                }
                match self.peek(0) {
                    Some(mark @ (b'\'' | b'"' | b'`')) => {
                        // The part behind `@` follows the rules of what it looks like.
                        let string = mark == b'\'' || (mark == b'"' && !self.quoted_names);
                        return (Kind::Param, self.quoted(mark, string && self.backslash));
                    }
                    _ => {
                        while self
                            .peek(0)
                            .is_some_and(|byte| byte == b'.' || is_word_part(byte, dialect))
                        {
                            self.pos += 1;
                        }
                    }
                }
                (Kind::Param, true)
            }
            b'0'..=b'9' => (self.number(), true),
            b'.' if self.peek(1).is_some_and(|b| b.is_ascii_digit()) && !self.follows_a_name() => {
                (self.number(), true)
            }
            _ if is_word_start(first) => self.word(first),
            _ => {
                self.pos += 1;
                (Kind::Symbol(first), true)
            }
        }
    }

    /// Goes behind the next `end`. False when there is none.
    fn until(&mut self, end: &[u8]) -> bool {
        let found = self.bytes[self.pos..]
            .windows(end.len())
            .position(|window| window == end);
        match found {
            Some(at) => self.pos += at + end.len(),
            None => self.pos = self.bytes.len(),
        }
        self.reach = self.reach.max(self.pos + usize::from(found.is_none()));
        found.is_some()
    }

    fn dashes_are_a_comment(&mut self) -> bool {
        // In MySQL, `5--1` is a calculation.
        self.dialect != Dialect::Mysql
            || self
                .peek(2)
                .is_none_or(|byte| is_space(byte) || byte.is_ascii_control())
    }

    fn line_comment(&mut self) -> bool {
        let ends = |byte| match self.dialect {
            Dialect::Postgres => byte == b'\n' || byte == b'\r',
            _ => byte == b'\n',
        };
        let rest = &self.bytes[self.pos..];
        let length = rest.iter().position(|&byte| ends(byte));
        self.pos += length.unwrap_or(rest.len());
        self.peek(0);
        true
    }

    fn block_comment(&mut self) -> (Kind, bool) {
        let mysql = self.dialect == Dialect::Mysql;
        let kind = if mysql && (self.peek(2) == Some(b'!') || self.rest_starts_with(b"/*M!")) {
            Kind::Executable
        } else {
            Kind::BlockComment
        };
        self.pos += 2;
        let mut depth = 1;
        while depth > 0 {
            match self.peek(0) {
                None => {
                    // SQLite is fine with a comment that doesn't end.
                    return (kind, self.dialect == Dialect::Sqlite);
                }
                Some(b'*') if self.peek(1) == Some(b'/') => {
                    self.pos += 2;
                    depth -= 1;
                }
                Some(b'/') if self.dialect == Dialect::Postgres && self.peek(1) == Some(b'*') => {
                    self.pos += 2;
                    depth += 1;
                }
                Some(_) => self.pos += 1,
            }
        }
        (kind, true)
    }

    /// Between two marks, where the mark itself is written twice.
    fn quoted(&mut self, mark: u8, backslash: bool) -> bool {
        self.pos += 1;
        loop {
            match self.peek(0) {
                None => return false,
                Some(b'\\') if backslash => self.pos = (self.pos + 2).min(self.bytes.len()),
                Some(byte) if byte == mark => {
                    self.pos += 1;
                    if self.peek(0) != Some(mark) {
                        // An escape can have left the position inside of a character.
                        return true;
                    }
                    self.pos += 1;
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    fn string(&mut self, backslash: bool) -> bool {
        loop {
            if !self.quoted(b'\'', backslash) {
                return false;
            }
            // In PostgreSQL, 'a'
            // 'b' is one string, and `e` at the beginning counts for both parts.
            if self.dialect != Dialect::Postgres {
                return true;
            }
            let mut ahead = self.clone();
            let mut line = false;
            loop {
                let from = ahead.pos;
                ahead.skip_space();
                line |= ahead.bytes[from..ahead.pos]
                    .iter()
                    .any(|byte| matches!(byte, b'\n' | b'\r'));
                if !ahead.rest_starts_with(b"--") {
                    break;
                }
                ahead.line_comment();
            }
            let goes_on = line && ahead.peek(0) == Some(b'\'');
            self.reach = self.reach.max(ahead.reach);
            if !goes_on {
                return true;
            }
            self.pos = ahead.pos;
        }
    }

    /// `$1`, `$$...$$` or `$tag$...$tag$`.
    fn dollar(&mut self) -> (Kind, bool) {
        if self.peek(1).is_some_and(|byte| byte.is_ascii_digit()) {
            self.pos += 1;
            self.digits();
            return (Kind::Param, true);
        }
        let mut length = 1;
        while self
            .peek(length)
            .is_some_and(|b| is_word_start(b) || (length > 1 && b.is_ascii_digit()))
        {
            length += 1;
        }
        if self.peek(length) != Some(b'$') {
            self.pos += 1;
            return (Kind::Symbol(b'$'), true);
        }
        let tag = &self.bytes[self.pos..=self.pos + length];
        self.pos += tag.len();
        (Kind::String, self.until(tag))
    }

    /// Whether here is a `$$` with a partner. In MySQL it is a name otherwise.
    fn dollar_quote_ends(&mut self) -> bool {
        if self.no_dollars || !self.rest_starts_with(b"$$") {
            return false;
        }
        let mut ahead = self.clone();
        ahead.pos += 2;
        let found = ahead.until(b"$$");
        self.reach = self.reach.max(ahead.reach);
        self.no_dollars = !found;
        found
    }

    fn is_parameter(&mut self) -> bool {
        let before = self.pos.checked_sub(1).map(|at| self.bytes[at]);
        // `a[1:n]` and `x::text`, and the label in `again:loop`.
        let after_value =
            before.is_some_and(|b| is_word_part(b, self.dialect) || b":)]\"'`".contains(&b));
        let next = self.peek(1);
        !after_value
            && next.is_some_and(|byte| {
                is_word_start(byte)
                    || byte.is_ascii_digit()
                    // Variables of psql: `:'name'`.
                    || (self.dialect == Dialect::Postgres && matches!(byte, b'\'' | b'"'))
            })
    }

    fn parameter(&mut self) -> (Kind, bool) {
        self.pos += 1;
        match self.peek(0) {
            Some(mark @ (b'\'' | b'"')) => (Kind::Param, self.quoted(mark, false)),
            _ => {
                self.word_rest();
                (Kind::Param, true)
            }
        }
    }

    fn digits(&mut self) {
        while self.peek(0).is_some_and(|byte| byte.is_ascii_digit()) {
            self.pos += 1;
        }
    }

    fn follows_a_name(&self) -> bool {
        self.pos.checked_sub(1).is_some_and(|at| {
            let before = self.bytes[at];
            is_word_part(before, self.dialect) || b"\"`])".contains(&before)
        })
    }

    fn number(&mut self) -> Kind {
        let start = self.pos;
        if self.peek(0) == Some(b'0')
            && self.peek(1).is_some_and(|byte| b"xXbBoO".contains(&byte))
            && self.peek(2).is_some_and(|byte| byte.is_ascii_hexdigit())
        {
            self.word_rest();
            // `0x1g` is a name in MySQL.
            let digits = &self.bytes[start + 2..self.pos];
            let number = match self.bytes[start + 1] {
                b'x' => digits.iter().all(u8::is_ascii_hexdigit),
                b'b' => digits.iter().all(|digit| matches!(digit, b'0' | b'1')),
                _ => false,
            };
            return match self.dialect {
                Dialect::Mysql if !number => Kind::Word,
                _ => Kind::Number,
            };
        }
        let digits = |lexer: &mut Self| {
            while lexer
                .peek(0)
                .is_some_and(|byte| byte.is_ascii_digit() || byte == b'_')
            {
                lexer.pos += 1;
            }
        };
        digits(self);
        // Not in `1..10`.
        if self.peek(0) == Some(b'.') && self.peek(1) != Some(b'.') {
            self.pos += 1;
            digits(self);
        } else if self.dialect == Dialect::Mysql
            && self
                .peek(0)
                .is_some_and(|byte| is_word_part(byte, Dialect::Mysql))
            && !self.exponent_follows()
        {
            // Names can begin with digits.
            self.word_rest();
            return Kind::Word;
        }
        if self.exponent_follows() {
            self.pos += 2;
            self.digits();
        }
        if self.dialect == Dialect::Oracle
            && self.peek(0).is_some_and(|byte| b"fFdD".contains(&byte))
            && self
                .peek(1)
                .is_none_or(|byte| !is_word_part(byte, Dialect::Oracle))
        {
            self.pos += 1;
        }
        debug_assert!(self.pos > start);
        Kind::Number
    }

    fn exponent_follows(&mut self) -> bool {
        self.peek(0).is_some_and(|byte| byte | 0x20 == b'e')
            && match self.peek(1) {
                Some(b'+' | b'-') => self.peek(2).is_some_and(|byte| byte.is_ascii_digit()),
                next => next.is_some_and(|byte| byte.is_ascii_digit()),
            }
    }

    fn word_rest(&mut self) {
        while self
            .peek(0)
            .is_some_and(|byte| is_word_part(byte, self.dialect))
        {
            self.pos += 1;
        }
    }

    /// A word, or a string with letters in front of it.
    fn word(&mut self, first: u8) -> (Kind, bool) {
        let start = self.pos;
        self.word_rest();
        let length = self.pos - start;
        let first = first.to_ascii_lowercase();
        let next = self.peek(0);
        match self.dialect {
            Dialect::Postgres if length == 1 && next == Some(b'\'') && b"bxen".contains(&first) => {
                (Kind::String, self.string(first == b'e' || self.backslash))
            }
            Dialect::Postgres if length == 1 && first == b'u' && next == Some(b'&') => {
                match self.peek(1) {
                    Some(b'\'') => {
                        self.pos += 1;
                        (Kind::String, self.string(self.backslash))
                    }
                    Some(b'"') => {
                        self.pos += 1;
                        (Kind::Quoted, self.quoted(b'"', false))
                    }
                    _ => (Kind::Word, true),
                }
            }
            Dialect::Oracle if next == Some(b'\'') => {
                let prefix = self.text[start..self.pos].to_ascii_lowercase();
                match prefix.as_str() {
                    "q" | "nq" => (Kind::String, self.oracle_quote()),
                    "n" => (Kind::String, self.string(false)),
                    _ => (Kind::Word, true),
                }
            }
            Dialect::Mysql | Dialect::Sqlite
                if length == 1 && next == Some(b'\'') && b"xbn".contains(&first) =>
            {
                (Kind::String, self.string(self.backslash))
            }
            _ => (Kind::Word, true),
        }
    }

    /// `q'[...]'`: ends with the partner of the first character and a quote.
    fn oracle_quote(&mut self) -> bool {
        self.pos += 1;
        let open = self.text[self.pos..].chars().next();
        self.peek(3);
        let Some(open) = open else {
            return false;
        };
        self.pos += open.len_utf8();
        let close = match open {
            '[' => ']',
            '{' => '}',
            '(' => ')',
            '<' => '>',
            other => other,
        };
        self.until(format!("{close}'").as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str, dialect: Dialect) -> String {
        let mut lexer = Lexer::new(text, 0, dialect);
        let mut parts = Vec::new();
        while let Some(token) = lexer.next() {
            let text = &text[token.start..token.end];
            let open = if token.closed { "" } else { "…" };
            parts.push(match token.kind {
                Kind::Word => format!("w<{text}>{open}"),
                Kind::Quoted => format!("q<{text}>{open}"),
                Kind::String => format!("s<{text}>{open}"),
                Kind::Number => format!("n<{text}>{open}"),
                Kind::Param => format!("p<{text}>{open}"),
                Kind::Symbol(_) => text.to_owned(),
                Kind::LineComment | Kind::BlockComment => format!("c<{text}>{open}"),
                Kind::Executable => format!("x<{text}>{open}"),
                Kind::Cursor => unreachable!(),
            });
        }
        parts.join(" ")
    }

    #[test]
    fn each_database_has_its_own_quotes_and_comments() {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        for (dialect, text, expected) in [
            (Postgres, "a/* /* */ */b", "w<a> c</* /* */ */> w<b>"),
            (Mysql, "a/* /* */ b", "w<a> c</* /* */> w<b>"),
            (Postgres, "/* /* */", "c</* /* */>…"),
            (Sqlite, "/* x", "c</* x>"),
            (Postgres, "1--1\n2", "n<1> c<--1> n<2>"),
            (Postgres, "--a\rb", "c<--a> w<b>"),
            (Mysql, "1--1", "n<1> - - n<1>"),
            (Mysql, "0x1f 0b1 0x1g 0b2", "n<0x1f> n<0b1> w<0x1g> w<0b2>"),
            (Mysql, r"@'a\'b' @`a\`", r"p<@'a\'b'> p<@`a\`>"),
            (Sqlite, r"@'a\'", r"p<@'a\'>"),
            (Mysql, "1-- 1", "n<1> c<-- 1>"),
            (Mysql, "a#b\nc", "w<a> c<#b> w<c>"),
            (Oracle, "a#b", "w<a#b>"),
            (Mysql, "/*!50001 x*/", "x</*!50001 x*/>"),
            (Postgres, "'a''b' 'c\\'", "s<'a''b'> s<'c\\'>"),
            (Mysql, r"'a\'b' 'c\\'", r"s<'a\'b'> s<'c\\'>"),
            (
                Postgres,
                r"e'a\'b' E'\\' xe'\'",
                r"s<e'a\'b'> s<E'\\'> w<xe> s<'\'>",
            ),
            (Postgres, "'a' 'b'", "s<'a'> s<'b'>"),
            (Postgres, "'a'\n -- c\n 'b'", "s<'a'\n -- c\n 'b'>"),
            (Postgres, "e'a'\n'\\''", "s<e'a'\n'\\''>"),
            (
                Postgres,
                "u&'\\' U&\"a\" u&b",
                "s<u&'\\'> q<U&\"a\"> w<u> & w<b>",
            ),
            (Postgres, "$$a;$b$c$$ x", "s<$$a;$b$c$$> w<x>"),
            (Postgres, "$a1$ $$ $a1$", "s<$a1$ $$ $a1$>"),
            (Mysql, "$$a;b$$ $a $$", "s<$$a;b$$> w<$a> w<$$>"),
            (Postgres, "$1a $1 $ a$b$c", "p<$1> w<a> p<$1> $ w<a$b$c>"),
            (Postgres, "$a$ $A$", "s<$a$ $A$>…"),
            (
                Oracle,
                "q'[a']b]' Q'!a'!' nq'(')'",
                "s<q'[a']b]'> s<Q'!a'!'> s<nq'(')'>",
            ),
            (Oracle, "q'éa'é' xq'a'", "s<q'éa'é'> w<xq> s<'a'>"),
            (Mysql, "\"a\" `b``c`", "s<\"a\"> q<`b``c`>"),
            (
                Sqlite,
                "\"a\" [b c] `d` x'00'",
                "q<\"a\"> q<[b c]> q<`d`> s<x'00'>",
            ),
            (
                Postgres,
                "a[1:n] x::int :n :'v'",
                "w<a> [ n<1> : w<n> ] w<x> : : w<int> p<:n> p<:'v'>",
            ),
            (
                Mysql,
                "@a @@global.b @'c' ? 1a 1e5 1e",
                "p<@a> p<@@global.b> p<@'c'> p<?> w<1a> n<1e5> w<1e>",
            ),
            (
                Postgres,
                "1.5e-3 .5 1..2 0x1F 1_000",
                "n<1.5e-3> n<.5> n<1> . n<.2> n<0x1F> n<1_000>",
            ),
            (
                Oracle,
                "1.5f 2d 3dx :new.id",
                "n<1.5f> n<2d> n<3> w<dx> p<:new> . w<id>",
            ),
            (Postgres, "größe ÅB", "w<größe> w<ÅB>"),
            (Mysql, "'a\\", "s<'a\\>…"),
            (Mysql, "'\\é'", "s<'\\é'>"),
            (Postgres, "\"a", "q<\"a>…"),
        ] {
            assert_eq!(show(text, dialect), expected, "{dialect:?} {text}");
        }
    }
}
