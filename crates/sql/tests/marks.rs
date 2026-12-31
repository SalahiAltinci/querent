//! Which mistakes get a mark. The part between `[` and `]` is what has to be marked.
#![allow(clippy::unwrap_used)]

mod common;

use querent_core::DatabaseKind;
use querent_sql::{Dialect, Index, check, touched};

/// Checks a statement in which brackets show the mark that has to appear, and nothing else.
#[track_caller]
fn expect(marked: &str, message: &str, dialect: Dialect, index: &Index) {
    let start = marked.find('⟦').unwrap();
    let end = marked.find('⟧').unwrap() - '⟦'.len_utf8();
    let statement = marked.replace(['⟦', '⟧'], "");
    let marks = check(&statement, dialect, Some(index));
    assert_eq!(marks.len(), 1, "{statement}: {marks:#?}");
    assert_eq!(marks[0].message, message, "{statement}");
    assert_eq!(marks[0].at, start..end, "{statement}: {marks:?}");
}

#[test]
fn a_mistake_gets_a_mark_with_a_hint() {
    let shop = common::shop();
    for (statement, message) in [
        // Tables.
        (
            "select * from ⟦ordrs⟧",
            "There is no table or view `ordrs`. Did you mean `orders`?",
        ),
        (
            "select 1 from orders join ⟦nothing_like_it⟧ on true",
            "There is no table or view `nothing_like_it`",
        ),
        (
            "select * from ⟦archive.orderz⟧",
            "There is no table or view `archive.orderz`. Did you mean `orders`?",
        ),
        (
            "select * from ⟦\"Orders\"⟧",
            "There is no table or view `Orders`. There is orders, written like this",
        ),
        (
            "insert into ⟦costumers⟧ values (1)",
            "There is no table or view `costumers`. Did you mean `customers`?",
        ),
        (
            "update ⟦costumers⟧ set name = 'x'",
            "There is no table or view `costumers`. Did you mean `customers`?",
        ),
        (
            "delete from ⟦costumers⟧",
            "There is no table or view `costumers`. Did you mean `customers`?",
        ),
        // Columns.
        (
            "select o.⟦costumer_id⟧ from orders o",
            "`o` has no column `costumer_id`. Did you mean `customer_id`?",
        ),
        (
            "select ⟦emial⟧ from customers",
            "There is no column `emial`. Did you mean `email`?",
        ),
        (
            "select ⟦title⟧ from customers",
            "There is no column `title`",
        ),
        (
            "select * from orders where ⟦place_at⟧ > now()",
            "There is no column `place_at`. Did you mean `placed_at`?",
        ),
        (
            "select max(orders.⟦total⟧) from orders",
            "`orders` has no column `total`",
        ),
        (
            "select ⟦c⟧.name from customers",
            "No table here is called `c`",
        ),
        (
            "select ⟦customer⟧.name from customers",
            "No table here is called `customer`. Did you mean `customers`?",
        ),
        (
            "select * from orders o join customers c on c.⟦customer_id⟧ = o.customer_id",
            "`c` has no column `customer_id`",
        ),
        (
            "select x.⟦b⟧ from (select id as a from orders) x",
            "`x` has no column `b`",
        ),
        (
            "with t as (select id, note n from orders) select t.⟦note⟧ from t",
            "`t` has no column `note`",
        ),
        (
            "with t (a, b) as (select id, note from orders) select ⟦id⟧ from t",
            "There is no column `id`",
        ),
        (
            "select (select ⟦nam⟧ from customers c where c.id = o.customer_id) from orders o",
            "There is no column `nam`. Did you mean `name`?",
        ),
        (
            "insert into orders (id, ⟦custmer_id⟧) values (1, 2)",
            "`orders` has no column `custmer_id`. Did you mean `customer_id`?",
        ),
        (
            "update orders set ⟦shiped⟧ = true",
            "`orders` has no column `shiped`. Did you mean `shipped`?",
        ),
        (
            "update orders o set shipped = true where o.⟦order_id⟧ = 1",
            "`o` has no column `order_id`",
        ),
        (
            "select name from customers order by ⟦craeted_at⟧",
            "There is no column `craeted_at`. Did you mean `created_at`?",
        ),
        (
            "select count(*) from orders group by ⟦costumer_id⟧",
            "There is no column `costumer_id`. Did you mean `customer_id`?",
        ),
        ("select ⟦foo⟧", "There is no column `foo`"),
        (
            "insert into customers (id, name) values (1, ⟦ada⟧)",
            "There is no column `ada`",
        ),
        (
            "create view v as select ⟦nope⟧ from orders",
            "There is no column `nope`. Did you mean `note`?",
        ),
        (
            "explain select ⟦nope⟧ from orders",
            "There is no column `nope`. Did you mean `note`?",
        ),
        ("select ⟦\"Id\"⟧ from orders", "There is no column `Id`"),
        // Several tables.
        (
            "select ⟦id⟧ from orders o join customers c on c.id = o.customer_id",
            "`id` can come from `o` and `c`",
        ),
        (
            "select 1 from orders, customers where ⟦id⟧ = 1",
            "`id` can come from `orders` and `customers`",
        ),
        (
            "insert into orders (id, customer_id) values (1, 1) on conflict (id) do update set note = ⟦note⟧ || 'x'",
            "`note` can come from `orders` and `excluded`",
        ),
        // The names of outputs count only alone and in `order by`.
        (
            "select o.id from orders o, customers c order by ⟦id⟧ + 1",
            "`id` can come from `o` and `c`",
        ),
        (
            "select o.id as id from orders o, customers c group by ⟦id⟧",
            "`id` can come from `o` and `c`",
        ),
        (
            "select o.id, c.id from orders o, customers c order by ⟦id⟧",
            "`id` can come from `o` and `c`",
        ),
        (
            "select o.id, rank() over (order by ⟦id⟧) from orders o, customers c",
            "`id` can come from `o` and `c`",
        ),
        (
            "select o.id from orders o, customers c group by o.id having ⟦id⟧ > 1",
            "`id` can come from `o` and `c`",
        ),
        // A row without a partner has the columns of one table.
        (
            "merge into orders t using customers s on t.id = s.id \
             when matched and ⟦id⟧ > 1 then delete",
            "`id` can come from `t` and `s`",
        ),
        (
            "merge into orders t using customers s on t.id = s.id \
             when not matched then insert (id, note) values (id, ⟦note⟧)",
            "There is no column `note`",
        ),
        (
            "select ⟦u&\"n\\006fpe\"⟧ from orders",
            "There is no column `nope`. Did you mean `note`?",
        ),
        // Grammar.
        (
            "select * ⟦form⟧ orders",
            "`form` doesn't fit here. Did you mean `from`?",
        ),
        (
            "select * from orders ⟦whre⟧ id = 1",
            "`whre` doesn't fit here. Did you mean `where`?",
        ),
        (
            "select * from orders o ⟦jion⟧ customers c on true",
            "`jion` doesn't fit here. Did you mean `join`?",
        ),
        (
            "⟦selct⟧ * from orders",
            "`selct` begins no statement. Did you mean `select`?",
        ),
        (
            "select id, ⟦from⟧ orders",
            "An expression is missing before `from`",
        ),
        (
            "select * from ⟦where⟧ id = 1",
            "The name of a table is missing before `where`",
        ),
        ("select * from orders ⟦where⟧", "An expression is missing"),
        (
            "select * from orders where id = 1 ⟦and⟧",
            "An expression is missing",
        ),
        (
            "select * from orders where id = ⟦order⟧ by id",
            "An expression is missing before `order`",
        ),
        (
            "select * from orders order ⟦id⟧",
            "`by` is missing before `id`",
        ),
        (
            "select * from orders where id = 1 ⟦foo⟧",
            "`foo` doesn't fit here",
        ),
        ("select id a ⟦b⟧ from orders", "`b` doesn't fit here"),
        (
            "insert into orders (id, ⟦)⟧ values (1)",
            "The name of a column is missing before `)`",
        ),
        (
            "select * from orders\n\n⟦select⟧ * from customers",
            "`select` begins another statement. Is there a `;` missing?",
        ),
        (
            "select case when shipped then 1 ⟦from⟧ orders",
            "The `end` of a `case` is missing before `from`",
        ),
    ] {
        expect(statement, message, Dialect::Postgres, &shop);
    }
}

#[test]
fn what_has_no_end_gets_a_mark_at_its_beginning() {
    let shop = common::shop();
    for (statement, message) in [
        ("select ⟦'abc from orders⟧\nwhere x", "This text has no end"),
        ("select ⟦\"abc from orders⟧", "This name has no end"),
        ("select 1 ⟦/* x⟧\n\ny", "This comment has no end"),
        ("do ⟦$$ begin⟧\nend $", "This text has no end"),
        (
            "select count⟦(⟧* from orders",
            "There is no `)` for this `(`",
        ),
        ("select 1⟦)⟧ from orders", "There is no `(` for this `)`"),
    ] {
        expect(statement, message, Dialect::Postgres, &shop);
    }
}

#[test]
fn nothing_is_marked_that_could_be_right() {
    let shop = common::shop();
    for statement in [
        "",
        "-- just a comment",
        // Objects that the catalog may not list.
        "select * from pg_class",
        "select * from information_schema.tables where table_name = 'x'",
        "select relname from pg_catalog.pg_class",
        "select anything from unknown_schema.t",
        "select last_value from ticket_seq",
        // In another schema, which the session may look in.
        "select * from batches",
        "select archived_on from orders",
        "select o.archived_on from orders o",
        // What isn't known of a source makes it possible that it has the column.
        "select a from orders, generate_series(1, 2) as g",
        "select foo from orders join lateral my_function(id) f on true",
        "select x.foo from my_function(1) x",
        "select r.foo from (select * from pg_class) r",
        // Computed fields, whole rows, hidden columns.
        "select o.label, o.count, o from orders o group by o.id",
        "select ctid, xmin, o.tableoid from orders o",
        // Unusual grammar.
        "select * from orders match_recognize (whatever)",
        "select foo frobnicate(bar) from orders",
        "whatever this is",
        "grant select on orders to someone",
        "\\d orders",
        "select foo from orders \\gx",
        "do $$ begin perform nope from nowhere; end $$",
        "create function f(a int) returns int begin atomic select a; end",
        "select * from :table where a = :b",
        // The word belongs to the escapes of the name.
        "select u&\"n!0061me\" uescape '!' from customers",
        // Still being written.
        "select ",
        "insert into orders",
        "insert into orders (id)",
        "update orders",
        "with a as (select 1)",
    ] {
        let marks = check(statement, Dialect::Postgres, Some(&shop));
        assert!(marks.is_empty(), "{statement}: {marks:#?}");
    }
}

#[test]
fn each_database_looks_for_the_names_of_outputs_in_its_own_way() {
    use DatabaseKind::{Mysql, Oracle, Postgres, Sqlite};
    let sql = "create table a (id int, x int); create table b (id int, y int);";
    for (statement, unmarked) in [
        // What SQLite says was tried with version 3.54, PostgreSQL's part with version 18.
        (
            "select a.id from a, b order by id",
            vec![Postgres, Oracle, Mysql],
        ),
        (
            "select a.* from a, b order by id",
            vec![Postgres, Oracle, Mysql, Sqlite],
        ),
        (
            "select a.id as id from a, b order by id",
            vec![Postgres, Oracle, Mysql, Sqlite],
        ),
        (
            "select a.id from a, b order by (id)",
            vec![Postgres, Oracle, Mysql],
        ),
        ("select * from a, b order by id", vec![Sqlite]),
        (
            "select a.id as id from a, b order by id + 1",
            vec![Oracle, Mysql],
        ),
        (
            "select a.id from a, b group by a.id having id > 1",
            vec![Mysql],
        ),
    ] {
        for kind in [Postgres, Oracle, Mysql, Sqlite] {
            let sql = match kind {
                Oracle => sql
                    .replace("a (id int, x", "A (ID int, X")
                    .replace("b (id int, y", "B (ID int, Y"),
                _ => sql.to_owned(),
            };
            let index = common::index(&sql, kind, &["main"]);
            let marks = check(statement, Dialect::of(kind).unwrap(), Some(&index));
            assert_eq!(
                marks.is_empty(),
                unmarked.contains(&kind),
                "{kind}: {statement}: {marks:#?}"
            );
        }
    }
}

#[test]
fn without_a_catalog_only_the_grammar_counts() {
    let mistake = "select * form orders";
    assert_eq!(check(mistake, Dialect::Postgres, None).len(), 1);
    let unknown = "select nope from nowhere";
    assert_eq!(check(unknown, Dialect::Postgres, None), []);
}

#[test]
fn names_are_compared_as_the_database_does_it() {
    let sql = "create table \"Orders\" (id int, \"Total\" int); create table items (id int);";
    let marks = |statement, kind| {
        let index = common::index(sql, kind, &["main"]);
        check(statement, Dialect::of(kind).unwrap(), Some(&index)).len()
    };
    use DatabaseKind::{Mysql, Oracle, Postgres, Sqlite};
    for (statement, kind, expected) in [
        ("select \"Total\" from \"Orders\"", Postgres, 0),
        ("select TOTAL from ORDERS", Postgres, 1),
        ("select ID from ITEMS", Postgres, 0),
        ("select \"ID\" from items", Postgres, 1),
        ("select total from orders", Mysql, 0),
        ("select `TOTAL` from `ORDERS`", Mysql, 0),
        ("select totals from orders", Mysql, 1),
        ("select total from orders", Sqlite, 0),
        // SQLite takes the first for a text.
        ("select \"totals\" from orders", Sqlite, 0),
        ("select totals from orders", Sqlite, 1),
        // It could be a synonym, or a function.
        ("select totals from anything", Oracle, 0),
    ] {
        assert_eq!(marks(statement, kind), expected, "{kind}: {statement}");
    }
    let oracle = common::index(
        "create table ORDERS (ID int, TOTAL int);",
        Oracle,
        &["SHOP"],
    );
    for (statement, expected) in [
        ("select id from orders", 0),
        ("select o.totl from orders o", 1),
        ("select totl from orders o", 0),
        ("select s.nextval, pkg.f from orders", 0),
    ] {
        let found = check(statement, Dialect::Oracle, Some(&oracle)).len();
        assert_eq!(found, expected, "{statement}");
    }
}

#[test]
fn statements_tell_which_tables_they_change() {
    for (statement, expected) in [
        ("create table a (b int references c)", vec!["a"]),
        (
            "create temp table if not exists \"A b\" (b int)",
            vec!["a b"],
        ),
        ("create or replace view s.a as select * from b", vec!["a"]),
        ("alter table only s.a add column b int", vec!["a"]),
        ("alter table a rename to b", vec!["a", "b"]),
        ("drop table if exists a", vec!["a"]),
        ("select * into temp a from b", vec!["a"]),
        ("select * from a", vec![]),
        ("insert into a select * from b", vec![]),
        ("update a set b = 1", vec![]),
    ] {
        assert_eq!(
            touched(statement, Dialect::Postgres),
            expected,
            "{statement}"
        );
    }
}
