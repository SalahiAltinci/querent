//! `querent run` in a real terminal: what Ctrl-C does at every moment.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    os::unix::process::ExitStatusExt,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use common::{CTRL_C, Terminal};
use querent_core::{
    Cancel, DatabaseKind, Driver, Error, ErrorKind, Limits, Output, Profile, ProfileStore, Purpose,
    Secret, Session, SshTunnel, StoreError, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    demo::{self, DemoDriver},
};
use querent_engine::{Options, Outcome, StartError};
use tempfile::TempDir;
use tokio::{runtime::Runtime, sync::mpsc, task::JoinHandle};

/// The connection `shop` is a production database, and `stuck` never reacts to cancelling.
#[derive(Default)]
struct Store {
    is_locked: bool,
    /// Whether somebody has sent a passphrase.
    was_asked: Arc<AtomicBool>,
}

impl ProfileStore for Store {
    fn names(&self) -> Result<Vec<String>, StoreError> {
        Ok(vec!["shop".to_owned(), "stuck".to_owned()])
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        if self.is_locked {
            return Err(StoreError::Locked);
        }
        Ok(match name {
            "stuck" => Profile::new(DatabaseKind::Sqlite),
            "careless" => Profile {
                host: Some("localhost".to_owned()),
                port: Some(1),
                ssh: Some(SshTunnel {
                    host: "jump".to_owned(),
                    port: None,
                    user: None,
                }),
                ..Profile::new(DatabaseKind::Sqlite)
            },
            _ => Profile {
                production: true,
                ..demo::profile()
            },
        })
    }

    fn is_locked(&self) -> bool {
        self.is_locked
    }

    fn unlock(&self, _: &Secret) -> Result<(), StoreError> {
        self.was_asked.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// What has arrived in the engine, so that a test presses a key only once there is something
/// that the key can stop.
#[derive(Default)]
struct Seen {
    statements: AtomicUsize,
    cancels: AtomicUsize,
}

/// The demo database, which tells when a statement begins.
struct Watched(Arc<Seen>);

#[async_trait]
impl Driver for Watched {
    fn kind(&self) -> DatabaseKind {
        DemoDriver.kind()
    }

    async fn connect(&self, profile: &Profile, p: Purpose) -> Result<Box<dyn Session>, Error> {
        let inner = DemoDriver.connect(profile, p).await?;
        Ok(Box::new(WatchedSession(inner, Arc::clone(&self.0))))
    }
}

struct WatchedSession(Box<dyn Session>, Arc<Seen>);

#[async_trait]
impl Session for WatchedSession {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        self.1.statements.fetch_add(1, Ordering::SeqCst);
        self.0.run(statement, limits, output).await
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        self.0.canceler()
    }

    fn transaction(&self) -> TransactionState {
        self.0.transaction()
    }

    fn is_lost(&self) -> bool {
        self.0.is_lost()
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        self.0.catalog().await
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        self.0.definition(object).await
    }

    async fn close(self: Box<Self>) {
        self.0.close().await;
    }
}

/// A database that never reacts to cancelling.
struct Stuck(Arc<Seen>);

#[async_trait]
impl Driver for Stuck {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Sqlite
    }

    async fn connect(&self, _: &Profile, _: Purpose) -> Result<Box<dyn Session>, Error> {
        Ok(Box::new(Stuck(Arc::clone(&self.0))))
    }
}

#[async_trait]
impl Session for Stuck {
    async fn run(&mut self, _: &str, _: Limits, _: mpsc::Sender<Output>) -> Result<Summary, Error> {
        self.0.statements.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        Arc::new(Stuck(Arc::clone(&self.0)))
    }

    fn transaction(&self) -> TransactionState {
        TransactionState::Idle
    }

    fn is_lost(&self) -> bool {
        false
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        Ok(Catalog::default())
    }

    async fn definition(&mut self, _: &ObjectPath) -> Result<String, Error> {
        Err(Error::new(ErrorKind::NotFound, "nothing here"))
    }

    async fn close(self: Box<Self>) {}
}

#[async_trait]
impl Cancel for Stuck {
    async fn cancel(&self) -> Result<(), Error> {
        self.0.cancels.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "{what} did not happen");
        sleep(Duration::from_millis(5));
    }
}

/// An engine inside the test. Dropping the runtime ends it.
struct Engine {
    folder: TempDir,
    seen: Arc<Seen>,
    _task: JoinHandle<Result<Outcome, StartError>>,
    _runtime: Runtime,
}

impl Engine {
    fn start() -> Self {
        Self::with(Store::default())
    }

    fn with(store: Store) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let runtime = Runtime::new().unwrap();
        let seen = Arc::new(Seen::default());
        let task = runtime.spawn(querent_engine::run(Options {
            state_dir: folder.path().to_owned(),
            store: Arc::new(store),
            files: None,
            drivers: vec![
                Arc::new(Watched(Arc::clone(&seen))),
                Arc::new(Stuck(Arc::clone(&seen))),
            ],
            idle_exit: Duration::from_secs(60),
            log: false,
            trust_clients: true,
        }));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !folder.path().join("engine.sock").exists() {
            assert!(Instant::now() < deadline, "the engine did not start");
            sleep(Duration::from_millis(5));
        }
        Self {
            folder,
            seen,
            _task: task,
            _runtime: runtime,
        }
    }

    fn run(&self, arguments: &[&str]) -> Terminal {
        self.command(&[&["run"], arguments].concat())
    }

    fn command(&self, arguments: &[&str]) -> Terminal {
        let mut command = Command::new(common::person());
        command
            .args(arguments)
            .env("QUERENT_SOCKET", self.folder.path().join("engine.sock"))
            .env("QUERENT_STATE_DIR", self.folder.path())
            .env("QUERENT_CONFIG_DIR", self.folder.path())
            .env("QUERENT_SSH_KEY", self.folder.path().join("key"));
        Terminal::start(command)
    }
}

/// It would connect from here, and send the password to whoever answers.
#[test]
fn a_driver_that_knows_no_tunnels_gets_no_connection_that_needs_one() {
    let engine = Engine::start();
    let (status, seen) = engine.command(&["connection", "test", "careless"]).end();
    assert!(!status.success(), "{seen}");
    assert!(seen.contains("through SSH yet"), "{seen}");
}

/// Somebody on a server can answer in place of the engine, and say what they like. This one says
/// that it takes the client for a person, and that the key is locked.
#[test]
fn an_engine_behind_a_socket_elsewhere_never_gets_the_passphrase() {
    let was_asked = Arc::default();
    let engine = Engine::with(Store {
        is_locked: true,
        was_asked: Arc::clone(&was_asked),
    });
    for arguments in [
        &["run", "shop", "select 1"][..],
        &["connection", "test", "shop"],
        &["unlock"],
    ] {
        let mut terminal = engine.command(arguments);
        terminal.press(b"secret\n");
        let (status, seen) = terminal.end();
        assert!(!status.success(), "{seen}");
        assert!(!seen.contains("Passphrase"), "{seen}");
        assert!(
            seen.contains("the computer where the engine runs"),
            "{seen}"
        );
    }
    assert!(!was_asked.load(Ordering::SeqCst));
}

#[test]
fn ctrl_c_at_the_question_means_no() {
    let engine = Engine::start();
    let mut terminal = engine.run(&["shop", "delete from orders"]);
    terminal.wait_for("[y/N]");
    terminal.press(CTRL_C);
    terminal.press(b"y\n");
    let (status, seen) = terminal.end();
    assert_eq!(status.signal(), Some(libc::SIGINT), "{seen}");
    assert!(!seen.contains("affected"), "{seen}");
}

#[test]
fn the_question_is_answered_with_yes_or_no() {
    let engine = Engine::start();
    for (keys, expected) in [("y\n", "5 rows affected"), ("\n", "nothing was run")] {
        let mut terminal = engine.run(&["shop", "delete from orders"]);
        terminal.wait_for("[y/N]");
        terminal.press(keys.as_bytes());
        let (status, seen) = terminal.end();
        assert!(seen.contains(expected), "{seen}");
        assert_eq!(status.success(), keys == "y\n");
    }
}

#[test]
fn ctrl_c_ends_the_printing_of_rows() {
    let engine = Engine::start();
    let statement = "select rows(300000)";
    let mut terminal = engine.run(&["shop", statement, "--yes", "--max-rows", "300000"]);
    terminal.wait_for("row 100\r\n");
    terminal.press(CTRL_C);
    let (status, seen) = terminal.end();
    assert_eq!(status.signal(), Some(libc::SIGINT));
    assert!(!seen.contains("row 300000"));
}

#[test]
fn ctrl_c_cancels_the_statement_and_the_second_one_leaves() {
    let engine = Engine::start();
    for (connection, presses) in [("shop", 1), ("stuck", 2)] {
        let statements = engine.seen.statements.load(Ordering::SeqCst);
        let mut terminal = engine.run(&[connection, "select sleep(50)", "--yes"]);
        // Nothing on the screen tells when the statement runs, but the engine knows.
        wait_until("the statement", || {
            engine.seen.statements.load(Ordering::SeqCst) > statements
        });
        terminal.press(CTRL_C);
        if presses == 2 {
            // Two signals at once would count as one.
            wait_until("the request to cancel", || {
                engine.seen.cancels.load(Ordering::SeqCst) > 0
            });
            terminal.press(CTRL_C);
        }
        let (status, seen) = terminal.end();
        if presses == 1 {
            assert!(seen.contains("the statement was cancelled"), "{seen}");
            assert_eq!(status.code(), Some(1));
        } else {
            assert_eq!(status.signal(), Some(libc::SIGINT), "{seen}");
        }
    }
}
