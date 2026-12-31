//! `querent explain` as a person uses it. The tools for agents are tested in `mcp.rs`.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

use common::{
    Terminal,
    home::{Home, bad, good},
};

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
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let name = format!("querent_explain_{:x}", now.as_nanos());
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

/// MariaDB runs functions while it plans, also those that write. MySQL doesn't, and both refuse
/// them in the read-only transaction that `explain` puts around a plan.
/// `QUERENT_TEST_MYSQL_PORT=33079` runs this against MariaDB.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn planning_in_mysql_cannot_write() {
    let home = Home::new("");
    let port = std::env::var("QUERENT_TEST_MYSQL_PORT").unwrap_or("33069".to_owned());
    let profile = format!(
        "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = {port}\nuser = \"root\"\n\
         password = \"querent\"\n"
    );
    good(&home.add("root", &profile));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let name = format!("querent_explain_{:x}", now.as_nanos());
    let run = |sql: &str| home.run(&["run", "root", sql, "--yes"]);
    good(&run(&format!("create database {name}")));
    let drop = Dropped(&home, format!("drop database {name}"));
    good(&run(&format!(
        "create table {name}.t (id int primary key auto_increment, n int)"
    )));
    good(&run(&format!(
        "create function {name}.f() returns int deterministic modifies sql data begin \
         insert into {name}.t (n) values (1); return 1; end"
    )));
    let sql = format!("select * from (select {name}.f() as x) a");
    let error = bad(&home.run(&["explain", "root", &sql]));
    assert!(error.contains("READ ONLY"), "{error}");
    assert_eq!(count(&home, "root", &format!("{name}.t")), "0");
    drop.0.run(&["connection", "list"]);
}

struct Dropped<'a>(&'a Home, String);

impl Drop for Dropped<'_> {
    fn drop(&mut self) {
        let _ = self.0.run(&["run", "root", &self.1, "--yes"]);
    }
}
