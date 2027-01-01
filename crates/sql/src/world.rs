//! What the names of a request stand for: what the database says about them, and what the
//! statements before have changed. A statement does what its words say only when each name is what
//! it was taken for and each table is simple. A name that isn't a column can call a function, a
//! table can be a view or have a rule, and rows of other tables can follow.

use std::collections::{HashMap, HashSet};

use querent_core::facts::{Change, FollowUp, TableFacts};

use crate::{
    Dialect,
    action::{NAMES, quoted},
    lookup::{Lookup, object_name},
    strict::{Conflict, Ident, Name, Part, Strict, What, is_innodb},
};

/// Schema and name, as the database has them.
type Key = (String, String);

#[derive(Clone)]
struct Known<'a> {
    /// `None` when nobody can say them.
    columns: Option<Vec<String>>,
    /// A table that the request creates has nothing here.
    facts: Option<&'a TableFacts>,
}

/// What a statement before may have made untrue of what the database said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Changed {
    Nothing,
    /// What names stand for, and what follows a change of rows.
    Names,
    /// Also what runs when something is created or dropped.
    Everything,
}

pub struct World<'a> {
    dialect: Dialect,
    /// `None` when nobody has asked the database.
    lookup: Option<&'a Lookup>,
    /// Whether the server follows the keys of tables that refer to others.
    follows_keys: bool,
    /// Once it isn't `Nothing`, the rest of this doesn't matter any more.
    before: Changed,
    /// Created, changed or dropped by the request. `None` when it is gone.
    tables: HashMap<Key, Option<Known<'a>>>,
    /// An `enum` or a sequence that the request creates.
    named: HashSet<Key>,
    /// Tables whose rows or columns a statement before has changed.
    touched: HashSet<Key>,
    /// The tables that the keys of the request lead to, and which changes there rows follow. `None`
    /// when nobody knows which table it is.
    followed: Vec<(Option<Key>, Change)>,
}

/// What becomes of the rows of one table, as far as it was followed.
#[derive(Default)]
struct Fate {
    go: bool,
    /// Columns that change.
    columns: HashSet<String>,
}

/// What the names of one statement turned out to be.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// Why it can do more than it says. Empty when everything is known and simple.
    pub doubts: Vec<String>,
    /// Functions of people that it calls, also without naming them.
    pub functions: Vec<Vec<String>>,
    pub fires_triggers: bool,
    /// Tables whose rows follow.
    pub followers: Vec<Vec<String>>,
    /// Other rows of the table itself go, because a key of it leads to itself.
    pub own_rows_go: bool,
    /// The same for rows that change.
    pub own_rows_change: bool,
    /// The table itself, when keys lead back to it over others.
    pub comes_back: Option<Vec<String>>,
    /// The schema that a new name without one means, when the table is in another one.
    pub new_home: Option<String>,
    /// Its condition can be tried without running anything of other people, and means now what it
    /// will mean then.
    pub can_count: bool,
    /// A rollback may leave something of it.
    pub may_stay: bool,
    follower_keys: Vec<Key>,
    /// Those of the followers whose triggers run.
    firing: HashSet<Key>,
}

impl<'a> World<'a> {
    /// `follows_keys` is false when the connection has foreign keys switched off.
    pub fn new(dialect: Dialect, lookup: Option<&'a Lookup>, follows_keys: bool) -> Self {
        Self {
            dialect,
            lookup,
            follows_keys,
            before: Changed::Nothing,
            tables: HashMap::new(),
            named: HashSet::new(),
            touched: HashSet::new(),
            followed: Vec::new(),
        }
    }

    fn known(&self, facts: &'a TableFacts) -> Option<(Key, Known<'a>)> {
        let key = (facts.schema.clone(), facts.name.clone());
        if let Some(changed) = self.tables.get(&key) {
            return changed.clone().map(|known| (key, known));
        }
        let columns = facts.columns.iter();
        let columns = columns.map(|column| self.dialect.catalog_key(column));
        let known = Known {
            columns: Some(columns.collect()),
            facts: Some(facts),
        };
        Some((key, known))
    }

    fn find(&self, name: &Name) -> Option<(Key, Known<'a>)> {
        let new = self.new_key(name);
        if let Some(Some(known)) = self.tables.get(&new)
            && known.facts.is_none()
        {
            return Some((new, known.clone()));
        }
        let facts = self.lookup?.table(&object_name(name, self.dialect));
        match facts {
            Some(facts) => self.known(facts),
            // It can have this name only since a statement before.
            None => self.tables.get(&new)?.clone().map(|known| (new, known)),
        }
    }

    /// Where a new object goes.
    fn new_key(&self, name: &Name) -> Key {
        let facts = self.lookup.and_then(Lookup::facts);
        let name = object_name(name, self.dialect);
        let new = || facts.map_or(String::new(), |facts| facts.new_schema.clone());
        (
            name.schema.map_or_else(new, |schema| self.folded(&schema)),
            self.folded(&name.name),
        )
    }

    fn folded(&self, text: &str) -> String {
        let facts = self.lookup.and_then(Lookup::facts);
        match facts.is_some_and(|facts| facts.ignores_case) {
            true => text.to_lowercase(),
            false => text.to_owned(),
        }
    }

    /// Whether this table is where a new one with this name would go.
    fn is_at(&self, (schema, name): &Key, new: &Key) -> bool {
        (self.folded(schema), self.folded(name)) == *new
    }

    /// Whether nothing else that the request names is called like this, in whatever schema. Only
    /// then no name means something else once it is there.
    fn is_new(&self, name: &Name) -> bool {
        let Some(lookup) = self.lookup else {
            return false;
        };
        let new = self.new_key(name);
        let mut made = self.tables.iter().filter(|(_, known)| {
            let known = known.as_ref();
            known.is_some_and(|known| known.facts.is_none())
        });
        !made.any(|(key, _)| key.1 == new.1)
            && !self.named.iter().any(|key| key.1 == new.1)
            // Also one that a statement before has dropped: keys still lead to its name, and what
            // the database has said about it isn't true for the new one.
            && lookup.tables_called(&new.1).next().is_none()
            && !lookup.has_type_or_sequence(&new.1)
    }

    fn is_routine(&self, name: &str) -> bool {
        let facts = self.lookup.and_then(Lookup::facts);
        facts.is_some_and(|facts| facts.routines.iter().any(|one| one == name))
    }

    fn confirm_types(&self, strict: &Strict, found: &mut Found) {
        for name in &strict.types {
            let Some(last) = name.last() else {
                continue;
            };
            let doubt = match self.lookup {
                _ if self.named.contains(&self.new_key(name)) => None,
                Some(lookup) => lookup.type_doubt(&object_name(name, self.dialect)),
                None => None,
            };
            if let Some(doubt) = doubt {
                found.doubt(format!("{} {doubt}", quoted(&[&last.shown])));
            }
        }
        for name in &strict.sequences {
            let is_known = self.named.contains(&self.new_key(name)) || {
                let name = object_name(name, self.dialect);
                self.lookup.is_some_and(|lookup| lookup.is_sequence(&name))
            };
            if !is_known {
                found.doubt(format!("{} isn't a sequence", shown(name)));
            }
        }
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
        for name in &strict.reaching {
            found.doubt(format!(
                "{} can run what stands only in its values",
                quoted(&[name])
            ));
        }
        let facts = self.lookup.and_then(Lookup::facts);
        if facts.is_none() {
            found.doubt("nobody has asked the database what its names stand for");
        }
        let changes_rows = matches!(
            strict.what,
            What::Insert { .. } | What::Update { .. } | What::Delete(_) | What::Truncate { .. }
        );
        let is_definition = match strict.what {
            What::Truncate { .. } => self.dialect == Dialect::Oracle,
            What::Care => false,
            _ => !changes_rows,
        };
        if is_definition && let Some(doubt) = facts.and_then(|facts| facts.definition_doubt) {
            found.doubt(format!("this database {doubt}"));
        }
        let drops_tables = matches!(&strict.what, What::Drop { object, .. } if object == "table");
        // The words for these don't depend on what their names stand for.
        let is_by_name = !drops_tables
            && matches!(
                strict.what,
                What::Drop { .. }
                    | What::Code { .. }
                    | What::Named(_)
                    | What::Said(_)
                    | What::Comment
                    | What::Plain
            );
        let matters = match is_by_name {
            true => Changed::Everything,
            false => Changed::Names,
        };
        if self.before >= matters {
            found.doubt("a statement before it can change what this one does");
        }
        if let What::Drop { names, .. } = &strict.what
            && drops_tables
        {
            for name in names {
                let Some((key, known)) = self.find(name) else {
                    // One that isn't there makes the statement fail, or do nothing. But the name
                    // of one that has gone can lead to another schema now.
                    if self.tables.values().any(Option::is_none) {
                        found.doubt("a statement before it has dropped a table");
                    }
                    continue;
                };
                if let Some(doubt) = known.facts.and_then(|facts| facts.doubt) {
                    found.doubt(format!("{} {doubt}", shown(name)));
                }
                if self.dialect == Dialect::Sqlite {
                    // It deletes the rows first, and what refers to them follows.
                    self.follow(&key, None, &mut found);
                }
            }
        }
        if is_by_name || drops_tables {
            return found;
        }
        if let Some(doubt) = facts.and_then(|facts| facts.doubt) {
            found.doubt(format!("this database {doubt}"));
        }
        self.confirm_types(strict, &mut found);
        self.confirm_names(strict, &mut found);
        self.confirm_change(strict, &mut found);
        found
    }

    /// What each table and each column is.
    fn confirm_names(&self, strict: &Strict, found: &mut Found) {
        // The first one of `create table` isn't there yet.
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
                let name = shown(&table.name);
                // Afterwards it can be one.
                if self.before == Changed::Nothing {
                    found.doubt(format!("{name} isn't a table that this login can see"));
                }
                tables.push(None);
                continue;
            };
            if let Some(doubt) = known.facts.and_then(|facts| facts.doubt) {
                found.doubt(format!("{} {doubt}", shown(&table.name)));
            }
            found.may_stay |= known.facts.is_some_and(|facts| facts.keeps_changes);
            tables.push(known.columns);
        }
        if let (What::Alter(parts), Some(Some(columns))) = (&strict.what, tables.first_mut()) {
            let is_other = |part: &Part| matches!(part, Part::Engine(name) if !is_innodb(name));
            if parts.iter().any(is_other) {
                found.doubt("this engine can keep the rows elsewhere, or lose them");
            }
            let mut new_names = parts.iter().filter_map(|part| match part {
                Part::Rename(name) if name.len() == 1 => Some(name),
                _ => None,
            });
            // MySQL moves the table into the current schema then.
            if self.dialect == Dialect::Mysql
                && let Some(new) = new_names.next_back()
                && let Some(table) = strict.tables.first()
                && let Some((key, _)) = self.find(&table.name)
            {
                let home = self.new_key(new).0;
                found.new_home = (home != key.0).then_some(home);
            }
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
            let name = &column.name.shown;
            match self.is_routine(&column.name.key) {
                true => found.call(vec![name.clone()]),
                false if self.before != Changed::Nothing => {}
                false => found.doubt(format!("{} isn't a column of its table", quoted(&[name]))),
            }
        }
    }

    /// What happens besides, when rows change.
    fn confirm_change(&self, strict: &Strict, found: &mut Found) {
        use Change::{Delete, Insert, Truncate, Update};
        let (kinds, updated, deletes): (&[Change], &[Ident], bool) = match &strict.what {
            What::Insert {
                conflict, updated, ..
            } => match conflict {
                Conflict::None => (&[Insert], &[], false),
                Conflict::Update => (&[Insert, Update], updated, false),
                Conflict::Replace => (&[Insert, Delete], &[], true),
            },
            What::Update { columns, .. } => (&[Update], columns, false),
            What::Delete(_) => (&[Delete], &[], true),
            What::Truncate { .. } => (&[Truncate], &[], false),
            _ => return,
        };
        let tables = match strict.what {
            What::Truncate { .. } => &strict.tables[..],
            _ => strict.tables.get(..1).unwrap_or_default(),
        };
        for table in tables {
            let Some((key, known)) = self.find(&table.name) else {
                continue;
            };
            if let Some(facts) = known.facts {
                found.fires(facts, kinds);
            }
            if let What::Truncate { cascade: true } = strict.what {
                self.follow_truncate(&key, found);
            } else if deletes {
                self.follow(&key, None, found);
            } else if !updated.is_empty() {
                self.follow(&key, Some(updated), found);
            }
        }
        found.can_count = found.doubts.is_empty()
            && found.functions.is_empty()
            && strict.tables.iter().all(|table| {
                let found = self.find(&table.name);
                found.is_none_or(|(key, _)| !self.touched.contains(&key))
            });
    }

    fn shown(&self, schema: &str, name: &str) -> Vec<String> {
        let facts = self.lookup.and_then(Lookup::facts);
        let is_usual = facts.is_some_and(|facts| facts.new_schema == schema);
        let schema = (!is_usual && !schema.is_empty()).then(|| schema.to_owned());
        schema.into_iter().chain([name.to_owned()]).collect()
    }

    /// Notes a table whose rows follow those of `target`, and returns what is known about it.
    fn follower(
        &self,
        (schema, name): (&str, &str),
        target: &Key,
        start: &Key,
        kind: Change,
        found: &mut Found,
    ) -> Option<Key> {
        let key = (schema.to_owned(), name.to_owned());
        if matches!(self.tables.get(&key), Some(None)) {
            return None;
        }
        let shown = self.shown(schema, name);
        if key != *start {
            if !found.follower_keys.contains(&key) {
                found.followers.push(shown.clone());
                found.follower_keys.push(key.clone());
            }
        } else if target != start {
            found.comes_back = Some(shown.clone());
        } else if kind == Change::Delete {
            found.own_rows_go = true;
        } else {
            found.own_rows_change = true;
        }
        match self.lookup.and_then(|lookup| lookup.exact(schema, name)) {
            Some(facts) => {
                if let Some(doubt) = facts.doubt {
                    found.doubt(format!("{} {doubt}", quoted(&shown)));
                }
                found.may_stay |= facts.keeps_changes;
                found.fires(facts, &[kind]);
                if facts.triggers.contains(&kind) {
                    found.firing.insert(key.clone());
                }
            }
            None => found.doubt(format!(
                "nobody knows what hangs on the rows of {}",
                quoted(&shown)
            )),
        }
        Some(key)
    }

    fn facts_of(&self, key: &Key) -> Option<&'a TableFacts> {
        self.lookup?.exact(&key.0, &key.1)
    }

    /// Rows that go or change together with those of this table. `updated` are the columns that
    /// change, `None` when rows go. A table can be reached on several ways, and come to another end
    /// on each of them, so each table is left only when nothing new happens to it.
    fn follow(&self, start: &Key, updated: Option<&[Ident]>, found: &mut Found) {
        if !self.follows_keys {
            return;
        }
        // These take keys to a table that isn't there, and it has them from its first row on.
        if matches!(self.dialect, Dialect::Mysql | Dialect::Sqlite)
            && self.facts_of(start).is_none()
        {
            found.doubt("rows can follow along a key that has waited for its table");
        }
        let key = |name: &String| self.dialect.catalog_key(name);
        let changed = |table: &Key, named: Vec<String>| -> Vec<String> {
            let besides = self.facts_of(table).into_iter();
            let besides = besides.flat_map(|facts| facts.also_change.iter().map(key));
            named.into_iter().chain(besides).collect()
        };
        let named = updated.map(|columns| columns.iter().map(|one| one.key.clone()).collect());
        let first = named.map(|named| changed(start, named));
        let mut open: Vec<(Key, Option<Vec<String>>)> = vec![(start.clone(), first)];
        let mut fates: HashMap<Key, Fate> = HashMap::new();
        while let Some((target, updated)) = open.pop() {
            let fate = fates.entry(target.clone()).or_default();
            let updated = match updated {
                None if fate.go => continue,
                None => {
                    fate.go = true;
                    None
                }
                Some(mut columns) => {
                    columns.retain(|column| fate.columns.insert(column.clone()));
                    if columns.is_empty() {
                        continue;
                    }
                    Some(columns)
                }
            };
            let change = match updated {
                None => Change::Delete,
                Some(_) => Change::Update,
            };
            self.follow_new_keys(&target, change, found);
            let references = self.facts_of(&target).map(|facts| &facts.referred_by);
            for reference in references.into_iter().flatten() {
                let action = match &updated {
                    None => reference.on_delete,
                    Some(columns) => {
                        let mut targets = reference.target_columns.iter().map(key);
                        match targets.any(|target| columns.contains(&target)) {
                            true => reference.on_update,
                            false => FollowUp::Nothing,
                        }
                    }
                };
                if action == FollowUp::Nothing {
                    continue;
                }
                let goes = action == FollowUp::Cascade && updated.is_none();
                let kind = if goes { Change::Delete } else { Change::Update };
                let name = (&*reference.schema, &*reference.name);
                let Some(other) = self.follower(name, &target, start, kind, found) else {
                    continue;
                };
                let named = reference.columns.iter().map(key).collect();
                let columns = (!goes).then(|| changed(&other, named));
                open.push((other, columns));
            }
        }
        found.put_triggers_first();
    }

    fn follow_new_keys(&self, target: &Key, change: Change, found: &mut Found) {
        let mut keys = self.followed.iter();
        let is_it = |to: &Option<Key>| to.as_ref().is_none_or(|to| to == target);
        if keys.any(|(to, when)| *when == change && is_it(to)) {
            found.doubt("rows can follow along a key that a statement before it creates");
        }
    }

    /// `truncate … cascade` empties every table that refers to one, whatever its key says.
    fn follow_truncate(&self, start: &Key, found: &mut Found) {
        let mut open = vec![start.clone()];
        let mut seen = HashSet::from([start.clone()]);
        while let Some(target) = open.pop() {
            self.follow_new_keys(&target, Change::Truncate, found);
            let references = self.facts_of(&target).map(|facts| &facts.referred_by);
            for reference in references.into_iter().flatten() {
                let name = (&*reference.schema, &*reference.name);
                if let Some(other) = self.follower(name, &target, start, Change::Truncate, found)
                    && seen.insert(other.clone())
                {
                    open.push(other);
                }
            }
        }
        found.put_triggers_first();
    }

    /// The statement comes before the next one. What the database said still holds only when it is
    /// one of a few that are known to change nothing of it, or nothing but what is noted here.
    pub(crate) fn apply(&mut self, strict: &Strict, found: &Found) {
        let first = strict.tables.first().map(|table| table.name.clone());
        let first = first.unwrap_or_default();
        let is_clear =
            found.doubts.is_empty() && found.functions.is_empty() && !found.fires_triggers;
        let changed = match (is_clear, self.is_harmless(&strict.what, &first)) {
            (false, _) => Changed::Everything,
            (true, false) => Changed::Names,
            (true, true) => Changed::Nothing,
        };
        self.before = self.before.max(changed);
        if self.before == Changed::Nothing {
            self.note(strict, &first, found);
        }
    }

    /// The same for one that wasn't understood.
    pub(crate) fn apply_unread(&mut self) {
        self.before = Changed::Everything;
    }

    /// The list. Each of these has no doubt itself and calls no function of somebody, so the
    /// tables that it leaves are as simple as before.
    fn is_harmless(&self, what: &What, first: &Name) -> bool {
        match what {
            What::Insert { .. } | What::Update { .. } | What::Delete(_) | What::Truncate { .. } => {
                true
            }
            // With a query, some servers put its rows into a table that is there.
            What::CreateTable {
                columns,
                if_missing,
                ..
            } => *if_missing && columns.is_some() && self.is_there(first) || self.is_new(first),
            What::CreateIndex(_) | What::Comment => true,
            // An `enum` runs nothing, and a sequence is only asked for numbers.
            What::Named(name) => self.is_new(name),
            What::Alter(parts) => {
                let facts = self.find(first).and_then(|(_, known)| known.facts);
                parts.iter().all(|part| self.is_harmless_part(part, facts))
            }
            // Whoever names it afterwards finds nothing here, and that is a doubt.
            What::Drop {
                object, cascade, ..
            } => object == "table" && !cascade,
            What::Code { .. } | What::Said(_) | What::Care | What::Plain => false,
        }
    }

    fn is_harmless_part(&self, part: &Part, table: Option<&TableFacts>) -> bool {
        match part {
            // `a.b` can be a call of `b`, as long as there is no such column. And a key of SQLite
            // can wait for a column, which then may change by itself.
            Part::AddColumn(name) => {
                let keys = table.into_iter().flat_map(|table| &table.referred_by);
                let mut awaited = keys.flat_map(|key| &key.target_columns);
                !self.is_routine(&name.key)
                    && !awaited.any(|one| self.dialect.catalog_key(one) == name.key)
            }
            // What may be in a column, and what new rows get. Of a key, `followed` takes note.
            Part::ChangeColumn(_) | Part::SetDefault(_) | Part::AddConstraint | Part::AddIndex => {
                true
            }
            Part::DropColumn(..)
            | Part::RenameColumn(..)
            | Part::Rename(_)
            | Part::ChangeType(_)
            | Part::ChangeValues(_)
            | Part::DropConstraint(..)
            | Part::DropIndex(_)
            | Part::EmptyPartition(_)
            | Part::DropPartition(_)
            | Part::RowSecurity(_)
            | Part::Triggers(_)
            | Part::Owner
            | Part::Engine(_)
            | Part::Other(_) => false,
        }
    }

    /// Whether `create table if not exists` does nothing. One in another schema, where the name is
    /// looked for too, doesn't keep the server from creating it.
    fn is_there(&self, name: &Name) -> bool {
        let new = self.new_key(name);
        self.find(name)
            .is_some_and(|(key, _)| self.is_at(&key, &new))
    }

    /// `table` has them.
    fn note_keys(&mut self, strict: &Strict, table: &Key) {
        for (name, change) in &strict.followed {
            // Here a name without a schema means a table beside this one.
            let is_beside = matches!(self.dialect, Dialect::Mysql | Dialect::Sqlite);
            let target = self.find(name).map(|(key, _)| key);
            let target = target.filter(|key| !is_beside || name.len() > 1 || key.0 == table.0);
            self.followed.push((target, *change));
        }
    }

    /// What a harmless statement has changed.
    fn note(&mut self, strict: &Strict, first: &Name, found: &Found) {
        match &strict.what {
            What::CreateTable { .. } if self.is_there(first) => {}
            What::CreateTable { columns, .. } => {
                let key = self.new_key(first);
                let columns = columns.as_ref().map(|columns| {
                    let keys = columns.iter().map(|one| one.key.clone());
                    keys.collect()
                });
                let known = Known {
                    columns,
                    facts: None,
                };
                self.touched.insert(key.clone());
                self.tables.insert(key.clone(), Some(known));
                self.note_keys(strict, &key);
            }
            What::Alter(parts) => {
                let Some((key, mut known)) = self.find(first) else {
                    return;
                };
                self.note_keys(strict, &key);
                let new = parts.iter().filter_map(|part| match part {
                    Part::AddColumn(name) => Some(name.key.clone()),
                    _ => None,
                });
                known
                    .columns
                    .iter_mut()
                    .for_each(|all| all.extend(new.clone()));
                self.touched.insert(key.clone());
                self.tables.insert(key, Some(known));
            }
            What::Drop { names, .. } => {
                for name in names {
                    if let Some((key, _)) = self.find(name) {
                        self.tables.insert(key, None);
                    }
                }
                self.touched.extend(found.follower_keys.iter().cloned());
            }
            What::Named(name) => {
                self.named.insert(self.new_key(name));
            }
            What::Insert { .. } | What::Update { .. } | What::Delete(_) | What::Truncate { .. } => {
                let tables = strict.tables.iter();
                let keys = tables.filter_map(|table| self.find(&table.name));
                let keys: Vec<Key> = keys.map(|(key, _)| key).collect();
                self.touched.extend(keys);
                self.touched.extend(found.follower_keys.iter().cloned());
            }
            What::CreateIndex(_)
            | What::Comment
            | What::Code { .. }
            | What::Said(_)
            | What::Care
            | What::Plain => {}
        }
    }
}

fn shown(name: &Name) -> String {
    let parts: Vec<&str> = name.iter().map(|part| &*part.shown).collect();
    quoted(&parts)
}

impl Found {
    fn call(&mut self, name: Vec<String>) {
        if !self.functions.contains(&name) {
            self.functions.push(name);
        }
    }

    fn doubt(&mut self, why: impl Into<String>) {
        let why = why.into();
        if !self.doubts.contains(&why) {
            self.doubts.push(why);
        }
    }

    /// Only the first few followers have room in the words.
    fn put_triggers_first(&mut self) {
        if self.followers.len() <= NAMES {
            return;
        }
        let names = std::mem::take(&mut self.followers);
        let keys = std::mem::take(&mut self.follower_keys);
        let mut both: Vec<_> = names.into_iter().zip(keys).collect();
        both.sort_by_key(|(_, key)| !self.firing.contains(key));
        (self.followers, self.follower_keys) = both.into_iter().unzip();
    }

    fn fires(&mut self, facts: &TableFacts, kinds: &[Change]) {
        let mut triggers = facts.triggers.iter();
        self.fires_triggers |= triggers.any(|one| kinds.contains(one));
    }
}
