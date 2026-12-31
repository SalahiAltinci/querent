//! What is offered at a position. `|` is the cursor.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;

use querent_core::{DatabaseKind, catalog::Routine};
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
fn the_shorter_of_two_tables_comes_first() {
    let sql = "create table order_items (total int, tax int); create table orders (id int); \
               create table customer_totals (id int); create table customers (id int);";
    let index = common::index(sql, DatabaseKind::Postgres, &["public"]);
    let cases: &[(&str, &[&str])] = &[
        ("select * from ord|", &["orders", "order_items"]),
        ("select * from c|", &["customers", "customer_totals"]),
        ("select * from order_|", &["order_items"]),
        // Without a letter, and for columns, the order is that of the database.
        ("select * from |", &["order_items", "orders"]),
        ("select t| from order_items", &["total", "tax"]),
    ];
    expect(cases, Dialect::Postgres, &index);
}

#[test]
fn nothing_is_chosen_where_a_new_name_can_stand() {
    let shop = common::shop();
    let mut wrong = Vec::new();
    for (marked, chosen) in [
        // Only what exists already fits, or a keyword.
        ("select * from ord|", true),
        ("select * from archive.|", true),
        ("select * from orders o where o.|", true),
        ("select * from orders where sta|", true),
        ("select * from orders order by i|", true),
        ("select na| from customers", true),
        ("sel|", true),
        ("select * from orders o jo|", true),
        ("select * from orders as o wh|", true),
        ("select id number fr|", true),
        ("select count(*) as n fr|", true),
        ("select * from orders where id = 1 an|", true),
        ("update orders set st|", true),
        // The condition is there without a letter.
        ("select * from orders o join customers c on |", true),
        // An alias.
        ("select * from customers c|", false),
        ("select * from orders o|", false),
        ("select * from customers u|", false),
        ("select * from archive.orders o|", false),
        ("select * from orders o join customers c|", false),
        ("select * from (select 1) o|", false),
        ("select name n|", false),
        ("select name n, id i|", false),
        ("select count(*) c|", false),
        ("select 1 o|", false),
        ("update orders o|", false),
        ("delete from orders o|", false),
        // No word has begun.
        ("select * from |", false),
        ("select * from orders |", false),
        ("select * from orders where |", false),
        ("|", false),
    ] {
        let found = at_cursor(marked, Dialect::Postgres, Some(&shop));
        if found.chosen != chosen {
            let items: Vec<_> = found
                .items
                .iter()
                .take(3)
                .map(|item| &item.insert)
                .collect();
            wrong.push(format!("{marked}: {items:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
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
        ("select * from orders where id in (|)", &["select", "id"]),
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
            &["join", "left join", "inner join", "where"],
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
fn a_condition_is_offered_whole_only_where_one_begins() {
    let shop = common::shop();
    let cases: &[(&str, &[&str])] = &[
        // Behind the `=` comes the column that belongs there.
        (
            "select * from orders o join customers c on c.id = |",
            &["o.customer_id", "o.id"],
        ),
        (
            "select * from orders o join customers c on c.id = o.|",
            &["customer_id", "id"],
        ),
        (
            "select * from orders o join customers c on c.id = o.cu|",
            &["customer_id"],
        ),
        (
            "select * from orders o join customers c on c.id = cu|",
            &["o.customer_id"],
        ),
        (
            "select * from orders o join customers c on o.customer_id = |",
            &["c.id", "o.id"],
        ),
        (
            "select * from orders o join customers c on o.customer_id = c.|",
            &["id", "name"],
        ),
        (
            "SELECT * FROM Orders O JOIN Customers C ON C.ID = O.|",
            &["customer_id", "id"],
        ),
        (
            "select * from orders o, customers c where c.id = |",
            &["o.customer_id", "o.id"],
        ),
        (
            "select * from order_lines l, orders o, products p where l.order_id = |",
            &["o.id"],
        ),
        // Here one begins.
        (
            "select * from orders o join customers c on true and |",
            &["c.id = o.customer_id"],
        ),
        (
            "select * from orders o join customers c on (|",
            &["c.id = o.customer_id"],
        ),
        (
            "select * from orders o join customers c on not c.|",
            &["id = o.customer_id"],
        ),
        // Here none does.
        (
            "select * from orders o join customers c on lower(|",
            &["o.id"],
        ),
        (
            "select * from orders o join customers c on c.id > |",
            &["o.id"],
        ),
        (
            "select * from orders o join customers c on o.id between 1 and |",
            &["o.id"],
        ),
        (
            "select * from orders o join customers c on o.id between 1 and 2 and |",
            &["c.id = o.customer_id"],
        ),
    ];
    expect(cases, Dialect::Postgres, &shop);
}

#[test]
fn the_words_that_go_on_with_a_statement_are_offered() {
    let shop = common::shop();
    let cases: &[(&str, &[&str])] = &[
        ("select case | from orders", &["when"]),
        ("select case when shipped | from orders", &["then"]),
        (
            "select case when shipped then 1 | from orders",
            &["when", "else", "end"],
        ),
        (
            "select case when shipped then 1 else 2 | from orders",
            &["end"],
        ),
        (
            "select case when a then case when b then 1 end | from orders",
            &["when", "else", "end"],
        ),
        ("select case when a then 1 end | from orders", &["from"]),
        ("select * from orders where exists (|", &["select"]),
        ("select * from (|", &["customers"]),
        ("select * from (sel|", &["select"]),
        ("update orders |", &["set"]),
        (
            "insert into orders (id) values (1) on conflict (id) do update |",
            &["set"],
        ),
        (
            "select * from orders o join customers c |",
            &["on", "using"],
        ),
        ("select * from orders o cross join customers c |", &["join"]),
        (
            "select * from orders where id is |",
            &["null", "not null", "true", "false", "distinct from"],
        ),
        (
            "select * from orders where id is not |",
            &["null", "true", "false", "distinct from"],
        ),
        ("create |", &["table", "view", "index"]),
        ("create or |", &["replace"]),
        ("create or replace |", &["view", "function"]),
        ("drop |", &["table", "view", "index"]),
        ("alter |", &["table", "view", "index"]),
        (
            "alter table orders |",
            &["add column", "alter column", "drop column"],
        ),
        ("alter table orders add |", &["column", "constraint"]),
        ("drop table orders |", &["cascade", "restrict"]),
        ("select * from generate_s|", &["generate_series"]),
        ("select * from lab|", &["label"]),
        ("select id from orders union |", &["all", "select"]),
        ("select id from orders union all |", &["select", "values"]),
        (
            "select * from orders limit |",
            &["10", "100", "1000", "all"],
        ),
        (
            "select sum(id) over (order by id |",
            &["desc", "asc", "nulls last", "nulls first", "rows", "range"],
        ),
        ("select sum(id) over (partition by id |", &["order by"]),
        ("select sum(id) filter (| from orders", &["where"]),
        (
            "select sum(id) over (order by id rows between |",
            &["unbounded preceding", "current row", "unbounded following"],
        ),
        (
            "select sum(id) over (order by id rows between unbounded preceding and cur|",
            &["current row"],
        ),
        (
            "merge into orders o using customers c on o.customer_id = c.id |",
            &["when matched", "when not matched", "and"],
        ),
        ("select * from orders for |", &["update", "share"]),
        ("select placed_at at | from orders", &["time zone"]),
        ("explain ana|", &["analyze"]),
        (
            "merge into orders o using customers c on true when |",
            &["matched then", "not matched then"],
        ),
        (
            "merge into orders o using customers c on true when matched |",
            &["then", "and"],
        ),
    ];
    expect(cases, Dialect::Postgres, &shop);
    let all = |marked| {
        let found = at_cursor(marked, Dialect::Postgres, Some(&shop));
        let items = found.items.into_iter();
        items.map(|item| item.insert).collect::<Vec<_>>()
    };
    let words = all("select * from orders |");
    assert!(!words.iter().any(|word| word == "on" || word == "using"));
    let words = all("select inter| from orders");
    assert_eq!(words, ["interval"]);
}

#[test]
fn words_that_a_database_lacks_are_not_offered() {
    let schema = "create table orders (id int);";
    for (kind, dialect, marked, lacks) in [
        (DatabaseKind::Mysql, Dialect::Mysql, "create |", "sequence"),
        (
            DatabaseKind::Mysql,
            Dialect::Mysql,
            "drop |",
            "materialized view",
        ),
        (
            DatabaseKind::Sqlite,
            Dialect::Sqlite,
            "create |",
            "function",
        ),
        (
            DatabaseKind::Oracle,
            Dialect::Oracle,
            "select * from orders |",
            "limit",
        ),
        (
            DatabaseKind::Sqlite,
            Dialect::Sqlite,
            "alter table orders |",
            "alter column",
        ),
    ] {
        let index = common::index(schema, kind, &["shop"]);
        let found = at_cursor(marked, dialect, Some(&index));
        assert!(!found.items.is_empty(), "{marked}");
        assert!(
            found.items.iter().all(|item| item.insert != lacks),
            "{marked} offers {lacks}"
        );
    }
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

/// `kit.f`, and next to it a function of the same name outside of the package.
#[test]
fn members_of_a_package_come_behind_its_name() {
    let mut catalog = common::catalog(
        "create table ORDERS (ID int)",
        DatabaseKind::Oracle,
        &["SHOP"],
    );
    for (package, name) in [(Some("KIT"), "PRICE"), (Some("KIT"), "Odd"), (None, "TAX")] {
        catalog.schemas[0].routines.push(Routine {
            name: name.to_owned(),
            package: package.map(str::to_owned),
            ..Routine::default()
        });
    }
    let oracle = Index::new(Arc::new(catalog), DatabaseKind::Oracle).unwrap();
    let cases: &[(&str, &[&str])] = &[
        ("select kit.| from orders", &["price", "\"Odd\""]),
        ("select shop.kit.| from orders", &["price", "\"Odd\""]),
        ("select shop.| from orders", &["tax"]),
        ("select pric| from orders", &["kit.price"]),
        ("select kit| from orders", &["kit.price", "kit.\"Odd\""]),
    ];
    expect(cases, Dialect::Oracle, &oracle);
}
