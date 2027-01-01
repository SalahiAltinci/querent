//! What the database has to be asked before anybody can say what a request does, and its answers.

use std::collections::{HashMap, HashSet};

use querent_core::{
    DatabaseKind,
    facts::{Doubt, Facts, FollowUp, NO_TYPE, ObjectName, Question, TableFacts},
};

use crate::{
    Asked, Dialect,
    strict::{self, Conflict, Ident, Name, What},
};

/// Tables that are looked at because their rows follow. What is behind more of them stays unknown.
const FOLLOWERS: usize = 200;

/// Which keys of other tables matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Follow {
    Nothing,
    /// Those that say that rows go or change too.
    Rules,
    /// `truncate … cascade` empties every table that refers to one.
    All,
}

/// Asks in rounds: the names of the statements first, then the tables whose rows follow.
pub struct Lookup {
    question: Question,
    follow: Follow,
    facts: Option<Facts>,
    /// By schema and name, as the database has them.
    followers: HashMap<(String, String), Option<TableFacts>>,
    /// The open question, when it is about followers.
    open: Vec<ObjectName>,
}

/// A name as the database would take it.
pub(crate) fn object_name(name: &Name, dialect: Dialect) -> ObjectName {
    let text = |part: &Ident| match dialect {
        // Whether capitals matter depends on the server.
        Dialect::Mysql => part.shown.clone(),
        _ => part.key.clone(),
    };
    let (last, schema) = match &name[..] {
        [.., schema, last] => (Some(last), Some(schema)),
        [last] => (Some(last), None),
        [] => (None, None),
    };
    ObjectName {
        schema: schema.map(text),
        name: last.map(text).unwrap_or_default(),
    }
}

/// Whether capitals matter isn't asked: two names too many count as the same, never one too few.
fn is_called(asked: &ObjectName, name: &str) -> bool {
    asked.name.to_lowercase() == name.to_lowercase()
}

fn add<T: PartialEq>(list: &mut Vec<T>, one: T) {
    if !list.contains(&one) {
        list.push(one);
    }
}

impl Lookup {
    /// `None` when the names of this kind of database can't mean something else.
    pub fn new(asked: &[Asked], kind: DatabaseKind) -> Option<Self> {
        Self::of(asked.iter().map(|one| &*one.text), kind)
    }

    pub(crate) fn of<'a>(
        statements: impl Iterator<Item = &'a str>,
        kind: DatabaseKind,
    ) -> Option<Self> {
        let dialect = Dialect::of(kind)?;
        let mut question = Question::default();
        let mut follow = Follow::Nothing;
        for text in statements {
            let Some(strict) = strict::read(text, dialect) else {
                continue;
            };
            for table in &strict.tables {
                add(&mut question.tables, object_name(&table.name, dialect));
            }
            for (name, _) in &strict.followed {
                add(&mut question.tables, object_name(name, dialect));
            }
            for name in &strict.types {
                add(&mut question.types, object_name(name, dialect));
            }
            for name in &strict.sequences {
                add(&mut question.sequences, object_name(name, dialect));
            }
            for name in &strict.built_in {
                add(&mut question.routines, dialect.key(name, false));
            }
            for column in &strict.columns {
                add(&mut question.routines, column.name.key.clone());
            }
            follow = follow.max(match &strict.what {
                What::Update { .. } | What::Delete(_) => Follow::Rules,
                What::Insert {
                    conflict: Conflict::Update | Conflict::Replace,
                    ..
                } => Follow::Rules,
                What::Truncate { cascade: true } => Follow::All,
                What::Drop { object, names, .. } if object == "table" => {
                    for name in names {
                        add(&mut question.tables, object_name(name, dialect));
                    }
                    match dialect {
                        // It deletes the rows first.
                        Dialect::Sqlite => Follow::Rules,
                        _ => Follow::Nothing,
                    }
                }
                _ => Follow::Nothing,
            });
        }
        Some(Self {
            question,
            follow,
            facts: None,
            followers: HashMap::new(),
            open: Vec::new(),
        })
    }

    /// What to ask now. `None` when everything is known.
    pub fn question(&mut self) -> Option<Question> {
        let Some(facts) = &self.facts else {
            return Some(self.question.clone());
        };
        let mut known: HashSet<(String, String)> = self.followers.keys().cloned().collect();
        let tables = facts.tables.iter().flatten();
        known.extend(tables.map(|table| (table.schema.clone(), table.name.clone())));
        let mut open = Vec::new();
        for table in self.all_tables() {
            for reference in &table.referred_by {
                let matters = match self.follow {
                    Follow::Nothing => false,
                    Follow::Rules => {
                        [reference.on_delete, reference.on_update] != [FollowUp::Nothing; 2]
                    }
                    Follow::All => true,
                };
                let key = (reference.schema.clone(), reference.name.clone());
                if matters && known.len() < FOLLOWERS && known.insert(key) {
                    open.push(ObjectName::of(&reference.schema, &reference.name));
                }
            }
        }
        self.open = open;
        (!self.open.is_empty()).then(|| Question {
            tables: self.open.clone(),
            ..Question::default()
        })
    }

    /// The answer to the last question.
    pub fn answer(&mut self, facts: Facts) {
        if self.facts.is_none() {
            self.facts = Some(facts);
            return;
        }
        let mut tables = facts.tables.into_iter();
        for name in std::mem::take(&mut self.open) {
            let key = (name.schema.unwrap_or_default(), name.name);
            self.followers.insert(key, tables.next().flatten());
        }
    }

    fn all_tables(&self) -> impl Iterator<Item = &TableFacts> {
        let first = self.facts.iter().flat_map(|facts| &facts.tables);
        first.chain(self.followers.values()).flatten()
    }

    /// Every table that was found, with its schema.
    pub fn tables(&self) -> Vec<ObjectName> {
        let mut found = Vec::new();
        for table in self.all_tables() {
            add(&mut found, ObjectName::of(&table.schema, &table.name));
        }
        found.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
        found
    }

    pub(crate) fn facts(&self) -> Option<&Facts> {
        self.facts.as_ref()
    }

    pub(crate) fn table(&self, name: &ObjectName) -> Option<&TableFacts> {
        let at = self.question.tables.iter().position(|one| one == name)?;
        self.facts()?.tables.get(at)?.as_ref()
    }

    /// What the names of the request with this last part stand for, in whatever schema they are.
    pub(crate) fn tables_called(&self, name: &str) -> impl Iterator<Item = &TableFacts> {
        let found = self.facts.iter().flat_map(|facts| &facts.tables);
        let all = self.question.tables.iter().zip(found);
        let all = all.filter(move |(asked, _)| is_called(asked, name));
        all.filter_map(|(_, found)| found.as_ref())
    }

    /// The same for a type or a sequence. Most databases don't tell whether a type is there, and
    /// then it is.
    pub(crate) fn has_type_or_sequence(&self, name: &str) -> bool {
        let Some(facts) = &self.facts else {
            return true;
        };
        let mut types = self.question.types.iter().zip(&facts.types);
        let mut sequences = self.question.sequences.iter().zip(&facts.sequences);
        types.any(|(asked, doubt)| is_called(asked, name) && *doubt != Some(NO_TYPE))
            || sequences.any(|(asked, is_there)| is_called(asked, name) && *is_there)
    }

    /// One whose schema and name the database has told.
    pub(crate) fn exact(&self, schema: &str, name: &str) -> Option<&TableFacts> {
        let mut all = self.all_tables();
        all.find(|table| table.schema == schema && table.name == name)
    }

    /// Why a type isn't simple. `None` when it is.
    pub(crate) fn type_doubt(&self, name: &ObjectName) -> Option<Doubt> {
        const UNKNOWN: Doubt = "isn't a type that Querent knows";
        let at = self.question.types.iter().position(|one| one == name);
        let types = self.facts().map(|facts| &facts.types);
        match at.and_then(|at| types?.get(at)) {
            Some(doubt) => *doubt,
            None => Some(UNKNOWN),
        }
    }

    pub(crate) fn is_sequence(&self, name: &ObjectName) -> bool {
        let at = self.question.sequences.iter().position(|one| one == name);
        let found = at.and_then(|at| self.facts()?.sequences.get(at));
        found.copied().unwrap_or(false)
    }
}
