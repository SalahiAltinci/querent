//! Reads the statements that agents usually send, and explains every token of them: as the verb, a
//! table, a column, a type, a literal, an operator or function that only computes, or a keyword at
//! its place. Whatever isn't explained makes the whole statement unread, and then the user reads
//! `MAYBE MORE`. So a case that nobody has thought of costs a warning, and never a wrong promise.
//!
//! What the names mean isn't known here. `world.rs` compares them with what the database says,
//! because a name that isn't a column can be a call of a function: `values (wipe, 1)` in Oracle.

mod define;

use std::ops::Range;

use querent_core::facts::Change;

use crate::{
    Dialect,
    token::{Kind, Lexer, Token},
};

pub(crate) use define::{Part, is_innodb};

/// A part of a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ident {
    /// As the database compares it.
    pub key: String,
    /// As it was written, without quotes.
    pub shown: String,
}

pub(crate) type Name = Vec<Ident>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    pub name: Name,
    alias: Option<String>,
    /// `excluded` in an upsert: a bare column never means it.
    only_qualified: bool,
}

/// Something that has to be a column of one of these tables. The database takes the innermost query
/// that has one. If none has it, the name is something else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColumnUse {
    pub name: Ident,
    pub tables: Vec<usize>,
}

/// Which rows of the first table an `update` or `delete` means.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Rows {
    /// The table and its short name, as in the text.
    pub table: Range<usize>,
    pub condition: Option<Range<usize>>,
    pub limit: Option<u64>,
    /// Other tables have a say in it, and can name a row more than once.
    pub is_joined: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Conflict {
    /// An error, or the row is left out.
    None,
    Update,
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum What {
    Insert {
        /// `None` when a query says it.
        rows: Option<u64>,
        conflict: Conflict,
        /// What an upsert changes.
        updated: Vec<Ident>,
    },
    Update {
        columns: Vec<Ident>,
        rows: Rows,
    },
    Delete(Rows),
    /// All of the tables.
    Truncate {
        cascade: bool,
    },
    CreateTable {
        /// `None` when a query says it.
        columns: Option<Vec<Ident>>,
        if_missing: bool,
        is_temporary: bool,
    },
    CreateIndex(Option<Name>),
    Alter(Vec<Part>),
    Drop {
        object: String,
        names: Vec<Name>,
        cascade: bool,
    },
    /// A function, a trigger and the like. Creating it runs nothing of it.
    Code {
        words: String,
        object: String,
        name: Name,
    },
    /// An `enum` or a sequence, which later statements can name.
    Named(Name),
    /// All of it in words.
    Said(String),
    /// `analyze` and the like, which compute what indexes compute.
    Care,
    Comment,
    /// What `action.rs` says about it is all.
    Plain,
}

/// A statement of which every token has been explained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Strict {
    pub what: What,
    /// The one that changes comes first.
    pub tables: Vec<Table>,
    pub columns: Vec<ColumnUse>,
    /// Those that aren't known to only compute.
    pub functions: Vec<Name>,
    /// The built-in ones. A function of a user with the same name and other arguments can take
    /// their place.
    pub built_in: Vec<String>,
    /// Built-in ones that can run what stands only in a value.
    pub reaching: Vec<String>,
    /// Without those that every database of this kind has.
    pub types: Vec<Name>,
    pub sequences: Vec<Name>,
    /// The tables that its keys lead to, and which changes there reach rows here.
    pub followed: Vec<(Name, Change)>,
}

/// `None` when some token isn't explained.
pub(crate) fn read(statement: &str, dialect: Dialect) -> Option<Strict> {
    let mut parser = Parser::new(statement, dialect);
    let what = parser.statement()?;
    (parser.at == parser.tokens.len()).then_some(Strict {
        what,
        tables: parser.tables,
        columns: parser.columns,
        functions: parser.functions,
        built_in: parser.built_in,
        reaching: parser.reaching,
        types: parser.types,
        sequences: parser.sequences,
        followed: parser.followed,
    })
}

/// Expressions and queries inside of each other. Nobody writes more, and the stack has an end.
const DEEPEST: usize = 40;

/// What can follow a table and is no short name for it, whether it is reserved or not.
const NO_ALIAS: &[&str] = &[
    "set",
    "where",
    "using",
    "from",
    "on",
    "values",
    "value",
    "default",
    "select",
    "returning",
    "limit",
    "order",
    "group",
    "having",
    "union",
    "except",
    "intersect",
    "minus",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "offset",
    "fetch",
    "for",
    "partition",
    "window",
    "with",
    "as",
    "into",
    "only",
    "force",
    "ignore",
    "use",
    "index",
    "indexed",
    "not",
    "overriding",
    "tablesample",
    "straight_join",
    "log",
    "return",
    "sample",
    "pivot",
    "unpivot",
];

/// Built-in values that stand without brackets.
fn is_constant(word: &str, dialect: Dialect) -> bool {
    const EVERYWHERE: [&str; 6] = [
        "null",
        "true",
        "false",
        "current_date",
        "current_timestamp",
        "current_time",
    ];
    let more: &[&str] = match dialect {
        Dialect::Postgres => &[
            "localtime",
            "localtimestamp",
            "current_user",
            "session_user",
            "system_user",
            "user",
            "current_role",
            "current_catalog",
            "current_schema",
            // Every table has these.
            "ctid",
            "xmin",
            "xmax",
            "cmin",
            "cmax",
            "tableoid",
        ],
        Dialect::Mysql => &[
            "localtime",
            "localtimestamp",
            "current_user",
            "utc_date",
            "utc_time",
            "utc_timestamp",
        ],
        Dialect::Oracle => &[
            "localtimestamp",
            "sysdate",
            "systimestamp",
            "user",
            "uid",
            "rownum",
            "rowid",
            "sessiontimezone",
            "dbtimezone",
        ],
        Dialect::Sqlite => &["rowid"],
    };
    let is_known = EVERYWHERE.contains(&word) || more.contains(&word);
    // Oracle takes these for names.
    let is_name = dialect == Dialect::Oracle && matches!(word, "true" | "false" | "current_time");
    is_known && !is_name
}

/// `day` and the like, behind `interval` and in functions about time.
const UNITS: &[&str] = &[
    "microsecond",
    "second",
    "minute",
    "hour",
    "day",
    "week",
    "month",
    "quarter",
    "year",
    "epoch",
    "dow",
    "doy",
    "isodow",
    "isoyear",
    "century",
    "decade",
    "milliseconds",
    "microseconds",
    "timezone",
    "day_hour",
    "day_minute",
    "day_second",
    "hour_minute",
    "hour_second",
    "minute_second",
    "year_month",
];

/// Signs that mean the same operator everywhere, and never call a function that isn't built in.
/// In PostgreSQL somebody can define one of them for other types, which the driver looks for.
fn is_operator(signs: &str, dialect: Dialect) -> bool {
    const EVERYWHERE: [&str; 12] = [
        "=", "<>", "!=", "<", ">", "<=", ">=", "+", "-", "*", "/", "||",
    ];
    let more: &[&str] = match dialect {
        Dialect::Postgres => &[
            "%", "~", "~*", "!~", "!~*", "->", "->>", "#>", "#>>", "@>", "<@", "&&", "?", "?|",
            "?&", "#-", "^", "&", "|", "#", "<<", ">>", "@@",
        ],
        Dialect::Mysql => &["%", "&&", "<=>", "->", "->>", "&", "|", "^", "<<", ">>"],
        Dialect::Sqlite => &["==", "%", "->", "->>", "&", "|", "<<", ">>"],
        Dialect::Oracle => &["^="],
    };
    EVERYWHERE.contains(&signs) || more.contains(&signs)
}

pub(super) struct Parser<'a> {
    text: &'a str,
    dialect: Dialect,
    tokens: Vec<Token>,
    /// In small letters. Empty for what is no plain word.
    words: Vec<String>,
    at: usize,
    depth: usize,
    /// The tables of each query around this place, the innermost last.
    scopes: Vec<Vec<usize>>,
    /// Names that the query itself gives to its columns.
    outputs: Vec<String>,
    tables: Vec<Table>,
    columns: Vec<ColumnUse>,
    functions: Vec<Name>,
    built_in: Vec<String>,
    reaching: Vec<String>,
    types: Vec<Name>,
    sequences: Vec<Name>,
    followed: Vec<(Name, Change)>,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str, dialect: Dialect) -> Self {
        let mut lexer = Lexer::new(text, 0, dialect);
        let mut tokens: Vec<Token> = std::iter::from_fn(|| lexer.next()).collect();
        while tokens.last().is_some_and(|token| token.is(b';')) {
            tokens.pop();
        }
        let words = tokens
            .iter()
            .map(|token| match token.kind {
                Kind::Word => text[token.start..token.end].to_ascii_lowercase(),
                _ => String::new(),
            })
            .collect();
        Self {
            text,
            dialect,
            tokens,
            words,
            at: 0,
            depth: 0,
            scopes: Vec::new(),
            outputs: Vec::new(),
            tables: Vec::new(),
            columns: Vec::new(),
            functions: Vec::new(),
            built_in: Vec::new(),
            reaching: Vec::new(),
            types: Vec::new(),
            sequences: Vec::new(),
            followed: Vec::new(),
        }
    }

    fn word_at(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    fn word(&self) -> &str {
        self.word_at(self.at)
    }

    fn is_sign_at(&self, at: usize, sign: u8) -> bool {
        self.tokens.get(at).is_some_and(|token| token.is(sign))
    }

    fn is_sign(&self, sign: u8) -> bool {
        self.is_sign_at(self.at, sign)
    }

    fn kind(&self) -> Option<Kind> {
        self.tokens.get(self.at).map(|token| token.kind)
    }

    fn is_end(&self) -> bool {
        self.at == self.tokens.len()
    }

    fn eat(&mut self, word: &str) -> bool {
        let is_it = self.word() == word;
        self.at += usize::from(is_it);
        is_it
    }

    /// All of these words, or none.
    fn eat_all(&mut self, words: &[&str]) -> bool {
        let are_there = (self.at..)
            .zip(words)
            .all(|(at, word)| self.word_at(at) == *word);
        self.at += if are_there { words.len() } else { 0 };
        are_there
    }

    fn eat_one(&mut self, words: &[&str]) -> bool {
        let is_one = words.contains(&self.word());
        self.at += usize::from(is_one);
        is_one
    }

    fn need(&mut self, word: &str) -> Option<()> {
        self.eat(word).then_some(())
    }

    fn eat_sign(&mut self, sign: u8) -> bool {
        let is_it = self.is_sign(sign);
        self.at += usize::from(is_it);
        is_it
    }

    fn need_sign(&mut self, sign: u8) -> Option<()> {
        self.eat_sign(sign).then_some(())
    }

    fn need_kind(&mut self, kind: Kind) -> Option<()> {
        (self.kind() == Some(kind)).then(|| self.at += 1)
    }

    fn number(&mut self) -> Option<u64> {
        let token = *self.tokens.get(self.at)?;
        let number = self.text[token.start..token.end].parse().ok()?;
        self.need_kind(Kind::Number)?;
        Some(number)
    }

    /// `( one, another )`
    fn in_brackets(&mut self, one: impl Fn(&mut Self) -> Option<()>) -> Option<()> {
        self.need_sign(b'(')?;
        self.list(one)?;
        self.need_sign(b')')
    }

    fn list(&mut self, one: impl Fn(&mut Self) -> Option<()>) -> Option<()> {
        loop {
            one(self)?;
            if !self.eat_sign(b',') {
                return Some(());
            }
        }
    }

    fn ident(&mut self) -> Option<Ident> {
        let token = *self.tokens.get(self.at)?;
        let text = &self.text[token.start..token.end];
        let (shown, is_quoted) = match token.kind {
            Kind::Word if !self.dialect.is_reserved(self.word()) => (text.to_owned(), false),
            Kind::Quoted if text.len() > 2 => {
                let mark = text.get(..1)?;
                let inside = text.get(1..text.len() - 1)?;
                (inside.replace(&mark.repeat(2), mark), true)
            }
            _ => return None,
        };
        self.at += 1;
        Some(Ident {
            key: self.dialect.key(&shown, is_quoted),
            shown,
        })
    }

    fn name(&mut self) -> Option<Name> {
        let mut parts = vec![self.ident()?];
        while self.eat_sign(b'.') {
            parts.push(self.ident()?);
        }
        // `a@b` is a table of another database in Oracle.
        (parts.len() <= 3 && !self.is_sign(b'@')).then_some(parts)
    }

    fn statement(&mut self) -> Option<What> {
        let first = self.word().to_owned();
        self.at += 1;
        match &*first {
            "insert" | "replace" => self.insert(first == "replace"),
            "update" => self.update(),
            "delete" => self.delete(),
            "truncate" => self.truncate(),
            _ => self.definition(&first),
        }
    }

    /// Adds a table to the innermost query. `may_alias`: whether a short name can follow.
    fn table(&mut self, may_alias: bool) -> Option<usize> {
        let name = self.name()?;
        // A function that returns rows.
        if self.is_sign(b'(') && may_alias {
            return None;
        }
        let mut alias = None;
        if may_alias {
            let is_alias = self.eat("as")
                || self.kind() == Some(Kind::Quoted)
                || self.kind() == Some(Kind::Word) && !NO_ALIAS.contains(&self.word());
            if is_alias {
                alias = Some(self.ident()?.key);
            }
        }
        self.tables.push(Table {
            name,
            alias,
            only_qualified: false,
        });
        let table = self.tables.len() - 1;
        self.scopes.last_mut()?.push(table);
        Some(table)
    }

    /// Another name for the row of the first table.
    fn other_row(&mut self, alias: &str) {
        self.tables.push(Table {
            name: self.tables[0].name.clone(),
            alias: Some(alias.to_owned()),
            only_qualified: true,
        });
        self.scopes.push(vec![0, self.tables.len() - 1]);
    }

    fn insert(&mut self, is_replace: bool) -> Option<What> {
        let mut conflict = match is_replace {
            true => Conflict::Replace,
            false => Conflict::None,
        };
        if self.dialect == Dialect::Mysql {
            self.eat("ignore");
        } else if self.dialect == Dialect::Sqlite && self.eat("or") {
            if self.eat("replace") {
                conflict = Conflict::Replace;
            } else {
                self.eat_one(&["ignore", "abort", "fail", "rollback"])
                    .then_some(())?;
            }
        }
        self.need("into")?;
        self.scopes.push(Vec::new());
        self.table(false)?;
        if self.dialect != Dialect::Mysql && self.eat("as")
            || self.dialect == Dialect::Oracle
                && self.kind() == Some(Kind::Word)
                && !NO_ALIAS.contains(&self.word())
        {
            self.tables[0].alias = Some(self.ident()?.key);
        }
        if self.is_sign(b'(') && self.word_at(self.at + 1) != "select" {
            self.in_brackets(Self::own_column)?;
        }
        if self.dialect == Dialect::Postgres && self.eat("overriding") {
            self.eat_one(&["system", "user"]).then_some(())?;
            self.need("value")?;
        }
        let mut updated = Vec::new();
        let rows = if self.eat_all(&["default", "values"]) {
            Some(1)
        } else if self.dialect == Dialect::Mysql && self.eat("set") {
            self.assignments(&mut updated)?;
            updated.clear();
            Some(1)
        } else if self.eat("values") || self.dialect == Dialect::Mysql && self.eat("value") {
            if self.dialect != Dialect::Mysql {
                // There is no row yet that could have columns.
                self.scopes.clear();
            }
            let mut rows = 0;
            loop {
                self.in_brackets(Self::value)?;
                rows += 1;
                if !self.eat_sign(b',') {
                    break;
                }
            }
            Some(rows)
        } else {
            self.scopes.clear();
            let is_inside = self.eat_sign(b'(');
            self.query()?;
            if is_inside {
                self.need_sign(b')')?;
            }
            None
        };
        self.scopes = vec![vec![0]];
        match self.dialect {
            Dialect::Mysql => {
                if self.eat("as") {
                    let alias = self.ident()?;
                    self.other_row(&alias.key);
                }
                if self.eat_all(&["on", "duplicate", "key", "update"]) {
                    conflict = Conflict::Update;
                    self.assignments(&mut updated)?;
                }
            }
            Dialect::Postgres | Dialect::Sqlite => {
                while self.eat_all(&["on", "conflict"]) {
                    if self.eat_all(&["on", "constraint"]) {
                        self.ident()?;
                    } else if self.is_sign(b'(') {
                        self.in_brackets(Self::index_part)?;
                        if self.eat("where") {
                            self.expression()?;
                        }
                    }
                    self.need("do")?;
                    if self.eat("nothing") {
                        continue;
                    }
                    self.need("update")?;
                    self.need("set")?;
                    conflict = Conflict::Update;
                    self.other_row("excluded");
                    self.assignments(&mut updated)?;
                    if self.eat("where") {
                        self.expression()?;
                    }
                    self.scopes.pop();
                }
            }
            Dialect::Oracle => {}
        }
        self.returning()?;
        Some(What::Insert {
            rows,
            conflict,
            updated,
        })
    }

    /// A value to store.
    fn value(&mut self) -> Option<()> {
        if self.word() == "default" && !self.is_sign_at(self.at + 1, b'(') {
            self.at += 1;
            return Some(());
        }
        self.expression()
    }

    /// A column of the table that changes.
    fn own_column(&mut self) -> Option<()> {
        let name = self.ident()?;
        self.columns.push(ColumnUse {
            name,
            tables: vec![0],
        });
        Some(())
    }

    fn assignments(&mut self, columns: &mut Vec<Ident>) -> Option<()> {
        loop {
            if self.eat_sign(b'(') {
                loop {
                    columns.push(self.assigned()?);
                    if !self.eat_sign(b',') {
                        break;
                    }
                }
                self.need_sign(b')')?;
                self.need_sign(b'=')?;
                self.eat("row");
                if self.word_at(self.at + 1) == "select" {
                    self.need_sign(b'(')?;
                    self.query()?;
                    self.need_sign(b')')?;
                } else {
                    self.in_brackets(Self::value)?;
                }
            } else {
                columns.push(self.assigned()?);
                self.need_sign(b'=')?;
                self.value()?;
            }
            if !self.eat_sign(b',') {
                return Some(());
            }
        }
    }

    fn assigned(&mut self) -> Option<Ident> {
        let name = self.name()?;
        let last = name.last()?.clone();
        if let [qualifier @ .., _] = &name[..]
            && !qualifier.is_empty()
            && !self.is_called(0, qualifier)
        {
            return None;
        }
        self.columns.push(ColumnUse {
            name: last.clone(),
            tables: vec![0],
        });
        Some(last)
    }

    /// Skips to a word on this level, and says where it is.
    fn find(&self, word: &str) -> Option<usize> {
        let mut depth = 0_usize;
        for at in self.at..self.tokens.len() {
            if self.is_sign_at(at, b'(') {
                depth += 1;
            } else if self.is_sign_at(at, b')') {
                depth = depth.checked_sub(1)?;
            } else if depth == 0 && self.word_at(at) == word {
                return Some(at);
            }
        }
        None
    }

    fn update(&mut self) -> Option<What> {
        if self.dialect == Dialect::Mysql {
            self.eat("ignore");
        } else if self.dialect == Dialect::Sqlite && self.eat("or") {
            // Not `replace`, which can delete other rows of the table.
            self.eat_one(&["ignore", "abort", "fail", "rollback"])
                .then_some(())?;
        }
        let begins = self.at;
        self.only();
        self.scopes.push(Vec::new());
        self.table(true)?;
        let table = self.place(begins..self.at);
        self.need("set")?;
        let set = self.at;
        // The tables behind `from` have a say in what stands before it.
        let from = match self.dialect {
            Dialect::Postgres | Dialect::Sqlite => self.find("from"),
            _ => None,
        };
        let mut behind = None;
        if let Some(from) = from {
            self.at = from + 1;
            self.sources()?;
            behind = Some(self.at);
            self.at = set;
        }
        let mut columns = Vec::new();
        self.assignments(&mut columns)?;
        if let Some(behind) = behind {
            (Some(self.at) == from).then_some(())?;
            self.at = behind;
        }
        let rows = self.rows(table, from.is_some())?;
        Some(What::Update { columns, rows })
    }

    fn delete(&mut self) -> Option<What> {
        if self.dialect == Dialect::Mysql {
            self.eat("ignore");
        }
        if !self.eat("from") && self.dialect != Dialect::Oracle {
            return None;
        }
        let begins = self.at;
        self.only();
        self.scopes.push(Vec::new());
        self.table(true)?;
        let table = self.place(begins..self.at);
        let is_joined = self.dialect == Dialect::Postgres && self.eat("using");
        if is_joined {
            self.sources()?;
        }
        Some(What::Delete(self.rows(table, is_joined)?))
    }

    /// PostgreSQL leaves out the tables that inherit from this one.
    fn only(&mut self) {
        if self.dialect == Dialect::Postgres {
            self.eat("only");
        }
    }

    /// Tokens as a place in the text.
    fn place(&self, tokens: Range<usize>) -> Range<usize> {
        let start = self.tokens.get(tokens.start);
        let end = tokens.end.checked_sub(1).and_then(|at| self.tokens.get(at));
        start.map_or(0, |token| token.start)..end.map_or(0, |token| token.end)
    }

    /// What stands behind the changes of an `update` or `delete`.
    fn rows(&mut self, table: Range<usize>, is_joined: bool) -> Option<Rows> {
        let mut rows = Rows {
            table,
            is_joined,
            ..Rows::default()
        };
        if self.eat("where") {
            let begins = self.at;
            self.expression()?;
            rows.condition = Some(self.place(begins..self.at));
        }
        if self.dialect == Dialect::Mysql {
            if self.eat_all(&["order", "by"]) {
                self.list(Self::ordered)?;
            }
            if self.eat("limit") {
                rows.limit = Some(self.number()?);
            }
        }
        self.returning()?;
        Some(rows)
    }

    fn returning(&mut self) -> Option<()> {
        if self.dialect == Dialect::Oracle || !self.eat("returning") {
            return Some(());
        }
        self.list(Self::output)
    }

    /// `*`, `a.*`, or an expression and its name.
    fn output(&mut self) -> Option<()> {
        if self.eat_sign(b'*') {
            return Some(());
        }
        let begins = self.at;
        if let Some(first) = self.ident()
            && self.eat_sign(b'.')
            && self.eat_sign(b'*')
        {
            let mut tables = self.scopes.iter().flatten();
            return tables
                .any(|table| self.is_called(*table, std::slice::from_ref(&first)))
                .then_some(());
        }
        self.at = begins;
        self.expression()?;
        if self.eat("as") {
            // Behind `as` even a reserved word is a name in some databases.
            let name = self.ident()?;
            self.outputs.push(name.key);
        } else if !NO_ALIAS.contains(&self.word())
            && let Some(name) = self.ident()
        {
            self.outputs.push(name.key);
        }
        Some(())
    }

    fn truncate(&mut self) -> Option<What> {
        let has_word = self.eat("table");
        match self.dialect {
            Dialect::Sqlite => return None,
            Dialect::Oracle => has_word.then_some(())?,
            Dialect::Postgres | Dialect::Mysql => {}
        }
        self.scopes.push(Vec::new());
        loop {
            self.only();
            self.table(false)?;
            if self.dialect != Dialect::Postgres || !self.eat_sign(b',') {
                break;
            }
        }
        let mut cascade = false;
        match self.dialect {
            Dialect::Postgres => {
                if self.eat_one(&["restart", "continue"]) {
                    self.need("identity")?;
                }
                cascade = self.eat("cascade");
                if !cascade {
                    self.eat("restrict");
                }
            }
            Dialect::Oracle => {
                if self.eat_one(&["drop", "reuse"]) {
                    self.need("storage")?;
                }
                cascade = self.eat("cascade");
            }
            _ => {}
        }
        Some(What::Truncate { cascade })
    }

    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        self.depth += 1;
        let found = match self.depth <= DEEPEST {
            true => read(self),
            false => None,
        };
        self.depth -= 1;
        found
    }

    /// `select` from tables, without tables that are made up in it.
    fn query(&mut self) -> Option<()> {
        self.deeper(|parser| {
            let outputs = std::mem::take(&mut parser.outputs);
            loop {
                parser.scopes.push(Vec::new());
                parser.one_query()?;
                parser.scopes.pop();
                if !parser.eat_one(&["union", "except", "intersect", "minus"]) {
                    break;
                }
                parser.eat("all");
            }
            parser.outputs = outputs;
            Some(())
        })
    }

    fn one_query(&mut self) -> Option<()> {
        self.need("select")?;
        self.eat_one(&["distinct", "all"]);
        let begins = self.at;
        let from = self.find("from");
        // The columns before `from` belong to the tables behind it.
        let mut behind = None;
        if let Some(from) = from {
            self.at = from + 1;
            self.sources()?;
            behind = Some(self.at);
            self.at = begins;
        }
        self.outputs.clear();
        // A name that the query gives can be used only behind it.
        self.list(Self::output)?;
        let outputs = std::mem::take(&mut self.outputs);
        if let Some(behind) = behind {
            (Some(self.at) == from).then_some(())?;
            self.at = behind;
        }
        if self.eat("where") {
            self.expression()?;
        }
        self.outputs = outputs;
        if self.eat_all(&["group", "by"]) {
            self.list(Self::expression)?;
        }
        if self.eat("having") {
            self.expression()?;
        }
        if self.eat_all(&["order", "by"]) {
            self.list(Self::ordered)?;
        }
        if self.eat("limit") {
            self.number()?;
            if self.eat("offset") {
                self.number()?;
            }
        }
        if self.eat("fetch") {
            self.eat_one(&["first", "next"]).then_some(())?;
            self.number()?;
            self.eat_one(&["row", "rows"]).then_some(())?;
            self.need("only")?;
        }
        Some(())
    }

    /// `a, b x join c on a.id = c.id`
    fn sources(&mut self) -> Option<()> {
        self.table(true)?;
        loop {
            if self.eat_sign(b',') {
                self.table(true)?;
                continue;
            }
            if self.eat_one(&["left", "right", "full"]) {
                self.eat("outer");
                self.need("join")?;
            } else if self.eat_one(&["inner", "cross"]) {
                self.need("join")?;
            } else if !self.eat("join") {
                return Some(());
            }
            self.table(true)?;
            if self.eat("on") {
                self.expression()?;
            } else if self.eat("using") {
                self.in_brackets(Self::common_column)?;
            }
        }
    }

    fn common_column(&mut self) -> Option<()> {
        let name = self.ident()?;
        let tables = self.scopes.last()?.clone();
        self.columns.push(ColumnUse { name, tables });
        Some(())
    }

    fn ordered(&mut self) -> Option<()> {
        self.expression()?;
        self.eat_one(&["asc", "desc"]);
        if self.eat("nulls") {
            self.eat_one(&["first", "last"]).then_some(())?;
        }
        Some(())
    }

    /// Values, and what connects them. Which of them belong together doesn't matter here: how many
    /// rows a condition means is counted, and not guessed from its form.
    fn expression(&mut self) -> Option<()> {
        self.deeper(|parser| {
            loop {
                while parser.eat("not") || parser.sign_in_front() {}
                parser.operand()?;
                while parser.behind_operand()? {}
                if !parser.operator()? {
                    return Some(());
                }
            }
        })
    }

    fn sign_in_front(&mut self) -> bool {
        self.eat_sign(b'-')
            || self.eat_sign(b'+')
            || self.dialect != Dialect::Oracle && self.eat_sign(b'~')
            || self.dialect == Dialect::Mysql && self.eat_sign(b'!')
    }

    fn behind_operand(&mut self) -> Option<bool> {
        if self.dialect == Dialect::Postgres {
            if self.is_sign(b':') && self.is_sign_at(self.at + 1, b':') {
                self.at += 2;
                self.type_name()?;
                return Some(true);
            }
            if self.eat_sign(b'[') {
                self.expression()?;
                if self.eat_sign(b':') {
                    self.expression()?;
                }
                self.need_sign(b']')?;
                return Some(true);
            }
        }
        if self.eat("collate") {
            self.name()?;
            return Some(true);
        }
        if self.word() == "in" || self.word() == "not" && self.word_at(self.at + 1) == "in" {
            self.at += 1 + usize::from(self.word() == "not");
            self.query_or_list()?;
            return Some(true);
        }
        if self.eat("is") {
            self.eat("not");
            if self.eat_all(&["distinct", "from"]) {
                self.operand()?;
                return Some(true);
            }
            if !self.eat_one(&["null", "true", "false", "unknown"]) {
                // `a is b` is a comparison in SQLite only.
                (self.dialect == Dialect::Sqlite).then_some(())?;
                self.operand()?;
            }
            return Some(true);
        }
        Some(self.dialect == Dialect::Sqlite && self.eat_one(&["isnull", "notnull"]))
    }

    fn is_query(&self) -> bool {
        self.word() == "select"
    }

    fn query_or_list(&mut self) -> Option<()> {
        self.need_sign(b'(')?;
        match self.is_query() {
            true => self.query()?,
            false => self.list(Self::expression)?,
        }
        self.need_sign(b')')
    }

    fn operator(&mut self) -> Option<bool> {
        let word = self.word().to_owned();
        if !word.is_empty() {
            let is_like = |word: &str| match word {
                "like" | "between" => true,
                "ilike" => self.dialect == Dialect::Postgres,
                "rlike" | "regexp" => self.dialect == Dialect::Mysql,
                "glob" => self.dialect == Dialect::Sqlite,
                _ => false,
            };
            let count = match &*word {
                "and" | "or" | "escape" => 1,
                "xor" | "div" | "mod" if self.dialect == Dialect::Mysql => 1,
                "similar" if self.word_at(self.at + 1) == "to" => 2,
                "at" if self.word_at(self.at + 1) == "time" => {
                    (self.word_at(self.at + 2) == "zone").then_some(3)?
                }
                "not" if is_like(self.word_at(self.at + 1)) => 2,
                _ if is_like(&word) => 1,
                _ => 0,
            };
            self.at += count;
            return Some(count > 0);
        }
        let begins = self.at;
        let mut signs = String::new();
        let mut end = None;
        for token in &self.tokens[begins..] {
            let Kind::Symbol(sign) = token.kind else {
                break;
            };
            let is_first_or_next = end.is_none_or(|end| end == token.start);
            if !is_first_or_next || !b"=<>!+-*/%|~@#&?^".contains(&sign) {
                break;
            }
            signs.push(char::from(sign));
            end = Some(token.end);
        }
        if signs.is_empty() {
            return Some(false);
        }
        if !is_operator(&signs, self.dialect) {
            // `a=-1`: a sign of a number belongs to an operator only next to one of these.
            let shorter = signs.strip_suffix(['-', '+'])?;
            let is_one = shorter.contains(|c| "~!@#%^&|`?".contains(c));
            (!is_one && is_operator(shorter, self.dialect)).then_some(())?;
            signs.pop();
        }
        self.at += signs.len();
        Some(true)
    }

    fn operand(&mut self) -> Option<()> {
        self.deeper(Self::operand_here)
    }

    fn operand_here(&mut self) -> Option<()> {
        match self.kind()? {
            Kind::String | Kind::Number => {
                self.at += 1;
                return Some(());
            }
            Kind::Symbol(b'(') => return self.query_or_list(),
            Kind::Word | Kind::Quoted => {}
            _ => return None,
        }
        let next_is = |sign| self.is_sign_at(self.at + 1, sign);
        let next = self.tokens.get(self.at + 1).map(|token| token.kind);
        match self.word() {
            "case" => return self.case(),
            "cast" if next_is(b'(') => {
                self.at += 2;
                self.expression()?;
                self.need("as")?;
                self.type_name()?;
                return self.need_sign(b')');
            }
            "convert" if next_is(b'(') && self.dialect == Dialect::Mysql => {
                self.at += 2;
                self.expression()?;
                match self.eat("using") {
                    true => drop(self.ident()?),
                    false => {
                        self.need_sign(b',')?;
                        self.type_name()?;
                    }
                }
                return self.need_sign(b')');
            }
            "extract" if next_is(b'(') => {
                self.at += 2;
                self.eat_one(UNITS).then_some(())?;
                self.need("from")?;
                self.expression()?;
                return self.need_sign(b')');
            }
            "exists" if next_is(b'(') => {
                self.at += 1;
                (self.word_at(self.at + 1) == "select").then_some(())?;
                return self.query_or_list();
            }
            "any" | "all" | "some" if next_is(b'(') => {
                self.at += 1;
                return self.query_or_list();
            }
            "row" if next_is(b'(') && self.dialect == Dialect::Postgres => {
                self.at += 1;
                return self.query_or_list();
            }
            "array" if next_is(b'[') && self.dialect == Dialect::Postgres => {
                self.at += 2;
                if !self.is_sign(b']') {
                    self.list(Self::expression)?;
                }
                return self.need_sign(b']');
            }
            "interval" if !next_is(b'(') || self.dialect == Dialect::Mysql => {
                self.at += 1;
                self.operand()?;
                let has_unit = self.eat_one(UNITS);
                if has_unit && self.eat("to") {
                    self.eat_one(UNITS).then_some(())?;
                }
                return (has_unit || self.dialect == Dialect::Postgres).then_some(());
            }
            "date" | "time" | "timestamp" | "timestamptz" if next == Some(Kind::String) => {
                self.at += 2;
                return Some(());
            }
            word if is_constant(word, self.dialect) && !next_is(b'(') && !next_is(b'.') => {
                self.at += 1;
                return Some(());
            }
            _ => {}
        }
        let begins = self.at;
        // `left` and `replace` are functions, although nothing can have these names.
        let name = match next_is(b'(') && self.dialect.only_computes(self.word()) {
            true => {
                let shown = self.word().to_owned();
                self.at += 1;
                vec![Ident {
                    key: shown.clone(),
                    shown,
                }]
            }
            false => self.name()?,
        };
        if self.is_sign(b'(') {
            return self.call(begins, name);
        }
        self.column(name)
    }

    fn case(&mut self) -> Option<()> {
        self.need("case")?;
        if self.word() != "when" {
            self.expression()?;
        }
        while self.eat("when") {
            self.expression()?;
            self.need("then")?;
            self.expression()?;
        }
        if self.eat("else") {
            self.expression()?;
        }
        self.need("end")
    }

    fn call(&mut self, begins: usize, name: Name) -> Option<()> {
        let word = self.word_at(begins).to_owned();
        // MySQL looks for a function of a user when there is a space.
        let is_adjacent = self.tokens[self.at - 1].end == self.tokens[self.at].start;
        let is_built_in = name.len() == 1
            && (self.dialect.only_computes(&word)
                || self.dialect == Dialect::Postgres && word == "nextval")
            && (is_adjacent || self.dialect != Dialect::Mysql);
        match is_built_in {
            true => self.built_in.push(word.clone()),
            false => self.functions.push(name),
        }
        if is_built_in && self.dialect.reaches_further(&word) {
            self.reaching.push(word.clone());
        }
        self.need_sign(b'(')?;
        if matches!(&*word, "timestampdiff" | "timestampadd") {
            self.eat_one(UNITS).then_some(())?;
            self.need_sign(b',')?;
        }
        self.eat_one(&["distinct", "all", "both", "leading", "trailing"]);
        self.eat("from");
        if self.is_sign(b'*') && self.is_sign_at(self.at + 1, b')') {
            self.at += 1;
        }
        while !self.is_sign(b')') {
            match self.is_query() {
                true => self.query()?,
                false => self.expression()?,
            }
            if self.eat_all(&["order", "by"]) {
                self.list(Self::ordered)?;
            }
            if self.eat("separator") {
                self.need_kind(Kind::String)?;
            }
            if self.is_sign(b')') {
                break;
            }
            // `substring(a from 1 for 2)`
            let is_next = self.eat_sign(b',') || self.eat_one(&["from", "for"]);
            // `f(a, )`
            (is_next && !self.is_sign(b')')).then_some(())?;
        }
        self.need_sign(b')')?;
        if self.word() == "filter" && self.is_sign_at(self.at + 1, b'(') {
            self.at += 2;
            self.need("where")?;
            self.expression()?;
            self.need_sign(b')')?;
        }
        if self.word() == "over" && self.is_sign_at(self.at + 1, b'(') {
            self.at += 2;
            if self.eat_all(&["partition", "by"]) {
                self.list(Self::expression)?;
            }
            if self.eat_all(&["order", "by"]) {
                self.list(Self::ordered)?;
            }
            self.need_sign(b')')?;
        }
        Some(())
    }

    /// Whether these parts in front of a column mean this table.
    fn is_called(&self, table: usize, qualifier: &[Ident]) -> bool {
        let table = &self.tables[table];
        match (&table.alias, qualifier) {
            (Some(alias), [one]) => one.key == *alias,
            // With a short name, the long one is gone.
            (Some(_), _) => false,
            (None, qualifier) => {
                let keys = |name: &[Ident]| name.iter().map(|part| part.key.clone()).collect();
                let name: Vec<String> = keys(&table.name);
                let wanted: Vec<String> = keys(qualifier);
                name.ends_with(&wanted)
            }
        }
    }

    fn column(&mut self, mut name: Name) -> Option<()> {
        let last = name.pop()?;
        if name.is_empty() {
            if self.outputs.contains(&last.key) {
                return Some(());
            }
            let tables = self.scopes.iter().rev().flatten().copied();
            let tables = tables.filter(|table| !self.tables[*table].only_qualified);
            let tables = tables.collect();
            self.columns.push(ColumnUse { name: last, tables });
            return Some(());
        }
        let mut tables = self.scopes.iter().rev().flatten().copied();
        if let Some(table) = tables.find(|table| self.is_called(*table, &name)) {
            self.columns.push(ColumnUse {
                name: last,
                tables: vec![table],
            });
            return Some(());
        }
        let is_sequence = self.dialect == Dialect::Oracle
            && matches!(&*last.key, "NEXTVAL" | "CURRVAL")
            && name.len() <= 2;
        is_sequence.then(|| self.sequences.push(name))
    }

    /// Those that every database of this kind has aren't written down.
    fn type_name(&mut self) -> Option<()> {
        const TWO_WORDS: [(&str, &str); 6] = [
            ("double", "precision"),
            ("character", "varying"),
            ("char", "varying"),
            ("bit", "varying"),
            ("national", "character"),
            ("long", "raw"),
        ];
        let first = self.word().to_owned();
        let is_known = is_common_type(&first, self.word_at(self.at + 1), self.dialect);
        if is_known && !self.is_sign_at(self.at + 1, b'.') {
            self.at += 1;
            if TWO_WORDS.contains(&(&*first, self.word())) {
                self.at += 1;
            }
        } else {
            let name = self.name()?;
            // In SQLite they are only words.
            if self.dialect != Dialect::Sqlite {
                self.types.push(name);
            }
        }
        if self.is_sign(b'(') {
            self.in_brackets(|parser| match parser.kind()? {
                Kind::Number | Kind::String => {
                    parser.at += 1;
                    parser.eat_one(&["char", "byte"]);
                    Some(())
                }
                Kind::Word => parser.eat("max").then_some(()),
                Kind::Symbol(b'-') => {
                    parser.at += 1;
                    parser.need_kind(Kind::Number)
                }
                _ => None,
            })?;
        }
        if matches!(&*first, "timestamp" | "time") && self.eat_one(&["with", "without"]) {
            self.eat("local");
            self.need("time")?;
            self.need("zone")?;
        }
        match self.dialect {
            Dialect::Mysql => {
                while self.eat_one(&["unsigned", "signed", "zerofill", "integer"]) {}
                if self.eat("charset") || self.eat_all(&["character", "set"]) {
                    self.ident()?;
                }
            }
            Dialect::Postgres => {
                while self.eat_sign(b'[') {
                    if !self.is_sign(b']') {
                        self.need_kind(Kind::Number)?;
                    }
                    self.need_sign(b']')?;
                }
            }
            Dialect::Oracle | Dialect::Sqlite => {}
        }
        Some(())
    }
}

/// Types of the server itself, which nobody can define a second time. For any other name in
/// PostgreSQL and Oracle, the server has to be asked: a domain can be called `double`.
fn is_common_type(word: &str, next: &str, dialect: Dialect) -> bool {
    // These are two words, and by themselves nothing that the server knows.
    let second = match word {
        "double" => "precision",
        "national" => "character",
        _ => "",
    };
    if matches!(dialect, Dialect::Postgres | Dialect::Oracle) && !second.is_empty() {
        return next == second;
    }
    common_types(dialect).any(|one| one == word)
}

pub(crate) fn common_types(dialect: Dialect) -> impl Iterator<Item = &'static str> {
    const POSTGRES: &str = "int character dec int2 int4 int8 float float4 bool bpchar bit varbit \
        money xml cidr macaddr point tsvector tsquery oid regclass decimal nchar timetz daterange \
        tstzrange tsrange int4range int8range numrange";
    const ORACLE: &str = "int character dec decimal smallint numeric real nchar nclob long bfile \
        rowid varchar";
    const ELSEWHERE: &str = "int character dec bool bit decimal integer smallint numeric real \
        fixed longblob double nchar long mediumtext tinytext tinyblob mediumblob geometry point \
        int2 int4 int8 float4 national";
    let more = match dialect {
        Dialect::Postgres => POSTGRES,
        Dialect::Oracle => ORACLE,
        Dialect::Mysql | Dialect::Sqlite => ELSEWHERE,
    };
    // Only in `create table` more than a name.
    let all = dialect.common_types().chain(more.split_whitespace());
    all.filter(move |word| dialect != Dialect::Postgres || !is_serial(word))
}

/// A whole number with a sequence of its own.
fn is_serial(word: &str) -> bool {
    matches!(word, "serial" | "bigserial" | "smallserial")
}
