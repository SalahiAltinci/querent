//! `querent export` as a person uses it: files that are complete or not there, questions, and
//! what happens when somebody stops it.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    io::Read,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use common::{
    CTRL_C, Terminal,
    home::{Home, bad, good, text},
    person,
};

const POSTGRES: &str = "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 54329\n\
     database = \"querent\"\nuser = \"querent\"\npassword = \"querent\"\n";

/// With the demo database, which needs no server.
fn demo() -> Home {
    Home::new("")
}

fn command(home: &Home, arguments: &[&str]) -> Command {
    let mut command = home.command(arguments);
    command.env("QUERENT_DEMO", "1");
    command
}

fn run(home: &Home, arguments: &[&str]) -> std::process::Output {
    let mut command = command(home, arguments);
    command.stdin(Stdio::null()).output().unwrap()
}

/// The files that somebody made, without those of the engine.
fn files(home: &Home) -> Vec<String> {
    let entries = fs::read_dir(home.0.path()).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names
        .filter(|name| !["key", "key.pub", "state", "config"].contains(&name.as_str()))
        .collect();
    names.sort();
    names
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < Duration::from_secs(60), "never: {what}");
        sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_table_becomes_a_file_with_all_of_its_rows() {
    let home = demo();
    let said = good(&run(&home, &["export", "demo", "orders", "-o", "o.csv"]));
    assert!(said.contains("5 rows in \"o.csv\""), "{said}");
    let file = fs::read_to_string(home.path("o.csv")).unwrap();
    assert!(file.starts_with("id,customer_id,placed_at,shipped,note\n1,1,"));
    assert!(
        file.contains("\"A gift.\nPlease wrap it.\"\n4,3,"),
        "{file}"
    );
    // The way out is the same without a file.
    let output = run(&home, &["export", "demo", "shop.orders"]);
    assert_eq!(text(&output.stdout), file);
    assert_eq!(files(&home), ["o.csv"]);

    // More than the engine keeps of any result.
    good(&run(
        &home,
        &["export", "demo", "select rows(300000)", "-o", "r.jsonl"],
    ));
    let file = fs::read_to_string(home.path("r.jsonl")).unwrap();
    assert_eq!(file.lines().count(), 300_000);
    assert!(file.lines().all(|line| line.ends_with('}')));
}

#[test]
fn only_what_certainly_reads_can_be_exported() {
    let home = demo();
    for statement in [
        "delete from orders",
        "insert into orders values (1)",
        "begin",
    ] {
        let said = bad(&run(&home, &["export", "demo", statement, "-o", "x.csv"]));
        assert!(said.contains("querent: "), "{said}");
        assert!(files(&home).is_empty(), "{statement}");
    }
    let said = bad(&run(&home, &["export", "demo", "delete from orders"]));
    assert!(said.contains("this one may change something"), "{said}");
    let said = bad(&run(&home, &["export", "demo", "nothing"]));
    assert!(
        said.contains("there is no table or view `nothing`"),
        "{said}"
    );
}

#[test]
fn an_agent_cannot_export() {
    let home = demo();
    let arguments = ["export", "demo", "orders"];
    let mut command = home.command_of(env!("CARGO_BIN_EXE_querent"), &arguments);
    let output = command.env("AI_AGENT", "test").output().unwrap();
    let said = bad(&output);
    assert!(said.contains("only the user can use"), "{said}");
    assert!(output.stdout.is_empty());
}

#[test]
fn a_statement_that_fails_leaves_no_file() {
    let home = demo();
    let said = bad(&run(
        &home,
        &["export", "demo", "select fail('broken')", "-o", "x.csv"],
    ));
    assert!(said.contains("broken"), "{said}");
    let said = bad(&run(
        &home,
        &["export", "demo", "orders", "-o", "no/such/x.csv"],
    ));
    assert!(said.contains("no file can be made in"), "{said}");
    assert!(files(&home).is_empty());
}

#[test]
fn an_existing_file_is_only_replaced_after_a_question() {
    let home = demo();
    fs::write(home.path("o.csv"), "mine").unwrap();
    let export = ["export", "demo", "orders", "-o", "o.csv"];
    let said = bad(&run(&home, &export));
    assert!(said.contains("Say --force"), "{said}");
    let mut terminal = Terminal::start(command(&home, &export));
    terminal.answer("Replace it? [y/N]", "");
    let (status, seen) = terminal.end();
    assert!(!status.success() && seen.contains("nothing was exported"));
    assert_eq!(fs::read(home.path("o.csv")).unwrap(), b"mine");
    let mut terminal = Terminal::start(command(&home, &export));
    terminal.answer("Replace it? [y/N]", "y");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert!(fs::read(home.path("o.csv")).unwrap().starts_with(b"id,"));
    good(&run(&home, &[&export[..], &["--force"]].concat()));
    assert_eq!(files(&home), ["o.csv"]);
}

#[test]
fn ctrl_c_and_other_signals_leave_no_file_and_no_statement() {
    let home = demo();
    let slow = ["export", "demo", "select rows(100000, 600)", "-o", "x.csv"];
    for signal in [None, Some(libc::SIGTERM), Some(libc::SIGHUP)] {
        let mut terminal = Terminal::sized(command(&home, &slow), 80);
        // The line that says how far it is.
        terminal.wait_for(" rows, ");
        assert_eq!(files(&home).len(), 1);
        match signal {
            None => terminal.press(CTRL_C),
            Some(signal) => terminal.send_signal(signal),
        }
        let (status, seen) = terminal.end();
        assert!(!status.success());
        assert!(seen.contains("cancelled"), "{seen}");
        assert!(files(&home).is_empty(), "{:?}", files(&home));
    }
    let sessions = || {
        let status = good(&run(&home, &["status"]));
        status
            .lines()
            .any(|line| line.starts_with("sessions") && line.trim().ends_with(" 0"))
    };
    wait_until("the sessions end", sessions);
}

#[test]
fn a_file_of_the_shell_that_isnt_complete_is_called_so() {
    let home = demo();
    let line = format!(
        "{} export demo 'select rows(100000, 600)' > x.csv",
        person()
    );
    let mut shell = home.command_of("/bin/sh", &["-c", &line]);
    shell.env("QUERENT_DEMO", "1");
    let mut terminal = Terminal::sized(shell, 80);
    terminal.wait_for(" rows, ");
    terminal.press(CTRL_C);
    let (status, seen) = terminal.end();
    assert!(!status.success());
    assert!(seen.contains("The file isn't complete."), "{seen}");
}

#[test]
fn a_reader_that_stops_early_is_no_error() {
    let home = demo();
    let mut program = command(&home, &["export", "demo", "select rows(3000000)"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut start = [0; 6];
    let mut output = program.stdout.take().unwrap();
    output.read_exact(&mut start).unwrap();
    drop(output);
    let output = program.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stderr), "");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_statement_ends_in_the_database_when_its_client_does() {
    let home = Home::new("");
    good(&home.add("pg", POSTGRES));
    let mark = format!("querent_export_{}", std::process::id());
    let is_running = |mark: &str| {
        let sql = format!(
            "select count(*) from pg_stat_activity where state <> 'idle' and pid <> \
             pg_backend_pid() and query like '%{mark}%'"
        );
        text(&home.run(&["run", "pg", &sql]).stdout).lines().last() != Some("0")
    };
    for signal in [libc::SIGINT, libc::SIGKILL] {
        let mark = format!("{mark}_{signal}");
        let sql = format!("select i, '{mark}' from generate_series(1, 2000000000) i");
        let mut program = home
            .command(&["export", "pg", &sql, "-o", "x.csv"])
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        wait_until("it runs", || is_running(&mark));
        // SAFETY: the test has started this program itself.
        assert_eq!(unsafe { libc::kill(program.id() as i32, signal) }, 0);
        assert!(!program.wait().unwrap().success());
        wait_until("it has ended", || !is_running(&mark));
        assert!(!home.path("x.csv").exists());
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn settings_of_the_database_do_not_change_the_file_and_functions_cannot_write() {
    let home = Home::new("");
    good(&home.add("pg", POSTGRES));
    good(&home.add("prod", &format!("production = true\n{POSTGRES}")));
    let schema = format!("querent_export_{}", std::process::id());
    let sql = |sql: &str| good(&home.run(&["run", "pg", sql]));
    sql(&format!("create schema {schema}"));
    sql(&format!("create table {schema}.log (at date)"));
    sql(&format!(
        "create function {schema}.f() returns date language sql as \
         'insert into {schema}.log values (''2024-02-03'') returning at' \
         set datestyle = 'SQL, DMY'"
    ));
    let said = bad(&home.run(&["export", "pg", &format!("select {schema}.f()")]));
    let unsure = bad(&home.run(&["export", "prod", &format!("select {schema}.f()")]));
    sql(&format!("insert into {schema}.log values ('2024-02-03')"));
    let file = home.run(&["export", "pg", &format!("{schema}.log")]);
    sql(&format!("drop schema {schema} cascade"));
    assert!(said.contains("read-only transaction"), "{said}");
    assert!(unsure.contains("isn't certain"), "{unsure}");
    assert_eq!(text(&file.stdout), "at\n2024-02-03\n");
}
