//! What the names of a request stand for: what the database says about them, and what the
//! statements before have changed. A statement does what its words say only when each name is what
//! it was taken for and each table is simple. A name that isn't a column can call a function, a
//! table can be a view or have a rule, and rows of other tables can follow.

use std::collections::{HashMap, HashSet};

use querent_core::facts::{Change, FollowUp, TableFacts};

use crate::{
    Dialect,
    action::quoted,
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
    /// Why it isn't simple.
    doubt: Option<&'static str>,
}

pub struct World<'a> {
    dialect: Dialect,
    /// `None` when nobody has asked the database.
    lookup: Option<&'a Lookup>,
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
    /// Keys still name the old one.
    has_new_names: bool,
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
}

impl<'a> World<'a> {
    /// `follows_keys` is false when the connection has foreign keys switched off.
    pub fn new(dialect: Dialect, lookup: Option<&'a Lookup>, follows_keys: bool) -> Self {
        Self {
            dialect,
            lookup,
            follows_keys,
            changed: HashMap::new(),
            routines: HashSet::new(),
            types: HashSet::new(),
            sequences: HashSet::new(),
            touched: HashSet::new(),
            is_all_touched: false,
            is_in_doubt: false,
            has_new_followers: false,
            has_new_names: false,
        }
    }

    fn known(&self, facts: &'a TableFacts) -> Option<(Key, Known<'a>)> {
        let key = (facts.schema.clone(), facts.name.clone());
        if let Some(changed) = self.changed.get(&key) {
            return changed.clone().map(|known| (key, known));
        }
        let columns = facts.columns.iter();
        let columns = columns.map(|column| self.dialect.catalog_key(column));
        let known = Known {
            columns: Some(columns.collect()),
            facts: Some(facts),
            doubt: facts.doubt,
        };
        Some((key, known))
    }

    fn find(&self, name: &Name) -> Option<(Key, Known<'a>)> {
        let new = self.new_key(name);
        if let Some(Some(known)) = self.changed.get(&new)
            && known.facts.is_none()
        {
            return Some((new, known.clone()));
        }
        let facts = self.lookup?.table(&object_name(name, self.dialect));
        match facts {
            Some(facts) => self.known(facts),
            // It can have this name only since a statement before.
            None => self.changed.get(&new)?.clone().map(|known| (new, known)),
        }
    }

    /// Where a new object goes.
    fn new_key(&self, name: &Name) -> Key {
        let facts = self.lookup.and_then(Lookup::facts);
        let name = object_name(name, self.dialect);
        let case = |text: String| match facts {
            Some(facts) if facts.ignores_case => text.to_lowercase(),
            _ => text,
        };
        let schema = name.schema.map(case);
        let new = || facts.map_or(String::new(), |facts| facts.new_schema.clone());
        (schema.unwrap_or_else(new), case(name.name))
    }

    fn is_routine(&self, name: &str) -> bool {
        let facts = self.lookup.and_then(Lookup::facts);
        self.routines.contains(name)
            || facts.is_some_and(|facts| facts.routines.iter().any(|one| one == name))
    }

    fn confirm_types(&self, strict: &Strict, found: &mut Found) {
        for name in &strict.types {
            let Some(last) = name.last() else {
                continue;
            };
            let doubt = match self.lookup {
                // Made by a statement before, as an enum.
                _ if self.types.contains(&last.key) => None,
                Some(lookup) => lookup.type_doubt(&object_name(name, self.dialect)),
                None => None,
            };
            if let Some(doubt) = doubt {
                found.doubt(format!("{} {doubt}", quoted(&[&last.shown])));
            }
        }
        for name in &strict.sequences {
            let is_known = name.last().is_some_and(|last| {
                let name = object_name(name, self.dialect);
                self.sequences.contains(&last.key)
                    || self.lookup.is_some_and(|lookup| lookup.is_sequence(&name))
            });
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
        if let What::Drop { object, names, .. } = &strict.what
            && object == "table"
        {
            for name in names {
                // One that isn't there makes the statement fail, or do nothing.
                let Some((key, known)) = self.find(name) else {
                    continue;
                };
                if let Some(doubt) = known.doubt {
                    found.doubt(format!("{} {doubt}", shown(name)));
                }
                if self.dialect == Dialect::Sqlite {
                    // It deletes the rows first, and what refers to them follows.
                    if self.has_new_names {
                        found.doubt("a statement before it gives a table another name");
                    }
                    self.follow(&key, None, &mut found);
                }
            }
        }
        if matches!(
            strict.what,
            What::Drop { .. } | What::Code { .. } | What::Named(_) | What::Said(_) | What::Plain
        ) {
            return found;
        }
        if let Some(doubt) = facts.and_then(|facts| facts.doubt) {
            found.doubt(format!("this database {doubt}"));
        }
        if self.is_in_doubt {
            found.doubt("a statement before it can change what this one does");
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
                found.doubt(format!("{name} isn't a table that this login can see"));
                tables.push(None);
                continue;
            };
            if let Some(doubt) = known.doubt {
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
        if self.has_new_followers {
            found.doubt("rows can follow along a key that a statement before it creates");
        }
        if self.has_new_names {
            found.doubt("a statement before it gives a table another name");
        }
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
            && !self.is_all_touched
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
        if matches!(self.changed.get(&key), Some(None)) {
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
    }

    /// `truncate … cascade` empties every table that refers to one, whatever its key says.
    fn follow_truncate(&self, start: &Key, found: &mut Found) {
        let mut open = vec![start.clone()];
        let mut seen = HashSet::from([start.clone()]);
        while let Some(target) = open.pop() {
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
    }

    /// The statement comes before the next one.
    pub(crate) fn apply(&mut self, strict: &Strict, found: &Found) {
        self.has_new_followers |= strict.has_followers;
        let is_unclear =
            !found.doubts.is_empty() || found.fires_triggers || !found.functions.is_empty();
        let first = strict.tables.first().map(|table| table.name.clone());
        let first = first.unwrap_or_default();
        match &strict.what {
            What::Insert { .. } | What::Update { .. } | What::Delete(_) | What::Truncate { .. } => {
                self.is_all_touched |= is_unclear;
                let tables = strict.tables.iter();
                let keys = tables.filter_map(|table| self.find(&table.name));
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
                // What its columns call, every later change calls too. A query has run only once.
                let doubt = match found.doubts.is_empty() {
                    true => columns.as_ref().and_then(|_| lasting_doubt(found)),
                    false => lasting_doubt(found),
                };
                self.create(&first, columns, doubt);
            }
            What::Care => self.is_all_touched |= is_unclear,
            What::CreateIndex(_) => {
                self.is_all_touched |= is_unclear;
                if let (Some(doubt), Some((key, mut known))) =
                    (lasting_doubt(found), self.find(&first))
                {
                    known.doubt = known.doubt.or(Some(doubt));
                    self.changed.insert(key, Some(known));
                }
            }
            What::Alter(parts) => self.alter(&first, parts, lasting_doubt(found)),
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
                "view" | "synonym" => self.create(name, None, Some("is no table")),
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

    fn create(&mut self, name: &Name, columns: Option<Vec<String>>, doubt: Option<&'static str>) {
        let key = self.new_key(name);
        self.touched.insert(key.clone());
        let known = Known {
            columns,
            facts: None,
            doubt,
        };
        self.changed.insert(key, Some(known));
    }

    /// `doubt`: what is wrong with the table from now on.
    fn alter(&mut self, name: &Name, parts: &[Part], doubt: Option<&'static str>) {
        self.is_all_touched |= doubt.is_some();
        let Some((mut key, mut known)) = self.find(name) else {
            self.is_in_doubt = true;
            return;
        };
        known.doubt = known.doubt.or(doubt);
        self.touched.insert(key.clone());
        for part in parts {
            let columns = known.columns.iter_mut();
            match part {
                Part::AddColumn(column) => {
                    columns.for_each(|all| all.push(column.key.clone()));
                }
                Part::DropColumn(column, _) => {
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
                    let (home, name) = self.new_key(new);
                    let moves = new.len() > 1 || self.dialect == Dialect::Mysql;
                    key = (if moves { home } else { key.0 }, name);
                    self.touched.insert(key.clone());
                    self.has_new_names = true;
                }
                Part::Triggers(_) | Part::RowSecurity(_) => self.is_in_doubt = true,
                _ => {}
            }
        }
        self.changed.insert(key, Some(known));
    }
}

/// Why a table isn't simple any more after a statement that has changed what belongs to it.
fn lasting_doubt(found: &Found) -> Option<&'static str> {
    match (found.doubts.is_empty(), found.functions.is_empty()) {
        (true, true) => None,
        (true, false) => Some("calls a function since a statement before"),
        (false, _) => Some("isn't simple since a statement before"),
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

    fn fires(&mut self, facts: &TableFacts, kinds: &[Change]) {
        let mut triggers = facts.triggers.iter();
        self.fires_triggers |= triggers.any(|one| kinds.contains(one));
    }
}
