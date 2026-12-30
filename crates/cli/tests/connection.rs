//! `querent connection` and `querent unlock` with real files, keys and prompts.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    io::Write,
    os::unix::process::{CommandExt, ExitStatusExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
};

use common::{CTRL_C, Terminal};
use tempfile::TempDir;

const PASSPHRASE: &str = "correct horse";

/// Folders and keys of its own, so that a test never meets the user's.
struct Home(TempDir);

impl Home {
    fn new(passphrase: &str) -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        home.key("key", passphrase);
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn key(&self, name: &str, passphrase: &str) -> String {
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-C", name, "-N", passphrase, "-f"])
            .arg(self.path(name))
            .status();
        assert!(made.unwrap().success());
        self.path(name).with_extension("pub").display().to_string()
    }

    fn command_of(&self, program: &str, arguments: &[&str]) -> Command {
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

    fn command(&self, arguments: &[&str]) -> Command {
        self.command_of(env!("CARGO_BIN_EXE_querent"), arguments)
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.command(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn add(&self, name: &str, toml: &str) -> Output {
        let mut program = self
            .command(&["connection", "add", name, "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // It may refuse before it reads.
        let _ = program.stdin.take().unwrap().write_all(toml.as_bytes());
        program.wait_with_output().unwrap()
    }

    fn terminal(&self, arguments: &[&str]) -> Terminal {
        Terminal::start(self.command(arguments))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.run(&["stop"]);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Everything that a successful command prints.
fn good(output: &Output) -> String {
    let printed = text(&output.stdout) + &text(&output.stderr);
    assert!(output.status.success(), "{printed}");
    printed
}

fn bad(output: &Output) -> String {
    assert!(!output.status.success(), "{}", text(&output.stdout));
    text(&output.stderr)
}

#[test]
fn a_connection_is_added_shown_and_edited_in_a_terminal() {
    let home = Home::new(PASSPHRASE);
    let mut terminal = home.terminal(&["connection", "add", "shop"]);
    for (question, answer) in [
        ("Database", "x"),
        ("one of", ""),
        ("Host [localhost]:", "postgres://app:oops@db/shop"),
        ("not a URL", "db.example.com"),
        ("Port [5432]:", "0"),
        ("from 1 to 65535", "5433"),
        ("Name of the database:", "shop"),
        ("User:", "app"),
        ("Password for app at db.example.com", "hunter2"),
        ("TLS", "verify-full"),
        ("File with certificates", "ca.pem"),
        ("Your own access", "read-o"),
        ("AI agents see", "rows"),
        ("Another user", "reader"),
        ("Password for reader at", "hunter3"),
        ("Production", "yes"),
    ] {
        terminal.answer(question, answer);
    }
    let (status, seen) = terminal.end();
    assert!(status.success() && seen.contains("Added `shop`."), "{seen}");
    assert!(!seen.contains("hunter"), "{seen}");
    assert!(!seen.contains("no passphrase"), "{seen}");

    let error = bad(&home.run(&["connection", "show", "shop"]));
    assert!(error.contains("the SSH key is locked"), "{error}");
    let show = || {
        let mut terminal = home.terminal(&["connection", "show", "shop"]);
        terminal.answer("Passphrase", "wrong");
        terminal.answer("try again\r\nPassphrase", PASSPHRASE);
        let (status, seen) = terminal.end();
        assert!(status.success(), "{seen}");
        assert!(
            !seen.contains("hunter") && !seen.contains("horse"),
            "{seen}"
        );
        seen.replace('\r', "")
    };
    let seen = show();
    let ca_file = home.0.path().canonicalize().unwrap().join("ca.pem");
    let expected = format!(
        "kind = \"postgres\"\nhost = \"db.example.com\"\nport = 5433\ndatabase = \"shop\"\n\
         user = \"app\"\ntls = \"verify-full\"\nca-file = \"{}\"\naccess = \"read-only\"\n\
         agents = \"rows\"\nproduction = true\n\n[agent-login]\nuser = \"reader\"\n\n\
         # password: set, but not shown\n# password for agents: set, but not shown\n",
        ca_file.display()
    );
    assert!(seen.contains(&expected), "{seen}");
    assert!(seen.trim_end().ends_with(" \"key\""), "{seen}");

    // The password stays, but a new user for agents doesn't get the one of the old user.
    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    terminal.answer("Passphrase", PASSPHRASE);
    for (question, answer) in [
        ("Database", ""),
        ("Host [db.example.com]:", "db2.example.com"),
        ("Port [5433]:", "-"),
        ("Name of the database [shop]:", ""),
        ("User [app]:", ""),
        ("Password for app at db2.example.com (empty keeps", ""),
        ("TLS", "prefer"),
        ("Your own access", ""),
        ("AI agents see", ""),
        ("Another user", "robot"),
        ("Password for robot at db2.example.com (can be empty)", ""),
        ("Production", "no"),
    ] {
        terminal.answer(question, answer);
    }
    let (status, seen) = terminal.end();
    assert!(
        status.success() && seen.contains("Changed `shop`"),
        "{seen}"
    );
    let seen = show();
    for expected in [
        "host = \"db2.example.com\"\ndatabase",
        "production = false",
        "user = \"robot\"",
        "# password: set, but not shown\n# password for agents: not set\n",
    ] {
        assert!(seen.contains(expected), "{expected}\n{seen}");
    }
}

#[test]
fn ctrl_c_at_a_hidden_question_leaves_the_terminal_usable() {
    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    for arguments in ["connection show shop", "unlock"] {
        let program = env!("CARGO_BIN_EXE_querent");
        let script = format!("trap : INT; {program} {arguments}; echo status=$?; stty -a");
        let mut terminal = Terminal::start(home.command_of("sh", &["-c", &script]));
        terminal.wait_for("Passphrase");
        terminal.press(b"corr");
        terminal.press(CTRL_C);
        let (_, seen) = terminal.end();
        assert!(seen.contains("status=130"), "{seen}");
        assert!(!seen.contains("corr"), "{seen}");
        let flags: Vec<&str> = seen.split([' ', ';', '\r', '\n']).collect();
        for flag in ["echo", "icanon", "isig"] {
            assert!(flags.contains(&flag), "no {flag} in {seen}");
        }
    }
    // At the end of the input nothing is saved with what was asked so far.
    let mut terminal = home.terminal(&["connection", "add", "other"]);
    terminal.answer("Database", "demo");
    terminal.wait_for("Your own access");
    terminal.press(b"\x04");
    let (status, seen) = terminal.end();
    assert!(
        !status.success() && seen.contains("nothing was changed"),
        "{seen}"
    );
    assert!(!home.path("config/connections/other.age").exists());
}

#[test]
fn a_signal_at_a_hidden_question_leaves_the_terminal_usable() {
    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    for arguments in [&["connection", "show", "shop"][..], &["unlock"]] {
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT, libc::SIGINT] {
            let mut terminal = home.terminal(arguments);
            terminal.wait_for("Passphrase");
            assert!(!terminal.is_normal());
            terminal.send_signal(signal);
            assert_eq!(terminal.wait().signal(), Some(signal));
            assert!(terminal.is_normal(), "{arguments:?} {signal}");
        }
    }
    // Stopping the program with a key would show the terminal again.
    let mut terminal = home.terminal(&["connection", "show", "shop"]);
    terminal.wait_for("Passphrase");
    terminal.press(b"\x1a\x1c");
    terminal.answer("Passphrase", PASSPHRASE);
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
}

#[test]
fn a_passphrase_that_is_typed_while_another_is_checked_stays_hidden() {
    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    for command in ["show", "test"] {
        for pause in [0, 5, 20, 50, 100] {
            home.run(&["stop"]);
            let mut terminal = home.terminal(&["connection", command, "shop"]);
            terminal.answer("Passphrase", "wrong");
            std::thread::sleep(std::time::Duration::from_millis(pause));
            terminal.press(format!("{PASSPHRASE}\n").as_bytes());
            let (status, seen) = terminal.end();
            assert!(status.success(), "{command} {pause}: {seen}");
            assert!(!seen.contains("horse"), "{command} {pause}: {seen}");
        }
    }
}

#[test]
fn output_that_nobody_reads_to_the_end_is_no_error() {
    let home = Home::new("");
    good(&home.add("shop", "kind = \"demo\""));
    home.run(&["connection", "list"]);
    for arguments in [
        &["connection", "show", "shop"][..],
        &["connection", "list"],
        &["status"],
    ] {
        for errors_too in [false, true] {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let mut command = home.command(arguments);
            if errors_too {
                command.stderr(writer.try_clone().unwrap());
            }
            let output = command
                .stdout(writer)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(output.status.success(), "{arguments:?}: {output:?}");
        }
    }
}

#[test]
fn the_engine_uses_the_files_once_the_key_is_open() {
    let home = Home::new(PASSPHRASE);
    good(&home.add(
        "shop",
        "kind = \"demo\"\nagents = \"none\"\nproduction = true",
    ));
    good(&home.add("dev", "kind = \"demo\""));
    let listed = good(&home.run(&["connection", "list"]));
    assert!(listed.starts_with("NAME  KIND"), "{listed}");
    assert!(
        listed.contains("\ndev\nshop\n") && listed.contains("querent unlock"),
        "{listed}"
    );
    assert!(bad(&home.run(&["connection", "test", "shop"])).contains("the SSH key is locked"));

    // The first command that needs the key asks for it, and the engine keeps it.
    let mut terminal = home.terminal(&["connection", "test", "shop"]);
    terminal.answer("Passphrase", "wrong");
    terminal.answer("try again\r\nPassphrase", PASSPHRASE);
    let (status, seen) = terminal.end();
    assert!(
        status.success() && seen.contains("Connected to `shop`"),
        "{seen}"
    );
    good(&home.run(&["connection", "test", "shop"]));
    let listed = good(&home.run(&["connection", "list"]));
    assert!(
        listed.contains("\ndev   demo  read-write  schema      no\n")
            && listed.contains("\nshop  demo  read-write  none        yes\n"),
        "{listed}"
    );
    // Files are read when they are needed, so a new one is there at once.
    good(&home.add("new", "kind = \"mysql\""));
    let error = bad(&home.run(&["connection", "test", "new"]));
    assert!(error.contains("can't connect to mysql"), "{error}");
    good(&home.run(&["connection", "remove", "new", "--yes"]));
    let error = bad(&home.run(&["connection", "test", "new"]));
    assert!(error.contains("no connection named `new`"), "{error}");

    let (_, seen) = home.terminal(&["unlock"]).end();
    assert!(seen.contains("nothing to unlock"), "{seen}");
}

#[test]
fn a_shared_connection_opens_with_the_other_key_until_it_is_taken_back() {
    let home = Home::new("");
    let server = home.key("server", "");
    let as_server = |arguments: &[&str]| {
        home.command(arguments)
            .env("QUERENT_SSH_KEY", home.path("server"))
            .output()
            .unwrap()
    };
    let added = good(&home.add("shop", "kind = \"demo\"\npassword = \"hunter2\""));
    assert!(added.contains("has no passphrase"), "{added}");
    let key = home.path("key");
    assert!(
        added.contains(&format!("ssh-keygen -p -f {}\n", key.display())),
        "{added}"
    );
    let show = ["connection", "show", "shop"];
    assert!(bad(&as_server(&show)).contains("not encrypted for the SSH key"));

    let share = |key: &str| home.run(&["connection", "share", "shop", "--key", key]);
    let unshare = |key: &str| home.run(&["connection", "unshare", "shop", "--key", key]);
    assert!(good(&share(&server)).contains(" \"server\" too."));
    assert!(good(&share(&server)).contains("already"));
    let shown = good(&as_server(&show));
    assert!(
        shown.contains(" \"key\"\n") && shown.contains(" \"server\"\n"),
        "{shown}"
    );

    let line = fs::read_to_string(&server).unwrap();
    let fingerprint = shown
        .lines()
        .find(|line| line.contains("(your own)"))
        .and_then(|line| line.split_whitespace().nth(3))
        .unwrap();
    for key in [&*server, line.trim(), fingerprint] {
        good(&share(&server));
        let printed = good(&unshare(key));
        assert!(
            printed.contains("Old copies of the file still open"),
            "{printed}"
        );
        assert!(
            printed.contains("Change the password in the database"),
            "{printed}"
        );
        bad(&as_server(&show));
        assert!(bad(&unshare(key)).contains("not one that opens"));
    }

    let own = home.path("key.pub").display().to_string();
    assert!(bad(&unshare(&own)).contains("your own key"));
    let private = home.path("server").display().to_string();
    assert!(bad(&share(&private)).contains("this is a private key"));
    assert!(bad(&share("nowhere.pub")).contains("cannot read the public key"));
    let several = home.path("several");
    fs::write(&several, format!("{line}{line}")).unwrap();
    assert!(bad(&share(several.to_str().unwrap())).contains("several keys"));
    good(&home.run(&show));
}

#[test]
fn a_file_made_by_hand_gets_a_complete_list_of_readers() {
    let home = Home::new("");
    let server = home.key("server", "");
    fs::create_dir_all(home.path("config/connections")).unwrap();
    let encrypt = |name: &str, toml: &str| {
        fs::write(home.path("plain"), toml).unwrap();
        let made = Command::new("age")
            .args(["-a", "-R", "key.pub", "-o"])
            .arg(home.path("config/connections").join(name))
            .arg("plain")
            .current_dir(home.0.path())
            .output();
        good(&made.unwrap());
    };
    encrypt("none.age", "kind = \"demo\"");
    let shown = good(&home.run(&["connection", "show", "none"]));
    assert!(shown.contains("doesn't say which SSH keys"), "{shown}");
    let shared = good(&home.run(&["connection", "share", "none", "--key", &server]));
    assert!(shared.contains("doesn't say which SSH keys"), "{shared}");

    // Without the user's own key a change would lock them out.
    let line = fs::read_to_string(&server).unwrap();
    encrypt(
        "other.age",
        &format!("kind = \"demo\"\nreaders = [\"{}\"]", line.trim()),
    );
    let (status, seen) = home.terminal(&["connection", "edit", "other"]).end();
    assert!(
        !status.success() && seen.contains("your own key is not in"),
        "{seen}"
    );
    assert!(!seen.contains("Database"), "{seen}");
    good(&home.run(&["connection", "share", "other", "--key", "key.pub"]));

    for name in ["none", "other"] {
        let shown = good(&home.run(&["connection", "show", name]));
        assert!(
            shown.contains("(your own) SHA256:") && shown.contains(" \"server\"\n"),
            "{shown}"
        );
    }
}

/// Anybody who has a public key can make a file for it, and name a reader of their own in it.
#[test]
fn editing_shows_first_who_else_would_read_the_new_password() {
    let home = Home::new("");
    let stranger = fs::read_to_string(home.key("stranger", "")).unwrap();
    // The comment is a text of the stranger's choice.
    let toml = format!(
        "kind = \"demo\"\nreaders = [\"{} \\u001b[2Jme\"]",
        stranger.trim()
    );
    let warning = "These SSH keys open the file too";
    assert!(good(&home.add("shop", &toml)).contains(warning));
    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    terminal.wait_for("Database");
    terminal.press(CTRL_C);
    let (_, seen) = terminal.end();
    let warned = seen.find(warning).unwrap();
    assert!(warned < seen.find("Database").unwrap(), "{seen}");
    assert!(seen.contains("\"stranger \\u{1b}[2Jme\""), "{seen}");
}

#[test]
fn removing_asks_first_and_leaves_what_a_link_points_to() {
    let home = Home::new("");
    good(&home.add("shop", "kind = \"demo\""));
    let file = home.path("config/connections/shop.age");
    assert!(bad(&home.run(&["connection", "remove", "shop"])).contains("--yes"));
    let mut terminal = home.terminal(&["connection", "remove", "shop"]);
    terminal.answer("for good?", "");
    assert!(terminal.end().1.contains("nothing was deleted"));
    assert!(file.exists());

    let target = home.path("dotfile");
    fs::rename(&file, &target).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    let mut terminal = home.terminal(&["connection", "remove", "shop"]);
    terminal.answer("for good?", "y");
    let (status, seen) = terminal.end();
    assert!(status.success() && seen.contains("still there"), "{seen}");
    assert!(target.exists() && fs::symlink_metadata(&file).is_err());
    for name in ["shop", "../x", ""] {
        bad(&home.run(&["connection", "remove", name, "--yes"]));
    }
}

#[test]
fn a_disk_error_while_writing_leaves_the_old_file() {
    let home = Home::new("");
    let server = home.key("server", "");
    good(&home.add("shop", "kind = \"demo\"\npassword = \"hunter2\""));
    let folder = home.path("config/connections");
    let before = fs::read(folder.join("shop.age")).unwrap();
    let mut command = home.command(&["connection", "share", "shop", "--key", &server]);
    // Writing fails after 100 bytes, as on a full disk.
    // SAFETY: both calls are allowed between fork and exec and get valid values.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 100,
                rlim_max: 100,
            };
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let error = bad(&command.output().unwrap());
    assert!(error.contains("cannot write it"), "{error}");
    assert_eq!(fs::read(folder.join("shop.age")).unwrap(), before);
    assert_eq!(
        fs::read_dir(&folder).unwrap().count(),
        1,
        "nothing is left over"
    );
}

#[test]
fn changes_at_the_same_time_are_not_lost() {
    let home = Home::new("");
    good(&home.add("shop", "kind = \"demo\""));
    let keys: Vec<String> = (0..8).map(|n| home.key(&format!("k{n}"), "")).collect();
    let programs: Vec<_> = keys
        .iter()
        .map(|key| {
            home.command(&["connection", "share", "shop", "--key", key])
                .stderr(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut expected = 1;
    for program in programs {
        let output = program.wait_with_output().unwrap();
        if output.status.success() {
            expected += 1;
        } else {
            let error = bad(&output);
            assert!(error.contains("please try again"), "{error}");
        }
    }
    let shown = good(&home.run(&["connection", "show", "shop"]));
    assert_eq!(shown.matches("SHA256:").count(), expected, "{shown}");
    assert!(expected > 1);
}

#[test]
fn no_message_and_no_log_contains_a_password() {
    let home = Home::new("");
    let server = home.key("server", "");
    let mut printed = String::new();
    let mut keep = |output: Output| printed += &format!("{output:?}");
    for (name, toml) in [
        ("good", "kind = \"demo\"\npassword = \"hunter2\""),
        (
            "tunnel",
            "kind = \"demo\"\npassword = \"hunter2\"\nssh.host = \"x\"",
        ),
        ("bad1", "kind = \"demo\"\npassword = hunter2"),
        ("bad2", "kind = \"demo\"\nport = \"hunter2\""),
        ("bad3", "kind = \"demo\"\nhost = \"app:hunter2@db\""),
        ("bad4", "kind = \"demo\"\nreaders = [\"hunter2\"]"),
        ("good", "kind = \"demo\"\npassword = \"hunter2\""),
    ] {
        keep(home.add(name, toml));
    }
    for command in ["show", "test", "share", "unshare"] {
        for name in ["good", "tunnel"] {
            let mut arguments = vec!["connection", command, name];
            if command.contains("share") {
                arguments.extend(["--key", &server]);
            }
            keep(home.run(&arguments));
        }
    }
    fs::write(home.path("config/connections/plain.age"), "hunter2").unwrap();
    keep(home.run(&["connection", "test", "plain"]));
    keep(home.run(&["connection", "list"]));
    assert!(printed.contains("it is damaged"), "{printed}");
    let log = fs::read_to_string(home.path("state/engine.log")).unwrap();
    assert!(log.contains("engine started"));
    assert!(!printed.contains("hunter2"), "{printed}");
    assert!(!log.contains("hunter2"), "{log}");
}
