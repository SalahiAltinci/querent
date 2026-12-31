//! The test database of `scripts/test-db.sh`.
#![allow(dead_code, reason = "each test uses a part of this")]

use querent_core::{
    Cell, DatabaseKind, Driver, Error, Limits, Output, Profile, Purpose, Session,
    demo::test_database,
};
use querent_postgres::PostgresDriver;
use tokio::sync::mpsc;

pub async fn connect(database: &str) -> Box<dyn Session> {
    let profile = Profile {
        database: Some(database.to_owned()),
        ..test_database(DatabaseKind::Postgres, 54329)
    };
    PostgresDriver
        .connect(&profile, Purpose::User)
        .await
        .unwrap()
}

/// All rows of a statement as text, with `""` for NULL.
pub async fn rows(session: &mut dyn Session, sql: &str) -> Result<Vec<Vec<String>>, Error> {
    let (sender, mut receiver) = mpsc::channel(4);
    let mut found = Vec::new();
    let collect = async {
        while let Some(output) = receiver.recv().await {
            let Output::Rows(rows) = output else { continue };
            for row in rows {
                let cells = row.iter().map(|cell| match cell {
                    Cell::Null => String::new(),
                    cell => cell.as_str().unwrap().to_owned(),
                });
                found.push(cells.collect());
            }
        }
    };
    let (result, ()) = tokio::join!(session.run(sql, Limits::default(), sender), collect);
    result.map(|_| found)
}
