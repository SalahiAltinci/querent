//! Statements that are correct and must never get a mark. The PostgreSQL ones run on a real
//! server, the others are only as right as the manuals of their databases.
#![allow(clippy::unwrap_used)]

mod common;

use std::{fs, path::Path};

use querent_core::DatabaseKind;
use querent_sql::{Dialect, check, split};

/// The setup and the statements of a database, each with the file it comes from.
pub fn statements(kind: DatabaseKind) -> (String, Vec<(String, String)>) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/valid");
    let folder = folder.join(kind.to_string());
    let mut statements = Vec::new();
    let mut files: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        if name == "setup.sql" {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        for piece in split(&text, Dialect::of(kind)) {
            if !piece.is_empty() {
                statements.push((name.clone(), text[piece.body].to_owned()));
            }
        }
    }
    let setup = fs::read_to_string(folder.join("setup.sql")).unwrap();
    (setup, statements)
}

fn get_no_marks(kind: DatabaseKind, search: &str, at_least: usize) {
    let (setup, statements) = statements(kind);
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
