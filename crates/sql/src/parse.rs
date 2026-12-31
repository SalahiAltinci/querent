//! Finds out what a statement talks about: which tables and subqueries it reads from, which
//! columns it names, and what the user is typing at the cursor.
//!
//! This isn't a parser for all of SQL. It knows the usual statements well and recognizes when it
//! doesn't understand something. Then it says so in [`Parsed::confused`], and nobody complains
//! about that statement. It works on unfinished statements too, because for completion that is
//! the normal case: the word at the cursor is a token of its own, which fits everywhere.

use std::ops::Range;

use crate::{
    Dialect,
    token::{Kind, Lexer, Token},
};

/// A name in a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Name {
    /// In the form in which names are compared, see [`Dialect::key`].
    pub key: String,
    /// As the catalog would have it. In MySQL and SQLite that is how it is written here, and tables
    /// that differ only in capitals can be two.
    pub text: String,
    pub quoted: bool,
    pub at: Range<usize>,
}

/// Something that columns can come from.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub from: From,
    pub alias: Option<Name>,
    /// `as t (a, b)`
    pub columns: Vec<Name>,
}

#[derive(Debug, Clone)]
pub(crate) enum From {
    /// A table, a view or a common table expression, by its path.
    Relation(Vec<Name>),
    /// The scope of a subquery.
    Query(usize),
    /// A function or something else whose columns only the database knows.
    Unknown,
}

impl Source {
    /// What stands in front of the dot.
    pub fn name(&self) -> Option<&Name> {
        self.alias.as_ref().or(match &self.from {
            From::Relation(path) => path.last(),
            _ => None,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Cte {
    pub name: Name,
    pub columns: Vec<Name>,
    /// The scope of its query. `None` while it is being read, or when there is none.
    pub query: Option<usize>,
}

/// A column that a query returns.
#[derive(Debug, Clone)]
pub(crate) enum Output {
    /// `*` or `t.*`
    Star(Option<Name>),
    /// With the reference that it comes from, if it is nothing but a column.
    Named(Name, Option<usize>),
    /// The database makes up a name.
    Unnamed,
}

/// The part of a statement in which the same names are visible.
#[derive(Debug, Default)]
pub(crate) struct Scope {
    pub parent: Option<usize>,
    pub sources: Vec<Source>,
    pub ctes: Vec<Cte>,
    pub outputs: Vec<Output>,
    /// A `using` or `natural join`, so the same column of two tables counts as one.
    pub merges: bool,
    /// Holds names that nobody wrote down, such as `excluded`.
    pub open: bool,
    /// Around a subquery in `from`, which doesn't see the tables next to it.
    pub apart: bool,
    /// `union` and the like put rows of other queries behind those of this one.
    pub combined: bool,
    /// One row stands for several, by `group by` or `distinct`.
    pub grouped: bool,
}

/// A column, or something that looks like one.
#[derive(Debug, Clone)]
pub(crate) struct ColumnRef {
    pub path: Vec<Name>,
    pub scope: usize,
    /// The sources that are visible, which are not all in `on`.
    pub visible: Range<usize>,
    /// False where the place can hold something other than columns.
    pub sure: bool,
    pub outputs: OutputNames,
    /// There is nothing else in the expression, except for parentheses.
    pub alone: bool,
    /// Columns are rare or impossible here, as in `table(a)` or `fetch first a rows`.
    pub rare: bool,
}

/// Where the names of the outputs count too, besides those of the columns. Each database has
/// its own rules for which come first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputNames {
    No,
    /// Also in `distinct on`.
    Order,
    Group,
    Having,
}

/// A column of one given table: in `insert into t (...)` and `update t set ...`.
#[derive(Debug, Clone)]
pub(crate) struct TargetRef {
    pub name: Name,
    pub scope: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct Call {
    pub path: Vec<Name>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    pub at: Range<usize>,
    pub message: String,
}

/// Where the cursor is.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub scope: usize,
    pub visible: Range<usize>,
    /// What stands in front of the cursor with dots.
    pub path: Vec<Name>,
    pub kind: PlaceKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlaceKind {
    /// A new statement begins.
    Statement,
    /// The name of a table. `reads` is false where only a real table makes sense.
    Relation {
        reads: bool,
        joins: bool,
    },
    /// An expression begins.
    Value(Clause),
    /// An expression has just ended.
    AfterValue(Clause),
    /// Behind a table in `from`, where a join or the next clause can follow.
    AfterRelation,
    /// Behind a joined table, whose condition is still missing.
    AfterJoin,
    /// A column of the first source, without those that are there already.
    Target(Vec<String>),
    /// In `join ... using (`.
    Using,
    Type,
    /// A new name, which nobody can guess.
    Nothing,
    /// One of these words, and nothing else.
    Words(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Clause {
    Select,
    On,
    Where,
    GroupBy,
    Having,
    OrderBy,
    /// The `order by` of a window or an aggregate, which ends with a parenthesis.
    InnerOrder,
    Partition,
    Limit,
    Set,
    Values,
    Returning,
    Arguments,
    Other,
}

#[derive(Debug)]
pub(crate) struct Parsed {
    pub scopes: Vec<Scope>,
    pub columns: Vec<ColumnRef>,
    pub targets: Vec<TargetRef>,
    /// Tables that have to exist, with the scope that knows the common table expressions.
    pub relations: Vec<(Vec<Name>, usize)>,
    /// The scope whose outputs are the columns of the result, if the statement is a query and the
    /// only one.
    pub query: Option<usize>,
    pub calls: Vec<Call>,
    pub problem: Option<Problem>,
    /// Something wasn't understood, so what is here may be wrong.
    pub confused: bool,
    /// There are names that nobody found out the meaning of. Only for Oracle, where any of them
    /// can call a function.
    pub unread: bool,
    pub place: Option<Place>,
}

/// Reads the statement or statements in these tokens, which come without comments.
pub(crate) fn parse(text: &str, tokens: Vec<Token>, dialect: Dialect) -> Parsed {
    let words = tokens
        .iter()
        .map(|token| match token.kind {
            Kind::Word => text[token.start..token.end].to_ascii_lowercase(),
            _ => String::new(),
        })
        .collect();
    let mut parser = Parser {
        text,
        read: vec![false; tokens.len()],
        tokens,
        words,
        dialect,
        at: 0,
        depth: 0,
        parsed: Parsed {
            scopes: Vec::new(),
            columns: Vec::new(),
            targets: Vec::new(),
            relations: Vec::new(),
            query: None,
            calls: Vec::new(),
            problem: None,
            confused: false,
            unread: false,
            place: None,
        },
    };
    parser.statements();
    parser.parsed.unread |= dialect == Dialect::Oracle && parser.has_unread_names();
    parser.parsed
}

struct Parser<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    /// In lower case, and empty for everything but words without quotes.
    words: Vec<String>,
    /// The tokens that were taken for a name.
    read: Vec<bool>,
    dialect: Dialect,
    at: usize,
    /// Of queries and parentheses in each other.
    depth: usize,
    parsed: Parsed,
}

/// Deeper nesting is generated by programs, and could use up the stack.
const MAX_DEPTH: usize = 100;

/// Words of queries in Oracle that it doesn't reserve. Where the parser expects them, they are no
/// names.
const ORACLE_GRAMMAR: [&str; 100] = [
    "case",
    "when",
    "end",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "outer",
    "using",
    "apply",
    "lateral",
    "over",
    "partition",
    "subpartition",
    "range",
    "groups",
    "unbounded",
    "preceding",
    "following",
    "exclude",
    "no",
    "others",
    "ties",
    "first",
    "last",
    "nulls",
    "ignore",
    "respect",
    "within",
    "keep",
    "dense_rank",
    "fetch",
    "next",
    "only",
    "percent",
    "offset",
    "limit",
    "siblings",
    "nocycle",
    "connect_by_root",
    "grouping",
    "sets",
    "escape",
    "like2",
    "like4",
    "likec",
    "multiset",
    "except",
    "member",
    "submultiset",
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "zone",
    "time",
    "local",
    "timestamp",
    "interval",
    "systimestamp",
    "current_date",
    "current_timestamp",
    "localtimestamp",
    "true",
    "false",
    "clob",
    "blob",
    "nclob",
    "nchar",
    "nvarchar2",
    "binary_float",
    "binary_double",
    "json",
    "returning",
    "conversion",
    "error",
    "empty",
    "format",
    "strict",
    "lax",
    "path",
    "columns",
    "passing",
    "nested",
    "ordinality",
    "both",
    "leading",
    "trailing",
    "versions",
    "scn",
    "sample",
    "block",
    "overflow",
    "truncate",
    "without",
];

/// How an expression is read.
#[derive(Clone)]
struct Mode {
    scope: usize,
    clause: Clause,
    visible: Range<usize>,
    /// Among the arguments of a function, where many words are part of the function.
    arguments: bool,
    /// Whether names here are certainly columns.
    sure: bool,
    /// Inside of `case`, whose words end an expression.
    case: bool,
    /// Among the arguments of a function that has `from` between them.
    from: bool,
    outputs: OutputNames,
    /// Directly among the outputs of a query, where a name can follow without `as`.
    label: bool,
    /// See [`ColumnRef::rare`].
    rare: bool,
}

/// Which clauses of a query to read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Clauses {
    All,
    /// Of one of several combined queries. The order and the limit belong to all of them.
    Body,
    Order,
}

/// What an expression turned out to be.
#[derive(Default)]
struct Value {
    /// The only thing in it is this column.
    column: Option<usize>,
    star: Option<Option<Name>>,
}

/// Words after a value that connect it with the next one.
const OPERATORS: [&str; 27] = [
    "and", "or", "xor", "not", "in", "like", "ilike", "rlike", "regexp", "glob", "match",
    "similar", "to", "between", "escape", "div", "mod", "overlaps", "at", "time", "zone", "sounds",
    "multiset", "member", "of", "collate", "uescape",
];

/// Words that end an expression, unless they stand in the arguments of a function.
const ENDS: [&str; 22] = [
    "from",
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "fetch",
    "for",
    "union",
    "intersect",
    "except",
    "minus",
    "window",
    "returning",
    "on",
    "using",
    "into",
    "as",
    "set",
    "with",
    "select",
];

const JOINS: [&str; 8] = [
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "straight_join",
];

/// Values that are words.
const CONSTANTS: [&str; 24] = [
    "null",
    "true",
    "false",
    "default",
    "current_date",
    "current_time",
    "current_timestamp",
    "current_user",
    "current_role",
    "current_schema",
    "current_catalog",
    "session_user",
    "system_user",
    "user",
    "localtime",
    "localtimestamp",
    "sysdate",
    "systimestamp",
    "rownum",
    "rowid",
    "utc_date",
    "utc_time",
    "utc_timestamp",
    "unknown",
];

const UNITS: [&str; 24] = [
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "microsecond",
    "week",
    "quarter",
    "year_month",
    "day_hour",
    "day_minute",
    "day_second",
    "day_microsecond",
    "hour_minute",
    "hour_second",
    "hour_microsecond",
    "minute_second",
    "minute_microsecond",
    "second_microsecond",
    "to",
    "precision",
    "varying",
    "local",
];

/// The beginnings of the clauses of a query, for misspelled words.
const CLAUSES: [&str; 15] = [
    "from",
    "where",
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "group",
    "order",
    "having",
    "limit",
    "union",
    "on",
    "returning",
    "offset",
];

impl Parser<'_> {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.at).copied()
    }

    fn word_at(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    fn word(&self) -> &str {
        self.word_at(self.at)
    }

    fn next_word(&self) -> &str {
        self.word_at(self.at + 1)
    }

    fn is_word(&self, word: &str) -> bool {
        self.word() == word
    }

    fn is_symbol_at(&self, at: usize, symbol: u8) -> bool {
        self.tokens.get(at).is_some_and(|token| token.is(symbol))
    }

    fn is(&self, symbol: u8) -> bool {
        self.is_symbol_at(self.at, symbol)
    }

    fn is_cursor(&self) -> bool {
        self.peek().is_some_and(|token| token.kind == Kind::Cursor)
    }

    /// At the end of the statement, or of the parentheses around it.
    fn is_end(&self) -> bool {
        self.peek()
            .is_none_or(|token| token.is(b';') || token.is(b')'))
    }

    fn accept_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        self.at += usize::from(found);
        found
    }

    fn accept(&mut self, symbol: u8) -> bool {
        let found = self.is(symbol);
        self.at += usize::from(found);
        found
    }

    fn accept_words(&mut self, words: &[&str]) {
        while !self.word().is_empty() && words.contains(&self.word()) {
            self.at += 1;
        }
    }

    fn scope(&mut self, parent: Option<usize>) -> usize {
        self.parsed.scopes.push(Scope {
            parent,
            ..Scope::default()
        });
        self.parsed.scopes.len() - 1
    }

    fn sources(&mut self, scope: usize) -> &mut Vec<Source> {
        &mut self.parsed.scopes[scope].sources
    }

    /// If the cursor is here, notes what fits, and goes on behind it.
    fn cursor(&mut self, scope: usize, kind: PlaceKind) -> bool {
        self.cursor_after(scope, 0..usize::MAX, Vec::new(), kind)
    }

    fn cursor_after(
        &mut self,
        scope: usize,
        visible: Range<usize>,
        path: Vec<Name>,
        kind: PlaceKind,
    ) -> bool {
        if !self.is_cursor() {
            return false;
        }
        self.at += 1;
        self.parsed.place.get_or_insert(Place {
            scope,
            visible,
            path,
            kind,
        });
        true
    }

    fn confuse(&mut self) {
        // What is found after a mistake is no reason to doubt the mistake.
        if self.parsed.problem.is_none() {
            self.parsed.confused = true;
        }
    }

    fn problem(&mut self, at: Range<usize>, message: String) {
        if !self.parsed.confused && self.parsed.problem.is_none() {
            self.parsed.problem = Some(Problem { at, message });
        }
    }

    /// Something has to be here and isn't.
    fn missing(&mut self, what: &str) {
        let (at, before) = match self.peek() {
            Some(token) => {
                let text = &self.text[token.start..token.end];
                (token.start..token.end, format!(" before `{text}`"))
            }
            None => {
                let last = self.tokens.last().map_or(0..0, |last| last.start..last.end);
                (last, String::new())
            }
        };
        self.problem(at, format!("{what} is missing{before}"));
    }

    fn name(&mut self, token: Token) -> Name {
        if let Ok(at) = self
            .tokens
            .binary_search_by_key(&token.start, |token| token.start)
        {
            self.read[at] = true;
        }
        let text = &self.text[token.start..token.end];
        if self.next_word() == "uescape" {
            // Another letter takes the place of the backslash in it.
            self.confuse();
        }
        let dialect = self.dialect;
        let (text, quoted) = match token.kind {
            Kind::Quoted | Kind::String => (unquote(text), true),
            _ => (text.to_owned(), false),
        };
        let key = dialect.key(&text, quoted);
        Name {
            text: match dialect {
                Dialect::Postgres | Dialect::Oracle => key.clone(),
                Dialect::Mysql | Dialect::Sqlite => text,
            },
            key,
            quoted,
            at: token.start..token.end,
        }
    }

    /// A name that stands on its own, without dots. Doesn't move.
    fn is_name(&self) -> bool {
        match self.peek().map(|token| token.kind) {
            Some(Kind::Quoted) => true,
            Some(Kind::Word) => !self.dialect.is_reserved(self.word()),
            _ => false,
        }
    }

    /// Steps over a name whose place says what it is, if there is one.
    fn accept_name(&mut self) {
        if let Some(token) = self.peek().filter(|_| self.is_name()) {
            self.name(token);
            self.at += 1;
        }
    }

    /// Steps over a token without knowing what it means. A keyword of the grammar is a name like
    /// any other then.
    fn skip(&mut self) {
        let unknown = match self.peek().map(|token| token.kind) {
            Some(Kind::Word) => !self.dialect.is_reserved(self.word()) && !self.is_word("byte"),
            Some(Kind::Quoted) => true,
            _ => false,
        };
        self.parsed.unread |= unknown && self.dialect == Dialect::Oracle;
        self.at += 1;
    }

    fn has_unread_names(&self) -> bool {
        self.tokens.iter().enumerate().any(|(at, token)| {
            let is_name = match token.kind {
                Kind::Word => {
                    let word = self.word_at(at);
                    !self.dialect.is_reserved(word) && !ORACLE_GRAMMAR.contains(&word)
                }
                Kind::Quoted => true,
                _ => false,
            };
            // Whoever looks for calls notices those with parentheses.
            is_name && !self.read[at] && !self.is_symbol_at(at + 1, b'(')
        })
    }

    /// Skips from an opening parenthesis to behind its partner. The cursor may be inside.
    fn skip_parentheses(&mut self, scope: usize) {
        if !self.is(b'(') {
            return;
        }
        let mut depth = 0;
        while let Some(token) = self.peek() {
            match token.kind {
                Kind::Symbol(b'(') => depth += 1,
                Kind::Symbol(b')') => depth -= 1,
                Kind::Symbol(b';') => return,
                Kind::Cursor => {
                    self.cursor(scope, PlaceKind::Value(Clause::Other));
                    continue;
                }
                _ => {}
            }
            self.skip();
            if depth == 0 {
                return;
            }
        }
    }

    // Statements

    fn statements(&mut self) {
        while self.at < self.tokens.len() {
            if self.accept(b';') {
                continue;
            }
            let before = self.at;
            let root = self.scope(None);
            self.statement(root);
            if self.is_end() && !self.is(b')') {
                continue;
            }
            // The statement is over, but the text isn't.
            if self.begins_statement() && self.at > before {
                let text = &self.words[self.at];
                let message = format!("`{text}` begins another statement. Is there a `;` missing?");
                let token = self.tokens[self.at];
                self.problem(token.start..token.end, message);
                continue;
            }
            self.stuck(root);
            while !self.is_end() && !(self.begins_statement() && self.at > before) {
                self.anything(root);
            }
            // Too many of them. Reported by whoever counts the parentheses.
            while self.accept(b')') {}
        }
    }

    /// Whether a new statement certainly begins here, although nothing ends the one before.
    fn begins_statement(&self) -> bool {
        match (self.word(), self.next_word()) {
            ("select", _) => true,
            ("insert", "into") | ("delete", "from") => true,
            ("create" | "drop" | "alter", "table" | "view" | "index") => true,
            ("update", _) => self.word_at(self.at + 2) == "set",
            ("with", _) => {
                self.word_at(self.at + 2) == "as" && self.is_symbol_at(self.at + 3, b'(')
            }
            _ => false,
        }
    }

    fn statement(&mut self, root: usize) {
        if self.cursor(root, PlaceKind::Statement) {
            return;
        }
        if self.is(b'(') {
            self.outer_query(root);
            return;
        }
        match self.word() {
            "with" => {
                self.with(root);
                if self.cursor(
                    root,
                    PlaceKind::Words(&["select", "insert into", "update", "delete from", "as"]),
                ) {
                    return;
                }
                match self.word() {
                    // Still to be written.
                    _ if self.is_end() => self.confuse(),
                    "insert" | "replace" => self.insert(root),
                    "update" => self.update(root),
                    "delete" => self.delete(root),
                    "merge" => self.merge(root),
                    _ => self.outer_query(root),
                }
            }
            "select" | "values" => self.outer_query(root),
            "table" if matches!(self.dialect, Dialect::Postgres | Dialect::Mysql) => {
                self.outer_query(root);
            }
            "perform" if self.dialect == Dialect::Postgres => {
                // A `select` in PL/pgSQL.
                self.confuse();
                self.words[self.at] = "select".to_owned();
                self.query(root, false);
            }
            "insert" => self.insert(root),
            "replace" if self.dialect != Dialect::Postgres => self.insert(root),
            "update" => self.update(root),
            "delete" => self.delete(root),
            "merge" => self.merge(root),
            "explain" | "describe" | "desc" => self.explain(root),
            "create" => self.create(root),
            word => {
                const STATEMENTS: [&str; 8] = [
                    "select", "insert", "update", "delete", "create", "alter", "drop", "with",
                ];
                if !self.dialect.is_keyword(word)
                    && let Some(meant) = closest(word, STATEMENTS.into_iter())
                {
                    let message = format!("`{word}` begins no statement. Did you mean `{meant}`?");
                    let token = self.tokens[self.at];
                    self.problem(token.start..token.end, message);
                }
                self.other(root);
            }
        }
    }

    /// A query that is the whole statement.
    fn outer_query(&mut self, root: usize) {
        let first = self.query(root, false);
        self.parsed.query = (root == 0).then_some(first);
    }

    fn explain(&mut self, root: usize) {
        self.at += 1;
        const STATEMENTS: [&str; 7] = [
            "select", "with", "values", "insert", "update", "delete", "merge",
        ];
        let begin = self.at;
        while let Some(token) = self.peek() {
            if token.is(b';') {
                break;
            }
            if token.kind == Kind::Cursor {
                let kind = if begin == self.at && self.dialect == Dialect::Mysql {
                    PlaceKind::Relation {
                        reads: true,
                        joins: false,
                    }
                } else {
                    PlaceKind::Statement
                };
                self.cursor(root, kind);
                self.confuse();
                return;
            }
            if token.is(b'(') {
                if matches!(self.next_word(), "select" | "with" | "values") {
                    self.explained(root);
                    return;
                }
                self.skip_parentheses(root);
                continue;
            }
            if STATEMENTS.contains(&self.word()) {
                self.explained(root);
                return;
            }
            self.at += 1;
        }
        self.confuse();
    }

    fn explained(&mut self, root: usize) {
        self.statement(root);
        // The result is a plan.
        self.parsed.query = None;
    }

    fn insert(&mut self, root: usize) {
        self.at += 1;
        self.accept_words(&[
            "or",
            "replace",
            "ignore",
            "abort",
            "rollback",
            "fail",
            "low_priority",
            "delayed",
            "high_priority",
        ]);
        if self.cursor(root, PlaceKind::Words(&["into"])) {
            return;
        }
        if !self.accept_word("into") && self.dialect != Dialect::Mysql {
            // `insert all` in Oracle.
            self.other(root);
            return;
        }
        let target = self.scope(Some(root));
        self.target(target, false);
        if self.is(b'(') && !self.begins_query(self.at) {
            self.at += 1;
            self.target_columns(target);
        }
        self.cursor(
            target,
            PlaceKind::Words(&["values", "select", "default values", "overriding"]),
        );
        if self.accept_word("overriding") {
            self.accept_words(&["system", "user", "value"]);
        }
        match self.word() {
            "default" => {
                self.at += 1;
                self.accept_word("values");
            }
            "values" | "value" => self.insert_values(root, target),
            "set" => {
                self.at += 1;
                self.assignments(target);
            }
            _ if self.begins_query(self.at) => {
                self.query(root, false);
            }
            _ if self.is_end() => {
                // Still to be written.
                self.confuse();
            }
            _ => {}
        }
        // `as new` in MySQL.
        if self.accept_word("as") {
            self.parsed.scopes[target].open = true;
            if self.is_name() {
                self.at += 1;
            }
            self.skip_parentheses(target);
        }
        self.cursor(target, PlaceKind::Words(&["on conflict", "returning"]));
        if self.accept_word("on") {
            self.on_conflict(target);
        }
        self.returning(target);
    }

    fn insert_values(&mut self, root: usize, target: usize) {
        self.at += 1;
        // In MySQL a value can use the columns that were set before it.
        let scope = if self.dialect == Dialect::Mysql {
            target
        } else {
            self.scope(Some(root))
        };
        loop {
            self.accept_word("row");
            if self.cursor(scope, PlaceKind::Nothing) {
                continue;
            }
            if !self.accept(b'(') {
                break;
            }
            let mode = self.mode(scope, Clause::Values);
            if !self.is(b')') {
                self.values(&mode);
            }
            self.close(scope);
            if !self.accept(b',') {
                break;
            }
        }
    }

    /// `on conflict (a) do update set ...` and `on duplicate key update ...`
    fn on_conflict(&mut self, target: usize) {
        if self.cursor(
            target,
            PlaceKind::Words(&["conflict", "duplicate key update"]),
        ) {
            return;
        }
        if self.accept_word("duplicate") {
            self.accept_word("key");
            self.accept_word("update");
            // It can use the columns of the query that is inserted.
            self.parsed.scopes[target].open = true;
            self.assignments(target);
            return;
        }
        if !self.accept_word("conflict") {
            return;
        }
        if self.accept_word("on") {
            self.accept_word("constraint");
            self.cursor(target, PlaceKind::Nothing);
            if self.is_name() {
                self.at += 1;
            }
        } else if self.accept(b'(') {
            let mode = Mode {
                arguments: true,
                ..self.mode(target, Clause::Other)
            };
            self.values(&mode);
            self.close(target);
            if self.accept_word("where") {
                let mode = self.mode(target, Clause::Where);
                self.value(&mode);
            }
        }
        self.cursor(target, PlaceKind::Words(&["do nothing", "do update set"]));
        if !self.accept_word("do") {
            return;
        }
        self.cursor(target, PlaceKind::Words(&["nothing", "update set"]));
        if self.accept_word("nothing") {
            return;
        }
        if self.accept_word("update") {
            let scope = self.scope(Some(target));
            if let Some(source) = self.sources(target).first().cloned() {
                let excluded = Source {
                    alias: Some(Name {
                        key: self.dialect.key("excluded", false),
                        text: self.dialect.key("excluded", false),
                        quoted: false,
                        at: 0..0,
                    }),
                    ..source.clone()
                };
                // For PostgreSQL a bare name could be in both, SQLite takes the table.
                if self.dialect == Dialect::Postgres {
                    self.sources(scope).push(source);
                }
                self.sources(scope).push(excluded);
            }
            self.cursor(scope, PlaceKind::Words(&["set"]));
            self.accept_word("set");
            self.assignments(scope);
            if self.accept_word("where") {
                let mode = self.mode(scope, Clause::Where);
                self.value(&mode);
            }
        }
    }

    fn returning(&mut self, scope: usize) {
        if !self.accept_word("returning") {
            return;
        }
        if self.is_word("with") {
            self.confuse();
        }
        let mut scope = scope;
        if self.dialect == Dialect::Sqlite {
            // Only the changed table counts there.
            let target = self.sources(scope).first().cloned();
            scope = self.scope(None);
            self.sources(scope).extend(target);
        }
        self.select_items(scope, Clause::Returning);
        if self.accept_word("into") {
            // Variables of the block around it.
            self.confuse();
            let mode = self.mode(scope, Clause::Other);
            self.values(&mode);
        }
    }

    /// The table that a statement changes, with its alias.
    fn target(&mut self, scope: usize, joins: bool) {
        self.accept_words(&["only"]);
        if self.is(b'(') {
            // `update (select ...)` in Oracle.
            self.table(scope, false);
            return;
        }
        let reads = PlaceKind::Relation {
            reads: false,
            joins,
        };
        if let Some(path) = self.path(scope, reads) {
            self.parsed.relations.push((path.clone(), scope));
            self.accept(b'*');
            let mut source = Source {
                from: From::Relation(path),
                alias: None,
                columns: Vec::new(),
            };
            if matches!(self.word(), "partition") && self.is_symbol_at(self.at + 1, b'(') {
                self.at += 1;
                self.skip_parentheses(scope);
            }
            if !matches!(
                self.word(),
                "value" | "values" | "default" | "overriding" | "log"
            ) {
                source.alias = self.alias(scope, false);
            }
            self.sources(scope).push(source);
        } else {
            self.sources(scope).push(UNKNOWN);
        }
    }

    /// Behind the opening parenthesis of `insert into t (`.
    fn target_columns(&mut self, scope: usize) {
        let first = self.parsed.targets.len();
        let mut cursor = false;
        loop {
            if self.is_cursor() {
                cursor |= self.parsed.place.is_none();
                self.cursor(scope, PlaceKind::Target(Vec::new()));
            } else if let Some(token) = self.peek()
                && matches!(token.kind, Kind::Word | Kind::Quoted)
            {
                let name = self.name(token);
                self.at += 1;
                // `t.a`, `a.b` and `a[1]`
                if self.is(b'.') || self.is(b'[') {
                    self.confuse();
                    while !self.is(b',') && !self.is_end() {
                        self.at += 1;
                    }
                }
                self.parsed.targets.push(TargetRef { name, scope });
            } else if !self.is(b')') {
                self.missing("The name of a column");
                break;
            }
            if !self.accept(b',') {
                break;
            }
            if self.is(b')') {
                self.missing("The name of a column");
            }
        }
        self.close(scope);
        if cursor {
            let listed = self.parsed.targets[first..].iter();
            let listed = listed.map(|target| target.name.key.clone()).collect();
            if let Some(place) = &mut self.parsed.place {
                place.kind = PlaceKind::Target(listed);
            }
        }
    }

    /// `a = 1, (b, c) = (select ...)`
    fn assignments(&mut self, scope: usize) {
        let first = self.parsed.targets.len();
        let mut cursor = false;
        let mode = self.mode(scope, Clause::Set);
        loop {
            if self.is_cursor() {
                cursor |= self.parsed.place.is_none();
                self.cursor(scope, PlaceKind::Target(Vec::new()));
            } else if self.accept(b'(') {
                self.target_columns(scope);
            } else if let Some(token) = self.peek()
                && matches!(token.kind, Kind::Word | Kind::Quoted | Kind::Param)
                && !self.dialect.is_reserved(self.word())
            {
                if self.is_symbol_at(self.at + 1, b'.') || self.is_symbol_at(self.at + 1, b'[') {
                    // `t.a = 1`, or a part of a column. The value matters more.
                    let mode = Mode {
                        sure: false,
                        ..mode.clone()
                    };
                    self.chain(&mode);
                    while !self.is(b'=') && !self.is(b',') && !self.is_end() {
                        self.at += 1;
                    }
                } else {
                    self.at += 1;
                    if token.kind != Kind::Param {
                        let name = self.name(token);
                        self.parsed.targets.push(TargetRef { name, scope });
                    }
                }
            } else {
                self.missing("The name of a column");
                break;
            }
            if self.cursor(scope, PlaceKind::Words(&["="])) {
                continue;
            }
            // `:=` works in MySQL.
            self.accept(b':');
            if !self.accept(b'=') {
                if !self.is_end() {
                    self.confuse();
                }
                break;
            }
            self.value(&mode);
            if !self.accept(b',') {
                break;
            }
        }
        if cursor {
            let listed = self.parsed.targets[first..].iter();
            let listed = listed.map(|target| target.name.key.clone()).collect();
            if let Some(place) = &mut self.parsed.place {
                place.kind = PlaceKind::Target(listed);
            }
        }
    }

    fn update(&mut self, root: usize) {
        self.at += 1;
        self.accept_words(&[
            "or",
            "rollback",
            "abort",
            "replace",
            "fail",
            "ignore",
            "low_priority",
        ]);
        let scope = self.scope(Some(root));
        self.target(scope, false);
        if self.dialect != Dialect::Mysql {
            self.cursor(scope, PlaceKind::Words(&["set"]));
        }
        // More tables in MySQL.
        self.joins(scope, 0);
        while self.accept(b',') {
            let first = self.sources(scope).len();
            self.table(scope, false);
            self.joins(scope, first);
        }
        self.cursor(scope, PlaceKind::Words(&["set"]));
        if self.accept_word("set") {
            self.assignments(scope);
        } else {
            self.confuse();
        }
        self.clauses(scope, Clauses::All);
        self.returning(scope);
    }

    fn delete(&mut self, root: usize) {
        self.at += 1;
        self.accept_words(&["low_priority", "quick", "ignore"]);
        if self.cursor(root, PlaceKind::Words(&["from"])) {
            return;
        }
        let scope = self.scope(Some(root));
        if !self.accept_word("from") {
            if self.dialect == Dialect::Mysql {
                // `delete a, b from a join b`: the names in front are aliases.
                while !self.is_word("from") && !self.is_end() {
                    self.at += 1;
                }
                self.accept_word("from");
                self.from(scope);
                self.clauses(scope, Clauses::All);
                return;
            }
            if self.dialect != Dialect::Oracle {
                self.confuse();
            }
        }
        if self.dialect == Dialect::Mysql {
            let rest = &self.words[self.at..];
            let using = rest.iter().position(|word| word == "using");
            let clause = rest
                .iter()
                .position(|word| word == "where" || word == "join");
            if let Some(using) = using
                && clause.is_none_or(|clause| using < clause)
            {
                // `delete from a, b using a join b`: again, the first names are aliases.
                self.at += using + 1;
                self.from(scope);
                self.clauses(scope, Clauses::All);
                return;
            }
        }
        self.target(scope, false);
        if self.dialect == Dialect::Mysql && (self.is(b',') || JOINS.contains(&self.word())) {
            self.confuse();
        }
        if self.accept_word("using") {
            self.from(scope);
        }
        self.clauses(scope, Clauses::All);
        self.returning(scope);
    }

    fn merge(&mut self, root: usize) {
        self.at += 1;
        if self.cursor(root, PlaceKind::Words(&["into"])) {
            return;
        }
        self.accept_word("into");
        let scope = self.scope(Some(root));
        self.target(scope, false);
        self.cursor(scope, PlaceKind::Words(&["using"]));
        if !self.accept_word("using") {
            self.confuse();
            return;
        }
        self.table(scope, false);
        self.cursor(scope, PlaceKind::Words(&["on"]));
        if self.accept_word("on") {
            let mode = self.mode(scope, Clause::On);
            self.value(&mode);
        }
        // Without a partner, a row has only one side.
        let one_sided = |parser: &mut Self, number: usize| {
            let source = parser.sources(scope).get(number).cloned();
            let side = parser.scope(Some(root));
            parser.sources(side).extend(source);
            side
        };
        let only_target = one_sided(self, 0);
        let only_source = one_sided(self, 1);
        let both = scope;
        while self.accept_word("when") {
            self.cursor(
                both,
                PlaceKind::Words(&["matched then", "not matched then"]),
            );
            let unmatched = self.accept_word("not");
            self.cursor(both, PlaceKind::Words(&["matched"]));
            self.accept_words(&["matched", "by"]);
            self.cursor(
                both,
                PlaceKind::Words(if unmatched {
                    &["then", "and", "by source", "by target"]
                } else {
                    &["then", "and"]
                }),
            );
            let scope = match (unmatched, self.word()) {
                (true, "source") => only_target,
                (true, _) => only_source,
                (false, _) => both,
            };
            self.accept_words(&["source", "target"]);
            if self.accept_word("and") {
                let mode = Mode {
                    case: true,
                    ..self.mode(scope, Clause::Where)
                };
                self.value(&mode);
            }
            self.accept_word("then");
            self.cursor(
                scope,
                PlaceKind::Words(&["update set", "insert", "delete", "do nothing"]),
            );
            match self.word() {
                "update" => {
                    self.at += 1;
                    self.cursor(scope, PlaceKind::Words(&["set"]));
                    self.accept_word("set");
                    self.assignments(scope);
                    if self.accept_word("where") {
                        let mode = self.mode(scope, Clause::Where);
                        self.value(&mode);
                    }
                    if self.accept_word("delete") && self.accept_word("where") {
                        let mode = self.mode(scope, Clause::Where);
                        self.value(&mode);
                    }
                }
                "insert" => {
                    self.at += 1;
                    if self.accept(b'(') {
                        self.target_columns(both);
                    }
                    self.accept_words(&["overriding", "system", "user", "value"]);
                    self.cursor(scope, PlaceKind::Words(&["values", "default values"]));
                    if self.accept_word("default") {
                        self.accept_word("values");
                    } else if self.accept_word("values") && self.accept(b'(') {
                        let mode = self.mode(scope, Clause::Values);
                        self.values(&mode);
                        self.close(scope);
                    }
                    if self.accept_word("where") {
                        let mode = self.mode(scope, Clause::Where);
                        self.value(&mode);
                    }
                }
                _ => self.accept_words(&["delete", "do", "nothing"]),
            }
            self.cursor(
                both,
                PlaceKind::Words(&["when matched", "when not matched"]),
            );
        }
        self.returning(scope);
    }

    fn create(&mut self, root: usize) {
        self.at += 1;
        let recursive = (0..4).any(|ahead| self.word_at(self.at + ahead) == "recursive");
        self.accept_words(&[
            "or",
            "replace",
            "global",
            "local",
            "temp",
            "temporary",
            "unlogged",
            "unique",
            "recursive",
            "materialized",
            "force",
            "private",
        ]);
        let kinds: &[&str] = match self.word_at(self.at - 1) {
            "create" => &[
                "table",
                "view",
                "index",
                "unique index",
                "materialized view",
                "function",
                "procedure",
                "trigger",
                "sequence",
                "schema",
                "type",
                "temporary table",
                "or replace",
                "extension",
                "user",
                "role",
                "database",
                "synonym",
            ],
            "or" => &["replace"],
            "replace" => &["view", "function", "procedure", "trigger", "synonym"],
            "unique" => &["index"],
            "materialized" => &["view"],
            _ => &["table", "view"],
        };
        if self.cursor(root, PlaceKind::Words(kinds)) {
            return;
        }
        let object = self.word().to_owned();
        match object.as_str() {
            "view" | "table" => {
                self.at += 1;
                self.accept_words(&["if", "not", "exists"]);
                self.cursor(root, PlaceKind::Nothing);
                if recursive && let Some(name) = self.peek().map(|token| self.name(token)) {
                    self.parsed.scopes[root].ctes.push(Cte {
                        name,
                        columns: Vec::new(),
                        query: None,
                    });
                }
                while self.is_name() || self.is(b'.') {
                    self.at += 1;
                }
                if self.is(b'(') && !self.begins_query(self.at) {
                    if object == "table" {
                        self.definitions(root);
                    } else {
                        self.skip_parentheses(root);
                    }
                }
                self.cursor(root, PlaceKind::Words(&["as", "("]));
                // Options such as `with (fillfactor = 70)` and `on commit drop`.
                while !self.is_end() && !self.is_word("as") && !self.begins_query(self.at) {
                    if self.is(b'(') {
                        self.skip_parentheses(root);
                    } else if !self.cursor(root, PlaceKind::Nothing) {
                        self.at += 1;
                    }
                }
                self.accept_word("as");
                if self.is_end() {
                    self.confuse();
                    return;
                }
                if self.is_word("execute") {
                    self.other(root);
                    return;
                }
                if self.is_word("with") {
                    self.with(root);
                }
                self.query(root, false);
                // `with no data`, `with check option`, `with read only`
                if self.accept_word("with") {
                    self.accept_words(&[
                        "no", "data", "local", "cascaded", "check", "option", "read", "only",
                    ]);
                }
            }
            "index" => {
                self.at += 1;
                self.accept_words(&["concurrently", "if", "not", "exists"]);
                if !self.cursor(root, PlaceKind::Nothing) && !self.is_word("on") {
                    while self.is_name() || self.is(b'.') {
                        self.at += 1;
                    }
                }
                self.cursor(root, PlaceKind::Words(&["on"]));
                if !self.accept_word("on") {
                    self.confuse();
                    return;
                }
                let scope = self.scope(Some(root));
                self.target(scope, false);
                if self.accept_word("using") {
                    self.cursor(
                        scope,
                        PlaceKind::Words(&["btree", "hash", "gin", "gist", "brin", "spgist"]),
                    );
                    if self.is_name() {
                        self.at += 1;
                    }
                }
                if self.accept(b'(') {
                    let mode = Mode {
                        arguments: true,
                        ..self.mode(scope, Clause::Other)
                    };
                    self.order_by(&mode);
                    self.close(scope);
                }
                // Options in between are not worth knowing.
                while !self.is_end() && !self.is_word("where") {
                    self.confuse();
                    self.anything(scope);
                }
                if self.accept_word("where") {
                    let mode = self.mode(scope, Clause::Where);
                    self.value(&mode);
                }
            }
            _ => self.other(root),
        }
    }

    /// The columns and constraints of `create table`.
    fn definitions(&mut self, root: usize) {
        self.confuse();
        self.at += 1;
        let mut depth = 1;
        // In a definition: 0 at the name, 1 at the type, 2 behind it.
        let mut part = 0;
        while let Some(token) = self.peek() {
            if token.is(b';') {
                return;
            }
            if token.kind == Kind::Cursor {
                let kind = match part {
                    _ if self.at > 0 && self.word_at(self.at - 1) == "references" => {
                        PlaceKind::Relation {
                            reads: false,
                            joins: false,
                        }
                    }
                    0 => PlaceKind::Words(&[
                        "primary key",
                        "foreign key",
                        "unique",
                        "check",
                        "constraint",
                    ]),
                    1 => PlaceKind::Type,
                    _ => PlaceKind::Words(&[
                        "not null",
                        "primary key",
                        "references",
                        "default",
                        "unique",
                        "check",
                        "generated",
                        "null",
                    ]),
                };
                self.cursor(root, kind);
                part += 1;
                continue;
            }
            self.at += 1;
            match token.kind {
                Kind::Symbol(b'(') => depth += 1,
                Kind::Symbol(b')') => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                Kind::Symbol(b',') if depth == 1 => part = 0,
                _ if depth == 1 => part += 1,
                _ => {}
            }
        }
    }

    /// A statement whose grammar isn't worth knowing. Finds tables for completion in it.
    fn other(&mut self, root: usize) {
        self.confuse();
        const BEFORE_RELATION: [&str; 16] = [
            "table",
            "view",
            "references",
            "on",
            "truncate",
            "join",
            "from",
            "into",
            "update",
            "describe",
            "desc",
            "analyze",
            "vacuum",
            "lock",
            "only",
            "exists",
        ];
        const BEFORE_COLUMN: [&str; 6] = ["column", "rename", "alter", "drop", "modify", "change"];
        let scope = self.scope(Some(root));
        let mut last = String::new();
        let mut first = String::new();
        // The word before the last one.
        let mut earlier = String::new();
        while let Some(token) = self.peek() {
            if token.is(b';') {
                return;
            }
            let word = self.word().to_owned();
            if first.is_empty() {
                first.clone_from(&word);
            }
            let has_table = !self.parsed.scopes[scope].sources.is_empty();
            if token.kind == Kind::Cursor
                && let Some(words) = self.words_of_other(&first, &earlier, &last, has_table)
            {
                self.cursor(scope, PlaceKind::Words(words));
                continue;
            }
            if first == "alter" && has_table && BEFORE_COLUMN.contains(&last.as_str()) {
                if self.cursor(scope, PlaceKind::Target(Vec::new())) {
                    continue;
                }
            } else if BEFORE_RELATION.contains(&last.as_str())
                && (token.kind == Kind::Cursor || self.is_name())
                && !matches!(word.as_str(), "if" | "only" | "exists")
            {
                let kind = PlaceKind::Relation {
                    reads: false,
                    joins: false,
                };
                if let Some(path) = self.path(scope, kind) {
                    self.parsed.relations.push((path.clone(), scope));
                    let source = Source {
                        from: From::Relation(path),
                        alias: None,
                        columns: Vec::new(),
                    };
                    self.sources(scope).push(source);
                }
                last.clear();
                earlier.clear();
                continue;
            }
            // A query inside, as in `declare c cursor for select`.
            let query = match word.as_str() {
                "select" => !matches!(self.next_word(), "on" | "to" | "using"),
                "with" => {
                    matches!(last.as_str(), "for" | "as" | "is" | "in" | "query")
                        || self.at > 0 && self.is_symbol_at(self.at - 1, b'(')
                }
                _ => false,
            };
            if query && !matches!(first.as_str(), "grant" | "revoke") {
                self.query(root, true);
                last.clear();
                continue;
            }
            if self.cursor(
                scope,
                if last == "type" {
                    PlaceKind::Type
                } else {
                    PlaceKind::Nothing
                },
            ) {
                continue;
            }
            self.at += 1;
            earlier = last;
            last = word;
        }
    }

    /// What can follow the first words of a statement that [`Self::other`] reads. `last` is empty
    /// right behind the name of a table.
    fn words_of_other(
        &self,
        first: &str,
        earlier: &str,
        last: &str,
        has_table: bool,
    ) -> Option<&'static [&'static str]> {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        const OBJECTS: &[&str] = &[
            "table",
            "view",
            "index",
            "materialized view",
            "function",
            "procedure",
            "trigger",
            "sequence",
            "schema",
            "type",
            "extension",
            "user",
            "role",
            "database",
            "synonym",
        ];
        let words: &[&str] = match (first, last) {
            ("drop" | "alter", "drop" | "alter") if earlier.is_empty() && !has_table => OBJECTS,
            ("drop", "table" | "view" | "index" | "sequence" | "schema" | "function") => {
                // The names of tables come from the catalog.
                return None;
            }
            ("drop", "if") => &["exists"],
            ("drop", "") if has_table => match self.dialect {
                Oracle => &["cascade constraints", "purge"],
                Sqlite => &[],
                _ => &["cascade", "restrict"],
            },
            ("alter", "") if has_table => match self.dialect {
                Postgres => &[
                    "add column",
                    "alter column",
                    "drop column",
                    "rename column",
                    "rename to",
                    "add constraint",
                    "drop constraint",
                    "owner to",
                    "set schema",
                    "enable row level security",
                ],
                Mysql => &[
                    "add column",
                    "modify column",
                    "change column",
                    "drop column",
                    "rename column",
                    "rename to",
                    "add constraint",
                    "add index",
                    "drop index",
                    "engine",
                ],
                Sqlite => &["add column", "rename column", "rename to", "drop column"],
                Oracle => &[
                    "add",
                    "modify",
                    "drop column",
                    "rename column",
                    "rename to",
                    "add constraint",
                    "drop constraint",
                ],
            },
            ("alter", "rename") if has_table => &["column", "to"],
            ("alter", "alter" | "modify" | "change") if has_table && self.dialect == Mysql => {
                &["column"]
            }
            ("alter", "add") if has_table => match self.dialect {
                Sqlite => &["column"],
                Oracle => &[
                    "constraint",
                    "primary key",
                    "foreign key",
                    "unique",
                    "check",
                ],
                _ => &[
                    "column",
                    "constraint",
                    "primary key",
                    "foreign key",
                    "unique",
                    "check",
                ],
            },
            ("truncate", "truncate") => return None,
            _ => return None,
        };
        Some(words)
    }

    // Queries

    /// Whether the token at this index begins a query, maybe behind parentheses.
    fn begins_query(&self, mut at: usize) -> bool {
        while self.is_symbol_at(at, b'(') {
            at += 1;
        }
        match self.word_at(at) {
            "select" => true,
            // Not the options in `create view v with (...) as`.
            "with" => !self.is_symbol_at(at + 1, b'('),
            "values" => self.is_symbol_at(at + 1, b'(') || self.word_at(at + 1) == "row",
            "table" => {
                matches!(self.dialect, Dialect::Postgres | Dialect::Mysql)
                    && !self.is_symbol_at(at + 1, b'(')
            }
            _ => false,
        }
    }

    /// The same for the parenthesis here. `((select 1) + 2)` is a value, no query.
    fn encloses_query(&self) -> bool {
        if !self.is(b'(') || !self.begins_query(self.at) {
            return false;
        }
        if !self.is_symbol_at(self.at + 1, b'(') {
            return true;
        }
        let mut depth = 0;
        for at in self.at + 1..self.tokens.len() {
            if self.is_symbol_at(at, b'(') {
                depth += 1;
            } else if self.is_symbol_at(at, b')') {
                depth -= 1;
            }
            if depth == 0 {
                let next = at + 1;
                return self.is_symbol_at(next, b')')
                    || matches!(
                        self.word_at(next),
                        "union" | "intersect" | "except" | "minus" | "order" | "limit"
                    );
            }
        }
        true
    }

    fn with(&mut self, scope: usize) {
        self.at += 1;
        if self.dialect == Dialect::Oracle && matches!(self.word(), "function" | "procedure") {
            self.other(scope);
            return;
        }
        // It can also be the name of the query.
        if !(self.next_word() == "as" || self.is_symbol_at(self.at + 1, b'(')) {
            self.accept_word("recursive");
        }
        loop {
            self.cursor(scope, PlaceKind::Nothing);
            let Some(token) = self.peek().filter(|_| self.is_name()) else {
                if self.parsed.place.is_none() {
                    self.missing("A name");
                }
                return;
            };
            let name = self.name(token);
            self.at += 1;
            let columns = self.names(scope);
            self.cursor(scope, PlaceKind::Words(&["as"]));
            self.accept_word("as");
            self.accept_words(&["not", "materialized"]);
            self.parsed.scopes[scope].ctes.push(Cte {
                name,
                columns,
                query: None,
            });
            let index = self.parsed.scopes[scope].ctes.len() - 1;
            if self.accept(b'(') {
                let query = self.cte_body(scope);
                self.parsed.scopes[scope].ctes[index].query = query;
                self.close(scope);
            } else {
                self.confuse();
            }
            while matches!(self.word(), "search" | "cycle") {
                // They add columns.
                self.parsed.scopes[scope].ctes[index].query = None;
                self.confuse();
                while !self.is_end()
                    && !self.is(b',')
                    && !matches!(self.word(), "select" | "insert" | "update" | "delete")
                {
                    self.at += 1;
                }
            }
            if !self.accept(b',') {
                return;
            }
        }
    }

    fn cte_body(&mut self, scope: usize) -> Option<usize> {
        match self.word() {
            "insert" | "update" | "delete" | "merge" => {
                let root = self.scope(Some(scope));
                self.statement(root);
                // The scope that `returning` belongs to came right after.
                Some(root + 1).filter(|&target| target < self.parsed.scopes.len())
            }
            _ if self.is_end() => None,
            _ => Some(self.query(scope, true)),
        }
    }

    /// Returns the scope whose outputs are those of the query. `nested` ones end with a
    /// parenthesis.
    fn query(&mut self, parent: usize, nested: bool) -> usize {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.confuse();
            self.at = self.tokens.len();
            self.depth -= 1;
            return self.scope(Some(parent));
        }
        let mut holder = parent;
        if self.is_word("with") {
            holder = self.scope(Some(parent));
            self.with(holder);
        }
        let first = self.term(holder, false);
        let mut last = first;
        let mut combined = false;
        loop {
            if matches!(self.word(), "union" | "intersect" | "except" | "minus") {
                if self.dialect != Dialect::Oracle && self.is_word("minus") {
                    break;
                }
                self.at += 1;
                let bare = !matches!(self.word(), "all" | "distinct");
                self.accept_words(&["all", "distinct"]);
                last = self.term(holder, bare);
                combined = true;
                self.parsed.scopes[first].combined = true;
            }
            let stopped = self.at;
            if combined && matches!(self.word(), "order" | "limit" | "offset" | "fetch") {
                // These see only the outputs.
                let whole = self.scope(Some(parent));
                self.parsed.scopes[whole].open = true;
                self.parsed.scopes[whole].outputs = self.parsed.scopes[first].outputs.clone();
                self.clauses(whole, Clauses::Order);
            } else if combined {
                self.clauses(last, Clauses::Body);
            } else {
                self.clauses(last, Clauses::All);
            }
            if self.at == stopped
                && !matches!(self.word(), "union" | "intersect" | "except" | "minus")
            {
                if self.is_end() {
                    break;
                }
                // The words that follow a query belong to the statement around it.
                let outer = matches!(self.word(), "on" | "returning" | "with" | "as")
                    || self.begins_statement();
                if !nested && outer {
                    break;
                }
                self.stuck(last);
                let stopped = self.at;
                self.recover(last);
                if self.at == stopped && !self.is_end() && !self.begins_clause() {
                    self.anything(last);
                }
            }
        }
        self.depth -= 1;
        first
    }

    /// Whether [`Self::clauses`] knows what to do here.
    fn begins_clause(&self) -> bool {
        matches!(
            self.word(),
            "from"
                | "into"
                | "where"
                | "having"
                | "group"
                | "order"
                | "limit"
                | "offset"
                | "fetch"
                | "for"
                | "union"
                | "intersect"
                | "except"
        )
    }

    /// `combines` right behind `union` and the like, where `all` can follow.
    fn term(&mut self, holder: usize, combines: bool) -> usize {
        let beginnings = PlaceKind::Words(if combines {
            &["all", "select", "values"]
        } else {
            &["select", "values"]
        });
        if self.is(b'(') {
            self.at += 1;
            let scope = self.query(holder, true);
            self.close(holder);
            return scope;
        }
        match self.word() {
            "select" => self.select(holder),
            "values" => {
                self.at += 1;
                let scope = self.scope(Some(holder));
                let mode = self.mode(scope, Clause::Values);
                let mut columns = 1;
                loop {
                    self.accept_word("row");
                    if !self.accept(b'(') {
                        break;
                    }
                    columns = self.values(&mode);
                    self.close(scope);
                    if !self.accept(b',') {
                        break;
                    }
                }
                let outputs = &mut self.parsed.scopes[scope].outputs;
                outputs.resize(columns, Output::Unnamed);
                scope
            }
            "table" => {
                self.at += 1;
                let scope = self.scope(Some(holder));
                self.table(scope, false);
                self.parsed.scopes[scope].outputs.push(Output::Star(None));
                scope
            }
            _ => {
                let scope = self.scope(Some(holder));
                self.parsed.scopes[scope].outputs.push(Output::Unnamed);
                if !self.cursor(scope, beginnings) {
                    if self.is_end() && self.at > 0 {
                        self.missing("A query");
                    } else {
                        self.confuse();
                    }
                }
                scope
            }
        }
    }

    fn select(&mut self, holder: usize) -> usize {
        self.at += 1;
        let scope = self.scope(Some(holder));
        loop {
            match self.word() {
                "all" => self.at += 1,
                "distinct" | "unique" => {
                    self.parsed.scopes[scope].grouped = true;
                    self.at += 1;
                    if self.accept_word("on") && self.accept(b'(') {
                        let mode = Mode {
                            outputs: OutputNames::Order,
                            ..self.mode(scope, Clause::Select)
                        };
                        self.values(&mode);
                        self.close(scope);
                    }
                }
                "distinctrow"
                | "high_priority"
                | "straight_join"
                | "sql_small_result"
                | "sql_big_result"
                | "sql_buffer_result"
                | "sql_no_cache"
                | "sql_calc_found_rows"
                    if self.dialect == Dialect::Mysql =>
                {
                    self.at += 1;
                }
                _ => break,
            }
        }
        // PostgreSQL knows queries without columns.
        let empty = self.is_word("from") || self.is_end();
        if !empty {
            self.select_items(scope, Clause::Select);
        } else if self.dialect != Dialect::Postgres {
            self.missing("A column");
        }
        scope
    }

    /// `a, b as c, t.*`
    fn select_items(&mut self, scope: usize, clause: Clause) {
        let mode = Mode {
            label: true,
            ..self.mode(scope, clause)
        };
        loop {
            let value = self.value(&mode);
            let alias = match value.star {
                Some(_) => None,
                None => self.alias(scope, true),
            };
            self.cursor_after(
                scope,
                0..usize::MAX,
                Vec::new(),
                PlaceKind::AfterValue(clause),
            );
            let output = match (value.star, alias, value.column) {
                (Some(star), _, _) => Output::Star(star),
                (None, Some(alias), column) => Output::Named(alias, column),
                (None, None, Some(column)) => {
                    match self.parsed.columns[column].path.last().cloned() {
                        Some(name) => Output::Named(name, Some(column)),
                        None => Output::Unnamed,
                    }
                }
                (None, None, None) => Output::Unnamed,
            };
            self.parsed.scopes[scope].outputs.push(output);
            if !self.accept(b',') {
                return;
            }
        }
    }

    /// What can follow the columns of a query, or the table of an `update`.
    fn clauses(&mut self, scope: usize, part: Clauses) {
        let whole = part == Clauses::Order;
        loop {
            match self.word() {
                "from" if !whole => {
                    self.at += 1;
                    self.from(scope);
                }
                "into" if !whole => self.into(scope),
                "where" if !whole => {
                    self.at += 1;
                    if self.is_word("current") && self.next_word() == "of" {
                        self.at += 2;
                        self.cursor(scope, PlaceKind::Nothing);
                        self.accept_name();
                        continue;
                    }
                    let mode = self.mode(scope, Clause::Where);
                    self.value(&mode);
                }
                "having" if !whole => {
                    self.at += 1;
                    let mode = Mode {
                        outputs: OutputNames::Having,
                        ..self.mode(scope, Clause::Having)
                    };
                    self.value(&mode);
                }
                "group" if !whole => {
                    self.at += 1;
                    self.group_by(scope);
                }
                "start" if self.next_word() == "with" => {
                    self.at += 2;
                    let mode = self.mode(scope, Clause::Where);
                    self.value(&mode);
                }
                "connect" if self.next_word() == "by" => {
                    self.at += 2;
                    self.accept_word("nocycle");
                    let mode = self.mode(scope, Clause::Where);
                    self.value(&mode);
                }
                "window" if !whole && self.dialect != Dialect::Oracle => {
                    self.at += 1;
                    self.windows(scope);
                }
                "order" | "limit" | "offset" | "fetch" if part == Clauses::Body => return,
                "order" => {
                    self.at += 1;
                    self.accept_word("siblings");
                    if self.cursor(scope, PlaceKind::Words(&["by"])) {
                        continue;
                    }
                    if !self.accept_word("by") {
                        self.missing("`by`");
                    }
                    self.order_by(&Mode {
                        outputs: OutputNames::Order,
                        ..self.mode(scope, Clause::OrderBy)
                    });
                }
                "limit" => {
                    self.at += 1;
                    let mode = self.mode(scope, Clause::Limit);
                    self.values(&mode);
                }
                "offset" => {
                    self.at += 1;
                    let mode = self.mode(scope, Clause::Limit);
                    self.value(&mode);
                    self.accept_words(&["row", "rows"]);
                }
                "fetch" => {
                    self.at += 1;
                    self.accept_words(&["first", "next"]);
                    if !matches!(self.word(), "row" | "rows") {
                        let mode = Mode {
                            sure: false,
                            ..self.mode(scope, Clause::Limit)
                        };
                        self.value(&mode);
                    }
                    self.accept_words(&["percent", "row", "rows", "only", "with", "ties"]);
                }
                "for" => {
                    self.at += 1;
                    self.cursor(scope, PlaceKind::Words(&["update", "share"]));
                    self.accept_words(&["no", "key", "update", "share", "read", "only"]);
                    self.cursor(scope, PlaceKind::Words(&["skip locked", "nowait", "of"]));
                    if self.accept_word("of") {
                        // Aliases, but columns in Oracle.
                        let mode = Mode {
                            sure: false,
                            ..self.mode(scope, Clause::Other)
                        };
                        self.values(&mode);
                    }
                    self.accept_words(&["nowait", "skip", "locked", "wait"]);
                    if self.peek().is_some_and(|token| token.kind == Kind::Number) {
                        self.at += 1;
                    }
                }
                "lock" if self.next_word() == "in" => {
                    self.accept_words(&["lock", "in", "share", "mode"]);
                }
                _ => {
                    if !self.is_cursor() {
                        return;
                    }
                    self.cursor(scope, PlaceKind::AfterRelation);
                }
            }
        }
    }

    fn into(&mut self, scope: usize) {
        self.at += 1;
        if self.dialect != Dialect::Postgres {
            // Variables or a file.
            self.confuse();
            let mode = self.mode(scope, Clause::Other);
            self.values(&mode);
            return;
        }
        self.accept_words(&["temporary", "temp", "unlogged", "table"]);
        self.cursor(scope, PlaceKind::Nothing);
        while self.is_name() || self.is(b'.') {
            self.at += 1;
        }
    }

    fn group_by(&mut self, scope: usize) {
        self.parsed.scopes[scope].grouped = true;
        if self.cursor(scope, PlaceKind::Words(&["by"])) {
            return;
        }
        if !self.accept_word("by") {
            self.missing("`by`");
        }
        self.accept_words(&["all", "distinct"]);
        let mode = Mode {
            outputs: OutputNames::Group,
            ..self.mode(scope, Clause::GroupBy)
        };
        loop {
            // `rollup (a, b)` reads like a function, and `grouping sets (...)` nearly.
            if self.is_word("grouping") && self.next_word() == "sets" {
                self.at += 2;
            }
            self.value(&mode);
            if !self.accept(b',') {
                break;
            }
        }
        if self.is_word("with") && self.next_word() == "rollup" {
            self.at += 2;
        }
    }

    fn windows(&mut self, scope: usize) {
        loop {
            self.accept_name();
            self.accept_word("as");
            if self.is(b'(') {
                self.window(&self.mode(scope, Clause::Other));
            }
            if !self.accept(b',') {
                return;
            }
        }
    }

    fn order_by(&mut self, mode: &Mode) {
        loop {
            self.value(mode);
            if self.accept_word("using") {
                while self.peek().is_some_and(
                    |token| matches!(token.kind, Kind::Symbol(s) if s != b',' && s != b')'),
                ) {
                    self.at += 1;
                }
            }
            self.accept_words(&["asc", "desc", "nulls", "first", "last"]);
            self.cursor_after(
                mode.scope,
                mode.visible.clone(),
                Vec::new(),
                PlaceKind::AfterValue(match mode.clause {
                    // Of an index.
                    Clause::Other => Clause::InnerOrder,
                    clause => clause,
                }),
            );
            if !self.accept(b',') {
                return;
            }
        }
    }

    // Tables

    fn from(&mut self, scope: usize) {
        loop {
            let first = self.sources(scope).len();
            self.table(scope, false);
            self.joins(scope, first);
            if !self.accept(b',') {
                return;
            }
        }
    }

    /// `first` is the index of the source at which the joined tables begin.
    fn joins(&mut self, scope: usize, first: usize) {
        // Where the right sides of the joins begin that still wait for their condition. In
        // `a join b join c on ... on ...` the first condition is between `b` and `c`.
        let mut waiting: Vec<usize> = Vec::new();
        loop {
            let after = if waiting.is_empty() {
                PlaceKind::AfterRelation
            } else {
                PlaceKind::AfterJoin
            };
            if self.cursor(scope, after) {
                continue;
            }
            match self.word() {
                "natural" => {
                    self.at += 1;
                    self.parsed.scopes[scope].merges = true;
                }
                "inner" | "left" | "right" | "full" | "cross" | "outer" => {
                    self.at += 1;
                    self.cursor(scope, PlaceKind::Words(&["join", "outer join"]));
                    self.accept_word("outer");
                    if !JOINS.contains(&self.word()) && !self.is_word("apply") {
                        self.missing("`join`");
                        return;
                    }
                }
                "join" | "straight_join" => {
                    let before = self.at.checked_sub(1).map_or("", |at| self.word_at(at));
                    if before != "cross" && before != "natural" {
                        waiting.push(self.parsed.scopes[scope].sources.len());
                    }
                    self.at += 1;
                    self.table(scope, true);
                }
                "apply" if self.dialect == Dialect::Oracle => {
                    self.at += 1;
                    self.table(scope, true);
                }
                "on" => {
                    self.at += 1;
                    waiting.pop();
                    let mode = Mode {
                        visible: waiting.last().copied().unwrap_or(first)
                            ..self.sources(scope).len(),
                        ..self.mode(scope, Clause::On)
                    };
                    self.value(&mode);
                }
                "using" => {
                    self.at += 1;
                    waiting.pop();
                    self.parsed.scopes[scope].merges = true;
                    if !self.accept(b'(') {
                        return;
                    }
                    let last = self.sources(scope).len();
                    loop {
                        self.cursor_after(scope, first..last, Vec::new(), PlaceKind::Using);
                        self.accept_name();
                        if !self.accept(b',') {
                            break;
                        }
                    }
                    self.close(scope);
                    if self.is_word("as") {
                        // Another name for the joined columns.
                        self.alias(scope, false);
                        self.parsed.scopes[scope].open = true;
                    }
                }
                _ => return,
            }
        }
    }

    /// One table, function or subquery in `from`. `joins` when it is behind `join`.
    fn table(&mut self, scope: usize, joins: bool) {
        let lateral = self.is_word("lateral")
            || self.at > 0 && self.word_at(self.at - 1) == "apply"
            || self.dialect == Dialect::Sqlite;
        self.accept_words(&["lateral", "only"]);
        let mut source = UNKNOWN;
        if self.encloses_query() {
            self.at += 1;
            let around = if lateral {
                scope
            } else {
                let around = self.scope(Some(scope));
                self.parsed.scopes[around].apart = true;
                around
            };
            let query = self.query(around, true);
            self.close(scope);
            source.from = From::Query(query);
        } else if self.is(b'(') {
            // Joined tables, or `only (t)`.
            self.at += 1;
            let first = self.sources(scope).len();
            self.depth += 1;
            if self.depth > MAX_DEPTH {
                self.confuse();
                self.at = self.tokens.len();
            } else {
                self.table(scope, joins);
                self.joins(scope, first);
            }
            self.depth -= 1;
            self.close(scope);
            if self.alias(scope, false).is_some() {
                // It hides the names inside.
                self.confuse();
            }
            return;
        } else {
            let first = self.at;
            let kind = PlaceKind::Relation { reads: true, joins };
            // `table(...)` and `rows from (...)` are no names, but read like functions.
            if self.is_word("rows") && self.next_word() == "from" {
                self.at += 2;
                self.skip_parentheses(scope);
            } else if self.dialect == Dialect::Oracle
                && self.is_symbol_at(self.at + 1, b'(')
                && matches!(self.word(), "table" | "json_table" | "xmltable")
            {
                self.at += 1;
                self.document_table(scope);
            } else if self.is_symbol_at(self.at + 1, b'(')
                && matches!(self.word(), "table" | "json_table" | "xmltable" | "values")
            {
                self.at += 1;
                self.skip_parentheses(scope);
            } else if self.dialect == Dialect::Postgres
                && CONSTANTS.contains(&self.word())
                && !matches!(self.word(), "null" | "true" | "false" | "default")
                && self.dialect.is_reserved(self.word())
            {
                // `current_date` and its friends are functions.
                self.at += 1;
            } else {
                let Some(path) = self.path(scope, kind) else {
                    self.sources(scope).push(source);
                    // Behind the cursor there may already be an alias.
                    if self.at > first {
                        self.alias(scope, false);
                    }
                    return;
                };
                if self.is(b'(') {
                    let mode = Mode {
                        arguments: true,
                        ..self.mode(scope, Clause::Arguments)
                    };
                    self.arguments(&path, &mode);
                    self.parsed.calls.push(Call { path });
                } else if self.accept(b'@') {
                    // On another server.
                    self.accept_name();
                    while self.accept(b'.') {
                        self.accept_name();
                    }
                } else {
                    self.parsed.relations.push((path.clone(), scope));
                    source.from = From::Relation(path);
                }
            }
            self.accept(b'*');
            if self.is_word("with") && self.next_word() == "ordinality" {
                self.at += 2;
            }
            if matches!(self.word(), "partition" | "subpartition" | "sample")
                && self.dialect != Dialect::Postgres
            {
                // The name of a partition, a value that is in it, or a number.
                let named = !self.is_word("sample") && self.next_word() != "for";
                self.at += 1;
                self.accept_words(&["block", "for"]);
                if named {
                    self.names(scope);
                } else {
                    self.table_values(scope);
                }
                if self.accept_word("seed") {
                    self.table_values(scope);
                }
            }
            if self.dialect == Dialect::Oracle && self.is_word("as") && self.next_word() == "of" {
                self.at += 2;
                self.accept_words(&["scn", "timestamp"]);
                let mode = self.beside_tables(scope);
                self.value(&mode);
            }
        }
        source.alias = self.alias(scope, false);
        if self.is(b'(') {
            if source.alias.is_some() && matches!(source.from, From::Relation(_) | From::Query(_)) {
                source.columns = self.names(scope);
            } else {
                // `as (a int, b text)`
                self.skip_parentheses(scope);
            }
        }
        self.table_options(scope);
        self.sources(scope).push(source);
    }

    /// For values in the description of a table, which can use only the tables before it.
    fn beside_tables(&self, scope: usize) -> Mode {
        Mode {
            visible: 0..self.parsed.scopes[scope].sources.len(),
            sure: false,
            rare: true,
            ..self.mode(scope, Clause::Other)
        }
    }

    /// `(1, 2)`
    fn table_values(&mut self, scope: usize) {
        if self.accept(b'(') {
            let mode = self.beside_tables(scope);
            self.values(&mode);
            self.close(scope);
        }
    }

    /// The arguments of `table`, `json_table` and `xmltable` in Oracle.
    fn document_table(&mut self, scope: usize) {
        let mode = self.beside_tables(scope);
        // For each open parenthesis, whether it holds definitions of columns.
        let mut defines = vec![false];
        self.at += 1;
        self.value(&mode);
        while let Some(token) = self.peek() {
            if token.is(b';') {
                return;
            }
            if self.is_word("passing") {
                self.at += 1;
                self.accept_words(&["by", "value", "ref"]);
                loop {
                    self.value(&mode);
                    if self.accept_word("as") {
                        self.accept_name();
                    }
                    if !self.accept(b',') {
                        break;
                    }
                }
                continue;
            }
            let columns = self.is_word("columns");
            let comma = token.is(b',') && defines.last().copied().unwrap_or(false);
            if token.is(b'(') {
                defines.push(false);
            } else if token.is(b')') {
                defines.pop();
            }
            if columns || comma || token.is(b'(') || token.is(b')') {
                self.at += 1;
            } else if !self.cursor(scope, PlaceKind::Value(Clause::Other)) {
                // Types and options, and whatever else.
                self.definition_word();
            }
            if defines.is_empty() {
                return;
            }
            if columns {
                if self.accept(b'(') {
                    defines.push(true);
                } else if let Some(last) = defines.last_mut() {
                    *last = true;
                }
            }
            if (columns || comma) && !self.is_word("nested") {
                self.accept_name();
            }
        }
    }

    /// Steps over a word of the definition of a column in `json_table`.
    fn definition_word(&mut self) {
        const KNOWN: [&str; 24] = [
            "number",
            "varchar2",
            "nvarchar2",
            "date",
            "timestamp",
            "clob",
            "blob",
            "json",
            "path",
            "format",
            "for",
            "ordinality",
            "exists",
            "nested",
            "with",
            "without",
            "wrapper",
            "array",
            "null",
            "error",
            "empty",
            "true",
            "false",
            "binary_double",
        ];
        if KNOWN.contains(&self.word()) {
            // Reads as something known.
            self.read[self.at] = true;
            self.at += 1;
        } else {
            self.skip();
        }
    }

    fn table_options(&mut self, scope: usize) {
        loop {
            match (self.word(), self.dialect) {
                ("tablesample", _) => {
                    self.at += 2;
                    self.skip_parentheses(scope);
                    if self.accept_word("repeatable") {
                        self.skip_parentheses(scope);
                    }
                }
                ("use" | "force" | "ignore", Dialect::Mysql) => {
                    self.accept_words(&[
                        "use", "force", "ignore", "index", "key", "for", "join", "order", "group",
                        "by",
                    ]);
                    self.skip_parentheses(scope);
                }
                ("indexed", Dialect::Sqlite) => {
                    self.at += 3;
                }
                ("not", Dialect::Sqlite) if self.next_word() == "indexed" => self.at += 2,
                ("versions", Dialect::Oracle) => {
                    self.at += 1;
                    self.accept_words(&["between", "scn", "timestamp"]);
                    if self.is_word("minvalue") || self.is_word("maxvalue") {
                        self.read[self.at] = true;
                        self.at += 1;
                        self.accept_word("and");
                    }
                    if self.is_word("minvalue") || self.is_word("maxvalue") {
                        self.read[self.at] = true;
                        self.at += 1;
                    } else {
                        let mode = self.beside_tables(scope);
                        self.value(&mode);
                    }
                }
                ("pivot" | "unpivot" | "match_recognize" | "model", Dialect::Oracle) => {
                    self.confuse();
                    self.at += 1;
                    while !self.is(b'(') && !self.is_end() {
                        self.skip();
                    }
                    self.skip_parentheses(scope);
                }
                _ => return,
            }
        }
    }

    /// `schema.table`. `None` when the cursor is in it or when there is no name.
    fn path(&mut self, scope: usize, kind: PlaceKind) -> Option<Vec<Name>> {
        let mut path = Vec::new();
        loop {
            if self.cursor_after(scope, 0..usize::MAX, path.clone(), kind.clone()) {
                return None;
            }
            let token = self.peek();
            let named = match token.map(|token| token.kind) {
                Some(Kind::Word) => !path.is_empty() || !self.is_no_relation(),
                Some(Kind::Quoted) => true,
                // SQLite and MySQL take these.
                Some(Kind::String) => self.dialect == Dialect::Sqlite,
                _ => false,
            };
            match token {
                Some(token) if named => path.push(self.name(token)),
                Some(token) if token.kind == Kind::Param => {
                    // The client fills it in.
                    self.confuse();
                    self.at += 1;
                    return None;
                }
                _ => {
                    self.missing("The name of a table");
                    return None;
                }
            }
            self.at += 1;
            if !self.accept(b'.') {
                return Some(path);
            }
        }
    }

    /// The word here can't be the name of a table.
    fn is_no_relation(&self) -> bool {
        let word = self.word();
        self.dialect.is_reserved(word)
            // Functions that PostgreSQL reserves.
            && !(self.is_symbol_at(self.at + 1, b'(') && self.dialect.only_computes(word))
            && !(self.dialect == Dialect::Mysql && word == "dual")
    }

    /// An alias, with or without `as`.
    fn alias(&mut self, scope: usize, of_column: bool) -> Option<Name> {
        let token = self.peek()?;
        if self.is_word("as") && !(self.next_word() == "of" && self.dialect == Dialect::Oracle) {
            self.at += 1;
            if self.cursor(scope, PlaceKind::Nothing) {
                return None;
            }
            let token = self.peek();
            let fits = token.is_some_and(|token| match token.kind {
                Kind::Word => {
                    of_column && self.dialect == Dialect::Postgres
                        || !self.dialect.is_reserved(self.word())
                }
                Kind::Quoted => true,
                Kind::String => of_column && self.dialect != Dialect::Postgres,
                _ => false,
            });
            if !fits {
                // `from f() as (a int)`
                if !self.is(b'(') {
                    self.missing("A name");
                }
                return None;
            }
            self.at += 1;
            return token.map(|token| self.name(token));
        }
        let fits = match token.kind {
            Kind::Quoted => true,
            Kind::Word => self.can_be_alias(of_column),
            Kind::String => of_column && matches!(self.dialect, Dialect::Mysql | Dialect::Sqlite),
            _ => false,
        };
        if !fits {
            return None;
        }
        self.at += 1;
        Some(self.name(token))
    }

    /// Whether the word here is an alias although no `as` says so.
    fn can_be_alias(&self, of_column: bool) -> bool {
        if of_column && self.is_label() {
            return true;
        }
        let word = self.word();
        if self.begins_statement() || self.dialect.is_reserved(word) {
            return false;
        }
        match self.dialect {
            Dialect::Postgres => {
                // Columns can't have these without `as`.
                const NOT_BARE: [&str; 14] = [
                    "char",
                    "character",
                    "precision",
                    "day",
                    "filter",
                    "hour",
                    "minute",
                    "month",
                    "over",
                    "second",
                    "varying",
                    "within",
                    "without",
                    "year",
                ];
                word != "set" && (!of_column || !NOT_BARE.contains(&word))
            }
            Dialect::Oracle => {
                const FOLLOWING: [&str; 28] = [
                    "join",
                    "inner",
                    "left",
                    "right",
                    "full",
                    "cross",
                    "natural",
                    "outer",
                    "using",
                    "when",
                    "offset",
                    "fetch",
                    "limit",
                    "returning",
                    "log",
                    "model",
                    "pivot",
                    "unpivot",
                    "sample",
                    "partition",
                    "subpartition",
                    "window",
                    "apply",
                    "versions",
                    "except",
                    "match_recognize",
                    "bulk",
                    "return",
                ];
                !FOLLOWING.contains(&word)
            }
            Dialect::Mysql => !matches!(word, "offset" | "returning" | "value"),
            Dialect::Sqlite => !matches!(word, "do"),
        }
    }

    /// Whether the word here is the name of an output, although it means something else in other
    /// places: `select x like from t`. PostgreSQL takes nearly all keywords there.
    fn is_label(&self) -> bool {
        const NEEDS_AS: [&str; 39] = [
            "array",
            "as",
            "char",
            "character",
            "create",
            "day",
            "except",
            "fetch",
            "filter",
            "for",
            "from",
            "grant",
            "group",
            "having",
            "hour",
            "intersect",
            "into",
            "isnull",
            "limit",
            "minute",
            "month",
            "notnull",
            "offset",
            "on",
            "order",
            "over",
            "overlaps",
            "precision",
            "returning",
            "second",
            "to",
            "union",
            "varying",
            "where",
            "window",
            "with",
            "within",
            "without",
            "year",
        ];
        let next = self.at + 1;
        let ends = self
            .tokens
            .get(next)
            .is_none_or(|token| matches!(token.kind, Kind::Symbol(b',' | b')' | b';')))
            || matches!(
                self.word_at(next),
                "from"
                    | "into"
                    | "where"
                    | "group"
                    | "having"
                    | "order"
                    | "limit"
                    | "offset"
                    | "fetch"
                    | "for"
                    | "union"
                    | "intersect"
                    | "except"
                    | "window"
            );
        let word = self.word();
        self.dialect == Dialect::Postgres && !word.is_empty() && ends && !NEEDS_AS.contains(&word)
    }

    /// `(a, b)`, if it is here.
    fn names(&mut self, scope: usize) -> Vec<Name> {
        let mut names = Vec::new();
        if !self.accept(b'(') {
            return names;
        }
        loop {
            self.cursor(scope, PlaceKind::Nothing);
            if let Some(token) = self.peek()
                && matches!(token.kind, Kind::Word | Kind::Quoted)
            {
                names.push(self.name(token));
                self.at += 1;
            }
            // A type behind the name.
            if !self.is(b',') && !self.is(b')') {
                self.confuse();
                while !self.is(b',') && !self.is_end() {
                    if self.is(b'(') {
                        self.skip_parentheses(scope);
                    } else {
                        self.at += 1;
                    }
                }
            }
            if !self.accept(b',') {
                break;
            }
        }
        self.close(scope);
        names
    }

    // Expressions

    fn mode(&self, scope: usize, clause: Clause) -> Mode {
        Mode {
            scope,
            clause,
            visible: 0..usize::MAX,
            arguments: false,
            sure: true,
            case: false,
            from: false,
            outputs: OutputNames::No,
            label: false,
            rare: clause == Clause::Limit,
        }
    }

    /// Several values with commas between them. Returns how many.
    fn values(&mut self, mode: &Mode) -> usize {
        let mut count = 1;
        loop {
            self.value(mode);
            if !self.accept(b',') {
                return count;
            }
            count += 1;
        }
    }

    /// Expects a closing parenthesis.
    fn close(&mut self, scope: usize) {
        while !self.is(b')') {
            let clause = matches!(
                self.word(),
                "from" | "where" | "group" | "having" | "order" | "union" | "limit"
            );
            if self.is_end() || self.begins_statement() || clause {
                // Whoever counts the parentheses reports it.
                return;
            }
            self.stuck(scope);
            self.anything(scope);
        }
        self.at += 1;
    }

    /// Reads one expression, up to a word or symbol that can't belong to it.
    fn value(&mut self, mode: &Mode) -> Value {
        self.depth += 1;
        let value = if self.depth > MAX_DEPTH {
            self.confuse();
            self.at = self.tokens.len();
            Value::default()
        } else {
            self.operands(mode)
        };
        self.depth -= 1;
        value
    }

    fn operands(&mut self, mode: &Mode) -> Value {
        let begin = self.at;
        let mut value = Value::default();
        // Whether an operand has to come next.
        let mut open = true;
        let mut operands = 0;
        let mut interval = false;
        while let Some(token) = self.peek() {
            if token.is(b',') || token.is(b')') || token.is(b']') || token.is(b';') {
                break;
            }
            let word = self.word().to_owned();
            let word = word.as_str();
            if open {
                match token.kind {
                    Kind::Word if self.ends_value(mode, true) => break,
                    Kind::Word | Kind::Quoted | Kind::Cursor => {
                        match self.operand(mode, word, &mut interval) {
                            Operand::Column(column) => value.column = column,
                            Operand::Star(name) => value.star = Some(name),
                            Operand::Other => {}
                            Operand::Prefix => {
                                operands += 1;
                                continue;
                            }
                        }
                        open = false;
                        operands += 1;
                    }
                    Kind::Number | Kind::String | Kind::Param => {
                        self.at += 1;
                        open = false;
                        operands += 1;
                    }
                    Kind::Symbol(b'(') => {
                        value.column = self.parentheses(mode);
                        open = false;
                        operands += 1;
                    }
                    Kind::Symbol(b'*') if !self.follows_operator() => {
                        self.at += 1;
                        value.star = Some(None);
                        open = false;
                        operands += 1;
                    }
                    Kind::Symbol(b'?') if !self.follows_operator() => {
                        self.at += 1;
                        open = false;
                        operands += 1;
                    }
                    // Inside of `array[[1], [2]]`.
                    Kind::Symbol(b'[') => {
                        self.at += 1;
                        if !self.is(b']') {
                            self.values(mode);
                        }
                        if !self.accept(b']') {
                            self.confuse();
                            break;
                        }
                        open = false;
                        operands += 1;
                    }
                    // `[1:2]`
                    Kind::Symbol(_) => {
                        self.at += 1;
                        operands += 1;
                    }
                    _ => {
                        self.confuse();
                        self.at += 1;
                    }
                }
                continue;
            }
            // Behind an operand.
            match token.kind {
                Kind::Cursor => {
                    self.cursor_after(
                        mode.scope,
                        mode.visible.clone(),
                        Vec::new(),
                        PlaceKind::AfterValue(mode.clause),
                    );
                }
                Kind::Symbol(b':') if self.is_symbol_at(self.at + 1, b':') => {
                    self.at += 2;
                    self.type_name(mode.scope);
                }
                Kind::Symbol(b'.') => {
                    // `(x).y`
                    self.at += 1;
                    if !self.cursor(mode.scope, PlaceKind::Nothing)
                        && let Some(token) = self.peek().filter(|_| !self.is_end())
                    {
                        self.name(token);
                        self.at += 1;
                    }
                }
                Kind::Symbol(b'[') => {
                    self.at += 1;
                    if !self.is(b']') {
                        self.values(&Mode {
                            arguments: true,
                            ..mode.clone()
                        });
                    }
                    if !self.accept(b']') {
                        self.confuse();
                        break;
                    }
                }
                // `a = b (+)`
                Kind::Symbol(b'(')
                    if self.is_symbol_at(self.at + 1, b'+')
                        && self.is_symbol_at(self.at + 2, b')') =>
                {
                    self.at += 3;
                }
                Kind::Symbol(b'(') => {
                    if !mode.arguments {
                        break;
                    }
                    self.confuse();
                    self.parentheses(mode);
                }
                Kind::Symbol(_) => {
                    self.at += 1;
                    open = true;
                }
                Kind::Word => {
                    if self.ends_value(mode, false) || (mode.label && self.is_label()) {
                        break;
                    }
                    match word {
                        "is" => {
                            self.at += 1;
                            open = self.is_test(mode.scope);
                        }
                        "isnull" | "notnull" => self.at += 1,
                        "not" if self.next_word() == "null" => self.at += 2,
                        "operator" if self.is_symbol_at(self.at + 1, b'(') => {
                            self.at += 1;
                            self.skip_parentheses(mode.scope);
                            open = true;
                        }
                        "against" if self.is_symbol_at(self.at + 1, b'(') => {
                            self.at += 1;
                            self.skip_parentheses(mode.scope);
                        }
                        "collate" => {
                            self.at += 1;
                            while self.is_name() || self.is(b'.') || self.is_word("binary") {
                                self.accept_name();
                                self.accept(b'.');
                                self.accept_word("binary");
                            }
                        }
                        "over" => {
                            self.at += 1;
                            if self.is(b'(') {
                                self.window(mode);
                            } else {
                                self.accept_name();
                            }
                        }
                        "filter" if self.is_symbol_at(self.at + 1, b'(') => {
                            self.at += 2;
                            self.cursor(mode.scope, PlaceKind::Words(&["where"]));
                            self.accept_word("where");
                            let inner = Mode {
                                arguments: false,
                                ..mode.clone()
                            };
                            self.value(&inner);
                            self.close(mode.scope);
                        }
                        "within" if self.next_word() == "group" => {
                            self.at += 2;
                            if self.is(b'(') {
                                self.window(mode);
                            }
                        }
                        "keep" if self.is_symbol_at(self.at + 1, b'(') => {
                            self.at += 1;
                            self.window(mode);
                        }
                        "ignore" | "respect" if self.next_word() == "nulls" => self.at += 2,
                        "from" if matches!(self.next_word(), "first" | "last") => self.at += 2,
                        _ if interval && UNITS.contains(&word) => self.at += 1,
                        "at" if self.next_word() == "local" => self.at += 2,
                        "order" if mode.arguments && self.next_word() == "by" => {
                            self.at += 2;
                            let inner = Mode {
                                clause: Clause::InnerOrder,
                                ..mode.clone()
                            };
                            self.order_by(&inner);
                        }
                        "asc" | "desc" if mode.arguments => {
                            self.at += 1;
                            self.accept_words(&["nulls", "first", "last"]);
                        }
                        _ if OPERATORS.contains(&word) => {
                            self.at += 1;
                            if word == "not" && OPERATORS.contains(&self.word()) {
                                self.at += 1;
                            }
                            if word == "at" && self.is_cursor() {
                                self.cursor(mode.scope, PlaceKind::Words(&["time zone"]));
                                open = false;
                                continue;
                            }
                            if matches!(self.word(), "symmetric" | "asymmetric") {
                                self.at += 1;
                            }
                            open = true;
                            // `a in t` in SQLite.
                            if self.dialect == Dialect::Sqlite
                                && self.word_at(self.at - 1) == "in"
                                && self.is_name()
                            {
                                self.table_of_values(mode.scope);
                                open = false;
                            }
                        }
                        // Many functions have words of their own between the arguments.
                        _ if mode.arguments => {
                            self.at += 1;
                            if matches!(word, "as" | "returning" | "using") {
                                self.type_or_name(mode.scope);
                            } else {
                                if !self.dialect.is_keyword(word) {
                                    self.confuse();
                                }
                                open = true;
                            }
                        }
                        _ => break,
                    }
                }
                // Two strings next to each other are one in MySQL.
                Kind::String if self.dialect == Dialect::Mysql => self.at += 1,
                _ if mode.arguments => {
                    self.confuse();
                    self.at += 1;
                }
                _ => break,
            }
        }
        if open && (operands > 0 || self.wants_operand()) {
            self.missing_operand(mode);
        }
        self.only_column(begin, value)
    }

    /// The name of a table where otherwise a list stands.
    fn table_of_values(&mut self, scope: usize) {
        let kind = PlaceKind::Relation {
            reads: true,
            joins: false,
        };
        if let Some(path) = self.path(scope, kind) {
            self.parsed.relations.push((path, scope));
        }
        if self.is(b'(') {
            self.confuse();
            self.skip_parentheses(scope);
        }
    }

    /// Forgets the column or star when there is more in the expression.
    fn only_column(&mut self, begin: usize, mut value: Value) -> Value {
        if let Some(column) = value.column {
            let path = &self.parsed.columns[column].path;
            // PostgreSQL forgets the parentheses.
            let open = (begin..self.at)
                .take_while(|&at| self.is_symbol_at(at, b'('))
                .count();
            // SQLite looks past this too.
            let collate = self.at >= begin + 2
                && self.dialect == Dialect::Sqlite
                && self.word_at(self.at - 2) == "collate";
            let end = self.at - if collate { 2 } else { 0 };
            let alone = path.first().is_some_and(|first| {
                self.tokens[begin + open].start == first.at.start
                    && end == begin + 2 * open + 2 * path.len() - 1
            });
            if alone {
                self.parsed.columns[column].alone = true;
            }
            if !alone || collate || (open > 0 && self.dialect != Dialect::Postgres) {
                value.column = None;
            }
        }
        value
    }

    /// Whether the token before is an operator, so that `*` or `?` is a part of it.
    fn follows_operator(&self) -> bool {
        self.at > 0
            && matches!(self.tokens[self.at - 1].kind, Kind::Symbol(symbol)
                if b"+-/<>=~!@#%^&|?".contains(&symbol))
            && self.tokens[self.at - 1].end == self.tokens[self.at].start
    }

    /// Whether something has to come after the token before, whatever the database.
    fn wants_operand(&self) -> bool {
        let Some(before) = self.at.checked_sub(1) else {
            return false;
        };
        self.is_symbol_at(before, b',')
            || self.is_symbol_at(before, b'=')
            || matches!(
                self.word_at(before),
                "where"
                    | "and"
                    | "or"
                    | "not"
                    | "on"
                    | "having"
                    | "by"
                    | "when"
                    | "then"
                    | "else"
                    | "like"
                    | "between"
            )
    }

    fn missing_operand(&mut self, mode: &Mode) {
        // `[1:]`
        if self.is(b']') && self.at > 0 && self.is_symbol_at(self.at - 1, b':') {
            return;
        }
        if !self.wants_operand() {
            // `a +)`, or a word that nobody knows here.
            if !self.is_end() || self.at == 0 {
                self.confuse();
            }
            return;
        }
        // Constraints and options can say `on null`, `not found` and the like.
        if mode.arguments && !self.is_symbol_at(self.at - 1, b',') {
            self.confuse();
            return;
        }
        self.missing("An expression");
    }

    /// Whether the word here ends the expression. `open` when an operand is expected.
    fn ends_value(&self, mode: &Mode, open: bool) -> bool {
        let word = self.word();
        if mode.case && matches!(word, "when" | "then" | "else" | "end") {
            return true;
        }
        if self.begins_statement() {
            // Or a column: PostgreSQL doesn't reserve the word.
            let column =
                open && mode.label && word == "delete" && self.dialect == Dialect::Postgres;
            return !column;
        }
        // `left(a, 1)` and `values(a)`
        if open && self.is_symbol_at(self.at + 1, b'(') && self.dialect.only_computes(word) {
            return false;
        }
        if mode.arguments {
            // Without a closing parenthesis, the arguments end where the query goes on.
            return match word {
                "select" | "where" | "having" | "union" | "intersect" | "except" => {
                    self.dialect.is_reserved(word)
                }
                "from" => !mode.from && !matches!(self.next_word(), "first" | "last"),
                _ => false,
            };
        }
        if open {
            return ENDS.contains(&word) && self.dialect.is_reserved(word)
                || JOINS.contains(&word) && self.dialect.is_reserved(word)
                || matches!(word, "from" | "where" | "group" | "order" | "having")
                    && self.dialect.is_reserved(word);
        }
        ENDS.contains(&word)
            || JOINS.contains(&word)
            || matches!(
                word,
                "asc" | "desc" | "nulls" | "when" | "do" | "log" | "lock" | "delete"
            )
            || matches!(
                (word, self.next_word()),
                ("start", "with") | ("connect", "by")
            )
    }

    /// Behind `is`. True when an operand has to follow.
    fn is_test(&mut self, scope: usize) -> bool {
        const AFTER_IS: PlaceKind = PlaceKind::Words(&[
            "null",
            "not null",
            "true",
            "false",
            "distinct from",
            "not distinct from",
        ]);
        const AFTER_NOT: PlaceKind = PlaceKind::Words(&["null", "true", "false", "distinct from"]);
        if self.cursor(scope, AFTER_IS) {
            return false;
        }
        if self.accept_word("not") && self.cursor(scope, AFTER_NOT) {
            return false;
        }
        if self.accept_word("distinct") {
            self.cursor(scope, PlaceKind::Words(&["from"]));
            self.accept_word("from");
            return true;
        }
        const TESTS: [&str; 27] = [
            "null",
            "true",
            "false",
            "unknown",
            "document",
            "normalized",
            "nfc",
            "nfd",
            "nfkc",
            "nfkd",
            "json",
            "value",
            "array",
            "object",
            "scalar",
            "with",
            "without",
            "unique",
            "keys",
            "strict",
            "lax",
            "nan",
            "infinite",
            "empty",
            "a",
            "set",
            "present",
        ];
        if self.is_word("of") {
            self.at += 1;
            self.accept_word("type");
            self.skip_parentheses(0);
            return false;
        }
        let before = self.at;
        if self.word() != "a" || self.next_word() == "set" {
            self.accept_words(&TESTS);
        }
        self.at == before
    }

    /// Returns the column if there is nothing else inside.
    fn parentheses(&mut self, mode: &Mode) -> Option<usize> {
        if self.encloses_query() {
            self.at += 1;
            self.query(mode.scope, true);
            self.close(mode.scope);
            return None;
        }
        let mut column = None;
        self.at += 1;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.confuse();
            self.at = self.tokens.len();
        } else if !self.is(b')') {
            let inner = Mode {
                case: false,
                label: false,
                ..mode.clone()
            };
            column = self.value(&inner).column;
            if self.accept(b',') {
                self.values(&inner);
                column = None;
            }
        }
        self.depth -= 1;
        self.close(mode.scope);
        column
    }

    /// The contents of `over (...)` and `within group (...)`.
    fn window(&mut self, mode: &Mode) {
        self.at += 1;
        let inner = Mode {
            arguments: true,
            case: false,
            label: false,
            // Here only the tables count.
            outputs: OutputNames::No,
            clause: Clause::Other,
            ..mode.clone()
        };
        // The name of another window.
        if matches!(self.next_word(), "first" | "last") && self.accept_word("dense_rank") {
            self.at += 1;
        } else if !matches!(self.word(), "partition" | "rows" | "range" | "groups") {
            self.accept_name();
        }
        loop {
            self.cursor(
                mode.scope,
                PlaceKind::Words(&["partition by", "order by", "rows", "range"]),
            );
            match self.word() {
                "partition" => {
                    self.at += 1;
                    self.accept_word("by");
                    let mode = Mode {
                        arguments: false,
                        clause: Clause::Partition,
                        ..inner.clone()
                    };
                    self.values(&mode);
                }
                "order" => {
                    self.at += 1;
                    self.accept_word("by");
                    let mode = Mode {
                        arguments: false,
                        clause: Clause::InnerOrder,
                        ..inner.clone()
                    };
                    self.order_by(&mode);
                }
                "rows" | "range" | "groups" => {
                    self.at += 1;
                    let mode = Mode {
                        arguments: false,
                        sure: false,
                        ..inner.clone()
                    };
                    self.frame(&mode);
                }
                _ if self.is_end() => break,
                _ => {
                    while !self.is_end() {
                        self.anything(mode.scope);
                    }
                }
            }
        }
        self.close(mode.scope);
    }

    /// `between 1 preceding and current row exclude ties`
    fn frame(&mut self, mode: &Mode) {
        self.cursor(
            mode.scope,
            PlaceKind::Words(&["between", "unbounded preceding", "current row"]),
        );
        let both = self.accept_word("between");
        self.bound(mode);
        if both {
            self.cursor(mode.scope, PlaceKind::Words(&["and"]));
            self.accept_word("and");
            self.bound(mode);
        }
        self.cursor(mode.scope, PlaceKind::Words(&["exclude"]));
        if self.accept_word("exclude") {
            self.accept_words(&["current", "row", "group", "ties", "no", "others"]);
        }
    }

    fn bound(&mut self, mode: &Mode) {
        const DIRECTIONS: [&str; 2] = ["preceding", "following"];
        const BOUNDS: PlaceKind =
            PlaceKind::Words(&["unbounded preceding", "current row", "unbounded following"]);
        if self.cursor(mode.scope, BOUNDS) {
            return;
        }
        if matches!(
            (self.word(), self.next_word()),
            ("current", "row") | ("unbounded", "preceding" | "following")
        ) {
            self.at += 2;
        } else {
            self.value(mode);
            self.cursor(mode.scope, PlaceKind::Words(&DIRECTIONS));
            if DIRECTIONS.contains(&self.word()) {
                self.at += 1;
            }
        }
    }

    fn operand(&mut self, mode: &Mode, word: &str, interval: &mut bool) -> Operand {
        let called = self.is_symbol_at(self.at + 1, b'(');
        let dotted = self.is_symbol_at(self.at + 1, b'.');
        let string = self
            .tokens
            .get(self.at + 1)
            .is_some_and(|token| token.kind == Kind::String);
        match word {
            "" => {}
            "case" if !dotted => {
                self.case(mode);
                return Operand::Other;
            }
            "not" | "distinct" | "all" | "any" | "some" | "exists" | "prior"
            | "connect_by_root" | "binary" | "variadic" | "unique"
                if !dotted && !string =>
            {
                self.at += 1;
                return Operand::Prefix;
            }
            "row" if called => {
                self.at += 1;
                return Operand::Prefix;
            }
            "both" | "leading" | "trailing" if mode.from => {
                self.at += 1;
                return if self.is_word("from") {
                    Operand::Other
                } else {
                    Operand::Prefix
                };
            }
            "interval"
                if !dotted
                    && self.tokens.get(self.at + 1).is_some_and(
                        |next| !matches!(next.kind, Kind::Symbol(symbol) if symbol != b'('),
                    )
                    && !self.dialect.is_reserved(self.next_word()) =>
            {
                *interval = true;
                if string {
                    self.at += 2;
                    return Operand::Other;
                }
                if !called || self.dialect == Dialect::Mysql {
                    self.at += 1;
                    return Operand::Prefix;
                }
                // `interval(3) '1 day'`
                self.at += 1;
                self.skip_parentheses(mode.scope);
                return Operand::Prefix;
            }
            "array" | "multiset" | "cursor" | "table" if called => {
                self.at += 1;
                self.arguments(&[], mode);
                return Operand::Other;
            }
            "array" if self.is_symbol_at(self.at + 1, b'[') => {
                self.at += 1;
                return Operand::Other;
            }
            "timestamp" | "time" if matches!(self.next_word(), "with" | "without") => {
                self.at += 1;
                self.accept_words(&["with", "without", "time", "zone"]);
                return Operand::Prefix;
            }
            "double" | "character" if matches!(self.next_word(), "precision" | "varying") => {
                self.at += 2;
                return Operand::Prefix;
            }
            "next" if self.next_word() == "value" => {
                self.confuse();
                self.at += 3;
                return Operand::Prefix;
            }
            // `date '2020-01-01'`, `_utf8'a'`
            _ if string && !dotted => {
                self.at += 2;
                return Operand::Other;
            }
            _ if CONSTANTS.contains(&word) && !dotted => {
                self.at += 1;
                // `current_timestamp(3)`
                self.skip_parentheses(mode.scope);
                return Operand::Other;
            }
            _ => {}
        }
        self.chain(mode)
    }

    /// `a`, `t.a`, `t.*`, `f(...)`
    fn chain(&mut self, mode: &Mode) -> Operand {
        let first = self.at;
        let mut path: Vec<Name> = Vec::new();
        loop {
            if self.is_cursor() {
                self.cursor_after(
                    mode.scope,
                    mode.visible.clone(),
                    path,
                    PlaceKind::Value(mode.clause),
                );
                // `f|(a)`
                if self.is(b'(') {
                    self.parentheses(&Mode {
                        arguments: true,
                        ..mode.clone()
                    });
                }
                return Operand::Other;
            }
            let Some(token) = self.peek() else { break };
            if !path.is_empty() && self.accept(b'*') {
                return Operand::Star(path.pop());
            }
            let fits = match token.kind {
                Kind::Quoted => true,
                Kind::Word if path.is_empty() => {
                    let word = self.word();
                    !self.dialect.is_reserved(word)
                        || self.is_symbol_at(self.at + 1, b'(')
                            && (self.dialect.only_computes(word) || mode.arguments)
                }
                // The next clause, when the name is still to be written.
                Kind::Word => {
                    !self.dialect.is_reserved(self.word())
                        || self.tokens[self.at - 1].end == token.start
                }
                _ => false,
            };
            if !fits {
                if path.is_empty() {
                    // A keyword that has no meaning here, as far as anybody knows.
                    self.confuse();
                    self.at += 1;
                } else if self.is_end() || self.is(b',') {
                    self.missing("The name of a column");
                } else {
                    self.confuse();
                }
                return Operand::Other;
            }
            path.push(self.name(token));
            self.at += 1;
            if !self.accept(b'.') {
                break;
            }
        }
        if self.is(b'(') {
            self.arguments(&path, mode);
            self.parsed.calls.push(Call { path });
            return Operand::Other;
        }
        // `name => value`
        let named_argument = mode.arguments
            && path.len() == 1
            && ((self.is(b'=') && self.is_symbol_at(self.at + 1, b'>'))
                || (self.is(b':') && self.is_symbol_at(self.at + 1, b'=')));
        if named_argument {
            return Operand::Other;
        }
        let word = self.word_at(first);
        let special = self.dialect.is_special(word)
            || (mode.arguments || mode.clause == Clause::Limit) && self.dialect.is_keyword(word);
        self.parsed.columns.push(ColumnRef {
            sure: mode.sure && !(special && path.len() == 1),
            path,
            scope: mode.scope,
            visible: mode.visible.clone(),
            outputs: mode.outputs,
            alone: false,
            rare: mode.rare,
        });
        Operand::Column(Some(self.parsed.columns.len() - 1))
    }

    /// Behind the name of a function.
    fn arguments(&mut self, path: &[Name], mode: &Mode) {
        self.at += 1;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.confuse();
            self.at = self.tokens.len();
            self.depth -= 1;
            return;
        }
        let function = match path {
            [name] => name.key.to_ascii_lowercase(),
            _ => String::new(),
        };
        // `extract(year from a)`, `timestampdiff(day, a, b)`
        if matches!(
            function.as_str(),
            "extract" | "timestampdiff" | "timestampadd" | "get_format"
        ) && !self.is_cursor()
            && !self.is_end()
        {
            self.at += 1;
            self.accept(b',');
            self.accept_word("from");
        }
        // These have a grammar of their own.
        let strange = function.starts_with("xml") || function.starts_with("json_");
        let inner = Mode {
            arguments: true,
            clause: Clause::Arguments,
            sure: mode.sure && !strange,
            case: false,
            label: false,
            from: matches!(
                function.as_str(),
                "extract" | "trim" | "substring" | "substr" | "overlay" | "position" | "mid"
            ),
            ..mode.clone()
        };
        if self.begins_query(self.at) && !self.is(b'(') {
            // `array(select ...)`, `exists(select ...)`
            self.query(mode.scope, true);
        } else if !self.is(b')') {
            self.value(&inner);
            while self.accept(b',') {
                if function == "convert" && self.dialect == Dialect::Mysql {
                    self.type_or_name(mode.scope);
                } else {
                    self.value(&inner);
                }
            }
        }
        self.depth -= 1;
        self.close(mode.scope);
    }

    fn case(&mut self, mode: &Mode) {
        self.at += 1;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.confuse();
            self.at = self.tokens.len();
            self.depth -= 1;
            return;
        }
        let inner = Mode {
            case: true,
            label: false,
            ..mode.clone()
        };
        if !self.is_word("when") {
            self.value(&inner);
        }
        while matches!(self.word(), "when" | "then" | "else") {
            self.at += 1;
            self.value(&inner);
        }
        self.depth -= 1;
        self.cursor(
            mode.scope,
            PlaceKind::Words(&["when", "then", "else", "end"]),
        );
        let over = self.is_end() || matches!(self.word(), "from" | "where" | "group" | "order");
        if !self.accept_word("end") && over {
            self.missing("The `end` of a `case`");
        }
    }

    /// Behind `::`.
    fn type_name(&mut self, scope: usize) {
        if self.cursor(scope, PlaceKind::Type) {
            return;
        }
        if !self
            .peek()
            .is_some_and(|token| matches!(token.kind, Kind::Word | Kind::Quoted))
        {
            self.confuse();
            return;
        }
        self.at += 1;
        while self.accept(b'.') {
            if self.cursor(scope, PlaceKind::Type) {
                return;
            }
            self.at += 1;
        }
        loop {
            match self.word() {
                "precision" | "varying" | "unsigned" | "signed" => self.at += 1,
                "with" | "without" if self.next_word() == "time" => self.at += 3,
                "year" | "month" | "day" | "hour" | "minute" | "second"
                    if self.word_at(self.at - 1) == "interval" =>
                {
                    self.at += 1;
                    if self.accept_word("to") {
                        self.at += 1;
                    }
                }
                "array" => self.at += 1,
                _ if self.is(b'(') => self.skip_parentheses(scope),
                _ if self.is(b'[') => {
                    while !self.is_end() && !self.accept(b']') {
                        self.at += 1;
                    }
                }
                _ => return,
            }
        }
    }

    /// Behind `as` among arguments: a type in `cast`, a name in others.
    fn type_or_name(&mut self, scope: usize) {
        self.accept_name();
        while self.accept(b'.') {
            self.accept_name();
        }
        while !self.is(b',') && !self.is_end() {
            if self.is(b'(') {
                self.skip_parentheses(scope);
            } else if !self.cursor(scope, PlaceKind::Type) {
                self.at += 1;
            }
        }
    }

    // What nobody expected

    /// Called at a token that doesn't fit. Decides whether that is certainly a mistake.
    fn stuck(&mut self, scope: usize) {
        if self.is_cursor() {
            self.cursor(scope, PlaceKind::AfterRelation);
            return;
        }
        let Some(token) = self.peek() else { return };
        let word = self.word();
        let ordinary = match token.kind {
            Kind::Word => !self.dialect.is_keyword(word),
            Kind::Quoted => true,
            _ => false,
        };
        if !ordinary || self.is_symbol_at(self.at + 1, b'(') {
            self.confuse();
            return;
        }
        // Often the word before was meant to be a keyword and became an alias.
        for at in [Some(self.at), self.at.checked_sub(1)]
            .into_iter()
            .flatten()
        {
            let word = self.word_at(at);
            if !word.is_empty()
                && !self.dialect.is_keyword(word)
                && self.word_at(at.wrapping_sub(1)) != "as"
                && let Some(meant) = closest(word, CLAUSES.into_iter())
            {
                let token = self.tokens[at];
                let message = format!("`{word}` doesn't fit here. Did you mean `{meant}`?");
                self.problem(token.start..token.end, message);
                return;
            }
        }
        if self.dialect == Dialect::Oracle {
            // Its keywords are too many to know them all.
            self.confuse();
            return;
        }
        let text = &self.text[token.start..token.end];
        self.problem(token.start..token.end, format!("`{text}` doesn't fit here"));
    }

    /// Goes on to where the next clause begins.
    fn recover(&mut self, scope: usize) {
        while !self.is_end() && !self.begins_statement() {
            let word = self.word();
            if self.dialect.is_reserved(word)
                && (ENDS.contains(&word) || JOINS.contains(&word))
                && !matches!(
                    word,
                    "on" | "as" | "with" | "for" | "using" | "set" | "into"
                )
                && !JOINS.contains(&word)
            {
                return;
            }
            if JOINS.contains(&word) && word != "left" && word != "right" {
                let first = self.sources(scope).len();
                self.joins(scope, first.saturating_sub(1));
                continue;
            }
            self.anything(scope);
        }
    }

    /// Steps over one token, or over everything in parentheses. Notices the cursor.
    fn anything(&mut self, scope: usize) {
        if self.is(b'(') {
            let mode = Mode {
                arguments: true,
                sure: false,
                ..self.mode(scope, Clause::Other)
            };
            self.parentheses(&mode);
        } else if !self.cursor(scope, PlaceKind::Value(Clause::Other)) {
            self.skip();
        }
    }
}

enum Operand {
    Column(Option<usize>),
    Star(Option<Name>),
    Other,
    /// A word in front of the operand.
    Prefix,
}

const UNKNOWN: Source = Source {
    from: From::Unknown,
    alias: None,
    columns: Vec::new(),
};

/// Where a mark or hover text belongs.
pub(crate) fn span(path: &[Name]) -> Range<usize> {
    match (path.first(), path.last()) {
        (Some(first), Some(last)) => first.at.start..last.at.end,
        _ => 0..0,
    }
}

/// The name in quotes, without them.
pub(crate) fn unquote(text: &str) -> String {
    if let Some(name) = text.strip_prefix("U&").or(text.strip_prefix("u&")) {
        return unescape(&unquote(name));
    }
    let Some(open) = text.chars().next() else {
        return String::new();
    };
    let close = if open == '[' { ']' } else { open };
    let inner = &text[open.len_utf8()..];
    let inner = inner.strip_suffix(close).unwrap_or(inner);
    let doubled = format!("{close}{close}");
    inner.replace(&doubled, &close.to_string())
}

/// Puts letters in the place of `\0061` and `\+000061`.
fn unescape(text: &str) -> String {
    let mut parts = text.split('\\');
    let mut result = parts.next().unwrap_or_default().to_owned();
    while let Some(part) = parts.next() {
        let (skip, digits) = match part.strip_prefix('+') {
            Some(_) => (1, 6),
            None => (0, 4),
        };
        let letter = part
            .get(skip..skip + digits)
            .and_then(|code| u32::from_str_radix(code, 16).ok())
            .and_then(char::from_u32);
        match letter {
            Some(letter) => {
                result.push(letter);
                result.push_str(&part[skip + digits..]);
            }
            // Two backslashes are one.
            None => {
                result.push('\\');
                if part.is_empty() {
                    result.push_str(parts.next().unwrap_or_default());
                }
                result.push_str(part);
            }
        }
    }
    result
}

/// The candidate that is only a typing mistake away.
pub(crate) fn closest<'a>(
    word: &str,
    candidates: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    let limit = match word.chars().count() {
        0..=2 => return None,
        3..=5 => 1,
        _ => 2,
    };
    candidates
        .filter(|candidate| *candidate != word)
        .filter(|candidate| candidate.len().abs_diff(word.len()) <= limit)
        .map(|candidate| (distance(word, candidate), candidate))
        .filter(|(distance, _)| *distance <= limit)
        .min()
        .map(|(_, candidate)| candidate)
}

/// How many letters have to be added, removed, replaced or swapped with their neighbor.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().flat_map(char::to_lowercase).collect();
    let b: Vec<char> = b.chars().flat_map(char::to_lowercase).collect();
    let mut rows = vec![(0..=b.len()).collect::<Vec<_>>()];
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() {
            let replaced = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut best = replaced.min(rows[i - 1][j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            row.push(best);
        }
        rows.push(row);
    }
    rows[a.len()][b.len()]
}

/// The tokens around a cursor. The word at the cursor becomes one token of its own kind.
pub(crate) struct Around {
    pub tokens: Vec<Token>,
    /// What is typed so far of the word at the cursor.
    pub typed: Range<usize>,
    /// The user has begun with a quote.
    pub quoted: bool,
}

/// `None` when the cursor is where nothing can be completed: in a comment, a string or a number.
/// In the body of a function, it finds the statement around the cursor.
pub(crate) fn around(text: &str, cursor: usize, dialect: Dialect) -> Option<Around> {
    let before = &text[..cursor];
    let (mut begin, mut end) = (0, text.len());
    let mut tokens: Vec<Token>;
    loop {
        let mut lexer = Lexer::new(before, begin, dialect);
        tokens = Vec::new();
        let mut body = None;
        while let Some(token) = lexer.next() {
            let written = &before[token.start..token.end];
            let is_open = token.end == cursor && !token.closed;
            if is_open && token.kind == Kind::String && written.starts_with('$') {
                // `$$ ... $$` holds the body of a function, which is SQL again.
                let tag = written[1..].find('$')? + 2;
                body = Some((token.start + tag, &written[..tag]));
                break;
            }
            let inside = match token.kind {
                Kind::LineComment | Kind::Number | Kind::Param => token.end == cursor,
                Kind::BlockComment | Kind::Executable | Kind::String => is_open,
                _ => false,
            };
            if inside {
                return None;
            }
            if !token.is_comment() {
                tokens.push(token);
            }
        }
        let Some((start, tag)) = body else { break };
        begin = start;
        end = text[cursor..end].find(tag).map_or(end, |at| cursor + at);
    }
    // The last word may still be on its way to become another one.
    let words: Vec<String> = tokens
        .iter()
        .filter(|token| token.end < cursor || token.is(b';'))
        .map(|token| before[token.start..token.end].to_ascii_lowercase())
        .collect();
    tokens.drain(..beginning(&words, begin > 0));
    let mut typed = cursor..cursor;
    let mut quoted = false;
    if let Some(last) = tokens.last().copied().filter(|last| last.end == cursor) {
        match last.kind {
            Kind::Word => {
                typed.start = last.start;
                tokens.pop();
            }
            Kind::Quoted if !last.closed => {
                typed.start = last.start;
                quoted = true;
                tokens.pop();
            }
            // Behind the end of something.
            Kind::Quoted | Kind::String => return None,
            _ => {}
        }
    }
    tokens.push(Token {
        kind: Kind::Cursor,
        start: typed.start,
        end: cursor,
        closed: true,
    });
    // The rest of the word belongs to it, also a quote that the editor has closed already.
    let rest = &text[cursor..end];
    let mark = match text[typed.clone()].chars().next() {
        Some('[') => ']',
        first => first.unwrap_or(' '),
    };
    let word = rest
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#')))
        .unwrap_or(rest.len());
    let mut skip = word;
    if quoted && rest[word..].starts_with(mark) {
        skip += mark.len_utf8();
    }
    let mut lexer = Lexer::new(&text[..end], cursor + skip, dialect);
    while let Some(token) = lexer.next() {
        if token.is(b';') {
            break;
        }
        if !token.is_comment() {
            tokens.push(token);
        }
    }
    Some(Around {
        tokens,
        typed,
        quoted,
    })
}

/// Where the last statement begins in the words of a block. In a statement that holds no others,
/// that is 0.
pub(crate) fn beginning(words: &[String], in_body: bool) -> usize {
    let first = words.first().map_or("", String::as_str);
    let blocks = in_body || matches!(first, "begin" | "declare" | "create" | "do");
    let mut beginning = 0;
    // Its `then` doesn't begin a statement.
    let mut cases = 0_usize;
    for (at, word) in words.iter().enumerate() {
        let begins = match word.as_str() {
            ";" => true,
            "case" => {
                cases += 1;
                false
            }
            "end" => {
                cases = cases.saturating_sub(1);
                false
            }
            "begin" | "loop" => blocks,
            "then" | "else" => blocks && cases == 0 && words[beginning] != "merge",
            _ => false,
        };
        if begins {
            beginning = at + 1;
            cases = 0;
        }
    }
    beginning
}
