//! The real program below something that looks like an agent, and below something that doesn't.
//! It has to tell them apart on every system, also when an agent runs these tests.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use tempfile::TempDir;

const QUERENT: &str = env!("CARGO_BIN_EXE_querent");

struct Home(TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("QUERENT_DEMO", "1")
            .env("QUERENT_STATE_DIR", self.path("state"))
            .env("QUERENT_CONFIG_DIR", self.path("config"))
            .env("QUERENT_SSH_KEY", self.path("key"))
            .env("querent", QUERENT)
            .env_remove("QUERENT_SOCKET")
            .stdin(Stdio::null());
        command
    }

    /// Runs a script below a program that has no parent any more, with no variables but these,
    /// so that nothing about whoever runs the tests is left. `above` starts `sh go`.
    fn detached(&self, above: &str, variables: &[(&str, &str)], script: &str) -> String {
        for name in ["go", "output", "end"] {
            let _ = fs::remove_file(self.path(name));
        }
        // Until then the program still has a parent.
        let wait = "while ! [ -e start ]; do sleep 0.05; done";
        let script = format!("{wait}\n({script}) >output 2>&1\ntouch end\n");
        fs::write(self.path("go"), script).unwrap();
        let _ = fs::remove_file(self.path("start"));
        let mut command = self.command("/bin/sh");
        let kept: Vec<_> = command
            .get_envs()
            .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
            .collect();
        command
            .env_clear()
            .envs(kept)
            .env("PATH", "/usr/bin:/bin")
            .envs(variables.iter().copied())
            .current_dir(self.0.path())
            .args(["-c", &format!("{above} >above 2>&1 &")]);
        assert!(command.status().unwrap().success());
        fs::write(self.path("start"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.path("end").exists() {
            assert!(Instant::now() < deadline, "the script did not end");
            sleep(Duration::from_millis(10));
        }
        fs::read_to_string(self.path("output")).unwrap()
    }
}

impl Drop for Home {
    /// The engines of these tests look at their clients, and may take this for an agent. A person
    /// can end them anyway.
    fn drop(&mut self) {
        let mut stop = self.command(common::person());
        let _ = stop.arg("stop").stdout(Stdio::null()).status();
    }
}

/// Not a shell and not an agent, like a terminal or an editor.
const EDITOR: &str = "awk 'BEGIN { system(\"sh go\") }'";
const STATUS: &str = "\"$querent\" run demo 'select 1' >/dev/null 2>&1; \"$querent\" status";

#[test]
fn a_program_below_an_agent_counts_as_one() {
    let home = Home::new();
    let agent = home
        .command("/bin/bash")
        .arg0("claude")
        // The second command keeps the shell from becoming the program itself.
        .args(["-c", &format!("echo $$; {STATUS}; true")])
        .output()
        .unwrap();
    let output = String::from_utf8(agent.stdout).unwrap();
    let process = output.lines().next().unwrap();
    let expected = format!("it was started by claude (process {process}, ");
    assert!(output.contains(&expected), "{output}");
    assert!(output.contains("version   "), "{output}");
    assert!(!output.contains("process   "), "{output}");
}

#[test]
fn a_person_is_nobody_else() {
    let home = Home::new();
    let output = home.detached(EDITOR, &[], STATUS);
    assert!(output.contains("SSH key   open\n"), "{output}");
    assert!(!output.contains("caller"), "{output}");
    let output = home.detached(EDITOR, &[], "\"$querent\" connection show nothing");
    assert!(!output.contains("agent"), "{output}");
    let output = home.detached(EDITOR, &[], "\"$querent\" stop");
    assert_eq!(output, "Stopped.\n");
}

#[test]
fn a_variable_reveals_an_agent_whose_process_is_gone() {
    let home = Home::new();
    let output = home.detached(EDITOR, &[("GEMINI_CLI", "1")], STATUS);
    assert!(
        output.contains("gemini sets the variable GEMINI_CLI"),
        "{output}"
    );
    // This one is for anybody's use.
    let output = home.detached(EDITOR, &[("AGENT", "smith")], STATUS);
    assert!(!output.contains("caller"), "{output}");
}

#[test]
fn a_program_that_nobody_has_started_counts_as_an_agent() {
    let home = Home::new();
    let output = home.detached("sh go", &[], STATUS);
    assert!(
        output.contains("the program that started it is gone"),
        "{output}"
    );
}

#[test]
fn whoever_comes_through_ssh_counts_as_an_agent() {
    let home = Home::new();
    let status = "bash -c 'exec -a ssh \"$querent\" status'";
    let output = home.detached(EDITOR, &[], &format!("{STATUS}; {status}"));
    assert!(output.contains("it comes through `"), "{output}");
}

/// A message for the engine, the way it goes over the socket.
fn message(body: &str) -> String {
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

#[test]
fn an_agent_that_calls_itself_an_editor_stays_an_agent() {
    let home = Home::new();
    let mut agent = home
        .command("/bin/bash")
        .arg0("codex")
        .args(["-c", "\"$querent\" lsp; true"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = agent.stdin.take().unwrap();
    for body in [
        r#"{"id":1,"method":"initialize","params":{"initializationOptions":{"client":"editor"}}}"#,
        r#"{"id":2,"method":"querent/unlock","params":{"passphrase":"x"}}"#,
        r#"{"id":3,"method":"querent/shutdown"}"#,
        r#"{"method":"textDocument/didOpen","params":{"textDocument":{"uri":"file:///a.sql","languageId":"sql","version":1,"text":"select nope from orders"}}}"#,
        r#"{"id":5,"method":"querent/attach","params":{"uri":"file:///a.sql","connection":"demo"}}"#,
        r#"{"id":6,"method":"textDocument/completion","params":{"textDocument":{"uri":"file:///a.sql"},"position":{"line":0,"character":9}}}"#,
        r#"{"id":4,"method":"querent/status"}"#,
    ] {
        input.write_all(message(body).as_bytes()).unwrap();
    }
    let mut output = agent.stdout.take().unwrap();
    let mut answers = String::new();
    while [2, 3, 4, 5, 6]
        .iter()
        .any(|id| !answers.contains(&format!("\"id\":{id},")))
    {
        let mut buffer = [0; 4096];
        let length = output.read(&mut buffer).unwrap();
        assert_ne!(length, 0, "{answers}");
        answers += std::str::from_utf8(&buffer[..length]).unwrap();
    }
    drop(input);
    agent.wait().unwrap();
    let refused = answers.matches("-32003").count();
    assert_eq!(refused, 4, "{answers}");
    assert!(!answers.contains("publishDiagnostics"), "{answers}");
    let process = agent.id();
    let reason = format!("it was started by codex (process {process}, ");
    assert_eq!(answers.matches(&reason).count(), 5, "{answers}");
}

#[test]
fn commands_that_never_ask_the_engine_refuse_an_agent_before_they_look() {
    let home = Home::new();
    let folder = home.path("config/connections");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("hidden.age"), "nothing useful").unwrap();
    let run = |arguments: &[&str]| {
        let output = home
            .command("/bin/bash")
            .arg0("claude")
            .args(["-c", "\"$querent\" \"$@\"; exit $?", "claude"])
            .args(arguments)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{arguments:?}");
        assert_eq!(output.stdout, b"");
        let error = String::from_utf8(output.stderr).unwrap();
        let (error, _) = error.split_once("(process").unwrap();
        error.to_owned()
    };
    for (command, more) in [
        ("show", &[][..]),
        ("edit", &["--stdin", "--yes"]),
        ("add", &["--stdin"]),
        ("rename", &["other"]),
        ("remove", &["--yes"]),
        ("share", &["--key", "ssh-ed25519 AAAA", "--yes"]),
        ("unshare", &["--key", "ssh-ed25519 AAAA"]),
    ] {
        let [hidden, missing] = ["hidden", "missing"].map(|name| {
            let mut arguments = vec!["connection", command, name];
            arguments.extend(more);
            run(&arguments)
        });
        assert_eq!(hidden, missing);
        let expected = format!("only the user can use `querent connection {command}`");
        assert!(hidden.contains(&expected), "{hidden}");
    }
    assert!(run(&["unlock"]).contains("`querent unlock`"));
    assert!(run(&["stop"]).contains("`querent stop`"));
    assert!(folder.join("hidden.age").exists());
}

#[test]
fn a_person_can_end_an_engine_that_takes_everybody_for_an_agent() {
    let home = Home::new();
    let run = "\"$querent\" run demo 'select 1' >/dev/null 2>&1; \"$querent\" stop 2>&1; true";
    let stop = |program: &str, script: &str| {
        let output = home
            .command("/bin/bash")
            .arg0("claude")
            .env("person", program)
            .args(["-c", script])
            .output()
            .unwrap();
        String::from_utf8([output.stdout, output.stderr].concat()).unwrap()
    };
    let refused = stop("", run);
    assert!(refused.contains("only the user can use"), "{refused}");
    // The engine sees claude above this program too, but the program itself doesn't.
    let status = "\"$person\" status; \"$person\" stop; \"$person\" stop; true";
    let output = stop(common::person(), status);
    assert!(output.contains("caller    an AI agent"), "{output}");
    assert!(
        output.ends_with("Stopped.\nNo engine is running.\n"),
        "{output}"
    );
}

#[test]
fn nobody_types_a_passphrase_for_an_engine_that_would_refuse_it() {
    let home = Home::new();
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "a passphrase", "-f"])
        .arg(home.path("key"))
        .status();
    assert!(made.unwrap().success());
    let below = |script: &str| {
        let mut command = home.command("/bin/bash");
        command
            .arg0("claude")
            .env("person", common::person())
            .args(["-c", &format!("{script}; true")]);
        command
    };
    // An agent that asks doesn't hear that there are none, and nor does a person who is taken
    // for one.
    for program in ["querent", "person"] {
        let output = below(&format!("\"${program}\" connection list"))
            .output()
            .unwrap();
        let output = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        assert!(
            output.contains("for an AI agent: it was started by claude"),
            "{output}"
        );
        assert!(
            output.contains("The SSH key is locked, so nobody"),
            "{output}"
        );
        assert!(!output.contains("There are no connections"), "{output}");
    }
    let (_, seen) = common::Terminal::start(below("\"$person\" unlock")).end();
    assert!(
        seen.contains("only the user can open the SSH key"),
        "{seen}"
    );
    assert!(!seen.contains("Passphrase"), "{seen}");
}

/// As an agent does it that has a sandbox.
#[cfg(target_os = "macos")]
#[test]
fn an_engine_that_was_started_in_a_sandbox_says_so_and_can_be_ended() {
    let home = Home::new();
    let sandbox = "sandbox-exec -p '(version 1)(allow default)(deny process-info*)(allow \
                   process-info* (target self))'";
    let start = format!("{sandbox} \"$querent\" run demo 'select 1' >/dev/null 2>&1");
    home.detached(EDITOR, &[], &start);
    let output = home.detached(EDITOR, &[], "\"$querent\" status; \"$querent\" stop");
    assert!(output.contains("caller    an AI agent"), "{output}");
    assert!(
        output.contains("note      this engine may not look at other processes"),
        "{output}"
    );
    assert!(output.ends_with("Stopped.\n"), "{output}");
    let output = home.detached(EDITOR, &[], STATUS);
    assert!(!output.contains("caller"), "{output}");
    assert!(!output.contains("note"), "{output}");
}
