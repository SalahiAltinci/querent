//! Tells what a statement does, from its words alone.
//!
//! [`StatementClass::Read`] is a promise, so a statement gets it only when every part of it is
//! known to change nothing: no word that can begin a write, and no function that isn't on the
//! list of those that only compute. Whatever is unusual is `Unknown`, which counts as a write.
//!
//! What the text can't show stays unseen: a view, an operator, a cast, a policy or an overload of
//! a built-in function can run a function of the user, and a call can look like a column: with
//! `row.function` in PostgreSQL, and in Oracle without parentheses. In Oracle, names that can't
//! be a column of any table in the statement count as calls. Databases forbid most of these to
//! write, and nobody can tell from the statement.

use querent_core::{DatabaseKind, StatementClass};

use crate::{
    Dialect,
    parse::{From, Name, Parsed, parse},
    redis,
    resolve::Resolver,
    split,
    token::{Kind, Lexer, Token},
};

use StatementClass::{Read, Schema, Transaction, Unknown, Write};

/// Says what a single statement does. A text with several is `Unknown`.
pub fn classify(statement: &str, kind: DatabaseKind) -> StatementClass {
    look(statement, kind).0
}

/// The name that keeps an otherwise harmless statement from being a `Read`, because it could be
/// a function: Oracle calls them without parentheses. If it is a column, writing its table in
/// front of it helps.
pub fn possible_call(statement: &str, kind: DatabaseKind) -> Option<String> {
    look(statement, kind).1
}

/// Whether an `insert`, `update`, `delete` or `merge` calls something with parentheses that isn't
/// known, and so could do more than to write. [`classify`] doesn't look for that in a `Write`.
pub fn write_calls_unknown(statement: &str, kind: DatabaseKind) -> bool {
    let Some(dialect) = Dialect::of(kind) else {
        return false;
    };
    let usual = readings(dialect).into_iter().next();
    let words = usual.and_then(|usual| Words::new(statement, dialect, false, usual).ok());
    words.is_none_or(|words| words.write_calls_unknown())
}

fn look(statement: &str, kind: DatabaseKind) -> (StatementClass, Option<String>) {
    if kind == DatabaseKind::Redis {
        return (redis::classify(statement), None);
    }
    let Some(dialect) = Dialect::of(kind) else {
        return (Unknown, None);
    };
    // Databases disagree on where such a text ends.
    if statement.contains('\0') {
        return (Unknown, None);
    }
    let mut statements = split(statement, Some(dialect));
    statements.retain(|piece| !piece.is_empty());
    if statements.len() != 1 {
        return (Unknown, None);
    }
    let demo = kind == DatabaseKind::Demo;
    let mut readings = readings(dialect).into_iter();
    let words = |reading| Words::new(statement, dialect, demo, reading);
    let class = match readings.next().map(words) {
        Some(Ok(words)) => words.statement(),
        _ => return (Unknown, None),
    };
    if class != Read {
        return (class, None);
    }
    if dialect == Dialect::Oracle
        && let Some(name) = hidden_call(statement)
    {
        return (Unknown, Some(name).filter(|name| !name.is_empty()));
    }
    // They differ in nothing else.
    if !statement.contains('\\') {
        return (Read, None);
    }
    let harmless = readings.all(|reading| match words(reading) {
        Ok(words) => words.statement() == Read,
        // The server refuses it as a whole.
        Err(Oddity::OpenQuote) => true,
        Err(Oddity::Other) => false,
    });
    (if harmless { Read } else { Unknown }, None)
}

/// How a server reads quotes, which its settings decide.
#[derive(Clone, Copy)]
struct Reading {
    backslash: bool,
    quoted_names: bool,
}

/// All that a server can be set to, the usual one first. A statement has to be harmless in each,
/// because the text doesn't show which one it meets.
fn readings(dialect: Dialect) -> Vec<Reading> {
    let all = |backslashes: &[bool], quoted_names: &[bool]| {
        let pairs = backslashes.iter().flat_map(|&backslash| {
            quoted_names.iter().map(move |&quoted_names| Reading {
                backslash,
                quoted_names,
            })
        });
        pairs.collect()
    };
    match dialect {
        // `sql_mode` with `NO_BACKSLASH_ESCAPES` and `ANSI_QUOTES`.
        Dialect::Mysql => all(&[true, false], &[false, true]),
        // `standard_conforming_strings`
        Dialect::Postgres => all(&[false, true], &[true]),
        Dialect::Oracle | Dialect::Sqlite => all(&[false], &[true]),
    }
}

/// Why a text can't be read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Oddity {
    /// A quote without an end, in a text with a single statement.
    OpenQuote,
    Other,
}

/// A name that can only be a function: `select wipe from dual` calls one in Oracle. It is empty
/// when there may be one, but nobody knows where.
fn hidden_call(text: &str) -> Option<String> {
    let mut lexer = Lexer::new(text, 0, Dialect::Oracle);
    let tokens = std::iter::from_fn(|| lexer.next()).filter(|token| !token.is_comment());
    let parsed = parse(text, tokens.collect(), Dialect::Oracle);
    // Whatever the parser stepped over could be one.
    if parsed.unread {
        return Some(String::new());
    }
    let resolver = Resolver::new(&parsed, None, Dialect::Oracle);
    // Whether a source could have the column. Tables can have any.
    let has = |scope: usize, number: usize, name: &Name, rare: bool| {
        if is_dual(&parsed.scopes[scope].sources[number].from) {
            return name.key == "DUMMY";
        }
        let columns = resolver.columns(scope, number);
        (!rare && !columns.is_known()) || columns.find(&name.key).is_some()
    };
    let hidden = parsed.columns.iter().find(|column| {
        const HARMLESS: [&str; 3] = ["DBTIMEZONE", "SESSIONTIMEZONE", "UID"];
        match column.path.as_slice() {
            [] => false,
            [name] => {
                let is_column = HARMLESS.contains(&name.key.as_str())
                    || resolver.is_hidden(name)
                    || visible_scopes(&parsed, column.scope).any(|scope| {
                        (0..parsed.scopes[scope].sources.len())
                            .filter(|number| {
                                scope != column.scope || column.visible.contains(number)
                            })
                            .any(|number| has(scope, number, name, column.rare))
                    });
                !is_column
            }
            // `t.a`, `s.t.a`, or `t.a.b` for a part of an object.
            path => !path[..path.len() - 1]
                .iter()
                .enumerate()
                .any(|(at, qualifier)| {
                    resolver
                        .source(column.scope, None, qualifier)
                        .is_some_and(|(scope, number)| {
                            resolver.is_hidden(&path[at + 1])
                                || has(scope, number, &path[at + 1], false)
                        })
                }),
        }
    });
    match hidden.map(|column| column.path.as_slice()) {
        Some([first, .., last]) => Some(text[first.at.start..last.at.end].to_owned()),
        Some([only]) => Some(text[only.at.clone()].to_owned()),
        Some([]) => None,
        // What wasn't looked at could be one, too.
        None => resolver.is_limited().then(String::new),
    }
}

/// The scopes whose tables a column can belong to. A subquery in `from` sees no others.
fn visible_scopes(parsed: &Parsed, scope: usize) -> impl Iterator<Item = usize> {
    std::iter::successors(Some(scope), |&scope| {
        let parent = parsed.scopes[scope].parent?;
        (!parsed.scopes[parent].apart).then_some(parent)
    })
}

fn is_dual(from: &From) -> bool {
    matches!(from, From::Relation(path) if path.last().is_some_and(|name| name.key == "DUAL"))
}

struct Words<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    /// In lower case. Empty for everything but words without quotes.
    words: Vec<String>,
    dialect: Dialect,
    demo: bool,
}

/// Words that write or take locks, wherever they stand in a query.
const WRITES: [&str; 7] = [
    "insert", "update", "delete", "merge", "upsert", "truncate", "call",
];

/// Words of the grammar that a parenthesis can follow. Where the database reserves them, no
/// function has such a name. Where it doesn't, only their place tells.
const STRUCTURE: [&str; 43] = [
    "for",
    "partition",
    "select",
    "as",
    "distinct",
    "all",
    "from",
    "where",
    "and",
    "or",
    "not",
    "in",
    "on",
    "using",
    "values",
    "exists",
    "any",
    "some",
    "having",
    "union",
    "intersect",
    "except",
    "minus",
    "when",
    "then",
    "else",
    "case",
    "lateral",
    "join",
    "is",
    "like",
    "between",
    "escape",
    "xor",
    "div",
    "regexp",
    "rlike",
    "offset",
    "limit",
    "array",
    "only",
    "row",
    "prior",
];

/// Words of the grammar that a function can have as its name. They stand behind a value, where
/// no function can: pgTAP has a function `is()`.
fn connects(word: &str, dialect: Dialect) -> bool {
    use Dialect::{Mysql, Oracle, Postgres, Sqlite};
    match word {
        "join" | "overlaps" => matches!(dialect, Postgres | Oracle),
        "is" | "ilike" => dialect == Postgres,
        "like" => matches!(dialect, Postgres | Sqlite),
        "glob" | "regexp" | "match" => dialect == Sqlite,
        "escape" => matches!(dialect, Postgres | Oracle | Mysql),
        "offset" => matches!(dialect, Oracle | Mysql | Sqlite),
        "using" | "when" | "partition" | "subpartition" | "sample" => dialect == Oracle,
        _ => false,
    }
}

/// Not reserved, and all the same more likely to come before a value than to be one. A column of
/// this name in front of `like (` makes a statement `Unknown`, which does no harm.
const NO_VALUE: [&str; 34] = [
    "by",
    "sets",
    "set",
    "value",
    "recursive",
    "apply",
    "prior",
    "binary",
    "returning",
    "return",
    "materialized",
    "distinctrow",
    "connect_by_root",
    "rows",
    "range",
    "groups",
    "when",
    "then",
    "else",
    "case",
    "using",
    "escape",
    "offset",
    "document",
    "content",
    "key",
    "version",
    "first",
    "next",
    "ref",
    "scn",
    "timestamp",
    "nocycle",
    "passing",
];

impl<'a> Words<'a> {
    fn new(text: &'a str, dialect: Dialect, demo: bool, reading: Reading) -> Result<Self, Oddity> {
        let mut lexer = Lexer::new(text, 0, dialect);
        lexer.backslash = reading.backslash;
        lexer.quoted_names = reading.quoted_names;
        let mut tokens: Vec<Token> = Vec::new();
        while let Some(token) = lexer.next() {
            // `/*!` runs in MySQL, and is a habit nowhere else.
            let executable =
                token.kind == Kind::Executable || text[token.start..].starts_with("/*!");
            // Old servers see a name in `$a$`, new ones the beginning of a string.
            let dollar = dialect == Dialect::Mysql && text[token.start..].starts_with('$');
            if executable || dollar {
                return Err(Oddity::Other);
            }
            if !token.closed {
                // In front of a `;`, the server could already have run something.
                let alone = !token.is_comment() && !tokens.iter().any(|token| token.is(b';'));
                return Err(if alone {
                    Oddity::OpenQuote
                } else {
                    Oddity::Other
                });
            }
            // Space that only looks like it, or can't be seen: a part of a name for one database
            // and the end of it for another.
            let quoted = matches!(token.kind, Kind::String | Kind::Quoted) || token.is_comment();
            if !quoted && text[token.start..token.end].contains(is_odd_space) {
                return Err(Oddity::Other);
            }
            // What ends a line for one database can be a part of the comment for another.
            if token.kind == Kind::LineComment
                && text[token.start..].trim_end_matches('\n').contains('\r')
                && dialect != Dialect::Postgres
                && lone_return(&text[token.start..token.end])
            {
                return Err(Oddity::Other);
            }
            // MariaDB with `sql_mode = 'MSSQL'` reads `[f](1)` as a call. Nothing else in MySQL
            // has a bracket outside of quotes.
            if dialect == Dialect::Mysql && token.is(b'[') {
                return Err(Oddity::Other);
            }
            if !token.is_comment() {
                tokens.push(token);
            }
        }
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
        Ok(Self {
            text,
            tokens,
            words,
            dialect,
            demo,
        })
    }

    fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    fn is(&self, at: usize, symbol: u8) -> bool {
        self.tokens.get(at).is_some_and(|token| token.is(symbol))
    }

    fn statement(&self) -> StatementClass {
        // A second statement inside of a block or behind another delimiter.
        if self.tokens.iter().any(|token| token.is(b';')) {
            return match (self.word(0), self.dialect) {
                ("create", _) => Schema,
                _ => Unknown,
            };
        }
        self.class(0)
    }

    /// Of what begins at this token.
    fn class(&self, at: usize) -> StatementClass {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        match (self.word(at), self.dialect) {
            ("select" | "with" | "values", _) | ("table", Postgres | Mysql) => self.query(at),
            ("", _) if self.is(at, b'(') => self.query(at),
            ("insert" | "update" | "delete" | "merge" | "truncate", _)
            | ("replace", Mysql | Sqlite)
            | ("copy" | "vacuum" | "analyze" | "reindex" | "cluster" | "refresh", Postgres)
            | ("vacuum" | "analyze" | "reindex", Sqlite)
            | ("load" | "optimize", Mysql) => Write,
            ("create" | "alter" | "drop", _)
            | ("grant" | "revoke", Postgres | Mysql | Oracle)
            | ("comment", Postgres | Oracle)
            | ("rename", Mysql | Oracle)
            | ("purge" | "flashback", Oracle)
            | ("attach" | "detach", Sqlite)
            | ("import" | "reassign", Postgres) => Schema,
            ("explain", _) => self.explain(at),
            ("describe" | "desc", Mysql) => self.explain(at),
            ("show", Postgres | Mysql) => self.only_reads(at + 1),
            ("pragma", Sqlite) => self.pragma(at),
            (word, _) => self.transaction(at, word),
        }
    }

    fn transaction(&self, at: usize, word: &str) -> StatementClass {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        let begins = match (word, self.dialect) {
            // `begin` starts a block in Oracle. In MySQL a block can't be a statement.
            ("begin", Postgres | Mysql | Sqlite)
            | ("end", Postgres | Sqlite)
            | ("abort", Postgres)
            | ("commit" | "rollback" | "savepoint", _)
            | ("release", Postgres | Mysql | Sqlite) => true,
            ("start", Postgres | Mysql) => self.word(at + 1) == "transaction",
            ("prepare", Postgres) => self.word(at + 1) == "transaction",
            ("set", Postgres | Mysql | Oracle) => self.word(at + 1) == "transaction",
            _ => false,
        };
        // Names, numbers and options, but nothing that could be more than that.
        let plain = self.tokens[at..].iter().all(|token| {
            matches!(token.kind, Kind::Word | Kind::Quoted | Kind::String) || token.is(b',')
        });
        if begins && plain {
            Transaction
        } else {
            Unknown
        }
    }

    fn explain(&self, at: usize) -> StatementClass {
        // It writes the plan into a table.
        if self.dialect == Dialect::Oracle {
            return Write;
        }
        const STATEMENTS: [&str; 9] = [
            "select", "with", "values", "table", "insert", "update", "delete", "replace", "merge",
        ];
        let mut runs = false;
        let mut next = at + 1;
        let is_query = |at| {
            self.is(at, b'(') || matches!(self.word(at), "select" | "with" | "values" | "table")
        };
        // `(analyze, format json)`
        if self.dialect == Dialect::Postgres && self.is(next, b'(') && !is_query(next + 1) {
            while next < self.tokens.len() && !self.is(next, b')') {
                match self.word(next) {
                    // `(analyze false)` counts as well, which is on the safe side.
                    "analyze" | "analyse" => runs = true,
                    // `"analyze"` is the option too.
                    _ if self.tokens[next].kind == Kind::Quoted => return Unknown,
                    _ => {}
                }
                next += 1;
            }
            next += 1;
        }
        // Whatever isn't expected in front of the statement could be one of its own.
        while !is_query(next) && !STATEMENTS.contains(&self.word(next)) {
            match (self.word(next), self.dialect) {
                ("analyze", Dialect::Postgres | Dialect::Mysql)
                | ("analyse", Dialect::Postgres) => runs = true,
                ("verbose", Dialect::Postgres)
                | ("query" | "plan", Dialect::Sqlite)
                | ("extended" | "partitions", Dialect::Mysql) => {}
                ("format", Dialect::Mysql) if self.is(next + 1, b'=') => next += 2,
                ("for", Dialect::Mysql) if matches!(self.word(next + 1), "schema" | "database") => {
                    next += 2;
                }
                ("create", Dialect::Postgres) if runs => return Schema,
                (_, Dialect::Mysql) => return self.describe(next),
                _ => return Unknown,
            }
            next += 1;
        }
        if runs {
            return self.class(next);
        }
        // The statement doesn't run, but planning can already compute functions.
        if self.unknown_call(next) {
            Unknown
        } else {
            Read
        }
    }

    /// `describe orders`, `explain for connection 5`
    fn describe(&self, at: usize) -> StatementClass {
        let plain = self.tokens[at..].iter().all(|token| {
            matches!(
                token.kind,
                Kind::Word | Kind::Quoted | Kind::String | Kind::Number
            ) || token.is(b'.')
        });
        let into = (at..self.tokens.len()).any(|at| self.word(at) == "into");
        if plain && !into && at < self.tokens.len() {
            Read
        } else {
            Unknown
        }
    }

    fn pragma(&self, at: usize) -> StatementClass {
        // These return something, with or without an argument.
        const QUERIES: [&str; 17] = [
            "table_info",
            "table_xinfo",
            "table_list",
            "index_list",
            "index_info",
            "index_xinfo",
            "foreign_key_list",
            "foreign_key_check",
            "database_list",
            "function_list",
            "module_list",
            "pragma_list",
            "collation_list",
            "compile_options",
            "integrity_check",
            "quick_check",
            "data_version",
        ];
        // These return the setting, unless there is a value for it.
        const SETTINGS: [&str; 17] = [
            "user_version",
            "schema_version",
            "application_id",
            "page_count",
            "page_size",
            "freelist_count",
            "encoding",
            "journal_mode",
            "foreign_keys",
            "cache_size",
            "synchronous",
            "auto_vacuum",
            "busy_timeout",
            "temp_store",
            "mmap_size",
            "max_page_count",
            "locking_mode",
        ];
        let name = if self.is(at + 2, b'.') {
            at + 3
        } else {
            at + 1
        };
        let word = self.word(name);
        let alone = name + 1 == self.tokens.len();
        if (QUERIES.contains(&word) && !self.is(name + 1, b'='))
            || (SETTINGS.contains(&word) && alone)
        {
            Read
        } else {
            Unknown
        }
    }

    fn query(&self, at: usize) -> StatementClass {
        let mut found = Read;
        for index in at..self.tokens.len() {
            let word = self.word(index);
            // Behind a dot it is a name, except for sequences in Oracle.
            let after_dot = index > 0 && self.is(index - 1, b'.');
            let writes = match word {
                "nextval" => after_dot || self.is(index + 1, b'('),
                "into" if !after_dot => {
                    // PostgreSQL creates a table, the others fill a file or variables.
                    if self.dialect == Dialect::Postgres {
                        found = Schema;
                    }
                    true
                }
                "for" => {
                    let next = self.word(index + 1);
                    matches!(next, "update" | "share" | "no" | "key")
                }
                "lock" => self.word(index + 1) == "in",
                // `listagg(a, ',' on overflow truncate)`
                "truncate" if index > 0 && self.word(index - 1) == "overflow" => false,
                word => !after_dot && WRITES.contains(&word) && !self.is_known_call(index),
            };
            if writes {
                return if found == Schema { Schema } else { Write };
            }
        }
        self.only_reads(at)
    }

    /// For what can't write, apart from the functions in it.
    fn only_reads(&self, at: usize) -> StatementClass {
        let strange = self.tokens[at..].iter().any(|token| match token.kind {
            // `:=` sets a variable in MySQL, and braces and backslashes belong to clients.
            Kind::Symbol(b':') => {
                self.dialect == Dialect::Mysql && self.text[token.end..].starts_with('=')
            }
            Kind::Symbol(symbol) => {
                matches!(symbol, b'{' | b'}' | b'\\' | b'$' | b'`') || symbol.is_ascii_control()
            }
            _ => false,
        });
        if strange || self.unknown_call(at) {
            Unknown
        } else {
            Read
        }
    }

    fn unknown_call(&self, at: usize) -> bool {
        (at..self.tokens.len()).any(|index| {
            // Also a string or a number, which can be a name for some server.
            let name = !matches!(self.tokens[index].kind, Kind::Symbol(_));
            // Functions can be defined in the statement itself, with any body.
            let defines = self.dialect == Dialect::Oracle
                && matches!(
                    self.word(index),
                    "function" | "procedure" | "begin" | "declare"
                );
            defines
                || (name && self.is(index + 1, b'(') && !self.is_harmless_parenthesis(index))
                || self.sequence_or_call_without_parentheses(index)
        })
    }

    fn write_calls_unknown(&self) -> bool {
        const VERBS: [&str; 6] = ["insert", "update", "delete", "merge", "replace", "with"];
        // `into t (id, name)`, and in MySQL also without `into`.
        let is_target = |index: usize| {
            let mut first = index;
            while first > 1 && self.is(first - 1, b'.') {
                first -= 2;
            }
            let before = first.checked_sub(1).map_or("", |at| self.word(at));
            matches!(before, "into" | "insert" | "replace" | "ignore")
        };
        let call = |index: usize| {
            !matches!(self.tokens[index].kind, Kind::Symbol(_))
                && self.is(index + 1, b'(')
                && !is_target(index)
                // `when not matched then insert (id)`, `on conflict (id)`, `set (a, b) = (1, 2)`
                && !matches!(self.word(index), "insert" | "conflict" | "set" | "returning")
                && !self.is_harmless_parenthesis(index)
        };
        VERBS.contains(&self.word(0)) && (0..self.tokens.len()).any(call)
    }

    fn sequence_or_call_without_parentheses(&self, index: usize) -> bool {
        // `next value for s`
        self.word(index) == "next" && self.word(index + 1) == "value"
    }

    fn is_known_call(&self, index: usize) -> bool {
        self.is(index + 1, b'(') && self.dialect.only_computes(self.word(index))
    }

    /// The token at `index` is a name, and a parenthesis follows.
    fn is_harmless_parenthesis(&self, index: usize) -> bool {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        let token = &self.tokens[index];
        let before = index.checked_sub(1).map_or("", |at| self.word(at));
        let after_dot = index > 0 && self.is(index - 1, b'.');
        let name = match token.kind {
            Kind::Word => self.word(index),
            // `"count"(*)`, but only in this spelling.
            Kind::Quoted if self.dialect == Postgres => self.text[token.start..token.end]
                .strip_prefix('"')
                .and_then(|name| name.strip_suffix('"'))
                .unwrap_or_default(),
            _ => "",
        };
        // `t.a = u.a (+)`
        if self.dialect == Oracle && self.is(index + 2, b'+') && self.is(index + 3, b')') {
            return true;
        }
        if after_dot {
            return self.is_known_package(index, name);
        }
        // `as t (a, b)` and `cast(x as numeric(10, 2))`.
        if before == "as" || self.is_cte(index) {
            return true;
        }
        if token.kind == Kind::Word {
            if self.is_structure(name)
                || (connects(name, self.dialect) && self.follows_a_value(index))
            {
                return true;
            }
            let begins_query = matches!(self.word(index + 2), "select" | "with");
            // Words that only mean something in their place.
            let in_place = match (name, self.dialect) {
                ("over", _) | ("filter", Postgres | Sqlite) | ("keep", Oracle) => {
                    self.follows_a_call(index)
                }
                ("group", _) => before == "within",
                ("sets", _) => before == "grouping",
                ("rollup" | "cube", Postgres | Oracle | Mysql) => self.is_grouped(index),
                ("by", _) => matches!(
                    before,
                    "group" | "order" | "partition" | "siblings" | "connect"
                ),
                ("to", _) => before == "similar",
                ("materialized", _) => before == "not" && index > 1 && self.word(index - 2) == "as",
                ("when", Oracle) => before == "case",
                ("any" | "some", Oracle | Mysql) => {
                    let compares = index > 0
                        && matches!(
                            self.tokens[index - 1].kind,
                            Kind::Symbol(b'=' | b'<' | b'>')
                        );
                    compares && (self.dialect == Oracle || begins_query)
                }
                // As functions they would need two parentheses around the query.
                ("lateral" | "except", Oracle) => begins_query,
                ("apply", Oracle) => matches!(before, "cross" | "outer"),
                ("block", Oracle) => before == "sample",
                ("seed", Oracle) => self.follows_a_call(index),
                ("match" | "index" | "key", Mysql) => true,
                ("table" | "unique", Oracle) => true,
                ("of", Mysql) => before == "member",
                ("against", Mysql) => self.follows_a_call(index),
                ("bernoulli" | "system", Postgres) => before == "tablesample",
                ("repeatable", Postgres) => self.follows_a_call(index),
                ("columns", Postgres | Mysql | Oracle) => {
                    index > 0 && self.tokens[index - 1].kind == Kind::String
                }
                ("last_insert_id", Mysql) => self.is(index + 2, b')'),
                // The functions of the demo database that change nothing.
                ("rows" | "sleep" | "text" | "notice", Postgres) => self.demo,
                _ => false,
            };
            if in_place {
                return true;
            }
        }
        // MySQL looks for a function of the user when there is a space.
        let adjacent = self.tokens[index + 1].start == token.end;
        self.dialect.only_computes(name) && (adjacent || self.dialect != Mysql)
    }

    /// Whether no function can have this name, because the database reserves it.
    fn is_structure(&self, word: &str) -> bool {
        STRUCTURE.contains(&word)
            && match (self.dialect, word) {
                (Dialect::Postgres, "is" | "like" | "join") => false,
                (Dialect::Postgres, "values" | "exists" | "row" | "between") => true,
                _ => self.dialect.is_reserved(word),
            }
    }

    /// Built-in functions with the name of their schema or package.
    fn is_known_package(&self, index: usize, name: &str) -> bool {
        if index < 2 || (index > 2 && self.is(index - 3, b'.')) {
            return false;
        }
        match self.dialect {
            Dialect::Postgres => {
                self.word(index - 2) == "pg_catalog" && self.dialect.only_computes(name)
                    || self.demo
                        && self.word(index - 2) == "shop"
                        && matches!(name, "rows" | "sleep" | "text" | "notice")
            }
            Dialect::Oracle => matches!(
                (self.word(index - 2), name),
                ("dbms_lob", "getlength" | "substr" | "instr")
                    | ("dbms_metadata", "get_ddl" | "get_dependent_ddl")
                    | ("dbms_random", "value" | "string")
            ),
            _ => false,
        }
    }

    /// `with name (a, b) as (select`. In PostgreSQL, `from f(1) as (a int)` looks similar.
    fn is_cte(&self, index: usize) -> bool {
        if !matches!(self.tokens[index].kind, Kind::Word | Kind::Quoted) {
            return false;
        }
        let begins = index > 0
            && (matches!(self.word(index - 1), "with" | "recursive") || self.is(index - 1, b','));
        let mut next = index + 2;
        // Only names in there.
        while self
            .tokens
            .get(next)
            .is_some_and(|token| matches!(token.kind, Kind::Word | Kind::Quoted) || token.is(b','))
        {
            next += 1;
        }
        if !begins || !self.is(next, b')') || self.word(next + 1) != "as" {
            return false;
        }
        next += 2;
        while matches!(self.word(next), "not" | "materialized") {
            next += 1;
        }
        self.is(next, b'(')
            && match self.word(next + 1) {
                "select" | "with" | "table" => true,
                "values" => self.is(next + 2, b'('),
                _ => self.is(next + 1, b'('),
            }
    }

    fn follows_a_value(&self, index: usize) -> bool {
        let index = match index.checked_sub(1) {
            Some(at) if self.word(at) == "not" => at,
            _ => index,
        };
        let Some(before) = index.checked_sub(1) else {
            return false;
        };
        match self.tokens[before].kind {
            Kind::Quoted | Kind::String | Kind::Number | Kind::Param => true,
            Kind::Symbol(b')') => self.follows_a_call(index),
            Kind::Symbol(symbol) => symbol == b']',
            Kind::Word => {
                let word = self.word(before);
                let joins = matches!(
                    word,
                    "left" | "right" | "inner" | "outer" | "full" | "cross" | "natural"
                );
                CONSTANTS.contains(&word)
                    || joins && self.word(index) == "join"
                    || !self.dialect.is_reserved(word)
                        && !NO_VALUE.contains(&word)
                        && (!self.dialect.is_keyword(word) || self.wants_value(before))
            }
            _ => false,
        }
    }

    /// Whether a value has to begin at this token, so that a keyword there is a column.
    fn wants_value(&self, index: usize) -> bool {
        let Some(before) = index.checked_sub(1) else {
            return false;
        };
        match self.tokens[before].kind {
            Kind::Symbol(symbol) => !matches!(symbol, b')' | b']'),
            Kind::Word => {
                let word = self.word(before);
                self.dialect.is_reserved(word) && !CONSTANTS.contains(&word)
            }
            _ => false,
        }
    }

    /// Behind a closing parenthesis, but not the one of `distinct on (...)`, where a new
    /// expression begins.
    fn follows_a_call(&self, index: usize) -> bool {
        let closing = index.checked_sub(1).filter(|&at| self.is(at, b')'));
        let Some(open) = closing.and_then(|closing| self.opening(closing)) else {
            return false;
        };
        let distinct = open > 1 && self.word(open - 1) == "on" && self.word(open - 2) == "distinct";
        open > 0 && !distinct
    }

    /// Directly in a `group by` or `grouping sets (...)`, where `rollup (a)` is no function.
    fn is_grouped(&self, index: usize) -> bool {
        let mut at = index;
        const OTHER_CLAUSES: [&str; 9] = [
            "select", "from", "where", "having", "order", "by", "window", "limit", "union",
        ];
        // Over the expressions in front of it, from comma to comma.
        while let Some(before) = at.checked_sub(1) {
            let begins = match self.word(before) {
                "by" => before > 0 && self.word(before - 1) == "group",
                "all" | "distinct" => {
                    before > 1 && self.word(before - 1) == "by" && self.word(before - 2) == "group"
                }
                _ => false,
            };
            if begins {
                return true;
            }
            if OTHER_CLAUSES.contains(&self.word(before)) {
                return false;
            }
            if self.is(before, b'(') {
                if before < 2 || self.word(before - 1) != "sets" {
                    return false;
                }
                at = before - 2;
                if self.word(at) != "grouping" {
                    return false;
                }
                continue;
            }
            // The name has to begin an expression.
            if at == index && !self.is(before, b',') {
                return false;
            }
            at = if self.is(before, b')') {
                match self.opening(before) {
                    Some(open) => open,
                    None => return false,
                }
            } else {
                before
            };
        }
        false
    }

    /// The partner of a closing parenthesis.
    fn opening(&self, closing: usize) -> Option<usize> {
        let mut depth = 0;
        for at in (0..=closing).rev() {
            if self.is(at, b')') {
                depth += 1;
            } else if self.is(at, b'(') {
                depth -= 1;
            }
            if depth == 0 {
                return Some(at);
            }
        }
        None
    }
}

/// Values that are words.
const CONSTANTS: [&str; 12] = [
    "end",
    "null",
    "true",
    "false",
    "sysdate",
    "rownum",
    "level",
    "user",
    "uid",
    "current_date",
    "current_timestamp",
    "current_user",
];

fn is_odd_space(letter: char) -> bool {
    !letter.is_ascii()
        && (letter.is_whitespace()
            || letter.is_control()
            || matches!(letter, '\u{ad}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
}

/// A carriage return that isn't a part of the end of the line.
fn lone_return(comment: &str) -> bool {
    comment.trim_end_matches('\r').contains('\r')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(kind: DatabaseKind, class: StatementClass, statements: &[&str]) {
        for statement in statements {
            assert_eq!(classify(statement, kind), class, "{kind}: {statement}");
        }
    }

    const ALL: [DatabaseKind; 5] = [
        DatabaseKind::Postgres,
        DatabaseKind::Oracle,
        DatabaseKind::Mysql,
        DatabaseKind::Sqlite,
        DatabaseKind::Demo,
    ];

    #[test]
    fn usual_statements_are_what_they_look_like() {
        for kind in ALL {
            check(
                kind,
                Read,
                &[
                    "select 1",
                    "SELECT count(*) FROM orders;",
                    "/* delete */ select 'delete from t' as \"insert\" -- update\n",
                    "(select 1) union (select 2)",
                    "with a (x) as (select 1), b as (select 2) select * from a, b",
                    "with a (x, y) as (values (1, 2)) select * from a join (select 1) b on (1 = 1)",
                    "select a from t where b like ('x') and b not like ('y') limit 5",
                    "select o.id, row_number() over (partition by o.a order by o.b) from orders o",
                    "select * from t where a in (1, 2) and (b = 1 or not (c = 2))",
                    "select cast(a as decimal(10, 2)), coalesce(max(b), 0) from t group by a \
                     having count(*) > 1",
                    "select x.\"update\", x.delete from x",
                ],
            );
            check(
                kind,
                Write,
                &[
                    "insert into t values (1)",
                    "update t set a = 1",
                    "Delete From t",
                    "-- select\ndelete from t",
                    "merge into t using s on (t.a = s.a) when matched then delete",
                    "truncate table t",
                    "select * from t for update",
                    "select * from t for update skip locked;",
                    "with a as (select 1) delete from t",
                    "with a as (delete from t returning *) select * from a",
                ],
            );
            check(
                kind,
                Schema,
                &[
                    "create table t (a int)",
                    "drop table t",
                    "alter table t add b int",
                ],
            );
            check(kind, Transaction, &["commit", "ROLLBACK;", "savepoint a"]);
            check(
                kind,
                Unknown,
                &[
                    "",
                    " -- nothing",
                    ";",
                    "select 1; select 2",
                    "select 1; delete from t",
                    "select do_it()",
                    "select a, my.do_it(1) from t",
                    "select \"Count\"(1)",
                    "select count(do_it(1))",
                    "select 'a",
                    "select 1 /*! */",
                    "select 1 \0",
                    "whatever",
                    "\\d t",
                    "commit; delete from t",
                    "savepoint a(1)",
                    "select last_insert_id(5)",
                    "call p()",
                    "execute p",
                    "set a = 1",
                    "select next value for s",
                ],
            );
        }
    }

    #[test]
    fn postgres() {
        let kind = DatabaseKind::Postgres;
        check(
            kind,
            Read,
            &[
                "select now(), current_date, date '2020-01-01', extract(year from a) from t",
                "select a::numeric(10, 2), interval(3) '1 day', b[1:2], c->>'x', d @> '{1}' from t",
                "select * from generate_series(1, 10) as g(n)",
                "select sum(a) filter (where b > 1) over w from t window w as (order by c)",
                "select percentile_cont(0.5) within group (order by a) from t",
                "select a, count(*) from t group by grouping sets ((a), ()), rollup (b)",
                "select pg_catalog.count(*), \"count\"(*), pg_size_pretty(pg_table_size('t'))",
                "select * from t tablesample bernoulli (10) repeatable (1)",
                "with a as materialized (select 1), b as not materialized (select 2) table a",
                "values (1, 2), (3, 4)",
                "table t",
                "show search_path",
                "explain delete from t",
                "explain select a from t",
                "explain (costs, format json) select a from t",
                "explain (costs off) select 1",
                "explain ((select 1))",
                "explain (select 1)",
                "explain (verbose, format 'json') select 1",
                "select a from t where type like ('x') and b is not distinct from ('y')",
                "select sum(a) over (order by b rows between 1 preceding and 1 following) from t",
                "select a from t group by grouping sets (rollup (a, b), cube (c)), f, cube (d)",
                "select a from t group by distinct rollup (a)",
                "select a from b full join (select 1) c on true",
                "explain analyze select 1",
                "select distinct on (a) a, b from t",
                "select substring(a from 1 for 2), 'x' similar to 'y' from t",
                "select $$ delete $$, $1, e'\\'', '\\' from t",
                "select 1 as nextval, t.into from t",
            ],
        );
        check(
            kind,
            Write,
            &[
                "explain analyze delete from t",
                "explain (analyze, buffers) insert into t values (1)",
                "explain (analyze false) delete from t",
                "select nextval('s')",
                "select * from t for no key update",
                "select * from t for key share of t",
                "copy t from stdin",
                "copy t to '/tmp/x'",
                "refresh materialized view v",
                "vacuum t",
            ],
        );
        check(
            kind,
            Schema,
            &[
                "select * into copy from t",
                "select a into temp x from t",
                "with a as (select 1) select * into b from a",
                "explain analyze create table t as select 1",
                "comment on table t is 'x'",
                "create function f() returns int begin atomic select 1; end",
            ],
        );
        check(
            kind,
            Transaction,
            &[
                "begin",
                "begin isolation level serializable, read only",
                "start transaction read write",
                "end",
                "rollback to savepoint a",
                "release a",
                "prepare transaction 'x'",
                "set transaction read only",
            ],
        );
        check(
            kind,
            Unknown,
            &[
                "do $$ begin end $$",
                "select setval('s', 1)",
                "select pg_terminate_backend(1)",
                "select set_config('a', 'b', false)",
                "select pg_advisory_lock(1)",
                "select query_to_xml('delete from t', true, true, '')",
                "select dblink_exec('delete from t')",
                "select lo_unlink(1)",
                "select distinct on (a) wipe(1) from t",
                "select * from wipe(1) as (a int)",
                "select * from a, wipe(b) as (a int)",
                "select * from t order by wipe (a)",
                "select u&\"\\0064\"(1)",
                "select not like(1)",
                "select system(1), key(1), index(1), sets(1), filter(1), path(1), columns(1)",
                "explain select wipe(1)",
                "select is(a, 1), 2 from t",
                "select a from t order by like(1)",
                "select distinct on (a) filter(b) from t",
                "select a, rollup(b) from t",
                "select join(1)",
                "select by(1)",
                "select over(1)",
                "select * from a, wipe(b) as materialized (a int)",
                "select * from a, wipe(b) as (values int)",
                "explain execute p",
                "select 1 operator(my.+) 2",
                "select * from t cross join lateral wipe(1)",
                "select --\rwipe()",
                "set role admin",
                "fetch 10 from c",
                // With the old meaning of backslashes, the string ends elsewhere.
                "select '\\'', wipe(), '\\''",
                "select 1 /* /* */",
                "select '\\'; delete from t; select '",
                // The options of `explain` can have quotes.
                "explain (\"analyze\") delete from t",
                "explain (costs off, \"analyze\") select 1",
                "explain (\"analyze\" true, costs off) delete from t",
                "explain (u&\"analyze\") delete from t",
                "explain analyze refresh materialized view v with data",
                "explain (analyze) refresh materialized view v with no data",
                // Functions with the name of a word that means something elsewhere.
                "select now() at time zone minus(1)",
                "select now() at time zone escape('x')",
                "select sum(1) over (order by a range minus(1) preceding) from t",
                "select a from t group by abs(rollup(a))",
                "select a from t group by (cube(a)) + 1",
                "select a from t group by a + rollup(b)",
                "select a from t group by a order by 1, rollup(b)",
                "select xmlparse(document is(1))",
                "select not materialized(1)",
                "select a from t limit is(1)",
                "select a, join(1) from t",
                "select \"\"\"count\"\"\"(1)",
                "select \"count\"\"\"(1)",
                // Not the space it looks like.
                "select a from t\u{3000}for\u{3000}update",
                "select a\u{a0}from t",
                "select a\u{200b} from t",
            ],
        );
        check(
            kind,
            Read,
            &["select '\u{3000}' as \"a\u{a0}b\" /* \u{3000} */"],
        );
    }

    #[test]
    fn mysql() {
        let kind = DatabaseKind::Mysql;
        check(
            kind,
            Read,
            &[
                "select if(a, 'it\\'s', \"b\"), left(c, 1), `count` from t use index (i)",
                "select @@version, @a, last_insert_id()",
                "show create table t",
                "show full processlist",
                "describe t",
                "desc t a",
                "explain t",
                "explain format=tree select 1",
                "explain update t set a = 1",
                "explain analyze select 1",
                "select match (a) against ('x' in boolean mode) from t",
                "select a from t # delete\n",
                "select 5--1",
                "select * from t limit 5 offset 2",
                "select a xor (b), a div (b), a regexp ('x') from t",
                "select a from t where a like 'x' escape ('y') and a = any (select 1)",
                "select a from t partition (p1) where a = 'it\\'s' and b = \"\\\"\"",
                "explain analyze format=json select 1",
                "explain for connection 5",
                "select 0x1f, 0b01",
            ],
        );
        check(
            kind,
            Write,
            &[
                "select * from t into outfile '/tmp/x'",
                "select 1 into @a",
                "select * from t lock in share mode",
                "select * from t for share",
                "explain analyze delete from t",
                "replace into t values (1)",
                "load data infile 'x' into table t",
            ],
        );
        check(
            kind,
            Transaction,
            &["begin", "start transaction read only", "begin work"],
        );
        check(
            kind,
            Unknown,
            &[
                "select 1 /*!50000 into outfile 'x' */",
                "/*! delete from t */",
                "/*M! delete from t */",
                "select 1 /*M! into outfile 'x' */",
                "select @a := 1",
                "select get_lock('a', 1)",
                "select count (*) from t",
                "select \"wipe\"(1)",
                "select `wipe`(1)",
                // MariaDB with `sql_mode = 'MSSQL'`, and its sequences.
                "select [wipe](1)",
                "select 1 from t where a = [wipe](1)",
                "select next value for s",
                "handler t open",
                "use other",
                "start replica",
                "begin; delete from t; end",
                // A comment only for others.
                "select 1 --\rwipe()",
                "select 1 -- \r, wipe()",
                "explain format=json into @a select 1",
                "select '\\', wipe(), \\''",
                // The part behind `@` is a string like any other.
                "select @'\\'', wipe(), 'a' -- '",
                "select @\"\\\"\", wipe(), \"a\" -- \"",
                // With `NO_BACKSLASH_ESCAPES`, with `ANSI_QUOTES`, and with both.
                "select '\\' /*! into outfile \"x\" */ -- '",
                "select '\\' --\rwipe() -- '",
                "select \"\\\", wipe(), '\\'\"' -- '",
                "select \"\\\", wipe(), \"\\\"",
                "select '\\'; delete from t; select '",
                "select 0x1g()",
                "select 0x1gwipe(1)",
                "select any(1)",
                "select a = any(1) from t",
                "select minus(1), offset(1)",
                "select $$ ' $$, wipe(), $$ ' $$",
                "explain a with b as (select 1) delete from t",
                "describe",
            ],
        );
    }

    #[test]
    fn oracle() {
        let kind = DatabaseKind::Oracle;
        check(
            kind,
            Read,
            &[
                "select nvl(a, 0), sysdate, q'[it's; delete]' from t",
                "select a from t, u where t.a = u.a (+)",
                "select listagg(a, ',') within group (order by a) from t",
                "select level from dual connect by level < 5",
                "select dummy, sysdate, rownum, user, d.dummy from dual d",
                "select x.a, t.b.c, s.t.d from t, s.t, (select 1 a from dual) x",
                "with q as (select a from t) select q.a, a from q",
                "select o.a from o where exists (select 1 from l where l.x = o.y)",
                "select dbms_lob.getlength(a) from t",
                "select max(a) keep (dense_rank first order by b) from t",
                "select * from t where a = :a fetch first 5 rows only",
                "select x.a from t, json_table(t.doc, '$[*]' columns (a number path '$.a', \
                 b varchar2(10) path '$.b')) x",
                "select x.a from t, xmltable('/a' passing t.doc columns a varchar2(10) path '.', \
                 n for ordinality) x",
                "select t.a from t, table(t.items) i",
                "select t.a from t cross join table(t.items) i",
                "with q as (select a, items from t) select a from q, table(items)",
                "select a from t offset 5 rows fetch next :n rows only",
                "select a from t as of scn 100 x where x.a = 1",
                "select a from t as of timestamp (systimestamp - interval '10' minute)",
                "select a from t versions between scn minvalue and maxvalue",
                "select a from t partition (p1), t sample block (10) seed (1)",
                "select sum(a) over (partition by b order by c rows between 1 preceding and \
                 current row) from t",
                "select a from t cross apply (select b from u where u.x = t.y)",
                "select case when (a = 1) then 1 when (b = 2) then 2 else 3 end from t",
                "select a from t join u using (a) where b = some (1, 2)",
                "select cast(a as varchar2(10)), cast(b as my.type) from t",
                "select listagg(a, ',' on overflow truncate) within group (order by a) from t",
                "select a from t where a like ('x') escape ('y')",
                "select a from (select t.*, u.b from t, u) where b = 1",
                "with r (a) as (select 1 from dual union all select a + 1 from r where a < 5) \
                 select a from r",
            ],
        );
        // Nobody looks through this many queries, so the name could be a function.
        let chain = |length: usize| {
            let first = "with t0 as (select 1 a from dual)".to_owned();
            let text = (1..length).fold(first, |text, at| {
                text + &format!(", t{at} as (select * from t{})", at - 1)
            });
            format!("{text} select {{}} from t{}", length - 1)
        };
        check(kind, Read, &[&chain(40).replace("{}", "a")]);
        check(
            kind,
            Unknown,
            &[
                &chain(40).replace("{}", "wipe"),
                &chain(100).replace("{}", "wipe"),
            ],
        );
        check(
            kind,
            Write,
            &[
                "select s.nextval from dual",
                "explain plan for select 1 from dual",
            ],
        );
        check(
            kind,
            Schema,
            &[
                "create or replace procedure p is begin delete from t; end;",
                "drop table t purge",
            ],
        );
        check(
            kind,
            Unknown,
            &[
                "begin delete from t; end;",
                "begin null; end;",
                "declare a number; begin null; end;",
                "with function f return number is begin wipe; return 1; end; select f from dual",
                "select pkg.wipe(1) from dual",
                "select pkg.wipe from dual",
                "select wipe from dual",
                "select a, pkg.wipe from t",
                "select (select wipe from dual) from dual",
                "select * from table(wipe(1))",
                "exec wipe",
                "alter_it",
                "lock table t in exclusive mode",
                // Names that the parser has to look for, or that it steps over.
                "select a from table(pkg.wipe)",
                "select a from table(wipe)",
                // A table could have the column, but where such a thing is usual, it isn't one.
                "select a from t cross join table(wipe)",
                "select a from t, table(wipe)",
                "select a from t left join table((wipe)) x on 1 = 1",
                "select a from (t cross join table(wipe))",
                "select a from t cross apply table(wipe)",
                "select a from t cross apply (select b from table(wipe))",
                "select a from t, lateral (select b from table(wipe))",
                "select (select count(*) from table(wipe)) from t",
                "select a from t, table(cast(wipe as numbers))",
                "select a from t, json_table(wipe, '$' columns (b number path '$')) x",
                "select a from t, xmltable('a' passing wipe columns b number path 'a') x",
                "select a from t, u as of scn wipe",
                "select a from t, u versions between scn wipe and maxvalue",
                "select a from t, u sample (wipe)",
                "select a from t, u partition for (wipe)",
                "select a from t fetch first wipe rows only",
                "select a from t offset wipe rows",
                "select a from external ((a number) type oracle_loader default directory d \
                 location ('f'))",
                "select a from t cross apply table(pkg.wipe)",
                "select x.a from json_table(pkg.wipe, '$' columns (a number path 'a')) x",
                "select x.a from t, json_table(t.a, '$' columns (a number default wipe on error)) x",
                "select x.a from xmltable('a' passing pkg.wipe columns a number path 'a') x",
                "select max(a) keep (dense_rank first order by pkg.wipe) from t",
                "select sum(a) over (order by a rows pkg.wipe preceding) from t",
                "select sum(a) over (order by a rows between 1 preceding and pkg.wipe following) \
                 from t",
                "select a from t as of scn pkg.wipe",
                "select a from t as of timestamp wipe",
                "select a from t versions between scn minvalue and pkg.wipe",
                "select a from t sample (pkg.wipe)",
                "select a from t partition for (pkg.wipe)",
                "select a from t pivot (max(a) for b in (pkg.wipe))",
                "select a from t model dimension by (a) measures (b) rules (b[1] = pkg.wipe)",
                "select cast(a as number(pkg.wipe)) from t",
                "select interval '1' day(pkg.wipe) from t",
                "select a from t where a is of type (pkg.wipe)",
                "select current_timestamp(pkg.wipe), utc_date from t",
                // No table has the column.
                "select b from (select a from t)",
                "with q as (select a from t) select q.b from q",
                "with r (a) as (select 1 from dual union all select wipe from r) select a from r",
                "with r as (select 1 a from dual union all select wipe from r) select a from r",
                "select w from t, (select wipe w from dual)",
                // Functions with the name of a word that means something elsewhere.
                "select case(1) from dual",
                "select when(1) from dual",
                "select using(1) from dual",
                "select some(1) from dual",
                "select lateral(1) from dual",
                "select lateral((select 1 from dual)) from dual",
                "select except(1) from dual",
                "select a from t where a = join(1)",
            ],
        );
    }

    #[test]
    fn sqlite() {
        let kind = DatabaseKind::Sqlite;
        check(
            kind,
            Read,
            &[
                "select [a b], `c`, \"d\" from t",
                "pragma table_info(t)",
                "pragma main.table_info('t')",
                "pragma user_version",
                "explain query plan delete from t",
                "select * from pragma_table_info('t')",
                "select a from t where a like ('x') or a glob ('y')",
                // Backslashes mean nothing here, whatever the settings.
                "select '\\', a from t -- '",
                "select datetime('now'), json_extract(a, '$.b') from t",
            ],
        );
        check(
            kind,
            Write,
            &[
                "replace into t values (1)",
                "vacuum",
                "with a as (select 1) insert into t select * from a",
            ],
        );
        check(kind, Schema, &["attach 'x' as y"]);
        check(
            kind,
            Transaction,
            &["begin immediate", "end transaction", "release a"],
        );
        check(
            kind,
            Unknown,
            &[
                "pragma user_version = 1",
                "pragma user_version(1)",
                "pragma journal_mode = wal",
                "pragma optimize",
                "pragma incremental_vacuum",
                "select load_extension('x')",
                "select [wipe](1)",
                "select writefile('a', 'b')",
                "select any(1), lateral(1)",
                "select 'wipe'(1)",
            ],
        );
    }

    #[test]
    fn the_demo_database_only_plays() {
        let kind = DatabaseKind::Demo;
        check(
            kind,
            Read,
            &[
                "select rows(100)",
                "select shop.sleep(1)",
                "select * from orders",
            ],
        );
        check(kind, Unknown, &["select disconnect()", "select fail('x')"]);
        check(
            DatabaseKind::Redis,
            Unknown,
            &["select 1;get a\nx", "\"get\" a"],
        );
    }

    #[test]
    fn a_call_in_what_writes_is_noticed() {
        use DatabaseKind::{Mysql, Oracle, Postgres, Sqlite};
        for (kind, sql) in [
            (Postgres, "insert into t values (f())"),
            (Postgres, "insert into t (id) select shop.f(1)"),
            (Postgres, "update t set a = f(b) where id in (1, 2)"),
            (
                Postgres,
                "with x as (delete from t returning f(id)) select * from x",
            ),
            (
                Mysql,
                "insert into t (id) values (1) on duplicate key update a = f(1)",
            ),
            (Mysql, "delete from t where f (id) = 1"),
            (
                Oracle,
                "merge into t using u on (t.id = u.id) when matched then update set a = p.f(1)",
            ),
        ] {
            assert_eq!(classify(sql, kind), Write, "{kind:?}: {sql}");
            assert!(write_calls_unknown(sql, kind), "{kind:?}: {sql}");
        }
        for (kind, sql) in [
            (
                Postgres,
                "insert into shop.orders (id, name) values (1, lower('A')), (2, 'b')",
            ),
            (
                Postgres,
                "insert into t (id) values (1) on conflict (id) do update set (a, b) = (1, 2)",
            ),
            (
                Postgres,
                "insert into t (id) select count(*) from u where id in (1, 2) returning (id)",
            ),
            (
                Postgres,
                "update t set a = coalesce(b, 1) where (id = 1) and not exists (select 1)",
            ),
            (Postgres, "copy t (a, b) from stdin"),
            (
                Mysql,
                "insert ignore into `t` (id) values (1) on duplicate key update a = values(a)",
            ),
            (Mysql, "replace t (id) values (1)"),
            (Sqlite, "insert or replace into t (id) values (1)"),
            (
                Oracle,
                "merge into t using (select 1 id from dual) u on (t.id = u.id) \
                      when not matched then insert (id) values (u.id)",
            ),
        ] {
            assert!(!write_calls_unknown(sql, kind), "{kind:?}: {sql}");
        }
    }

    #[test]
    fn a_name_that_could_be_a_function_is_told() {
        let name = |sql: &str| possible_call(sql, DatabaseKind::Oracle);
        let document = "select * from orders o, json_table(doc, '$' columns (a number path '$'))";
        assert_eq!(name(document).as_deref(), Some("doc"));
        let qualified = document.replace("(doc", "(o.doc");
        assert_eq!(classify(&qualified, DatabaseKind::Oracle), Read);
        for sql in [
            &qualified,
            "delete from t",
            "select f(1) from t",
            "select 1; select 2",
        ] {
            assert_eq!(name(sql), None, "{sql}");
        }
        assert_eq!(
            name("select kit.wipe from dual").as_deref(),
            Some("kit.wipe")
        );
        assert_eq!(possible_call(document, DatabaseKind::Postgres), None);
    }
}
