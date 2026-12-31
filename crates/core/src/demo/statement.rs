//! Reads the few statements that the demo database understands.

use std::time::Duration;

use super::shop;
use crate::{Error, ErrorKind};

#[derive(Debug, PartialEq)]
pub enum Statement {
    Read {
        relation: String,
        limit: usize,
    },
    Value(Option<String>),
    Rows {
        count: usize,
        time: Duration,
    },
    Sleep(Duration),
    Notice(String),
    Fail {
        message: String,
        position: usize,
        notice: Option<String>,
    },
    Disconnect,
    Write {
        affected: u64,
    },
    ChangeSchema {
        /// As in PostgreSQL, a read-only session can create a temporary table.
        temporary: bool,
    },
    Begin,
    Commit,
    Rollback,
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// In lower case.
    Word(String),
    Number(f64),
    Text(String),
    Symbol(char),
    End,
}

#[derive(Debug, Clone)]
struct Token {
    kind: Kind,
    /// In characters.
    position: usize,
}

pub fn parse(text: &str) -> Result<Statement, Error> {
    let tokens = tokens(text)?;
    if let Some(end) = tokens
        .iter()
        .position(|token| token.kind == Kind::Symbol(';'))
        && tokens[end + 1].kind != Kind::End
    {
        return Err(Error::new(
            ErrorKind::SeveralStatements,
            "this is more than one statement",
        )
        .position(tokens[end + 1].position));
    }
    let mut parser = Parser { tokens, next: 0 };
    let first = parser.advance();
    let word = match &first.kind {
        Kind::Word(word) => word.as_str(),
        _ => "",
    };
    match word {
        "select" => {
            let statement = parser.select()?;
            parser.end()?;
            Ok(statement)
        }
        "begin" | "start" => Ok(Statement::Begin),
        "commit" | "end" => Ok(Statement::Commit),
        "rollback" => Ok(Statement::Rollback),
        "insert" | "delete" | "update" | "truncate" => parser.write(word),
        "create" | "alter" | "drop" => Ok(Statement::ChangeSchema {
            temporary: word == "create"
                && (parser.accept_word("temporary") || parser.accept_word("temp")),
        }),
        _ => Err(unexpected(&first).hint(
            "The demo database knows only a few statements, for example \
             `select * from orders` and `select rows(100)`.",
        )),
    }
}

struct Parser {
    /// Ends with `Kind::End`.
    tokens: Vec<Token>,
    next: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.next]
    }

    /// Stays at the end once it is there.
    fn advance(&mut self) -> Token {
        let token = self.peek().clone();
        self.next = (self.next + 1).min(self.tokens.len() - 1);
        token
    }

    fn accept(&mut self, kind: &Kind) -> bool {
        let found = self.peek().kind == *kind;
        if found {
            self.advance();
        }
        found
    }

    fn accept_word(&mut self, word: &str) -> bool {
        self.accept(&Kind::Word(word.to_owned()))
    }

    fn expect(&mut self, symbol: char) -> Result<(), Error> {
        if self.accept(&Kind::Symbol(symbol)) {
            Ok(())
        } else {
            Err(unexpected(self.peek()))
        }
    }

    fn end(&mut self) -> Result<(), Error> {
        self.accept(&Kind::Symbol(';'));
        match self.peek().kind {
            Kind::End => Ok(()),
            _ => Err(unexpected(self.peek())),
        }
    }

    fn number(&mut self) -> Result<f64, Error> {
        let token = self.advance();
        match token.kind {
            Kind::Number(number) => Ok(number),
            _ => Err(unexpected(&token)),
        }
    }

    fn seconds(&mut self) -> Result<Duration, Error> {
        let position = self.peek().position;
        Duration::try_from_secs_f64(self.number()?).map_err(|_| {
            Error::new(ErrorKind::Statement, "this time is out of range").position(position)
        })
    }

    /// The name of a table or view that exists.
    fn relation(&mut self) -> Result<String, Error> {
        let mut token = self.advance();
        if token.kind == Kind::Word("shop".to_owned()) && self.accept(&Kind::Symbol('.')) {
            token = self.advance();
        }
        let Kind::Word(name) = &token.kind else {
            return Err(unexpected(&token));
        };
        if shop::exists(name) {
            return Ok(name.clone());
        }
        Err(Error::new(
            ErrorKind::Statement,
            format!("there is no table or view `{name}`"),
        )
        .code("42P01")
        .hint("There are customers, products, orders, order_lines and customer_totals.")
        .position(token.position))
    }

    fn select(&mut self) -> Result<Statement, Error> {
        let token = self.advance();
        let function = match token.kind {
            Kind::Symbol('*') => {
                if !self.accept_word("from") {
                    return Err(unexpected(self.peek()));
                }
                let relation = self.relation()?;
                let limit = if self.accept_word("limit") {
                    self.number()? as usize
                } else {
                    usize::MAX
                };
                return Ok(Statement::Read { relation, limit });
            }
            Kind::Number(number) => return Ok(Statement::Value(Some(number.to_string()))),
            Kind::Text(text) => return Ok(Statement::Value(Some(text))),
            Kind::Word(word) if word == "null" => return Ok(Statement::Value(None)),
            Kind::Word(ref word) => word.as_str(),
            _ => return Err(unexpected(&token)),
        };
        let name = function.to_owned();
        if name == "shop" && self.accept(&Kind::Symbol('.')) {
            return self.select();
        }
        self.expect('(')?;
        let statement = match name.as_str() {
            "rows" => Statement::Rows {
                count: self.number()? as usize,
                time: if self.accept(&Kind::Symbol(',')) {
                    self.seconds()?
                } else {
                    Duration::ZERO
                },
            },
            "sleep" => Statement::Sleep(self.seconds()?),
            "text" => {
                // More than this wouldn't fit into a message anyway.
                let length = (self.number()? as usize).min(100_000_000);
                Statement::Value(Some("querent ".chars().cycle().take(length).collect()))
            }
            "notice" | "fail" => {
                let argument = self.advance();
                match argument.kind {
                    Kind::Text(message) if name == "fail" => Statement::Fail {
                        message,
                        position: argument.position,
                        notice: if self.accept(&Kind::Symbol(',')) {
                            let notice = self.advance();
                            let Kind::Text(text) = notice.kind else {
                                return Err(unexpected(&notice));
                            };
                            Some(text)
                        } else {
                            None
                        },
                    },
                    Kind::Text(message) => Statement::Notice(message),
                    _ => return Err(unexpected(&argument)),
                }
            }
            "disconnect" => Statement::Disconnect,
            _ => {
                return Err(Error::new(
                    ErrorKind::Statement,
                    format!("there is no function `{name}`"),
                )
                .code("42883")
                .position(token.position));
            }
        };
        self.expect(')')?;
        Ok(statement)
    }

    /// Looks only at the table, the rest is up to the reader's imagination.
    fn write(&mut self, word: &str) -> Result<Statement, Error> {
        let _ = match word {
            "insert" => self.accept_word("into"),
            "delete" => self.accept_word("from"),
            "truncate" => self.accept_word("table"),
            _ => false,
        };
        let relation = self.relation()?;
        let affected = match word {
            "insert" => 1,
            _ => shop::rows(&relation).1.len() as u64,
        };
        Ok(Statement::Write { affected })
    }
}

fn unexpected(token: &Token) -> Error {
    let found = match &token.kind {
        Kind::Word(word) => format!("`{word}`"),
        Kind::Number(number) => format!("`{number}`"),
        Kind::Text(_) => "a text".to_owned(),
        Kind::Symbol(symbol) => format!("`{symbol}`"),
        Kind::End => "the end".to_owned(),
    };
    Error::new(
        ErrorKind::Statement,
        format!("syntax error: {found} doesn't fit here"),
    )
    .code("42601")
    .position(token.position)
}

fn tokens(text: &str) -> Result<Vec<Token>, Error> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    let unclosed = |position| {
        Error::new(ErrorKind::Statement, "this quote or comment has no end")
            .code("42601")
            .position(position)
    };
    while let Some(&char) = chars.get(i) {
        let position = i;
        let rest = &chars[i..];
        let kind = if char.is_whitespace() {
            i += 1;
            continue;
        } else if rest.starts_with(&['-', '-']) {
            i += rest.iter().take_while(|c| **c != '\n').count();
            continue;
        } else if rest.starts_with(&['/', '*']) {
            let end = rest[2..].windows(2).position(|pair| pair == ['*', '/']);
            i += end.ok_or_else(|| unclosed(position))? + 4;
            continue;
        } else if char == '\'' || char == '"' {
            let mut content = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err(unclosed(position)),
                    Some(c) if *c == char && chars.get(i + 1) == Some(&char) => {
                        content.push(char);
                        i += 2;
                    }
                    Some(c) if *c == char => break,
                    Some(c) => {
                        content.push(*c);
                        i += 1;
                    }
                }
            }
            i += 1;
            if char == '"' {
                Kind::Word(content)
            } else {
                Kind::Text(content)
            }
        } else if char.is_ascii_digit() {
            let length = rest
                .iter()
                .take_while(|c| c.is_ascii_digit() || **c == '.')
                .count();
            i += length;
            let digits: String = rest[..length].iter().collect();
            Kind::Number(digits.parse().map_err(|_| {
                Error::new(ErrorKind::Statement, "this is not a number").position(position)
            })?)
        } else if char.is_alphanumeric() || char == '_' {
            let length = rest
                .iter()
                .take_while(|c| c.is_alphanumeric() || **c == '_')
                .count();
            i += length;
            Kind::Word(rest[..length].iter().collect::<String>().to_lowercase())
        } else {
            i += 1;
            Kind::Symbol(char)
        };
        tokens.push(Token { kind, position });
    }
    tokens.push(Token {
        kind: Kind::End,
        position: chars.len(),
    });
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_statement_is_refused_wherever_it_hides() {
        for text in [
            "select 1; select 2",
            "select 1;;",
            "select 1; -- one\n delete from orders",
            "select '\\'; delete from orders --'",
            "/* ; */ select 1 /* ; */ ; commit",
        ] {
            let error = parse(text).unwrap_err();
            assert_eq!(error.kind, ErrorKind::SeveralStatements, "{text}");
        }
        assert_eq!(
            parse("select 'a;b' ; -- ; end").unwrap(),
            Statement::Value(Some("a;b".to_owned()))
        );
    }

    #[test]
    fn mistakes_are_marked_where_they_are() {
        for (text, position) in [
            ("selct 1", 0),
            ("select * from ordrs", 14),
            ("select * from orders where", 21),
            ("select 'ü", 7),
            ("select", 6),
            ("", 0),
            ("select rows('a')", 12),
            ("select sleep(1e)", 14),
            ("select nothing(1)", 7),
        ] {
            assert_eq!(parse(text).unwrap_err().position, Some(position), "{text}");
        }
    }
}
