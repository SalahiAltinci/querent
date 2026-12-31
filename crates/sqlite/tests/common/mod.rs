//! A database file in a temporary folder of its own, and sessions with it.
#![allow(
    dead_code,
    clippy::unwrap_used,
    reason = "each test file uses a part of this"
)]

use std::path::PathBuf;

use querent_core::{
    Cell, Column, DatabaseKind, Driver, Error, Limits, Notice, Output, Profile, Purpose, Row,
    Session, Summary,
};
use querent_sqlite::SqliteDriver;
use tempfile::TempDir;
use tokio::sync::mpsc;

pub struct File {
    pub folder: TempDir,
}

impl File {
    /// A database made by running the script.
    pub fn new(script: &str) -> Self {
        let file = Self {
            folder: TempDir::new().unwrap(),
        };
        rusqlite::Connection::open(file.path())
            .unwrap()
            .execute_batch(script)
            .unwrap();
        file
    }

    pub fn path(&self) -> PathBuf {
        self.folder.path().join("test.db")
    }

    pub fn profile(&self) -> Profile {
        let mut profile = Profile::new(DatabaseKind::Sqlite);
        profile.database = Some(self.path().to_str().unwrap().to_owned());
        profile
    }

    pub async fn connect(&self, purpose: Purpose) -> Box<dyn Session> {
        connect(&self.profile(), purpose).await.unwrap()
    }

    pub async fn user(&self) -> Box<dyn Session> {
        self.connect(Purpose::User).await
    }

    pub async fn agent(&self) -> Box<dyn Session> {
        self.connect(Purpose::Agent).await
    }

    pub fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.path()).unwrap()
    }
}

pub async fn connect(profile: &Profile, purpose: Purpose) -> Result<Box<dyn Session>, Error> {
    SqliteDriver.connect(profile, purpose).await
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub notices: Vec<Notice>,
    pub summary: Summary,
}

impl Outcome {
    pub fn texts(&self) -> Vec<Vec<Option<&str>>> {
        self.rows
            .iter()
            .map(|r| r.iter().map(Cell::as_str).collect())
            .collect()
    }
}

pub async fn run_with(
    session: &mut dyn Session,
    statement: &str,
    limits: Limits,
) -> Result<Outcome, Error> {
    let (sender, mut receiver) = mpsc::channel(2);
    let mut outcome = Outcome::default();
    let running = session.run(statement, limits, sender);
    let receiving = async {
        while let Some(output) = receiver.recv().await {
            match output {
                Output::Columns(columns) => outcome.columns = columns,
                Output::Rows(rows) => outcome.rows.extend(rows),
                Output::Notice(notice) => outcome.notices.push(notice),
            }
        }
    };
    let (summary, ()) = tokio::join!(running, receiving);
    outcome.summary = summary?;
    Ok(outcome)
}

pub async fn run(session: &mut dyn Session, statement: &str) -> Outcome {
    let result = run_with(session, statement, Limits::default()).await;
    result.unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

pub async fn refusal(session: &mut dyn Session, statement: &str) -> Error {
    let result = run_with(session, statement, Limits::default()).await;
    result.expect_err(statement)
}

/// The first value of the first row.
pub async fn value(session: &mut dyn Session, statement: &str) -> String {
    let outcome = run(session, statement).await;
    outcome.rows[0][0].as_str().unwrap_or("NULL").to_owned()
}
