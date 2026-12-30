//! `querent run` in a real terminal: what Ctrl-C does at every moment.
#![allow(clippy::unwrap_used)]

use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, ExitStatus},
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use querent_core::{
    Cancel, DatabaseKind, Driver, Error, ErrorKind, Limits, Output, Profile, ProfileStore, Purpose,
    Secret, Session, StoreError, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    demo::{self, DemoDriver},
};
use querent_engine::{Options, Outcome, StartError};
use tempfile::TempDir;
use tokio::{runtime::Runtime, sync::mpsc, task::JoinHandle};

const CTRL_C: &[u8] = b"\x03";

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
            drivers: vec![Arc::new(DemoDriver), Arc::new(Stuck)],
            idle_exit: Duration::from_secs(60),
            log: false,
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_querent"));
        command
            .arg("run")
            .args(arguments)
            .env("QUERENT_SOCKET", self.folder.path().join("engine.sock"))
            .env("QUERENT_STATE_DIR", self.folder.path())
            .env("QUERENT_CONFIG_DIR", self.folder.path());
        Terminal::start(command)
    }
}

/// A program with a terminal of its own, seen from the side of the person.
struct Terminal {
    keyboard_and_screen: File,
    program: Child,
    seen: String,
}

impl Terminal {
    fn start(mut command: Command) -> Self {
        let (mut ours, mut theirs) = (-1, -1);
        let nothing = std::ptr::null_mut();
        // SAFETY: the two numbers are valid for writing, and the other arguments may be null.
        let opened = unsafe {
            libc::openpty(
                &mut ours,
                &mut theirs,
                nothing,
                nothing.cast(),
                nothing.cast(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: `openpty` has just created both, and nobody else owns them.
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        // The program must not get this end, or it would keep its own terminal open.
        // SAFETY: only sets a flag of a descriptor that is open.
        unsafe {
            libc::fcntl(
                std::os::fd::AsRawFd::as_raw_fd(&ours),
                libc::F_SETFD,
                libc::FD_CLOEXEC,
            )
        };
        command
            .stdin(theirs.try_clone().unwrap())
            .stdout(theirs.try_clone().unwrap())
            .stderr(theirs);
        // SAFETY: both calls are safe between fork and exec, and stdin is the terminal by then.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let program = command.spawn().unwrap();
        Self {
            keyboard_and_screen: ours.into(),
            program,
            seen: String::new(),
        }
    }

    fn press(&mut self, keys: &[u8]) {
        // It may have ended already.
        let _ = self.keyboard_and_screen.write_all(keys);
    }

    /// False at the end of the program.
    fn read(&mut self) -> bool {
        let mut buffer = [0; 4096];
        // Linux reports an error at the end, macOS nothing.
        let length = self.keyboard_and_screen.read(&mut buffer).unwrap_or(0);
        self.seen += &String::from_utf8_lossy(&buffer[..length]);
        length > 0
    }

    /// Reads no further than that, so a program that prints a lot has to wait.
    fn wait_for(&mut self, text: &str) {
        while !self.seen.contains(text) {
            assert!(self.read(), "no `{text}` in `{}`", self.seen);
        }
    }

    fn end(mut self) -> (ExitStatus, String) {
        while self.read() {}
        (self.program.wait().unwrap(), self.seen)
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
