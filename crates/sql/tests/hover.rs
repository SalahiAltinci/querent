//! What is said about the name at the cursor, which is `|`.
#![allow(clippy::unwrap_used)]

mod common;

use querent_core::catalog::ObjectKind;
use querent_sql::{Dialect, Hover, hover};

fn at_cursor(marked: &str) -> Option<Hover> {
    let shop = common::shop();
    let offset = marked.find('|').unwrap();
    hover(
        &marked.replacen('|', "", 1),
        offset,
        Dialect::Postgres,
        &shop,
    )
}

#[test]
fn tables_and_functions_lead_to_their_definition() {
    use ObjectKind::{Relation, Routine};
    for (marked, kind, schema, name) in [
        ("select * from or|ders", Relation, "public", "orders"),
        ("select * from orders|", Relation, "public", "orders"),
        (
            "select * from archive.or|ders",
            Relation,
            "archive",
            "orders",
        ),
        (
            "select * from \"Report |Data\"",
            Relation,
            "public",
            "Report Data",
        ),
        ("select o|.id from orders o", Relation, "public", "orders"),
        (
            "select 1 from orders |o where true",
            Relation,
            "public",
            "orders",
        ),
        ("select |o from orders o", Relation, "public", "orders"),
        (
            "insert into cust|omers values (1)",
            Relation,
            "public",
            "customers",
        ),
        ("select la|bel(o) from orders o", Routine, "public", "label"),
        (
            "do $$ begin update or|ders set id = 1; end $$",
            Relation,
            "public",
            "orders",
        ),
        (
            "do $$ begin select 1; perform la|bel(o) from orders o; end $$",
            Routine,
            "public",
            "label",
        ),
    ] {
        let found = at_cursor(marked).unwrap_or_else(|| panic!("{marked}"));
        let object = found.object.unwrap();
        assert_eq!(
            (object.kind, object.schema.as_str(), object.name.as_str()),
            (kind, schema, name),
            "{marked}"
        );
    }
}

#[test]
fn a_column_is_described_with_its_table() {
    let customer = "customer_id integer not null references customers (id)";
    for (marked, expected) in [
        ("select customer|_id from orders", customer),
        ("select o.customer|_id from orders o", customer),
        (
            "select x.a| from (select customer_id as a from orders) x",
            customer,
        ),
        (
            "with t as (select * from orders) select |customer_id from t",
            customer,
        ),
        ("update orders set |customer_id = 1", customer),
        ("insert into orders (|customer_id) values (1)", customer),
        ("select |id from orders", "id integer not null primary key"),
        (
            "select |order_id from order_lines",
            "order_id integer not null -- part of the primary key references orders (id)",
        ),
    ] {
        let found = at_cursor(marked).unwrap_or_else(|| panic!("{marked}"));
        assert!(found.text.contains(expected), "{marked}: {}", found.text);
        assert_eq!(found.object, None);
    }
}

#[test]
fn unknown_names_get_no_answer() {
    for marked in [
        "|",
        "sel|ect 1",
        "select '|a'",
        "select nope| from orders",
        "select id| from orders, customers",
        "select * from nowh|ere",
        "select cou|nt(*) from orders",
        "-- ord|ers",
        "select 1 as o|ne",
    ] {
        assert_eq!(at_cursor(marked), None, "{marked}");
    }
}
