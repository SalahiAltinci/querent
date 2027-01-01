//! Finds out which table column the values of a result are from, and whether a row of the result
//! can be found again in its table. Whatever changes, sorts, filters or follows values begins here.
//!
//! PostgreSQL, MySQL and SQLite say which column a value is from, but none says which use of the
//! table: in `emp a join emp b`, `a.id` and `b.name` look like one row. SQLite also names a column
//! for `(select name from t)` and for the rows of a `union`, MySQL and MariaDB name the alias of a
//! subquery or of a table in it as if it was a table, and Oracle says nothing at all. So the statement has to
//! agree. Where it isn't certain, nothing can be changed: a wrong answer changes a wrong row.

use std::collections::HashMap;

use querent_core::{
    Column, ColumnSource, Origin, OriginColumn, TablePath, Unset, ValueKind,
    catalog::{Identity, IndexPart, Relation, RelationColumn, RelationKind},
};

use crate::{
    Dialect, Index,
    index::RelationId,
    literal::{Class, can_be_key, class},
    parse::{From, Name, Parsed, parse},
    resolve::Resolver,
    token::{Kind, Lexer, Token},
};

/// Sources that are followed in one statement. Queries that use the one before twice double them
/// each time.
const MOST_USES: usize = 1_000;
/// A query that uses itself never ends.
const MAX_DEPTH: usize = 100;

const NOT_UNDERSTOOD: &str = "Querent doesn't understand this statement well enough to know where its rows are from. A \
     plain `select` from the table helps";

/// A statement that is one query, with the scope whose columns are those of the result.
pub(crate) fn read(statement: &str, dialect: Dialect) -> Option<(Parsed, usize)> {
    let mut lexer = Lexer::new(statement, 0, dialect);
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
        .filter(|token| !token.is_comment())
        .collect();
    // MySQL runs what is in such a comment, and the parser doesn't look into it.
    if tokens.iter().any(|token| token.kind == Kind::Executable) {
        return None;
    }
    let parsed = parse(statement, tokens, dialect);
    let query = parsed
        .query
        .filter(|_| !parsed.confused && parsed.problem.is_none())?;
    Some((parsed, query))
}

/// What the rows of a query are put together from.
#[derive(Default)]
pub(crate) struct Uses<'p> {
    /// The path of each table, once for each time that it is used.
    pub tables: Vec<&'p [Name]>,
    /// There are functions among it, which can repeat the rows of a table.
    pub others: bool,
    /// One row of the result can stand for several of a table.
    pub grouped: bool,
    followed: usize,
}

impl Uses<'_> {
    /// How often a table of this name is used, whatever its schema. One whose name differs only in
    /// capitals counts too, unless it is certainly another one.
    pub fn count(&self, name: &str, dialect: Dialect, exact: Option<bool>) -> usize {
        let key = dialect.catalog_key(name);
        let last = self.tables.iter().filter_map(|path| path.last());
        let same = last.filter(|used| {
            let is_other = dialect == Dialect::Mysql && exact == Some(true) && used.text != name;
            used.key == key && !is_other
        });
        same.count()
    }
}

/// Follows `from` through subqueries and common table expressions. What is only used elsewhere,
/// such as in a condition, adds no rows. `None` when the rows of several queries are put one behind
/// the other, or when nobody can tell.
pub(crate) fn uses<'p>(
    parsed: &'p Parsed,
    resolver: &Resolver<'p>,
    query: usize,
) -> Option<Uses<'p>> {
    let mut uses = Uses::default();
    follow(parsed, resolver, query, 0, &mut uses)?;
    Some(uses)
}

fn follow<'p>(
    parsed: &'p Parsed,
    resolver: &Resolver<'p>,
    scope: usize,
    depth: usize,
    uses: &mut Uses<'p>,
) -> Option<()> {
    if parsed.scopes[scope].combined || depth > MAX_DEPTH {
        return None;
    }
    uses.grouped |= parsed.scopes[scope].grouped;
    for source in &parsed.scopes[scope].sources {
        uses.followed += 1;
        if uses.followed > MOST_USES {
            return None;
        }
        match &source.from {
            From::Unknown => uses.others = true,
            From::Query(query) => follow(parsed, resolver, *query, depth + 1, uses)?,
            From::Relation(path) => {
                let cte = match path.as_slice() {
                    [name] => resolver.cte(scope, name),
                    _ => None,
                };
                match cte {
                    Some((scope, at)) => {
                        let query = parsed.scopes[scope].ctes[at].query?;
                        follow(parsed, resolver, query, depth + 1, uses)?;
                    }
                    None => uses.tables.push(path),
                }
            }
        }
    }
    Some(())
}

/// Which columns the values of a result are from, and what can be changed.
///
/// - `knows_schema`: names without a schema mean the same as in this index, see
///   [`Index::looking_in`]. Only Oracle needs it.
/// - `is_unique`: whether no two rows of the result have the same values in these columns.
pub fn origin(
    columns: &[Column],
    statement: &str,
    index: &Index,
    knows_schema: bool,
    is_unique: impl Fn(&[usize]) -> bool,
) -> Origin {
    let nothing = |problem: &str| Origin {
        problem: Some(problem.to_owned()),
        columns: vec![OriginColumn::default(); columns.len()],
        ..Origin::default()
    };
    let dialect = index.dialect;
    let Some((parsed, query)) = read(statement, dialect) else {
        return nothing(NOT_UNDERSTOOD);
    };
    let resolver = Resolver::new(&parsed, Some(index), dialect);
    let Some(uses) = uses(&parsed, &resolver, query) else {
        return nothing(
            "the statement puts the rows of several queries together, with `union` or the like, so \
             nobody can tell which table a row is from",
        );
    };
    let sources = match sources(columns, &parsed, query, &resolver, index, knows_schema) {
        Ok(sources) if !resolver.is_doubtful() => sources,
        Ok(_) => return nothing(NOT_UNDERSTOOD),
        Err(problem) => return nothing(&problem),
    };
    choose(columns, index, &uses, &sources, is_unique)
}

/// What a value of the result is.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// A column of a table in the catalog.
    Known(RelationId, usize),
    /// The database names a table that the catalog lacks.
    Strange(ColumnSource),
    Expression,
}

fn sources(
    columns: &[Column],
    parsed: &Parsed,
    query: usize,
    resolver: &Resolver<'_>,
    index: &Index,
    knows_schema: bool,
) -> Result<Vec<Source>, String> {
    let dialect = index.dialect;
    let told = |column: &Column| match &column.source {
        None => Source::Expression,
        Some(source) => {
            let found = index
                .exact(&source.schema, &source.relation)
                .and_then(|id| {
                    // The server writes the name as it is.
                    let mut its = index.relation(id).columns.iter();
                    let at = its.position(|other| other.name == source.column)?;
                    Some(Source::Known(id, at))
                });
            found.unwrap_or_else(|| Source::Strange(source.clone()))
        }
    };
    if dialect == Dialect::Postgres {
        return Ok(columns.iter().map(told).collect());
    }
    // From the statement alone, by the names of the catalog.
    let outputs = resolver.outputs(query);
    let is_whole = outputs.complete
        && outputs.list.len() == columns.len()
        && !parsed.scopes.iter().any(|scope| scope.merges);
    let is_named_in_full = parsed
        .relations
        .iter()
        .all(|(path, scope)| path.len() > 1 || is_cte(resolver, *scope, path));
    if dialect == Dialect::Mysql {
        let is_nested = parsed.scopes[query].sources.iter().any(|source| {
            !matches!(&source.from, From::Relation(path) if !is_cte(resolver, query, path))
        });
        let agree = |at: usize, column: &Column| {
            let read = outputs.list.get(at).and_then(|output| output.origin);
            match (told(column), read.filter(|_| is_whole)) {
                (Source::Known(id, own), Some(origin)) if origin == (id, own) => {
                    Source::Known(id, own)
                }
                // For what comes out of a subquery, the servers often name its alias or that of
                // a table in it, which can also be the name of another table. But they name the
                // right schema, or none.
                (Source::Strange(source), Some((id, own)))
                    if source.schema == index.schema(id).name
                        || (source.schema.is_empty() && is_named_in_full) =>
                {
                    Source::Known(id, own)
                }
                (Source::Expression, _) | (Source::Known(..), Some(_)) => Source::Expression,
                _ if is_nested => Source::Expression,
                (source, _) => source,
            }
        };
        let found: Vec<Source> = columns
            .iter()
            .enumerate()
            .map(|(at, column)| agree(at, column))
            .collect();
        let is_lost = found.iter().all(|source| *source == Source::Expression);
        if is_lost && columns.iter().any(|column| column.source.is_some()) {
            return Err(
                "the server doesn't say which table these rows are from, because they come out \
                 of a subquery. Read from the table itself, or write its schema in front of it"
                    .to_owned(),
            );
        }
        return Ok(found);
    }
    if dialect == Dialect::Sqlite {
        return Ok(columns
            .iter()
            .enumerate()
            .map(|(at, column)| match told(column) {
                Source::Known(id, own) => {
                    let origin = outputs.list.get(at).and_then(|output| output.origin);
                    let is_view = |id: RelationId| index.relation(id).kind == RelationKind::View;
                    match origin.filter(|_| is_whole) {
                        // SQLite looks through a view and names the table behind it.
                        Some((view, own)) if is_view(view) => Source::Known(view, own),
                        Some(origin) if origin == (id, own) => Source::Known(id, own),
                        _ => Source::Expression,
                    }
                }
                source => source,
            })
            .collect());
    }
    if !knows_schema && !is_named_in_full {
        return Err(
            "nobody can tell which schema this table was in. Write it in front of the name, such as \
             `app.orders`"
                .to_owned(),
        );
    }
    let fits = is_whole
        && outputs
            .list
            .iter()
            .zip(columns)
            .all(|(output, column)| output.origin.is_none() || output.name == column.name);
    if !fits {
        return Err(NOT_UNDERSTOOD.to_owned());
    }
    Ok(outputs
        .list
        .iter()
        .map(|output| match output.origin {
            Some((id, at)) => Source::Known(id, at),
            None => Source::Expression,
        })
        .collect())
}

fn is_cte(resolver: &Resolver<'_>, scope: usize, path: &[Name]) -> bool {
    matches!(path, [name] if resolver.cte(scope, name).is_some())
}

/// Names of columns for a sentence: `a`, `a` and `b`.
fn named<'n>(names: impl IntoIterator<Item = &'n str>, dialect: Dialect) -> String {
    let names: Vec<String> = names
        .into_iter()
        .map(|name| format!("`{}`", dialect.written(name)))
        .collect();
    match names.as_slice() {
        [all @ .., last] if !all.is_empty() => format!("{} and {last}", all.join(", ")),
        _ => names.concat(),
    }
}

/// The columns of each key that certainly tells all rows apart, the best first.
fn keys(relation: &Relation) -> Vec<Vec<&str>> {
    let is_filled = |name: &&str| {
        let mut columns = relation.columns.iter();
        columns.any(|column| column.name == **name && !column.nullable)
    };
    let primary = relation.primary_key.iter().map(|key| &key.columns);
    let mut keys: Vec<Vec<&str>> = primary
        .map(|columns| columns.iter().map(String::as_str).collect())
        .collect();
    let unique = relation
        .unique_keys
        .iter()
        .map(|key| key.columns.iter().map(String::as_str).collect());
    let indexes = relation.indexes.iter().filter_map(|index| {
        let parts = index.parts.iter().map(|part| match part {
            IndexPart::Column(name) => Some(name.as_str()),
            IndexPart::Expression(_) => None,
        });
        let columns: Option<Vec<&str>> = parts.collect();
        columns.filter(|_| index.unique && index.condition.is_none())
    });
    let more: Vec<Vec<&str>> = unique.chain(indexes).collect();
    for key in more {
        if !key.is_empty() && key.iter().all(is_filled) && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// Whether the rows certainly are those of a table that can be changed at all.
fn check_table(id: RelationId, index: &Index, uses: &Uses<'_>) -> Result<(), String> {
    let dialect = index.dialect;
    let relation = index.relation(id);
    let name = dialect.written(&relation.name);
    match relation.kind {
        RelationKind::View | RelationKind::MaterializedView => {
            return Err(format!(
                "`{name}` is a view. Change the rows of the table behind it"
            ));
        }
        RelationKind::Table | RelationKind::PartitionedTable | RelationKind::ForeignTable => {}
    }
    if index.schema(id).system {
        return Err(format!("`{name}` belongs to the database itself"));
    }
    let is_synonym = |comment: &String| comment.starts_with("a synonym for ");
    if dialect == Dialect::Oracle && relation.comment.as_ref().is_some_and(is_synonym) {
        return Err(format!(
            "`{name}` is {}. Read from the table itself",
            relation.comment.as_deref().unwrap_or_default()
        ));
    }
    match uses.count(&relation.name, dialect, index.exact_names()) {
        1 => {}
        // The name of something else in the statement, or the table behind a view.
        0 => {
            return Err(format!(
                "the rows don't come from `{name}` itself. Read from it without a view or `with`"
            ));
        }
        _ => {
            return Err(format!(
                "the statement uses `{name}` more than once, so nobody can tell from which use a \
                 value is"
            ));
        }
    }
    Ok(())
}

/// The columns of the result with which a row of this table can be found, or why there are none.
fn find_key(
    id: RelationId,
    index: &Index,
    uses: &Uses<'_>,
    sources: &[Source],
) -> Result<Vec<usize>, String> {
    check_table(id, index, uses)?;
    let dialect = index.dialect;
    let relation = index.relation(id);
    let name = dialect.written(&relation.name);
    let place = |wanted: &str| {
        sources.iter().position(|source| {
            matches!(source, Source::Known(its, at)
                if *its == id && relation.columns[*at].name == wanted)
        })
    };
    let keys = keys(relation);
    let mut problem = None;
    for key in &keys {
        let missing: Vec<&str> = key
            .iter()
            .filter(|name| place(name).is_none())
            .copied()
            .collect();
        if !missing.is_empty() {
            problem.get_or_insert_with(|| {
                if uses.grouped {
                    return format!(
                        "a row here can stand for several rows of `{name}`. Read them without \
                         `group by` and `distinct`"
                    );
                }
                format!(
                    "add {} to the statement: without the whole key nobody can tell which row of \
                     `{name}` this is",
                    named(missing, dialect)
                )
            });
            continue;
        }
        let weak = key.iter().find(|wanted| {
            let mut columns = relation.columns.iter();
            columns.any(|column| {
                column.name == **wanted && !can_be_key(class(index, &column.type_name))
            })
        });
        if let Some(weak) = weak {
            problem.get_or_insert_with(|| {
                format!(
                    "the key {} has a type of which two different values can look the same, so \
                     it can't tell for certain which row this is",
                    named([*weak], dialect)
                )
            });
            continue;
        }
        return Ok(key.iter().filter_map(|name| place(name)).collect());
    }
    Err(problem.unwrap_or_else(|| {
        format!(
            "`{name}` has no primary key, so nobody could tell two rows apart that look the same"
        )
    }))
}

fn choose(
    columns: &[Column],
    index: &Index,
    uses: &Uses<'_>,
    sources: &[Source],
    is_unique: impl Fn(&[usize]) -> bool,
) -> Origin {
    let dialect = index.dialect;
    let mut tables: Vec<RelationId> = Vec::new();
    for source in sources {
        if let Source::Known(id, _) = source
            && !tables.contains(id)
        {
            tables.push(*id);
        }
    }
    let found: Vec<(RelationId, Result<Vec<usize>, String>)> = tables
        .iter()
        .map(|id| (*id, find_key(*id, index, uses, sources)))
        .collect();
    let usable = || {
        found
            .iter()
            .filter_map(|(id, key)| Some((*id, key.as_ref().ok()?)))
    };
    // Of an order and its customer, the order is what this row is about: a customer comes again.
    let chosen = match usable().count() {
        1 => usable().next(),
        _ => usable()
            .find(|(_, key)| is_unique(key))
            .or_else(|| usable().next()),
    };
    let source_of = |source: &Source| match source {
        Source::Known(id, at) => Some(ColumnSource {
            schema: index.schema(*id).name.clone(),
            relation: index.relation(*id).name.clone(),
            column: index.relation(*id).columns[*at].name.clone(),
        }),
        // Only the name that the database gives, so nothing can go wrong with it.
        Source::Strange(source) => Some(source.clone()),
        Source::Expression => None,
    };
    let is_alone = uses.tables.len() == 1 && !uses.others;
    // Who only adds rows needs no key.
    let addable = match tables.as_slice() {
        [id] if is_alone && !uses.grouped => check_table(*id, index, uses).ok().map(|()| *id),
        _ => None,
    };
    let problem_of_all = || {
        let mut reasons = found.iter().filter_map(|(_, key)| key.as_ref().err());
        let strange = sources.iter().find_map(|source| match source {
            Source::Strange(source) => Some(format!(
                "Querent doesn't know the table `{}`. It is a temporary one, was made in a \
                 transaction that is still open, or is new: `:Querent refresh` asks the database \
                 again",
                source.relation
            )),
            _ => None,
        });
        reasons.next().cloned().or(strange).unwrap_or_else(|| {
            "no value here comes straight from a table, so there is nothing to change".to_owned()
        })
    };
    let Some(id) = chosen.map(|(id, _)| id).or(addable) else {
        return Origin {
            problem: Some(problem_of_all()),
            columns: sources
                .iter()
                .map(|source| OriginColumn {
                    source: source_of(source),
                    ..OriginColumn::default()
                })
                .collect(),
            ..Origin::default()
        };
    };
    let relation = index.relation(id);
    let name = dialect.written(&relation.name);
    let mut times: HashMap<usize, usize> = HashMap::new();
    for source in sources {
        if let Source::Known(its, at) = source
            && *its == id
        {
            *times.entry(*at).or_default() += 1;
        }
    }
    let column = |source: &Source, shown: &Column| {
        let (problem, unset) = match source {
            Source::Known(its, at) if *its == id => {
                let column = &relation.columns[*at];
                let twice = times.get(at).is_some_and(|times| *times > 1);
                (
                    problem(index, column, shown, twice),
                    unset(relation, column),
                )
            }
            Source::Known(..) | Source::Strange(_) => (
                Some(format!(
                    "here only values of `{name}` can be changed, and this one is from another \
                     table"
                )),
                Unset::Null,
            ),
            Source::Expression => (
                Some(
                    "the statement computes this value, so it isn't a column of a table".to_owned(),
                ),
                Unset::Null,
            ),
        };
        OriginColumn {
            source: source_of(source),
            problem,
            unset,
        }
    };
    let path = TablePath {
        schema: index.schema(id).name.clone(),
        relation: relation.name.clone(),
    };
    Origin {
        table: chosen.map(|_| path.clone()),
        problem: chosen.is_none().then(problem_of_all),
        key: chosen.map(|(_, key)| key.clone()).unwrap_or_default(),
        adds_to: is_alone.then_some(path),
        fixed_rows: (!is_alone).then(|| {
            format!(
                "these rows are put together from several tables, so here one can change values of \
                 `{name}`, but not add or delete rows"
            )
        }),
        columns: sources
            .iter()
            .zip(columns)
            .map(|(source, shown)| column(source, shown))
            .collect(),
    }
}

/// Triggers can fill in what is missing. Before version 12, that was the way of Oracle to number
/// rows.
fn has_filling_trigger(relation: &Relation) -> bool {
    let mut triggers = relation.triggers.iter();
    triggers.any(|trigger| trigger.action.to_ascii_lowercase().contains("insert"))
}

fn unset(relation: &Relation, column: &RelationColumn) -> Unset {
    if column.default.is_some()
        || column.generated.is_some()
        || column.identity.is_some()
        || (!column.nullable && has_filling_trigger(relation))
    {
        Unset::Default
    } else if column.nullable {
        Unset::Null
    } else {
        Unset::Needed
    }
}

/// Why the values of a column can't be changed.
fn problem(
    index: &Index,
    column: &RelationColumn,
    shown: &Column,
    is_twice: bool,
) -> Option<String> {
    let name = index.dialect.written(&column.name);
    if is_twice {
        return Some(format!("`{name}` is in this result more than once"));
    }
    if column.generated.is_some() {
        return Some(format!("the database computes `{name}` itself"));
    }
    if column.identity == Some(Identity::Always) {
        return Some(format!("the database gives the numbers of `{name}` itself"));
    }
    match class(index, &column.type_name) {
        Class::Untyped => Some(format!(
            "`{name}` has no type, so 1 and '1' are two values that look the same here"
        )),
        Class::Fixed => Some(format!(
            "values of the type `{}` can't be written here",
            column.type_name
        )),
        // Such as a shape that MySQL sends as bytes.
        Class::Text | Class::Plain | Class::AsText
            if shown.kind == ValueKind::Binary && index.dialect != Dialect::Postgres =>
        {
            Some(format!("`{name}` holds bytes that can't be written here"))
        }
        _ => None,
    }
}
