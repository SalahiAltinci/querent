//! What can be typed at a position, the best first.

use std::{collections::HashSet, ops::Range};

use querent_core::catalog::{Relation, RelationKind};

use crate::{
    Dialect,
    index::Index,
    parse::{Clause, From, Parsed, Place, PlaceKind, Source, around, parse},
    resolve::{Column, Resolver, joins},
    token::Kind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Keyword,
    Schema,
    Table,
    View,
    /// The name of a table in the statement, or a common table expression.
    Alias,
    Column,
    Function,
    Type,
    /// A whole condition for `on`.
    Condition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub kind: ItemKind,
    /// Such as the type of a column.
    pub detail: Option<String>,
    pub insert: String,
    /// Begins with what is typed so far. Editors that compare the typed text with the beginning
    /// of an item find it by this, even if it matches in the middle or has other capitals.
    pub filter: String,
    /// The arguments of a function are still to be written, with their parentheses.
    pub wants_arguments: bool,
}

#[derive(Debug, Default)]
pub struct Completions {
    pub items: Vec<Item>,
    /// The typed part of the word, which the text of an item replaces.
    pub replace: Range<usize>,
    /// There are more than fit in the list.
    pub incomplete: bool,
}

/// More than this nobody reads. Typing another letter finds the rest.
const MOST: usize = 200;

/// Completes at a position in the text of one statement. Without an index, it knows only the
/// keywords and what the statement itself says.
pub fn complete(text: &str, cursor: usize, dialect: Dialect, index: Option<&Index>) -> Completions {
    let Some(around) = around(text, cursor, dialect) else {
        return Completions {
            replace: cursor..cursor,
            ..Completions::default()
        };
    };
    let tokens = around.tokens;
    let called = tokens
        .iter()
        .position(|token| token.kind == Kind::Cursor)
        .is_some_and(|at| tokens.get(at + 1).is_some_and(|next| next.is(b'(')));
    // How the statement is written shows how the rest shall be.
    let typed = &text[around.typed.clone()];
    let first = tokens.iter().find(|token| token.kind == Kind::Word);
    let sample = if typed.chars().any(char::is_alphabetic) {
        typed
    } else {
        first.map_or("", |first| &text[first.start..first.end])
    };
    let upper = sample.chars().any(char::is_uppercase) && !sample.chars().any(char::is_lowercase);
    let parsed = parse(text, tokens, dialect);
    let mut finder = Finder {
        text,
        typed,
        wanted: lower(typed.trim_start_matches(['"', '`', '['])),
        quoted: around.quoted,
        upper,
        called,
        dialect,
        index,
        parsed: &parsed,
        resolver: Resolver::new(&parsed, index, dialect),
        found: Vec::new(),
        seen: HashSet::new(),
    };
    if let Some(place) = &parsed.place {
        finder.place(place);
    }
    let mut found = finder.found;
    found.sort_by_key(|found| found.rank);
    let incomplete = found.len() > MOST;
    found.truncate(MOST);
    Completions {
        items: found.into_iter().map(|found| found.item).collect(),
        replace: around.typed,
        incomplete,
    }
}

struct Found {
    /// How well the name fits what is typed, what kind of thing it is, and its order there.
    rank: (u8, Group, usize),
    item: Item,
}

/// The order in which different things are offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Condition,
    Related,
    Near,
    Far,
    Alias,
    Keyword,
    Function,
    OtherSchema,
    Schema,
    System,
}

struct Finder<'a> {
    text: &'a str,
    /// As it stands in the text, maybe with a quote at the beginning.
    typed: &'a str,
    /// The same in lower case, without the quote.
    wanted: Vec<char>,
    quoted: bool,
    /// Keywords are written in capitals.
    upper: bool,
    /// Parentheses follow already.
    called: bool,
    dialect: Dialect,
    index: Option<&'a Index>,
    parsed: &'a Parsed,
    resolver: Resolver<'a>,
    found: Vec<Found>,
    seen: HashSet<(ItemKind, String)>,
}

impl Finder<'_> {
    fn place(&mut self, place: &Place) {
        match &place.kind {
            PlaceKind::Nothing => {}
            PlaceKind::Words(words) => self.keywords(words),
            PlaceKind::Statement => self.keywords(STATEMENTS),
            PlaceKind::Relation { reads, joins } => self.relations(place, *reads, *joins),
            PlaceKind::Target(listed) => self.targets(place.scope, listed),
            PlaceKind::Using => self.using(place),
            PlaceKind::Type => self.types(),
            PlaceKind::AfterRelation => self.keywords(AFTER_RELATION),
            PlaceKind::AfterValue(clause) => self.keywords(following(*clause)),
            PlaceKind::Value(clause) if place.path.is_empty() => self.value(place, *clause),
            PlaceKind::Value(clause) => self.behind_dot(place, *clause),
        }
    }

    fn relations(&mut self, place: &Place, reads: bool, joined: bool) {
        let index = self.index;
        if let [.., schema] = place.path.as_slice() {
            // Only what is in this schema.
            let schema = index.and_then(|index| index.find_schema(&schema.key));
            for (at, relation) in schema
                .iter()
                .flat_map(|schema| &schema.relations)
                .enumerate()
            {
                self.relation(relation, None, Group::Near, at);
            }
            return;
        }
        if reads {
            let scopes: Vec<usize> = self.resolver.scopes(place.scope).collect();
            let parsed = self.parsed;
            let ctes = scopes.iter().flat_map(|&scope| &parsed.scopes[scope].ctes);
            for (at, cte) in ctes.enumerate() {
                let name = self.write(&cte.name.key);
                self.add(
                    Group::Related,
                    at,
                    &cte.name.key,
                    ItemKind::Alias,
                    name,
                    None,
                );
            }
        }
        let Some(index) = index else { return };
        let mut related = HashSet::new();
        if joined {
            for source in &self.parsed.scopes[place.scope].sources {
                if let Some(id) = self.resolver.relation(place.scope, source) {
                    for key in &index.relation(id).foreign_keys {
                        related.extend(index.exact(&key.target_schema, &key.target_relation));
                    }
                    related.extend(index.referrers(id));
                }
            }
        }
        for (at, (id, schema, relation)) in index.all().enumerate() {
            if !self.fits(&relation.name) {
                continue;
            }
            let visible = index.is_visible(id);
            let group = if schema.system {
                Group::System
            } else if related.contains(&id) {
                Group::Related
            } else if visible {
                Group::Near
            } else {
                Group::OtherSchema
            };
            let schema = (!visible).then_some(schema.name.as_str());
            self.relation(relation, schema, group, at);
        }
        for (at, schema) in index.catalog().schemas.iter().enumerate() {
            let group = if schema.system {
                Group::System
            } else {
                Group::Schema
            };
            let name = self.write(&schema.name);
            self.add(group, at, &schema.name, ItemKind::Schema, name, None);
        }
    }

    fn relation(&mut self, relation: &Relation, schema: Option<&str>, group: Group, order: usize) {
        let (kind, detail) = match relation.kind {
            RelationKind::View | RelationKind::MaterializedView => (ItemKind::View, "view"),
            _ => (ItemKind::Table, "table"),
        };
        let mut insert = self.write(&relation.name);
        let mut detail = detail.to_owned();
        if let Some(schema) = schema {
            insert = format!("{}.{insert}", self.write(schema));
            detail += &format!(" in {schema}");
        }
        self.add(group, order, &relation.name, kind, insert, Some(detail));
    }

    fn targets(&mut self, scope: usize, listed: &[String]) {
        if self.parsed.scopes[scope].sources.is_empty() {
            return;
        }
        let columns = self.resolver.columns(scope, 0);
        for (at, column) in columns.list.iter().enumerate() {
            if !listed.contains(&column.key) {
                self.column(column, None, Group::Near, at);
            }
        }
    }

    /// The columns that both sides of the join have.
    fn using(&mut self, place: &Place) {
        let visible = self.visible(place);
        let Some(last) = visible.end.checked_sub(1) else {
            return;
        };
        let columns = self.resolver.columns(place.scope, last);
        for (at, column) in columns.list.iter().enumerate() {
            let shared = (visible.start..last).any(|other| {
                let other = self.resolver.columns(place.scope, other);
                other.find(&column.key).is_some()
            });
            if shared {
                self.column(column, None, Group::Near, at);
            }
        }
    }

    fn types(&mut self) {
        for (at, name) in self.dialect.common_types().enumerate() {
            let insert = self.keyword_case(name);
            self.add(Group::Near, at, name, ItemKind::Type, insert, None);
        }
        let Some(index) = self.index else { return };
        for schema in index
            .catalog()
            .schemas
            .iter()
            .filter(|schema| !schema.system)
        {
            for (at, found) in schema.types.iter().enumerate() {
                let mut insert = self.write(&found.name);
                if !index.is_searched(schema) {
                    insert = format!("{}.{insert}", self.write(&schema.name));
                }
                self.add(Group::Far, at, &found.name, ItemKind::Type, insert, None);
            }
        }
    }

    fn value(&mut self, place: &Place, clause: Clause) {
        if clause == Clause::On {
            for (at, (text, turned)) in self.conditions(place).into_iter().enumerate() {
                // Either side can come first.
                let text = if self.begins(&text) { text } else { turned };
                if self.begins(&text) {
                    let name = text.clone();
                    self.add(Group::Condition, at, &name, ItemKind::Condition, text, None);
                }
            }
        }
        let scopes: Vec<usize> = self.resolver.scopes(place.scope).collect();
        let mut nearer = HashSet::new();
        for (depth, &scope) in scopes.iter().enumerate() {
            self.columns_of(place, scope, depth, &mut nearer);
        }
        if matches!(clause, Clause::OrderBy | Clause::GroupBy) {
            let outputs = self.resolver.outputs(place.scope);
            for (at, column) in outputs.list.iter().enumerate() {
                self.column(column, None, Group::Near, at);
            }
        }
        if self.quoted {
            return;
        }
        self.keywords(match clause {
            Clause::Select => &[
                "distinct", "case", "from", "null", "not", "exists", "true", "false", "interval",
            ],
            Clause::Limit => &["all"],
            Clause::Values | Clause::Set => &["default", "null", "true", "false", "case"],
            _ => &["not", "exists", "case", "null", "true", "false", "interval"],
        });
        self.functions();
    }

    /// The columns of all tables of a scope, and the names of the tables. Columns in `nearer` ones
    /// hide those of the same name.
    fn columns_of(
        &mut self,
        place: &Place,
        scope: usize,
        depth: usize,
        nearer: &mut HashSet<String>,
    ) {
        let parsed = self.parsed;
        let sources = &parsed.scopes[scope].sources;
        let (group, visible) = if depth == 0 {
            (Group::Near, self.visible(place))
        } else {
            (Group::Far, 0..sources.len())
        };
        let all: Vec<_> = visible
            .map(|number| (number, self.resolver.columns(scope, number)))
            .collect();
        let mut order = depth * 10_000;
        for (number, columns) in &all {
            let source = &sources[*number];
            for column in &columns.list {
                order += 1;
                if !self.fits(&column.name) {
                    continue;
                }
                let shared = nearer.contains(&column.key)
                    || !parsed.scopes[scope].merges
                        && all.iter().any(|(other, columns)| {
                            other != number && columns.find(&column.key).is_some()
                        });
                if !shared {
                    self.column(column, None, group, order);
                } else if let Some(name) = self.source_name(source) {
                    self.column(column, Some(&name), group, order);
                }
            }
            if let (Some(name), Some(key)) = (self.source_name(source), source.name()) {
                let detail = match &source.from {
                    From::Relation(path) if source.alias.is_some() => {
                        path.last().map(|name| self.shown(&name.key))
                    }
                    _ => None,
                };
                self.add(Group::Alias, order, &key.key, ItemKind::Alias, name, detail);
            }
        }
        let columns = all.iter().flat_map(|(_, columns)| &columns.list);
        nearer.extend(columns.map(|column| column.key.clone()));
    }

    fn behind_dot(&mut self, place: &Place, clause: Clause) {
        let (schema, name) = match place.path.as_slice() {
            [name] => (None, name),
            [.., schema, name] => (Some(schema), name),
            [] => return,
        };
        if let Some((scope, number)) = self.resolver.source(place.scope, schema, name) {
            if clause == Clause::On {
                // Only the part behind the dot is still to be written.
                let written = format!("{}.", &self.text[name.at.clone()]);
                let conditions = self.conditions(place).into_iter();
                let both = conditions.flat_map(|(text, turned)| [text, turned]);
                for (at, text) in both.enumerate() {
                    if let Some(rest) = text.strip_prefix(&written)
                        && self.begins(rest)
                    {
                        let insert = rest.to_owned();
                        self.add(
                            Group::Condition,
                            at,
                            rest,
                            ItemKind::Condition,
                            insert,
                            None,
                        );
                    }
                }
            }
            let columns = self.resolver.columns(scope, number);
            for (at, column) in columns.list.iter().enumerate() {
                self.column(column, None, Group::Near, at);
            }
            return;
        }
        let Some(index) = self.index else { return };
        let Some(schema) = index.find_schema(&name.key).filter(|_| schema.is_none()) else {
            return;
        };
        for (at, routine) in schema.routines.iter().enumerate() {
            let insert = self.write(&routine.name);
            let returns = routine.returns.as_deref();
            self.function(Group::Near, at, &routine.name, insert, returns);
        }
        for (at, relation) in schema.relations.iter().enumerate() {
            self.relation(relation, None, Group::Far, at);
        }
    }

    fn functions(&mut self) {
        for (at, name) in self.dialect.common_functions().enumerate() {
            let insert = self.keyword_case(name);
            self.function(Group::Function, at, name, insert, None);
        }
        if let Some(index) = self.index {
            for schema in index
                .catalog()
                .schemas
                .iter()
                .filter(|schema| !schema.system)
            {
                let visible = index.is_searched(schema);
                for (at, routine) in schema.routines.iter().enumerate() {
                    if !self.fits(&routine.name) {
                        continue;
                    }
                    let mut insert = self.write(&routine.name);
                    let mut group = Group::Function;
                    if !visible {
                        insert = format!("{}.{insert}", self.write(&schema.name));
                        group = Group::OtherSchema;
                    }
                    let returns = routine.returns.as_deref();
                    self.function(group, at, &routine.name, insert, returns);
                }
            }
        }
        if self.wanted.len() >= 2 {
            // The rest of them, for those who know what they look for.
            let all = self.dialect.functions().iter().copied();
            let mut names: Vec<&str> = all.filter(|name| self.begins(name)).collect();
            names.sort_unstable();
            for (at, name) in names.into_iter().enumerate() {
                let insert = self.keyword_case(name);
                self.function(Group::System, at, name, insert, None);
            }
        }
    }

    fn function(
        &mut self,
        group: Group,
        order: usize,
        name: &str,
        insert: String,
        returns: Option<&str>,
    ) {
        const NO_ARGUMENTS: [&str; 9] = [
            "now",
            "random",
            "gen_random_uuid",
            "uuid",
            "rand",
            "row_number",
            "rank",
            "dense_rank",
            "curdate",
        ];
        let returns = returns.map(str::to_owned);
        let called = self.called;
        let added = self.add(group, order, name, ItemKind::Function, insert, returns);
        if let Some(item) = added.filter(|_| !called) {
            if NO_ARGUMENTS.contains(&name.to_ascii_lowercase().as_str()) {
                item.insert += "()";
            } else {
                item.wants_arguments = true;
            }
        }
    }

    fn keywords(&mut self, words: &[&str]) {
        if self.quoted {
            return;
        }
        for (at, word) in words.iter().enumerate() {
            let foreign = match self.dialect {
                Dialect::Oracle => matches!(*word, "limit" | "explain" | "ilike" | "returning"),
                Dialect::Mysql => {
                    matches!(
                        *word,
                        "fetch first" | "full join" | "merge into" | "ilike" | "returning"
                    )
                }
                Dialect::Sqlite => {
                    matches!(
                        *word,
                        "fetch first" | "truncate" | "merge into" | "ilike" | "for update"
                    )
                }
                Dialect::Postgres => false,
            };
            // In the middle of a keyword nobody looks for it.
            if !foreign && self.begins(word) {
                let insert = self.keyword_case(word);
                self.add(Group::Keyword, at, word, ItemKind::Keyword, insert, None);
            }
        }
    }

    fn column(&mut self, column: &Column, qualifier: Option<&str>, group: Group, order: usize) {
        if column.name.is_empty() || !self.fits(&column.name) {
            return;
        }
        let mut insert = self.write(&column.name);
        if let Some(qualifier) = qualifier {
            insert = format!("{qualifier}.{insert}");
        }
        let detail = column.origin.and_then(|(id, at)| {
            let relation = self.index?.relation(id);
            let column = relation.columns.get(at)?;
            let null = if column.nullable { "" } else { " not null" };
            Some(format!("{}{null}, {}", column.type_name, relation.name))
        });
        self.add(group, order, &column.name, ItemKind::Column, insert, detail);
    }

    /// The sources that can be used at the cursor.
    fn visible(&self, place: &Place) -> Range<usize> {
        let count = self.parsed.scopes[place.scope].sources.len();
        place.visible.start.min(count)..place.visible.end.min(count)
    }

    /// The conditions that join the last visible table with those before it, each also with its
    /// sides turned around.
    fn conditions(&self, place: &Place) -> Vec<(String, String)> {
        let sources = &self.parsed.scopes[place.scope].sources;
        let visible = self.visible(place);
        let (Some(index), Some(last)) = (self.index, visible.end.checked_sub(1)) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut guesses = Vec::new();
        for other in (visible.start..last).rev() {
            let (Some(new), Some(old)) = (
                self.source_name(&sources[last]),
                self.source_name(&sources[other]),
            ) else {
                continue;
            };
            let join = |pairs: &[(&str, &str)], turned: bool| {
                let equal = pairs.iter().map(|(a, b)| {
                    let a = format!("{new}.{}", self.write(a));
                    let b = format!("{old}.{}", self.write(b));
                    if turned {
                        format!("{b} = {a}")
                    } else {
                        format!("{a} = {b}")
                    }
                });
                equal.collect::<Vec<_>>().join(&self.keyword_case(" and "))
            };
            let ids = (
                self.resolver.relation(place.scope, &sources[last]),
                self.resolver.relation(place.scope, &sources[other]),
            );
            let keys = match ids {
                (Some(new), Some(old)) => joins(index, new, old),
                _ => Vec::new(),
            };
            if keys.is_empty() {
                // Without a foreign key, a common name is a good hint, except for `id`.
                let theirs = self.resolver.columns(place.scope, other);
                for column in &self.resolver.columns(place.scope, last).list {
                    let key = column.key.to_lowercase();
                    if key.len() > 2 && key.ends_with("id") && theirs.find(&column.key).is_some() {
                        let pair = [(column.name.as_str(), column.name.as_str())];
                        guesses.push((join(&pair, false), join(&pair, true)));
                    }
                }
            }
            for key in keys {
                found.push((join(&key.pairs, false), join(&key.pairs, true)));
            }
        }
        found.extend(guesses);
        found
    }

    /// The name of a source as the user wrote it.
    fn source_name(&self, source: &Source) -> Option<String> {
        let name = source.name()?;
        Some(if name.at.is_empty() {
            self.write(&name.key)
        } else {
            self.text[name.at.clone()].to_owned()
        })
    }

    /// A name from the database, with quotes if it needs them.
    fn write(&self, name: &str) -> String {
        if self.quoted {
            return self.dialect.quoted(name);
        }
        let written = self.dialect.written(name);
        if written == name {
            self.shown(name)
        } else {
            written
        }
    }

    /// Oracle keeps names in capitals, and hardly anybody writes them like that.
    fn shown(&self, name: &str) -> String {
        if self.dialect == Dialect::Oracle && !self.upper && !self.dialect.needs_quotes(name) {
            return name.to_lowercase();
        }
        name.to_owned()
    }

    fn keyword_case(&self, word: &str) -> String {
        if self.upper {
            word.to_uppercase()
        } else {
            word.to_owned()
        }
    }

    fn fits(&self, name: &str) -> bool {
        self.quality(name).is_some()
    }

    fn begins(&self, text: &str) -> bool {
        begins_with(text, &self.wanted)
    }

    /// How well a name fits what is typed, 0 is best, and the number of letters in front of the
    /// part that fits.
    fn quality(&self, name: &str) -> Option<(u8, usize)> {
        if self.begins(name) {
            return Some((0, 0));
        }
        let mut inside = None;
        let mut before = ' ';
        for (skipped, (at, char)) in name.char_indices().enumerate() {
            let begins =
                !before.is_alphanumeric() || (before.is_lowercase() && char.is_uppercase());
            before = char;
            if skipped > 0 && begins_with(&name[at..], &self.wanted) {
                if begins {
                    return Some((1, skipped));
                }
                inside.get_or_insert((2, skipped));
            }
        }
        // One letter is somewhere in nearly every name.
        inside.filter(|_| self.wanted.len() > 1)
    }

    fn add(
        &mut self,
        group: Group,
        order: usize,
        name: &str,
        kind: ItemKind,
        insert: String,
        detail: Option<String>,
    ) -> Option<&mut Item> {
        let (quality, skipped) = self.quality(name)?;
        if !self.seen.insert((kind, insert.clone())) {
            return None;
        }
        let rest = name.chars().skip(skipped + self.wanted.len());
        let filter = self.typed.chars().chain(rest).collect();
        let label = match kind {
            ItemKind::Table | ItemKind::View | ItemKind::Column if !insert.contains('.') => {
                self.shown(name)
            }
            _ => insert.clone(),
        };
        self.found.push(Found {
            rank: (quality, group, order),
            item: Item {
                label,
                kind,
                detail,
                insert,
                filter,
                wants_arguments: false,
            },
        });
        self.found.last_mut().map(|found| &mut found.item)
    }
}

fn lower(text: &str) -> Vec<char> {
    text.chars().flat_map(char::to_lowercase).collect()
}

fn begins_with(text: &str, wanted: &[char]) -> bool {
    let mut text = text.chars().flat_map(char::to_lowercase);
    wanted.iter().all(|&wanted| text.next() == Some(wanted))
}

const STATEMENTS: &[&str] = &[
    "select",
    "with",
    "insert into",
    "update",
    "delete from",
    "create table",
    "create view",
    "create index",
    "alter table",
    "drop table",
    "explain",
    "values",
    "begin",
    "commit",
    "rollback",
    "merge into",
    "truncate",
];

const AFTER_RELATION: &[&str] = &[
    "join",
    "left join",
    "inner join",
    "on",
    "where",
    "group by",
    "order by",
    "limit",
    "using",
    "as",
    "right join",
    "full join",
    "cross join",
    "having",
    "union",
    "union all",
    "set",
    "values",
    "returning",
    "offset",
    "fetch first",
];

/// The words that can come behind a value.
fn following(clause: Clause) -> &'static [&'static str] {
    match clause {
        Clause::Select => &[
            "from",
            "as",
            "over",
            "filter",
            "is null",
            "is not null",
            "and",
            "or",
            "collate",
            "union",
            "into",
        ],
        Clause::Where | Clause::Having | Clause::On => &[
            "and",
            "or",
            "is null",
            "is not null",
            "in",
            "like",
            "between",
            "not in",
            "ilike",
            "join",
            "left join",
            "where",
            "group by",
            "having",
            "order by",
            "limit",
            "union",
            "returning",
            "for update",
        ],
        Clause::GroupBy => &["having", "order by", "limit", "union"],
        Clause::OrderBy => &[
            "desc",
            "asc",
            "nulls last",
            "nulls first",
            "limit",
            "offset",
            "fetch first",
            "for update",
        ],
        Clause::Limit => &["offset", "for update"],
        Clause::Set => &["where", "from", "returning"],
        Clause::Returning => &["as", "into"],
        Clause::Arguments => &[
            "as",
            "order by",
            "from",
            "and",
            "or",
            "is null",
            "is not null",
            "separator",
        ],
        Clause::Values | Clause::Other => &[
            "and",
            "or",
            "is null",
            "is not null",
            "as",
            "desc",
            "asc",
            "then",
            "when",
            "else",
            "end",
        ],
    }
}
