//! The order of values whose type has one of its own: enums, and the sets of MySQL. A result has
//! only their names, and by the alphabet `high` would come before `low`.

use querent_core::{
    Column, DatabaseKind, ValueKind,
    catalog::{Catalog, Schema, TypeKind},
};

use crate::Dialect;

/// How the database puts the values of a column in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnOrder {
    /// As numbers, times or texts, which one sees in the values.
    Usual,
    /// As in this list.
    Enum(Vec<String>),
    /// A value is some of this list, with commas between them. Each weighs as much as all before it
    /// and one more.
    Set(Vec<String>),
    /// The type can have an order of its own that isn't known here, so it is up to the database.
    Unknown,
}

impl OwnOrder {
    /// Where a value stands. `None` if that isn't known, for example because somebody has given
    /// the type another value since.
    pub fn place(&self, value: &str) -> Option<u64> {
        let find = |values: &[String], wanted: &str| {
            let at = values.iter().position(|value| value == wanted)?;
            u64::try_from(at).ok()
        };
        match self {
            Self::Enum(values) => find(values, value),
            Self::Set(_) if value.is_empty() => Some(0),
            Self::Set(values) => value.split(',').try_fold(0, |sum, one| {
                Some(sum | 1_u64.checked_shl(u32::try_from(find(values, one)?).ok()?)?)
            }),
            Self::Usual | Self::Unknown => None,
        }
    }
}

/// The order of the values of a column. Without a catalog, [`OwnOrder::Unknown`] means that it is
/// worth looking into one.
pub fn own_order(column: &Column, catalog: Option<&Catalog>, kind: DatabaseKind) -> OwnOrder {
    match kind {
        DatabaseKind::Postgres => postgres(column, catalog),
        DatabaseKind::Mysql => mysql(column, catalog),
        _ => OwnOrder::Usual,
    }
}

/// The order of an array goes by its elements, which are left to the database.
fn postgres(column: &Column, catalog: Option<&Catalog>) -> OwnOrder {
    let name = column.type_name.trim_end_matches("[]");
    let is_array = name.len() < column.type_name.len();
    // The last one is for a server that doesn't say what the type is called.
    let can_be_enum = column.kind == ValueKind::Text || is_array || name.starts_with("type ");
    if !can_be_enum || is_built_in(name) {
        return OwnOrder::Usual;
    }
    let Some(catalog) = catalog else {
        return OwnOrder::Unknown;
    };
    // PostgreSQL decides by rules of its own which names need quotes.
    let written = |name: &str| [name.to_owned(), Dialect::Postgres.quoted(name)];
    let in_schema = |schema: &Schema, own: &str| {
        name.strip_suffix(own)
            .and_then(|before| before.strip_suffix('.'))
            .is_some_and(|before| written(&schema.name).contains(&before.to_owned()))
    };
    let types = catalog
        .schemas
        .iter()
        .flat_map(|schema| schema.types.iter().map(move |found| (schema, found)));
    let mut same = types.filter(|(schema, found)| {
        let own = written(&found.name);
        own.iter().any(|own| name == own || in_schema(schema, own))
    });
    match (same.next(), same.next()) {
        // Two schemas can have a type of this name.
        (Some((_, found)), None) => match found.kind {
            TypeKind::Enum if !is_array => OwnOrder::Enum(found.values.clone()),
            TypeKind::Enum | TypeKind::Domain => OwnOrder::Unknown,
            _ => OwnOrder::Usual,
        },
        _ => OwnOrder::Unknown,
    }
}

/// The types that PostgreSQL calls by another name than its catalog, and those that are in most
/// results.
fn is_built_in(name: &str) -> bool {
    [
        "text",
        "character",
        "name",
        "\"char\"",
        "citext",
        "smallint",
        "integer",
        "bigint",
        "numeric",
        "real",
        "double precision",
        "boolean",
        "date",
        "time",
        "timestamp",
        "interval",
        "bit",
        "uuid",
    ]
    .iter()
    .any(|built_in| {
        name.strip_prefix(built_in)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '(']))
    })
}

/// Only the catalog has the values, and only for a column of a table.
fn mysql(column: &Column, catalog: Option<&Catalog>) -> OwnOrder {
    let is_set = match column.type_name.as_str() {
        "enum" => false,
        "set" => true,
        _ => return OwnOrder::Usual,
    };
    let values = catalog
        .zip(column.source.as_ref())
        .and_then(|(catalog, source)| {
            let mut schemas = catalog.schemas.iter();
            let schema = schemas.find(|schema| schema.name == source.schema)?;
            let mut relations = schema.relations.iter();
            let relation = relations.find(|relation| relation.name == source.relation)?;
            let mut columns = relation.columns.iter();
            let found = columns.find(|found| found.name == source.column)?;
            values_of(found.type_name.strip_prefix(&column.type_name)?)
        });
    match values {
        Some(values) if is_set => OwnOrder::Set(values),
        // What an enum doesn't have is an empty text in there, before all others.
        Some(values) => OwnOrder::Enum(
            Some(String::new())
                .filter(|empty| !values.contains(empty))
                .into_iter()
                .chain(values)
                .collect(),
        ),
        None => OwnOrder::Unknown,
    }
}

/// The values in `('a','it''s')`.
fn values_of(list: &str) -> Option<Vec<String>> {
    let mut chars = list.strip_prefix('(')?.chars().peekable();
    let mut values = Vec::new();
    loop {
        if chars.next()? != '\'' {
            return None;
        }
        let mut value = String::new();
        loop {
            match chars.next()? {
                '\'' if chars.next_if_eq(&'\'').is_some() => value.push('\''),
                '\'' => break,
                '\\' => value.push(match chars.next()? {
                    'n' => '\n',
                    'r' => '\r',
                    '0' => '\0',
                    char => char,
                }),
                char => value.push(char),
            }
        }
        values.push(value);
        match chars.next()? {
            ',' => {}
            ')' => return Some(values),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use querent_core::{
        ColumnSource,
        catalog::{Relation, RelationColumn, Type},
    };

    use super::*;

    fn column(type_name: &str, kind: ValueKind) -> Column {
        Column {
            name: "x".to_owned(),
            type_name: type_name.to_owned(),
            kind,
            source: None,
        }
    }

    fn catalog(types: &[(&str, &str, TypeKind)]) -> Catalog {
        let schemas = ["public", "Other one"].map(|schema| Schema {
            name: schema.to_owned(),
            types: types
                .iter()
                .filter(|(its, ..)| *its == schema)
                .map(|(_, name, kind)| Type {
                    name: (*name).to_owned(),
                    kind: *kind,
                    values: vec!["low".to_owned(), "high".to_owned()],
                    ..Type::default()
                })
                .collect(),
            ..Schema::default()
        });
        Catalog {
            schemas: schemas.into(),
            ..Catalog::default()
        }
    }

    #[test]
    fn an_enum_of_postgres_has_the_order_of_the_catalog() {
        let catalog = catalog(&[
            ("public", "priority", TypeKind::Enum),
            ("Other one", "My level", TypeKind::Enum),
            ("public", "twice", TypeKind::Enum),
            ("Other one", "twice", TypeKind::Enum),
            ("public", "money2", TypeKind::Other),
        ]);
        let order = |type_name: &str, kind| {
            let column = column(type_name, kind);
            own_order(&column, Some(&catalog), DatabaseKind::Postgres)
        };
        for name in ["priority", "\"Other one\".\"My level\"", "public.twice"] {
            let found = order(name, ValueKind::Text);
            assert_eq!(
                (found.place("low"), found.place("high")),
                (Some(0), Some(1)),
                "{name}"
            );
            assert_eq!(found.place("urgent"), None, "somebody has added it since");
        }
        // Nobody knows which one is meant, or what it is.
        for name in ["twice", "gone", "type 12345", "priority[]", "gone[]"] {
            assert_eq!(order(name, ValueKind::Text), OwnOrder::Unknown, "{name}");
        }
        for name in [
            "text",
            "character varying(20)",
            "money2",
            "integer[]",
            "numeric(10,2)[]",
        ] {
            assert_eq!(order(name, ValueKind::Text), OwnOrder::Usual, "{name}");
        }
        assert_eq!(order("priority", ValueKind::Number), OwnOrder::Usual);
        // Without a catalog it is only clear for some.
        let unread = |name| own_order(&column(name, ValueKind::Text), None, DatabaseKind::Postgres);
        assert_eq!(unread("priority"), OwnOrder::Unknown);
        assert_eq!(unread("text"), OwnOrder::Usual);
        // A schema can be called like a type.
        assert_eq!(unread("text.priority"), OwnOrder::Unknown);
    }

    #[test]
    fn enums_and_sets_of_mysql_have_the_order_of_their_table() {
        let relation_column = |name: &str, type_name: &str| RelationColumn {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            ..RelationColumn::default()
        };
        let catalog = Catalog {
            schemas: vec![Schema {
                name: "shop".to_owned(),
                relations: vec![Relation {
                    name: "orders".to_owned(),
                    columns: vec![
                        relation_column("p", r"enum('z','it''s','a,b','c\\d','e\nf')"),
                        relation_column("s", "set('x','b','a')"),
                        relation_column("odd", "enum('a'"),
                    ],
                    ..Relation::default()
                }],
                ..Schema::default()
            }],
            ..Catalog::default()
        };
        let order = |type_name: &str, name: &str| {
            let mut column = column(type_name, ValueKind::Text);
            column.source = Some(ColumnSource {
                schema: "shop".to_owned(),
                relation: "orders".to_owned(),
                column: name.to_owned(),
            });
            own_order(&column, Some(&catalog), DatabaseKind::Mysql)
        };
        let found = order("enum", "p");
        let places = ["", "z", "it's", "a,b", "c\\d", "e\nf"].map(|value| found.place(value));
        assert_eq!(places, [0, 1, 2, 3, 4, 5].map(Some));
        assert_eq!(found.place("new"), None);
        let found = order("set", "s");
        let places = ["", "x", "b", "x,b", "a", "x,b,a"].map(|value| found.place(value));
        assert_eq!(places, [0, 1, 2, 3, 4, 7].map(Some));
        assert_eq!(found.place("x,new"), None);
        for (type_name, name) in [("enum", "odd"), ("enum", "gone"), ("set", "p")] {
            assert_eq!(order(type_name, name), OwnOrder::Unknown, "{name}");
        }
        assert_eq!(order("varchar(20)", "p"), OwnOrder::Usual);
        // As in a `union`, which isn't a column of any table.
        let unread = own_order(
            &column("enum", ValueKind::Text),
            Some(&catalog),
            DatabaseKind::Mysql,
        );
        assert_eq!(unread, OwnOrder::Unknown);
    }
}
