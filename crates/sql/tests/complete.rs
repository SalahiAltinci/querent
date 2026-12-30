//! What is offered at a position. `|` is the cursor.
#![allow(clippy::unwrap_used)]

mod common;

use querent_core::DatabaseKind;
use querent_sql::{Completions, Dialect, Index, ItemKind, complete};

fn at_cursor(marked: &str, dialect: Dialect, index: Option<&Index>) -> Completions {
    let cursor = marked.find('|').unwrap();
    let text = marked.replacen('|', "", 1);
    complete(&text, cursor, dialect, index)
}

/// The first items have to be those of the table, in this order.
#[track_caller]
fn expect(cases: &[(&str, &[&str])], dialect: Dialect, index: &Index) {
    let mut wrong = String::new();
    for (marked, expected) in cases {
        let found = at_cursor(marked, dialect, Some(index));
        let texts = found.items.iter().map(|item| item.insert.as_str());
        let first: Vec<&str> = texts.take(expected.len()).collect();
        if first != *expected {
            wrong += &format!("{marked}\n    expected {expected:?}\n    found    {first:?}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn the_best_comes_first() {
    let shop = common::shop();
    let cases: &[(&str, &[&str])] = &[
        // Tables.
        (
            "select * from |",
            &[
                "customers",
                "products",
                "orders",
                "order_lines",
                "\"Report Data\"",
                "events",
                "customer_totals",
                "archive.orders",
                "archive.batches",
                "public",
                "archive",
            ],
        ),
        (
            "select * from ord|",
            &["orders", "order_lines", "archive.orders"],
        ),
        ("select * from lin|", &["order_lines"]),
        ("select * from archive.|", &["orders", "batches"]),
        ("select * from archive.b|", &["batches"]),
        ("select * from \"|", &["\"customers\""]),
        ("select * from \"Rep|\"", &["\"Report Data\""]),
        (
            "select * from order_lines l join |",
            &["products", "orders", "customers"],
        ),
        (
            "with recent as (select 1) select * from |",
            &["recent", "customers"],
        ),
        ("with recent as (select 1) select * from rec|", &["recent"]),
        ("insert into cust|", &["customers", "customer_totals"]),
        ("update ord|", &["orders", "order_lines", "archive.orders"]),
        (
            "delete from ord| where id = 1",
            &["orders", "order_lines", "archive.orders"],
        ),
        // Columns after a dot, in all stages of a statement.
        (
            "select o.| from orders o",
            &["id", "customer_id", "placed_at", "shipped", "note"],
        ),
        ("select o.cu| from orders o", &["customer_id"]),
        ("select o.id| from orders o", &["id", "customer_id"]),
        ("select orders.| from orders", &["id", "customer_id"]),
        ("select public.orders.| from orders", &["id", "customer_id"]),
        ("select * from orders o where o.|", &["id", "customer_id"]),
        (
            "select * from orders o where o.|\norder by id",
            &["id", "customer_id"],
        ),
        (
            "select * from orders o where o.shipped and o.p|",
            &["placed_at"],
        ),
        (
            "select r.| from \"Report Data\" r",
            &["\"Id\"", "\"order\"", "\"größe\""],
        ),
        (
            "select r.\"| from \"Report Data\" r",
            &["\"Id\"", "\"order\"", "\"größe\""],
        ),
        (
            "select sum(l.|) from order_lines l",
            &["order_id", "product_id", "quantity"],
        ),
        (
            "select sum(l.| from order_lines l",
            &["order_id", "product_id", "quantity"],
        ),
        ("select case when o.| from orders o", &["id"]),
        (
            "select o.id, | from orders o",
            &["id", "customer_id", "placed_at", "shipped", "note", "o"],
        ),
        // Without one.
        (
            "select | from orders",
            &[
                "id",
                "customer_id",
                "placed_at",
                "shipped",
                "note",
                "orders",
            ],
        ),
        ("select cust| from orders", &["customer_id"]),
        (
            "select * from orders where |",
            &["id", "customer_id", "placed_at", "shipped", "note"],
        ),
        ("select * from orders where sh|", &["shipped"]),
        ("select * from orders order by pl|", &["placed_at"]),
        ("select * from orders where not |", &["id"]),
        ("select * from orders where id = 1 and |", &["id"]),
        ("select * from orders where id in (|)", &["id"]),
        (
            "select | from orders o join customers c on c.id = o.customer_id",
            &[
                "o.id",
                "customer_id",
                "placed_at",
                "shipped",
                "note",
                "c.id",
                "name",
                "email",
            ],
        ),
        (
            "select na| from orders o join customers c on c.id = o.customer_id",
            &["name"],
        ),
        // Subqueries and common table expressions.
        (
            "select x.| from (select id, note as text from orders) x",
            &["id", "text"],
        ),
        (
            "select x.| from (select * from products) x",
            &["id", "name", "price"],
        ),
        (
            "select x.| from (select o.*, 1 as one from orders o) x",
            &["id", "customer_id", "placed_at", "shipped", "note", "one"],
        ),
        ("select x.| from (select id from orders) x (a)", &["a"]),
        (
            "with t as (select id as a, note from orders) select t.| from t",
            &["a", "note"],
        ),
        (
            "with t (n, m) as (select id, note from orders) select | from t",
            &["n", "m", "t"],
        ),
        ("with t as (select | from orders) select 1", &["id"]),
        (
            "select * from customers c where exists (select 1 from orders o where |)",
            &[
                "id",
                "customer_id",
                "placed_at",
                "shipped",
                "note",
                "c.id",
                "name",
            ],
        ),
        (
            "select * from customers c where exists (select 1 from orders o where o.customer_id = c.|)",
            &["id", "name"],
        ),
        (
            "select (select na| from customers c where c.id = o.customer_id) from orders o",
            &["name"],
        ),
        (
            "select total as t from customer_totals order by to|",
            &["total"],
        ),
        (
            "select note as remark from orders order by rem|",
            &["remark"],
        ),
        // Joins.
        (
            "select * from orders o join customers c on |",
            &["c.id = o.customer_id", "o.id"],
        ),
        (
            "select * from orders o join customers c on o|",
            &["o.customer_id = c.id", "o"],
        ),
        (
            "select * from orders o join customers c on c.|",
            &["id = o.customer_id", "id", "name"],
        ),
        (
            "select * from orders join order_lines on |",
            &["order_lines.order_id = orders.id"],
        ),
        (
            "select * from orders o join order_lines l on l.order_id = o.id join products p on |",
            &["p.id = l.product_id"],
        ),
        (
            "select * from customers c join customers r on |",
            &["r.referred_by = c.id"],
        ),
        (
            "SELECT * FROM orders o JOIN archive.orders a ON |",
            &["a.customer_id = o.customer_id"],
        ),
        (
            "select * from orders join archive.orders a using (|)",
            &["id", "customer_id"],
        ),
        // Changes.
        (
            "insert into orders (|",
            &["id", "customer_id", "placed_at", "shipped", "note"],
        ),
        (
            "insert into orders (id, |) values (1)",
            &["customer_id", "placed_at", "shipped", "note"],
        ),
        ("insert into orders (id, no|", &["note"]),
        ("insert into orders (id) |", &["values", "select"]),
        ("update orders set |", &["id", "customer_id"]),
        ("update orders set note = 'x', sh|", &["shipped"]),
        ("update orders set note = no|", &["note"]),
        ("update orders o set note = o.|", &["id"]),
        ("update orders set note = 'x' where |", &["id"]),
        ("delete from orders where |", &["id"]),
        ("delete from orders where id = 1 returning |", &["id"]),
        (
            "insert into customers (id) values (1) on conflict (|",
            &["id", "name"],
        ),
        (
            "insert into customers (id) values (1) on conflict (id) do update set name = excluded.|",
            &["id", "name"],
        ),
        // Functions.
        ("select cou| from orders", &["count"]),
        ("select lab| from orders", &["label"]),
        ("select archive.arch|", &[]),
        ("select no| from customers", &["not"]),
        // Keywords.
        ("|", &["select", "with", "insert into"]),
        ("sel|", &["select"]),
        ("SEL|", &["SELECT"]),
        ("select * |", &["from"]),
        ("select * fr|", &["from"]),
        ("select id |", &["from", "as"]),
        (
            "select * from orders |",
            &["join", "left join", "inner join", "on", "where"],
        ),
        ("select * from orders w|", &["where"]),
        ("SELECT * FROM orders o WH|", &["WHERE"]),
        ("select * from orders where id = 1 |", &["and", "or"]),
        ("select * from orders order by id d|", &["desc"]),
        ("select * from orders group |", &["by"]),
        ("select * from orders left |", &["join", "outer join"]),
        ("select id::|", &["integer", "bigint", "text"]),
        ("create table t (a |", &["integer", "bigint", "text"]),
        (
            "create table t (a int |",
            &["not null", "primary key", "references"],
        ),
        ("create table t (a int references |", &["customers"]),
        ("alter table orders drop column |", &["id", "customer_id"]),
        ("drop table |", &["customers"]),
        ("truncate ord|", &["orders"]),
        // In the body of a function.
        (
            "create function f() returns int as $$ begin select | from orders; end $$",
            &["id", "customer_id"],
        ),
        (
            "create function f() returns int as $$ begin select 1; update |",
            &["customers"],
        ),
        (
            "do $$ begin if true then select | from orders o; end if; end $$",
            &["id"],
        ),
        ("do $$ begin perform o.| from orders o; end $$", &["id"]),
        (
            "do $$ begin for r in select | from orders loop null; end loop; end $$",
            &["id"],
        ),
    ];
    expect(cases, Dialect::Postgres, &shop);
}

#[test]
fn nothing_is_offered_where_nothing_can_be_known() {
    let shop = common::shop();
    for marked in [
        "select 'a|' from orders",
        "select 'a|",
        "-- a|",
        "/* a| */ select 1",
        "select 12|",
        "select id as | from orders",
        "with | as (select 1)",
        "create table |",
        "select \"id\"| from orders",
        "select o.x.| from orders o",
        "select nobody.| from orders",
    ] {
        let found = at_cursor(marked, Dialect::Postgres, Some(&shop));
        assert!(found.items.is_empty(), "{marked}: {:?}", found.items);
    }
}

#[test]
fn an_item_can_be_found_by_what_is_typed() {
    let shop = common::shop();
    for (marked, insert, filter) in [
        ("select CUST| from orders", "customer_id", "CUSTomer_id"),
        ("select * from LINES|", "order_lines", "LINES"),
        ("select * from \"rep|", "\"Report Data\"", "\"report Data"),
        (
            "select i| from orders o join customers c on true",
            "o.id",
            "id",
        ),
    ] {
        let found = at_cursor(marked, Dialect::Postgres, Some(&shop));
        let item = found.items.iter().find(|item| item.insert == insert);
        let item = item.unwrap_or_else(|| panic!("{marked}: {:?}", found.items));
        assert_eq!(item.filter, filter, "{marked}");
    }
}

#[test]
fn only_the_typed_word_is_replaced() {
    let shop = common::shop();
    for (marked, expected) in [
        ("select cust|om from orders", "cust"),
        ("select o.cu| from orders o", "cu"),
        ("select \"cu|\" from orders", "\"cu"),
        ("select | from orders", ""),
    ] {
        let found = at_cursor(marked, Dialect::Postgres, Some(&shop));
        let text = marked.replacen('|', "", 1);
        assert_eq!(&text[found.replace], expected, "{marked}");
    }
}

#[test]
fn a_function_gets_parentheses_only_when_there_are_none() {
    let shop = common::shop();
    let wants = |marked| {
        let found = at_cursor(marked, Dialect::Postgres, Some(&shop));
        let count = found.items.iter().find(|item| item.insert == "count");
        count.unwrap().wants_arguments
    };
    assert!(wants("select coun| from orders"));
    assert!(!wants("select coun|(*) from orders"));
}

#[test]
fn columns_come_with_their_type() {
    let shop = common::shop();
    let found = at_cursor("select | from orders", Dialect::Postgres, Some(&shop));
    let detail = found.items[0].detail.as_deref();
    assert_eq!(detail, Some("integer not null, orders"));
    assert_eq!(found.items[0].kind, ItemKind::Column);
}

#[test]
fn names_look_as_their_database_wants_it() {
    let sql = "create table ORDERS (ID int, \"size\" int); create table \"Mixed\" (ID int);";
    let oracle = common::index(sql, DatabaseKind::Oracle, &["SHOP"]);
    let cases: &[(&str, &[&str])] = &[
        ("select * from |", &["orders", "\"Mixed\"", "shop"]),
        ("SELECT * FROM |", &["ORDERS", "\"Mixed\"", "SHOP"]),
        ("select | from orders", &["id", "\"size\"", "orders"]),
        ("begin update orders set |", &["id", "\"size\""]),
    ];
    expect(cases, Dialect::Oracle, &oracle);
    let sql = "create table Orders (Id int, \"a b\" int); create table `rank` (Id int);";
    let mysql = common::index(sql, DatabaseKind::Mysql, &["shop"]);
    let cases: &[(&str, &[&str])] = &[
        ("select * from |", &["Orders", "`rank`", "shop"]),
        ("select | from orders", &["Id", "`a b`", "orders"]),
        ("select `| from orders", &["`Id`", "`a b`"]),
    ];
    expect(cases, Dialect::Mysql, &mysql);
}

#[test]
fn without_a_catalog_there_is_what_the_statement_says() {
    let first = |marked| {
        let found = at_cursor(marked, Dialect::Postgres, None);
        found.items.first().map(|item| item.insert.clone())
    };
    assert_eq!(first("sel|").as_deref(), Some("select"));
    assert_eq!(
        first("with t as (select 1 as a) select t.| from t").as_deref(),
        Some("a")
    );
    assert_eq!(first("select * from |"), None);
}
