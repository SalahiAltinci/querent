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
    plan(&index, &origin, changes, |at| rows.get(at)).map_err(|problems| {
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
        update(1, &[(0, Some("7")), (1, None)]),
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
            "update shop.customers set name = 'Ida', email = 'x', weight = 0.25 where id = 1 and \
             name = 'Ada' and email is null and weight::text = '0.1'",
            "update shop.customers set id = 7, name = null where id = 2 and \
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
            "update shop.customers set name = 'Ida', email = 'x', weight = 0.25 where id = 1 and \
             name = 'Ada' and email is null and cast(weight as char) = '0.1'",
            "update shop.customers set id = 7, name = null where id = 2 and \
             name = 'it''s \\\\ ''x'''",
            "insert into shop.customers (name) values ('Bo')",
        ]
    );
    let plan = plan_of(Oracle, &rows, changes).unwrap();
    assert_eq!(
        texts(&plan)[1..],
        [
            "update SHOP.CUSTOMERS set NAME = 'Ida', EMAIL = 'x', WEIGHT = 0.25 where ID = 1 and \
             NAME = 'Ada' and EMAIL is null",
            "update SHOP.CUSTOMERS set ID = 7, NAME = null where ID = 2 and \
             NAME = 'it''s \\ ''x'''",
            "insert into SHOP.CUSTOMERS (NAME) values ('Bo')",
        ]
    );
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
        let plan = plan(&index, &origin, &changes, |at| rows.get(at)).unwrap();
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
