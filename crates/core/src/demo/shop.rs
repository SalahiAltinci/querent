//! The schema and the rows of the demo database.

use crate::{
    Column, ColumnSource, Error, ErrorKind, ValueKind,
    catalog::{
        Argument, Catalog, Check, ForeignKey, Index, IndexPart, Key, ObjectKind, ObjectPath,
        Relation, RelationColumn, RelationKind, Routine, Schema, Trigger,
    },
    facts::{Facts, Question, Reference, TableFacts},
};

const SCHEMA: &str = "shop";

type Rows = Vec<Vec<Option<&'static str>>>;

pub fn exists(relation: &str) -> bool {
    relations().iter().any(|(found, _)| found.name == relation)
}

/// The columns and rows of a relation that [`exists`].
pub fn rows(relation: &str) -> (Vec<Column>, Rows) {
    let Some((relation, rows)) = relations()
        .into_iter()
        .find(|(found, _)| found.name == relation)
    else {
        return (Vec::new(), Vec::new());
    };
    let columns = relation
        .columns
        .into_iter()
        .map(|column| Column {
            kind: match column.type_name.as_str() {
                "integer" | "numeric(10,2)" => ValueKind::Number,
                "boolean" => ValueKind::Boolean,
                "timestamp" => ValueKind::Time,
                "json" => ValueKind::Json,
                _ => ValueKind::Text,
            },
            source: Some(ColumnSource {
                schema: SCHEMA.to_owned(),
                relation: relation.name.clone(),
                column: column.name.clone(),
            }),
            name: column.name,
            type_name: column.type_name,
        })
        .collect();
    (columns, rows)
}

pub fn catalog() -> Catalog {
    Catalog {
        exact_names: None,
        missing: Vec::new(),
        server: "Querent demo".to_owned(),
        default_schemas: vec![SCHEMA.to_owned()],
        schemas: vec![Schema {
            name: SCHEMA.to_owned(),
            comment: Some("A small shop that sells tea".to_owned()),
            relations: relations().into_iter().map(|(found, _)| found).collect(),
            routines: routines(),
            ..Schema::default()
        }],
    }
}

/// All of its tables are simple: what has triggers here only says so.
pub fn facts(question: &Question) -> Facts {
    let all: Vec<Relation> = relations().into_iter().map(|(found, _)| found).collect();
    let refers_to = |child: &Relation, name: &str| -> Vec<Reference> {
        let keys = child.foreign_keys.iter();
        let keys = keys.filter(|key| key.target_relation == name);
        let reference = |key: &ForeignKey| Reference {
            schema: SCHEMA.to_owned(),
            name: child.name.clone(),
            columns: key.columns.clone(),
            target_columns: key.target_columns.clone(),
            ..Reference::default()
        };
        keys.map(reference).collect()
    };
    let table = |relation: &Relation| TableFacts {
        schema: SCHEMA.to_owned(),
        name: relation.name.clone(),
        columns: relation
            .columns
            .iter()
            .map(|one| one.name.clone())
            .collect(),
        doubt: (relation.kind != RelationKind::Table).then_some("is a view"),
        referred_by: all
            .iter()
            .flat_map(|child| refers_to(child, &relation.name))
            .collect(),
        ..TableFacts::default()
    };
    let tables = question.tables.iter().map(|name| {
        let is_here = name.schema.as_deref().is_none_or(|schema| schema == SCHEMA);
        let found = all.iter().find(|one| is_here && one.name == name.name);
        found.map(table)
    });
    Facts {
        tables: tables.collect(),
        types: vec![Some("isn't a type that Querent knows"); question.types.len()],
        sequences: vec![false; question.sequences.len()],
        new_schema: SCHEMA.to_owned(),
        ..Facts::default()
    }
}

fn relations() -> Vec<(Relation, Rows)> {
    let customers = Relation {
        name: "customers".to_owned(),
        comment: Some("People who bought something".to_owned()),
        row_estimate: Some(4),
        columns: vec![
            column("id", "integer"),
            column("name", "text"),
            nullable("email", "text"),
            RelationColumn {
                default: Some("CURRENT_TIMESTAMP".to_owned()),
                ..column("created_at", "timestamp")
            },
        ],
        primary_key: Some(key("customers_pkey", &["id"])),
        unique_keys: vec![key("customers_email_key", &["email"])],
        indexes: vec![
            index("customers_pkey", true, &["id"]),
            index("customers_email_key", true, &["email"]),
        ],
        ..Relation::default()
    };
    let products = Relation {
        name: "products".to_owned(),
        row_estimate: Some(4),
        columns: vec![
            column("id", "integer"),
            column("name", "text"),
            column("price", "numeric(10,2)"),
            nullable("attributes", "json"),
        ],
        primary_key: Some(key("products_pkey", &["id"])),
        indexes: vec![index("products_pkey", true, &["id"])],
        checks: vec![Check {
            name: Some("products_price_check".to_owned()),
            expression: "price >= 0".to_owned(),
        }],
        ..Relation::default()
    };
    let orders = Relation {
        name: "orders".to_owned(),
        row_estimate: Some(5),
        columns: vec![
            column("id", "integer"),
            column("customer_id", "integer"),
            column("placed_at", "timestamp"),
            RelationColumn {
                default: Some("false".to_owned()),
                ..column("shipped", "boolean")
            },
            RelationColumn {
                comment: Some("What the customer wrote".to_owned()),
                ..nullable("note", "text")
            },
        ],
        primary_key: Some(key("orders_pkey", &["id"])),
        foreign_keys: vec![foreign_key("orders", "customer_id", "customers")],
        indexes: vec![
            index("orders_pkey", true, &["id"]),
            index("orders_customer_id_idx", false, &["customer_id"]),
        ],
        triggers: vec![Trigger {
            name: "orders_check_customer".to_owned(),
            action: "BEFORE INSERT FOR EACH ROW EXECUTE FUNCTION check_customer()".to_owned(),
        }],
        ..Relation::default()
    };
    let order_lines = Relation {
        name: "order_lines".to_owned(),
        row_estimate: Some(7),
        columns: vec![
            column("order_id", "integer"),
            column("product_id", "integer"),
            column("quantity", "integer"),
        ],
        primary_key: Some(key("order_lines_pkey", &["order_id", "product_id"])),
        foreign_keys: vec![
            ForeignKey {
                on_delete: Some("CASCADE".to_owned()),
                ..foreign_key("order_lines", "order_id", "orders")
            },
            foreign_key("order_lines", "product_id", "products"),
        ],
        indexes: vec![index("order_lines_pkey", true, &["order_id", "product_id"])],
        checks: vec![Check {
            name: Some("order_lines_quantity_check".to_owned()),
            expression: "quantity > 0".to_owned(),
        }],
        ..Relation::default()
    };
    let customer_totals = Relation {
        name: "customer_totals".to_owned(),
        kind: RelationKind::View,
        columns: vec![
            nullable("customer_id", "integer"),
            nullable("name", "text"),
            nullable("total", "numeric(10,2)"),
        ],
        ..Relation::default()
    };
    vec![
        (
            customers,
            vec![
                row([
                    "1",
                    "Ada Lovelace",
                    "ada@example.com",
                    "2026-01-05 09:12:00",
                ]),
                row([
                    "2",
                    "Grace Hopper",
                    "grace@example.com",
                    "2026-01-17 16:40:31",
                ]),
                vec![
                    Some("3"),
                    Some("Åsa Öberg"),
                    None,
                    Some("2026-02-02 11:00:05"),
                ],
                row(["4", "李 小龙", "", "2026-03-21 08:30:00"]),
            ],
        ),
        (
            products,
            vec![
                row(["1", "Assam", "7.50", r#"{"origin": "India", "grams": 100}"#]),
                row([
                    "2",
                    "Sencha",
                    "11.90",
                    r#"{"origin": "Japan", "grams": 80}"#,
                ]),
                row(["3", "Rooibos", "5.00", r#"{"caffeine": false}"#]),
                vec![Some("4"), Some("Teapot"), Some("39.00"), None],
            ],
        ),
        (
            orders,
            vec![
                vec![
                    Some("1"),
                    Some("1"),
                    Some("2026-02-01 10:00:00"),
                    Some("true"),
                    None,
                ],
                row([
                    "2",
                    "2",
                    "2026-02-03 12:30:00",
                    "true",
                    "Leave it at the door",
                ]),
                row([
                    "3",
                    "1",
                    "2026-02-11 18:05:44",
                    "true",
                    "A gift.\nPlease wrap it.",
                ]),
                vec![
                    Some("4"),
                    Some("3"),
                    Some("2026-03-01 07:55:10"),
                    Some("false"),
                    None,
                ],
                vec![
                    Some("5"),
                    Some("4"),
                    Some("2026-03-22 09:00:00"),
                    Some("false"),
                    None,
                ],
            ],
        ),
        (
            order_lines,
            vec![
                row(["1", "1", "2"]),
                row(["1", "4", "1"]),
                row(["2", "2", "1"]),
                row(["3", "3", "4"]),
                row(["4", "1", "1"]),
                row(["4", "2", "2"]),
                row(["5", "4", "1"]),
            ],
        ),
        (
            customer_totals,
            vec![
                row(["1", "Ada Lovelace", "74.00"]),
                row(["2", "Grace Hopper", "11.90"]),
                row(["3", "Åsa Öberg", "31.30"]),
                row(["4", "李 小龙", "39.00"]),
            ],
        ),
    ]
}

fn routines() -> Vec<Routine> {
    let routine = |name: &str, arguments: Vec<Argument>, returns: &str, comment: &str| Routine {
        name: name.to_owned(),
        arguments,
        returns: Some(returns.to_owned()),
        comment: Some(comment.to_owned()),
        ..Routine::default()
    };
    vec![
        routine("disconnect", vec![], "text", "Loses the connection"),
        routine(
            "fail",
            vec![argument("message", "text")],
            "text",
            "Fails with a message",
        ),
        routine(
            "notice",
            vec![argument("message", "text")],
            "text",
            "Sends a notice",
        ),
        routine(
            "rows",
            vec![
                argument("count", "integer"),
                Argument {
                    has_default: true,
                    ..argument("seconds", "numeric")
                },
            ],
            "TABLE(n integer, label text)",
            "Returns many rows",
        ),
        routine(
            "sleep",
            vec![argument("seconds", "numeric")],
            "text",
            "Waits",
        ),
        routine(
            "text",
            vec![argument("length", "integer")],
            "text",
            "Returns a long text",
        ),
    ]
}

/// SQL that would create the object, in the style of PostgreSQL.
pub fn definition(object: &ObjectPath) -> Result<String, Error> {
    let found = match object.kind {
        _ if object.schema != SCHEMA => None,
        ObjectKind::Relation => relations()
            .into_iter()
            .find(|(relation, _)| relation.name == object.name)
            .map(|(relation, _)| match relation.kind {
                RelationKind::View => VIEW.to_owned(),
                _ => table(&relation),
            }),
        ObjectKind::Routine => routines()
            .into_iter()
            .find(|routine| routine.name == object.name)
            .map(|routine| {
                let arguments: Vec<_> = routine
                    .arguments
                    .iter()
                    .map(|argument| {
                        let name = argument.name.as_deref().unwrap_or_default();
                        format!("{name} {}", argument.type_name)
                    })
                    .collect();
                format!(
                    "CREATE FUNCTION shop.{}({}) RETURNS {} LANGUAGE demo;",
                    routine.name,
                    arguments.join(", "),
                    routine.returns.unwrap_or_default()
                )
            }),
        ObjectKind::Index => relations().into_iter().find_map(|(relation, _)| {
            let index = relation.indexes.iter().find(|i| i.name == object.name)?;
            Some(create_index(&relation.name, index))
        }),
        ObjectKind::Type | ObjectKind::Sequence | ObjectKind::Trigger => None,
    };
    found.ok_or_else(|| {
        Error::new(
            ErrorKind::NotFound,
            format!("there is no `{}.{}`", object.schema, object.name),
        )
    })
}

const VIEW: &str = "\
CREATE VIEW shop.customer_totals AS
SELECT c.id AS customer_id, c.name, sum(l.quantity * p.price) AS total
FROM shop.customers c
JOIN shop.orders o ON o.customer_id = c.id
JOIN shop.order_lines l ON l.order_id = o.id
JOIN shop.products p ON p.id = l.product_id
GROUP BY c.id, c.name;";

fn table(table: &Relation) -> String {
    let mut lines: Vec<String> = table
        .columns
        .iter()
        .map(|column| {
            let mut line = format!("{} {}", column.name, column.type_name);
            if let Some(default) = &column.default {
                line += &format!(" DEFAULT {default}");
            }
            if !column.nullable {
                line += " NOT NULL";
            }
            line
        })
        .collect();
    let named = |name: &Option<String>, rest: String| match name {
        Some(name) => format!("CONSTRAINT {name} {rest}"),
        None => rest,
    };
    if let Some(key) = &table.primary_key {
        let rest = format!("PRIMARY KEY ({})", key.columns.join(", "));
        lines.push(named(&key.name, rest));
    }
    for key in &table.unique_keys {
        let rest = format!("UNIQUE ({})", key.columns.join(", "));
        lines.push(named(&key.name, rest));
    }
    for key in &table.foreign_keys {
        let mut rest = format!(
            "FOREIGN KEY ({}) REFERENCES {}.{} ({})",
            key.columns.join(", "),
            key.target_schema,
            key.target_relation,
            key.target_columns.join(", ")
        );
        if let Some(action) = &key.on_delete {
            rest += &format!(" ON DELETE {action}");
        }
        lines.push(named(&key.name, rest));
    }
    for check in &table.checks {
        lines.push(named(&check.name, format!("CHECK ({})", check.expression)));
    }
    let mut sql = format!(
        "CREATE TABLE {SCHEMA}.{} (\n    {}\n);",
        table.name,
        lines.join(",\n    ")
    );
    for index in table.indexes.iter().filter(|index| !index.unique) {
        sql += "\n\n";
        sql += &create_index(&table.name, index);
    }
    sql
}

fn create_index(table: &str, index: &Index) -> String {
    let parts: Vec<_> = index
        .parts
        .iter()
        .map(|part| match part {
            IndexPart::Column(name) | IndexPart::Expression(name) => name.as_str(),
        })
        .collect();
    format!(
        "CREATE {}INDEX {} ON {SCHEMA}.{table} ({});",
        if index.unique { "UNIQUE " } else { "" },
        index.name,
        parts.join(", ")
    )
}

fn row<const N: usize>(cells: [&'static str; N]) -> Vec<Option<&'static str>> {
    cells.map(Some).to_vec()
}

fn column(name: &str, type_name: &str) -> RelationColumn {
    RelationColumn {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        ..RelationColumn::default()
    }
}

fn nullable(name: &str, type_name: &str) -> RelationColumn {
    RelationColumn {
        nullable: true,
        ..column(name, type_name)
    }
}

fn argument(name: &str, type_name: &str) -> Argument {
    Argument {
        name: Some(name.to_owned()),
        type_name: type_name.to_owned(),
        ..Argument::default()
    }
}

fn names(columns: &[&str]) -> Vec<String> {
    columns.iter().map(|&column| column.to_owned()).collect()
}

fn key(name: &str, columns: &[&str]) -> Key {
    Key {
        name: Some(name.to_owned()),
        columns: names(columns),
    }
}

fn index(name: &str, unique: bool, columns: &[&str]) -> Index {
    Index {
        name: name.to_owned(),
        unique,
        parts: names(columns).into_iter().map(IndexPart::Column).collect(),
        method: Some("btree".to_owned()),
        condition: None,
    }
}

/// From a column to the `id` of another table.
fn foreign_key(table: &str, column: &str, target: &str) -> ForeignKey {
    ForeignKey {
        name: Some(format!("{table}_{column}_fkey")),
        columns: names(&[column]),
        target_schema: SCHEMA.to_owned(),
        target_relation: target.to_owned(),
        target_columns: names(&["id"]),
        ..ForeignKey::default()
    }
}
