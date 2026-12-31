//! What an agent can't do, tried against files of the test.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use common::{File, connect, refusal, run, value};
use querent_core::{ErrorKind, Purpose, TransactionState};

const SETUP: &str = "pragma journal_mode = delete; \
    create table t(a integer primary key, b text); \
    insert into t values (1, 'one'), (2, 'two'); \
    create virtual table words using fts5(body); insert into words values ('hello'); \
    create virtual table old using fts3(body); insert into old values ('hello'); \
    create virtual table boxes using rtree(id, x0, x1); insert into boxes values (1, 0, 1); \
    create view v as select * from t";

#[tokio::test]
async fn an_agent_reads_everything() {
    let file = File::new(SETUP);
    let mut session = file.agent().await;
    for (statement, expected) in [
        ("select count(*) from v", "2"),
        ("select body from words where words match 'hello'", "hello"),
        ("select body from old where old match 'hello'", "hello"),
        ("select id from boxes where x0 >= 0", "1"),
        ("with a as (select 1 x) select x from a", "1"),
        ("select name from pragma_table_info('t')", "a"),
        ("pragma user_version", "0"),
        ("select json_extract('{\"a\":2}', '$.a')", "2"),
    ] {
        assert_eq!(
            value(&mut *session, statement).await,
            expected,
            "{statement}"
        );
    }
    run(&mut *session, "pragma table_info(t)").await;
    run(&mut *session, "explain query plan select * from t").await;
    assert_eq!(session.transaction(), TransactionState::Idle);
}

#[tokio::test]
async fn whatever_is_not_reading_is_refused_and_leaves_no_trace() {
    let file = File::new(SETUP);
    let mut session = file.agent().await;
    let folder = file.folder.path().display().to_string();
    let before = file.bytes();
    let statements = [
        "insert into t values (3, 'three')",
        "update t set b = 'x'",
        "delete from t",
        "replace into t values (1, 'x')",
        "drop table t",
        "create table u(a)",
        "create temp table u(a)",
        "create temp view u as select 1",
        "create temp trigger u after insert on t begin select 1; end",
        "create virtual table temp.u using fts5(a)",
        "alter table t add c",
        "create index i on t(b)",
        "reindex",
        "analyze",
        "vacuum",
        "vacuum into 'FOLDER/copy.db'",
        "attach 'FOLDER/other.db' as other",
        "attach ':memory:' as other",
        "attach '' as other",
        "detach main",
        "pragma user_version = 3",
        "pragma user_version(3)",
        "pragma journal_mode = wal",
        "pragma query_only = 0",
        "pragma writable_schema = 1",
        "pragma trusted_schema = 1",
        "pragma hard_heap_limit = 0",
        "pragma temp_store_directory = 'FOLDER'",
        "pragma wal_checkpoint",
        "pragma optimize",
        "pragma incremental_vacuum",
        "pragma shrink_memory",
        "explain pragma user_version = 3",
        "select * from pragma_optimize",
        "begin",
        "commit",
        "rollback",
        "savepoint a",
        "release a",
        "select load_extension('x')",
        "select fts3_tokenizer('a', x'0000000000000000')",
        "select optimize(old) from old",
        "insert into words(words) values ('optimize')",
        "insert into words(words, rank) values ('pgsz', 64)",
    ];
    for statement in statements {
        let statement = statement.replace("FOLDER", &folder);
        let error = refusal(&mut *session, &statement).await;
        assert!(
            matches!(error.kind, ErrorKind::ReadOnly | ErrorKind::Statement),
            "{statement}: {error:?}"
        );
        assert_eq!(session.transaction(), TransactionState::Idle, "{statement}");
    }
    let error = refusal(&mut *session, "delete from t").await;
    assert_eq!(error.kind, ErrorKind::ReadOnly);
    assert!(error.message.contains("agents may only read"), "{error:?}");
    let error = refusal(&mut *session, "select 1; delete from t").await;
    assert_eq!(error.kind, ErrorKind::SeveralStatements);
    // Still works, and nothing has changed anywhere.
    assert_eq!(value(&mut *session, "select count(*) from t").await, "2");
    assert_eq!(file.bytes(), before);
    let files: Vec<_> = std::fs::read_dir(file.folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["test.db"], "{files:?}");
}

#[tokio::test]
async fn attached_databases_are_read_only_for_agents_too() {
    let file = File::new("create table t(a)");
    let archive = File::new("create table old(a); insert into old values (7)");
    let mut profile = file.profile();
    let path = archive.path().to_str().unwrap().to_owned();
    profile.options.insert("attach.archive".to_owned(), path);
    let before = archive.bytes();
    let mut agent = connect(&profile, Purpose::Agent).await.unwrap();
    assert_eq!(value(&mut *agent, "select a from archive.old").await, "7");
    refusal(&mut *agent, "insert into archive.old values (8)").await;
    refusal(&mut *agent, "detach archive").await;
    assert_eq!(archive.bytes(), before);
    let mut user = connect(&profile, Purpose::User).await.unwrap();
    run(&mut *user, "insert into archive.old values (8)").await;
    let catalog = user.catalog().await.unwrap();
    assert_eq!(catalog.default_schemas, ["main", "archive"]);
    assert_eq!(catalog.schemas[1].relations[0].name, "old");
}

#[tokio::test]
async fn a_database_in_wal_mode_is_read_also_by_agents() {
    let file = File::new("pragma journal_mode = wal; create table t(a); insert into t values (1)");
    let mut session = file.agent().await;
    assert_eq!(value(&mut *session, "select count(*) from t").await, "1");
    // What another program writes meanwhile is seen.
    let other = rusqlite::Connection::open(file.path()).unwrap();
    other.execute_batch("insert into t values (2)").unwrap();
    assert_eq!(value(&mut *session, "select count(*) from t").await, "2");
    refusal(&mut *session, "pragma wal_checkpoint(truncate)").await;
}

#[cfg(unix)]
#[tokio::test]
async fn wal_mode_in_a_folder_that_is_not_writable_says_why() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let file = File::new("pragma journal_mode = wal; create table t(a)");
    let folder = file.folder.path();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o500)).unwrap();
    let result = connect(&file.profile(), Purpose::Agent).await;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    let error = result.err().expect("root can write everywhere");
    assert_eq!(error.kind, ErrorKind::NoDatabase, "{error:?}");
    let hint = error.hint.unwrap_or_default();
    assert!(hint.contains("WAL mode"), "{hint}");
}
