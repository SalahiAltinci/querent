//! Follows foreign keys from a value of a result: to the row that it points to, and to the rows that
//! point to its own.
//!
//! What is written here is shown to the user and runs like a statement of theirs. It has to find
//! exactly the rows that belong to the value, so where a value can't be compared exactly, nothing is
//! written and the user is told why.

use querent_core::{
    Cell, Origin,
    catalog::{ForeignKey, Relation, RelationColumn, RelationKind},
};

use crate::{
    Dialect, Index,
    index::RelationId,
    literal::{Class, can_be_key, class, depends_on_session, is_sure_key, literal},
    origin::{read, uses},
    resolve::Resolver,
    write::select_all,
};

/// A partition of a partition of a partition.
const MAX_DEPTH: usize = 20;

/// Rows that belong to a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Related {
    pub schema: String,
    pub relation: String,
    /// Those of its columns that are compared.
    pub columns: Vec<String>,
    /// These rows point to the one of the value. Otherwise the value points to them.
    pub points_here: bool,
    /// `id = 3`, which is also the end of `sql`.
    pub condition: String,
    pub sql: String,
    /// It is only right while a backslash escapes in a text of MySQL, which a setting can change.
    pub needs_escapes: bool,
}

/// A foreign key as it is seen from the value: what is compared with what.
struct Way<'a> {
    schema: &'a str,
    relation: &'a str,
    /// The table to read, if the catalog has it.
    target: Option<&'a Relation>,
    points_here: bool,
    /// A column on the side of the value, and the one that it belongs to on the other.
    pairs: Vec<(&'a str, &'a str)>,
}

/// The rows that belong to the value in a column, one entry for each foreign key. The error is for the
/// user.
///
/// `value` gives a value of the same row as the user sees it, and `None` where a new row has none
/// yet.
pub fn follow<'r>(
    index: &Index,
    origin: &Origin,
    statement: &str,
    column: usize,
    value: impl Fn(usize) -> Option<&'r Cell>,
) -> Result<Vec<Related>, String> {
    let dialect = index.dialect;
    let Some(source) = origin.columns.get(column).and_then(|it| it.source.as_ref()) else {
        let is_known = origin.columns.iter().any(|it| it.source.is_some());
        return Err(origin
            .problem
            .clone()
            .filter(|_| !is_known)
            .unwrap_or_else(|| {
                "this value is calculated, and foreign keys belong to the columns of a table"
                    .to_owned()
            }));
    };
    let name = dialect.written(&source.relation);
    let Some(id) = index.exact(&source.schema, &source.relation) else {
        return Err(format!(
            "Querent doesn't know the table `{name}`. `:Querent refresh` reads the names of all tables \
             again"
        ));
    };
    let relation = index.relation(id);
    if matches!(
        relation.kind,
        RelationKind::View | RelationKind::MaterializedView
    ) {
        return Err(format!(
            "`{name}` is a view, and only tables have foreign keys"
        ));
    }
    let mut ways = ways_out(index, relation, &source.column);
    ways.extend(ways_in(index, id, &source.column));
    if ways.is_empty() {
        return Err(format!(
            "`{}` has no foreign key, and none points to it",
            dialect.written(&source.column)
        ));
    }

    let of_this_row = |wanted: &str| {
        if wanted == source.column {
            return Ok(column);
        }
        let mut columns = origin.columns.iter();
        let at = columns.position(|it| {
            it.source.as_ref().is_some_and(|other| {
                (&other.schema, &other.relation) == (&source.schema, &source.relation)
                    && other.column == wanted
            })
        });
        let Some(at) = at else {
            return Err(format!(
                "this key has more than one column. Add `{}` to the statement to follow it",
                dialect.written(wanted)
            ));
        };
        // In `emp a join emp b`, the two could be from different rows.
        if is_used_once(index, relation, statement) {
            Ok(at)
        } else {
            Err(format!(
                "this key has more than one column, and nobody can tell which `{}` belongs to this \
                 value, because the statement uses `{name}` more than once or in a way that Querent \
                 doesn't understand",
                dialect.written(wanted)
            ))
        }
    };
    let mut found: Vec<Related> = Vec::new();
    let mut problem = None;
    for way in ways {
        let conditions = way.pairs.iter().map(|(here, there)| {
            let own = column_of(relation, here);
            let other = way.target.and_then(|target| column_of(target, there));
            let at = of_this_row(here)?;
            condition(index, there, other.or(own), at == column, here, value(at))
        });
        match conditions.collect::<Result<Vec<String>, String>>() {
            Ok(conditions) => {
                let all = select_all(way.schema, way.relation, dialect);
                let condition = conditions.join(" and ");
                let related = Related {
                    schema: way.schema.to_owned(),
                    relation: way.relation.to_owned(),
                    columns: way.pairs.iter().map(|(_, at)| (*at).to_owned()).collect(),
                    points_here: way.points_here,
                    needs_escapes: dialect == Dialect::Mysql && condition.contains('\\'),
                    sql: format!("{all} where {condition}"),
                    condition,
                };
                // Nothing keeps somebody from writing the same key twice.
                if !found.contains(&related) {
                    found.push(related);
                }
            }
            Err(why) => {
                problem.get_or_insert(why);
            }
        }
    }
    match problem {
        Some(problem) if found.is_empty() => Err(problem),
        _ => Ok(found),
    }
}

/// The foreign keys of a table that have this column.
fn ways_out<'a>(index: &'a Index, relation: &'a Relation, column: &str) -> Vec<Way<'a>> {
    let keys = relation.foreign_keys.iter();
    keys.filter(|key| key.columns.iter().any(|own| own == column))
        .map(|key| {
            let target = index.exact(&key.target_schema, &key.target_relation);
            Way {
                schema: &key.target_schema,
                relation: &key.target_relation,
                target: target.map(|id| index.relation(id)),
                points_here: false,
                pairs: pairs(&key.columns, &key.target_columns),
            }
        })
        .collect()
}

/// The foreign keys of other tables, and of the table itself, that point to this column.
fn ways_in<'a>(index: &'a Index, id: RelationId, column: &str) -> Vec<Way<'a>> {
    let mut found = Vec::new();
    let mut next = Some(id);
    // What points to a partitioned table also points to the rows of its partitions.
    for _ in 0..MAX_DEPTH {
        let Some(id) = next else {
            break;
        };
        let mut seen: Vec<RelationId> = Vec::new();
        for from in index.referrers(id) {
            if seen.contains(from) {
                continue;
            }
            seen.push(*from);
            let relation = index.relation(*from);
            let keys = relation.foreign_keys.iter().filter(|key| {
                index.exact(&key.target_schema, &key.target_relation) == Some(id)
                    && key.target_columns.iter().any(|target| target == column)
                    && !is_of_parent(index, relation, key)
            });
            found.extend(keys.map(|key| Way {
                schema: &index.schema(*from).name,
                relation: &relation.name,
                target: Some(relation),
                points_here: true,
                pairs: pairs(&key.target_columns, &key.columns),
            }));
        }
        next = parent(index, index.relation(id));
    }
    found
}

fn pairs<'a>(here: &'a [String], there: &'a [String]) -> Vec<(&'a str, &'a str)> {
    let here = here.iter().map(String::as_str);
    here.zip(there.iter().map(String::as_str)).collect()
}

fn parent(index: &Index, relation: &Relation) -> Option<RelationId> {
    let (schema, name) = relation.partition_of.as_ref()?;
    index.exact(schema, name)
}

/// Whether a partition has this key only because the whole table has it, whose rows are all of them.
fn is_of_parent(index: &Index, relation: &Relation, key: &ForeignKey) -> bool {
    parent(index, relation).is_some_and(|id| {
        index.relation(id).foreign_keys.iter().any(|other| {
            (
                &other.columns,
                &other.target_columns,
                &other.target_schema,
                &other.target_relation,
            ) == (
                &key.columns,
                &key.target_columns,
                &key.target_schema,
                &key.target_relation,
            )
        })
    })
}

fn column_of<'a>(relation: &'a Relation, name: &str) -> Option<&'a RelationColumn> {
    relation.columns.iter().find(|column| column.name == name)
}

fn is_used_once(index: &Index, relation: &Relation, statement: &str) -> bool {
    let dialect = index.dialect;
    let Some((parsed, query)) = read(statement, dialect) else {
        return false;
    };
    let resolver = Resolver::new(&parsed, Some(index), dialect);
    uses(&parsed, &resolver, query).is_some_and(|uses| {
        !resolver.is_doubtful() && uses.count(&relation.name, dialect, index.exact_names()) == 1
    })
}

/// `name = 2`, or why nobody can write that. `is_this`: the value is the one under the cursor, and not
/// another one of its row, which is called `own_name`.
fn condition(
    index: &Index,
    name: &str,
    column: Option<&RelationColumn>,
    is_this: bool,
    own_name: &str,
    value: Option<&Cell>,
) -> Result<String, String> {
    let dialect = index.dialect;
    let subject = || match is_this {
        true => "this value".to_owned(),
        false => format!("`{}`", dialect.written(own_name)),
    };
    let value = match value {
        Some(Cell::Text(value)) => value,
        Some(Cell::Null) => {
            return Err(format!(
                "{} is null, so it points to nothing, and nothing points to it",
                subject()
            ));
        }
        Some(Cell::Cut { .. }) => {
            return Err(format!("{} is too long to look for it", subject()));
        }
        None => return Err(format!("{} isn't there yet", subject())),
    };
    let type_name = column.map_or("", |column| &column.type_name);
    let class = class(index, type_name);
    // The servers compare the other types of PostgreSQL by their own rules, and a foreign key can only
    // have a type with such rules.
    let is_exact = can_be_key(class) || class == Class::AsText && dialect == Dialect::Postgres;
    if !is_exact
        || !is_sure_key(dialect, class, type_name, value)
        || depends_on_session(dialect, class, type_name, value)
    {
        return Err(format!(
            "{} can stand for more than one value of the type `{type_name}`, so nobody can look for \
             exactly this one",
            subject()
        ));
    }
    let written = literal(dialect, class, type_name, Some(value))
        .map_err(|why| format!("nobody can look for {}: {why}", subject()))?;
    Ok(format!("{} = {written}", dialect.written(name)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use querent_core::{
        ColumnSource, DatabaseKind, OriginColumn,
        catalog::{Catalog, Key, Schema},
    };

    use super::*;

    fn table(name: &str, columns: &[(&str, &str)], keys: &[ForeignKey]) -> Relation {
        Relation {
            name: name.to_owned(),
            columns: columns
                .iter()
                .map(|(name, type_name)| RelationColumn {
                    name: (*name).to_owned(),
                    type_name: (*type_name).to_owned(),
                    ..RelationColumn::default()
                })
                .collect(),
            primary_key: Some(Key {
                columns: vec![columns[0].0.to_owned()],
                ..Key::default()
            }),
            foreign_keys: keys.to_vec(),
            ..Relation::default()
        }
    }

    fn key(columns: &[&str], schema: &str, relation: &str, targets: &[&str]) -> ForeignKey {
        let all = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        ForeignKey {
            columns: all(columns),
            target_schema: schema.to_owned(),
            target_relation: relation.to_owned(),
            target_columns: all(targets),
            ..ForeignKey::default()
        }
    }

    fn index() -> Index {
        let schema = |name: &str, relations: Vec<Relation>| Schema {
            name: name.to_owned(),
            relations,
            ..Schema::default()
        };
        let int = "integer";
        let mut view = table("open_orders", &[("id", int), ("customer_id", int)], &[]);
        view.kind = RelationKind::View;
        let by_region = key(&["region", "code"], "crm", "Offices", &["region", "code"]);
        let to_events = || key(&["event_id"], "app", "events", &["id"]);
        let mut events = table("events", &[("id", int)], &[]);
        events.kind = RelationKind::PartitionedTable;
        let mut year = table("events_2026", &[("id", int)], &[]);
        year.partition_of = Some(("app".to_owned(), "events".to_owned()));
        let mut notes = table("notes", &[("id", int), ("event_id", int)], &[to_events()]);
        notes.kind = RelationKind::PartitionedTable;
        let mut old_notes = table(
            "notes_old",
            &[("id", int), ("event_id", int)],
            &[to_events()],
        );
        old_notes.partition_of = Some(("app".to_owned(), "notes".to_owned()));
        let app = vec![
            table(
                "orders",
                &[
                    ("id", int),
                    ("customer_id", int),
                    ("region", "text"),
                    ("code", "character varying(10)"),
                    ("weight", "double precision"),
                    ("price", "numeric(10,2)"),
                ],
                &[
                    key(&["customer_id"], "crm", "customers", &["id"]),
                    by_region.clone(),
                    key(&["weight"], "app", "weights", &["value"]),
                ],
            ),
            table(
                "flights",
                &[("id", int), ("origin", "text"), ("target", "text")],
                &[
                    key(&["origin"], "app", "airports", &["code"]),
                    key(&["target"], "app", "airports", &["code"]),
                    // The same again, under another name.
                    key(&["target"], "app", "airports", &["code"]),
                ],
            ),
            table("airports", &[("code", "text")], &[]),
            table("weights", &[("value", "double precision")], &[]),
            table(
                "staff",
                &[("id", int), ("boss_id", int)],
                &[key(&["boss_id"], "app", "staff", &["id"])],
            ),
            view,
            events,
            year,
            notes,
            old_notes,
        ];
        let crm = vec![
            table("customers", &[("id", int), ("email", "text")], &[]),
            table(
                "customer_details",
                &[("id", int), ("note", "text")],
                &[key(&["id"], "crm", "customers", &["id"])],
            ),
            table("Offices", &[("region", "text"), ("code", "text")], &[]),
        ];
        let catalog = Catalog {
            default_schemas: vec!["app".to_owned()],
            schemas: vec![schema("app", app), schema("crm", crm)],
            ..Catalog::default()
        };
        Index::new(Arc::new(catalog), DatabaseKind::Postgres).unwrap()
    }

    /// An empty name is a value that is calculated.
    fn from(columns: &[(&str, &str, &str)]) -> Origin {
        let columns = columns
            .iter()
            .map(|(schema, relation, column)| OriginColumn {
                source: (!column.is_empty()).then(|| ColumnSource {
                    schema: (*schema).to_owned(),
                    relation: (*relation).to_owned(),
                    column: (*column).to_owned(),
                }),
                ..OriginColumn::default()
            });
        Origin {
            columns: columns.collect(),
            ..Origin::default()
        }
    }

    fn cells(values: &[Option<&str>]) -> Vec<Cell> {
        let cell = |value: &Option<&str>| match value {
            Some(value) => Cell::Text((*value).to_owned()),
            None => Cell::Null,
        };
        values.iter().map(cell).collect()
    }

    fn ways(
        origin: &Origin,
        statement: &str,
        column: usize,
        values: &[Option<&str>],
    ) -> Result<Vec<String>, String> {
        let values = cells(values);
        let found = follow(&index(), origin, statement, column, |at| values.get(at))?;
        let show = |it: Related| {
            let arrow = if it.points_here { "<-" } else { "->" };
            format!("{arrow} {}", it.sql)
        };
        Ok(found.into_iter().map(show).collect())
    }

    #[test]
    fn a_foreign_key_leads_to_the_row_that_it_points_to() {
        let origin = from(&[("app", "orders", "id"), ("app", "orders", "customer_id")]);
        let statement = "select id, customer_id as c from orders";
        let values = [Some("7"), Some("2")];
        assert_eq!(
            ways(&origin, statement, 1, &values).unwrap(),
            ["-> select * from crm.customers where id = 2"]
        );
        assert_eq!(
            ways(&origin, statement, 0, &values).unwrap_err(),
            "`id` has no foreign key, and none points to it"
        );
    }

    #[test]
    fn a_key_leads_to_all_rows_that_point_to_it() {
        let origin = from(&[("app", "airports", "code")]);
        assert_eq!(
            ways(&origin, "select * from airports", 0, &[Some("O'Hare")]).unwrap(),
            [
                "<- select * from app.flights where origin = 'O''Hare'",
                "<- select * from app.flights where target = 'O''Hare'",
            ]
        );
        let origin = from(&[("crm", "customer_details", "id")]);
        assert_eq!(
            ways(
                &origin,
                "select * from crm.customer_details",
                0,
                &[Some("2")]
            )
            .unwrap(),
            ["-> select * from crm.customers where id = 2"]
        );
        let origin = from(&[("app", "staff", "id"), ("app", "staff", "boss_id")]);
        let values = [Some("5"), Some("1")];
        let all = |column| ways(&origin, "select * from staff", column, &values).unwrap();
        assert_eq!(all(0), ["<- select * from app.staff where boss_id = 5"]);
        assert_eq!(all(1), ["-> select * from app.staff where id = 1"]);
    }

    #[test]
    fn a_key_of_several_columns_needs_all_of_them_from_the_same_row() {
        let origin = from(&[("app", "orders", "code"), ("app", "orders", "region")]);
        let values = [Some("A1"), Some("north")];
        for column in [0, 1] {
            assert_eq!(
                ways(&origin, "select code, region from orders", column, &values).unwrap(),
                ["-> select * from crm.\"Offices\" where region = 'north' and code = 'A1'"]
            );
        }
        let why = |origin: &Origin, statement: &str, values: &[Option<&str>]| {
            ways(origin, statement, 0, values).unwrap_err()
        };
        let twice = "select a.code, b.region from orders a join orders b on a.id = b.id + 1";
        assert!(why(&origin, twice, &values).contains("more than once"));
        let null = [Some("A1"), None];
        assert!(
            why(&origin, "select code, region from orders", &null).starts_with("`region` is null")
        );
        let alone = from(&[("app", "orders", "code")]);
        assert!(
            why(&alone, "select code from orders", &values)
                .contains("Add `region` to the statement")
        );
    }

    #[test]
    fn what_leads_nowhere_says_why() {
        let origin = from(&[
            ("app", "orders", "customer_id"),
            ("", "", ""),
            ("app", "orders", "weight"),
            ("app", "open_orders", "customer_id"),
            ("app", "gone", "id"),
        ]);
        let statement = "select customer_id, 1 + 1, weight from orders";
        let values = [None, Some("2"), Some("1.5"), Some("2"), Some("1")];
        for (column, expected) in [
            (0, "this value is null"),
            (1, "this value is calculated"),
            (
                2,
                "this value can stand for more than one value of the type `double precision`",
            ),
            (3, "`open_orders` is a view"),
            (4, "Querent doesn't know the table `gone`"),
        ] {
            let why = ways(&origin, statement, column, &values).unwrap_err();
            assert!(why.starts_with(expected), "{why}");
        }
        let mut unknown = from(&[("", "", "")]);
        unknown.problem = Some("nobody can tell".to_owned());
        let why = ways(&unknown, statement, 0, &values).unwrap_err();
        assert_eq!(why, "nobody can tell");
        let index = index();
        let missing = follow(&index, &origin, statement, 0, |_| None).unwrap_err();
        assert_eq!(missing, "this value isn't there yet");
    }

    #[test]
    fn partitions_have_the_keys_of_the_whole_table() {
        let origin = from(&[("app", "events_2026", "id")]);
        assert_eq!(
            ways(&origin, "select * from events_2026", 0, &[Some("3")]).unwrap(),
            ["<- select * from app.notes where event_id = 3"]
        );
        let origin = from(&[("app", "notes_old", "event_id")]);
        assert_eq!(
            ways(&origin, "select * from notes_old", 0, &[Some("3")]).unwrap(),
            ["-> select * from app.events where id = 3"]
        );
    }
}
