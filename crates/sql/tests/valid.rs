//! Statements that are correct and must never get a mark. `postgres.rs` and `servers.rs` ask the
//! real databases whether they are.
#![allow(clippy::unwrap_used)]

mod common;

use querent_core::DatabaseKind;
use querent_sql::{Dialect, check};

fn get_no_marks(kind: DatabaseKind, search: &str, at_least: usize) {
    let (setup, statements) = common::statements(kind);
    assert!(statements.len() >= at_least, "only {}", statements.len());
    let index = common::index(&setup, kind, &[search]);
    let mut wrong = String::new();
    for (file, statement) in &statements {
        for index in [Some(&index), None] {
            for mark in check(statement, Dialect::of(kind).unwrap(), index) {
                wrong += &format!("{file}: {statement}\n    {mark:?}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn valid_postgres_statements_get_no_marks() {
    get_no_marks(DatabaseKind::Postgres, "public", 150);
}

#[test]
fn valid_oracle_statements_get_no_marks() {
    get_no_marks(DatabaseKind::Oracle, "SHOP", 50);
}

#[test]
fn valid_mysql_statements_get_no_marks() {
    get_no_marks(DatabaseKind::Mysql, "shop", 50);
}

#[test]
fn valid_sqlite_statements_get_no_marks() {
    get_no_marks(DatabaseKind::Sqlite, "main", 50);
}
