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
        // Some systems let the group write to new files, and Querent refuses such files.
        // SAFETY: this only changes a number of the process, to the same value in every test.
        unsafe { libc::umask(0o022) };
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
        self.command_of(common::person(), arguments)
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.command(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn add(&self, name: &str, toml: &str) -> Output {
        self.run_with(&["connection", "add", name, "--stdin"], toml)
    }

    fn run_with(&self, arguments: &[&str], stdin: &str) -> Output {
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
    fn plain(&self, name: &str) -> String {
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
    fn age(&self, name: &str, toml: &str) {
        fs::write(self.path("plain"), toml).unwrap();
        let made = Command::new("age")
            .args(["-a", "-R", "key.pub", "-o"])
            .arg(self.path("config/connections").join(name))
            .arg("plain")
            .current_dir(self.0.path())
            .output();
        good(&made.unwrap());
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
        ("SSH server", ""),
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
    assert!(seen.contains("some data is part of a schema"), "{seen}");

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
        "name = \"shop\"\nkind = \"postgres\"\nhost = \"db.example.com\"\nport = 5433\n\
         database = \"shop\"\nuser = \"app\"\n# password: set, but not shown\n\
         tls = \"verify-full\"\nca-file = \"{}\"\naccess = \"read-only\"\n\
         agents = \"rows\"\nproduction = true\n\n\
         [agent-login]\nuser = \"reader\"\n# password: set, but not shown\n",
        ca_file.display()
    );
    assert!(seen.contains(&expected), "{seen}");
    assert!(seen.trim_end().ends_with(" \"key\""), "{seen}");

    // The password stays, but a new user for agents doesn't get the one of the old user.
    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    terminal.answer("Passphrase", PASSPHRASE);
    for (question, answer) in [
        ("Is all of this right?", "y"),
        ("Database", ""),
        ("SSH server", ""),
        ("Host [db.example.com]:", "db2.example.com"),
        ("Port [5433]:", "-"),
        ("Name of the database [shop]:", ""),
        ("User [app]:", ""),
        ("Password for app at db2.example.com (Enter keeps", ""),
        ("TLS", "prefer"),
        ("File with certificates", "-"),
        ("Your own access", ""),
        ("AI agents see", ""),
        ("Another user", "robot"),
        (
            "Password for robot at db2.example.com (Enter or `-` for none)",
            "",
        ),
        ("Production", "no"),
    ] {
        terminal.answer(question, answer);
    }
    let (status, seen) = terminal.end();
    assert!(
        status.success()
            && seen.contains("Changed `shop`: host, port, tls, ca-file, production, agent-login.")
            && seen.contains("The password was kept. The password for AI agents was removed."),
        "{seen}"
    );
    let seen = show();
    for expected in [
        "host = \"db2.example.com\"\ndatabase",
        "production = false",
        "user = \"app\"\n# password: set, but not shown\n",
        "user = \"robot\"\n# password: not set\n",
    ] {
        assert!(seen.contains(expected), "{expected}\n{seen}");
    }
}

#[test]
fn ctrl_c_at_a_hidden_question_leaves_the_terminal_usable() {
    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    for arguments in ["connection show shop", "unlock"] {
        let program = common::person();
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
    // The driver answers, so the engine has read the file.
    assert!(error.contains("has no `user`"), "{error}");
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

    let share = |key: &str| home.run(&["connection", "share", "shop", "--yes", "--key", key]);
    let unshare = |key: &str| home.run(&["connection", "unshare", "shop", "--key", key]);
    // Every change says who can open the file now.
    let list = |printed: &str| {
        let start = printed.find("These SSH keys open `shop`:").unwrap();
        printed[start..].matches("SHA256:").count()
    };
    let shared = good(&share(&server));
    assert!(shared.contains("Shared `shop` with SHA256:"), "{shared}");
    assert_eq!(list(&shared), 2, "{shared}");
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
        assert_eq!(list(&printed), 1, "{printed}");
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
    // As in `--key=~/server.pub`, which a shell leaves alone.
    let mut command = home.command(&["connection", "share", "shop", "--yes", "--key=~/server.pub"]);
    good(&command.env("HOME", home.0.path()).output().unwrap());
    let private = home.path("server").display().to_string();
    assert!(bad(&share(&private)).contains("this is a private key"));
    assert!(bad(&share("nowhere.pub")).contains("cannot read the file with the public key"));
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
    home.age("none.age", "kind = \"demo\"");
    let shown = good(&home.run(&["connection", "show", "none"]));
    assert!(shown.contains("doesn't say which SSH keys"), "{shown}");
    let shared = good(&home.run(&["connection", "share", "none", "--yes", "--key", &server]));
    assert!(shared.contains("doesn't say which SSH keys"), "{shared}");

    // Without the user's own key a change would lock them out.
    let line = fs::read_to_string(&server).unwrap();
    home.age(
        "other.age",
        &format!("kind = \"demo\"\nreaders = [\"{}\"]", line.trim()),
    );
    let (status, seen) = home.terminal(&["connection", "edit", "other"]).end();
    assert!(
        !status.success() && seen.contains("your own key is not in"),
        "{seen}"
    );
    assert!(!seen.contains("Database"), "{seen}");
    good(&home.run(&["connection", "share", "other", "--yes", "--key", "key.pub"]));

    for name in ["none", "other"] {
        let shown = good(&home.run(&["connection", "show", name]));
        assert!(
            shown.contains("(your own) SHA256:") && shown.contains(" \"server\"\n"),
            "{shown}"
        );
    }
}

/// Somebody who can write into the folder has copied one connection over another.
#[test]
fn an_exchanged_file_is_not_shared_or_used() {
    let home = Home::new("");
    let server = home.key("server", "");
    good(&home.add("prod", "kind = \"demo\"\npassword = \"hunter2\""));
    good(&home.add("dev", "kind = \"demo\""));
    let folder = home.path("config/connections");
    fs::copy(folder.join("prod.age"), folder.join("dev.age")).unwrap();
    for arguments in [
        &["share", "dev", "--yes", "--key", &server][..],
        &["unshare", "dev", "--key", &server],
        &["show", "dev"],
        &["test", "dev"],
        &["rename", "dev", "x"],
    ] {
        let arguments = [&["connection"], arguments].concat();
        let error = bad(&home.run(&arguments));
        assert!(
            error.contains("the connection `prod`, not `dev`"),
            "{error}"
        );
    }
    let (_, seen) = home.terminal(&["connection", "edit", "dev"]).end();
    assert!(seen.contains("the connection `prod`, not `dev`"), "{seen}");

    good(&home.run(&["connection", "remove", "dev", "--yes"]));
    let renamed = good(&home.run(&["connection", "rename", "prod", "dev"]));
    assert!(renamed.contains("`prod` is now `dev`"), "{renamed}");
    good(&home.run(&["connection", "test", "dev"]));
    let error = bad(&home.run(&["connection", "test", "prod"]));
    assert!(error.contains("no connection named `prod`"), "{error}");
    // A text for `add` can have a name too, but no other one.
    let error = bad(&home.add("x", "kind = \"demo\"\nname = \"y\""));
    assert!(error.contains("`y`"), "{error}");
}

#[test]
fn sharing_shows_what_it_hands_out_and_asks() {
    let home = Home::new("");
    let server = home.key("server", "");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nhost = \"db.example.com\"\ndatabase = \"orders\"\nuser = \"app\"",
    ));
    let file = home.path("config/connections/shop.age");
    let before = fs::read(&file).unwrap();
    let share = ["connection", "share", "shop", "--key", &server];
    assert!(bad(&home.run(&share)).contains("--yes"));
    for answer in ["", "n"] {
        let mut terminal = home.terminal(&share);
        terminal.answer("with its passwords?", answer);
        let (status, seen) = terminal.end();
        assert!(
            !status.success() && seen.contains("nothing was changed"),
            "{seen}"
        );
        for expected in [
            "kind = \"postgres\"",
            "host = \"db.example.com\"",
            "database = \"orders\"",
            "user = \"app\"",
            "(your own) SHA256:",
            "\"server\"",
        ] {
            assert!(seen.contains(expected), "{expected}: {seen}");
        }
        assert_eq!(fs::read(&file).unwrap(), before);
    }
    let mut terminal = home.terminal(&share);
    terminal.answer("with its passwords?", "y");
    assert!(terminal.end().0.success());
    assert_ne!(fs::read(&file).unwrap(), before);
}

/// The one who was removed puts the old file back and waits for the new password.
#[test]
fn a_restored_file_does_not_get_the_new_password_without_a_yes() {
    let home = Home::new("");
    // The comment is a text of the other one's choice.
    let server = home.key("server", "");
    let line = fs::read_to_string(&server).unwrap();
    let line = line.replace(" server", " (your own) \u{1b}[2J\" server");
    good(&home.add("shop", "kind = \"demo\"\npassword = \"hunter2\""));
    good(&home.run(&["connection", "share", "shop", "--yes", "--key", line.trim()]));
    let file = home.path("config/connections/shop.age");
    let old = fs::read(&file).unwrap();
    let edit = ["connection", "edit", "shop"];
    good(&home.run(&["connection", "unshare", "shop", "--key", &server]));
    fs::write(&file, &old).unwrap();

    for answer in ["", "n"] {
        let mut terminal = home.terminal(&edit);
        terminal.answer("Is all of this right?", answer);
        let (status, seen) = terminal.end();
        assert!(!status.success(), "{seen}");
        assert!(!seen.contains("Database"), "{seen}");
        assert!(seen.contains("brought back an old file"), "{seen}");
        assert!(seen.contains("querent connection unshare shop"), "{seen}");
        // Only one key is marked, and the comment of the other can't look like the mark.
        assert_eq!(seen.matches("  (your own) SHA256:").count(), 1, "{seen}");
        assert!(
            seen.contains(" \"(your own) \\u{1b}[2J\\\" server\""),
            "{seen}"
        );
        assert_eq!(fs::read(&file).unwrap(), old);
    }
    // With a yes it goes on, and without others there is no question.
    let mut terminal = home.terminal(&edit);
    terminal.answer("Is all of this right?", "y");
    terminal.wait_for("Database");
    terminal.press(CTRL_C);
    terminal.end();
    good(&home.run(&["connection", "unshare", "shop", "--key", &server]));
    let mut terminal = home.terminal(&edit);
    terminal.wait_for("Database");
    terminal.press(CTRL_C);
    assert!(!terminal.end().1.contains("right?"));
}

#[test]
fn editing_shows_values_that_it_does_not_ask_for() {
    let home = Home::new("");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nagents = \"none\"\nca-file = \"/evil.pem\"\n\
         options.hostaddr = \"hunter2\"\nssh.host = \"jump.example.com\"",
    ));
    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    terminal.answer("Is all of this right?", "");
    let (status, seen) = terminal.end();
    assert!(!status.success() && !seen.contains("Database ("), "{seen}");
    let before = &seen[..seen.find("Is all of this right?").unwrap()];
    for expected in [
        "ca-file = \"/evil.pem\"",
        "ssh.host = \"jump.example.com\"",
        "\"hostaddr\"",
        // The way out has to lead somewhere.
        "`querent connection edit shop --stdin`",
    ] {
        assert!(before.contains(expected), "{expected}: {seen}");
    }
    assert!(!seen.contains("hunter2"), "{seen}");
    // Each of them decides where the password goes.
    for value in ["ssh.host = \"x\"", "options.x = \"y\"", "ca-file = \"/x\""] {
        good(&home.run(&["connection", "remove", "shop", "--yes"]));
        good(&home.add("shop", &format!("kind = \"demo\"\n{value}")));
        let mut terminal = home.terminal(&["connection", "edit", "shop"]);
        terminal.answer("Is all of this right?", "n");
        assert!(!terminal.end().0.success());
    }
}

/// Answers all questions for a PostgreSQL server with Enter, except these.
fn edit(home: &Home, name: &str, answers: &[(&str, &str)]) -> String {
    let mut terminal = home.terminal(&["connection", "edit", name]);
    for question in [
        "Database (",
        "SSH server",
        "Host",
        "Port",
        "Name of the database",
        "User",
        "Password for app",
        "TLS",
        "Your own access",
        "AI agents see",
        "Another user",
        "Password for reader",
        "Production",
    ] {
        let answer = answers.iter().find(|(at, _)| question.starts_with(at));
        terminal.answer(question, answer.map_or("", |(_, answer)| answer));
    }
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert!(!seen.contains("hunter"), "{seen}");
    seen
}

#[test]
fn a_dash_removes_a_password_and_edit_tells_what_became_of_each() {
    let home = Home::new("");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nhost = \"db\"\nuser = \"app\"\npassword = \"hunter2\"\n\
         agent-login = { user = \"reader\", password = \"hunter3\" }",
    ));
    let seen = edit(&home, "shop", &[("Port", "5433")]);
    assert!(seen.contains("`-` removes it"), "{seen}");
    assert!(
        seen.contains("The password was kept. The password for AI agents was kept."),
        "{seen}"
    );
    let seen = edit(
        &home,
        "shop",
        &[
            ("Password for app", "-"),
            ("Password for reader", "hunter4"),
        ],
    );
    assert!(
        seen.contains("The password was removed. The password for AI agents was changed."),
        "{seen}"
    );
    let plain = home.plain("shop");
    assert!(
        plain.contains("hunter4") && plain.matches("password").count() == 1,
        "{plain}"
    );
    let seen = edit(&home, "shop", &[("Password for app", "hunter5")]);
    assert!(seen.contains("The password was added."), "{seen}");
}

#[test]
fn an_ssh_server_can_be_typed_as_after_the_command() {
    let home = Home::new(PASSPHRASE);
    let mut terminal = home.terminal(&["connection", "add", "shop"]);
    for (question, answer) in [
        ("Database", ""),
        ("SSH server", "-oProxyCommand=x@y"),
        ("SSH server", "me@jump:2222"),
        ("SSH port, if not the usual one [2222]", ""),
        ("SSH user, if not the usual one [me]", ""),
        ("Host, as the SSH server sees it [localhost]", ""),
        ("Port", ""),
        ("Name", ""),
        ("User", "app"),
        ("Password for app at localhost behind jump", ""),
    ] {
        terminal.answer(question, answer);
    }
    terminal.press(CTRL_C);
    terminal.end();

    let output = home.add(
        "other",
        "kind = \"postgres\"\n[ssh]\nhost = \"me@jump:2222\"",
    );
    let seen = String::from_utf8(output.stderr.clone()).unwrap();
    good(&output);
    let expected = "The SSH server is `jump`, port 2222, user `me`.";
    assert!(seen.contains(expected), "{seen}");
}

#[test]
fn a_password_does_not_move_to_a_machine_behind_another_ssh_server() {
    let home = Home::new("");
    let profile = |ssh: &str, password: &str| {
        format!(
            "kind = \"postgres\"\nhost = \"localhost\"\nuser = \"app\"\n{password}\n\
             agent-login = {{ user = \"reader\" }}\nssh.host = \"{ssh}\""
        )
    };
    let secret = "password = \"hunter2\"";
    let first = profile("jump", secret).replace("\"reader\"", "\"reader\", password = \"hunter3\"");
    good(&home.add("shop", &first));

    let edit = |toml: &str, more: &[&str]| {
        let arguments = [&["connection", "edit", "shop", "--stdin"], more].concat();
        home.run_with(&arguments, toml)
    };
    // The file names an SSH server, so it always needs --yes for that. Without one it doesn't.
    good(&home.run_with(
        &["connection", "add", "near", "--stdin"],
        &first.replace("ssh.host = \"jump\"", ""),
    ));
    let near = ["connection", "edit", "near", "--stdin"];
    let error = bad(&home.run_with(&near, &profile("other", "")));
    assert!(
        error.contains("another machine") && error.contains("the password"),
        "{error}"
    );
    assert!(home.plain("near").contains("hunter2") && !home.plain("near").contains("other"));
    good(&edit(&profile("other", ""), &["--yes"]));
    assert!(home.plain("shop").contains("hunter2"));

    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    for (question, answer) in [
        ("Is all of this right?", "y"),
        ("Database", ""),
        ("SSH server", "third"),
        ("SSH port", ""),
        ("SSH user", ""),
        ("Host", ""),
        ("Port", ""),
        ("Name", ""),
        ("User", ""),
        (
            "Password for app at localhost behind third (Enter or `-` for none)",
            "",
        ),
        ("TLS", ""),
        ("Your own", ""),
        ("AI agents see", ""),
        ("Another user", ""),
        (
            "Password for reader at localhost behind third (Enter or `-` for none)",
            "",
        ),
        ("Production", ""),
    ] {
        terminal.answer(question, answer);
    }
    let (status, seen) = terminal.end();
    assert!(
        status.success() && seen.contains("type the password again"),
        "{seen}"
    );
    assert!(!home.plain("shop").contains("hunter"));
}

#[test]
fn redis_is_asked_for_a_number_and_a_missing_sqlite_file_is_mentioned() {
    let home = Home::new("");
    let mut terminal = home.terminal(&["connection", "add", "cache"]);
    for (question, answer) in [
        ("Database (", "redis"),
        ("SSH server", ""),
        ("Host", ""),
        ("Port [6379]:", ""),
        ("Number of the database [0]:", "shop"),
        ("is a number", "3"),
        ("User:", ""),
        ("Password", ""),
        ("TLS", ""),
        ("Your own access", ""),
        ("AI agents see", "none"),
        ("Production", ""),
    ] {
        terminal.answer(question, answer);
    }
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert!(seen.contains("names of keys begin"), "{seen}");
    assert!(home.plain("cache").contains("database = \"3\""));

    let mut terminal = home.terminal(&["connection", "add", "lite"]);
    terminal.answer("Database (", "sqlite");
    terminal.answer("File:", "nowhere.db");
    terminal.wait_for("There is no file");
    terminal.press(CTRL_C);
    terminal.end();
}

#[test]
fn nobody_answers_questions_for_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    let folder = home.path("config/connections");
    let refused = |arguments: &[&str], expected: &str| {
        let (status, seen) = home.terminal(&[&["connection"], arguments].concat()).end();
        assert!(!status.success() && seen.contains(expected), "{seen}");
        assert!(
            !seen.contains("Database") && !seen.contains("Passphrase"),
            "{seen}"
        );
    };
    refused(&["add", "my shop"], "a name has only");
    refused(&["add", "shop"], "already a connection");
    refused(&["rename", "shop", "a b"], "a name has only");
    refused(&["rename", "shop", "shop"], "already a connection");
    let close = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
    close(0o500);
    refused(&["add", "new"], "cannot write into the folder");
    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    terminal.answer("Passphrase", PASSPHRASE);
    let (_, seen) = terminal.end();
    assert!(seen.contains("cannot write into the folder"), "{seen}");
    assert!(!seen.contains("Database"), "{seen}");
    close(0o777);
    refused(&["add", "new"], "other users can write to");
    close(0o700);

    let mut terminal = home.terminal(&["connection", "add", "lite"]);
    terminal.answer("Database", "sqlite");
    terminal.answer("File:", "");
    terminal.answer("needs an answer", "-");
    terminal.answer("needs an answer", "shop.db");
    terminal.wait_for("Your own access");
    terminal.press(CTRL_C);
    terminal.end();
}

#[test]
fn a_text_replaces_a_connection_and_keeps_what_it_cannot_know() {
    let home = Home::new("");
    let server = home.key("server", "");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nhost = \"db\"\nport = 1\nuser = \"app\"\npassword = \"hunter2\"\n\
         options = { application_name = \"x\", sslpassword = \"hunter3\" }",
    ));
    good(&home.run(&["connection", "share", "shop", "--yes", "--key", &server]));
    let edit = |toml: &str, yes: bool| {
        let arguments = ["connection", "edit", "shop", "--stdin", "--yes"];
        home.run_with(&arguments[..4 + usize::from(yes)], toml)
    };
    // The way of a user: change what `show` prints.
    let shown = text(&home.run(&["connection", "show", "shop"]).stdout);
    let wanted = shown.replace("port = 1\n", "") + "\n[ssh]\nhost = \"jump\"\n";
    let error = bad(&edit(&wanted, false));
    assert!(
        error.contains("Say --yes") && error.contains("\"server\"") && error.contains("sslpass"),
        "{error}"
    );
    let printed = good(&edit(&wanted, true));
    assert!(printed.contains("Changed `shop`: port, ssh."), "{printed}");
    assert!(
        printed.contains(
            "doesn't mention it: the password, the option \"application_name\", the option \"sslpassword\""
        ),
        "{printed}"
    );
    assert!(!printed.contains("hunter"), "{printed}");
    let plain = home.plain("shop");
    for expected in ["hunter2", "hunter3", "jump", "\"x\""] {
        assert!(plain.contains(expected), "{expected}: {plain}");
    }
    assert_eq!(plain.matches("ssh-ed25519").count(), 2, "{plain}");
    assert!(!plain.contains("port"), "{plain}");
    assert!(good(&edit(&plain, true)).contains("Nothing has changed"));

    good(&edit(
        "kind = \"postgres\"\npassword = \"\"\noptions.sslpassword = \"\"",
        true,
    ));
    let plain = home.plain("shop");
    assert!(
        !plain.contains("hunter") && plain.contains("application_name"),
        "{plain}"
    );
    for (toml, expected) in [
        ("kind = \"demo\"\nname = \"x\"", "not `shop`"),
        (
            "kind = \"demo\"\nuser = \"ap\\u001B[Dp\"",
            "`user` contains a control",
        ),
        ("kind = hunter2", "line 1"),
    ] {
        let error = bad(&edit(toml, true));
        assert!(error.contains(expected), "{error}");
    }
    let own = fs::read_to_string(home.path("key.pub")).unwrap();
    let toml = format!("kind = \"demo\"\nreaders = [\"{}\"]", own.trim());
    assert!(bad(&edit(&toml, true)).contains("who can open"));
    assert_eq!(home.plain("shop"), plain);
}

/// Stdin holds the text, so the passphrase comes from the terminal itself.
#[test]
fn a_locked_connection_can_be_replaced_too() {
    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    let program = common::person();
    let script = format!(
        "printf 'kind = \"demo\"\\nproduction = true' | {program} connection edit shop --stdin"
    );
    let mut terminal = Terminal::start(home.command_of("sh", &["-c", &script]));
    terminal.answer("Passphrase", PASSPHRASE);
    let (status, seen) = terminal.end();
    assert!(
        status.success() && seen.contains("Changed `shop`: production."),
        "{seen}"
    );
}

#[test]
fn keys_that_are_no_text_do_not_end_up_in_a_value() {
    let home = Home::new("");
    let mut terminal = home.terminal(&["connection", "add", "shop"]);
    for (question, answer) in [
        ("Database", ""),
        ("SSH server", ""),
        ("Host", "d\u{1b}[Db"),
        ("arrow key. Please type it again", "db"),
        ("Port", ""),
        ("Name of the database", "x\u{1b}[A"),
        ("arrow key. Please type it again", "orders"),
    ] {
        terminal.answer(question, answer);
    }
    terminal.wait_for("User");
    terminal.press(b"b\xfccher\n");
    terminal.answer("not UTF-8 text", "app");
    terminal.wait_for("Password for app");
    terminal.press(b"b\xfccher\n");
    terminal.answer("not UTF-8 text", "hunter2");
    for question in ["TLS", "Your own", "AI agents", "Another user", "Production"] {
        terminal.answer(question, "");
    }
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    let plain = home.plain("shop");
    for expected in ["\"orders\"", "\"app\"", "\"hunter2\""] {
        assert!(plain.contains(expected), "{plain}");
    }
    let error = bad(&home.add("x", "kind = \"demo\"\nssh.host = \"a\\u0007\""));
    assert!(error.contains("`ssh.host` contains a control"), "{error}");
}

#[test]
fn another_kind_of_database_starts_without_the_old_values() {
    let home = Home::new("");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nhost = \"db\"\ndatabase = \"orders\"\npassword = \"hunter2\"\n\
         tls = \"verify-full\"\nca-file = \"/x.pem\"\nssh.host = \"jump\"\noptions.a = \"b\"",
    ));
    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    for (question, answer) in [
        ("Is all of this right?", "y"),
        ("Database", "sqlite"),
        ("File: ", "/shop.db"),
        ("Your own", ""),
        ("AI agents", ""),
        ("Production", ""),
    ] {
        terminal.answer(question, answer);
    }
    let (status, seen) = terminal.end();
    assert!(
        status.success() && seen.contains("The password was removed."),
        "{seen}"
    );
    let plain = home.plain("shop");
    for old in ["orders", "hunter2", "verify", "x.pem", "jump", "options"] {
        assert!(!plain.contains(old), "{old}: {plain}");
    }
}

#[test]
fn the_time_of_a_test_is_not_the_time_of_typing() {
    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    let mut terminal = home.terminal(&["connection", "test", "shop"]);
    terminal.wait_for("Passphrase");
    std::thread::sleep(std::time::Duration::from_secs(3));
    terminal.answer("Passphrase", PASSPHRASE);
    let (_, seen) = terminal.end();
    let time = seen.split("Connected to `shop` in ").nth(1).unwrap();
    let time: u32 = time.split(' ').next().unwrap().parse().unwrap();
    assert!(time < 3000, "{seen}");
}

#[test]
fn the_end_of_the_input_is_explained_at_a_hidden_question_too() {
    let home = Home::new(PASSPHRASE);
    good(&home.add("shop", "kind = \"demo\""));
    let mut terminal = home.terminal(&["connection", "show", "shop"]);
    terminal.wait_for("Passphrase");
    terminal.press(b"\x04");
    let (status, seen) = terminal.end();
    assert!(
        !status.success() && seen.contains("the input has ended, nothing was changed"),
        "{seen}"
    );
}

/// `querent connection edit shop > log` must not ask about something that only the log shows.
#[test]
fn a_question_stands_next_to_what_it_is_about() {
    let home = Home::new("");
    let [one, two] = ["one", "two"].map(|name| home.key(name, ""));
    good(&home.add("shop", "kind = \"demo\""));
    good(&home.run(&["connection", "share", "shop", "--yes", "--key", &one]));
    let share = format!("share shop --key {two}");
    for (command, question) in [
        ("edit shop", "all of this right?"),
        (&*share, "with its passwords?"),
    ] {
        let program = common::person();
        let script = format!("{program} connection {command} > log");
        let mut terminal = Terminal::start(home.command_of("sh", &["-c", &script]));
        terminal.answer(question, "n");
        let (_, seen) = terminal.end();
        assert!(seen.contains("\"one\""), "{seen}");
    }
}

#[test]
fn a_url_as_host_is_not_shown_and_has_to_be_corrected() {
    let home = Home::new("");
    fs::create_dir_all(home.path("config/connections")).unwrap();
    home.age(
        "shop.age",
        "kind = \"postgres\"\nhost = \"postgres://app:hunter2@db/x\"",
    );
    let shown = good(&home.run(&["connection", "show", "shop"]));
    assert!(shown.contains("# host: not shown"), "{shown}");
    let error = bad(&home.run(&["connection", "test", "shop"]));
    assert!(error.contains("not a URL"), "{error}");
    let mut terminal = home.terminal(&["connection", "edit", "shop"]);
    terminal.answer("Database (", "");
    terminal.answer("SSH server", "");
    terminal.answer("Host [not shown", "");
    terminal.answer("not a URL", "db.example.com");
    terminal.wait_for("Port");
    terminal.press(CTRL_C);
    let (_, seen) = terminal.end();
    assert!(!(shown + &error + &seen).contains("hunter2"));
}

#[test]
fn a_private_key_given_by_mistake_is_not_printed() {
    let home = Home::new("");
    good(&home.add("shop", "kind = \"demo\""));
    let private = fs::read_to_string(home.path("key")).unwrap();
    let middle = private.lines().nth(2).unwrap();
    for command in ["share", "unshare"] {
        for key in [&*private, private.trim(), middle] {
            for arguments in [vec!["--key", key], vec![&*format!("--key={key}")]] {
                let arguments = [vec!["connection", command, "shop"], arguments].concat();
                let error = bad(&home.run(&arguments));
                assert!(!error.contains(middle), "{error}");
                let is_whole = key != middle;
                assert_eq!(error.contains("this is a private key"), is_whole, "{error}");
            }
        }
    }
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
    // The whole path, wherever the link was. Of nothing, nothing is left.
    let folder = home.0.path().canonicalize().unwrap();
    for (link, expected) in [
        ("../../dotfile", Some(folder.join("dotfile"))),
        ("../../nowhere", None),
    ] {
        std::os::unix::fs::symlink(link, &file).unwrap();
        let removed = good(&home.run(&["connection", "remove", "shop", "--yes"]));
        match expected {
            Some(path) => assert!(removed.contains(&*path.to_string_lossy()), "{removed}"),
            None => assert_eq!(removed, "Removed `shop`.\n"),
        }
    }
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
    let mut command = home.command(&["connection", "share", "shop", "--yes", "--key", &server]);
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
            home.command(&["connection", "share", "shop", "--yes", "--key", key])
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
            if command == "share" {
                arguments.push("--yes");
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
