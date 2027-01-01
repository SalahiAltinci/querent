//! What a statement does, in a few words of Querent: `delete 2 rows of “customers”`. A person
//! decides by them, and whoever has written the statement may want to mislead.
//!
//! A statement of which every token is explained (`strict.rs`) and whose names are what they look
//! like (`world.rs`) gets plain words. Any other one gets the best words that can be found, and
//! `MAYBE MORE` behind them. The words never repeat the statement, and of its names they repeat
//! only what can't be taken for something else.

use querent_core::{ChangedRows, DatabaseKind, Effect};

use crate::{
    Dialect, StatementPlace, place,
    strict::{self, Conflict, Part, Rows, Strict, What},
    token::{Kind, Lexer, Token},
    unlimited::is_limited,
    world::{Found, World},
};

/// Characters of each part of a name. Of a longer one, the beginning and the end are shown.
const NAME: usize = 20;
/// Names of one action that are written out.
pub(crate) const NAMES: usize = 3;
/// The same for the columns of an update.
const COLUMNS: usize = 3;
/// Characters of each column.
const COLUMN: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Action {
    pub effect: Effect,
    /// The last part of each name that it changes, as the database compares them.
    pub targets: Vec<String>,
    /// There are more names than its words show.
    pub is_cut: bool,
}

const DESTROYS: u8 = 0;
const UNREADABLE: u8 = 1;
const RIGHTS: u8 = 2;
const REMOVES: u8 = 3;
const CHANGES_ROWS: u8 = 4;
const CHANGES: u8 = 5;
const ADDS: u8 = 6;
const SETS: u8 = 7;

/// What stands for a statement that isn't understood.
const UNKNOWN: &str = "run something that Querent can't read";
/// The reason when only a part isn't.
const UNREAD: &str = "Querent doesn't understand all of the statement";
/// Reasons of one statement that are written out.
const REASONS: usize = 3;

impl Action {
    fn new(text: impl Into<String>, rank: u8) -> Self {
        Self {
            effect: Effect {
                what: text.into(),
                rows: None,
                of: String::new(),
                rank,
                maybe_more: false,
                why: Vec::new(),
            },
            targets: Vec::new(),
            is_cut: false,
        }
    }

    /// `delete … of “orders”`
    fn rows(what: &str, of: String, rows: Option<ChangedRows>, rank: u8) -> Self {
        let mut action = Self::new(what, rank);
        action.effect.of = of;
        action.effect.rows = rows;
        action
    }

    pub fn unknown() -> Self {
        Self::new(UNKNOWN, UNREADABLE)
    }

    pub fn is_unknown(&self) -> bool {
        self.effect.what == UNKNOWN
    }
}

/// Whether the user has to see this before they agree, also when there is little room. It doesn't
/// depend on the number of rows: a request is refused when there is no room, and the agent could
/// learn from that how many rows a condition means.
pub(crate) fn needs_room(effect: &Effect) -> bool {
    effect.rank <= CHANGES_ROWS || effect.maybe_more
}

/// How many rows an effect may have changed, if the user has seen a number.
pub fn most_rows(effects: &[Effect]) -> Option<u64> {
    let mut changes = effects.iter();
    // Of an `insert`, the number is in its text, and MySQL counts a row that it updates twice.
    changes.find_map(|effect| match (&*effect.what, effect.rows) {
        ("update" | "delete", Some(ChangedRows::Some(rows))) => Some(rows),
        _ => None,
    })
}

/// How to find out which rows an `update` or `delete` means. Nothing in these queries runs
/// anything of other people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Count {
    /// Returns their number.
    pub rows: String,
    /// Returns something when there are others.
    pub others: String,
    limit: Option<u64>,
}

/// What is known about one statement.
pub(crate) struct Described {
    pub actions: Vec<Action>,
    pub count: Option<Count>,
    /// A rollback may leave something of it.
    pub may_stay: bool,
}

/// Finds the words for a statement, and tells the world what it changes.
pub(crate) fn describe(statement: &str, kind: DatabaseKind, world: &mut World) -> Described {
    let Some(dialect) = Dialect::of(kind) else {
        return Described {
            actions: vec![command(statement).unwrap_or_else(Action::unknown)],
            count: None,
            may_stay: true,
        };
    };
    if place(statement, kind) == StatementPlace::Setting {
        // Only what can't change the meaning of anything is let through as one.
        return Described {
            actions: vec![Action::new("change a setting", SETS)],
            count: None,
            may_stay: false,
        };
    }
    let reader = Reader::new(statement, dialect);
    let strict = strict::read(statement, dialect);
    let mut count = None;
    let mut may_stay = false;
    let mut actions = if let Some(strict) = &strict {
        let found = world.confirm(strict);
        let mut actions = words(strict, &found, &reader);
        if let What::Update { rows, .. } | What::Delete(rows) = &strict.what
            && found.can_count
            && !rows.is_joined
            // Otherwise it is every row.
            && (rows.condition.is_some() || rows.limit.is_some())
            // Oracle numbers the rows that it has found, so no other ones can be looked for.
            && !(dialect == Dialect::Oracle && reader.words.iter().any(|word| word == "rownum"))
        {
            count = Some(count_of(statement, rows, dialect));
        }
        if !found.functions.is_empty() {
            actions.push(call(&found.functions));
        }
        // Behind a view there can be a table that no rollback reaches.
        may_stay = found.may_stay || dialect == Dialect::Mysql && !found.doubts.is_empty();
        if !found.doubts.is_empty() {
            doubt(&mut actions, &found.doubts);
        }
        world.apply(strict, &found);
        actions
    } else {
        world.apply_unread();
        may_stay |= dialect == Dialect::Mysql;
        let mut actions = reader.statement().unwrap_or_default();
        actions.extend(reader.calls());
        if actions.is_empty()
            || actions
                .iter()
                .all(|one| one.effect.what.starts_with("call "))
        {
            actions.insert(0, Action::unknown());
        }
        // Those words say it already.
        if !actions[0].is_unknown() {
            doubt(&mut actions, &[UNREAD.to_owned()]);
        }
        actions
    };
    // The worst first, in whatever order it was written.
    actions.sort_by_key(|action| action.effect.rank);
    Described {
        actions,
        count,
        may_stay,
    }
}

/// Behind the worst of the actions, where it can't be cut off.
fn doubt(actions: &mut [Action], why: &[String]) {
    if let Some(worst) = actions.iter_mut().min_by_key(|action| action.effect.rank) {
        worst.effect.maybe_more = true;
        worst.effect.why = why.iter().take(REASONS).cloned().collect();
        if why.len() > REASONS {
            let more = why.len() - REASONS;
            worst.effect.why.push(format!("and {more} more reasons"));
        }
        worst.effect.rank = worst.effect.rank.min(UNREADABLE);
    }
}

fn call(functions: &[Vec<String>]) -> Action {
    let what = match functions.len() {
        1 => "call the function",
        _ => "call the functions",
    };
    Action {
        is_cut: functions.len() > NAMES,
        ..Action::new(format!("{what} {}", list(functions)), UNREADABLE)
    }
}

fn count_of(statement: &str, rows: &Rows, dialect: Dialect) -> Count {
    let table = &statement[rows.table.clone()];
    let condition = rows.condition.clone().map(|place| &statement[place]);
    let condition = condition.unwrap_or("1 = 1");
    let (first, end) = match dialect {
        Dialect::Oracle => (" and rownum = 1", ""),
        _ => ("", " limit 1"),
    };
    Count {
        rows: format!("select count(*) from {table} where {condition}"),
        others: format!(
            "select 1 from {table} where case when ({condition}) then 1 else 0 end = 0{first}{end}"
        ),
        limit: rows.limit,
    }
}

impl Count {
    /// Puts what was counted into the words. `None` stands for a query without an answer.
    pub(crate) fn tell(&self, effects: &mut [Effect], rows: Option<u64>, others: Option<bool>) {
        let is_one = |effect: &&mut Effect| matches!(&*effect.what, "update" | "delete");
        let Some(effect) = effects.iter_mut().find(is_one) else {
            return;
        };
        let Some(rows) = rows else {
            return;
        };
        let is_limited = self.limit.is_some_and(|limit| limit < rows);
        effect.rows = Some(match others {
            // It could be all of them, and nobody has seen another one.
            None if rows > 0 => return,
            Some(false) if rows > 0 && !is_limited => ChangedRows::Every,
            _ => ChangedRows::Some(self.limit.map_or(rows, |limit| limit.min(rows))),
        });
        if effect.rows == Some(ChangedRows::Every) {
            effect.rank = DESTROYS;
        }
    }
}

/// The words for a statement that was read completely.
fn words(strict: &Strict, found: &Found, reader: &Reader) -> Vec<Action> {
    let shown = |name: &strict::Name| -> Vec<String> {
        name.iter().map(|part| part.shown.clone()).collect()
    };
    let tables: Vec<Vec<String>> = strict
        .tables
        .iter()
        .map(|table| shown(&table.name))
        .collect();
    let first = tables.first().map_or(String::new(), |name| quoted(name));
    let is_all = |rows: &Rows| rows.condition.is_none() && rows.limit.is_none();
    let mut besides = String::new();
    let mut followers = found.followers.clone();
    // Nothing of the table is left that could follow.
    let is_gone = match &strict.what {
        What::Delete(rows) => is_all(rows),
        What::Drop { .. } | What::Truncate { .. } => true,
        _ => false,
    };
    if !is_gone {
        if found.own_rows_go {
            besides += &format!(" and the rows of {first} below them");
        }
        if found.own_rows_change {
            besides += &format!(" and change the rows of {first} that refer to them");
        }
        // In front, where it can't be one of `2 more`.
        followers.splice(0..0, found.comes_back.clone());
    }
    if !followers.is_empty() {
        besides += &format!(" and what refers to them in {}", list(&followers));
    }
    if found.fires_triggers {
        besides += " with its triggers";
    }
    let maybe_all = |rows: &Rows| match is_all(rows) {
        true => ChangedRows::Every,
        false => ChangedRows::MaybeAll,
    };
    match &strict.what {
        What::Insert {
            rows,
            conflict,
            updated,
        } => {
            let mut others: Vec<Vec<String>> = Vec::new();
            for name in &tables[1..] {
                let is_dual = name.len() == 1 && name[0].eq_ignore_ascii_case("dual");
                if rows.is_none() && !is_dual && !others.contains(name) && *name != tables[0] {
                    others.push(name.clone());
                }
            }
            let from = match others.is_empty() {
                true => String::new(),
                false => format!(" from {}", list(&others)),
            };
            let (into, rank) = match conflict {
                Conflict::None => ("into", ADDS),
                _ => ("of", CHANGES_ROWS),
            };
            let columns = columns_in_brackets(updated.iter().map(|one| Some(&*one.shown)));
            // Keys decide which these are, and nobody has counted them.
            let (collides, rank) = match conflict {
                Conflict::Replace => (" and delete the rows that it collides with", REMOVES),
                _ => ("", rank),
            };
            let of = format!("{into} {first}{columns}{from}{collides}{besides}");
            let rows = rows.map(ChangedRows::Some);
            let what = match (conflict, rows) {
                (Conflict::None, _) | (_, Some(_)) => conflict.verb().to_owned(),
                (_, None) => format!("{} rows", conflict.verb()),
            };
            vec![Action::rows(&what, of, rows, rank)]
        }
        What::Update { columns, rows } => {
            let columns = columns_in_brackets(columns.iter().map(|one| Some(&*one.shown)));
            let rank = if is_all(rows) { DESTROYS } else { CHANGES_ROWS };
            let of = format!("of {first}{columns}{besides}");
            vec![Action::rows("update", of, Some(maybe_all(rows)), rank)]
        }
        What::Delete(rows) => {
            let rank = if is_all(rows) { DESTROYS } else { REMOVES };
            let of = format!("of {first}{besides}");
            vec![Action::rows("delete", of, Some(maybe_all(rows)), rank)]
        }
        What::Truncate { cascade } => {
            let besides = besides.replacen("what refers to them in", "of what refers to it:", 1);
            let more = match (cascade, found.followers.is_empty()) {
                (true, true) => " and of every table that refers to it",
                _ => "",
            };
            let of = format!("of {}{more}{besides}", list(&tables));
            vec![Action {
                is_cut: tables.len() > NAMES,
                ..Action::rows("delete", of, Some(ChangedRows::Every), DESTROYS)
            }]
        }
        What::CreateTable {
            columns,
            is_temporary,
            ..
        } => {
            let temporary = if *is_temporary { "temporary " } else { "" };
            let from = match (columns, tables.len()) {
                (None, 2..) => format!(" from {}", list(&tables[1..])),
                _ => String::new(),
            };
            vec![Action::new(
                format!("create {temporary}table {first}{from}"),
                ADDS,
            )]
        }
        What::CreateIndex(name) => {
            let name = name.as_ref();
            let name = name.map_or(String::new(), |name| format!(" {}", quoted(&shown(name))));
            vec![Action::new(format!("create index{name} on {first}"), ADDS)]
        }
        What::Alter(parts) => alterations(parts, &first, found.new_home.as_deref()),
        What::Drop {
            object,
            names,
            cascade,
        } => {
            let shown: Vec<Vec<String>> = names.iter().map(shown).collect();
            // MySQL never asks whether a schema is empty, and nobody does for a database.
            let has_contents = object == "schema" && (*cascade || reader.dialect == Dialect::Mysql)
                || object == "database"
                || object == "user" && *cascade;
            let more = match (cascade, &**object) {
                _ if has_contents => " with everything in it",
                (true, _) => " with everything that needs it",
                (false, _) => "",
            };
            let besides = besides.replacen("to them", "to it", 1);
            vec![Action {
                is_cut: names.len() > NAMES,
                ..Action::new(
                    format!("drop {object} {}{more}{besides}", list(&shown)),
                    DESTROYS,
                )
            }]
        }
        What::Code {
            words,
            object,
            name,
        } => {
            let on = match first.is_empty() {
                true => String::new(),
                false => format!(" on {first}"),
            };
            let rank = if object == "policy" { RIGHTS } else { ADDS };
            let name = quoted(&shown(name));
            vec![Action::new(format!("{words} {name}{on}"), rank)]
        }
        What::Said(text) => vec![Action::new(text, RIGHTS)],
        What::Care => {
            let word = reader.word(0);
            let on = match tables.is_empty() {
                true => String::new(),
                false => format!(" on {}", list(&tables)),
            };
            vec![Action::new(format!("run {word}{on}"), CHANGES)]
        }
        What::Named(_) | What::Comment | What::Plain => reader
            .statement()
            .unwrap_or_else(|| vec![Action::unknown()]),
    }
}

/// What `alter table` does, with the same kind of change of several columns in one.
/// `home`: the schema that a new name without one means, when it is another one than before.
fn alterations(parts: &[Part], table: &str, home: Option<&str>) -> Vec<Action> {
    // Before the names, behind them, and the rank.
    let mut found: Vec<(&str, String, u8, Vec<Vec<String>>)> = Vec::new();
    let mut single = Vec::new();
    for part in parts {
        let of = format!("of {table}");
        let and = |cascade: &bool| match cascade {
            true => format!("of {table} with everything that needs it"),
            false => format!("of {table}"),
        };
        let (what, behind, rank, name) = match part {
            Part::AddColumn(name) => ("add column", format!("to {table}"), ADDS, name),
            Part::DropColumn(name, cascade) => ("drop column", and(cascade), REMOVES, name),
            Part::ChangeColumn(name) => ("change column", of, CHANGES, name),
            Part::SetDefault(name) => ("change the default of column", of, CHANGES, name),
            Part::ChangeType(name) => ("change the type of column", of, CHANGES_ROWS, name),
            Part::ChangeValues(name) => ("change the VALUES of column", of, DESTROYS, name),
            Part::DropConstraint(Some(name), cascade) => {
                ("drop constraint", and(cascade), CHANGES, name)
            }
            Part::DropIndex(Some(name)) => ("drop index", of, CHANGES, name),
            Part::DropPartition(name) => ("drop partition", of, DESTROYS, name),
            other => {
                single.push(alteration(other, table, home));
                continue;
            }
        };
        let name = vec![name.shown.clone()];
        match found
            .iter_mut()
            .find(|one| (one.0, &one.1) == (what, &behind))
        {
            Some((.., names)) => names.push(name),
            None => found.push((what, behind, rank, vec![name])),
        }
    }
    let found = found.into_iter().map(|(what, behind, rank, names)| Action {
        is_cut: names.len() > NAMES,
        ..Action::new(format!("{what} {} {behind}", list(&names)), rank)
    });
    found.chain(single).collect()
}

fn alteration(part: &Part, table: &str, home: Option<&str>) -> Action {
    let switch = |what: &str, is_on: bool| {
        let to = if is_on { "on" } else { "OFF" };
        Action::new(format!("switch {what} of {table} {to}"), RIGHTS)
    };
    match part {
        Part::RenameColumn(old, new) => {
            let (old, new) = (quoted(&[&old.shown]), quoted(&[&new.shown]));
            Action::new(format!("rename column {old} of {table} to {new}"), CHANGES)
        }
        Part::Rename(new) => {
            let home = home.filter(|_| new.len() == 1).into_iter();
            let new: Vec<&str> = home.chain(new.iter().map(|part| &*part.shown)).collect();
            let new = quoted(&new);
            Action::new(format!("rename table {table} to {new}"), CHANGES)
        }
        Part::AddConstraint => Action::new(format!("add a constraint to {table}"), ADDS),
        Part::AddIndex => Action::new(format!("add an index to {table}"), ADDS),
        Part::DropIndex(_) => Action::new(format!("drop an index of {table}"), CHANGES),
        Part::EmptyPartition(name) => {
            let of = format!("of partition {} of {table}", quoted(&[&name.shown]));
            Action::rows("delete", of, Some(ChangedRows::Every), DESTROYS)
        }
        Part::RowSecurity(is_on) => switch("row-level security", *is_on),
        Part::Triggers(is_on) => switch("triggers or rules", *is_on),
        Part::Owner => Action::new(format!("give {table} to another owner"), RIGHTS),
        Part::Engine(name) => {
            let rank = if strict::is_innodb(name) {
                CHANGES
            } else {
                DESTROYS
            };
            let name = quoted(&[name]);
            Action::new(format!("change the engine of {table} to {name}"), rank)
        }
        Part::Other(what) => Action::new(format!("{what} of {table}"), CHANGES),
        Part::DropConstraint(None, true) => Action::new(
            format!("drop the primary key of {table} with everything that needs it"),
            CHANGES,
        ),
        // These have names, see above.
        _ => Action::new(format!("drop the primary key of {table}"), CHANGES),
    }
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
pub(crate) fn quoted<S: AsRef<str>>(parts: &[S]) -> String {
    // What counts is the end: the table, and the schema it is in.
    let last = &parts[parts.len().saturating_sub(2)..];
    let last: Vec<String> = last.iter().map(|part| plain(part.as_ref(), NAME)).collect();
    format!("\u{201c}{}\u{201d}", last.join("."))
}

/// Two long names often differ at their ends, so these are never cut off.
fn plain(name: &str, limit: usize) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#' | '-');
    let shown = |c: char| if is_plain(c) || is_latin(c) { c } else { '?' };
    let count = name.chars().count();
    if count <= limit {
        return name.chars().map(shown).collect();
    }
    let end = limit * 2 / 5;
    let first = name.chars().take(limit - end - 1).map(shown);
    let last = name.chars().skip(count - end).map(shown);
    first.chain(['…']).chain(last).collect()
}

/// Letters with marks, such as those of Turkish, French or Polish.
fn is_latin(c: char) -> bool {
    c.is_alphabetic() && c < '\u{250}'
}

pub(crate) fn list(names: &[Vec<String>]) -> String {
    let mut text: Vec<String> = names.iter().take(NAMES).map(|name| quoted(name)).collect();
    if names.len() > NAMES {
        text.push(format!("{} more", names.len() - NAMES));
    }
    text.join(", ")
}

/// ` (note, id)`: what comes last in a long list is easy to miss. Nothing when one isn't known.
fn columns_in_brackets<'a>(names: impl Iterator<Item = Option<&'a str>>) -> String {
    let known: Option<Vec<&str>> = names.collect();
    let Some(names) = known.filter(|names| !names.is_empty()) else {
        return String::new();
    };
    let shown = names.iter().take(COLUMNS).map(|name| plain(name, COLUMN));
    let mut shown: Vec<String> = shown.collect();
    if names.len() > COLUMNS {
        shown.push(format!("{} more", names.len() - COLUMNS));
    }
    format!(" ({})", shown.join(", "))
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
    let rank = match &*name {
        "DEL" | "UNLINK" | "GETDEL" | "RENAME" | "RESTORE" | "SWAPDB" => REMOVES,
        _ => CHANGES,
    };
    let Some(keys) = crate::redis::written_keys(statement) else {
        let mut all = [Action::new(format!("run {name}"), rank)];
        doubt(
            &mut all,
            &["Querent doesn't know which keys this command writes".to_owned()],
        );
        return all.into_iter().next();
    };
    let keys: Vec<Vec<String>> = keys.into_iter().map(|key| vec![key]).collect();
    let on = match keys.is_empty() {
        true => String::new(),
        false => format!(" on {}", list(&keys)),
    };
    Some(Action {
        is_cut: keys.len() > NAMES,
        ..Action::new(format!("run {name}{on}"), rank)
    })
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

    pub fn statement(&self) -> Option<Vec<Action>> {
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
                let cascade = match (at..self.tokens.len()).any(|at| self.word(at) == "cascade") {
                    true => " and of every table that refers to it",
                    false => "",
                };
                let of = format!("of {}{cascade}", list(&names));
                Some(vec![Action {
                    targets: self.targets(&names),
                    is_cut: names.len() > NAMES,
                    ..Action::rows("delete", of, Some(ChangedRows::Every), DESTROYS)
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

    /// The token behind the bracket that belongs to this one. `None` when this is no bracket.
    fn behind(&self, at: usize) -> Option<usize> {
        if !self.is(at, b'(') {
            return None;
        }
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
        Some(actions)
    }

    /// Functions that aren't known to only compute, as far as they can be told from names in a
    /// statement that wasn't understood.
    fn calls(&self) -> Option<Action> {
        // Behind these, a name with a bracket is no function.
        const NAMES: &[&str] = &[
            "into",
            "as",
            "table",
            "only",
            "constraint",
            "with",
            "references",
            "key",
            "index",
        ];
        let runs = match self.word(0) {
            // Elsewhere the names with brackets are those of what is created or dropped.
            "create" => (1..6).any(|at| self.is_one(at, &["table", "index", "materialized"])),
            "alter" => self.word(1) == "table",
            "drop" | "comment" | "grant" | "revoke" | "" => false,
            _ => true,
        };
        if !runs {
            return None;
        }
        let mut found: Vec<Vec<String>> = Vec::new();
        let mut at = 0;
        while at < self.tokens.len() {
            let Some((name, after)) = self.name(at) else {
                at += 1;
                continue;
            };
            let before = at.checked_sub(1);
            // `x::numeric(10, 2)`, `with a as (…), b (c) as (…)`
            let is_name = before.is_some_and(|before| {
                self.is_one(before, NAMES) || self.is(before, b':') || self.is(before, b')')
            }) || self
                .behind(after)
                .is_some_and(|end| self.word(end) == "as" && self.is(end + 1, b'('))
                || self.word(0) == "create" && before.is_some_and(|at| self.word(at) == "on");
            let word = self.word(at);
            // A function of a user can have such a name, but then `MAYBE MORE` has to do.
            let is_word = name.len() == 1
                && (self.dialect.only_computes(word)
                    || self.dialect.is_keyword(word)
                    || self.dialect.common_types().any(|one| one == word)
                    || word == "nextval");
            if self.is(after, b'(')
                && !is_name
                && !is_word
                && !self.is_columns(before)
                && !found.contains(&name)
            {
                found.push(name);
            }
            at = after;
        }
        (!found.is_empty()).then(|| call(&found))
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
                    (true, _) => "insert or replace rows",
                    (false, true) => "insert or update rows",
                    (false, false) => "insert",
                };
                let rank = if replaces || updates {
                    CHANGES_ROWS
                } else {
                    ADDS
                };
                Some(self.action(what, name, "", None, rank))
            }
            "merge" => {
                next += usize::from(self.word(next) == "into");
                next += usize::from(self.word(next) == "only");
                let (name, _) = self.name(next)?;
                let deletes = (next..self.tokens.len()).any(|at| self.word(at) == "delete");
                let (what, rank) = match deletes {
                    true => ("insert, update or delete", REMOVES),
                    false => ("insert or update", CHANGES_ROWS),
                };
                Some(self.action(what, name, "", Some(ChangedRows::MaybeAll), rank))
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
                let (rows, rank) = self.which(at, REMOVES);
                Some(self.action("delete", name, "", Some(rows), rank))
            }
            "update" => {
                next += usize::from(self.word(next) == "only");
                let (name, after) = self.name(next)?;
                let set = self.set_behind_alias(after);
                let Some(set) = set else {
                    // `update a, b set`, `update a join b on ... set`
                    return (self.dialect == Dialect::Mysql).then(|| several("update"));
                };
                let columns = self.columns(set + 1);
                let (rows, rank) = self.which(at, CHANGES_ROWS);
                Some(self.action("update", name, &columns, Some(rows), rank))
            }
            _ => None,
        }
    }

    fn action(
        &self,
        what: &str,
        name: Vec<String>,
        columns: &str,
        rows: Option<ChangedRows>,
        rank: u8,
    ) -> Action {
        let into = if what.ends_with("insert") {
            "into"
        } else {
            "of"
        };
        let of = format!("{into} {}{columns}", quoted(&name));
        Action {
            targets: self.targets(&[name]),
            ..Action::rows(what, of, rows, rank)
        }
    }

    /// Whether the `update` or `delete` at this token has a condition.
    fn which(&self, at: usize, rank: u8) -> (ChangedRows, u8) {
        let is = |offset: usize, wanted: &str| self.word(at + offset) == wanted;
        match is_limited(&self.tokens[at..], &is, self.dialect) {
            true => (ChangedRows::MaybeAll, rank),
            false => (ChangedRows::Every, DESTROYS),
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

    /// What an `update` sets.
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
        columns_in_brackets(names.iter().map(Option::as_deref))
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
        Some(vec![Action {
            targets: self.targets(&names),
            is_cut: names.len() > NAMES,
            ..Action::new(text, rank)
        }])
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
pub(crate) mod tests {
    use querent_core::{
        DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite},
        facts::{Change, Facts, FollowUp, NO_TYPE, ObjectName, Question, Reference, TableFacts},
    };

    use super::*;
    use crate::Lookup;

    fn table(name: &str, columns: &str) -> TableFacts {
        TableFacts {
            name: name.to_owned(),
            columns: columns.split(' ').map(ToOwned::to_owned).collect(),
            ..TableFacts::default()
        }
    }

    /// Tables `a`, `b` and `log`, one with a trigger, one whose rows have others behind them, two
    /// that aren't simple, and the function `wipe`.
    fn answer(question: &Question, kind: DatabaseKind) -> Facts {
        let name = |name: &str| match kind {
            Oracle => name.to_uppercase(),
            _ => name.to_owned(),
        };
        let follows = Reference {
            schema: name("s"),
            name: name("orders"),
            columns: vec![name("customer")],
            target_columns: vec![name("id")],
            on_delete: FollowUp::Cascade,
            on_update: FollowUp::Nothing,
        };
        let refers = |child: &str, column: &str, target: &str, on_delete, on_update| Reference {
            name: name(child),
            columns: vec![name(column)],
            target_columns: vec![name(target)],
            on_delete,
            on_update,
            schema: name("s"),
        };
        let (none, cascade, set) = (FollowUp::Nothing, FollowUp::Cascade, FollowUp::Set);
        let tables = [
            TableFacts {
                referred_by: vec![refers("nodes", "up", "id", cascade, none)],
                ..table("nodes", "id up note")
            },
            TableFacts {
                referred_by: vec![refers("staff", "boss", "id", set, cascade)],
                ..table("staff", "id boss note")
            },
            TableFacts {
                referred_by: vec![refers("left", "other", "id", cascade, none)],
                ..table("right", "id other")
            },
            TableFacts {
                referred_by: vec![refers("right", "other", "id", cascade, none)],
                ..table("left", "id other")
            },
            TableFacts {
                referred_by: vec![
                    refers("lines", "b", "id", cascade, none),
                    refers("lines", "a", "id", set, none),
                ],
                ..table("hubs", "id note")
            },
            TableFacts {
                referred_by: vec![refers("parts_of", "line", "id", cascade, none)],
                ..table("lines", "id a b")
            },
            TableFacts {
                triggers: vec![Change::Delete],
                ..table("parts_of", "id line")
            },
            TableFacts {
                also_change: vec![name("k")],
                referred_by: vec![refers("uses", "k", "k", none, cascade)],
                ..table("made_of", "id k note")
            },
            TableFacts {
                also_change: vec![name("at")],
                referred_by: vec![refers("last", "at", "at", none, set)],
                ..table("uses", "id k at")
            },
            table("last", "at"),
            table("a", "id b c d note"),
            table("b", "id a_id c"),
            table("log", "id b note"),
            table("orders", "id customer status"),
            TableFacts {
                referred_by: vec![follows],
                ..table("customers", "id name email")
            },
            TableFacts {
                triggers: vec![Change::Insert, Change::Delete],
                ..table("watched", "id note")
            },
            TableFacts {
                doubt: Some("is a view"),
                ..table("v", "id note")
            },
            TableFacts {
                doubt: Some("is partitioned"),
                keeps_changes: true,
                ..table("parts", "id note")
            },
        ];
        let find = |wanted: &ObjectName| {
            let is_here = wanted.schema.as_ref().is_none_or(|one| *one == name("s"));
            let mut all = tables.iter().filter(|_| is_here);
            let found = all.find(|one| name(&one.name) == wanted.name)?.clone();
            Some(TableFacts {
                schema: name("s"),
                name: name(&found.name),
                columns: found.columns.iter().map(|one| name(one)).collect(),
                ..found
            })
        };
        let types = question.types.iter().map(|one| match &*one.name {
            "mood" => None,
            "fresh" => Some(NO_TYPE),
            _ => Some("has a check of its own"),
        });
        let sequences = question.sequences.iter();
        let routines = question.routines.iter();
        Facts {
            tables: question.tables.iter().map(find).collect(),
            types: types.collect(),
            sequences: sequences.map(|one| one.name == name("numbers")).collect(),
            routines: routines
                .filter(|one| **one == name("wipe"))
                .cloned()
                .collect(),
            new_schema: name("s"),
            ..Facts::default()
        }
    }

    pub(crate) fn looked_up(statements: &[&str], kind: DatabaseKind) -> Option<Lookup> {
        let mut lookup = Lookup::of(statements.iter().copied(), kind)?;
        while let Some(question) = lookup.question() {
            lookup.answer(answer(&question, kind));
        }
        Some(lookup)
    }

    fn told(statement: &str, kind: DatabaseKind) -> String {
        let lookup = looked_up(&[statement], kind);
        let dialect = Dialect::of(kind).unwrap_or(Dialect::Postgres);
        let mut world = World::new(dialect, lookup.as_ref(), true);
        let actions = describe(statement, kind, &mut world).actions;
        let texts: Vec<String> = actions.iter().map(|one| one.effect.to_string()).collect();
        texts.join(" + ")
    }

    /// `QUERENT_WORDS=write` writes the file again. Read the difference before you keep it.
    #[test]
    fn the_words_name_what_really_happens_and_to_what() {
        let text = include_str!("action/words.txt");
        let mut now = String::new();
        for line in text.lines().filter(|line| !line.starts_with("    ")) {
            now += &format!("{line}\n");
            if line.starts_with('#') {
                continue;
            }
            let (kind, sql) = line.split_once(' ').unwrap();
            let kind = match kind {
                "p" => Postgres,
                "m" => Mysql,
                "o" => Oracle,
                "s" => Sqlite,
                _ => Redis,
            };
            now += &format!("    {}\n", told(sql, kind));
        }
        if std::env::var("QUERENT_WORDS").is_ok_and(|value| value == "write") {
            let file = concat!(env!("CARGO_MANIFEST_DIR"), "/src/action/words.txt");
            std::fs::write(file, now).unwrap();
            return;
        }
        for (now, before) in now.lines().zip(text.lines()) {
            assert_eq!(now, before);
        }
    }

    #[test]
    fn without_an_answer_nothing_is_certain() {
        let mut world = World::new(Dialect::Postgres, None, true);
        for sql in ["delete from a where id = 1", "insert into a values (1)"] {
            let actions = describe(sql, Postgres, &mut world).actions;
            assert!(actions[0].effect.maybe_more, "{sql}: {actions:?}");
        }
    }

    /// The effects of one statement, after its rows were counted.
    fn counted(sql: &str, rows: Option<u64>, others: Option<bool>) -> String {
        let lookup = looked_up(&[sql], Mysql);
        let mut world = World::new(Dialect::Mysql, lookup.as_ref(), true);
        let described = describe(sql, Mysql, &mut world);
        let mut effects: Vec<_> = described
            .actions
            .into_iter()
            .map(|one| one.effect)
            .collect();
        described.count.unwrap().tell(&mut effects, rows, others);
        effects[0].to_string()
    }

    #[test]
    fn a_number_is_only_there_when_it_was_counted() {
        let sql = "delete from a where b = 1";
        for (rows, others, expected) in [
            (Some(2), Some(true), "delete 2 rows of “a”"),
            (Some(1), Some(true), "delete 1 row of “a”"),
            (Some(0), Some(true), "delete 0 rows of “a”"),
            (Some(0), Some(false), "delete 0 rows of “a”"),
            (Some(2), Some(false), "delete EVERY ROW of “a”"),
            (Some(2), None, "delete rows of “a”, MAYBE ALL"),
            (None, None, "delete rows of “a”, MAYBE ALL"),
        ] {
            assert_eq!(counted(sql, rows, others), expected);
        }
        let limited = "delete from a where b = 1 limit 3";
        assert_eq!(
            counted(limited, Some(9), Some(false)),
            "delete 3 rows of “a”"
        );
    }

    #[test]
    fn rows_are_counted_only_when_the_table_is_what_it_was() {
        let has_count = |before: &[&str], sql: &str| {
            let lookup = looked_up(&[before, &[sql]].concat(), Postgres);
            let mut world = World::new(Dialect::Postgres, lookup.as_ref(), true);
            for sql in before {
                describe(sql, Postgres, &mut world);
            }
            describe(sql, Postgres, &mut world).count
        };
        let sql = "delete from only a x where x.b = 1";
        let count = has_count(&["update b set c = 1 where id = 2"], sql).unwrap();
        assert_eq!(count.rows, "select count(*) from only a x where x.b = 1");
        for before in [
            "insert into a values (1)",
            "update a set c = 1 where id = 2",
            "alter table a add x int",
            "call p()",
        ] {
            assert_eq!(has_count(&[before], sql), None, "{before}");
        }
        for sql in [
            "delete from a where wipe() = 1",
            "delete from a using b where b.a_id = a.id",
            "delete from v where id = 1",
            "delete from a where nothing = 1",
        ] {
            assert_eq!(has_count(&[], sql), None, "{sql}");
        }
    }

    /// Whether the last of these statements says that there may be more.
    fn is_open_behind(statements: &str, kind: DatabaseKind) -> bool {
        let all: Vec<&str> = statements.split("; ").collect();
        let lookup = looked_up(&all, kind);
        let dialect = Dialect::of(kind).unwrap();
        let mut world = World::new(dialect, lookup.as_ref(), true);
        let mut last = Vec::new();
        for sql in all {
            last = describe(sql, kind, &mut world).actions;
        }
        last.iter().any(|one| one.effect.maybe_more)
    }

    #[test]
    fn behind_these_statements_the_words_are_as_sure_as_before() {
        for (kind, sql) in [
            (
                Postgres,
                "update a set b = 1 where id = 2; delete from log where id = 1",
            ),
            (
                Postgres,
                "create table n (a int references customers on delete set null); delete from log",
            ),
            (
                Sqlite,
                "create table n (id int, a int references customers on delete cascade); insert into \
                 n select id, b from a; drop table a; alter table n rename to a",
            ),
            (
                Postgres,
                "alter table a add x int; update a set x = b; alter table a alter x set not null; create index i on a (x)",
            ),
            (
                Postgres,
                "alter table a add x mood default 'ok', alter b set default 3; update a set x = 'ok'",
            ),
            (
                Postgres,
                "alter table a add constraint k check (b > 0); update a set b = 3",
            ),
            (
                Postgres,
                "create index i on a (lower(note)); comment on table a is 'x'; delete from a where id = 1",
            ),
            (
                Postgres,
                "create table n (id int, b int); insert into n select id, b from a; delete from n where b = 1",
            ),
            (
                Postgres,
                "create table n (id int, a int references customers on delete cascade); insert into n values (1, 2)",
            ),
            (
                Postgres,
                "create table n (id int, a int references customers on delete cascade); update a set b = 1",
            ),
            (
                Postgres,
                "create table n (id int, a int references customers); delete from customers where id = 1",
            ),
            (
                Postgres,
                "create table if not exists a (id int); update a set note = 'x' where id = 1",
            ),
            (
                Postgres,
                "create type fresh as enum ('x'); alter table a add m fresh; update a set m = 'x'",
            ),
            (
                Postgres,
                "create sequence q; insert into a (id) values (nextval('q'))",
            ),
            (Postgres, "drop table log; delete from a where id = 1"),
            (
                Postgres,
                "create function f() returns int language sql as 'select 1'; create trigger t after insert on a execute function f()",
            ),
            (
                Sqlite,
                "create table n (id int); insert into n select id from a; drop table a; alter table n rename to a",
            ),
            (
                Mysql,
                "alter table a add t timestamp on update current_timestamp, add index (b); update a set b = 1",
            ),
            (
                Oracle,
                "alter table a add (x int); alter table a modify (x not null); update a set x = 1",
            ),
        ] {
            assert!(!is_open_behind(sql, kind), "{kind}: {sql}");
        }
    }

    #[test]
    fn behind_every_other_statement_nobody_can_be_sure() {
        for (kind, sql) in [
            (Postgres, "alter table a rename b to x; update a set c = 1"),
            (Postgres, "alter table a drop note; update a set c = 1"),
            (
                Postgres,
                "alter table a alter b type bigint; update a set c = 1",
            ),
            (Postgres, "alter table a owner to x; update a set c = 1"),
            (
                Postgres,
                "alter table a drop constraint k; update a set c = 1",
            ),
            (
                Postgres,
                "alter table a add wipe int; update a set c = 1 where a.wipe = 1",
            ),
            (
                Postgres,
                "alter table a set (fillfactor = 50); update a set c = 1",
            ),
            (
                Postgres,
                "insert into watched values (1, 'x'); update a set c = 1",
            ),
            (Postgres, "update a set b = wipe(); update a set c = 1"),
            (Postgres, "delete from v where id = 1; update a set c = 1"),
            (Postgres, "drop schema x cascade; drop table a"),
            (Postgres, "drop table log cascade; create table n (id int)"),
            (Postgres, "drop view x; create index i on a (b)"),
            (Postgres, "drop table log; insert into log values (1)"),
            (
                Postgres,
                "drop table log; create table log (id int); insert into log values (1)",
            ),
            // Now it can be one in another schema.
            (Postgres, "drop table log; drop table log"),
            (Postgres, "drop table log; drop table if exists log"),
            (Postgres, "grant usage on schema x to y; update a set c = 1"),
            (Postgres, "create view x as select 1; update a set c = 1"),
            (Postgres, "analyze a; update a set c = 1"),
            // The name is somebody else's too.
            (Postgres, "create table x.a (id int); update a set c = 1"),
            (
                Postgres,
                "create table if not exists x.a (id int); update a set c = 1",
            ),
            (Postgres, "create temp table a (id int); update a set c = 1"),
            (
                Postgres,
                "create type x.mood as enum ('a'); insert into a (note) values ('x'::mood)",
            ),
            (
                Postgres,
                "create sequence x.mood; insert into a (note) values ('x'::mood)",
            ),
            (
                Postgres,
                "create type x.fresh as enum ('a'); insert into a (note) values ('x'::fresh)",
            ),
            // Keys that the database didn't know when it was asked.
            (
                Postgres,
                "create table n (a int references customers on delete cascade); delete from customers where id = 1",
            ),
            (
                Postgres,
                "create table n (a int references customers on delete set null); delete from customers where id = 1",
            ),
            (
                Postgres,
                "create table n (a int references customers on update cascade); update customers set id = 1",
            ),
            (
                Postgres,
                "alter table a add x int references customers on delete cascade; delete from customers where id = 1",
            ),
            (
                Postgres,
                "alter table a add foreign key (b) references customers; truncate customers cascade",
            ),
            (
                Sqlite,
                "create table n (id int); delete from n where id = 1",
            ),
            (Mysql, "create table n (id int); update n set id = 1"),
            (Sqlite, "create table n (id int); drop table n"),
            (
                Sqlite,
                "create table n (a int references log on delete cascade); drop table log",
            ),
            (
                Sqlite,
                "pragma foreign_keys = on; delete from a where id = 1",
            ),
            (Mysql, "alter table a modify b int; update a set c = 1"),
            // A trigger that waits for definitions can have come.
            (
                Postgres,
                "create event trigger e on sql_drop execute function f(); comment on table a is 'x'",
            ),
            (
                Oracle,
                "create trigger e after create on schema begin null; end; create table n (id int)",
            ),
        ] {
            assert!(is_open_behind(sql, kind), "{kind}: {sql}");
        }
    }

    #[test]
    fn what_destroys_most_has_the_lowest_rank() {
        let rank = |sql| {
            let lookup = looked_up(&[sql], Postgres);
            let mut world = World::new(Dialect::Postgres, lookup.as_ref(), true);
            describe(sql, Postgres, &mut world).actions[0].effect.rank
        };
        let order = [
            "drop table a",
            "call p()",
            "grant all on a to public",
            "delete from a where b = 1",
            "update a set b = 1 where c = 1",
            "create table n (b int)",
        ];
        assert!(
            order.map(rank).is_sorted_by(|a, b| a < b),
            "{:?}",
            order.map(rank)
        );
        assert_eq!(rank("delete from a"), rank("truncate a"));
    }

    #[test]
    fn new_names_for_old_things_are_known() {
        let names = |statement| Reader::new(statement, Dialect::Postgres).new_names();
        assert_eq!(
            names("create view Orders as select * from a").unwrap(),
            ["orders"]
        );
        assert_eq!(names("create temp table s.x (a int)").unwrap(), ["x"]);
        assert_eq!(names("create table a (b int)").unwrap(), [""; 0]);
        assert_eq!(names("alter table a rename b"), None);
    }
}
