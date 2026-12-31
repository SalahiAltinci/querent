//! `querent run` in a real terminal: what Ctrl-C does at every moment.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    os::unix::process::ExitStatusExt,
    process::Command,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use common::{CTRL_C, Terminal};
use querent_core::{
    Cancel, DatabaseKind, Driver, Error, ErrorKind, Limits, Output, Profile, ProfileStore, Purpose,
    Secret, Session, StoreError, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    demo::{self, DemoDriver},
};
use querent_engine::{Options, Outcome, StartError};
use tempfile::TempDir;
use tokio::{runtime::Runtime, sync::mpsc, task::JoinHandle};

/// The connection `shop` is a production database, and `stuck` never reacts to cancelling.
struct Store;

impl ProfileStore for Store {
    fn names(&self) -> Result<Vec<String>, StoreError> {
        Ok(vec!["shop".to_owned(), "stuck".to_owned()])
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        Ok(match name {
            "stuck" => Profile::new(DatabaseKind::Sqlite),
            _ => Profile {
                production: true,
                ..demo::profile()
            },
        })
    }

    fn is_locked(&self) -> bool {
        false
    }

    fn unlock(&self, _: &Secret) -> Result<(), StoreError> {
        Ok(())
    }
}

struct Stuck;

#[async_trait]
impl Driver for Stuck {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Sqlite
    }

    async fn connect(&self, _: &Profile, _: Purpose) -> Result<Box<dyn Session>, Error> {
        Ok(Box::new(Stuck))
    }
}

#[async_trait]
impl Session for Stuck {
    async fn run(&mut self, _: &str, _: Limits, _: mpsc::Sender<Output>) -> Result<Summary, Error> {
        std::future::pending().await
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        Arc::new(Stuck)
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
        Ok(())
    }
}

/// An engine inside the test. Dropping the runtime ends it.
struct Engine {
    folder: TempDir,
    _task: JoinHandle<Result<Outcome, StartError>>,
    _runtime: Runtime,
}

impl Engine {
    fn start() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let runtime = Runtime::new().unwrap();
        let task = runtime.spawn(querent_engine::run(Options {
            state_dir: folder.path().to_owned(),
            store: Arc::new(Store),
            files: None,
            drivers: vec![Arc::new(DemoDriver), Arc::new(Stuck)],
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
            _task: task,
            _runtime: runtime,
        }
    }

    fn run(&self, arguments: &[&str]) -> Terminal {
        let mut command = Command::new(common::person());
        command
            .arg("run")
            .args(arguments)
            .env("QUERENT_SOCKET", self.folder.path().join("engine.sock"))
            .env("QUERENT_STATE_DIR", self.folder.path())
            .env("QUERENT_CONFIG_DIR", self.folder.path())
            .env("QUERENT_SSH_KEY", self.folder.path().join("key"));
        Terminal::start(command)
    }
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
        let mut terminal = engine.run(&[connection, "select sleep(50)", "--yes"]);
        // Nothing on the screen tells when the statement runs.
        for _ in 0..presses {
            sleep(Duration::from_secs(1));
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
