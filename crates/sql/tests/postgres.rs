//! Compares what this crate believes about PostgreSQL with a real server.
#![allow(clippy::unwrap_used)]

mod common;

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
    DatabaseKind, StatementClass,
    catalog::{Catalog, Relation, RelationColumn, Schema},
};
use querent_sql::{Dialect, Index, check, classify, split};
use tokio_postgres::{Client, Config, NoTls};

static NUMBER: AtomicU32 = AtomicU32::new(0);

/// A database of its own, with the tables of `tests/valid/postgres/setup.sql`.
struct Database {
    admin: Client,
    client: Client,
    name: String,
}

impl Database {
    async fn create() -> Self {
        let admin = connect("querent").await;
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let name = format!("sql_{}_{}_{number}", process::id(), time.subsec_nanos());
        let create = format!("create database {name} template template0");
        admin.batch_execute(&create).await.unwrap();
        let client = connect(&name).await;
        client.batch_execute(common::SHOP).await.unwrap();
        Self {
            admin,
            client,
            name,
        }
    }

    /// Runs one statement in a transaction and undoes it.
    async fn try_out(&self, begin: &str, statement: &str) -> Result<(), String> {
        self.client.batch_execute(begin).await.unwrap();
        let result = self.client.batch_execute(statement).await;
        self.client.batch_execute("rollback").await.unwrap();
        result.map_err(|error| match error.as_db_error() {
            Some(error) => error.message().to_owned(),
            None => error.to_string(),
        })
    }

    async fn drop(self) {
        drop(self.client);
        let drop = format!("drop database {} with (force)", self.name);
        self.admin.batch_execute(&drop).await.unwrap();
    }
}

async fn connect(database: &str) -> Client {
    let mut config = Config::new();
    config
        .host("127.0.0.1")
        .port(54329)
        .user("querent")
        .password("querent")
        .dbname(database);
    let (client, connection) = config.connect(NoTls).await.unwrap();
    tokio::spawn(connection);
    client
}

fn statements() -> Vec<String> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/valid/postgres");
    let mut statements = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.ends_with("setup.sql") {
            continue;
        }
        let text = fs::read_to_string(path).unwrap();
        let pieces = split(&text, Some(Dialect::Postgres));
        let bodies = pieces.iter().filter(|piece| !piece.is_empty());
        statements.extend(bodies.map(|piece| text[piece.body.clone()].to_owned()));
    }
    // This client can't receive the data. They were tried with psql.
    statements.retain(|statement| !statement.starts_with("copy "));
    statements
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_statements_without_marks_are_valid() {
    let database = Database::create().await;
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
    let database = Database::create().await;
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

/// The views of PostgreSQL itself are long queries that certainly work.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_views_of_the_system_get_no_marks() {
    let client = connect("querent").await;
    let mut schemas: Vec<Schema> = Vec::new();
    let columns = "select n.nspname::text, c.relname::text, a.attname::text
        from pg_class c join pg_namespace n on n.oid = c.relnamespace
        join pg_attribute a on a.attrelid = c.oid and a.attnum > 0
        where n.nspname in ('pg_catalog', 'information_schema') and c.relkind in ('r', 'v')
        order by n.nspname, c.relname, a.attnum";
    for row in client.query(columns, &[]).await.unwrap() {
        let [schema, relation, column]: [String; 3] = [row.get(0), row.get(1), row.get(2)];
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
    let views = client.query(views, &[]).await.unwrap();
    assert!(views.len() > 100);
    let mut wrong = String::new();
    for row in views {
        let (name, definition): (String, String) = (row.get(0), row.get(1));
        for mark in check(&definition, Dialect::Postgres, Some(&index)) {
            let text = &definition[mark.at.clone()];
            writeln!(wrong, "{name}: {text}\n    {}", mark.message).unwrap();
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
