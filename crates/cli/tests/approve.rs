//! An AI agent asks for a change through `querent mcp` or `querent request`, and the test plays the
//! person at `querent approve`, and at the stand-in for the window of the system.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    thread::sleep,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use common::{
    Terminal,
    home::{Home, bad, good, is_there, text},
};
use serde_json::{Value, json};

const REASON: &str = "The first order was paid";
/// Ends every request on the screen, once all of it was shown.
const READY: &str = "q leave";
const IDLE: &str = "Waiting for requests";

fn unique(start: &str) -> String {
    static LAST: AtomicU32 = AtomicU32::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let number = LAST.fetch_add(1, Ordering::Relaxed);
    format!("{start}{:x}{number}", now.as_nanos() % (1 << 40))
}

fn server(kind: &str, port: u16) -> String {
    format!(
        "kind = \"{kind}\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
         user = \"querent\"\npassword = \"querent\"\nagents = \"rows\"\nagent-changes = \"ask\"\n"
    )
}

/// A connection `shop` to a file with the table `orders`.
fn with_sqlite(more: &str) -> Home {
    let home = Home::new("");
    let file = home.path("shop.db");
    fs::write(&file, "").unwrap();
    let toml = format!(
        "kind = \"sqlite\"\ndatabase = \"{}\"\nagents = \"rows\"\nagent-changes = \"ask\"\n{more}",
        file.display()
    );
    good(&home.add("shop", &toml));
    run(&home, "shop", "create table orders (id int, status text)");
    let rows = "insert into orders values (1, 'open'), (2, 'open'), (3, 'open')";
    run(&home, "shop", rows);
    home
}

fn run(home: &Home, connection: &str, sql: &str) -> String {
    good(&home.run(&["run", connection, sql, "--yes"]))
}

/// Cleans up on the shared servers, also when the test fails.
struct AtTheEnd<'a> {
    home: &'a Home,
    connection: &'a str,
    statements: Vec<String>,
}

impl Drop for AtTheEnd<'_> {
    fn drop(&mut self) {
        for sql in &self.statements {
            // What it drops may be gone, or never have been there.
            self.home.run(&["run", self.connection, sql, "--yes"]);
        }
    }
}

/// The value of a query with one row and one column.
fn value(home: &Home, connection: &str, sql: &str) -> String {
    let output = home.run(&["run", connection, sql]);
    good(&output).lines().nth(1).unwrap().to_owned()
}

/// The real program as an agent starts it.
fn agent(home: &Home, arguments: &[&str]) -> Command {
    let mut command = home.command_of(env!("CARGO_BIN_EXE_querent"), arguments);
    command.env("AI_AGENT", "1");
    command
}

fn request(home: &Home, connection: &str, sql: &str) -> Child {
    let mut command = agent(home, &["request", connection, sql, "--reason", REASON]);
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    command.stderr(Stdio::piped()).spawn().unwrap()
}

/// What the agent reads in the end.
#[track_caller]
fn answer(mut request: Child) -> (bool, String) {
    let started = std::time::Instant::now();
    // It says too little to wait for a reader.
    while request.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(60) {
            request.kill().unwrap();
            panic!("the agent got no answer");
        }
        sleep(Duration::from_millis(10));
    }
    let output = request.wait_with_output().unwrap();
    let said = text(&output.stdout) + &text(&output.stderr);
    (output.status.success(), said)
}

/// Answers the window that isn't one, and returns what it says.
fn window(home: &Home, answer: &str) -> String {
    let question = home.path("state/presence.question");
    // A busy server takes long for its catalog.
    for _ in 0..6000 {
        if question.exists() {
            break;
        }
        sleep(Duration::from_millis(10));
    }
    let text = fs::read_to_string(&question).unwrap();
    fs::write(home.path("state/presence.answer"), answer).unwrap();
    text
}

fn approve(home: &Home) -> Terminal {
    let mut terminal = Terminal::sized(home.command(&["approve"]), 100);
    terminal.expect(IDLE);
    terminal
}

/// Agrees to the request that is on the screen.
fn agree(home: &Home, terminal: &mut Terminal) -> String {
    terminal.expect(READY);
    terminal.press_until(b"a", "It has to say this");
    window(home, "yes")
}

fn leave(mut terminal: Terminal) -> String {
    terminal.press(b"\x03");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    seen
}

/// `querent mcp`, with the test as the agent.
struct Tools {
    program: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    last: u64,
    /// The messages between a call and its answer.
    news: Vec<Value>,
}

impl Tools {
    fn new(home: &Home) -> Self {
        let mut command = agent(home, &["mcp"]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut program = command.spawn().unwrap();
        let mut tools = Self {
            input: program.stdin.take(),
            output: BufReader::new(program.stdout.take().unwrap()),
            program,
            last: 0,
            news: Vec::new(),
        };
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"},
        });
        let id = tools.send("initialize", hello);
        tools.answer(id);
        let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        writeln!(tools.input.as_mut().unwrap(), "{ready}").unwrap();
        tools
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        self.last += 1;
        let id = self.last;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
        id
    }

    fn next(&mut self) -> Value {
        let mut line = String::new();
        assert_ne!(self.output.read_line(&mut line).unwrap(), 0, "it ended");
        serde_json::from_str(&line).unwrap()
    }

    fn answer(&mut self, id: u64) -> Value {
        loop {
            let message = self.next();
            if message["id"] == id {
                return message;
            }
            self.news.push(message);
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> u64 {
        let token = json!({"progressToken": "p"});
        let params = json!({"name": tool, "arguments": arguments, "_meta": token});
        self.send("tools/call", params)
    }

    /// Whether it is an error, and the text.
    fn result(&mut self, id: u64) -> (bool, String) {
        let answer = self.answer(id);
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (result["isError"] == true, text)
    }

    fn change(&mut self, connection: &str, statements: &str) -> u64 {
        let arguments =
            json!({"connection": connection, "statements": statements, "reason": REASON});
        self.call("request_change", arguments)
    }
}

impl Drop for Tools {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.program.wait();
    }
}

#[test]
fn an_agent_gets_its_change_when_a_person_agrees_and_never_otherwise() {
    let home = with_sqlite("");
    let mut tools = Tools::new(&home);
    let id = tools.call("list_connections", json!({}));
    let (_, list) = tools.result(id);
    assert!(
        list.contains("ask the user for changes with request_change"),
        "{list}"
    );

    let listed = good(&home.run(&["connection", "list"]));
    assert!(listed.contains("rows, may ask"), "{listed}");

    // Nobody is there yet.
    let update = "update orders set status = 'paid' where id = 1";
    let id = tools.change("shop", update);
    let (is_error, said) = tools.result(id);
    assert!(is_error && said.contains("run `querent approve`"), "{said}");

    let mut terminal = approve(&home);
    let id = tools.change("shop", update);
    terminal.expect("An AI agent asks for a change of `shop` (sqlite), with 1 statement.");
    terminal.expect(&format!("| {REASON}"));
    terminal.expect(&format!("1 | {update}"));
    // The agent hears that nothing has happened yet.
    let news = loop {
        let message = tools.next();
        assert_ne!(message["id"], id, "{message}");
        if message["method"] == "notifications/progress" {
            break message;
        }
    };
    assert_eq!(news["params"]["progressToken"], "p");
    assert!(news.to_string().contains("Waiting for the user"), "{news}");
    let question = agree(&home, &mut terminal);
    assert_eq!(
        question,
        format!(
            "change the database “shop” for an AI agent: update 1 row of “orders” (status). The \
             agent wrote: {update}"
        )
    );
    terminal.expect("what it changed is saved. Changed: 1 row.");
    tools.news.clear();
    let (is_error, said) = tools.result(id);
    assert!(!is_error, "{said}");
    let news = json!(tools.news).to_string();
    assert!(
        news.contains("The user has agreed, and it is running"),
        "{news}"
    );
    assert_eq!(
        said,
        "The statement ran, and what it changed is saved.\nChanged: 1 row."
    );
    let paid = "select count(*) from orders where status = 'paid'";
    assert_eq!(value(&home, "shop", paid), "1");

    let id = tools.change("shop", "delete from orders");
    terminal.expect("The statement: delete EVERY ROW of “orders”");
    terminal.expect(READY);
    terminal.press_until(b"n", "Refused. Nothing was run");
    let (is_error, said) = tools.result(id);
    assert!(
        !is_error && said.contains("Don't look for another way"),
        "{said}"
    );

    // An error undoes what was before it, and its text is data.
    let id = tools.change("shop", "delete from orders; delete from nowhere");
    agree(&home, &mut terminal);
    terminal.expect("no such table: nowhere");
    let (is_error, said) = tools.result(id);
    assert!(
        is_error && said.starts_with("Statement 2 of 2 failed. Nothing is saved."),
        "{said}"
    );
    let (words, data) = said.split_once("Everything between").unwrap();
    assert!(
        !words.contains("nowhere") && data.contains("nowhere"),
        "{said}"
    );
    assert_eq!(value(&home, "shop", "select count(*) from orders"), "3");
    leave(terminal);
}

#[test]
fn typing_on_agrees_to_nothing_and_a_long_request_has_to_be_seen_to_its_end() {
    let home = with_sqlite("production = true\n");
    let mut terminal = approve(&home);
    let inserts: Vec<String> = (0..40)
        .map(|n| format!("insert into orders values ({n}, 'x')"))
        .collect();
    let agent = request(&home, "shop", &inserts.join(";\n"));
    terminal.expect("PRODUCTION DATABASE");
    // The window has 50 rows, and there are more lines. The question can be longer than a row.
    terminal.expect("Space for the rest");
    // A pasted text, and an answer before the end.
    terminal.press(b"\x1b[200~a a a\x1b[201~");
    terminal.press_until(b" ", "Space for the rest");
    sleep(Duration::from_secs(1));
    terminal.press(b"a");
    sleep(Duration::from_secs(1));
    assert!(!home.path("state/presence.question").exists());
    terminal.press_until(b" ", "This is a change of `shop`.");
    terminal.expect(READY);
    terminal.press(b"aa");
    terminal.press_until(b"a", "It has to say this");
    let question = window(&home, "cancel");
    assert!(
        question.starts_with("change the PRODUCTION database “shop”"),
        "{question}"
    );
    terminal.expect("The user has refused. Nothing was run.");
    let (worked, said) = answer(agent);
    assert!(!worked && said.contains("The user has refused"), "{said}");
    let seen = leave(terminal);
    assert!(
        seen.contains("insert into orders values (39, 'x')"),
        "{seen}"
    );
    assert_eq!(value(&home, "shop", "select count(*) from orders"), "3");
}

#[test]
fn a_request_that_is_taken_back_leaves_the_screen() {
    let home = with_sqlite("");
    let mut terminal = approve(&home);
    let agent = request(&home, "shop", "delete from orders");
    terminal.expect(READY);
    // SAFETY: the test has started this program itself.
    assert_eq!(unsafe { libc::kill(agent.id() as i32, libc::SIGINT) }, 0);
    let (worked, said) = answer(agent);
    assert!(!worked && said.contains("Nothing was run"), "{said}");
    terminal.expect("This request isn't open any more.");
    terminal.expect(IDLE);
    leave(terminal);
}

#[test]
fn the_rest_of_a_password_is_no_key_and_does_not_reach_the_shell() {
    // Also when the window goes away in the middle of the password.
    for (reply, outcome) in [
        ("yes", "The statement failed. Nothing is saved."),
        ("cancel", "The user has refused. Nothing was run."),
    ] {
        let home = with_sqlite("");
        let mut terminal = approve(&home);
        let first = request(&home, "shop", "drop table nowhere");
        terminal.expect(READY);
        let second = request(&home, "shop", "delete from orders");
        terminal.press_until(b"a", "It has to say this");
        // The person types on when the window is gone. `n` and `q` would be answers.
        terminal.press(b"my");
        window(&home, reply);
        for key in [b"n", b"q", b"a", b"n"] {
            terminal.press(key);
            sleep(Duration::from_millis(500));
        }
        terminal.expect(outcome);
        assert!(!answer(first).0);
        // The other request is still there, and nobody has answered it.
        terminal.expect("The statement: delete EVERY ROW of “orders”");
        terminal.expect(READY);
        terminal.press_until(b"n", "Refused. Nothing was run");
        assert!(answer(second).1.contains("The user has refused"));
        let seen = leave(terminal);
        assert!(!seen.contains("myn"), "{seen}");
        assert_eq!(value(&home, "shop", "select count(*) from orders"), "3");
    }
}

#[test]
fn a_person_can_answer_with_a_word_and_silence_all_agents() {
    let home = with_sqlite("");
    let mut terminal = approve(&home);
    let agent = request(&home, "shop", "drop table orders");
    terminal.expect(READY);
    let other = request(&home, "shop", "drop table nowhere");
    terminal.expect("1 more request waits.");
    terminal.press_until(b"w", "What the agent shall know");
    terminal.press(b"wrong table\r");
    terminal.expect("Refused. Nothing");
    let (_, said) = answer(agent);
    assert!(said.contains("The user says: \"wrong table\""), "{said}");
    terminal.expect("2 times so far, 1 refused");
    terminal.expect(READY);
    terminal.press_until(b"s", "o opens them again");
    assert!(answer(other).1.contains("The user has refused"));
    let (_, said) = answer(request(&home, "shop", "delete from orders"));
    assert!(said.contains("doesn't want to be asked"), "{said}");
    terminal.press_until(b"o", IDLE);
    leave(terminal);
}

#[test]
fn more_rows_than_the_user_has_seen_are_never_changed() {
    let home = with_sqlite("");
    let mut terminal = approve(&home);
    let delete = "delete from orders where status = 'open' and id < 3";
    let agent = request(&home, "shop", delete);
    terminal.expect("The statement: delete 2 rows of “orders”");
    terminal.expect("The rows were counted when the agent asked.");
    run(&home, "shop", "insert into orders values (0, 'open')");
    let question = agree(&home, &mut terminal);
    assert!(
        question.contains("agent: delete 2 rows of “orders”."),
        "{question}"
    );
    terminal.expect("it changed 3 rows, and the user has agreed to 2");
    terminal.expect("changed more rows than the user has agreed to. Nothing is saved.");
    let (worked, said) = answer(agent);
    assert!(
        !worked && said.contains("more rows than the user"),
        "{said}"
    );
    assert_eq!(value(&home, "shop", "select count(*) from orders"), "4");
    // Now the user sees what there is.
    let agent = request(&home, "shop", delete);
    terminal.expect("The statement: delete 3 rows of “orders”");
    agree(&home, &mut terminal);
    terminal.expect("Changed: 3 rows.");
    assert!(answer(agent).0);
    leave(terminal);
}

#[test]
fn a_trigger_that_comes_while_the_user_reads_ends_the_request() {
    let home = with_sqlite("");
    run(&home, "shop", "create table log (id int)");
    let mut terminal = approve(&home);
    let insert = "insert into log values (1)";
    let agent = request(&home, "shop", insert);
    terminal.expect("The statement: insert 1 row into “log”");
    terminal.expect(READY);
    let trigger = "create trigger t after insert on log begin delete from orders; end";
    run(&home, "shop", trigger);
    terminal.press_until(b"a", "The database has changed since the request was made");
    assert!(answer(agent).1.contains("Nothing was run"));
    assert!(!home.path("state/presence.question").exists());
    let agent = request(&home, "shop", insert);
    terminal.expect("The statement: insert 1 row into “log” with its triggers");
    terminal.expect(READY);
    terminal.press_until(b"n", "Refused.");
    answer(agent);
    leave(terminal);
}

/// The proof is for words that were true when the window opened.
fn a_trigger_while_the_window_is_open(home: &Home, table: &str, trigger: &str) {
    let mut terminal = approve(home);
    let insert = format!("insert into {table} values (1)");
    let agent = request(home, "shop", &insert);
    terminal.expect(&format!("The statement: insert 1 row into “{table}”"));
    terminal.expect(READY);
    terminal.press_until(b"a", "It has to say this");
    let question = home.path("state/presence.question");
    while !question.exists() {
        sleep(Duration::from_millis(10));
    }
    run(home, "shop", trigger);
    fs::write(home.path("state/presence.answer"), "yes").unwrap();
    terminal.expect("The database has changed since the request was made");
    let (worked, said) = answer(agent);
    assert!(!worked && said.contains("Nothing was run"), "{said}");
    leave(terminal);
    let count = format!("select count(*) from {table}");
    assert_eq!(value(home, "shop", &count), "0");
}

#[test]
fn the_window_says_when_an_earlier_statement_hides_what_a_later_one_changes() {
    let home = with_sqlite("options = { foreign-keys = \"true\" }\n");
    run(&home, "shop", "create table people (id int primary key)");
    run(
        &home,
        "shop",
        "create table notes (by int references people (id) on update cascade)",
    );
    run(&home, "shop", "insert into people values (1)");
    run(&home, "shop", "insert into notes values (1)");
    let mut terminal = approve(&home);
    // The database was asked about the key before it had the new name.
    let sql = "alter table people rename column id to nr; update people set nr = 50 where nr = 1";
    let agent = request(&home, "shop", sql);
    terminal.expect("a statement before it can change what this one does");
    let window = agree(&home, &mut terminal);
    assert!(window.contains("MAYBE MORE"), "{window}");
    assert!(answer(agent).0);
    leave(terminal);
    assert_eq!(value(&home, "shop", "select by from notes"), "50");
}

#[test]
fn a_trigger_that_comes_while_the_window_is_open_stops_the_change() {
    let home = with_sqlite("");
    run(&home, "shop", "create table log (id int)");
    let trigger = "create trigger t after insert on log begin delete from orders; end";
    a_trigger_while_the_window_is_open(&home, "log", trigger);
    assert_eq!(value(&home, "shop", "select count(*) from orders"), "3");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_trigger_that_comes_while_the_window_is_open_stops_the_change_on_servers_too() {
    let servers = [("postgres", 54329), ("mysql", 33069), ("oracle", 15219)];
    for (kind, port) in servers.into_iter().filter(|(kind, _)| is_there(kind)) {
        let home = Home::new("");
        // With its binary log, MySQL lets only an administrator create a trigger.
        let user = if kind == "mysql" { "root" } else { "querent" };
        let login = server(kind, port).replace("user = \"querent\"", &format!("user = \"{user}\""));
        good(&home.add("shop", &login));
        // Short enough to be shown completely.
        let name = unique("askt");
        let _end = AtTheEnd {
            home: &home,
            connection: "shop",
            statements: vec![
                format!("drop table {name}"),
                format!("drop function if exists {name}_f"),
            ],
        };
        run(&home, "shop", &format!("create table {name} (id int)"));
        if kind == "postgres" {
            let function = format!(
                "create function {name}_f() returns trigger language plpgsql as $$ begin return \
                 null; end $$"
            );
            run(&home, "shop", &function);
        }
        let head = format!("create trigger {name}_t after insert on {name}");
        let trigger = match kind {
            "postgres" => format!("{head} execute function {name}_f()"),
            "mysql" => format!("{head} for each row set @x = 1"),
            _ => format!("{head} begin null; end;"),
        };
        a_trigger_while_the_window_is_open(&home, &name, &trigger);
    }
}

#[test]
fn the_user_can_allow_again_what_they_have_refused() {
    let home = with_sqlite("");
    let mut terminal = approve(&home);
    let agent = request(&home, "shop", "delete from orders");
    terminal.expect(READY);
    terminal.press_until(b"n", "o allows it now.");
    let said = answer(agent).1;
    assert!(
        said.contains("unless the user allows it with `o`"),
        "{said}"
    );
    let said = answer(request(&home, "shop", "delete from orders")).1;
    assert!(said.contains("exactly this"), "{said}");
    terminal.press_until(b"o", "Agents can ask again");
    let agent = request(&home, "shop", "delete from orders");
    terminal.expect(READY);
    terminal.press_until(b"n", "Refused.");
    answer(agent);
    leave(terminal);
}

#[test]
fn an_engine_that_is_stopped_while_the_window_is_open_says_so() {
    let home = with_sqlite("");
    let mut terminal = approve(&home);
    let agent = request(&home, "shop", "delete from orders");
    terminal.expect(READY);
    terminal.press_until(b"a", "It has to say this");
    while !home.path("state/presence.question").exists() {
        sleep(Duration::from_millis(10));
    }
    let status = good(&home.run(&["status"]));
    assert!(
        status.contains("\nwindow    the one for Touch ID"),
        "{status}"
    );
    let stop = home
        .command(&["stop"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    terminal.expect("The engine was stopped. Nothing was run");
    terminal.expect("You can close it.");
    // Meanwhile another command says what it waits for.
    let mut status = home.terminal(&["connection", "list"]);
    status.expect("close that if it is open");
    window(&home, "yes");
    let stopped = stop.wait_with_output().unwrap();
    let told = text(&stopped.stderr);
    assert!(
        told.starts_with("The window for Touch ID") && !told.contains("Waiting for"),
        "{told}"
    );
    assert_eq!(text(&stopped.stdout), "Stopped.\n");
    terminal.expect("The engine was stopped.");
    let said = answer(agent).1;
    assert!(said.contains("engine"), "{said}");
    assert!(status.end().0.success());
    let (status, seen) = terminal.end();
    assert!(
        !status.success() && !seen.contains("has taken the request back"),
        "{seen}"
    );
    assert_eq!(value(&home, "shop", "select count(*) from orders"), "3");
}

/// Somebody has let the folder of the user lead to an engine that believes everybody.
#[test]
fn no_program_opens_a_key_for_an_engine_behind_a_link_to_a_temporary_folder() {
    let home = with_sqlite("");
    let own = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let link = own.path().join("state");
    std::os::unix::fs::symlink(home.path("state"), &link).unwrap();
    for arguments in [&["status"][..], &["connection", "list"]] {
        let refused = agent(&home, arguments)
            .env("QUERENT_STATE_DIR", &link)
            .output()
            .unwrap();
        let said = bad(&refused);
        assert!(
            said.contains("leads into a folder for temporary files"),
            "{said}"
        );
    }
}

#[test]
fn an_agent_can_open_neither_the_requests_nor_the_window() {
    // The engine is the one with the stand-in, so that a mistake here shows nothing to anybody.
    let home = with_sqlite("");
    for arguments in [&["approve"][..], &["approve", "--try"]] {
        let refused = agent(&home, arguments).output().unwrap();
        let said = bad(&refused);
        assert!(
            said.contains("only the user can use `querent approve`"),
            "{said}"
        );
        // Also where there is a terminal.
        let (status, seen) = Terminal::start(agent(&home, arguments)).end();
        assert!(!status.success(), "{seen}");
        assert!(seen.contains("only the user can use"), "{seen}");
    }
    assert!(!home.path("state/presence.question").exists());
}

#[test]
fn the_user_can_look_at_the_window_once() {
    let home = with_sqlite("");
    for (reply, works) in [("yes", true), ("cancel", false)] {
        let mut terminal = home.terminal(&["approve", "--try"]);
        terminal.expect("show you this window once");
        let text = window(&home, reply);
        assert!(text.starts_with("show you this window once. Nothing runs after it"));
        assert!(text.len() >= 800, "{text}");
        let (status, seen) = terminal.end();
        assert_eq!(status.success(), works, "{seen}");
        assert!(seen.contains("Nothing was run."), "{seen}");
    }
}

/// The engine of the real program, in a temporary folder as in every test. It would have to ask the
/// system, and doesn't.
#[test]
fn a_real_engine_in_a_temporary_folder_gets_no_window() {
    let home = with_sqlite("");
    good(&home.run(&["stop"]));
    let request = agent(
        &home,
        &["request", "shop", "delete from orders", "--reason", REASON],
    )
    .output()
    .unwrap();
    let said = bad(&request);
    assert!(said.contains("doesn't ask the system"), "{said}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn postgres_tells_how_many_rows_and_undoes_everything() {
    let home = Home::new("");
    let name = unique("ask");
    good(&home.add("admin", &server("postgres", 54329)));
    let _end = AtTheEnd {
        home: &home,
        connection: "admin",
        statements: vec![
            format!("drop schema {name} cascade"),
            format!("drop role {name}"),
        ],
    };
    run(
        &home,
        "admin",
        &format!("create role {name} login password 'x'"),
    );
    run(
        &home,
        "admin",
        &format!("create schema {name} authorization {name}"),
    );
    let shop = server("postgres", 54329)
        .replace("user = \"querent\"", &format!("user = \"{name}\""))
        .replace("password = \"querent\"", "password = \"x\"");
    good(&home.add("shop", &shop));
    let create = format!("create table {name}.t as select generate_series(1, 1000) as id");
    run(&home, "shop", &create);
    run(&home, "shop", &format!("analyze {name}.t"));

    let mut terminal = approve(&home);
    let agent = request(
        &home,
        "shop",
        &format!("delete from {name}.t where id <= 7"),
    );
    terminal.expect("The statement: delete 7 rows of");
    terminal.expect(READY);
    terminal.press_until(b"p", "rows=7");
    terminal.expect("can be far off");
    agree(&home, &mut terminal);
    terminal.expect("Changed: 7 rows.");
    let (worked, said) = answer(agent);
    assert!(worked && said.contains("Changed: 7 rows."), "{said}");
    // Also what would change the schema.
    let sql = format!("create table {name}.u (a int); delete from {name}.t; drop table nowhere");
    let agent = request(&home, "shop", &sql);
    agree(&home, &mut terminal);
    terminal.expect("Statement 3 of 3 failed. Nothing is saved.");
    assert!(!answer(agent).0);
    let count = format!("select count(*) from {name}.t");
    assert_eq!(value(&home, "shop", &count), "993");
    // What can't be in a transaction runs without one.
    let sql = format!("create index concurrently i on {name}.t (id)");
    let agent = request(&home, "shop", &sql);
    terminal.expect("CAN'T BE UNDONE");
    assert!(agree(&home, &mut terminal).contains("This can't be undone."));
    terminal.expect("The statement ran, without a transaction.");
    assert!(answer(agent).0);
    let indexes = format!("select count(*) from pg_indexes where schemaname = '{name}'");
    assert_eq!(value(&home, "shop", &indexes), "1");
    let tables = format!("select count(*) from pg_tables where schemaname = '{name}'");
    assert_eq!(value(&home, "shop", &tables), "1");
    leave(terminal);
}

/// These commit by themselves at `create table`.
fn saves_a_part(kind: &str, port: u16) {
    let home = Home::new("");
    good(&home.add("shop", &server(kind, port)));
    let name = unique("ask");
    let _end = AtTheEnd {
        home: &home,
        connection: "shop",
        statements: vec![format!("drop table {name}"), format!("drop table {name}b")],
    };
    run(
        &home,
        "shop",
        &format!("create table {name} (id int primary key)"),
    );
    let mut terminal = approve(&home);
    let agent = request(
        &home,
        "shop",
        &format!("insert into {name} values (1); insert into {name} values (2)"),
    );
    terminal.expect("It runs in one transaction.");
    agree(&home, &mut terminal);
    terminal.expect("Changed by each statement: 1: 1 row, 2: 1 row.");
    assert!(answer(agent).0);
    let sql = format!("insert into {name} values (3); insert into {name} values (1)");
    let agent = request(&home, "shop", &sql);
    agree(&home, &mut terminal);
    terminal.expect("Statement 2 of 2 failed. Nothing is saved.");
    assert!(!answer(agent).0);
    let count = format!("select count(*) from {name}");
    assert_eq!(value(&home, "shop", &count), "2");
    let sql = format!(
        "insert into {name} values (4); create table {name}b (id int);\n\
         insert into {name} values (5); insert into {name} values (1)"
    );
    let agent = request(&home, "shop", &sql);
    terminal.expect("CAN'T BE UNDONE COMPLETELY");
    agree(&home, &mut terminal);
    terminal.expect("Statement 4 of 4 failed. Saved is only what the first 2 statements did");
    let (worked, said) = answer(agent);
    assert!(!worked && said.contains("the first 2 statements"), "{said}");
    assert_eq!(value(&home, "shop", &count), "3");
    leave(terminal);
}

/// Without the right `TRIGGER`, all questions are warnings. The test of the connection says so, and
/// what it prints ends it.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn the_test_of_a_connection_names_the_right_that_is_missing() {
    for port in [33069, 33079] {
        let home = Home::new("");
        let root = server("mysql", port).replace("user = \"querent\"", "user = \"root\"");
        good(&home.add("root", &root));
        let name = unique("ask");
        let _end = AtTheEnd {
            home: &home,
            connection: "root",
            statements: vec![
                format!("drop database {name}"),
                format!("drop user '{name}'@'%'"),
            ],
        };
        for sql in [
            format!("create database {name}"),
            format!("create table {name}.t (id int)"),
            format!("create user '{name}'@'%' identified by 'only-a-test'"),
            format!("grant select, update on {name}.* to '{name}'@'%'"),
        ] {
            run(&home, "root", &sql);
        }
        let own = format!(
            "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"{name}\"\n\
             user = \"{name}\"\npassword = \"only-a-test\"\nagents = \"rows\"\n"
        );
        good(&home.add("quiet", &own));
        let asks = home.add("shop", &format!("{own}agent-changes = \"ask\"\n"));
        good(&asks);
        assert!(text(&asks.stderr).contains("querent connection test shop"));
        let test = |connection: &str| {
            let output = home.run(&["connection", "test", connection]);
            assert!(good(&output).contains("Connected to"));
            text(&output.stderr)
        };
        assert!(!test("quiet").contains("TRIGGER"));
        assert!(!test("root").contains("TRIGGER"));
        let said = test("shop");
        assert!(
            said.contains("MAYBE MORE") && said.contains("`TRIGGER`"),
            "{said}"
        );
        let grant = said.lines().map(|line| line.trim_start_matches([' ', '|']));
        let mut grant = grant.filter(|line| line.starts_with("grant trigger on "));
        let grant = grant.next_back().unwrap_or_else(|| panic!("{said}"));
        // Agents hear nothing of it.
        let agent = agent(&home, &["connection", "test", "shop"])
            .output()
            .unwrap();
        assert!(!text(&agent.stderr).contains("TRIGGER"));
        run(&home, "root", grant);
        assert!(!test("shop").contains("TRIGGER"));
        let mut terminal = approve(&home);
        let sql = format!("update {name}.t set id = 1 where id = 2");
        let agent = request(&home, "shop", &sql);
        let window = agree(&home, &mut terminal);
        assert!(!window.contains("MAYBE"), "{window}");
        assert!(answer(agent).0);
        leave(terminal);
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn mysql_says_what_it_has_saved_by_itself() {
    saves_a_part("mysql", 33069);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn mariadb_says_what_it_has_saved_by_itself() {
    saves_a_part("mysql", 33079);
}

/// MariaDB drops the first table and then finds that there is no other one.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_drop_that_fails_halfway_is_never_said_to_have_done_nothing() {
    for (port, is_kept, expected) in [
        (33069, "1", "Nothing is saved."),
        (33079, "0", "Nobody knows how much is saved."),
    ] {
        let home = Home::new("");
        good(&home.add("shop", &server("mysql", port)));
        let name = unique("ask");
        let _end = AtTheEnd {
            home: &home,
            connection: "shop",
            statements: vec![format!("drop table if exists {name}")],
        };
        run(&home, "shop", &format!("create table {name} (id int)"));
        let mut terminal = approve(&home);
        let agent = request(&home, "shop", &format!("drop table {name}, {name}_nowhere"));
        agree(&home, &mut terminal);
        terminal.expect(expected);
        let (worked, said) = answer(agent);
        assert!(!worked && said.contains(expected), "{said}");
        leave(terminal);
        let count =
            format!("select count(*) from information_schema.tables where table_name = '{name}'");
        assert_eq!(value(&home, "shop", &count), is_kept);
    }
}

/// A rollback leaves alone what is in a table of MyISAM.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn what_a_rollback_cannot_undo_leaves_doubt() {
    let home = Home::new("");
    good(&home.add("shop", &server("mysql", 33069)));
    let name = unique("ask");
    let _end = AtTheEnd {
        home: &home,
        connection: "shop",
        statements: vec![format!("drop table {name}")],
    };
    run(
        &home,
        "shop",
        &format!("create table {name} (id int primary key) engine = myisam"),
    );
    let mut terminal = approve(&home);
    let sql = format!("insert into {name} values (1); insert into {name}_nowhere values (1)");
    let agent = request(&home, "shop", &sql);
    terminal.expect("MAYBE MORE, because");
    terminal.expect("has an engine that can't undo a change");
    terminal.expect("CAN'T BE UNDONE COMPLETELY");
    agree(&home, &mut terminal);
    terminal.expect("Nobody knows how much is saved.");
    assert!(!answer(agent).0);
    leave(terminal);
    assert_eq!(
        value(&home, "shop", &format!("select count(*) from {name}")),
        "1"
    );
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn oracle_says_what_it_has_saved_by_itself() {
    saves_a_part("oracle", 15219);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn redis_runs_all_commands_together_and_undoes_nothing() {
    let home = Home::new("");
    let toml = server("redis", 63799).replace("database = \"querent\"\n", "");
    good(&home.add("cache", &toml));
    let key = unique("ask");
    let mut terminal = approve(&home);
    let agent = request(&home, "cache", &format!("set {key} 1 ex 600\nincr {key}"));
    terminal.expect("Redis undoes nothing");
    agree(&home, &mut terminal);
    terminal.expect("All 2 commands ran.");
    assert!(answer(agent).0);
    let agent = request(&home, "cache", &format!("incr {key}\nlpush {key} a"));
    agree(&home, &mut terminal);
    terminal.expect("Some of the commands failed.");
    // The agent learns which kind of error it was.
    let (worked, said) = answer(agent);
    assert!(!worked && said.contains("WRONGTYPE"), "{said}");
    assert_eq!(value(&home, "cache", &format!("get {key}")), "3");
    leave(terminal);
    run(&home, "cache", &format!("del {key}"));
}
