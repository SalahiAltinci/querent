//! A folder of its own for a test of the connection files, with its key, and the engine that
//! uses it.
#![allow(clippy::unwrap_used)]

use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread::sleep,
    time::Duration,
};

use tempfile::TempDir;

use super::{Terminal, person};

pub const PASSPHRASE: &str = "correct horse";

/// Folders and keys of its own, so that a test never meets the user's.
pub struct Home(pub TempDir);

impl Home {
    pub fn new(passphrase: &str) -> Self {
        // Some systems let the group write to new files, and Querent refuses such files.
        // SAFETY: this only changes a number of the process, to the same value in every test.
        unsafe { libc::umask(0o022) };
        let home = Self(tempfile::tempdir().unwrap());
        home.key("key", passphrase);
        home
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    pub fn key(&self, name: &str, passphrase: &str) -> String {
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-C", name, "-N", passphrase, "-f"])
            .arg(self.path(name))
            .status();
        assert!(made.unwrap().success());
        self.path(name).with_extension("pub").display().to_string()
    }

    pub fn command_of(&self, program: &str, arguments: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(arguments)
            .env("QUERENT_STATE_DIR", self.path("state"))
            .env("QUERENT_CONFIG_DIR", self.path("config"))
            .env("QUERENT_SSH_KEY", self.path("key"))
            .env_remove("QUERENT_SOCKET")
            .env_remove("QUERENT_DEMO")
            .current_dir(self.0.path());
        command
    }

    pub fn command(&self, arguments: &[&str]) -> Command {
        self.command_of(person(), arguments)
    }

    pub fn run(&self, arguments: &[&str]) -> Output {
        self.command(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    pub fn add(&self, name: &str, toml: &str) -> Output {
        self.run_with(&["connection", "add", name, "--stdin"], toml)
    }

    pub fn run_with(&self, arguments: &[&str], stdin: &str) -> Output {
        let mut program = self
            .command(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // It may refuse before it reads.
        let _ = program.stdin.take().unwrap().write_all(stdin.as_bytes());
        program.wait_with_output().unwrap()
    }

    /// What is really in a file.
    pub fn plain(&self, name: &str) -> String {
        let read = Command::new("age")
            .args(["-d", "-i", "key"])
            .arg(self.path("config/connections").join(format!("{name}.age")))
            .current_dir(self.0.path())
            .output()
            .unwrap();
        // It warns that the key isn't safe against quantum computers.
        good(&read);
        text(&read.stdout)
    }

    /// Makes a file by hand, for the user's own key.
    pub fn age(&self, name: &str, toml: &str) {
        fs::write(self.path("plain"), toml).unwrap();
        let made = Command::new("age")
            .args(["-a", "-R", "key.pub", "-o"])
            .arg(self.path("config/connections").join(name))
            .arg("plain")
            .current_dir(self.0.path())
            .output();
        good(&made.unwrap());
    }

    pub fn terminal(&self, arguments: &[&str]) -> Terminal {
        Terminal::start(self.command(arguments))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let mut stop = self.command(&["stop"]);
        stop.stdin(Stdio::null()).stdout(Stdio::null());
        let Ok(mut stop) = stop.stderr(Stdio::null()).spawn() else {
            return;
        };
        // The engine waits for an open window, and a test that has failed doesn't answer it.
        while let Ok(None) = stop.try_wait() {
            if self.path("state/presence.question").exists() {
                let _ = fs::write(self.path("state/presence.answer"), "cancel");
            }
            sleep(Duration::from_millis(20));
        }
    }
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Everything that a successful command prints.
pub fn good(output: &Output) -> String {
    let printed = text(&output.stdout) + &text(&output.stderr);
    assert!(output.status.success(), "{printed}");
    printed
}

pub fn bad(output: &Output) -> String {
    assert!(!output.status.success(), "{}", text(&output.stdout));
    text(&output.stderr)
}

pub fn add_server(home: &Home, name: &str, kind: &str, port: u16) {
    good(&home.add(
        name,
        &format!(
            "kind = \"{kind}\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
             user = \"querent\"\npassword = \"querent\"\n"
        ),
    ));
}

/// The rows that a statement returns, without its header.
pub fn sql(home: &Home, connection: &str, statement: &str) -> String {
    let output = home.run(&["run", connection, statement, "--yes"]);
    good(&output);
    let printed = text(&output.stdout);
    printed.lines().skip(1).collect::<Vec<_>>().join("\n")
}

pub fn unique(name: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("querent_{name}_{:x}", now.as_nanos() % 0xff_ffff_ffff)
}

/// Whether `QUERENT_TEST_SKIP` doesn't leave this database out. Only the workflow on GitHub sets it,
/// which has no Oracle.
pub fn is_there(kind: &str) -> bool {
    let skipped = std::env::var("QUERENT_TEST_SKIP").unwrap_or_default();
    !skipped.split(',').any(|skipped| skipped == kind)
}
