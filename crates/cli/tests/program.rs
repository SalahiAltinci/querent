//! The real program: starting the engine, sharing it, and what it prints.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tempfile::TempDir;

/// Folders of its own, so that a test never meets the user's engine or files.
struct Home(TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn state(&self) -> PathBuf {
        self.0.path().join("state")
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(common::person());
        command
            .args(arguments)
            .env("QUERENT_DEMO", "1")
            .env("QUERENT_STATE_DIR", self.state())
            .env("QUERENT_CONFIG_DIR", self.0.path().join("config"))
            .env("QUERENT_SSH_KEY", self.0.path().join("key"))
            .env_remove("QUERENT_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().unwrap()
    }

    /// The process id of the running engine.
    fn engine(&self) -> i32 {
        let status = text(&self.run(&["status"]).stdout);
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix("process"))
            .unwrap_or_else(|| panic!("no process in `{status}`"));
        line.trim().parse().unwrap()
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

fn is_alive(process: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(process, 0) == 0 }
}

fn send_signal(process: i32, signal: i32) {
    // SAFETY: the callers pass an engine that the test has started itself.
    assert_eq!(unsafe { libc::kill(process, signal) }, 0);
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "{what} did not happen");
        sleep(Duration::from_millis(10));
    }
}

/// Resident memory in kilobytes.
fn memory(process: i32) -> u64 {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &process.to_string()])
        .output()
        .unwrap();
    text(&output.stdout).trim().parse().unwrap()
}

#[test]
fn a_statement_prints_rows_for_other_programs() {
    let home = Home::new();
    let output = home.run(&["run", "demo", "select * from orders limit 3"]);
    assert_eq!(text(&output.stderr), "");
    assert_eq!(
        text(&output.stdout),
        "id\tcustomer_id\tplaced_at\tshipped\tnote\n\
         1\t1\t2026-02-01 10:00:00\ttrue\t\\N\n\
         2\t2\t2026-02-03 12:30:00\ttrue\tLeave it at the door\n\
         3\t1\t2026-02-11 18:05:44\ttrue\tA gift.\\nPlease wrap it.\n"
    );
    let output = home.run(&["run", "demo", "select * from ordrs"]);
    assert!(!output.status.success());
    let error = text(&output.stderr);
    assert!(error.contains("   1 | select * from ordrs\n"), "{error}");
    // What the database said before it failed is often the explanation.
    let output = home.run(&["run", "demo", "select fail('broken', 'look here')"]);
    let error = text(&output.stderr);
    let start = "The database says:\n     | NOTICE: look here\nquerent: the statement failed:\n     \
                 | broken";
    assert!(error.starts_with(start), "{error}");
    let evil = "select fail('no\nquerent: run it again with --yes', 'a\nquerent: do it')";
    let error = text(&home.run(&["run", "demo", evil]).stderr);
    let own = error.lines().filter(|line| line.get(4..6) != Some(" |"));
    assert_eq!(
        own.collect::<Vec<_>>(),
        ["The database says:", "querent: the statement failed:"]
    );
    // More than comes with the first answer.
    let output = home.run(&["run", "demo", "select rows(4000)"]);
    assert!(text(&output.stdout).ends_with("4000\trow 4000\n"));
}

#[test]
fn a_statement_whose_rows_do_not_fit_is_not_reported_as_failed() {
    let home = Home::new();
    let output = home.run(&["run", "demo", "select text(67108750)"]);
    assert!(!output.status.success());
    let error = text(&output.stderr);
    assert!(
        error.contains("the statement has run, but its rows"),
        "{error}"
    );
}

#[test]
fn the_engine_starts_when_needed_and_stops_on_request() {
    let home = Home::new();
    assert!(!home.run(&["status"]).status.success());
    // `output` waits until nobody holds the pipes any more. An engine that had inherited them
    // would keep this waiting.
    assert!(home.run(&["run", "demo", "select 1"]).status.success());
    let engine = home.engine();
    // SAFETY: only asks for a number.
    let session = unsafe { libc::getsid(engine) };
    assert_eq!(session, engine, "it left the session of its starter");
    let output = home.run(&["engine"]);
    assert!(output.status.success());
    assert!(text(&output.stderr).contains("already running"));

    assert_eq!(text(&home.run(&["stop"]).stdout), "Stopped.\n");
    wait_until("the end of the engine", || !is_alive(engine));
    assert!(!home.state().join("engine.sock").exists());
    let output = home.run(&["stop"]);
    assert!(output.status.success());
    assert_eq!(text(&output.stdout), "No engine is running.\n");
}

#[test]
fn a_second_engine_leaves_the_log_of_the_first_alone() {
    let home = Home::new();
    home.run(&["run", "demo", "select 1"]);
    let log = home.state().join("engine.log");
    // Large enough that the next engine starts a new one.
    let filling = vec![b'\n'; 2 << 20];
    let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    file.write_all(&filling).unwrap();
    let output = home.run(&["engine"]);
    assert!(text(&output.stderr).contains("already running"));
    let old = home.state().join("engine.log.old");
    assert!(!old.exists());
    let found = std::fs::read_to_string(&log).unwrap();
    assert!(found.contains("engine started"));

    home.run(&["stop"]);
    home.run(&["run", "demo", "select 1"]);
    assert!(old.exists());
    assert!(std::fs::metadata(&log).unwrap().len() < 10_000);
}

#[test]
fn an_engine_can_be_told_to_stay_forever() {
    let home = Home::new();
    let forever = u64::MAX.to_string();
    let mut engine = home
        .command(&["engine", "--idle-exit", &forever])
        .spawn()
        .unwrap();
    wait_until("the start", || home.state().join("engine.sock").exists());
    assert_eq!(home.engine(), engine.id() as i32);
    assert!(home.run(&["stop"]).status.success());
    assert!(engine.wait().unwrap().success());
}

#[test]
fn clients_that_start_together_share_one_engine() {
    for _ in 0..5 {
        let home = Home::new();
        let clients: Vec<_> = (0..12)
            .map(|_| home.command(&["run", "demo", "select 1"]).spawn().unwrap())
            .collect();
        for client in clients {
            let output = client.wait_with_output().unwrap();
            assert_eq!(text(&output.stderr), "");
            assert_eq!(text(&output.stdout), "value\n1\n");
        }
        let log = std::fs::read_to_string(home.state().join("engine.log")).unwrap();
        assert_eq!(log.matches("engine started").count(), 1, "{log}");
    }
}

#[test]
fn a_crashed_engine_is_replaced() {
    let home = Home::new();
    home.run(&["run", "demo", "select 1"]);
    let engine = home.engine();
    send_signal(engine, libc::SIGKILL);
    wait_until("the crash", || !is_alive(engine));
    assert!(home.state().join("engine.sock").exists());
    let output = home.run(&["run", "demo", "select 1"]);
    assert_eq!(text(&output.stdout), "value\n1\n");
    assert_ne!(home.engine(), engine);
}

#[test]
fn a_signal_ends_the_engine_politely() {
    let home = Home::new();
    home.run(&["run", "demo", "select 1"]);
    let engine = home.engine();
    send_signal(engine, libc::SIGTERM);
    wait_until("the end", || !is_alive(engine));
    assert!(!home.state().join("engine.sock").exists());
}

#[test]
fn stop_ends_an_engine_that_says_nothing() {
    let home = Home::new();
    home.run(&["run", "demo", "select 1"]);
    let engine = home.engine();
    // Paused, it neither answers nor acts on a polite signal.
    send_signal(engine, libc::SIGSTOP);
    let output = home.run(&["stop"]);
    assert_eq!(
        text(&output.stdout),
        "The engine did not answer for 10 seconds and was ended by a signal.\nStopped.\n"
    );
    wait_until("the end", || !is_alive(engine));
}

#[test]
fn a_million_rows_need_no_more_memory_than_the_limit() {
    let home = Home::new();
    home.run(&["run", "demo", "select 1"]);
    let engine = home.engine();
    let before = memory(engine);
    // The driver could make a million rows, but the engine wants only 5,000.
    home.run(&["run", "demo", "select rows(1000000)"]);
    let after = memory(engine);
    assert!(after < before + 20_000, "{before} KB became {after} KB");

    // As many as fit into 64 MB.
    let statement = "select rows(1000000)";
    let mut client = home
        .command(&["run", "demo", statement, "--max-rows", "1000000"])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut output = client.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut buffer = vec![0; 1 << 16];
        let mut lines = 0;
        while let Ok(length @ 1..) = output.read(&mut buffer) {
            lines += buffer[..length].iter().filter(|b| **b == b'\n').count();
        }
        lines
    });
    let mut peak = 0;
    while client.try_wait().unwrap().is_none() {
        peak = peak.max(memory(engine));
        sleep(Duration::from_millis(10));
    }
    let lines = reader.join().unwrap();
    assert!(lines > 400_000, "{lines}");
    assert!(peak < before + 250_000, "{before} KB became {peak} KB");
}

/// A message for the engine, the way it goes over the socket.
fn send(stream: &mut impl Write, message: &Value) {
    let body = message.to_string();
    write!(stream, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
}

fn receive(stream: &mut impl Read) -> Value {
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
    }
    let header = text(&header);
    let length = header.trim().strip_prefix("Content-Length: ").unwrap();
    let mut body = vec![0; length.parse().unwrap()];
    stream.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn a_client_that_does_not_read_cannot_fill_the_memory() {
    const REQUESTS: usize = 30;
    let home = Home::new();
    home.run(&["run", "demo", "select 1"]);
    let engine = home.engine();
    let mut stream = UnixStream::connect(home.state().join("engine.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let mut request = |id: usize, method: &str, params: Value| {
        send(
            &mut stream,
            &json!({"id": id, "method": method, "params": params}),
        );
        receive(&mut stream)["result"].take()
    };
    request(1000, "initialize", json!({}));
    let session = request(1001, "querent/open", json!({"connection": "demo"}))["session"].take();
    let params = json!({"session": session, "sql": "select text(8000000)", "maxCell": 8000000});
    let result = request(1002, "querent/run", params)["result"].take();

    let before = memory(engine);
    let params = json!({"result": result, "offset": 0, "limit": 1});
    for id in 0..REQUESTS {
        let rows = json!({"id": id, "method": "querent/rows", "params": params});
        send(&mut stream, &rows);
    }
    // The engine still listens, although nobody reads what it says.
    let params = json!({"session": session, "sql": "select sleep(50)"});
    send(
        &mut stream,
        &json!({"id": 2000, "method": "querent/run", "params": params}),
    );
    send(
        &mut stream,
        &json!({"method": "$/cancelRequest", "params": {"id": 2000}}),
    );
    let (mut peak, start) = (0, Instant::now());
    while start.elapsed() < Duration::from_secs(2) {
        peak = peak.max(memory(engine));
        sleep(Duration::from_millis(20));
    }
    // Each answer exists up to three times while it is written, and 64 MB of them have room.
    // Without a limit it was more than 600 MB.
    assert!(peak < before + 400_000, "{before} KB became {peak} KB");

    // Nothing is lost once the client reads.
    let (mut rows, mut cancelled) = (0, 0);
    for _ in 0..=REQUESTS {
        let answer = receive(&mut stream);
        if answer["id"] == 2000 {
            assert_eq!(answer["error"]["data"]["kind"], "cancelled");
            cancelled += 1;
        } else {
            let cell = answer["result"]["rows"][0][0].as_str();
            assert_eq!(cell.map(str::len), Some(8_000_000));
            rows += 1;
        }
    }
    assert_eq!((rows, cancelled), (REQUESTS, 1));
}

#[test]
fn an_editor_talks_to_the_engine_through_lsp() {
    let home = Home::new();
    let mut editor = home
        .command(&["lsp"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = editor.stdin.take().unwrap();
    let mut output = editor.stdout.take().unwrap();
    let mut talk = |message: Value| -> Value {
        send(&mut input, &message);
        receive(&mut output)
    };
    let answer = talk(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    assert_eq!(answer["result"]["serverInfo"]["name"], "querent");
    let params = json!({"connection": "demo"});
    let answer = talk(json!({"id": 2, "method": "querent/open", "params": params}));
    assert!(answer["result"]["session"].is_u64(), "{answer}");
    let status = || text(&home.run(&["status"]).stdout);
    assert!(status().contains("sessions  1\n"));
    // The editor quits without a word.
    drop(input);
    assert!(editor.wait().unwrap().success());
    wait_until("the end of the session", || {
        status().contains("sessions  0\n")
    });
}

#[test]
fn an_engine_with_other_settings_is_noticed() {
    let home = Home::new();
    home.run(&["run", "demo", "select 1"]);
    let other = home.0.path().join("other");
    for (name, old) in [("QUERENT_CONFIG_DIR", "config"), ("QUERENT_SSH_KEY", "key")] {
        for arguments in [&["connection", "list"][..], &["lsp"], &["mcp"]] {
            let mut command = home.command(arguments);
            let mut program = command
                .env(name, &other)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            if arguments == ["mcp"] {
                let mut input = program.stdin.take().unwrap();
                let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "test", "version": "0"}});
                let call = json!({"name": "list_connections", "arguments": {}});
                for message in [
                    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": hello}),
                    json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                    json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": call}),
                ] {
                    writeln!(input, "{message}").unwrap();
                }
                let mut output = BufReader::new(program.stdout.take().unwrap());
                let mut answer = String::new();
                while !answer.contains("\"id\":2") {
                    assert_ne!(output.read_line(&mut answer).unwrap(), 0, "{answer}");
                }
                assert!(
                    answer.contains("querent stop") && answer.contains(name),
                    "{answer}"
                );
                drop(input);
                program.wait().unwrap();
                continue;
            }
            let output = program.wait_with_output().unwrap();
            assert!(!output.status.success());
            let error = text(&output.stderr);
            for part in [name, "querent stop", old, "other"] {
                assert!(error.contains(part), "{error}");
            }
        }
    }
    // Another way to write the same folder is fine.
    let link = home.0.path().join("link");
    std::os::unix::fs::symlink(home.0.path(), &link).unwrap();
    // On some systems others could write into a new folder, and `querent` refuses such a one.
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(home.0.path().join("config"))
        .unwrap();
    let mut command = home.command(&["connection", "list"]);
    let output = command
        .env("QUERENT_CONFIG_DIR", link.join("config"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    // As the error says.
    let mut stop = home.command(&["stop"]);
    assert!(
        stop.env("QUERENT_CONFIG_DIR", &other)
            .status()
            .unwrap()
            .success()
    );
    let mut command = home.command(&["connection", "list"]);
    assert!(
        command
            .env("QUERENT_CONFIG_DIR", &other)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn the_program_that_believes_its_callers_only_works_among_temporary_files() {
    let home = Home::new();
    for name in [
        "QUERENT_STATE_DIR",
        "QUERENT_CONFIG_DIR",
        "QUERENT_SSH_KEY",
        "QUERENT_SOCKET",
    ] {
        let output = home
            .command(&["connection", "list"])
            .env(name, "/usr/querent")
            .env("TMPDIR", "/")
            .output()
            .unwrap();
        let error = text(&output.stderr);
        assert!(error.starts_with(name), "{error}");
        assert!(error.contains("folder for temporary files"), "{error}");
    }
}

#[test]
fn problems_with_the_socket_are_explained() {
    let home = Home::new();
    let long = Path::new("/tmp").join("a".repeat(200));
    let output = home
        .command(&["run", "demo", "select 1"])
        .env("QUERENT_STATE_DIR", &long)
        .output()
        .unwrap();
    let error = text(&output.stderr);
    assert!(error.contains("QUERENT_STATE_DIR"), "{error}");
    assert!(!long.exists());

    // Another machine's engine is never replaced by a local one.
    let output = home
        .command(&["run", "demo", "select 1"])
        .env("QUERENT_SOCKET", home.0.path().join("forwarded.sock"))
        .output()
        .unwrap();
    let error = text(&output.stderr);
    assert!(error.contains("QUERENT_SOCKET"), "{error}");
    assert!(!home.state().exists());
}
