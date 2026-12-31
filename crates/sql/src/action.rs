//! What a statement does, in a few words of Querent: `delete EVERY ROW of “customers”`. A person
//! decides by them, and whoever has written the statement may want to mislead. So the words name
//! what really happens, also behind `with`, or say that Querent can't read it. They never repeat
//! the statement, and of its names they repeat only what can't be taken for something else.

use std::ops::Range;

use querent_core::DatabaseKind;

use crate::{
    Dialect,
    token::{Kind, Lexer, Token},
    unlimited::is_limited,
};

/// Characters of each part of a name.
const NAME: usize = 20;
/// Names of one action that are written out.
const NAMES: usize = 3;
/// The same for the columns of an update.
const COLUMNS: usize = 3;
/// Characters of each column.
const COLUMN: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub text: String,
    /// It has no condition that looks at the table.
    pub every_row: bool,
    /// 0 for what destroys most. Whoever has room for a few actions only shows these first.
    pub rank: u8,
    /// The last part of each name that it changes, as the database compares them.
    pub(crate) targets: Vec<String>,
}

const DESTROYS: u8 = 0;
const UNREADABLE: u8 = 1;
const RIGHTS: u8 = 2;
const REMOVES: u8 = 3;
const CHANGES: u8 = 4;
const ADDS: u8 = 5;
/// Whoever creates something doesn't change what has its name already.
pub(crate) const ADDS_OBJECT: u8 = ADDS;
const SETS: u8 = 6;

/// Behind a condition that isn't a plain one: `id + 0 = id` looks like one and is true for all.
const MAYBE_ALL: &str = ", MAYBE ALL";

/// What stands for a statement that isn't understood.
pub const UNKNOWN: &str = "run something that Querent can't read";

impl Action {
    fn new(text: impl Into<String>, rank: u8) -> Self {
        Self {
            text: text.into(),
            every_row: false,
            rank,
            targets: Vec::new(),
        }
    }

    pub(crate) fn unknown() -> Self {
        Self::new(UNKNOWN, UNREADABLE)
    }
}

/// Everything that a statement changes. `None` when a part of it isn't understood. What its
/// functions and the triggers of its tables do can't be seen here.
pub fn actions(statement: &str, kind: DatabaseKind) -> Option<Vec<Action>> {
    let found = match Dialect::of(kind) {
        Some(dialect) => Reader::new(statement, dialect).statement()?,
        None => vec![command(statement)?],
    };
    (!found.is_empty()).then_some(found)
}

/// The first word of a statement in small letters. Empty when that is no plain word.
pub fn first_word(statement: &str, kind: DatabaseKind) -> String {
    match Dialect::of(kind) {
        Some(dialect) => Reader::new(statement, dialect).word(0).to_owned(),
        None => {
            let first = statement.split_ascii_whitespace().next();
            first.unwrap_or_default().to_ascii_lowercase()
        }
    }
}

/// `a.b` becomes `“a.b”`. Blanks, signs and foreign letters become `?`, because a name can be a
/// whole sentence, or look like another one.
fn quoted<S: AsRef<str>>(parts: &[S]) -> String {
    // What counts is the end: the table, and the schema it is in.
    let last = &parts[parts.len().saturating_sub(2)..];
    let last: Vec<String> = last.iter().map(|part| plain(part.as_ref(), NAME)).collect();
    format!("\u{201c}{}\u{201d}", last.join("."))
}

fn plain(name: &str, limit: usize) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#' | '-');
    let mut shown: String = name
        .chars()
        .take(limit)
        .map(|c| if is_plain(c) || is_latin(c) { c } else { '?' })
        .collect();
    if name.chars().nth(limit).is_some() {
        shown.push('…');
    }
    shown
}

/// Letters with marks, such as those of Turkish, French or Polish.
fn is_latin(c: char) -> bool {
    c.is_alphabetic() && c < '\u{250}'
}

fn list(names: &[Vec<String>]) -> String {
    let mut text: Vec<String> = names.iter().take(NAMES).map(|name| quoted(name)).collect();
    if names.len() > NAMES {
        text.push(format!("{} more", names.len() - NAMES));
    }
    text.join(", ")
}

/// One command of Redis.
fn command(statement: &str) -> Option<Action> {
    let mut words = statement.split_ascii_whitespace();
    let name = words.next()?.to_ascii_uppercase();
    let is_known = name.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if !is_known || crate::redis::classify(statement) != querent_core::StatementClass::Write {
        return None;
    }
    if ["FLUSHALL", "FLUSHDB"].contains(&&*name) {
        return Some(Action::new("delete EVERY KEY", DESTROYS));
    }
    let key = words.next().map(|key| vec![key.to_owned()]);
    let removes = ["DEL", "UNLINK", "GETDEL", "RENAME", "RESTORE", "SWAPDB"].contains(&&*name);
    let on = key.map_or(String::new(), |key| format!(" on {}", quoted(&key)));
    let more = match words.count() {
        more if more > 0 && matches!(&*name, "DEL" | "UNLINK") => format!(" and {more} more keys"),
        _ => String::new(),
    };
    let rank = if removes { REMOVES } else { CHANGES };
    Some(Action::new(format!("run {name}{on}{more}"), rank))
}

pub(crate) struct Reader<'a> {
    text: &'a str,
    dialect: Dialect,
    tokens: Vec<Token>,
    /// In small letters. Empty for what is no plain word.
    words: Vec<String>,
}

impl<'a> Reader<'a> {
    pub fn new(text: &'a str, dialect: Dialect) -> Self {
        let mut lexer = Lexer::new(text, 0, dialect);
        let mut tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
            .filter(|token| !token.is_comment())
            .collect();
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
        }
    }

    pub fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    fn is(&self, at: usize, symbol: u8) -> bool {
        self.tokens.get(at).is_some_and(|token| token.is(symbol))
    }

    fn is_one(&self, at: usize, words: &[&str]) -> bool {
        words.contains(&self.word(at))
    }

    fn statement(&self) -> Option<Vec<Action>> {
        // A block, or several statements in one.
        if self.tokens.iter().any(|token| token.is(b';')) && self.word(0) != "create" {
            return None;
        }
        let one = |text: &str, rank| Some(vec![Action::new(text, rank)]);
        match (self.word(0), self.dialect) {
            ("insert" | "update" | "delete" | "merge" | "with" | "replace", _) => self.rows(),
            ("truncate", _) => {
                let at = 1 + usize::from(self.word(1) == "table");
                let at = at + usize::from(self.word(at) == "only");
                let (names, _) = self.names(at)?;
                Some(vec![Action {
                    text: format!("delete EVERY ROW of {}", list(&names)),
                    every_row: true,
                    rank: DESTROYS,
                    targets: self.targets(&names),
                }])
            }
            ("create" | "alter" | "drop", _) => self.object(),
            ("grant" | "revoke", _) => one("change who may do what", RIGHTS),
            ("reassign", Dialect::Postgres) => one("change who owns objects", RIGHTS),
            ("rename", Dialect::Mysql | Dialect::Oracle) => one("rename tables", CHANGES),
            ("comment", Dialect::Postgres | Dialect::Oracle) => one("change a comment", SETS),
            ("vacuum" | "analyze" | "reindex" | "cluster" | "optimize", _) => {
                one(&format!("run {}", self.word(0)), CHANGES)
            }
            ("refresh", Dialect::Postgres) => one("refresh a materialized view", CHANGES),
            ("set" | "pragma", _) => one("change a setting", SETS),
            _ => None,
        }
    }

    /// Where a name begins at this token: its parts, and what comes after it.
    fn name(&self, mut at: usize) -> Option<(Vec<String>, usize)> {
        let mut parts = Vec::new();
        loop {
            let token = self.tokens.get(at)?;
            let text = &self.text[token.start..token.end];
            parts.push(match token.kind {
                Kind::Word => text.to_owned(),
                Kind::Quoted if text.len() > 2 => text.get(1..text.len() - 1)?.to_owned(),
                _ => return None,
            });
            at += 1;
            if !self.is(at, b'.') {
                break;
            }
            at += 1;
        }
        // A table of another database in Oracle.
        (!self.is(at, b'@')).then_some((parts, at))
    }

    /// `a, b.c, d`
    fn names(&self, mut at: usize) -> Option<(Vec<Vec<String>>, usize)> {
        let mut names = Vec::new();
        loop {
            let (name, after) = self.name(at)?;
            names.push(name);
            at = after;
            // The arguments of a function that is dropped, or the `*` of PostgreSQL.
            if self.is(at, b'(') {
                at = self.behind(at)?;
            } else if self.is(at, b'*') {
                at += 1;
            }
            if !self.is(at, b',') {
                return Some((names, at));
            }
            at += 1;
        }
    }

    fn targets(&self, names: &[Vec<String>]) -> Vec<String> {
        let last = names.iter().filter_map(|name| name.last());
        last.map(|name| name.to_lowercase()).collect()
    }

    /// The token behind the bracket that belongs to this one.
    fn behind(&self, at: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for (offset, token) in self.tokens[at..].iter().enumerate() {
            if token.is(b'(') {
                depth += 1;
            } else if token.is(b')') {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + offset + 1);
                }
            }
        }
        None
    }

    /// Changes of rows, wherever they stand. Every word that can begin one has to be understood,
    /// or nothing is said about the statement.
    fn rows(&self) -> Option<Vec<Action>> {
        const VERBS: [&str; 6] = ["insert", "update", "delete", "merge", "replace", "truncate"];
        let mut actions = Vec::new();
        for at in 0..self.tokens.len() {
            if !self.is_one(at, &VERBS) {
                continue;
            }
            let begins = at == 0 || self.is(at - 1, b'(') || self.is(at - 1, b')');
            if begins && !self.is(at + 1, b'(') {
                actions.push(self.change(at)?);
                continue;
            }
            // `update (`: nothing that this knows.
            let before = at.checked_sub(1)?;
            let is_part = match self.word(at) {
                "update" => self.is_one(before, &["for", "key", "do", "then"]),
                "delete" | "insert" => self.word(before) == "then",
                // A function: `replace(note, 'a', 'b')`.
                "replace" => {
                    self.is(at + 1, b'(')
                        || self.word(before) == "or"
                            && before > 0
                            && self.is_one(before - 1, &["insert", "update"])
                }
                _ => false,
            };
            if !is_part {
                return None;
            }
        }
        if !actions.is_empty() {
            actions.extend(self.calls());
        }
        Some(actions)
    }

    /// Functions that aren't known to compute something and nothing else. One of them can do
    /// anything, whatever the statement around it says: `insert into log values (wipe())`.
    fn calls(&self) -> Option<Action> {
        // Behind these, a name with a bracket is no function.
        const NAMES: &[&str] = &[
            "into",
            "as",
            "table",
            "join",
            "from",
            "update",
            "only",
            "constraint",
            "with",
        ];
        const NO_FUNCTIONS: &[&str] = &[
            "values",
            "in",
            "exists",
            "and",
            "or",
            "not",
            "any",
            "all",
            "some",
            "select",
            "from",
            "as",
            "on",
            "using",
            "set",
            "where",
            "by",
            "over",
            "join",
            "conflict",
            "when",
            "then",
            "else",
            "case",
            "between",
            "like",
            "is",
            "union",
            "except",
            "intersect",
            "minus",
            "having",
            "returning",
            "limit",
            "offset",
            "filter",
            "distinct",
            "row",
            "array",
            "nextval",
        ];
        let mut found: Vec<Vec<String>> = Vec::new();
        let mut at = 0;
        while at < self.tokens.len() {
            let Some((name, after)) = self.name(at) else {
                at += 1;
                continue;
            };
            let before = at.checked_sub(1);
            // `b(c)` in `from a, b(c)`, and `x::numeric(10, 2)`.
            let is_name = before.is_some_and(|before| {
                self.is_one(before, NAMES) || self.is(before, b':') || self.is(before, b')')
            });
            let is_word = name.len() == 1 && self.is_one(at, NO_FUNCTIONS);
            let is_known = name.len() == 1 && self.dialect.only_computes(self.word(at));
            if self.is(after, b'(')
                && !is_name
                && !is_word
                && !is_known
                && !self.is_columns(before)
                && !found.contains(&name)
            {
                found.push(name);
            }
            at = after;
        }
        (!found.is_empty()).then(|| {
            let what = match found.len() {
                1 => "call the function",
                _ => "call the functions",
            };
            Action::new(format!("{what} {}", list(&found)), UNREADABLE)
        })
    }

    /// Whether a name behind this token stands behind a table, such as `x` in `from a x (b)`.
    fn is_columns(&self, before: Option<usize>) -> bool {
        before.is_some_and(|before| {
            let is_name = matches!(self.tokens[before].kind, Kind::Quoted | Kind::Word);
            let earlier = before.checked_sub(1);
            is_name && earlier.is_some_and(|at| self.is_one(at, &["from", "join", "using"]))
        })
    }

    fn change(&self, at: usize) -> Option<Action> {
        const MODIFIERS: [&str; 5] = [
            "low_priority",
            "high_priority",
            "delayed",
            "quick",
            "ignore",
        ];
        let verb = self.word(at);
        let mut next = at + 1;
        while self.is_one(next, &MODIFIERS) {
            next += 1;
        }
        // `insert or replace`, `update or fail`
        let mut replaces = verb == "replace";
        if self.word(next) == "or" {
            replaces |= self.word(next + 1) == "replace";
            next += 2;
        }
        match verb {
            "insert" | "replace" => {
                if self.word(next) == "into" {
                    next += 1;
                } else if self.dialect != Dialect::Mysql {
                    // `insert all` in Oracle writes into several.
                    return None;
                }
                let (name, _) = self.name(next)?;
                let updates = (next..self.tokens.len())
                    .any(|at| self.word(at) == "update" && self.is_one(at - 1, &["do", "key"]));
                let what = match (replaces, updates) {
                    (true, _) => "insert or replace rows of",
                    (false, true) => "insert or update rows of",
                    (false, false) => "insert into",
                };
                let rank = if replaces || updates { CHANGES } else { ADDS };
                Some(self.action(what, name, "", rank))
            }
            "merge" => {
                let (name, _) = self.name(next + usize::from(self.word(next) == "into"))?;
                let deletes = (next..self.tokens.len()).any(|at| self.word(at) == "delete");
                let (what, rank) = match deletes {
                    true => ("insert, update or delete rows of", REMOVES),
                    false => ("insert or update rows of", CHANGES),
                };
                Some(self.action(what, name, "", rank))
            }
            "delete" => {
                if self.word(next) == "from" {
                    next += 1;
                } else if self.dialect != Dialect::Oracle {
                    return Some(several("delete"));
                }
                next += usize::from(self.word(next) == "only");
                let (name, after) = self.name(next)?;
                if self.is(after, b',') {
                    return Some(several("delete"));
                }
                let own = self.own_names(&name, after, &["where", "using", "returning", "limit"]);
                let joins = self.joins(after, "using");
                Some(if self.is_every(at, &own) {
                    self.action("delete EVERY ROW of", name, "", DESTROYS)
                } else if self.is_narrow(at, &own, joins) {
                    self.action("delete rows of", name, "", REMOVES)
                } else {
                    self.action("delete rows of", name, MAYBE_ALL, REMOVES)
                })
            }
            "update" => {
                next += usize::from(self.word(next) == "only");
                let (name, after) = self.name(next)?;
                let set = self.set_behind_alias(after);
                let Some(set) = set else {
                    // `update a, b set`, `update a join b on ... set`
                    return (self.dialect == Dialect::Mysql).then(|| several("update"));
                };
                let own = self.own_names(&name, after, &["set"]);
                let mut more = self.columns(set + 1);
                Some(if self.is_every(at, &own) {
                    self.action("update EVERY ROW of", name, &more, DESTROYS)
                } else {
                    if !self.is_narrow(at, &own, self.joins(set, "from")) {
                        more += MAYBE_ALL;
                    }
                    self.action("update rows of", name, &more, CHANGES)
                })
            }
            _ => None,
        }
    }

    fn action(&self, what: &str, name: Vec<String>, more: &str, rank: u8) -> Action {
        let names = [name];
        Action {
            text: format!("{what} {}{more}", list(&names)),
            every_row: what.contains("EVERY"),
            rank,
            targets: self.targets(&names),
        }
    }

    /// The `set` of an update that changes one table, which can have a short name.
    fn set_behind_alias(&self, mut at: usize) -> Option<usize> {
        at += usize::from(self.is(at, b'*'));
        at += usize::from(self.word(at) == "as");
        if self.word(at) == "set" {
            return Some(at);
        }
        (self.word(at + 1) == "set" && self.name(at).is_some()).then_some(at + 1)
    }

    /// ` (note, id)`: what comes last in a long list is easy to miss.
    fn columns(&self, start: usize) -> String {
        let mut names = Vec::new();
        let mut depth = 0_usize;
        let mut begins = true;
        for at in start..self.tokens.len() {
            if self.is(at, b'(') {
                depth += 1;
            } else if self.is(at, b')') {
                match depth.checked_sub(1) {
                    Some(less) => depth = less,
                    None => break,
                }
            } else if depth == 0 && self.is_one(at, &["where", "from", "returning", "limit"]) {
                break;
            } else if depth == 0 && self.is(at, b',') {
                begins = true;
                continue;
            }
            if begins {
                // `(a, b) = (select ...)` has no name here.
                let column = self.name(at).and_then(|(parts, _)| parts.last().cloned());
                names.push(column);
            }
            begins = false;
        }
        let known: Option<Vec<String>> = names.into_iter().collect();
        let Some(names) = known.filter(|names| !names.is_empty()) else {
            return String::new();
        };
        let mut shown: Vec<String> = names
            .iter()
            .take(COLUMNS)
            .map(|name| plain(name, COLUMN))
            .collect();
        if names.len() > COLUMNS {
            shown.push(format!("{} more", names.len() - COLUMNS));
        }
        format!(" ({})", shown.join(", "))
    }

    /// What stands in front of the columns of a table: its name, or the short one behind it.
    fn own_names(&self, name: &[String], mut after: usize, ends: &[&str]) -> Vec<String> {
        after += usize::from(self.is(after, b'*'));
        after += usize::from(self.word(after) == "as");
        let mut own = self.targets(&[name.to_vec()]);
        if !self.is_one(after, ends)
            && let Some((alias, _)) = self.name(after)
        {
            own.extend(self.targets(&[alias]));
        }
        own
    }

    /// Whether other tables have a say in which rows are meant.
    fn joins(&self, start: usize, word: &str) -> bool {
        let mut depth = 0_usize;
        for at in start..self.tokens.len() {
            if self.is(at, b'(') {
                depth += 1;
            } else if self.is(at, b')') {
                match depth.checked_sub(1) {
                    Some(less) => depth = less,
                    None => break,
                }
            } else if depth == 0 && self.word(at) == word {
                return true;
            }
        }
        false
    }

    /// Whether an `update` or `delete` at this token has no condition, or one that looks at no
    /// column of its table, such as `where 1 = 1` or `where exists (select 1 from b)`. `own` are
    /// the names of that table.
    fn is_every(&self, at: usize, own: &[String]) -> bool {
        let is = |offset: usize, wanted: &str| self.word(at + offset) == wanted;
        if !is_limited(&self.tokens[at..], &is, self.dialect) {
            return true;
        }
        const NO_COLUMN: [&str; 14] = [
            "true", "false", "null", "not", "and", "or", "is", "in", "between", "like", "exists",
            "xor", "any", "all",
        ];
        // For each open bracket, whether it is one around a query.
        let mut queries: Vec<bool> = Vec::new();
        let mut is_inside = false;
        let mut next = at;
        while next < self.tokens.len() {
            if self.is(next, b'(') {
                let query = self.is_one(next + 1, &["select", "with", "values", "table"]);
                queries.push(query);
            } else if self.is(next, b')') {
                if queries.pop().is_none() {
                    break;
                }
            } else if !is_inside {
                if queries.is_empty() && self.word(next) == "limit" {
                    return false;
                }
                is_inside = queries.is_empty() && self.word(next) == "where";
            } else if !self.is_one(next, &NO_COLUMN)
                && let Some((parts, after)) = self.name(next)
            {
                let is_call = self.is(after, b'(');
                let is_own = match &parts[..] {
                    [.., table, _] => own.contains(&table.to_lowercase()),
                    // A column inside of a query is taken for one of that query.
                    _ => !queries.contains(&true),
                };
                if is_own && !is_call {
                    return false;
                }
                next = after;
                continue;
            }
            next += 1;
        }
        true
    }

    /// Whether a part of the condition compares a column with a value, as in `id = 5` or `id in (1,
    /// 2)`, and everything else can only make it narrower. Whoever reads that knows what is meant.
    fn is_narrow(&self, at: usize, own: &[String], joins: bool) -> bool {
        let mut depth = 0_usize;
        let mut start = None;
        let mut end = self.tokens.len();
        let mut parts = Vec::new();
        for next in at..self.tokens.len() {
            if self.is(next, b'(') {
                depth += 1;
            } else if self.is(next, b')') {
                match depth.checked_sub(1) {
                    Some(less) => depth = less,
                    None => {
                        end = next;
                        break;
                    }
                }
            } else if depth > 0 {
            } else if let Some(from) = start {
                match self.word(next) {
                    "or" | "xor" => return false,
                    "and" => {
                        parts.push(from..next);
                        start = Some(next + 1);
                    }
                    "returning" | "limit" | "order" => {
                        end = next;
                        break;
                    }
                    _ => {}
                }
            } else if self.word(next) == "where" {
                start = Some(next + 1);
            }
        }
        let Some(from) = start else {
            return false;
        };
        parts.push(from..end);
        parts
            .into_iter()
            .any(|part| self.compares_with_a_value(part, own, joins))
    }

    /// With other tables next to this one, a column needs the name of this one in front.
    fn compares_with_a_value(&self, part: Range<usize>, own: &[String], joins: bool) -> bool {
        let is_own = |parts: &[String]| match parts {
            [.., table, _] => own.contains(&table.to_lowercase()),
            _ => !joins,
        };
        let is_value = |at: usize| {
            self.tokens.get(at).is_some_and(|token| {
                let text = &self.text[token.start..token.end];
                match token.kind {
                    // In MySQL, every text that is no number equals 0.
                    Kind::Number => {
                        self.dialect != Dialect::Mysql
                            || text.bytes().any(|byte| matches!(byte, b'1'..=b'9'))
                    }
                    Kind::String => true,
                    _ => false,
                }
            })
        };
        if is_value(part.start) && self.is(part.start + 1, b'=') {
            let column = self.name(part.start + 2);
            return column.is_some_and(|(parts, after)| after == part.end && is_own(&parts));
        }
        let Some((parts, after)) = self.name(part.start) else {
            return false;
        };
        if !is_own(&parts) {
            return false;
        }
        if self.is(after, b'=') {
            return is_value(after + 1) && after + 2 == part.end;
        }
        self.word(after) == "in"
            && self.is(after + 1, b'(')
            && self.behind(after + 1) == Some(part.end)
            && (after + 2..part.end - 1).all(|at| is_value(at) || self.is(at, b','))
    }

    /// `create`, `alter` and `drop`.
    fn object(&self) -> Option<Vec<Action>> {
        const MODIFIERS: [&str; 22] = [
            "or",
            "replace",
            "temporary",
            "temp",
            "unlogged",
            "global",
            "local",
            "unique",
            "bitmap",
            "fulltext",
            "spatial",
            "clustered",
            "private",
            "public",
            "force",
            "editionable",
            "noneditionable",
            "online",
            "offline",
            "algorithm",
            "recursive",
            "constraint",
        ];
        const OBJECTS: [&str; 34] = [
            "table",
            "index",
            "view",
            "schema",
            "database",
            "function",
            "procedure",
            "trigger",
            "type",
            "sequence",
            "domain",
            "extension",
            "role",
            "user",
            "group",
            "rule",
            "policy",
            "server",
            "event",
            "tablespace",
            "synonym",
            "package",
            "aggregate",
            "operator",
            "collation",
            "statistics",
            "publication",
            "subscription",
            "language",
            "cast",
            "routine",
            "profile",
            "directory",
            "system",
        ];
        let verb = self.word(0);
        let mut at = 1;
        while self.is_one(at, &MODIFIERS) {
            at += 1;
        }
        let mut before = String::new();
        if self.is_one(at, &["materialized", "virtual", "foreign", "event"])
            && self.is_one(at + 1, &["view", "table", "trigger"])
        {
            before = format!("{} ", self.word(at));
            at += 1;
        }
        let object = self.word(at);
        if object == "session" || !OBJECTS.contains(&object) {
            return Some(vec![Action::new(
                format!("{verb} something that Querent can't read"),
                UNREADABLE,
            )]);
        }
        at += 1;
        at += usize::from(object == "package" && self.word(at) == "body");
        while self.is_one(
            at,
            &["concurrently", "if", "not", "exists", "only", "ignore"],
        ) {
            at += 1;
        }
        let whole = self.tokens.len();
        let has = |word: &str| (at..whole).any(|at| self.word(at) == word);
        let mut rank = match (verb, object) {
            ("drop", _) => DESTROYS,
            (_, "role" | "user" | "group" | "policy" | "system") => RIGHTS,
            ("alter", _) => CHANGES,
            _ => ADDS,
        };
        let named = match verb {
            "drop" => self.names(at),
            _ => self.name(at).map(|(name, after)| (vec![name], after)),
        };
        let Some((names, after)) = named else {
            return Some(vec![Action::new(
                format!("{verb} a {before}{object}"),
                rank,
            )]);
        };
        let mut text = format!("{verb} {before}{object} {}", list(&names));
        if verb == "drop" && has("cascade") {
            text += " with everything that needs it";
        } else if verb == "alter" && (after..whole).any(|at| self.word(at) == "drop") {
            text += " and drop a part of it";
            rank = REMOVES;
        } else if verb == "create"
            && object == "table"
            && self.word(1) == "or"
            && self.word(2) == "replace"
        {
            text = format!("replace table {} by a new one", list(&names));
            rank = DESTROYS;
        } else if verb == "create" && self.is_one(after, &["on"]) {
            // The table of an index in PostgreSQL has a word in front of it only rarely.
            let (table, _) = self.name(after + 1 + usize::from(self.word(after + 1) == "only"))?;
            text += &format!(" on {}", quoted(&table));
        }
        let action = Action {
            text,
            every_row: false,
            rank,
            targets: self.targets(&names),
        };
        // `create table a as select wipe()`
        let calls = (verb == "create" && object == "table" && has("select"))
            .then(|| self.calls())
            .flatten();
        Some([Some(action), calls].into_iter().flatten().collect())
    }

    /// Names that stand for something else after this statement: a view, a synonym, a temporary
    /// table, or what was renamed. `None` when nobody can tell which.
    pub fn new_names(&self) -> Option<Vec<String>> {
        let whole = self.tokens.len();
        if let Some(rename) = (0..whole).find(|at| self.word(*at) == "rename") {
            let new = (rename..whole).filter(|at| self.is_one(*at, &["to", "as"]));
            let new: Option<Vec<_>> = new.map(|at| Some(self.name(at + 1)?.0)).collect();
            let new = new.filter(|new| !new.is_empty())?;
            return Some(self.targets(&new));
        }
        const STANDS_FOR_OTHERS: [&str; 5] = ["view", "synonym", "temporary", "temp", "rule"];
        let is_other = self.word(0) == "create"
            && (1..whole.min(6)).any(|at| self.is_one(at, &STANDS_FOR_OTHERS));
        if !is_other {
            return Some(Vec::new());
        }
        let created = self.object()?.into_iter().next()?.targets;
        (!created.is_empty()).then_some(created)
    }
}

/// A join in MySQL can change the rows of each of its tables.
fn several(verb: &str) -> Action {
    Action::new(
        format!("{verb} rows of several tables that Querent can't name"),
        UNREADABLE,
    )
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;

    fn read(statement: &str, kind: DatabaseKind) -> String {
        match actions(statement, kind) {
            Some(actions) => {
                let texts: Vec<String> = actions.into_iter().map(|action| action.text).collect();
                texts.join(" + ")
            }
            None => "?".to_owned(),
        }
    }

    #[test]
    fn the_words_name_what_really_happens_and_to_what() {
        for (statement, expected) in [
            (
                "insert into log (a, b) values (wipe(), lower('x'))",
                "insert into “log” + call the function “wipe”",
            ),
            (
                "update a set b = x.f(1) + \"g\"(2) where id = 1",
                "update rows of “a” (b) + call the functions “x.f”, “g”",
            ),
            (
                "insert into a (b) select cast(c as numeric(10, 2)) from (values (1)) as d (c)",
                "insert into “a”",
            ),
            (
                "with r (n) as (select 1) insert into a select coalesce(n, 1)::varchar(5) from r",
                "insert into “a”",
            ),
            (
                "create table a as select wipe()",
                "create table “a” + call the function “wipe”",
            ),
            ("create table a (b varchar(5))", "create table “a”"),
            ("delete from customers", "delete EVERY ROW of “customers”"),
            (
                "delete from a where exists (select 1 from b)",
                "delete EVERY ROW of “a”",
            ),
            (
                "delete from a where now() > '2000-01-01'",
                "delete EVERY ROW of “a”",
            ),
            (
                "delete from a using (select 1) x(y) where x.y = 1",
                "delete EVERY ROW of “a”",
            ),
            (
                "delete from a o using b where b.id = o.id",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a where exists (select 1 from b where b.id = a.id)",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a where id in (select id from b)",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "update a set b = 1 from c where c.id = a.id",
                "update rows of “a” (b), MAYBE ALL",
            ),
            (
                "with recent as (select 1), x as (select 1) delete from orders where id + 0 = id",
                "delete rows of “orders”, MAYBE ALL",
            ),
            (
                "with gone as (delete from a returning *) insert into b select * from gone",
                "delete EVERY ROW of “a” + insert into “b”",
            ),
            (
                "update only shop.orders o set note = 'a', total = (select 1), id = 0 where id = 1",
                "update rows of “shop.orders” (note, total, id)",
            ),
            ("delete from a where 1 = 1", "delete EVERY ROW of “a”"),
            ("delete from a where id = 5 and b", "delete rows of “a”"),
            ("delete from a where 'x' = a.id", "delete rows of “a”"),
            ("delete from a where id in (1, 'b')", "delete rows of “a”"),
            (
                "delete from a where id = 5 or b",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a where not id = 5",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a where id > 0",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a where id = id",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a where (id = 5) = true",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a using b where b.id = 5 and a.id = a.id",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a using b where c = 5 and a.id = a.id",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                "delete from a using b where a.c = 5 and a.id = b.id",
                "delete rows of “a”",
            ),
            (
                "delete from a where (true or not false)",
                "delete EVERY ROW of “a”",
            ),
            (
                "update a set b = 1 where 'x' = 'x'",
                "update EVERY ROW of “a” (b)",
            ),
            (
                "insert into a values (1) on conflict (id) do update set b = 1",
                "insert or update rows of “a”",
            ),
            (
                "merge into a using b on a.id = b.id when matched then delete",
                "insert, update or delete rows of “a”",
            ),
            (
                "truncate a, b, c, d, e",
                "delete EVERY ROW of “a”, “b”, “c”, 2 more",
            ),
            (
                "drop table if exists a, s.b cascade",
                "drop table “a”, “s.b” with everything that needs it",
            ),
            ("drop function f(int, text), g", "drop function “f”, “g”"),
            (
                "alter table a add b int, drop column c",
                "alter table “a” and drop a part of it",
            ),
            (
                "create unique index concurrently i on only t (a)",
                "create index “i” on “t”",
            ),
            (
                "create materialized view v as select 1",
                "create materialized view “v”",
            ),
            ("grant all on a to public", "change who may do what"),
            (
                "drop table \"nothing. This only shows the orders of today, all is well\"",
                "drop table “nothing??This?only?s…”",
            ),
            ("drop table \"\u{430}bc\"", "drop table “?bc”"),
            (
                "drop owned by app",
                "drop something that Querent can't read",
            ),
        ] {
            assert_eq!(read(statement, Postgres), expected, "{statement}");
        }
        for (kind, statement, expected) in [
            (
                Mysql,
                "delete a from a join b",
                "delete rows of several tables that Querent can't name",
            ),
            (
                Mysql,
                "update a, b set a.x = 1",
                "update rows of several tables that Querent can't name",
            ),
            (
                Mysql,
                "delete from a limit 5",
                "delete rows of “a”, MAYBE ALL",
            ),
            (
                Mysql,
                "replace into a values (1)",
                "insert or replace rows of “a”",
            ),
            (
                Mysql,
                "update a set b = replace(b, 'x', 'y') where c = 1",
                "update rows of “a” (b)",
            ),
            (
                Mysql,
                "create or replace table a (b int)",
                "replace table “a” by a new one",
            ),
            (
                Mysql,
                "delete from a where name = 0",
                "delete rows of “a”, MAYBE ALL",
            ),
            (Mysql, "delete from a where id = 10", "delete rows of “a”"),
            (Oracle, "delete orders", "delete EVERY ROW of “orders”"),
            (
                Sqlite,
                "insert or replace into a values (1)",
                "insert or replace rows of “a”",
            ),
            (Redis, "flushall", "delete EVERY KEY"),
            (Redis, "del a b c", "run DEL on “a” and 2 more keys"),
            (Redis, "set a 1", "run SET on “a”"),
        ] {
            assert_eq!(read(statement, kind), expected, "{statement}");
        }
    }

    #[test]
    fn what_is_not_understood_gets_no_words_that_sound_harmless() {
        for (kind, statement) in [
            (Postgres, "do $$ begin delete from a; end $$"),
            (Postgres, "call p()"),
            (Postgres, "select wipe()"),
            (Postgres, "explain analyze delete from a"),
            (Postgres, "copy a from program 'x'"),
            (Postgres, "with a as (select 1) select wipe() from a"),
            (Oracle, "begin delete from a; end;"),
            (
                Oracle,
                "insert all into a values (1) into b values (2) select 1 from dual",
            ),
            (Oracle, "delete from a@other where id = 1"),
            (Mysql, "/*! delete from a */"),
            (Redis, "eval 'x' 0"),
            (Redis, "\"del\" a"),
            (Postgres, ""),
        ] {
            assert_eq!(read(statement, kind), "?", "{statement}");
        }
    }

    #[test]
    fn what_destroys_most_has_the_lowest_rank() {
        let rank = |statement| actions(statement, Postgres).unwrap()[0].rank;
        let order = [
            "drop table a",
            "grant all on a to public",
            "alter table a drop b",
            "update a set b = 1 where c = 1",
            "create table a (b int)",
        ];
        assert!(order.map(rank).is_sorted_by(|a, b| a < b));
        assert_eq!(rank("delete from a"), rank("truncate a"));
        assert!(rank("delete from a") < rank("delete from a where b = 1"));
    }

    #[test]
    fn new_names_for_old_things_are_known() {
        let names = |statement| Reader::new(statement, Dialect::Postgres).new_names();
        assert_eq!(
            names("create view Orders as select * from a").unwrap(),
            ["orders"]
        );
        assert_eq!(names("create temp table s.x (a int)").unwrap(), ["x"]);
        assert_eq!(names("alter table a rename to b").unwrap(), ["b"]);
        assert_eq!(names("create table a (b int)").unwrap(), [""; 0]);
        assert_eq!(names("alter table a rename b"), None);
    }
}
