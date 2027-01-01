//! Finds out which column of which table a name in a statement means.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use crate::{
    Dialect,
    index::{Index, Lookup, RelationId},
    parse::{ColumnRef, From, Name, Output, OutputNames, Parsed, Source},
};

/// So many queries can use each other in a row, each through the one before. Every one takes a
/// part of the stack, which ends the engine when it is used up.
const MAX_DEPTH: usize = 50;

/// So many columns of all tables and queries together are worked out for one statement. Queries
/// that use the one before twice double the columns each time.
const MAX_COLUMNS: usize = 200_000;

/// A column that can be used in a query.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Column {
    /// As the database stores it.
    pub name: String,
    pub key: String,
    /// The table that it comes from, and its index there.
    pub origin: Option<(RelationId, usize)>,
}

/// The columns of a table or subquery.
#[derive(Debug, Default)]
pub(crate) struct Columns {
    /// Those whose name only the database knows have an empty one.
    pub list: Vec<Column>,
    /// False when there may be more.
    pub complete: bool,
}

impl Columns {
    pub fn find(&self, key: &str) -> Option<&Column> {
        self.list
            .iter()
            .find(|column| column.key == key && !key.is_empty())
    }

    /// Whether a name that isn't in the list certainly doesn't exist.
    pub fn is_known(&self) -> bool {
        self.complete && self.list.iter().all(|column| !column.key.is_empty())
    }
}

#[derive(Debug)]
pub(crate) enum Meaning {
    Column(Column),
    /// A row of the whole table: `select o from orders o`.
    Row(RelationId),
    /// The columns of several tables, by the names of the tables.
    Ambiguous(Vec<String>),
    Missing,
    /// No table has the name in front of the dot.
    NoSource,
    Unsure,
}

pub(crate) struct Resolver<'a> {
    parsed: &'a Parsed,
    index: Option<&'a Index>,
    pub dialect: Dialect,
    /// By scope and source.
    sources: RefCell<HashMap<(usize, usize), Rc<Columns>>>,
    /// The queries that are being worked out, to notice when one needs itself.
    working: RefCell<Vec<usize>>,
    /// How many columns may still be worked out.
    left: Cell<usize>,
    /// Some columns are missing only because of a limit.
    limited: Cell<bool>,
    /// Two names differ only in capitals, and nobody knows whether they mean the same.
    doubtful: Cell<bool>,
}

impl<'a> Resolver<'a> {
    pub fn new(parsed: &'a Parsed, index: Option<&'a Index>, dialect: Dialect) -> Self {
        Self {
            parsed,
            index,
            dialect,
            sources: RefCell::default(),
            working: RefCell::default(),
            left: Cell::new(MAX_COLUMNS),
            limited: Cell::new(false),
            doubtful: Cell::new(false),
        }
    }

    /// Whether something here depends on how the server compares names, which nobody knows.
    pub fn is_doubtful(&self) -> bool {
        self.doubtful.get()
    }

    /// Whether two names of tables, or aliases, mean the same.
    pub fn is_same(&self, one: &Name, other: &Name) -> bool {
        if one.key != other.key {
            return false;
        }
        let known = self
            .index
            .map_or(self.dialect.is_exact(), Index::exact_names);
        if self.dialect != Dialect::Mysql || one.text == other.text {
            return true;
        }
        if known.is_none() {
            self.doubtful.set(true);
        }
        known != Some(true)
    }

    /// Whether the statement was too much to look at all of it.
    pub fn is_limited(&self) -> bool {
        self.limited.get()
    }

    /// The scopes in which a name is looked up, the innermost first.
    pub fn scopes(&self, scope: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(Some(scope), |&scope| self.parsed.scopes[scope].parent)
    }

    pub fn cte(&self, scope: usize, name: &Name) -> Option<(usize, usize)> {
        self.scopes(scope).find_map(|scope| {
            let ctes = &self.parsed.scopes[scope].ctes;
            let at = ctes.iter().position(|cte| self.is_same(&cte.name, name))?;
            Some((scope, at))
        })
    }

    /// The table that a source is, unless it is something else.
    pub fn relation(&self, scope: usize, source: &Source) -> Option<RelationId> {
        let From::Relation(path) = &source.from else {
            return None;
        };
        match self.lookup(scope, path) {
            Lookup::Found(id) => Some(id),
            _ => None,
        }
    }

    pub fn lookup(&self, scope: usize, path: &[Name]) -> Lookup {
        if let [name] = path
            && self.cte(scope, name).is_some()
        {
            return Lookup::Unsure;
        }
        self.index
            .map_or(Lookup::Unsure, |index| index.lookup(path))
    }

    /// The columns of the source with this number.
    pub fn columns(&self, scope: usize, number: usize) -> Rc<Columns> {
        if let Some(known) = self.sources.borrow().get(&(scope, number)) {
            return Rc::clone(known);
        }
        let source = &self.parsed.scopes[scope].sources[number];
        let mut columns = match &source.from {
            From::Unknown => Columns::default(),
            From::Query(query) => self.outputs(*query),
            From::Relation(path) => match path.as_slice() {
                [name] if self.cte(scope, name).is_some() => match self.cte(scope, name) {
                    Some((scope, at)) => self.cte_columns(scope, at),
                    None => Columns::default(),
                },
                _ => match (self.lookup(scope, path), self.index) {
                    (Lookup::Found(id), Some(index)) => relation_columns(index, id),
                    _ => Columns::default(),
                },
            },
        };
        rename(&mut columns, &source.columns, self.dialect);
        self.count(&mut columns);
        let columns = Rc::new(columns);
        self.sources
            .borrow_mut()
            .insert((scope, number), Rc::clone(&columns));
        columns
    }

    fn cte_columns(&self, scope: usize, at: usize) -> Columns {
        let cte = &self.parsed.scopes[scope].ctes[at];
        let mut columns = match cte.query {
            Some(query) => self.outputs(query),
            None => Columns::default(),
        };
        rename(&mut columns, &cte.columns, self.dialect);
        columns
    }

    /// Takes the columns from what is left, and drops those beyond.
    fn count(&self, columns: &mut Columns) {
        let left = self.left.get();
        if columns.list.len() > left {
            columns.list.truncate(left);
            columns.complete = false;
            self.limited.set(true);
        }
        self.left.set(left - columns.list.len());
    }

    /// The columns that a query returns.
    pub fn outputs(&self, scope: usize) -> Columns {
        let working = self.working.borrow();
        if working.contains(&scope) {
            // A recursive query is asked about itself.
            return Columns::default();
        }
        if working.len() >= MAX_DEPTH {
            self.limited.set(true);
            return Columns::default();
        }
        drop(working);
        self.working.borrow_mut().push(scope);
        let mut columns = Columns {
            list: Vec::new(),
            complete: true,
        };
        for output in &self.parsed.scopes[scope].outputs {
            match output {
                Output::Unnamed => columns.list.push(Column {
                    name: String::new(),
                    key: String::new(),
                    origin: None,
                }),
                Output::Named(name, column) => {
                    let origin = column.and_then(|column| {
                        match self.meaning(&self.parsed.columns[column]) {
                            Meaning::Column(column) => column.origin,
                            _ => None,
                        }
                    });
                    columns.list.push(Column {
                        name: name.key.clone(),
                        key: name.key.clone(),
                        origin,
                    });
                }
                Output::Star(qualifier) => {
                    let sources = &self.parsed.scopes[scope].sources;
                    let mut found = false;
                    for (number, source) in sources.iter().enumerate() {
                        let fits = qualifier.as_ref().is_none_or(|qualifier| {
                            source
                                .name()
                                .is_some_and(|name| self.is_same(name, qualifier))
                        });
                        if fits {
                            found = true;
                            let more = self.columns(scope, number);
                            let room = self.left.get().saturating_sub(columns.list.len());
                            if more.list.len() > room {
                                self.limited.set(true);
                                columns.complete = false;
                            }
                            columns.complete &= more.complete;
                            columns.list.extend(more.list.iter().take(room).cloned());
                        }
                    }
                    columns.complete &= found;
                }
            }
        }
        self.working.borrow_mut().pop();
        self.count(&mut columns);
        columns
    }

    pub fn meaning(&self, column: &ColumnRef) -> Meaning {
        match column.path.as_slice() {
            [name] => self.bare(column, name),
            [.., source, name] => {
                let schema = column.path.len().checked_sub(3).map(|at| &column.path[at]);
                self.qualified(column.scope, schema, source, name)
            }
            [] => Meaning::Unsure,
        }
    }

    /// The source with this name that is nearest.
    pub fn source(
        &self,
        scope: usize,
        schema: Option<&Name>,
        name: &Name,
    ) -> Option<(usize, usize)> {
        self.scopes(scope).find_map(|scope| {
            let sources = &self.parsed.scopes[scope].sources;
            let number = sources.iter().position(|source| {
                let named = source.name().is_some_and(|found| self.is_same(found, name));
                let in_schema = schema.is_none_or(|schema| match &source.from {
                    From::Relation(path) if source.alias.is_none() => {
                        // Without a schema in `from`, it may be the right one.
                        path.len() < 2 || self.is_same(&path[path.len() - 2], schema)
                    }
                    _ => false,
                });
                named && in_schema
            })?;
            Some((scope, number))
        })
    }

    fn is_open(&self, scope: usize) -> bool {
        self.scopes(scope)
            .any(|scope| self.parsed.scopes[scope].open)
    }

    fn qualified(
        &self,
        scope: usize,
        schema: Option<&Name>,
        source: &Name,
        name: &Name,
    ) -> Meaning {
        let Some((scope, number)) = self.source(scope, schema, source) else {
            // In `returning`, triggers and rules.
            let given = matches!(source.key.to_ascii_lowercase().as_str(), "old" | "new");
            return if self.is_open(scope) || given {
                Meaning::Unsure
            } else {
                Meaning::NoSource
            };
        };
        let columns = self.columns(scope, number);
        if let Some(column) = columns.find(&name.key) {
            return Meaning::Column(column.clone());
        }
        if !columns.is_known() || self.is_hidden(name) || self.namesake_has(scope, number, name) {
            return Meaning::Unsure;
        }
        // `o.total` can be the function `total(orders)` in PostgreSQL.
        let calls = self.dialect == Dialect::Postgres
            && (self.dialect.only_computes(&name.key)
                || self.index.is_some_and(|index| index.has_routine(&name.key)));
        if calls {
            Meaning::Unsure
        } else {
            Meaning::Missing
        }
    }

    fn bare(&self, column: &ColumnRef, name: &Name) -> Meaning {
        let mut sure = !self.is_open(column.scope);
        for scope in self.scopes(column.scope) {
            let sources = &self.parsed.scopes[scope].sources;
            let visible = if scope == column.scope {
                column.visible.clone()
            } else {
                0..usize::MAX
            };
            let mut found: Vec<(usize, Column)> = Vec::new();
            for number in 0..sources.len() {
                let columns = self.columns(scope, number);
                sure &= columns.is_known() && !self.namesake_has(scope, number, name);
                if let Some(column) = columns.find(&name.key) {
                    found.push((number, column.clone()));
                }
            }
            let near: Vec<&(usize, Column)> = found
                .iter()
                .filter(|(number, _)| visible.contains(number))
                .collect();
            if near.len() > 1 && !self.is_merged(scope) {
                if scope == column.scope
                    && let Some(output) = self.as_output(column, name)
                {
                    return output;
                }
                let names = near.iter().filter_map(|(number, _)| {
                    let name = sources[*number].name()?;
                    Some(name.key.clone())
                });
                return Meaning::Ambiguous(names.collect());
            }
            if let Some((_, column)) = near.first().copied().or(found.first()) {
                return Meaning::Column(column.clone());
            }
            let outputs = column.outputs != OutputNames::No;
            if self.is_output(scope, name) || outputs && self.may_be_output(scope, name) {
                return Meaning::Unsure;
            }
            for (number, source) in sources.iter().enumerate() {
                if source.name().is_some_and(|found| found.key == name.key) {
                    return match self.relation(scope, &sources[number]) {
                        Some(id) => Meaning::Row(id),
                        None => Meaning::Unsure,
                    };
                }
            }
        }
        // In Oracle, a function without arguments looks like a column.
        if !sure || self.is_hidden(name) || self.dialect == Dialect::Oracle {
            return Meaning::Unsure;
        }
        Meaning::Missing
    }

    /// The meaning of a name that several tables have, if the name of an output comes before
    /// those of the tables here. `None` if the tables decide.
    fn as_output(&self, column: &ColumnRef, name: &Name) -> Option<Meaning> {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        let scope = column.scope;
        let counts = match (self.dialect, column.outputs) {
            (_, OutputNames::No) => false,
            (Postgres | Sqlite, OutputNames::Order) => column.alone,
            (Postgres | Sqlite, _) => false,
            // Their manuals leave some cases open, so nothing is marked in them.
            (Mysql, _) | (Oracle, OutputNames::Order) => true,
            (Oracle, _) => self.is_output(scope, name),
        };
        if !counts {
            return None;
        }
        if self.dialect == Sqlite {
            // Only the names from `as` and those behind a star. It takes the first of several.
            let outputs = &self.parsed.scopes[scope].outputs;
            let star = outputs
                .iter()
                .any(|output| matches!(output, Output::Star(_)));
            return (star || self.is_output(scope, name)).then_some(Meaning::Unsure);
        }
        let outputs = self.outputs(scope);
        let mut found = outputs.list.iter().filter(|column| column.key == name.key);
        let Some(first) = found.next() else {
            let unsure = !outputs.complete || self.may_be_output(scope, name);
            return unsure.then_some(Meaning::Unsure);
        };
        let different = |other: &Column| {
            other.origin.is_some() && first.origin.is_some() && other.origin != first.origin
        };
        if found.any(different) {
            return None;
        }
        Some(Meaning::Column(first.clone()))
    }

    fn is_merged(&self, scope: usize) -> bool {
        self.parsed.scopes[scope].merges
    }

    /// Whether the query gives this name to one of its outputs, with `as`.
    fn is_output(&self, scope: usize, name: &Name) -> bool {
        let mut outputs = self.parsed.scopes[scope].outputs.iter();
        outputs.any(|output| match output {
            Output::Named(output, column) => {
                let own = column.and_then(|column| self.parsed.columns[column].path.last());
                output.key == name.key && own.is_none_or(|own| own.at != output.at)
            }
            _ => false,
        })
    }

    /// Whether the database can have given this name to an output on its own. PostgreSQL calls the
    /// output of `count(*)` `count`.
    fn may_be_output(&self, scope: usize, name: &Name) -> bool {
        let scope = &self.parsed.scopes[scope];
        let unnamed = scope
            .outputs
            .iter()
            .any(|output| matches!(output, Output::Unnamed));
        let called = |path: &[Name]| path.last().is_some_and(|last| last.key == name.key);
        unnamed
            && (scope.sources.is_empty()
                || self.parsed.calls.iter().any(|call| called(&call.path))
                || self.dialect.is_keyword(&name.key.to_ascii_lowercase())
                || name.key.ends_with(|c: char| c.is_ascii_digit()))
    }

    /// Whether a table of the same name in another schema has the column. The session may look
    /// for tables in other schemas than the one that loaded the catalog.
    fn namesake_has(&self, scope: usize, number: usize, name: &Name) -> bool {
        let source = &self.parsed.scopes[scope].sources[number];
        let (From::Relation(path), Some(index)) = (&source.from, self.index) else {
            return false;
        };
        let [relation] = path.as_slice() else {
            return false;
        };
        index
            .namesakes(&relation.key)
            .iter()
            .any(|&id| relation_columns(index, id).find(&name.key).is_some())
    }

    /// Columns that every table has, although no catalog lists them.
    pub fn is_hidden(&self, name: &Name) -> bool {
        let key = name.key.to_ascii_lowercase();
        let hidden: &[&str] = match self.dialect {
            Dialect::Postgres => &["ctid", "xmin", "xmax", "cmin", "cmax", "tableoid", "oid"],
            Dialect::Oracle => &["rowid", "rownum", "ora_rowscn", "level", "object_value"],
            Dialect::Mysql => &["_rowid"],
            // The last ones belong to tables for full text search.
            Dialect::Sqlite => &["rowid", "oid", "_rowid_", "rank", "docid"],
        };
        hidden.contains(&key.as_str())
            // SQLite takes what isn't a name for a text.
            || (self.dialect == Dialect::Sqlite && name.quoted)
    }
}

/// Gives the first columns other names, as in `as t (a, b)`.
fn rename(columns: &mut Columns, names: &[Name], dialect: Dialect) {
    if !columns.complete && !names.is_empty() {
        // Nobody knows which columns get the names.
        columns.list.clear();
        // Only PostgreSQL takes fewer names than there are columns.
        columns.complete = dialect != Dialect::Postgres;
    }
    for (at, name) in names.iter().enumerate() {
        let column = Column {
            name: name.key.clone(),
            key: name.key.clone(),
            origin: columns.list.get(at).and_then(|column| column.origin),
        };
        match columns.list.get_mut(at) {
            Some(old) => *old = column,
            None => columns.list.push(column),
        }
    }
}

pub(crate) fn relation_columns(index: &Index, id: RelationId) -> Columns {
    let relation = index.relation(id);
    Columns {
        list: relation
            .columns
            .iter()
            .enumerate()
            .map(|(at, column)| Column {
                name: column.name.clone(),
                key: index.dialect.catalog_key(&column.name),
                origin: Some((id, at)),
            })
            .collect(),
        // Somebody without rights sees a table without columns.
        complete: !relation.columns.is_empty(),
    }
}

/// A condition that joins two tables, if a foreign key says how.
pub(crate) struct Join<'a> {
    /// Columns of the first and the second table that have to be equal.
    pub pairs: Vec<(&'a str, &'a str)>,
}

/// The foreign keys between two tables, in both directions.
pub(crate) fn joins(index: &Index, one: RelationId, other: RelationId) -> Vec<Join<'_>> {
    let along = |from: RelationId, to: RelationId| {
        index
            .relation(from)
            .foreign_keys
            .iter()
            .filter(move |key| index.exact(&key.target_schema, &key.target_relation) == Some(to))
            .map(|key| {
                let columns = key.columns.iter().map(String::as_str);
                let targets = key.target_columns.iter().map(String::as_str);
                columns.zip(targets).collect::<Vec<_>>()
            })
    };
    let mut joins: Vec<Join> = along(one, other).map(|pairs| Join { pairs }).collect();
    if one != other {
        joins.extend(along(other, one).map(|pairs| Join {
            pairs: pairs.into_iter().map(|(a, b)| (b, a)).collect(),
        }));
    }
    joins.retain(|join| !join.pairs.is_empty());
    joins
}
