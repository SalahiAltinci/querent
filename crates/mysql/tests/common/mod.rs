//! Sessions with the test database, and a database for each test.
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
use querent_mysql::MysqlDriver;
use tokio::sync::mpsc;

/// MariaDB, or a server of another version, can take the place of the usual one:
/// `QUERENT_TEST_MYSQL_PORT=33079`.
pub fn port() -> u16 {
    std::env::var("QUERENT_TEST_MYSQL_PORT").map_or(33069, |port| port.parse().unwrap())
}

pub fn profile() -> Profile {
    test_database(DatabaseKind::Mysql, port())
}

pub fn root() -> Profile {
    Profile {
        user: Some("root".to_owned()),
        ..profile()
    }
}

pub async fn connect(profile: &Profile, purpose: Purpose) -> Box<dyn Session> {
    MysqlDriver.connect(profile, purpose).await.unwrap()
}

pub async fn admin() -> Box<dyn Session> {
    connect(&root(), Purpose::User).await
}

/// Why there is no connection.
pub async fn refusal(profile: &Profile, purpose: Purpose) -> Error {
    match MysqlDriver.connect(profile, purpose).await {
        Ok(_) => panic!("the connection was accepted"),
        Err(error) => error,
    }
}

/// Everything that a statement has sent.
#[derive(Debug, Default)]
pub struct Ran {
    pub columns: Option<Vec<Column>>,
    pub rows: Vec<Row>,
    pub batches: usize,
    pub notices: Vec<Notice>,
}

impl Ran {
    /// NULL becomes `∅`.
    pub fn texts(&self) -> Vec<Vec<&str>> {
        self.rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.as_str().unwrap_or("∅"))
                    .collect()
            })
            .collect()
    }
}

pub async fn run_with(
    session: &mut dyn Session,
    sql: &str,
    limits: Limits,
) -> (Result<Summary, Error>, Ran) {
    let (sender, mut receiver) = mpsc::channel(4);
    let mut ran = Ran::default();
    let collect = async {
        while let Some(output) = receiver.recv().await {
            match output {
                Output::Columns(columns) => {
                    assert!(ran.columns.is_none() && ran.rows.is_empty());
                    ran.columns = Some(columns);
                }
                Output::Rows(rows) => {
                    assert!(ran.columns.is_some() && rows.len() <= 1_000);
                    ran.batches += 1;
                    ran.rows.extend(rows);
                }
                Output::Notice(notice) => ran.notices.push(notice),
            }
        }
    };
    let (result, ()) = tokio::join!(session.run(sql, limits, sender), collect);
    (result, ran)
}

pub async fn run(session: &mut dyn Session, sql: &str) -> (Summary, Ran) {
    let (result, ran) = run_with(session, sql, Limits::default()).await;
    (
        result.unwrap_or_else(|error| panic!("{sql}: {error:?}")),
        ran,
    )
}

/// The error of a statement that has to fail.
pub async fn fail(session: &mut dyn Session, sql: &str) -> Error {
    match run_with(session, sql, Limits::default()).await {
        (Ok(_), ran) => panic!("{sql} did not fail: {ran:?}"),
        (Err(error), _) => error,
    }
}

/// The first value of the first row.
pub async fn value(session: &mut dyn Session, sql: &str) -> String {
    let (_, ran) = run(session, sql).await;
    match &ran.rows[0][0] {
        Cell::Null => "∅".to_owned(),
        cell => cell.as_str().unwrap().to_owned(),
    }
}

/// For a database, user or role of one test.
pub fn unique_name() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "t{:x}_{}_{count}",
        time.as_micros() & 0xfff_ffff,
        std::process::id()
    )
}

/// Runs the test, and then the statements that clean up, also when it fails.
async fn and_drop(test: impl Future<Output = ()>, drop: &[String]) {
    let result = AssertUnwindSafe(test).catch_unwind().await;
    let mut admin = admin().await;
    for statement in drop {
        run(&mut *admin, statement).await;
    }
    admin.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

/// Gives the test a database of its own, and a session of `root` in it.
pub async fn in_database(test: impl AsyncFnOnce(&mut dyn Session, &str)) {
    let name = unique_name();
    let mut session = admin().await;
    run(&mut *session, &format!("create database {name}")).await;
    run(&mut *session, &format!("use {name}")).await;
    let cleanup = [format!("drop database {name}")];
    and_drop(
        async {
            test(&mut *session, &name).await;
            drop(session);
        },
        &cleanup,
    )
    .await;
}

/// The profile of the test database `database` for the user of a login.
pub fn profile_in(database: &str, login: &Login) -> Profile {
    Profile {
        database: Some(database.to_owned()),
        agent_login: Some(login.clone()),
        ..root()
    }
}

/// A user with these grants on the database, where `{db}` stands for it, and `{user}` for the
/// user.
pub async fn with_login(database: &str, grants: &[&str], test: impl AsyncFnOnce(Login)) {
    let user = unique_name();
    let login = Login {
        user: user.clone(),
        password: Some(Secret::new("only-a-test".to_owned())),
    };
    let mut admin = admin().await;
    run(
        &mut *admin,
        &format!("create user '{user}'@'%' identified by 'only-a-test'"),
    )
    .await;
    for grant in grants {
        let grant = grant.replace("{db}", database).replace("{user}", &user);
        run(&mut *admin, &grant).await;
    }
    drop(admin);
    let cleanup = [format!("drop user '{user}'@'%'")];
    and_drop(test(login), &cleanup).await;
}

pub const READ: &str = "grant select, show view on {db}.* to '{user}'@'%'";

/// An agent whose login can only read the database.
pub async fn with_agent(database: &str, test: impl AsyncFnOnce(&mut dyn Session)) {
    with_login(database, &[READ], async |login| {
        let profile = profile_in(database, &login);
        let mut agent = connect(&profile, Purpose::Agent).await;
        test(&mut *agent).await;
        agent.close().await;
    })
    .await;
}
