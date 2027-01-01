//! An import next to others who use, change or guard the same table. The server says when
//! somebody waits, so that no test has to guess.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs, thread,
    time::{Duration, Instant},
};

use querent_core::{DatabaseKind, Profile, demo::test_database};

use common::{
    CTRL_C, Terminal,
    home::{Home, add_server, bad, good, sql, text, unique},
    script::Server,
};

/// Both kinds of server that the driver of MySQL is for.
const MYSQL: [(&str, u16); 2] = [("my", 33069), ("maria", 33079)];
const WAITING: &str = "Waiting for the table, which somebody else is using";

/// Adds a connection for a user whose password is `querent`.
fn add_user(home: &Home, name: &str, kind: &str, port: u16, user: &str) {
    let profile = format!(
        "kind = \"{kind}\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
         user = \"{user}\"\npassword = \"querent\"\n"
    );
    good(&home.add(name, &profile));
}

/// Starts an import of 1.75, and waits for its question.
fn import(home: &Home, connection: &str, table: &str) -> Terminal {
    fs::write(home.path("x.csv"), "v\n1.75\n").unwrap();
    let mut terminal = home.terminal(&["import", connection, table, "x.csv"]);
    terminal.wait_longer();
    terminal.expect("Import 1 row into");
    terminal
}

fn took_nothing(terminal: Terminal) {
    let (status, seen) = terminal.end();
    assert!(!status.success(), "{seen}");
    assert!(
        seen.contains("the table has changed since the file was compared with it"),
        "{seen}"
    );
    assert!(seen.contains("nothing was imported"), "{seen}");
}

/// Somebody has begun to change a table, and ends it only when the import waits for that. Without
/// a lock the 1.75 would become a 2, without a word.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_table_that_changes_while_the_import_waits_for_it_takes_nothing() {
    let home = Home::new("");
    let kind = DatabaseKind::Postgres;
    let mut other = Server::connect(kind, 54329);
    // With the second one, a transaction sees everything as it was at its beginning.
    for isolation in ["read committed", "repeatable read"] {
        let name = unique("lock");
        other.run(&format!("create table {name} (v numeric(10,2))"));
        other.run(&format!("create role {name} login password 'querent'"));
        other.run(&format!(
            "alter role {name} set default_transaction_isolation = '{isolation}'"
        ));
        other.run(&format!("grant select, insert on {name} to {name}"));
        add_user(&home, "guest", "postgres", 54329, &name);

        let mut terminal = import(&home, "guest", &name);
        other.run("begin");
        other.run(&format!("alter table {name} alter v type numeric(10,0)"));
        terminal.press(b"y\n");
        other.wait_for(
            &format!(
                "select count(*) from pg_locks where not granted and relation = '{name}'::regclass"
            ),
            "1",
            &mut terminal,
        );
        other.run("commit");
        took_nothing(terminal);
        assert_eq!(other.run(&format!("select count(*) from {name}")), "0");

        good(&home.run(&["connection", "remove", "guest", "--yes"]));
        other.run(&format!("drop table {name}"));
        other.run(&format!("drop role {name}"));
    }
    other.close();
}

/// The same for MySQL and MariaDB.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_table_of_mysql_that_changes_while_the_import_waits_for_it_takes_nothing() {
    let home = Home::new("");
    for (name, port) in MYSQL {
        add_server(&home, name, "mysql", port);
        let table = unique("lock");
        let mut other = Server::connect(DatabaseKind::Mysql, port);
        other.run(&format!("create table {table} (v decimal(10,2))"));
        let mut terminal = import(&home, name, &table);
        other.run(&format!("lock tables {table} write"));
        terminal.press(b"y\n");
        other.wait_for(
            &format!(
                "select count(*) from information_schema.processlist \
                 where state = 'Waiting for table metadata lock' and info like '%{table}%'"
            ),
            "1",
            &mut terminal,
        );
        other.run(&format!("alter table {table} modify v decimal(10,0)"));
        other.run("unlock tables");
        took_nothing(terminal);
        assert_eq!(other.run(&format!("select count(*) from {table}")), "0");
        other.run(&format!("drop table {table}"));
        other.close();
    }
}

/// The same for Oracle, where changing a table gives up every lock first. So the change waits for
/// a third one, and the import behind it.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_table_of_oracle_that_changes_while_the_import_waits_for_it_takes_nothing() {
    let (kind, port) = (DatabaseKind::Oracle, 15219);
    let home = Home::new("");
    add_server(&home, "ora", "oracle", port);
    let table = unique("lock").to_uppercase();
    let mut holder = Server::connect(kind, port);
    holder.run(&format!("create table {table} (v varchar2(10))"));
    let mut terminal = import(&home, "ora", &table);
    holder.run(&format!("lock table {table} in exclusive mode"));
    let change = format!("alter table {table} modify v varchar2(20)");
    let changing = thread::spawn(move || {
        let mut other = Server::connect(kind, port);
        other.run("alter session set ddl_lock_timeout = 300");
        other.run(&change);
        other.close();
    });
    // Only this user may see who waits. `v$lock` doesn't always have all of them.
    let mut admin = Server::connect_as(Profile {
        user: Some("system".to_owned()),
        ..test_database(kind, port)
    });
    let waiting = format!(
        "select count(*) from v$session s join dba_objects o on o.object_id = s.p2 \
         where s.event = 'enq: TM - contention' and s.state = 'WAITING' and o.object_name = '{table}'"
    );
    admin.wait_for(&waiting, "1", &mut terminal);
    terminal.press(b"y\n");
    admin.wait_for(&waiting, "2", &mut terminal);
    holder.run("rollback");
    took_nothing(terminal);
    changing.join().unwrap();
    assert_eq!(holder.run(&format!("select count(*) from {table}")), "0");
    holder.run("rollback");
    holder.run(&format!("drop table {table} purge"));
    holder.close();
    admin.close();
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn whoever_waits_for_a_table_can_leave() {
    let home = Home::new("");
    add_server(&home, "pg", "postgres", 54329);
    let table = unique("lock");
    let mut other = Server::connect(DatabaseKind::Postgres, 54329);
    other.run(&format!("create table {table} (v numeric(10,2))"));
    let mut terminal = import(&home, "pg", &table);
    other.run("begin");
    other.run(&format!("lock table {table}"));
    terminal.press(b"y\n");
    terminal.wait_for(WAITING);
    terminal.wait_for("Ctrl-C leaves.");
    terminal.press(CTRL_C);
    let (status, seen) = terminal.end();
    assert!(!status.success(), "{seen}");
    assert!(seen.contains("cancelled. Nothing was imported."), "{seen}");
    other.run("rollback");
    assert_eq!(other.run(&format!("select count(*) from {table}")), "0");
    other.run(&format!("drop table {table}"));
    other.close();
}

/// The server for the tests doesn't listen while it waits for a lock, as many others.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn whoever_waits_for_a_table_of_oracle_can_leave_although_it_does_not_listen() {
    let home = Home::new("");
    add_server(&home, "ora", "oracle", 15219);
    let table = unique("lock");
    let mut other = Server::connect(DatabaseKind::Oracle, 15219);
    other.run(&format!("create table {table} (v number(10,2))"));
    let mut terminal = import(&home, "ora", &table);
    other.run(&format!("lock table {table} in exclusive mode"));
    terminal.press(b"y\n");
    terminal.wait_for("Ctrl-C leaves.");
    terminal.press(CTRL_C);
    let pressed = Instant::now();
    let (status, seen) = terminal.end();
    // After 30 seconds the engine gives up the connection, and nobody should wait for that.
    assert!(pressed.elapsed() < Duration::from_secs(20), "{seen}");
    assert!(!status.success(), "{seen}");
    assert!(seen.contains("cancelled. Nothing was imported."), "{seen}");
    other.run("rollback");
    // The engine may still have to give up what it got now.
    other.run("alter session set ddl_lock_timeout = 300");
    assert_eq!(other.run(&format!("select count(*) from {table}")), "0");
    other.run(&format!("drop table {table} purge"));
    other.close();
}

/// Such a user can't lock the table before the first row.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn whoever_may_only_insert_can_import() {
    let home = Home::new("");
    let name = unique("insert");
    let mut admin = Server::connect(DatabaseKind::Postgres, 54329);
    admin.run(&format!("create table {name} (v numeric(10,2), j jsonb)"));
    admin.run(&format!("create role {name} login password 'querent'"));
    admin.run(&format!("grant insert (v) on {name} to {name}"));
    add_user(&home, "guest", "postgres", 54329, &name);
    let terminal = import(&home, "guest", &name);
    admin.run(&format!("alter table {name} alter v type numeric(10,0)"));
    let mut terminal = terminal;
    terminal.press(b"y\n");
    took_nothing(terminal);
    admin.run(&format!("alter table {name} alter v type numeric(10,2)"));
    let taken = home.run(&["import", "guest", &name, "x.csv", "--yes"]);
    let stored = admin.run(&format!("select string_agg(v::text, ',') from {name}"));
    admin.run(&format!("drop table {name}"));
    admin.run(&format!("drop role {name}"));
    admin.close();
    good(&taken);
    assert_eq!(stored, "1.75");
}

/// Nor may this one make the temporary table that JSON is compared with, and the user hears of it.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn whoever_may_only_insert_can_import_into_mysql_and_mariadb() {
    for (kind, port) in MYSQL {
        let home = Home::new("");
        let name = unique("ins");
        let mut admin = Server::connect_as(Profile {
            user: Some("root".to_owned()),
            ..test_database(DatabaseKind::Mysql, port)
        });
        admin.run(&format!(
            "create table {name} (v decimal(10,2), s set('a','b'))"
        ));
        admin.run(&format!("create user '{name}'@'%' identified by 'querent'"));
        admin.run(&format!("grant insert on {name} to '{name}'@'%'"));
        add_user(&home, "guest", "mysql", port, &name);
        fs::write(home.path("x.csv"), "v,s\n1.75,\"b,a\"\n").unwrap();
        let taken = home.run(&["import", "guest", &name, "x.csv", "--yes"]);
        let stored = admin.run(&format!("select concat(v, ' ', s) from {name}"));
        admin.run(&format!("drop table {name}"));
        admin.run(&format!("drop user '{name}'@'%'"));
        admin.close();
        let said = good(&taken);
        assert!(
            said.contains("\"s\": 1 value could not be compared"),
            "{kind}: {said}"
        );
        assert_eq!(stored, "1.75 a,b", "{kind}");
    }
}

/// The check of a domain runs for every cast, and it can do anything. Nobody has agreed to that
/// before the question.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn nothing_changes_before_somebody_agrees() {
    let home = Home::new("");
    add_server(&home, "pg", "postgres", 54329);
    let schema = unique("before");
    let mut admin = Server::connect(DatabaseKind::Postgres, 54329);
    for statement in [
        "create schema {s}",
        "create table {s}.other (id int)",
        "insert into {s}.other values (1)",
        "create function {s}.f(t text) returns boolean language plpgsql as \
         $$ begin delete from {s}.other; return true; end $$",
        "create domain {s}.d as jsonb check ({s}.f(value::text))",
        "create table {s}.t (v {s}.d)",
    ] {
        admin.run(&statement.replace("{s}", &schema));
    }
    let count = format!("select count(*) from {schema}.other");
    let mut terminal = import(&home, "pg", &format!("{schema}.t"));
    terminal.press(b"n\n");
    let (status, seen) = terminal.end();
    let before = admin.run(&count);
    let import = ["import", "pg", &format!("{schema}.t"), "x.csv"];
    let unasked = home.run(&import);
    let without = admin.run(&count);
    let agreed = home.run(&[&import[..], &["--yes"]].concat());
    let after = admin.run(&count);
    admin.run(&format!("drop schema {schema} cascade"));
    admin.close();
    assert!(!status.success(), "{seen}");
    assert!(seen.contains("1 value could not be compared"), "{seen}");
    assert_eq!(before, "1");
    bad(&unasked);
    assert_eq!(without, "1");
    good(&agreed);
    assert_eq!(after, "0");
}

/// A trigger of an import may read a table of which this user sees only some rows. Only an export
/// insists on all of them.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_trigger_may_read_what_a_policy_guards() {
    let home = Home::new("");
    let name = unique("policy");
    let mut admin = Server::connect(DatabaseKind::Postgres, 54329);
    for statement in [
        "create role {s} login password 'querent'",
        "create schema {s} authorization {s}",
        "create table {s}.guarded (id int)",
        "insert into {s}.guarded values (1), (2)",
        "alter table {s}.guarded enable row level security",
        "create policy few on {s}.guarded using (id = 1)",
        "grant select on {s}.guarded to {s}",
        "create table {s}.t (v numeric(10,2), seen int)",
        "grant select, insert on {s}.t to {s}",
        "create function {s}.f() returns trigger language plpgsql as \
         $$ begin new.seen = (select count(*) from {s}.guarded); return new; end $$",
        "create trigger x before insert on {s}.t for each row execute function {s}.f()",
    ] {
        admin.run(&statement.replace("{s}", &name));
    }
    add_user(&home, "guest", "postgres", 54329, &name);
    fs::write(home.path("x.csv"), "v\n1.75\n").unwrap();
    let taken = home.run(&["import", "guest", &format!("{name}.t"), "x.csv", "--yes"]);
    let seen = admin.run(&format!("select seen from {name}.t"));
    let file = home.run(&["export", "guest", &format!("{name}.guarded")]);
    admin.run(&format!("drop schema {name} cascade"));
    admin.run(&format!("drop role {name}"));
    admin.close();
    good(&taken);
    assert_eq!(seen, "1");
    let said = bad(&file);
    assert!(said.contains("may see only some of the rows"), "{said}");
}

/// The engine keeps the catalog, and doesn't hear of what others do.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn an_export_has_the_columns_that_others_have_added() {
    let home = Home::new("");
    add_server(&home, "pg", "postgres", 54329);
    let table = unique("added");
    let mut other = Server::connect(DatabaseKind::Postgres, 54329);
    other.run(&format!("create table {table} (id int)"));
    other.run(&format!("insert into {table} values (1)"));
    let export = ["export", "pg", &table];
    let before = text(&home.run(&export).stdout);
    other.run(&format!("alter table {table} add x text default 'a'"));
    let after = text(&home.run(&export).stdout);
    sql(&home, "pg", &format!("drop table {table}"));
    other.close();
    assert_eq!(before, "id\n1\n");
    assert_eq!(after, "id,x\n1,a\n");
}
