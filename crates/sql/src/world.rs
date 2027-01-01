//! What the names of a request stand for: the catalog, and what the statements before have changed
//! in it. A statement does what its words say only when each name is what it was taken for. A name
//! that isn't a column can call a function, a table can be a view or have triggers, and rows of
//! other tables can follow.

use std::collections::{HashMap, HashSet};

use querent_core::catalog::{Catalog, ForeignKey, IndexPart, Relation, RelationKind, TypeKind};

use crate::{
    Dialect,
    strict::{Conflict, Ident, Name, Part, Strict, What},
    token::{Kind, Lexer},
};

/// Schema and name, as the database compares them.
type Key = (String, String);

/// Kinds of changes that a trigger or a rule can wait for.
type Kinds = &'static [&'static str];

#[derive(Clone)]
struct Known<'a> {
    /// `None` when nobody can say them.
    columns: Option<Vec<String>>,
    /// What the catalog has about it. A table that the request creates has nothing there.
    relation: Option<&'a Relation>,
    /// Its rows are its own, and it belongs to people.
    is_ordinary: bool,
}

pub struct World<'a> {
    dialect: Dialect,
    catalog: Option<&'a Catalog>,
    /// Whether the server follows the keys of tables that refer to others.
    follows_keys: bool,
    /// Created, changed or dropped by the request. `None` when it is gone.
    changed: HashMap<Key, Option<Known<'a>>>,
    routines: HashSet<String>,
    types: HashSet<String>,
    sequences: HashSet<String>,
    /// Tables whose rows a statement before has changed.
    touched: HashSet<Key>,
    /// Nobody knows which these are.
    is_all_touched: bool,
    /// A statement before can have changed what the others mean.
    is_in_doubt: bool,
    has_new_followers: bool,
}

/// What the names of one statement turned out to be.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// Something isn't what it was taken for, or nobody can tell.
    pub maybe_more: bool,
    /// Functions of people that it calls, also without naming them.
    pub functions: Vec<Vec<String>>,
    pub fires_triggers: bool,
    pub fires_rules: bool,
    /// Tables whose rows follow.
    pub followers: Vec<Vec<String>>,
    /// Its condition can be tried without running anything of other people, and means now what it
    /// will mean then.
    pub can_count: bool,
    follower_keys: Vec<Key>,
}

impl<'a> World<'a> {
    /// `follows_keys` is false when the connection has foreign keys switched off.
    pub fn new(dialect: Dialect, catalog: Option<&'a Catalog>, follows_keys: bool) -> Self {
        Self {
            dialect,
            catalog,
            follows_keys,
            changed: HashMap::new(),
            routines: HashSet::new(),
            types: HashSet::new(),
            sequences: HashSet::new(),
            touched: HashSet::new(),
            is_all_touched: false,
            is_in_doubt: false,
            has_new_followers: false,
        }
    }

    fn relations(&self) -> impl Iterator<Item = (Key, bool, &'a Relation)> {
        let schemas = self
            .catalog
            .into_iter()
            .flat_map(|catalog| &catalog.schemas);
        let dialect = self.dialect;
        schemas.flat_map(move |schema| {
            let name = dialect.catalog_key(&schema.name);
            schema.relations.iter().map(move |relation| {
                let key = (name.clone(), dialect.catalog_key(&relation.name));
                (key, schema.system, relation)
            })
        })
    }

    fn default_schemas(&self) -> Vec<String> {
        let schemas = self.catalog.map(|catalog| &catalog.default_schemas);
        let schemas = schemas.into_iter().flatten();
        schemas.map(|name| self.dialect.catalog_key(name)).collect()
    }

    fn known(&self, key: &Key) -> Option<Known<'a>> {
        if let Some(changed) = self.changed.get(key) {
            return changed.clone();
        }
        let (_, is_system, relation) = self.relations().find(|(other, ..)| other == key)?;
        let columns = relation.columns.iter();
        let columns = columns.map(|column| self.dialect.catalog_key(&column.name));
        let is_table = matches!(
            relation.kind,
            RelationKind::Table | RelationKind::PartitionedTable
        );
        Some(Known {
            columns: Some(columns.collect()),
            relation: Some(relation),
            is_ordinary: is_table && !is_system && !relation.indirect,
        })
    }

    fn find(&self, name: &Name) -> Option<(Key, Known<'a>)> {
        let keys = match &name[..] {
            [table] => {
                let schemas = self.default_schemas().into_iter();
                schemas.map(|schema| (schema, table.key.clone())).collect()
            }
            [schema, table] => vec![(schema.key.clone(), table.key.clone())],
            _ => Vec::new(),
        };
        let mut found = keys.into_iter().filter_map(|key| {
            let known = self.known(&key)?;
            Some((key, known))
        });
        found.next()
    }

    /// Where a new object goes.
    fn new_key(&self, name: &Name) -> Option<Key> {
        match &name[..] {
            [table] => {
                let schema = self.default_schemas().into_iter();
                // The first one is that of the server.
                let mut schema = schema.filter(|name| name != "pg_catalog");
                Some((schema.next().unwrap_or_default(), table.key.clone()))
            }
            [schema, table] => Some((schema.key.clone(), table.key.clone())),
            _ => None,
        }
    }

    fn is_routine(&self, name: &str) -> bool {
        let mut schemas = self
            .catalog
            .into_iter()
            .flat_map(|catalog| &catalog.schemas);
        self.routines.contains(name)
            || schemas.any(|schema| {
                let mut routines = schema.routines.iter();
                !schema.system && routines.any(|one| self.dialect.catalog_key(&one.name) == name)
            })
    }

    fn is_enum(&self, name: &Name) -> bool {
        let Some(last) = name.last() else {
            return false;
        };
        let mut schemas = self
            .catalog
            .into_iter()
            .flat_map(|catalog| &catalog.schemas);
        let mut types = schemas.by_ref().flat_map(|schema| &schema.types);
        // Each of this name, because the search path decides which one it is.
        let same: Vec<TypeKind> = types
            .by_ref()
            .filter(|one| self.dialect.catalog_key(&one.name) == last.key)
            .map(|one| one.kind)
            .collect();
        match same.is_empty() {
            true => self.types.contains(&last.key),
            false => same.iter().all(|kind| *kind == TypeKind::Enum),
        }
    }

    fn is_sequence(&self, name: &Name) -> bool {
        let Some(last) = name.last() else {
            return false;
        };
        let mut schemas = self
            .catalog
            .into_iter()
            .flat_map(|catalog| &catalog.schemas);
        self.sequences.contains(&last.key)
            || schemas.any(|schema| {
                let mut sequences = schema.sequences.iter();
                // A package can have a function `nextval`.
                sequences.any(|one| self.dialect.catalog_key(&one.name) == last.key)
                    && !schema.routines.iter().any(|one| {
                        let package = one.package.as_deref().unwrap_or_default();
                        self.dialect.catalog_key(package) == last.key
                    })
            })
    }

    /// Compares what was read with what there is.
    pub(crate) fn confirm(&self, strict: &Strict) -> Found {
        let mut found = Found::default();
        for name in &strict.functions {
            found.call(name.iter().map(|part| part.shown.clone()).collect());
        }
        for name in &strict.built_in {
            if self.is_routine(&self.dialect.key(name, false)) {
                found.call(vec![name.clone()]);
            }
        }
        let names_nothing = matches!(
            strict.what,
            What::Drop { .. } | What::Code { .. } | What::Named(_) | What::Said(_) | What::Plain
        );
        if let What::Drop { object, names, .. } = &strict.what
            && object == "table"
            && self.dialect == Dialect::Sqlite
        {
            // SQLite deletes the rows first, and what refers to them follows.
            found.maybe_more |= self.catalog.is_none() && self.follows_keys;
            for name in names {
                if let Some((key, _)) = self.find(name) {
                    self.follow(&key, None, &mut found);
                }
            }
        }
        if names_nothing {
            return found;
        }
        found.maybe_more |= self.is_in_doubt || self.catalog.is_none();
        let hidden = self.catalog.map(|catalog| &catalog.hidden_calls);
        let is_hidden = |sign: &str| {
            let mut hidden = hidden.into_iter().flatten();
            hidden.any(|one| one == sign)
        };
        found.maybe_more |= strict.operators.iter().any(|sign| is_hidden(sign));
        found.maybe_more |= strict.types.iter().any(|name| !self.is_enum(name));
        found.maybe_more |= strict.sequences.iter().any(|name| !self.is_sequence(name));

        // What each table is. The first one of `create table` isn't there yet.
        let new_columns = match &strict.what {
            What::CreateTable { columns, .. } => Some(columns.as_ref().map(|columns| {
                let keys = columns.iter().map(|column| column.key.clone());
                keys.collect::<Vec<_>>()
            })),
            _ => None,
        };
        let mut tables: Vec<Option<Vec<String>>> = Vec::new();
        for (at, table) in strict.tables.iter().enumerate() {
            if at == 0
                && let Some(columns) = &new_columns
            {
                tables.push(columns.clone());
                continue;
            }
            let is_dual = at > 0
                && matches!(self.dialect, Dialect::Oracle | Dialect::Mysql)
                && matches!(&table.name[..], [one] if one.key.eq_ignore_ascii_case("dual"));
            if is_dual {
                tables.push(Some(Vec::new()));
                continue;
            }
            let Some((_, known)) = self.find(&table.name) else {
                found.maybe_more = true;
                tables.push(None);
                continue;
            };
            found.maybe_more |= !known.is_ordinary;
            let relation = known.relation;
            for name in relation
                .into_iter()
                .flat_map(|relation| &relation.functions)
            {
                found.call(vec![name.clone()]);
            }
            tables.push(known.columns);
        }
        if let (What::Alter(parts), Some(Some(columns))) = (&strict.what, tables.first_mut()) {
            // One part can use what another one adds.
            columns.extend(parts.iter().filter_map(|part| match part {
                Part::AddColumn(name) | Part::RenameColumn(_, name) => Some(name.key.clone()),
                _ => None,
            }));
        }
        for column in &strict.columns {
            let mut owners = column.tables.iter().filter_map(|at| tables[*at].as_ref());
            if owners.any(|columns| columns.contains(&column.name.key)) {
                continue;
            }
            // Oracle calls it without brackets, and PostgreSQL with a table in front.
            match self.is_routine(&column.name.key) {
                true => found.call(vec![column.name.shown.clone()]),
                false => found.maybe_more = true,
            }
        }
        self.confirm_change(strict, is_hidden("cast"), &mut found);
        found
    }

    /// What happens besides, when rows change.
    fn confirm_change(&self, strict: &Strict, has_casts: bool, found: &mut Found) {
        let (kinds, updated, deletes): (Kinds, &[Ident], bool) = match &strict.what {
            What::Insert {
                conflict, updated, ..
            } => match conflict {
                Conflict::None => (&["insert"], &[], false),
                Conflict::Update => (&["insert", "update"], updated, false),
                Conflict::Replace => (&["insert", "delete"], &[], true),
            },
            What::Update { columns, .. } => (&["update"], columns, false),
            What::Delete(_) => (&["delete"], &[], true),
            What::Truncate { .. } => (&["truncate"], &[], false),
            // The server computes the values of an index and of a changed column again.
            What::Alter(_) | What::CreateIndex(_) => (&[], &[], false),
            _ => return,
        };
        let first = strict.tables.first();
        let Some((key, known)) = first.and_then(|table| self.find(&table.name)) else {
            return;
        };
        if let Some(relation) = known.relation {
            if self.dialect == Dialect::Oracle {
                for call in hidden_in(relation, self.dialect) {
                    found.call(call);
                }
            }
            self.fires(&key, relation, kinds, found);
        }
        if kinds.is_empty() {
            return;
        }
        const NEEDED: [&str; 6] = [
            "schemas",
            "tables",
            "triggers",
            "rules",
            "constraints",
            "functions behind tables",
        ];
        let missing = self.catalog.map(|catalog| &catalog.missing);
        let mut missing = missing.into_iter().flatten();
        found.maybe_more |= missing.any(|one| NEEDED.contains(&&**one));
        found.maybe_more |= has_casts || self.has_new_followers;
        // Oracle shows the triggers of other users only to an administrator.
        let is_own = self.default_schemas().first() == Some(&key.0);
        found.maybe_more |= self.dialect == Dialect::Oracle && !is_own;
        if let What::Truncate { cascade } = strict.what {
            for table in &strict.tables {
                if let Some((key, known)) = self.find(&table.name) {
                    if let Some(relation) = known.relation {
                        self.fires(&key, relation, kinds, found);
                    }
                    if cascade {
                        self.follow_truncate(&key, found);
                    }
                }
            }
        } else if deletes {
            self.follow(&key, None, found);
        } else if !updated.is_empty() {
            self.follow(&key, Some(updated), found);
        }
        found.can_count = !found.maybe_more
            && found.functions.is_empty()
            // The database then reports what the rule has changed instead.
            && !found.fires_rules
            && !self.is_all_touched
            && strict.tables.iter().all(|table| {
                let found = self.find(&table.name);
                found.is_none_or(|(key, _)| !self.touched.contains(&key))
            });
    }

    /// Triggers and rules of a table and of its partitions.
    fn fires(&self, key: &Key, relation: &Relation, kinds: Kinds, found: &mut Found) {
        for trigger in &relation.triggers {
            found.fires_triggers |= waits_for(&trigger.action, kinds);
        }
        for rule in &relation.rules {
            found.fires_rules |= waits_for(&rule.action, kinds);
        }
        if relation.kind != RelationKind::PartitionedTable {
            return;
        }
        for (other, _, part) in self.relations() {
            let parent = part.partition_of.as_ref().map(|(schema, name)| {
                let key = |name: &String| self.dialect.catalog_key(name);
                (key(schema), key(name))
            });
            if parent.as_ref() == Some(key) {
                found.maybe_more |= part.kind == RelationKind::ForeignTable;
                self.fires(&other, part, kinds, found);
            }
        }
    }

    /// Tables that refer to this one.
    fn referring(&self, target: &Key) -> Vec<(Key, &'a Relation, &'a ForeignKey)> {
        let key = |name: &str| self.dialect.catalog_key(name);
        let relations = self.relations();
        let relations = relations.filter(|(key, ..)| !matches!(self.changed.get(key), Some(None)));
        let all = relations.flat_map(|(other, _, relation)| {
            let keys = relation.foreign_keys.iter();
            keys.map(move |foreign| (other.clone(), relation, foreign))
        });
        all.filter(|(.., foreign)| {
            (key(&foreign.target_schema), key(&foreign.target_relation)) == *target
        })
        .collect()
    }

    fn shown(&self, key: &Key, relation: &Relation) -> Vec<String> {
        let schema = (!self.default_schemas().contains(&key.0)).then(|| key.0.clone());
        schema.into_iter().chain([relation.name.clone()]).collect()
    }

    /// Rows that go or change together with those of this table. `updated` are the columns that
    /// change, `None` when rows go.
    fn follow(&self, start: &Key, updated: Option<&[Ident]>, found: &mut Found) {
        if !self.follows_keys {
            return;
        }
        let key = |name: &String| self.dialect.catalog_key(name);
        let mut open = vec![(
            start.clone(),
            updated.map(|columns| {
                columns
                    .iter()
                    .map(|one| one.key.clone())
                    .collect::<Vec<_>>()
            }),
        )];
        let mut seen: HashSet<Key> = HashSet::new();
        while let Some((target, updated)) = open.pop() {
            for (other, relation, foreign) in self.referring(&target) {
                let action = match &updated {
                    None => &foreign.on_delete,
                    Some(columns) => {
                        let mut targets = foreign.target_columns.iter().map(key);
                        match targets.any(|target| columns.contains(&target)) {
                            true => &foreign.on_update,
                            false => &None,
                        }
                    }
                };
                let Some(action) = action.as_deref() else {
                    continue;
                };
                let goes = action == "CASCADE" && updated.is_none();
                if !goes && !matches!(action, "CASCADE" | "SET NULL" | "SET DEFAULT") {
                    continue;
                }
                let kinds: Kinds = if goes { &["delete"] } else { &["update"] };
                self.fires(&other, relation, kinds, found);
                for name in &relation.functions {
                    found.call(vec![name.clone()]);
                }
                if other != *start && !found.follower_keys.contains(&other) {
                    found.followers.push(self.shown(&other, relation));
                    found.follower_keys.push(other.clone());
                }
                if seen.insert(other.clone()) {
                    let changed = foreign.columns.iter().map(key).collect();
                    open.push((other, (!goes).then_some(changed)));
                }
            }
        }
    }

    /// `truncate … cascade` empties every table that refers to one, whatever its key says.
    fn follow_truncate(&self, start: &Key, found: &mut Found) {
        let mut open = vec![start.clone()];
        while let Some(target) = open.pop() {
            for (other, relation, _) in self.referring(&target) {
                if other != *start && !found.follower_keys.contains(&other) {
                    self.fires(&other, relation, &["truncate"], found);
                    found.followers.push(self.shown(&other, relation));
                    found.follower_keys.push(other.clone());
                    open.push(other);
                }
            }
        }
    }

    /// The statement comes before the next one.
    pub(crate) fn apply(&mut self, strict: &Strict, found: &Found) {
        self.has_new_followers |= strict.has_followers;
        let is_unclear = found.maybe_more
            || found.fires_triggers
            || found.fires_rules
            || !found.functions.is_empty();
        let first = strict.tables.first().map(|table| table.name.clone());
        let first = first.unwrap_or_default();
        match &strict.what {
            What::Insert { .. } | What::Update { .. } | What::Delete(_) | What::Truncate { .. } => {
                self.is_all_touched |= is_unclear;
                let keys = strict
                    .tables
                    .iter()
                    .filter_map(|table| self.find(&table.name));
                let keys: Vec<Key> = keys.map(|(key, _)| key).collect();
                self.touched.extend(keys);
                self.touched.extend(found.follower_keys.iter().cloned());
            }
            What::CreateTable {
                columns,
                if_missing,
                ..
            } => {
                self.is_all_touched |= is_unclear;
                if *if_missing && self.find(&first).is_some() {
                    return;
                }
                let columns = columns.as_ref();
                let columns =
                    columns.map(|columns| columns.iter().map(|one| one.key.clone()).collect());
                self.create(&first, columns, true);
            }
            What::CreateIndex(_) => self.is_all_touched |= is_unclear,
            What::Alter(parts) => self.alter(&first, parts, is_unclear),
            What::Drop { object, names, .. } => {
                if object != "table" {
                    return;
                }
                self.is_all_touched |= !found.followers.is_empty();
                for name in names {
                    if let Some((key, _)) = self.find(name) {
                        self.changed.insert(key, None);
                    }
                }
            }
            What::Code { object, name, .. } => match &**object {
                "view" | "synonym" => self.create(name, None, false),
                "trigger" | "rule" | "policy" => self.is_in_doubt = true,
                _ => {
                    self.routines.extend(name.last().map(|one| one.key.clone()));
                    // Members of a package.
                    self.is_in_doubt |= object == "package";
                }
            },
            What::Named(name) => {
                let last = name.last().map(|one| one.key.clone());
                self.types.extend(last.clone());
                self.sequences.extend(last);
            }
            What::Said(_) | What::Plain => {}
        }
    }

    /// The same for one that wasn't understood.
    pub(crate) fn apply_unread(&mut self, first_word: &str) {
        self.is_all_touched = true;
        self.is_in_doubt |= matches!(first_word, "create" | "alter" | "drop");
    }

    fn create(&mut self, name: &Name, columns: Option<Vec<String>>, is_ordinary: bool) {
        let Some(key) = self.new_key(name) else {
            self.is_in_doubt = true;
            return;
        };
        self.touched.insert(key.clone());
        let known = Known {
            columns,
            relation: None,
            is_ordinary,
        };
        self.changed.insert(key, Some(known));
    }

    fn alter(&mut self, name: &Name, parts: &[Part], is_unclear: bool) {
        self.is_all_touched |= is_unclear;
        let Some((mut key, mut known)) = self.find(name) else {
            self.is_in_doubt = true;
            return;
        };
        self.touched.insert(key.clone());
        for part in parts {
            let columns = known.columns.iter_mut();
            match part {
                Part::AddColumn(column) => {
                    columns.for_each(|all| all.push(column.key.clone()));
                }
                Part::DropColumn(column) => {
                    columns.for_each(|all| all.retain(|one| *one != column.key));
                }
                Part::RenameColumn(old, new) => {
                    for all in columns {
                        all.retain(|one| *one != old.key);
                        all.push(new.key.clone());
                    }
                }
                Part::Rename(new) => {
                    self.changed.insert(key.clone(), None);
                    key.1.clone_from(&new.key);
                    self.touched.insert(key.clone());
                }
                Part::Triggers(_) | Part::RowSecurity(_) => self.is_in_doubt = true,
                _ => {}
            }
        }
        self.changed.insert(key, Some(known));
    }
}

impl Found {
    fn call(&mut self, name: Vec<String>) {
        if !self.functions.contains(&name) {
            self.functions.push(name);
        }
    }
}

/// Whether a trigger or rule waits for one of these. What it waits for stands at the beginning.
fn waits_for(action: &str, kinds: Kinds) -> bool {
    let words = action
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase);
    let mut has_known = false;
    for word in words {
        if kinds.contains(&&*word) {
            return true;
        }
        if matches!(
            &*word,
            "for" | "when" | "execute" | "begin" | "do" | "where"
        ) {
            return !has_known;
        }
        has_known |= matches!(&*word, "insert" | "update" | "delete" | "truncate");
    }
    !has_known
}

/// Functions in what Oracle computes when a row changes: virtual columns and parts of indexes.
fn hidden_in(relation: &Relation, dialect: Dialect) -> Vec<Vec<String>> {
    let columns = relation.columns.iter();
    let columns = columns.filter_map(|column| column.generated.as_ref());
    let indexes = relation.indexes.iter().flat_map(|index| &index.parts);
    let indexes = indexes.filter_map(|part| match part {
        IndexPart::Expression(text) => Some(text),
        IndexPart::Column(_) => None,
    });
    let mut found = Vec::new();
    for text in columns.chain(indexes) {
        let mut lexer = Lexer::new(text, 0, dialect);
        let tokens: Vec<_> = std::iter::from_fn(|| lexer.next()).collect();
        for pair in tokens.windows(2) {
            let is_name = matches!(pair[0].kind, Kind::Word | Kind::Quoted);
            let name = text[pair[0].start..pair[0].end].trim_matches('"');
            if is_name && pair[1].is(b'(') && !dialect.only_computes(&name.to_lowercase()) {
                found.push(vec![name.to_owned()]);
            }
        }
    }
    found
}
