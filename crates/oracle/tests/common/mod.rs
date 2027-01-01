//! Sessions with the test database, a schema for each test, and a server in between that can cut
//! the connection.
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
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_util::FutureExt;
use querent_core::{
    Cell, Column, DatabaseKind, Driver, Error, Limits, Login, Notice, Output, Profile, Purpose,
    Row, Secret, Session, Summary, TlsMode, demo::test_database,
};
use querent_oracle::OracleDriver;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc,
    task::AbortHandle,
    time::{Instant, sleep, sleep_until},
};

/// Another server, for example one with an older version, can take the place of the usual one:
/// `QUERENT_TEST_ORACLE_PORT=1521`.
pub fn port() -> u16 {
    std::env::var("QUERENT_TEST_ORACLE_PORT").map_or(15219, |port| port.parse().unwrap())
}

pub fn profile() -> Profile {
    test_database(DatabaseKind::Oracle, port())
}

pub async fn connect(profile: &Profile, purpose: Purpose) -> Box<dyn Session> {
    try_to_connect(profile, purpose).await.unwrap()
}

/// The server is small, and the tests of several worktrees can use up its sessions for a moment.
async fn try_to_connect(profile: &Profile, purpose: Purpose) -> Result<Box<dyn Session>, Error> {
    const FULL: [&str; 7] = [
        "ORA-00018",
        "ORA-00020",
        "ORA-12516",
        "ORA-12518",
        "ORA-12519",
        "ORA-12520",
        "ORA-12528",
    ];
    let mut attempts = 0;
    loop {
        match OracleDriver.connect(profile, purpose).await {
            Err(error)
                if attempts < 100 && FULL.contains(&error.code.as_deref().unwrap_or_default()) =>
            {
                attempts += 1;
                sleep(Duration::from_millis(300)).await;
            }
            result => return result,
        }
    }
}

/// Signs in as the administrator.
pub async fn admin() -> Box<dyn Session> {
    let login = Login {
        user: "system".to_owned(),
        password: Some(Secret::new("querent".to_owned())),
    };
    connect(&as_user(login), Purpose::User).await
}

/// Whatever ends at once on a quiet server ends within this time on a busy one. The tests of several
/// worktrees share one, so a limit says no more than that nobody has waited for something endless.
pub const SOON: Duration = Duration::from_secs(60);

/// A request that is cancelled right after it was sent can leave a cursor open on the server, and
/// a session may usually have 300 of them. Tests that cancel more often than this begin a new
/// one.
pub const CANCELS: u32 = 200;

/// What other sessions with this user are doing.
async fn is_running(admin: &mut dyn Session, user: &str) -> bool {
    let sql = format!(
        "select count(*) from v$session where username = upper('{user}') and status = 'ACTIVE'"
    );
    value(admin, &sql).await != "0"
}

/// Waits until another session with this user runs a statement, or until none does any more.
pub async fn until_running(admin: &mut dyn Session, user: &str, running: bool) {
    let started = Instant::now();
    while is_running(admin, user).await != running {
        let what = if running {
            "has not begun"
        } else {
            "still runs"
        };
        assert!(started.elapsed() < SOON, "the statement {what}");
        sleep(Duration::from_millis(50)).await;
    }
}

pub fn as_user(login: Login) -> Profile {
    Profile {
        user: Some(login.user),
        password: login.password,
        ..profile()
    }
}

/// Rights to make what a schema can hold.
pub const DEVELOPER: &str = "create session, create table, create view, create sequence, \
    create procedure, create trigger, create type, create synonym, create materialized view, \
    unlimited tablespace";

/// Gives the test a user with these rights, which is also a schema. Drops it at the end with all
/// that it owns, also when the test fails.
pub async fn with_user(
    rights: &str,
    options: &str,
    test: impl AsyncFnOnce(&mut dyn Session, Login),
) {
    let name = unique_name();
    let mut admin_session = admin().await;
    let create = format!("create user {name} identified by \"only-a-test\" {options}");
    run(&mut *admin_session, &create).await;
    if !rights.is_empty() {
        run(&mut *admin_session, &format!("grant {rights} to {name}")).await;
    }
    let login = Login {
        user: name.clone(),
        password: Some(Secret::new("only-a-test".to_owned())),
    };
    let result = AssertUnwindSafe(test(&mut *admin_session, login))
        .catch_unwind()
        .await;
    drop(admin_session);
    drop_user(&name).await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

/// Sessions of the user need a moment until they are gone.
pub async fn drop_user(name: &str) {
    let mut admin = admin().await;
    let drop = format!("drop user {name} cascade");
    for _ in 0..600 {
        match run_with(&mut *admin, &drop, Limits::default()).await.0 {
            Ok(_) => return admin.close().await,
            Err(error) if error.code.as_deref() == Some("ORA-01940") => {
                sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("{drop}: {error:?}"),
        }
    }
    panic!("{name} is still signed in");
}

/// Gives the test a schema of its own and a session of its user.
pub async fn in_schema(test: impl AsyncFnOnce(&mut dyn Session, &str)) {
    with_user(DEVELOPER, "", async |_, login| {
        let name = login.user.to_uppercase();
        let mut session = connect(&as_user(login), Purpose::User).await;
        test(&mut *session, &name).await;
        session.close().await;
    })
    .await;
}

pub async fn agent_as(login: Login) -> Box<dyn Session> {
    let profile = Profile {
        agent_login: Some(login),
        ..profile()
    };
    connect(&profile, Purpose::Agent).await
}

/// An agent with a login that may only connect.
pub async fn with_agent(test: impl AsyncFnOnce(&mut dyn Session)) {
    with_user("create session", "", async |_, login| {
        let mut agent = agent_as(login).await;
        test(&mut *agent).await;
        agent.close().await;
    })
    .await;
}

/// Why there is no connection.
pub async fn refusal(profile: &Profile, purpose: Purpose) -> Error {
    match try_to_connect(profile, purpose).await {
        Ok(_) => panic!("the connection was accepted"),
        Err(error) => {
            let said = format!("{error:?} {profile:?}");
            for login in [
                &profile.password,
                &profile
                    .agent_login
                    .as_ref()
                    .and_then(|l| l.password.clone()),
            ] {
                if let Some(password) = login.as_ref().filter(|p| p.expose() != "querent") {
                    assert!(!said.contains(password.expose()), "{:?}", error.kind);
                }
            }
            error
        }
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

/// For a user of one test, which is also a schema.
pub fn unique_name() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("t{:x}_{}_{count}", time.as_micros(), std::process::id())
}

/// Stands between a session and the test database.
pub struct Proxy {
    pub port: u16,
    /// From the clients to the server.
    pub bytes: Arc<AtomicUsize>,
    /// From the server to the clients.
    pub received: Arc<AtomicUsize>,
    task: AbortHandle,
    connections: Arc<std::sync::Mutex<Vec<AbortHandle>>>,
}

impl Proxy {
    pub async fn start() -> Self {
        Self::with_delay(Duration::ZERO).await
    }

    /// Everything takes this long in each direction. Without it, a request to cancel hardly
    /// ever meets the driver between two requests.
    pub async fn with_delay(delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (bytes, received) = <(Arc<AtomicUsize>, Arc<AtomicUsize>)>::default();
        let connections = Arc::<std::sync::Mutex<Vec<AbortHandle>>>::default();
        let counters = [Arc::clone(&bytes), Arc::clone(&received)];
        let handles = Arc::clone(&connections);
        let accept = async move {
            while let Ok((client, _)) = listener.accept().await {
                let task = tokio::spawn(serve(client, counters.clone(), delay));
                handles.lock().unwrap().push(task.abort_handle());
            }
        };
        Self {
            port,
            bytes,
            received,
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

async fn serve(client: TcpStream, [bytes, received]: [Arc<AtomicUsize>; 2], delay: Duration) {
    let server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
    client.set_nodelay(true).unwrap();
    server.set_nodelay(true).unwrap();
    let (from_client, to_client) = client.into_split();
    let (from_server, to_server) = server.into_split();
    tokio::join!(
        pass_on(from_client, to_server, bytes, delay),
        pass_on(from_server, to_client, received, delay)
    );
}

async fn pass_on(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    count: Arc<AtomicUsize>,
    delay: Duration,
) {
    let (sender, mut receiver) = mpsc::channel(1024);
    let read = async move {
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(size @ 1..) = from.read(&mut buffer).await {
            let part = (Instant::now() + delay, buffer[..size].to_vec());
            if sender.send(part).await.is_err() {
                return;
            }
        }
    };
    let write = async move {
        while let Some((due, part)) = receiver.recv().await {
            sleep_until(due).await;
            if to.write_all(&part).await.is_err() {
                break;
            }
            count.fetch_add(part.len(), Ordering::SeqCst);
        }
        let _ = to.shutdown().await;
    };
    tokio::join!(read, write);
}
