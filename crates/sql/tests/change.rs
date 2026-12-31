//! Which values can be changed, and the statements that change them.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use proptest::prelude::*;
use querent_core::{
    Cell, Column, ColumnSource, DatabaseKind, NewValue, Origin, Row, RowChange, ValueKind,
    catalog::{
        Catalog, ForeignKey, Identity, Index as TableIndex, IndexPart, Key, Relation,
        RelationColumn, RelationKind, Schema,
    },
};
use querent_sql::{
    Dialect, Index, Plan, StatementClass, changes_every_row, classify, origin, plan, split,
};

use DatabaseKind::{Mysql, Oracle, Postgres, Sqlite};

/// `name type`, with `?` at the end when it may be null.
fn columns(list: &[&str]) -> Vec<RelationColumn> {
    list.iter()
        .map(|text| {
            let nullable = text.ends_with('?');
            let (name, type_name) = text.trim_end_matches('?').split_once(' ').unwrap();
            RelationColumn {
                name: name.to_owned(),
                type_name: type_name.to_owned(),
                nullable,
                ..RelationColumn::default()
            }
        })
        .collect()
}

fn key(columns: &[&str]) -> Key {
    Key {
        name: None,
        columns: columns.iter().map(|name| (*name).to_owned()).collect(),
    }
}

/// A small shop, with the names and types of this kind of database.
fn shop(kind: DatabaseKind) -> Index {
    let (number, text, float, stamp) = match kind {
        Oracle => ("NUMBER(10)", "VARCHAR2(20)", "BINARY_DOUBLE", "DATE"),
        Mysql => ("int", "varchar(20)", "float", "timestamp"),
        Sqlite => ("INTEGER", "TEXT", "REAL", "DATE"),
        _ => (
            "integer",
            "character varying(20)",
            "double precision",
            "timestamp(3) with time zone",
        ),
    };
    let named = |name: &str| match kind {
        Oracle => name.to_uppercase(),
        _ => name.to_owned(),
    };
    let relation = |name: &str, list: &[String], keys: &[&str]| {
        let list: Vec<&str> = list.iter().map(String::as_str).collect();
        let mut relation = Relation {
            name: named(name),
            columns: columns(&list),
            ..Relation::default()
        };
        if !keys.is_empty() {
            relation.primary_key = Some(key(keys));
        }
        for column in &mut relation.columns {
            column.name = named(&column.name);
        }
        if let Some(key) = &mut relation.primary_key {
            key.columns = key.columns.iter().map(|name| named(name)).collect();
        }
        relation
    };
    let mut customers = relation(
        "customers",
        &[
            format!("id {number}"),
            format!("name {text}"),
            format!("email {text}?"),
            format!("weight {float}?"),
        ],
        &["id"],
    );
    customers.columns[0].identity = Some(Identity::ByDefault);
    let mut orders = relation(
        "orders",
        &[
            format!("id {number}"),
            format!("customer_id {number}"),
            format!("price {number}"),
            format!("total {number}?"),
        ],
        &["id"],
    );
    orders.columns[3].generated = Some("price * 2".to_owned());
    orders.foreign_keys = vec![ForeignKey {
        columns: vec![named("customer_id")],
        target_schema: named("shop"),
        target_relation: named("customers"),
        target_columns: vec![named("id")],
        on_delete: Some("CASCADE".to_owned()),
        ..ForeignKey::default()
    }];
    let log = relation("log", &[format!("line {text}?")], &[]);
    let measures = relation(
        "measures",
        &[format!("weight {float}"), format!("at {stamp}")],
        &["weight"],
    );
    let mut codes = relation(
        "codes",
        &[
            format!("code {text}"),
            format!("alias {text}?"),
            format!("note {text}?"),
        ],
        &[],
    );
    codes.indexes = ["alias", "code"]
        .map(|name| TableIndex {
            name: format!("{name}_index"),
            unique: true,
            parts: vec![IndexPart::Column(named(name))],
            ..TableIndex::default()
        })
        .into();
    let items = relation(
        "items",
        &[
            format!("order_id {number}"),
            format!("place {number}"),
            format!("amount {number}"),
        ],
        &["order_id", "place"],
    );
    let mut cheap = relation("cheap", &[format!("id {number}")], &[]);
    cheap.kind = RelationKind::View;
    let catalog = Catalog {
        default_schemas: vec![named("shop")],
        schemas: vec![Schema {
            name: named("shop"),
            relations: vec![customers, orders, log, measures, codes, items, cheap],
            ..Schema::default()
        }],
        ..Catalog::default()
    };
    Index::new(Arc::new(catalog), kind).unwrap()
}

/// Columns of a result: `name` for an expression, `orders.id` for that of a table, and
/// `x=orders.id` when it has another name.
fn shown(kind: DatabaseKind, list: &str) -> Vec<Column> {
    let named = |name: &str| match kind {
        Oracle => name.to_uppercase(),
        _ => name.to_owned(),
    };
    list.split_whitespace()
        .map(|text| {
            let (name, path) = text.split_once('=').unwrap_or(("", text));
            let source = path.split_once('.');
            let own = source.map_or(path, |(_, column)| column);
            Column {
                name: named(if name.is_empty() { own } else { name }),
                type_name: String::new(),
                kind: ValueKind::Text,
                source: source
                    .filter(|_| kind != Oracle)
                    .map(|(relation, column)| ColumnSource {
                        schema: "shop".to_owned(),
                        relation: relation.to_owned(),
                        column: column.to_owned(),
                    }),
            }
        })
        .collect()
}

fn origin_of(kind: DatabaseKind, list: &str, statement: &str) -> Origin {
    origin(&shown(kind, list), statement, &shop(kind), true, |_| true)
}

#[test]
fn a_row_is_found_by_its_key_in_every_database() {
    for kind in [Postgres, Mysql, Sqlite, Oracle] {
        for (list, statement) in [
            (
                "customers.id customers.name customers.email customers.weight",
                "select * from customers",
            ),
            (
                "customers.name customers.id",
                "select c.name, c.id from shop.customers c where id in (select max(id) from customers)",
            ),
            (
                "x=customers.name customers.id",
                "select name as x, id from customers order by 1",
            ),
            (
                "customers.id customers.name",
                "with x as (select * from customers) select id, name from x",
            ),
            (
                "customers.id customers.name",
                "select id, name from (select id, name from customers where id > 1) x",
            ),
            (
                "upper customers.id",
                "select upper(name) as upper, id from customers",
            ),
        ] {
            let origin = origin_of(kind, list, statement);
            assert_eq!(origin.problem, None, "{kind}: {statement}");
            assert_eq!(origin.table.unwrap().relation.to_lowercase(), "customers");
            assert_eq!(origin.fixed_rows, None);
            for (column, text) in origin.columns.iter().zip(list.split_whitespace()) {
                assert_eq!(column.source.is_some(), text.contains('.'), "{statement}");
                assert_eq!(column.problem.is_none(), text.contains('.'), "{statement}");
            }
        }
    }
}

#[test]
fn a_result_that_cannot_be_changed_says_why() {
    for (list, statement, reason) in [
        (
            "customers.name",
            "select name from customers",
            "add `id` to the statement",
        ),
        ("log.line", "select * from log", "`log` has no primary key"),
        (
            "customers.id customers.name",
            "select id, name from customers union all select id, code from codes",
            "`union`",
        ),
        (
            "customers.id customers.name",
            "select a.id, b.name from customers a join customers b on a.id = b.id + 1",
            "uses `customers` more than once",
        ),
        (
            "customers.id customers.name",
            "with x as (select * from customers) select a.id, b.name from x a, x b",
            "uses `customers` more than once",
        ),
        (
            "customers.id customers.name",
            "with x as (select * from customers), y as (select * from x) \
             select a.id, b.name from x a, y b",
            "uses `customers` more than once",
        ),
        ("one", "select 1 as one", "straight from a table"),
        (
            "max",
            "select max(id) as max from customers",
            "straight from a table",
        ),
        ("customers.id", "select id from from", "doesn't understand"),
        (
            "customers.id",
            "explain select id from customers",
            "doesn't understand",
        ),
        (
            "measures.weight",
            "select weight from measures",
            "can look the same",
        ),
        (
            "items.place items.amount",
            "select place, amount from items",
            "add `order_id`",
        ),
        (
            "codes.alias codes.note",
            "select alias, note from codes",
            "add `code`",
        ),
        (
            "customers.name",
            "select distinct name from customers",
            "can stand for several rows",
        ),
        (
            "customers.name",
            "select name from customers group by name",
            "can stand for several rows",
        ),
    ] {
        for kind in [Postgres, Mysql, Sqlite, Oracle] {
            let origin = origin_of(kind, list, statement);
            let problem = origin.problem.unwrap_or_default().to_lowercase();
            assert!(
                origin.table.is_none() && problem.contains(&reason.to_lowercase()),
                "{kind}: {statement}: {problem}"
            );
        }
    }
    let view = origin_of(Postgres, "cheap.id", "select * from cheap");
    assert!(view.problem.unwrap().contains("`cheap` is a view"));
    // SQLite names the table behind the view.
    let view = origin_of(Sqlite, "orders.id", "select * from cheap");
    assert!(view.problem.unwrap().contains("`cheap` is a view"));
    // MariaDB names the common table expression, which can have the name of another table.
    let statement = "with orders as (select * from customers) select id from orders";
    let hidden = origin_of(Mysql, "orders.id", statement);
    assert!(hidden.table.is_none(), "{hidden:?}");
    // Both name aliases inside of a subquery, here one that is also the name of another table.
    let statement = "select id, name from (select orders.id, orders.name from orders a \
                     join customers orders on true) x";
    let columns = shown(Mysql, "orders.id customers.name");
    let hidden = origin(&columns, statement, &shop(Mysql), true, |_| true);
    assert_ne!(
        hidden.table.map(|table| table.relation).as_deref(),
        Some("orders")
    );
    // MariaDB names the subquery itself, so the statement tells the table.
    for (list, statement) in [
        (
            "x.id x.name x.email x.weight",
            "select * from (select * from customers) x order by 2",
        ),
        (
            "x.id x.name x.email x.weight",
            "with x as (select * from customers) select * from x",
        ),
        (
            "i=x.i x.name",
            "select * from (select id as i, name from customers) x",
        ),
    ] {
        let found = origin_of(Mysql, list, statement);
        assert_eq!(found.table.unwrap().relation, "customers", "{statement}");
    }
    let computed = "select * from (select id, upper(name) as name from customers) x";
    let found = origin_of(Mysql, "x.id name", computed);
    assert!(found.columns[1].problem.is_some());
    // SQLite names a column for a subquery.
    let statement = "select id, (select name from customers limit 1) as name from customers";
    let one = origin_of(Sqlite, "customers.id customers.name", statement);
    assert!(one.columns[0].problem.is_none());
    assert!(
        one.columns[1]
            .problem
            .as_ref()
            .unwrap()
            .contains("computes")
    );
}

#[test]
fn a_query_that_uses_itself_or_too_many_others_ends() {
    let mut chain = "with a0 as (select 1 as id)".to_owned();
    for number in 1..60 {
        let before = number - 1;
        chain.push_str(&format!(
            ", a{number} as (select x.id from a{before} x, a{before} y)"
        ));
    }
    chain.push_str(" select id from a59");
    let itself = "with recursive x as (select id from x) select id from x";
    for statement in [chain.as_str(), itself] {
        for kind in [Postgres, Mysql, Sqlite, Oracle] {
            let origin = origin_of(kind, "customers.id", statement);
            assert!(origin.table.is_none(), "{statement}");
        }
    }
}

#[test]
fn of_joined_tables_the_one_whose_rows_come_once_can_be_changed() {
    let statement =
        "select c.name, c.id as customer, o.id, o.price from customers c join orders o on true";
    let list = "customers.name customer=customers.id orders.id orders.price";
    for kind in [Postgres, Mysql, Sqlite, Oracle] {
        let index = shop(kind);
        let columns = shown(kind, list);
        let origin = origin(&columns, statement, &index, true, |key| key == [2]);
        assert_eq!(origin.table.unwrap().relation.to_lowercase(), "orders");
        assert_eq!(origin.key, [2]);
        assert!(origin.fixed_rows.unwrap().contains("several tables"));
        let problem = |at: usize| origin.columns[at].problem.clone();
        assert!(problem(0).unwrap().contains("only values of"));
        assert_eq!(problem(3), None);
    }
    // The key of the other one isn't there.
    let list = "customers.name orders.id";
    let statement = "select c.name, o.id from customers c join orders o on true";
    let origin = origin_of(Postgres, list, statement);
    assert_eq!(origin.table.unwrap().relation, "orders");
}

#[test]
fn oracle_needs_the_schema_when_the_session_can_have_another_one() {
    let index = shop(Oracle);
    let columns = shown(Oracle, "customers.id");
    let found = |statement: &str| origin(&columns, statement, &index, false, |_| true).table;
    assert!(found("select id from customers").is_none());
    assert!(found("select id from shop.customers").is_some());
    let by_name = "with x as (select id from shop.customers) select id from x";
    assert!(found(by_name).is_some());
    // The names that come back have to be those that were expected.
    let columns = shown(Oracle, "customers.name");
    let origin = origin(&columns, "select id from customers", &index, true, |_| true);
    assert!(origin.table.is_none());
}

fn row(values: &[Option<&str>]) -> Row {
    let cell = |value: &Option<&str>| value.map_or(Cell::Null, |text| Cell::text(text, 1000));
    values.iter().map(cell).collect()
}

fn update(row: usize, values: &[(usize, Option<&str>)]) -> RowChange {
    let values = new_values(values);
    RowChange::Update { row, values }
}

fn insert(values: &[(usize, Option<&str>)]) -> RowChange {
    let values = new_values(values);
    RowChange::Insert { values }
}

fn new_values(values: &[(usize, Option<&str>)]) -> Vec<NewValue> {
    let new = |(column, value): &(usize, Option<&str>)| NewValue {
        column: *column,
        value: value.map(str::to_owned),
    };
    values.iter().map(new).collect()
}

const ALL: &str = "customers.id customers.name customers.email customers.weight";

fn plan_of(kind: DatabaseKind, rows: &[Row], changes: &[RowChange]) -> Result<Plan, String> {
    let index = shop(kind);
    let origin = origin(
        &shown(kind, ALL),
        "select * from customers",
        &index,
        true,
        |_| true,
    );
    plan(&index, &origin, changes, true, |at| rows.get(at)).map_err(|problems| {
        let texts: Vec<String> = problems
            .iter()
            .map(|problem| format!("{}: {}", problem.change, problem.message))
            .collect();
        texts.join("\n")
    })
}

fn texts(plan: &Plan) -> Vec<&str> {
    plan.steps.iter().map(|step| step.text.as_str()).collect()
}

#[test]
fn each_row_becomes_one_statement_with_only_what_has_changed() {
    let rows = [
        row(&[Some("1"), Some("Ada"), None, Some("0.1")]),
        row(&[Some("2"), Some("it's \\ 'x'"), Some("a"), None]),
        row(&[Some("3"), Some("Eva"), None, None]),
    ];
    let changes = [
        insert(&[(1, Some("Bo"))]),
        update(0, &[(1, Some("Ida")), (2, Some("x")), (3, Some("0.25"))]),
        update(1, &[(0, Some("7")), (1, Some("x"))]),
        RowChange::Delete { row: 2 },
        insert(&[]),
    ];
    // Without the name, which is needed.
    let error = plan_of(Postgres, &rows, &changes).unwrap_err();
    assert_eq!(error, "4: `name` needs a value");
    let changes = &changes[..4];
    let plan = plan_of(Postgres, &rows, changes).unwrap();
    assert_eq!(
        texts(&plan),
        [
            "delete from shop.customers where id = 3",
            "update shop.customers set name = 'Ida', email = 'x', weight = 0.25\nwhere id = 1 and \
             name = 'Ada' and email is null and weight::text = '0.1'",
            "update shop.customers set id = 7, name = 'x' where id = 2 and \
             name = E'it''s \\\\ ''x'''",
            "insert into shop.customers (name) values ('Bo') returning id",
        ]
    );
    assert_eq!(
        plan.notes,
        ["Rows of `orders` that belong to a deleted row go with it"]
    );
    assert_eq!(
        plan.reading(&["id = 1", "id = 2"], true),
        "select id, name, email, weight from shop.customers where (id = 1) or (id = 2) for update"
    );
    let plan = plan_of(Mysql, &rows, changes).unwrap();
    assert_eq!(
        texts(&plan)[1..],
        [
            "update shop.customers set name = 'Ida', email = 'x', weight = 0.25\nwhere id = 1 and \
             name = 'Ada' and email is null and cast(weight as char) = '0.1'",
            "update shop.customers set id = 7, name = 'x' where id = 2 and \
             name = 'it''s \\\\ ''x'''",
            "insert into shop.customers (name) values ('Bo')",
        ]
    );
    let plan = plan_of(Oracle, &rows, changes).unwrap();
    assert_eq!(
        texts(&plan)[1..],
        [
            "update SHOP.CUSTOMERS set NAME = 'Ida', EMAIL = 'x', WEIGHT = 0.25\nwhere ID = 1 and \
             NAME = 'Ada' and EMAIL is null",
            "update SHOP.CUSTOMERS set ID = 7, NAME = 'x' where ID = 2 and \
             NAME = 'it''s \\ ''x'''",
            "insert into SHOP.CUSTOMERS (NAME) values ('Bo')",
        ]
    );
}

#[test]
fn the_places_of_the_values_in_a_statement_are_known() {
    let rows = [row(&[Some("1"), Some("Ä'a"), None, None])];
    let changes = [
        update(0, &[(1, Some("ü")), (2, Some("x"))]),
        insert(&[(1, Some("b"))]),
    ];
    let plan = plan_of(Postgres, &rows, &changes).unwrap();
    let values = |step: usize| -> Vec<(&str, usize, bool)> {
        let step = &plan.steps[step];
        step.spans
            .iter()
            .map(|span| (&step.text[span.start..span.end], span.column, span.is_new))
            .collect()
    };
    assert_eq!(
        values(0),
        [("'ü'", 1, true), ("'x'", 2, true), ("'Ä''a'", 1, false)]
    );
    assert_eq!(values(1), [("'b'", 1, true)]);
}

/// Tables and columns whose names differ only in capitals.
fn capitals(kind: DatabaseKind, exact_names: Option<bool>) -> Index {
    let relation = |name: &str, list: &[&str]| Relation {
        name: name.to_owned(),
        columns: columns(list),
        primary_key: Some(key(&["id"])),
        ..Relation::default()
    };
    let schema = |name: &str, relations| Schema {
        name: name.to_owned(),
        relations,
        ..Schema::default()
    };
    let catalog = Catalog {
        exact_names,
        default_schemas: vec!["shop".to_owned()],
        schemas: vec![
            schema("Shop", vec![relation("orders", &["id integer"])]),
            schema(
                "shop",
                vec![
                    relation("Orders", &["id integer", "note text"]),
                    relation("orders", &["id integer", "note text"]),
                    relation("É", &["id integer", "É text", "é text"]),
                    relation("é", &["id integer", "É text", "é text"]),
                    relation("Alone", &["id integer"]),
                ],
            ),
        ],
        ..Catalog::default()
    };
    Index::new(Arc::new(catalog), kind).unwrap()
}

#[test]
fn a_name_with_other_capitals_is_another_table_where_the_server_says_so() {
    let table = |index: &Index, list: &str, statement: &str| {
        let columns = shown(Mysql, list);
        let table = origin(&columns, statement, index, true, |_| true).table;
        table.map(|table| table.relation)
    };
    let index = capitals(Mysql, Some(true));
    for name in ["orders", "Orders"] {
        let list = format!("{name}.id {name}.note");
        let found = table(&index, &list, &format!("select id, note from {name}"));
        assert_eq!(found.as_deref(), Some(name));
        // The other one is another table, and so is an alias.
        let other = if name == "orders" { "Orders" } else { "orders" };
        let joined = format!("select a.id, a.note from {name} a join {other} A on true");
        assert_eq!(table(&index, &list, &joined).as_deref(), Some(name));
        let hidden =
            format!("with {name} as (select 1 as id, 2 as note) select id, note from {other}");
        let list = format!("{other}.id {other}.note");
        assert_eq!(table(&index, &list, &hidden).as_deref(), Some(other));
    }
    assert_eq!(table(&index, "alone.id", "select id from alone"), None);
    // Where the server doesn't mind, or hasn't said, two that fit are one too many.
    for exact_names in [Some(false), None] {
        let index = capitals(Mysql, exact_names);
        assert_eq!(table(&index, "ORDERS.id", "select id from ORDERS"), None);
        let found = table(&index, "alone.id", "select id from alone");
        assert_eq!(found.as_deref(), Some("Alone"));
    }
    let index = capitals(Mysql, None);
    let doubtful = "with ORDERS as (select 1 as id) select id from orders";
    assert_eq!(table(&index, "orders.id", doubtful), None);

    // SQLite tells apart what isn't in ASCII, and PostgreSQL and Oracle everything in quotes.
    for kind in [Sqlite, Postgres] {
        let index = capitals(kind, None);
        for (name, column) in [("É", "é"), ("é", "É"), ("é", "é")] {
            let columns = shown(kind, &format!("{name}.id {name}.{column}"));
            let statement = format!("select id, \"{column}\" from \"{name}\"");
            let origin = origin(&columns, &statement, &index, true, |_| true);
            let table = origin.table.as_ref().map(|table| table.relation.as_str());
            assert_eq!(table, Some(name), "{kind:?} {:?}", origin.problem);
            let changes = [update(0, &[(1, Some("x"))])];
            let rows = [row(&[Some("1"), None])];
            let plan = plan(&index, &origin, &changes, true, |at| rows.get(at)).unwrap();
            let end = format!(
                "shop.\"{name}\" set \"{column}\" = 'x' where id = 1 and \"{column}\" is null"
            );
            assert!(plan.steps[0].text.ends_with(&end), "{}", plan.steps[0].text);
        }
    }
}

#[test]
fn sqlite_deletes_no_row_to_make_room_for_another() {
    let rows = [row(&[Some("1"), Some("Ada"), None, None])];
    let changes = [
        update(0, &[(1, Some("x"))]),
        insert(&[(1, Some("y"))]),
        insert(&[(0, Some("5")), (1, Some("z"))]),
    ];
    let plan = plan_of(Sqlite, &rows, &changes).unwrap();
    let starts = texts(&plan);
    assert!(starts[0].starts_with("update or abort shop.customers set "));
    assert!(
        starts[1..]
            .iter()
            .all(|text| text.starts_with("insert or abort into shop.customers "))
    );
}

#[test]
fn bytes_and_a_text_that_looks_like_them_are_both_looked_for() {
    let catalog = Catalog {
        default_schemas: vec!["main".to_owned()],
        schemas: vec![Schema {
            name: "main".to_owned(),
            relations: vec![Relation {
                name: "b".to_owned(),
                columns: columns(&["id blob", "note text?"]),
                primary_key: Some(key(&["id"])),
                ..Relation::default()
            }],
            ..Schema::default()
        }],
        ..Catalog::default()
    };
    let index = Index::new(Arc::new(catalog), Sqlite).unwrap();
    let mut columns = shown(Sqlite, "b.id b.note");
    for column in &mut columns {
        column.source.as_mut().unwrap().schema = "main".to_owned();
    }
    let origin = origin(&columns, "select * from b", &index, true, |_| true);
    let rows = [row(&[Some("X'0A'"), None])];
    let delete = [RowChange::Delete { row: 0 }];
    let plan = plan(&index, &origin, &delete, true, |at| rows.get(at)).unwrap();
    assert_eq!(
        texts(&plan),
        ["delete from main.b where id = x'0A' and typeof(id) = 'blob'"]
    );
    let before = plan.steps[0].before.as_deref();
    assert_eq!(before, Some("(id = x'0A' or id = 'X''0A''')"));
}

#[test]
fn hidden_digits_are_read_only_from_a_row_that_is_certain() {
    let relation = Relation {
        name: "f".to_owned(),
        columns: columns(&["id varchar(9)", "f float?"]),
        primary_key: Some(key(&["id"])),
        ..Relation::default()
    };
    let catalog = Catalog {
        default_schemas: vec!["shop".to_owned()],
        schemas: vec![Schema {
            name: "shop".to_owned(),
            relations: vec![relation],
            ..Schema::default()
        }],
        ..Catalog::default()
    };
    let index = Index::new(Arc::new(catalog), Mysql).unwrap();
    let columns = shown(Mysql, "f.id f.f");
    let origin = origin(&columns, "select * from f", &index, true, |_| true);
    let read = |id| querent_sql::rounded(&index, &origin, &row(&[Some(id), Some("0.1")])).unwrap();
    let sql = "select f, f + 0e0 from shop.f where id = 'a'";
    assert_eq!(read("a").sql.as_deref(), Some(sql));
    // This letter stands for anything that is no text.
    assert_eq!(read("\u{fffd}").sql, None);
    assert_eq!(read("\u{fffd}").columns, [1]);
}

#[test]
fn rows_that_move_up_run_in_the_order_that_works() {
    let person = |id| row(&[Some(id), Some("x"), None, None]);
    let rows = [person("1"), person("2"), person("3"), person("4")];
    let order = |moves: &[(usize, &str)]| {
        let changes: Vec<RowChange> = moves
            .iter()
            .map(|(row, id)| update(*row, &[(0, Some(id))]))
            .collect();
        plan_of(Mysql, &rows, &changes).map(|plan| {
            let rows = plan.steps.iter().filter_map(|step| step.row);
            rows.collect::<Vec<_>>()
        })
    };
    assert_eq!(order(&[(0, "2"), (1, "3.0"), (2, "9")]).unwrap(), [2, 1, 0]);
    assert_eq!(order(&[(0, "0"), (1, "1"), (2, "2")]).unwrap(), [0, 1, 2]);
    assert_eq!(order(&[(0, "7"), (1, "8")]).unwrap(), [0, 1]);
    // Only those that trade are in the way.
    let error = order(&[(0, "2"), (1, "1"), (2, "8")]).unwrap_err();
    assert_eq!(error.lines().count(), 2, "{error}");
    assert!(error.contains("trade a value"), "{error}");
}

#[test]
fn known_mistakes_are_refused_before_the_database_sees_them() {
    let rows = [row(&[Some("1"), Some("Ada"), None, None])];
    let long = "a text that is too long";
    for kind in [Postgres, Mysql, Oracle] {
        for (column, value, reason) in [
            (1, None, "can't be null"),
            (
                1,
                Some(long),
                "it has 23 characters, and there is room for 20",
            ),
            (0, Some("abc"), "`abc` is no number"),
            (3, Some("1,5"), "is no number"),
        ] {
            let error = plan_of(kind, &rows, &[update(0, &[(column, value)])]).unwrap_err();
            assert!(error.contains(reason), "{kind}: {error}");
        }
        for (column, value) in [(0, "1e3"), (0, "-7"), (3, "1.5")] {
            let change = [update(0, &[(column, Some(value))])];
            if kind == Mysql || value != "1e3" {
                assert!(plan_of(kind, &rows, &change).is_ok(), "{kind}: {value}");
            }
        }
    }
    let error = plan_of(Postgres, &rows, &[update(0, &[(0, Some("1.5"))])]).unwrap_err();
    assert!(error.contains("no whole number"), "{error}");
    for value in ["NaN", "-infinity", "1_000.5", " 5 "] {
        assert!(plan_of(Postgres, &rows, &[update(0, &[(3, Some(value))])]).is_ok());
    }
    // SQLite takes everything.
    assert!(plan_of(Sqlite, &rows, &[update(0, &[(1, Some(long))])]).is_ok());
}

#[test]
fn rows_can_be_added_without_a_key() {
    for (kind, end) in [
        (Postgres, " returning line"),
        (Sqlite, " returning line"),
        (Mysql, ""),
    ] {
        let index = shop(kind);
        let origin = origin_of(kind, "log.line", "select * from log");
        assert!(origin.table.is_none() && origin.problem.is_some());
        assert_eq!(origin.adds_to.as_ref().unwrap().relation, "log");
        assert_eq!(origin.columns[0].problem, None);
        let made = |changes: &[RowChange]| {
            let rows = [row(&[Some("a")])];
            plan(&index, &origin, changes, true, |at| rows.get(at)).map(|plan| {
                let texts = plan.steps.iter().map(|step| step.text.clone());
                texts.collect::<Vec<_>>()
            })
        };
        let abort = if kind == Sqlite { "or abort " } else { "" };
        let text = format!("insert {abort}into shop.log (line) values ('x'){end}");
        assert_eq!(made(&[insert(&[(0, Some("x"))])]).unwrap(), [text]);
        let error = made(&[insert(&[(0, Some("x"))]), RowChange::Delete { row: 0 }]);
        assert!(error.unwrap_err()[0].message.contains("no primary key"));
    }
    // Only where a row is one of this table.
    for statement in [
        "select distinct line from log",
        "select line from log group by line",
        "select l.line from log l, orders",
    ] {
        let origin = origin_of(Postgres, "log.line", statement);
        assert_eq!(origin.adds_to, None, "{statement}");
    }
}

#[test]
fn a_connection_that_checks_no_foreign_keys_says_so() {
    let index = shop(Sqlite);
    let rows = [row(&[Some("1"), Some("Ada"), None, None])];
    let columns = shown(Sqlite, ALL);
    let origin = origin(&columns, "select * from customers", &index, true, |_| true);
    let notes = |checks_keys| {
        let changes = [RowChange::Delete { row: 0 }];
        plan(&index, &origin, &changes, checks_keys, |at| rows.get(at))
            .unwrap()
            .notes
    };
    assert_eq!(
        notes(true),
        ["Rows of `orders` that belong to a deleted row go with it"]
    );
    assert!(notes(false).len() == 1 && notes(false)[0].contains("doesn't check foreign keys"));
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

    /// Whatever is in a value or a key, it stays a value.
    #[test]
    fn no_value_breaks_out_of_its_quotes(
        key in "['\"\\\\;\n/$E`xü -]{1,12}",
        value in "['\"\\\\;\n/$E`xü -]{1,12}",
        number in 0..4_usize,
    ) {
        let kind = [Postgres, Mysql, Sqlite, Oracle][number];
        let index = shop(kind);
        let columns = shown(kind, "codes.code codes.alias codes.note");
        let origin = origin(&columns, "select * from codes", &index, true, |_| true);
        let rows = [row(&[Some(&key), None, Some(&key)])];
        let changes = [
            update(0, &[(0, Some(&value)), (2, Some(&value))]),
            insert(&[(0, Some(&value)), (2, Some(&key))]),
        ];
        let plan = plan(&index, &origin, &changes, true, |at| rows.get(at)).unwrap();
        for step in &plan.steps {
            let pieces = split(&step.text, Dialect::of(kind));
            let bodies: Vec<&str> = pieces
                .iter()
                .map(|piece| &step.text[piece.body.clone()])
                .filter(|body| !body.is_empty())
                .collect();
            prop_assert_eq!(bodies, [step.text.as_str()]);
            prop_assert_eq!(classify(&step.text, kind), StatementClass::Write);
            prop_assert!(!changes_every_row(&step.text, kind), "{}", step.text);
        }
    }
}

#[test]
fn a_change_that_is_not_certain_is_refused() {
    let cut = Cell::Cut {
        start: "abc".to_owned(),
        length: 9,
    };
    let mut long = row(&[Some("4"), None, Some("x"), None]);
    long[1] = cut.clone();
    let mut long_key = long.clone();
    long_key[0] = cut;
    let rows = [
        row(&[Some("1"), Some("Ada"), None, None]),
        row(&[None, Some("Ada"), None, None]),
        long,
        long_key,
        row(&[Some("1"), Some("Ada"), None, None]),
        row(&[Some("5"), Some("\u{fffd}"), None, None]),
    ];
    for (changes, reason) in [
        (vec![update(1, &[(1, Some("x"))])], "there is no row of"),
        (vec![update(2, &[(1, Some("x"))])], "only the beginning"),
        (vec![update(3, &[(2, Some("x"))])], "too long"),
        (vec![update(9, &[(2, Some("x"))])], "doesn't have this row"),
        (vec![update(5, &[(1, Some("x"))])], "can't be read"),
        (
            vec![update(0, &[(1, Some("x"))]), RowChange::Delete { row: 4 }],
            "more than once",
        ),
        (vec![update(0, &[(1, Some("a\0b"))])], "number 0"),
    ] {
        let error = plan_of(Postgres, &rows, &changes).unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
    // Another value of a row whose other one is cut.
    assert!(plan_of(Postgres, &rows, &[update(2, &[(2, None)])]).is_ok());
    // The same value again is no change.
    let plan = plan_of(Postgres, &rows, &[update(0, &[(1, Some("Ada"))])]).unwrap();
    assert!(plan.steps.is_empty());
    let error = plan_of(Oracle, &rows, &[update(0, &[(0, Some("1,5"))])]).unwrap_err();
    assert!(error.contains("`1,5` is no number"), "{error}");
}

#[test]
fn sqlite_changes_no_row_whose_key_can_look_like_another() {
    for (value, is_sure) in [
        ("5", true),
        ("abc", true),
        ("0.3", false),
        ("1e5", false),
        ("Inf", false),
        ("X'41'", false),
    ] {
        let rows = [row(&[Some(value), Some("Ada"), None, None])];
        let plan = plan_of(Sqlite, &rows, &[RowChange::Delete { row: 0 }]);
        assert_eq!(plan.is_ok(), is_sure, "{value}");
    }
}
