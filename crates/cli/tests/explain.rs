//! `querent explain` as a person uses it. The tools for agents are tested in `mcp.rs`.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    process::Output,
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use common::{
    Terminal,
    home::{Home, bad, good},
    screen::screen,
};

/// A name of its own for what a test makes on a shared server. The clock alone repeats between
/// threads that ask it at the same moment.
fn unique(start: &str) -> String {
    static LAST: AtomicU32 = AtomicU32::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let number = LAST.fetch_add(1, Ordering::Relaxed);
    // Short enough for a user of any of them.
    format!("{start}{:x}{number}", now.as_nanos() % (1 << 48))
}

fn sqlite(home: &Home, name: &str, more: &str) {
    let file = home.path("shop.db");
    if !file.exists() {
        fs::write(&file, "").unwrap();
    }
    let profile = format!(
        "kind = \"sqlite\"\ndatabase = \"{}\"\n{more}",
        file.display()
    );
    good(&home.add(name, &profile));
}

fn count(home: &Home, connection: &str, table: &str) -> String {
    let output = home.run(&["run", connection, &format!("select count(*) from {table}")]);
    good(&output).lines().nth(1).unwrap().to_owned()
}

#[test]
fn a_plan_runs_nothing_and_says_what_it_cannot_take() {
    let home = Home::new("");
    sqlite(&home, "shop", "");
    good(&home.run(&["run", "shop", "create table t (id int primary key, n int)"]));
    good(&home.run(&["run", "shop", "insert into t values (1, 1)"]));
    let plan = good(&home.run(&["explain", "shop", "select * from t where id = 1"]));
    assert!(plan.contains("SEARCH t USING"), "{plan}");
    let plan = good(&home.run(&["explain", "shop", "delete from t"]));
    assert_eq!(count(&home, "shop", "t"), "1", "{plan}");
    for sql in [
        "pragma journal_mode = delete",
        "analyze",
        "explain delete from t",
    ] {
        let error = bad(&home.run(&["explain", "shop", sql]));
        assert!(error.contains("begins with select"), "{sql}: {error}");
    }
    let error = bad(&home.run(&["explain", "shop", "select 1; delete from t"]));
    assert!(error.contains("more than one statement"), "{error}");
    let error = bad(&home.run(&["explain", "shop", "--analyze", "select 1"]));
    assert!(error.contains("can't measure"), "{error}");
    assert_eq!(count(&home, "shop", "t"), "1");
}

#[test]
fn redis_has_no_plans_and_says_so() {
    let home = Home::new("");
    good(&home.add(
        "cache",
        "kind = \"redis\"\nhost = \"127.0.0.1\"\nport = 1\n",
    ));
    // Nothing listens there, and nothing is asked of it for this answer.
    let error = bad(&home.run(&["explain", "cache", "get a"]));
    assert!(error.contains("Redis has no query plans"), "{error}");
}

/// A table of its own on PostgreSQL, with a connection to it, dropped at the end.
struct Schema<'a> {
    home: &'a Home,
    name: String,
}

impl<'a> Schema<'a> {
    fn new(home: &'a Home) -> Self {
        let name = unique("querent_explain_");
        let port = std::env::var("QUERENT_TEST_POSTGRES_PORT").unwrap_or("54329".to_owned());
        let profile = format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
             user = \"querent\"\npassword = \"querent\"\n"
        );
        good(&home.add("shop", &profile));
        good(&home.add("live", &format!("{profile}production = true\n")));
        let schema = Self { home, name };
        schema.run(&format!("create schema {}", schema.name));
        let table = format!("create table {}.t (id int primary key, n int)", schema.name);
        schema.run(&table);
        schema.run(&format!("insert into {}.t values (1, 1)", schema.name));
        schema
    }

    fn run(&self, sql: &str) {
        good(&self.home.run(&["run", "shop", sql, "--yes"]));
    }

    fn count(&self) -> String {
        count(self.home, "shop", &format!("{}.t", self.name))
    }
}

impl Drop for Schema<'_> {
    fn drop(&mut self) {
        let sql = format!("drop schema if exists {} cascade", self.name);
        let _ = self.home.run(&["run", "shop", &sql, "--yes"]);
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn analyze_runs_the_statement_and_asks_first_when_it_may_write() {
    let home = Home::new("");
    let schema = Schema::new(&home);
    let table = format!("{}.t", schema.name);
    let select = format!("select * from {table}");
    let delete = format!("delete from {table}");

    // A read runs without a question, and nobody is there to answer one.
    let plan = good(&home.run(&["explain", "shop", "--analyze", &select]));
    assert!(
        plan.contains("actual time") && plan.contains("has run"),
        "{plan}"
    );
    // The plan alone writes nothing.
    good(&home.run(&["explain", "shop", &delete]));
    let error = bad(&home.run(&["explain", "shop", "--analyze", &delete]));
    assert!(error.contains("Say --yes"), "{error}");
    assert_eq!(schema.count(), "1");

    let ask = |connection: &str, sql: &str, answer: &str| {
        let arguments = ["explain", connection, "--analyze", sql];
        let mut terminal = Terminal::start(home.command(&arguments));
        terminal.answer("Run it?", answer);
        terminal.end()
    };
    let (status, seen) = ask("shop", &delete, "n");
    assert!(
        !status.success() && seen.contains("nothing was run"),
        "{seen}"
    );
    assert_eq!(schema.count(), "1");
    // On production also a read asks.
    let (status, seen) = ask("live", &select, "n");
    assert!(
        !status.success() && seen.contains("production database"),
        "{seen}"
    );
    let (status, seen) = ask("shop", &delete, "y");
    assert!(status.success() && seen.contains("has run"), "{seen}");
    assert_eq!(schema.count(), "0");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_plan_on_production_asks_when_planning_could_change_something() {
    let home = Home::new("");
    let schema = Schema::new(&home);
    let table = format!("{}.t", schema.name);
    good(&home.run(&["explain", "live", &format!("select * from {table}")]));
    let call = format!("select {}.f() from {table}", schema.name);
    schema.run(&format!(
        "create function {}.f() returns int language sql immutable as 'select 1'",
        schema.name
    ));
    let error = bad(&home.run(&["explain", "live", &call]));
    assert!(error.contains("production database"), "{error}");
    let mut terminal = Terminal::start(home.command(&["explain", "live", &call]));
    terminal.answer("Explain it?", "y");
    let (status, seen) = terminal.end();
    assert!(status.success() && seen.contains("Seq Scan"), "{seen}");
}

/// The planner computes immutable and stable functions, and those can call one that writes. A
/// view hides the call, so nothing is asked, also on production.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn planning_in_postgres_cannot_write_through_a_view() {
    let home = Home::new("");
    let schema = Schema::new(&home);
    let name = &schema.name;
    schema.run(&format!("create table {name}.log (line text)"));
    schema.run(&format!(
        "create function {name}.w(x int) returns int language plpgsql volatile as \
         $$ begin insert into {name}.log values ('written'); return 1; end $$"
    ));
    for kind in ["immutable", "stable"] {
        schema.run(&format!(
            "create function {name}.{kind}_1(x int) returns int language plpgsql {kind} as \
             $$ begin return (select {name}.w(1)); end $$"
        ));
        schema.run(&format!(
            "create view {name}.v_{kind} as select * from {name}.t where id = {name}.{kind}_1(1)"
        ));
        for connection in ["shop", "live"] {
            let sql = format!("select * from {name}.v_{kind}");
            let error = bad(&home.run(&["explain", connection, &sql]));
            assert!(
                error.contains("read-only transaction"),
                "{connection} {kind}: {error}"
            );
            let log = count(&home, "shop", &format!("{name}.log"));
            assert_eq!(log, "0", "{connection} {kind}");
        }
    }
}

/// Oracle runs SQL macros while it parses, so also while it explains.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn planning_in_oracle_cannot_write_through_a_macro() {
    let home = Home::new("");
    let port = std::env::var("QUERENT_TEST_ORACLE_PORT").unwrap_or("15219".to_owned());
    let profile = |user: &str, password: &str| {
        format!(
            "kind = \"oracle\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"FREEPDB1\"\n\
             user = \"{user}\"\npassword = \"{password}\"\n"
        )
    };
    good(&home.add("system", &profile("system", "querent")));
    let owner = unique("q10am");
    let system = |sql: &str| home.run(&["run", "system", sql, "--yes"]);
    good(&system(&format!(
        "create user {owner} identified by \"only-a-test\" quota unlimited on users"
    )));
    let drop = DroppedBy(&home, "system", format!("drop user {owner} cascade"));
    good(&system(&format!(
        "grant create session, create table, create view, create procedure to {owner}"
    )));
    good(&home.add("shop", &profile(&owner, "only-a-test")));
    good(&home.add(
        "live",
        &format!("{}production = true\n", profile(&owner, "only-a-test")),
    ));
    let run = |sql: &str| good(&home.run(&["run", "shop", sql, "--yes"]));
    run("create table t (a number)");
    run("create table log (line varchar2(10))");
    run(
        "create function m return varchar2 sql_macro(scalar) is pragma autonomous_transaction; \
         begin insert into log values ('written'); commit; return '1'; end;",
    );
    run("create view v as select * from t where a = m()");
    // Making the view has run the macro already.
    let before = count(&home, "shop", "log");
    for connection in ["shop", "live"] {
        let output = home.run(&["explain", connection, "select * from v", "--yes"]);
        let said = String::from_utf8_lossy(&output.stderr);
        assert_eq!(count(&home, "shop", "log"), before, "{connection}: {said}");
    }
    // The plan of a change of rows is shown, and nothing changes.
    run("insert into t values (1)");
    for sql in ["update t set a = 2", "delete from t"] {
        let plan = good(&home.run(&["explain", "shop", sql]));
        assert!(plan.contains("STATEMENT"), "{plan}");
    }
    assert_eq!(count(&home, "shop", "t where a = 1"), "1");
    // A macro can switch the read-only session off again, so on production every plan asks.
    run(
        "create function off return varchar2 sql_macro(scalar) is pragma autonomous_transaction; \
         begin execute immediate 'alter session set read_only = false'; \
         insert into log values ('written'); commit; return '1'; end;",
    );
    run("create view w as select * from t where a = off()");
    let before = count(&home, "shop", "log");
    for sql in ["select * from w", "select * from t", "update t set a = 2"] {
        let error = bad(&home.run(&["explain", "live", sql]));
        assert!(error.contains("a SQL macro can write"), "{sql}: {error}");
        assert!(error.contains("Say --yes"), "{sql}: {error}");
    }
    assert_eq!(count(&home, "shop", "log"), before);
    let plan = good(&home.run(&["explain", "live", "select * from t", "--yes"]));
    assert!(plan.contains("TABLE ACCESS"), "{plan}");
    drop.0.run(&["connection", "list"]);
}

/// A statement that something drops at the end of the test, also when it fails.
struct DroppedBy<'a>(&'a Home, &'static str, String);

impl Drop for DroppedBy<'_> {
    fn drop(&mut self) {
        // Sessions of the user need a moment until they are gone.
        for _ in 0..50 {
            let output = self.0.run(&["run", self.1, &self.2, "--yes"]);
            if output.status.success() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

/// `--analyze` says that a statement did not run only when that is the whole answer of MySQL.
/// The words can also be a part of the statement.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_text_in_the_statement_does_not_say_that_it_did_not_run() {
    let home = Home::new("");
    good(&home.add(
        "root",
        "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = 33069\nuser = \"root\"\n\
         password = \"querent\"\n",
    ));
    let name = unique("querent_explain_");
    let run = |sql: &str| home.run(&["run", "root", sql, "--yes"]);
    good(&run(&format!("create database {name}")));
    let drop = DroppedBy(&home, "root", format!("drop database {name}"));
    good(&run(&format!(
        "create table {name}.t (id int primary key, note text)"
    )));
    good(&run(&format!("insert into {name}.t values (1, 'a')")));
    let analyze = |sql: &str| good(&home.run(&["explain", "root", "--analyze", "--yes", sql]));
    let not_run = "<not executable by iterator executor>";
    let said = analyze(&format!("select * from {name}.t where note <> '{not_run}'"));
    assert!(said.contains("The statement has run."), "{said}");
    // A change of one table is not measured, and not run.
    let said = analyze(&format!("delete from {name}.t"));
    assert!(said.contains("did not run"), "{said}");
    assert_eq!(count(&home, "root", &format!("{name}.t")), "1");
    drop.0.run(&["connection", "list"]);
}

/// A login of the administrator and a database of its own on MySQL, or on MariaDB with
/// `QUERENT_TEST_MYSQL_PORT=33079`, with a function that writes into the table `log`.
fn with_mysql(test: impl FnOnce(&Home, &str)) {
    let home = Home::new("");
    let port = std::env::var("QUERENT_TEST_MYSQL_PORT").unwrap_or("33069".to_owned());
    let profile = format!(
        "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = {port}\nuser = \"root\"\n\
         password = \"querent\"\n"
    );
    good(&home.add("root", &profile));
    good(&home.add("live", &format!("{profile}production = true\n")));
    let name = unique("querent_explain_");
    let run = |sql: &str| good(&home.run(&["run", "root", sql, "--yes"]));
    run(&format!("create database {name}"));
    let drop = DroppedBy(&home, "root", format!("drop database {name}"));
    run(&format!(
        "create table {name}.t (id int primary key auto_increment, n int)"
    ));
    run(&format!("insert into {name}.t values (1, 1)"));
    run(&format!(
        "create table {name}.log (id int primary key auto_increment, n int)"
    ));
    run(&format!(
        "create function {name}.f() returns int deterministic modifies sql data begin \
         insert into {name}.log (n) values (1); return 1; end"
    ));
    run(&format!(
        "create view {name}.v as select * from {name}.t where n = {name}.f()"
    ));
    test(&home, &name);
    drop.0.run(&["connection", "list"]);
}

/// The plan of a write runs in a transaction that is rolled back, also when a function writes
/// while MariaDB plans.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_plan_of_a_write_in_mysql_leaves_nothing_behind() {
    with_mysql(|home, name| {
        for sql in [
            format!("update {name}.t set n = 2 where id = 1"),
            format!("delete from {name}.t where id = 1"),
            format!("insert into {name}.t (n) values (3)"),
            format!("update {name}.t set n = {name}.f() where id = 1"),
            // A query that the server refuses in a read-only transaction.
            format!("select * from (select {name}.f() as x) a"),
        ] {
            for connection in ["root", "live"] {
                let output = home.run(&["explain", connection, &sql, "--yes"]);
                let plan = good(&output);
                assert!(
                    plan.contains("SIMPLE")
                        || plan.contains("PRIMARY")
                        || plan.contains("UPDATE")
                        || plan.contains("DELETE")
                        || plan.contains("INSERT"),
                    "{sql}: {plan}"
                );
            }
        }
        let count = |table: &str| count(home, "root", &format!("{name}.{table}"));
        assert_eq!(count("log"), "0");
        assert_eq!(count("t"), "1");
        let n = good(&home.run(&["run", "root", &format!("select n from {name}.t")]));
        assert_eq!(n.lines().nth(1), Some("1"), "{n}");
        // A query is planned where nothing can be written, also when a view hides the function:
        // what a function writes into a table without transactions would stay elsewhere.
        good(&home.run(&[
            "run",
            "root",
            &format!("alter table {name}.log engine = myisam"),
            "--yes",
        ]));
        let view = format!("select * from {name}.v");
        let derived = format!("select * from (select {name}.f() as x) a");
        for sql in [&view, &derived] {
            let output = home.run(&["explain", "root", sql]);
            let said = String::from_utf8_lossy(&output.stderr);
            // MySQL may see no reason to run the function, and then shows the plan.
            assert!(
                output.status.success() || said.contains("Say --yes to explain it there"),
                "{said}"
            );
            assert_eq!(count("log"), "0", "{sql}");
        }
    });
}

/// MariaDB refuses `for update` in a read-only transaction, though planning it writes nothing.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_query_that_the_server_refuses_to_plan_is_tried_elsewhere_after_a_question() {
    with_mysql(|home, name| {
        let sql = format!("select * from (select {name}.f() as x) a");
        let mut terminal = Terminal::start(home.command(&["explain", "root", &sql]));
        terminal.answer("Explain it there?", "n");
        let (status, seen) = terminal.end();
        assert!(
            !status.success() && seen.contains("nothing was run"),
            "{seen}"
        );
        let mut terminal = Terminal::start(home.command(&["explain", "root", &sql]));
        terminal.answer("Explain it there?", "y");
        let (status, seen) = terminal.end();
        assert!(status.success(), "{seen}");
        // What it wrote there was rolled back.
        assert_eq!(count(home, "root", &format!("{name}.log")), "0");
        // A query that writes nothing needs no question, with a function or without.
        let plain = format!("select abs(n) from {name}.t");
        good(&home.run(&["explain", "root", &plain]));
    });
}

/// MySQL changes no row when it measures a change, and `explain` says so. MariaDB runs it.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn analyze_says_whether_the_rows_of_a_change_were_changed() {
    with_mysql(|home, name| {
        let port = std::env::var("QUERENT_TEST_MYSQL_PORT").unwrap_or("33069".to_owned());
        let is_maria = port == "33079";
        let t = format!("{name}.t");
        let state = format!("select concat(count(*), ' ', sum(n)) from {t}");
        let state = || good(&home.run(&["run", "root", &state]));
        for sql in [
            format!("insert into {t} (n) values (5)"),
            format!("replace into {t} (id, n) values (1, 7)"),
            format!("insert into {t} (n) select n from {t}"),
            format!("update {t} a join {t} b on a.id = b.id set a.n = a.n + 1"),
            format!("delete {t} from {t} join (select 1) b where {t}.id > 1"),
        ] {
            let before = state();
            let said = good_said(&home.run(&["explain", "root", "--analyze", "--yes", &sql]));
            let did_change = state() != before;
            assert_eq!(did_change, is_maria, "{sql}");
            let expected = match is_maria {
                true => "The statement has run.",
                false => "changes no row",
            };
            assert!(said.contains(expected), "{sql}: {said}");
        }
    });
}

/// What a program that has worked said besides its output, on one line.
fn good_said(output: &Output) -> String {
    good(output);
    String::from_utf8_lossy(&output.stderr).replace('\n', " ")
}

/// People paste statements with their comments. An agent's text is taken as it is.
#[test]
fn a_person_may_put_a_comment_in_front() {
    let home = Home::new("");
    sqlite(&home, "shop", "agents = \"rows\"\n");
    good(&home.run(&["run", "shop", "create table t (a int)"]));
    let commented = "-- every row\n/* of t */ select * from t";
    let plan = good(&home.run(&["explain", "shop", commented]));
    assert!(plan.contains("SCAN t"), "{plan}");
    // Still nothing but the statement itself.
    for sql in [
        "-- x\npragma journal_mode = wal",
        "/* x */ explain select 1",
    ] {
        let error = bad(&home.run(&["explain", "shop", sql]));
        assert!(error.contains("begins with select"), "{error}");
    }
    let output = home
        .command_of(
            env!("CARGO_BIN_EXE_querent"),
            &["explain", "shop", commented],
        )
        .env("AI_AGENT", "1")
        .output()
        .unwrap();
    assert!(bad(&output).contains("no comment"), "{output:?}");
}

/// The question of `explain` breaks between words in a narrow window.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_question_of_explain_breaks_between_words() {
    let home = Home::new("");
    let schema = Schema::new(&home);
    let sql = format!("select * from {}.t", schema.name);
    for columns in [40, 60] {
        let arguments = ["explain", "live", "--analyze", &sql];
        let mut terminal = Terminal::sized(home.command(&arguments), columns);
        terminal.answer("[y/N]", "n");
        let (_, seen) = terminal.end();
        let shown = screen(&seen, columns);
        assert_eq!(shown.wrapped, 0, "{}", shown.text);
    }
}
