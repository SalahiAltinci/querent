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

    /// Notes a table whose rows follow, and returns what is known about it.
    fn follower(
        &self,
        (schema, name): (&str, &str),
        start: &Key,
        kind: Change,
        found: &mut Found,
    ) -> Option<Key> {
        let key = (schema.to_owned(), name.to_owned());
        if matches!(self.changed.get(&key), Some(None)) {
            return None;
        }
        let shown = self.shown(schema, name);
        if key != *start && !found.follower_keys.contains(&key) {
            found.followers.push(shown.clone());
            found.follower_keys.push(key.clone());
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
    /// change, `None` when rows go.
    fn follow(&self, start: &Key, updated: Option<&[Ident]>, found: &mut Found) {
        if !self.follows_keys {
            return;
        }
        let key = |name: &String| self.dialect.catalog_key(name);
        let keys = |columns: &[Ident]| columns.iter().map(|one| one.key.clone()).collect();
        let mut open: Vec<(Key, Option<Vec<String>>)> = vec![(start.clone(), updated.map(keys))];
        let mut seen: HashSet<Key> = HashSet::new();
        while let Some((target, updated)) = open.pop() {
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
                let Some(other) = self.follower(name, start, kind, found) else {
                    continue;
                };
                if seen.insert(other.clone()) {
                    let changed = reference.columns.iter().map(key).collect();
                    open.push((other, (!goes).then_some(changed)));
                }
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
                if let Some(other) = self.follower(name, start, Change::Truncate, found)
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
                // What is wrong with its columns is wrong with every later change too.
                let doubt = (!found.doubts.is_empty()).then_some("isn't simple");
                self.create(&first, columns, doubt);
            }
            What::CreateIndex(_) | What::Care => self.is_all_touched |= is_unclear,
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

    fn alter(&mut self, name: &Name, parts: &[Part], is_unclear: bool) {
        self.is_all_touched |= is_unclear;
        let Some((mut key, mut known)) = self.find(name) else {
            self.is_in_doubt = true;
            return;
        };
        if is_unclear {
            known.doubt = known.doubt.or(Some("isn't simple"));
        }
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
                    key.1.clone_from(&self.new_key(&vec![new.clone()]).1);
                    self.touched.insert(key.clone());
                }
                Part::Triggers(_) | Part::RowSecurity(_) => self.is_in_doubt = true,
                _ => {}
            }
        }
        self.changed.insert(key, Some(known));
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
