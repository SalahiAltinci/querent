//! Files with statements, and one session that runs them, as `psql` or `mysql` would.
#![allow(clippy::unwrap_used)]

use querent_core::{
    DatabaseKind, Driver, Limits, Output, Purpose, TransactionState, demo::test_database,
};
use querent_mysql::MysqlDriver;
use querent_oracle::OracleDriver;
use querent_postgres::PostgresDriver;
use querent_sql::{Dialect, split};
use tokio::sync::mpsc;

/// Runs each statement of a file. Returns the last value.
#[tokio::main(flavor = "current_thread")]
pub async fn run_all(kind: DatabaseKind, port: u16, script: &str) -> String {
    let driver: Box<dyn Driver> = match kind {
        DatabaseKind::Postgres => Box::new(PostgresDriver),
        DatabaseKind::Oracle => Box::new(OracleDriver),
        _ => Box::new(MysqlDriver),
    };
    let profile = test_database(kind, port);
    let mut session = driver.connect(&profile, Purpose::User).await.unwrap();
    let mut last = String::new();
    let mut statements: Vec<&str> = split(script, Dialect::of(kind))
        .into_iter()
        .map(|piece| &script[piece.body])
        .filter(|statement| !statement.is_empty())
        .collect();
    if kind == DatabaseKind::Oracle {
        // Nothing else commits there.
        statements.push("commit");
    }
    for statement in statements {
        let (sender, mut output) = mpsc::channel(100);
        let ran = session.run(statement, Limits::default(), sender).await;
        ran.unwrap_or_else(|error| panic!("{statement}: {error:?}"));
        while let Some(output) = output.recv().await {
            if let Output::Rows(rows) = output {
                last = rows[0][0].as_str().unwrap().to_owned();
            }
        }
    }
    assert_eq!(session.transaction(), TransactionState::Idle);
    session.close().await;
    last
}
