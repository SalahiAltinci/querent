//! Sessions with the test database, a schema for each test, and a server in between that can
//! misbehave.
#![allow(
    dead_code,
    clippy::unwrap_used,
    reason = "each test file uses a part of this"
)]

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use futures_util::FutureExt;
use querent_core::{
    Cell, Column, DatabaseKind, Driver, Error, Limits, Login, Notice, Output, Profile, Purpose,
    Row, Secret, Session, Summary, TlsMode, demo::test_database,
};
use querent_postgres::PostgresDriver;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::AbortHandle,
};

/// Another server, for example one with an older version, can take the place of the usual one:
/// `QUERENT_TEST_POSTGRES_PORT=55555`. Tests of TLS need the usual one.
pub fn port() -> u16 {
    std::env::var("QUERENT_TEST_POSTGRES_PORT").map_or(54329, |port| port.parse().unwrap())
}

pub fn profile() -> Profile {
    test_database(DatabaseKind::Postgres, port())
}

pub async fn connect(profile: &Profile, purpose: Purpose) -> Box<dyn Session> {
    PostgresDriver.connect(profile, purpose).await.unwrap()
}

pub async fn user() -> Box<dyn Session> {
    connect(&profile(), Purpose::User).await
}

/// Signs an agent in as the user of the test database, who is a superuser. So it may look at the
/// catalog, but run nothing.
pub async fn powerful_agent() -> Box<dyn Session> {
    connect(&profile(), Purpose::Agent).await
}

/// Gives the test a role that can sign in and has nothing special but these attributes. Drops it
/// at the end with all that it owns in `database`, also when the test fails.
pub async fn with_role(
    database: &Profile,
    attributes: &str,
    test: impl AsyncFnOnce(&mut dyn Session, Login),
) {
    let role = unique_name();
    let mut admin = connect(database, Purpose::User).await;
    let create = format!("create role {role} login {attributes} password 'only-a-test'");
    run(&mut *admin, &create).await;
    let login = Login {
        user: role.clone(),
        password: Some(Secret::new("only-a-test".to_owned())),
    };
    let result = AssertUnwindSafe(test(&mut *admin, login))
        .catch_unwind()
        .await;
    drop(admin);
    let mut admin = connect(database, Purpose::User).await;
    run(&mut *admin, &format!("drop owned by {role} cascade")).await;
    run(&mut *admin, &format!("drop role {role}")).await;
    admin.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

pub async fn agent_as(database: &Profile, login: Login) -> Box<dyn Session> {
    let profile = Profile {
        agent_login: Some(login),
        ..database.clone()
    };
    connect(&profile, Purpose::Agent).await
}

/// An agent with a normal role of its own.
pub async fn with_agent(test: impl AsyncFnOnce(&mut dyn Session)) {
    with_role(&profile(), "", async |_, login| {
        let mut agent = agent_as(&profile(), login).await;
        test(&mut *agent).await;
        agent.close().await;
    })
    .await;
}

/// Why there is no connection.
pub async fn refusal(profile: &Profile, purpose: Purpose) -> Error {
    match PostgresDriver.connect(profile, purpose).await {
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
        let text = |cell: &'static str| cell;
        self.rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.as_str().unwrap_or(text("∅")))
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

/// For a schema, database or role of one test.
pub fn unique_name() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("t{:x}_{}_{count}", time.as_micros(), std::process::id())
}

/// Gives the test a schema that is first in the search path of its session. Drops it at the
/// end, also when the test fails.
pub async fn in_schema(test: impl AsyncFnOnce(&mut dyn Session, &str)) {
    let name = unique_name();
    let mut session = user().await;
    run(&mut *session, &format!("create schema {name}")).await;
    run(&mut *session, &format!("set search_path = {name}")).await;
    let result = AssertUnwindSafe(test(&mut *session, &name))
        .catch_unwind()
        .await;
    drop(session);
    let mut session = user().await;
    run(&mut *session, &format!("drop schema {name} cascade")).await;
    session.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

/// The same with a database, for what doesn't fit into a schema.
pub async fn in_database(test: impl AsyncFnOnce(&Profile)) {
    let name = unique_name();
    let mut session = user().await;
    run(&mut *session, &format!("create database {name}")).await;
    let profile = Profile {
        database: Some(name.clone()),
        ..profile()
    };
    let result = AssertUnwindSafe(test(&profile)).catch_unwind().await;
    run(&mut *session, &format!("drop database {name} with (force)")).await;
    session.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

/// How the server in between answers a client that asks for TLS.
#[derive(Clone, Copy)]
pub enum Tls {
    /// Leaves it to the real server.
    Pass,
    No,
    /// Agrees, but then speaks something else.
    Broken,
}

/// Stands between a session and the test database.
pub struct Proxy {
    pub port: u16,
    /// From the clients to the server.
    pub bytes: Arc<AtomicUsize>,
    task: AbortHandle,
    connections: Arc<std::sync::Mutex<Vec<AbortHandle>>>,
}

impl Proxy {
    pub async fn start(tls: Tls) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let bytes = Arc::<AtomicUsize>::default();
        let connections = Arc::<std::sync::Mutex<Vec<AbortHandle>>>::default();
        let (counter, handles) = (Arc::clone(&bytes), Arc::clone(&connections));
        let accept = async move {
            while let Ok((client, _)) = listener.accept().await {
                let task = tokio::spawn(serve(client, tls, Arc::clone(&counter)));
                handles.lock().unwrap().push(task.abort_handle());
            }
        };
        Self {
            port,
            bytes,
            task: tokio::spawn(accept).abort_handle(),
            connections,
        }
    }

    pub fn profile(&self) -> Profile {
        Profile {
            port: Some(self.port),
            tls: TlsMode::Disable,
            ..profile()
        }
    }

    /// Cuts everything, like a network that fails.
    pub fn cut(&self) {
        self.task.abort();
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.abort();
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.cut();
    }
}

async fn serve(mut client: TcpStream, tls: Tls, bytes: Arc<AtomicUsize>) {
    let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
    if !matches!(tls, Tls::Pass) {
        // A request for TLS has eight bytes. A normal start is longer.
        let mut start = [0; 8];
        client.read_exact(&mut start).await.unwrap();
        if start == [0, 0, 0, 8, 4, 210, 22, 47] {
            if matches!(tls, Tls::Broken) {
                let _ = client.write_all(b"SThis is not TLS").await;
                return;
            }
            client.write_all(b"N").await.unwrap();
        } else {
            server.write_all(&start).await.unwrap();
        }
    }
    let result = copy_bidirectional(&mut client, &mut server).await;
    if let Ok((sent, _)) = result {
        bytes.fetch_add(usize::try_from(sent).unwrap(), Ordering::SeqCst);
    }
}
