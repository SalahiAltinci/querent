//! Rows of a file that go into a table.

#![allow(clippy::unwrap_used, reason = "a test")]

mod common;

use common::*;
use querent_core::{ErrorKind, Limits, LoadColumn, LoadTarget};

/// A table `t` with one column `v`.
fn target(type_name: &str) -> LoadTarget {
    LoadTarget {
        table: "t".to_owned(),
        schema: String::new(),
        name: "t".to_owned(),
        columns: vec![LoadColumn {
            name: "v".to_owned(),
            written: "`v`".to_owned(),
            type_name: type_name.to_owned(),
        }],
    }
}

/// Values that the server would round or replace, and says so only in a warning. What Querent
/// itself knows about the types is another check, which must not be the only one.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_value_that_the_server_only_warns_about_is_refused() {
    in_database(async |s, _| {
        s.for_files().await.unwrap();
        for (type_name, value) in [("decimal(5,2)", "1.239"), ("int", "1.5x")] {
            run(s, &format!("create table t (v {type_name})")).await;
            let target = target(type_name);
            let rows = ["1", value].map(|value| vec![Some(value.to_owned())]);
            run(s, "start transaction").await;
            let error = s.load(&target, &rows).await.unwrap_err();
            assert_eq!(error.error.kind, ErrorKind::Statement, "{type_name}");
            assert_eq!(error.row, Some(1), "{type_name}: {:?}", error.error);
            run(s, "rollback").await;
            assert_eq!(common::value(s, "select count(*) from t").await, "0");
            run(s, "drop table t").await;
        }
    })
    .await;
}

/// A server can be set to send only the first rows of everything, and a file would lack the others.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_file_gets_all_rows_from_mysql_whatever_the_server_is_set_to() {
    in_database(async |s, _| {
        run(s, "create table t (v int)").await;
        run(s, "insert into t values (1), (2), (3)").await;
        run(s, "set session sql_select_limit = 1").await;
        assert_eq!(run(s, "select v from t").await.1.rows.len(), 1);
        s.for_files().await.unwrap();
        assert_eq!(run(s, "select v from t").await.1.rows.len(), 3);
    })
    .await;
}

/// Some hosts insist on a key for each table.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn mysql_compares_values_also_where_every_table_needs_a_key() {
    in_database(async |s, _| {
        s.for_files().await.unwrap();
        let insist = "set session sql_require_primary_key = 1";
        if let (Err(error), _) = run_with(s, insist, Limits::default()).await {
            // MariaDB has no such setting.
            assert_eq!(error.code.as_deref(), Some("1193"));
        }
        // Not `json`, which MariaDB keeps as it was written.
        let rows: Vec<_> = (0..30).map(|n| vec![Some(n.to_string())]).collect();
        let target = target("decimal(5,1)");
        let converted = s.convert(&target, true, &rows).await.unwrap();
        for (n, row) in converted.iter().enumerate() {
            let stored = row[0].as_ref().unwrap().stored.as_deref();
            assert_eq!(stored, Some(format!("{n}.0").as_str()));
        }
    })
    .await;
}
