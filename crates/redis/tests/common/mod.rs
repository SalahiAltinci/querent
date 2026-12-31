//! Sessions with the test server, which others use at the same time. So each test has a prefix
//! of its own for its keys and deletes them at the end, and nothing here sends a command that
//! could harm the server if the driver failed to refuse it. Such tests are in
//! `examples/hostile.rs`, which runs only in the virtual machine.
#![allow(
    dead_code,
    clippy::unwrap_used,
    reason = "each test file uses a part of this"
)]

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use futures_util::FutureExt;
use querent_core::{
    Cell, Column, DatabaseKind, Driver, Error, Limits, Login, Notice, Output, Profile, Purpose,
    Row, Secret, Session, Summary, demo::test_database,
};
use querent_redis::RedisDriver;
use tokio::sync::mpsc;

pub const PORT: u16 = 63799;

/// A database that only these tests use.
pub const DATABASE: u32 = 11;

pub fn profile() -> Profile {
    let mut profile = test_database(DatabaseKind::Redis, PORT);
    profile.database = Some(DATABASE.to_string());
    profile
}

pub async fn connect(profile: &Profile, purpose: Purpose) -> Result<Box<dyn Session>, Error> {
    RedisDriver.connect(profile, purpose).await
}

pub async fn user() -> Box<dyn Session> {
    connect(&profile(), Purpose::User).await.unwrap()
}

pub async fn agent() -> Box<dyn Session> {
    connect(&profile(), Purpose::Agent).await.unwrap()
}

pub fn unique_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!(
        "querent_{}_{}_{}",
        std::process::id(),
        time.subsec_nanos(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub notices: Vec<Notice>,
    pub summary: Summary,
}

impl Outcome {
    pub fn texts(&self) -> Vec<Vec<&str>> {
        self.rows
            .iter()
            .map(|row| row.iter().map(|c| c.as_str().unwrap_or("NULL")).collect())
            .collect()
    }

    pub fn names(&self) -> Vec<&str> {
        self.columns.iter().map(|c| c.name.as_str()).collect()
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
    let cell = outcome.rows.first().and_then(|row| row.first());
    cell.and_then(Cell::as_str).unwrap_or("NULL").to_owned()
}

/// Gives the test a session and a prefix for its keys, and removes them afterwards, also when
/// the test fails.
pub async fn with_keys(test: impl AsyncFnOnce(&mut dyn Session, &str)) {
    let prefix = unique_name();
    let mut session = user().await;
    let result = AssertUnwindSafe(test(&mut *session, &prefix))
        .catch_unwind()
        .await;
    remove(&prefix).await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

/// Deletes the keys that begin with the prefix of a test, and no others.
pub async fn remove(prefix: &str) {
    assert!(prefix.starts_with("querent_"));
    let mut session = user().await;
    let mut cursor = "0".to_owned();
    loop {
        let scan = format!("scan {cursor} match {prefix}* count 1000");
        let found = run(&mut *session, &scan).await;
        for key in found.texts() {
            run(&mut *session, &format!("unlink {}", key[0])).await;
        }
        let message = &found.notices[0].message;
        if message == "the scan is complete" {
            break;
        }
        cursor = message.rsplit_once(' ').unwrap().1.to_owned();
    }
}

/// A login that the server limits by these rules, removed at the end.
pub async fn with_login(rules: &str, test: impl AsyncFnOnce(&mut dyn Session, Login)) {
    let name = unique_name();
    let mut admin = user().await;
    let password = "only-a-test";
    let create = format!("acl setuser {name} on >{password} {rules}");
    run(&mut *admin, &create).await;
    let login = Login {
        user: name.clone(),
        password: Some(Secret::new(password.to_owned())),
    };
    let result = AssertUnwindSafe(test(&mut *admin, login))
        .catch_unwind()
        .await;
    let mut admin = user().await;
    run(&mut *admin, &format!("acl deluser {name}")).await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}
