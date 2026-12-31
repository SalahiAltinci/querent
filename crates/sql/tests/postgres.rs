//! Compares what this crate believes about PostgreSQL with a real server.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/live.rs"]
mod live;

use std::{
    fmt::Write as _,
    fs,
    path::Path,
    process,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use querent_core::{
    DatabaseKind, Session, StatementClass,
    catalog::{Catalog, Relation, RelationColumn, Schema},
};
use querent_sql::{Dialect, Index, check, classify, split};

static NUMBER: AtomicU32 = AtomicU32::new(0);

/// More tables, with the types and functions that only a real catalog describes, and with
/// functions that write.
const MORE: &str = include_str!("live/setup.sql");

/// A database of its own.
struct Database {
    admin: Box<dyn Session>,
    session: Box<dyn Session>,
    name: String,
}

impl Database {
    async fn create(setup: &[&str]) -> Self {
        let mut admin = live::connect("querent").await;
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let name = format!("sql_{}_{}_{number}", process::id(), time.subsec_nanos());
        let create = format!("create database {name} template template0");
        live::rows(&mut *admin, &create).await.unwrap();
        let mut session = live::connect(&name).await;
        for statement in setup.iter().flat_map(|text| pieces(text)) {
            live::rows(&mut *session, &statement).await.unwrap();
        }
        Self {
            admin,
            session,
            name,
        }
    }

    /// Runs one statement in a transaction and undoes it.
    async fn try_out(&mut self, begin: &str, statement: &str) -> Result<(), String> {
        live::rows(&mut *self.session, begin).await.unwrap();
        let result = live::rows(&mut *self.session, statement).await;
        live::rows(&mut *self.session, "rollback").await.unwrap();
        result.map(|_| ()).map_err(|error| error.message)
    }

    async fn drop(mut self) {
        self.session.close().await;
        let drop = format!("drop database {} with (force)", self.name);
        live::rows(&mut *self.admin, &drop).await.unwrap();
        self.admin.close().await;
    }
}

fn pieces(text: &str) -> Vec<String> {
    split(text, Some(Dialect::Postgres))
        .into_iter()
        .filter(|piece| !piece.is_empty())
        .map(|piece| text[piece.body].to_owned())
        .collect()
}

fn statements() -> Vec<String> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/valid/postgres");
    let mut statements = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.ends_with("setup.sql") {
            continue;
        }
        statements.extend(pieces(&fs::read_to_string(path).unwrap()));
    }
    // This client can't receive the data. They were tried with psql.
    statements.retain(|statement| !statement.starts_with("copy "));
    statements
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_statements_without_marks_are_valid() {
    let mut database = Database::create(&[common::SHOP]).await;
    let mut wrong = String::new();
    for statement in statements() {
        if let Err(error) = database.try_out("begin", &statement).await {
            writeln!(wrong, "{statement}\n    {error}").unwrap();
        }
    }
    database.drop().await;
    assert!(wrong.is_empty(), "{wrong}");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn what_counts_as_reading_works_in_a_read_only_transaction() {
    let mut database = Database::create(&[common::SHOP]).await;
    let mut wrong = String::new();
    let mut count = 0;
    for statement in statements() {
        if classify(&statement, DatabaseKind::Postgres) == StatementClass::Read {
            count += 1;
            if let Err(error) = database.try_out("begin read only", &statement).await {
                writeln!(wrong, "{statement}\n    {error}").unwrap();
            }
        }
    }
    database.drop().await;
    assert!(wrong.is_empty(), "{wrong}");
    assert!(count > 100, "only {count} statements count as reading");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn what_writes_never_counts_as_reading() {
    let mut database = Database::create(&[common::SHOP, MORE]).await;
    let mut wrong = String::new();
    for statement in pieces(include_str!("live/writes.sql")) {
        if classify(&statement, DatabaseKind::Postgres) == StatementClass::Read {
            writeln!(wrong, "{statement}\n    counts as reading").unwrap();
        }
        match database.try_out("begin read only", &statement).await {
            Err(error) if error.contains("read-only transaction") => {}
            other => writeln!(wrong, "{statement}\n    doesn't write: {other:?}").unwrap(),
        }
    }
    database.drop().await;
    assert!(wrong.is_empty(), "{wrong}");
}

/// The views of PostgreSQL itself are long queries that certainly work.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_views_of_the_system_get_no_marks() {
    let mut session = live::connect("querent").await;
    let mut schemas: Vec<Schema> = Vec::new();
    let columns = "select n.nspname::text, c.relname::text, a.attname::text
        from pg_class c join pg_namespace n on n.oid = c.relnamespace
        join pg_attribute a on a.attrelid = c.oid and a.attnum > 0
        where n.nspname in ('pg_catalog', 'information_schema') and c.relkind in ('r', 'v')
        order by n.nspname, c.relname, a.attnum";
    for row in live::rows(&mut *session, columns).await.unwrap() {
        let [schema, relation, column] = <[String; 3]>::try_from(row).unwrap();
        if schemas.last().is_none_or(|last| last.name != schema) {
            schemas.push(Schema {
                name: schema,
                ..Schema::default()
            });
        }
        let relations = &mut schemas.last_mut().unwrap().relations;
        if relations.last().is_none_or(|last| last.name != relation) {
            relations.push(Relation {
                name: relation,
                ..Relation::default()
            });
        }
        relations.last_mut().unwrap().columns.push(RelationColumn {
            name: column,
            ..RelationColumn::default()
        });
    }
    let catalog = Catalog {
        default_schemas: vec!["pg_catalog".to_owned(), "information_schema".to_owned()],
        schemas,
        ..Catalog::default()
    };
    let index = Index::new(Arc::new(catalog), DatabaseKind::Postgres).unwrap();
    let views = "select schemaname || '.' || viewname, definition from pg_views
        where schemaname in ('pg_catalog', 'information_schema')";
    let views = live::rows(&mut *session, views).await.unwrap();
    assert!(views.len() > 100);
    let mut wrong = String::new();
    for row in views {
        let [name, definition] = <[String; 2]>::try_from(row).unwrap();
        for mark in check(&definition, Dialect::Postgres, Some(&index)) {
            let text = &definition[mark.at.clone()];
            writeln!(wrong, "{name}: {text}\n    {}", mark.message).unwrap();
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// With the catalog that the driver loads. The functions of this database write, so a statement
/// that calls one can't count as reading.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn statements_with_unusual_tables_are_understood() {
    let mut database = Database::create(&[common::SHOP, MORE]).await;
    let catalog = database.session.catalog().await.unwrap();
    let index = Index::new(Arc::new(catalog), DatabaseKind::Postgres).unwrap();
    let statements = pieces(include_str!("live/statements.sql"));
    assert!(statements.len() > 200);
    let mut wrong = String::new();
    for statement in statements {
        if let Err(error) = database.try_out("begin", &statement).await {
            writeln!(wrong, "{statement}\n    {error}").unwrap();
        }
        for mark in check(&statement, Dialect::Postgres, Some(&index)) {
            writeln!(wrong, "{statement}\n    {mark:?}").unwrap();
        }
        if classify(&statement, DatabaseKind::Postgres) == StatementClass::Read
            && let Err(error) = database.try_out("begin read only", &statement).await
        {
            writeln!(wrong, "{statement}\n    counts as reading: {error}").unwrap();
        }
    }
    database.drop().await;
    assert!(wrong.is_empty(), "{wrong}");
}
