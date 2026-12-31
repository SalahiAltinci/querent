//! Rows of a file that go into a table.

#![allow(clippy::unwrap_used, reason = "a test")]

mod common;

use common::*;
use querent_core::{ErrorKind, LoadColumn, LoadTarget};

/// Values that the server would round or replace, and says so only in a warning. What Querent
/// itself knows about the types is another check, which must not be the only one.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_value_that_the_server_only_warns_about_is_refused() {
    in_database(async |s, _| {
        s.for_files().await.unwrap();
        for (type_name, value) in [("decimal(5,2)", "1.239"), ("int", "1.5x")] {
            run(s, &format!("create table t (v {type_name})")).await;
            let target = LoadTarget {
                table: "t".to_owned(),
                schema: String::new(),
                name: "t".to_owned(),
                columns: vec![LoadColumn {
                    name: "v".to_owned(),
                    written: "`v`".to_owned(),
                    type_name: type_name.to_owned(),
                }],
            };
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
