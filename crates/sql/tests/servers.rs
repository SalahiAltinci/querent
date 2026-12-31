//! Compares what this crate believes about MySQL and Oracle with real servers. There are no
//! drivers for them yet, so this uses the command line programs inside the containers.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::Write as _,
    process::{self, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use querent_core::{DatabaseKind, StatementClass};
use querent_sql::{Dialect, classify, split};

/// Runs a program in a container of `scripts/test-db.sh` and returns everything it prints.
fn inside(service: &str, command: &str, input: &str) -> String {
    let mut child = Command::new("docker")
        .args(["exec", "-i", &format!("querent-{service}-1"), "sh", "-c"])
        .arg(format!("{command} 2>&1"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_owned();
    // Next to reading, because both sides wait when nobody reads the output.
    let write = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().unwrap();
    let _ = write.join().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() || text.contains(MARK),
        "is the database there? `scripts/test-db.sh up {service}` starts it\n{text}"
    );
    text
}

/// Stands in front of the number of a statement in the output.
const MARK: &str = "@@querent ";

/// The lines of the output that `wanted` finds, by the number of the statement.
fn by_statement(output: &str, wanted: impl Fn(&str) -> bool) -> BTreeMap<usize, String> {
    let mut found = BTreeMap::<usize, String>::new();
    let mut current = usize::MAX;
    for line in output.lines() {
        if let Some((_, number)) = line.split_once(MARK) {
            current = number.trim().parse().unwrap();
        } else if wanted(line) {
            let lines = found.entry(current).or_default();
            writeln!(lines, "    {line}").unwrap();
        }
    }
    found
}

fn pieces(text: &str, dialect: Dialect) -> Vec<String> {
    let pieces = split(text, Some(dialect)).into_iter();
    pieces
        .filter(|piece| !piece.is_empty())
        .map(|piece| text[piece.body].to_owned())
        .collect()
}

/// A name for a schema that no other test has.
fn name() -> String {
    // Tests that begin at the same time can see the same time.
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("sql_{}_{}_{number}", process::id(), time.subsec_nanos())
}

fn report(wrong: &BTreeMap<usize, String>, statements: &[String]) -> String {
    let lines = wrong.iter().map(|(number, lines)| {
        let statement = statements.get(*number).map_or("the setup", String::as_str);
        format!("{statement}\n{lines}")
    });
    lines.collect()
}

/// A MySQL database of its own, which goes away at the end.
struct Mysql(String);

impl Mysql {
    fn create() -> Self {
        let database = Self(name());
        let setup = common::statements(DatabaseKind::Mysql).0;
        let more = include_str!("live/mysql.sql");
        let create = format!("create database {};", database.0);
        inside("mysql", MYSQL, &create);
        let output = database.run(&format!("{setup}\n{more}"));
        assert!(!output.contains("ERROR"), "{output}");
        database
    }

    fn run(&self, sql: &str) -> String {
        let marked = format!("select '{MARK}{}';\n", usize::MAX);
        inside("mysql", MYSQL, &format!("use {};\n{marked}{sql}", self.0))
    }

    /// `prepare` with the text as it is, whatever quotes mean at the moment.
    fn prepare(&self, statement: &str) -> String {
        let statement = statement.replace("shop.", &format!("{}.", self.0));
        let mut hex = String::new();
        for byte in statement.bytes() {
            write!(hex, "{byte:02x}").unwrap();
        }
        format!(
            "set @statement = convert(x'{hex}' using utf8mb4);\nprepare tried from @statement;\n"
        )
    }
}

impl Drop for Mysql {
    fn drop(&mut self) {
        inside("mysql", MYSQL, &format!("drop database {};", self.0));
    }
}

/// Goes on after an error, and prints it where it belongs.
const MYSQL: &str = "mysql --force --unbuffered --skip-column-names --raw \
                     --default-character-set=utf8mb4 -uroot -pquerent";

/// The settings that decide what quotes and backslashes mean.
const MODES: [&str; 4] = [
    "",
    "NO_BACKSLASH_ESCAPES",
    "ANSI_QUOTES",
    "NO_BACKSLASH_ESCAPES,ANSI_QUOTES",
];

#[test]
#[ignore = "needs scripts/test-db.sh up mysql"]
fn mysql_accepts_the_statements_without_marks() {
    let database = Mysql::create();
    let all = common::statements(DatabaseKind::Mysql).1.into_iter();
    let statements: Vec<String> = all.map(|(_, statement)| statement).collect();
    let mut sql = String::new();
    for (number, statement) in statements.iter().enumerate() {
        writeln!(sql, "select '{MARK}{number}';").unwrap();
        sql += &database.prepare(statement);
    }
    let output = database.run(&sql);
    let mut wrong = by_statement(&output, |line| line.starts_with("ERROR"));
    // Those that can't be prepared have to run, except for files, which nobody gives the server.
    let unprepared: Vec<usize> = wrong
        .iter()
        .filter(|(_, error)| error.contains("ERROR 1295"))
        .map(|(number, _)| *number)
        .collect();
    let mut sql = String::new();
    for &number in &unprepared {
        wrong.remove(&number);
        let statement = statements[number].replace("shop", &database.0);
        if !statement.starts_with("load data") {
            writeln!(sql, "select '{MARK}{number}';").unwrap();
            writeln!(sql, "delimiter @@@\n{statement}\n@@@\ndelimiter ;").unwrap();
            // `lock tables` keeps the next ones away.
            sql += "unlock tables;\n";
        }
    }
    let output = database.run(&sql);
    wrong.extend(by_statement(&output, |line| line.starts_with("ERROR")));
    assert!(wrong.is_empty(), "{}", report(&wrong, &statements));
}

#[test]
#[ignore = "needs scripts/test-db.sh up mysql"]
fn what_counts_as_reading_changes_nothing_in_mysql() {
    let database = Mysql::create();
    let all = common::statements(DatabaseKind::Mysql).1.into_iter();
    let statements: Vec<String> = all
        .map(|(_, statement)| statement)
        .filter(|statement| classify(statement, DatabaseKind::Mysql) == StatementClass::Read)
        .collect();
    assert!(statements.len() > 80, "only {}", statements.len());
    let mut sql = String::new();
    for mode in MODES {
        writeln!(sql, "set session sql_mode = '{mode}';").unwrap();
        for (number, statement) in statements.iter().enumerate() {
            writeln!(sql, "select '{MARK}{number}';").unwrap();
            sql += &database.prepare(statement);
            sql += "start transaction read only;\nexecute tried;\nrollback;\n";
            sql += "deallocate prepare tried;\n";
        }
    }
    let output = database.run(&sql);
    // Cannot execute the statement in a transaction that only reads.
    let wrong = by_statement(&output, |line| line.starts_with("ERROR 1792"));
    assert!(wrong.is_empty(), "{}", report(&wrong, &statements));
}

#[test]
#[ignore = "needs scripts/test-db.sh up mysql"]
fn what_writes_with_any_setting_of_mysql_never_counts_as_reading() {
    let database = Mysql::create();
    let statements = by_line(include_str!("live/mysql_writes.sql"));
    let mut sql = String::new();
    for mode in MODES {
        writeln!(sql, "set session sql_mode = '{mode}';").unwrap();
        for (number, statement) in statements.iter().enumerate() {
            writeln!(sql, "select '{MARK}{number}';\ndelete from victim;").unwrap();
            sql += &database.prepare(statement);
            sql += "execute tried;\ndeallocate prepare tried;\n";
            sql += "select concat('written ', count(*)) from victim having count(*) > 0;\n";
        }
    }
    let output = database.run(&sql);
    let written = by_statement(&output, |line| line.starts_with("written "));
    never_reads(&written, &statements, DatabaseKind::Mysql);
}

/// The statements of a file in which quotes don't mean the same to everybody. Each ends with a
/// semicolon at the end of a line.
fn by_line(text: &str) -> Vec<String> {
    let (_, statements) = text.split_once('\n').unwrap();
    let statements = statements.trim_end().split(";\n");
    statements
        .map(|statement| statement.trim_end_matches(';').to_owned())
        .collect()
}

fn never_reads(written: &BTreeMap<usize, String>, statements: &[String], kind: DatabaseKind) {
    let mut wrong = String::new();
    for (number, statement) in statements.iter().enumerate() {
        if !written.contains_key(&number) {
            writeln!(wrong, "{statement}\n    doesn't write").unwrap();
        }
        if classify(statement, kind) == StatementClass::Read {
            writeln!(wrong, "{statement}\n    counts as reading").unwrap();
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// An Oracle user of its own, which goes away at the end.
struct Oracle(String);

impl Oracle {
    fn create() -> Self {
        let user = Self(name());
        let rights = "connect, resource, create view, create materialized view, create synonym, \
                      create database link";
        let output = system(&format!(
            "create user {0} identified by {0} quota unlimited on users;\n\
             grant {rights} to {0};\n",
            user.0
        ));
        assert!(!output.contains("ORA-"), "{output}");
        let setup = common::statements(DatabaseKind::Oracle).0;
        let more = include_str!("live/oracle.sql");
        let link = |name: &str| {
            format!(
                "create database link {name} connect to {0} identified by {0} using \
                 'localhost/querent';\n",
                user.0
            )
        };
        let links = link("remote") + &link("remote.example.com");
        let output = user.run(&format!("{setup}\n{more}\n{links}"));
        let wrong = by_statement(&output, is_error);
        assert!(wrong.is_empty(), "{wrong:?}");
        user
    }

    fn run(&self, sql: &str) -> String {
        let connect = format!("connect {0}/{0}@localhost/querent\n", self.0);
        let sql = sql.replace("shop.", &format!("{}.", self.0));
        let sql = sql.replace("schema = shop", &format!("schema = {}", self.0));
        sqlplus(&format!(
            "{connect}{SQLPLUS}prompt {MARK}{}\n{sql}\n",
            usize::MAX
        ))
    }
}

impl Drop for Oracle {
    fn drop(&mut self) {
        system(&format!("drop user {} cascade;", self.0));
    }
}

/// Nothing replaces `&x`, an empty line ends nothing, and no line is cut.
const SQLPLUS: &str = "set define off feedback off sqlblanklines on linesize 4000 trimspool on\n\
                       set serveroutput on size unlimited heading off long 100\n";

fn sqlplus(sql: &str) -> String {
    inside("oracle", "sqlplus -S -L /nolog", sql)
}

fn system(sql: &str) -> String {
    sqlplus(&format!(
        "connect system/querent@localhost/querent\n{SQLPLUS}prompt {MARK}0\n{sql}\n"
    ))
}

fn is_error(line: &str) -> bool {
    line.contains("ORA-") || line.contains("SP2-") || line.contains("with compilation errors")
}

/// As SQL*Plus wants it. Its own commands end with the line, everything else with a slash.
fn raw(statement: &str) -> String {
    let own = ["exec ", "set transaction"];
    if own.iter().any(|begin| statement.starts_with(begin)) {
        format!("{};\n", statement.trim_end_matches(';'))
    } else {
        format!("{statement}\n/\n")
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up oracle"]
fn oracle_accepts_the_statements_without_marks() {
    let user = Oracle::create();
    let all = common::statements(DatabaseKind::Oracle).1.into_iter();
    let statements: Vec<String> = all.map(|(_, statement)| statement).collect();
    // Queries and changes are only read. The rest would run then too, so it does it openly, and
    // after the others, because it changes the tables.
    let only_read = |statement: &str| {
        let first = statement.split_whitespace().next().unwrap_or_default();
        let known = [
            "select", "(select", "with", "insert", "update", "delete", "merge", "begin", "declare",
            "explain",
        ];
        known.contains(&first)
    };
    let mut sql = String::new();
    let mut last = String::new();
    for (number, statement) in statements.iter().enumerate() {
        let mark = format!("prompt {MARK}{number}\n");
        if only_read(statement) {
            write!(
                sql,
                "{mark}declare\n  c integer := dbms_sql.open_cursor;\nbegin\n  \
                 dbms_sql.parse(c, q'\u{1}{statement}\u{1}', dbms_sql.native);\n  \
                 dbms_sql.close_cursor(c);\nend;\n/\n"
            )
            .unwrap();
        } else {
            last += &(mark + &raw(statement));
        }
    }
    let wrong = by_statement(&user.run(&(sql + &last)), is_error);
    assert!(wrong.is_empty(), "{}", report(&wrong, &statements));
}

#[test]
#[ignore = "needs scripts/test-db.sh up oracle"]
fn what_counts_as_reading_changes_nothing_in_oracle() {
    let user = Oracle::create();
    let all = common::statements(DatabaseKind::Oracle).1.into_iter();
    let statements: Vec<String> = all
        .map(|(_, statement)| statement)
        .filter(|statement| classify(statement, DatabaseKind::Oracle) == StatementClass::Read)
        .collect();
    assert!(statements.len() > 60, "only {}", statements.len());
    let mut sql = String::new();
    for (number, statement) in statements.iter().enumerate() {
        write!(
            sql,
            "prompt {MARK}{number}\ncommit;\nset transaction read only;\n{}",
            raw(statement)
        )
        .unwrap();
    }
    // Changes within a transaction that only reads, within a query, and none at all.
    let codes = ["ORA-01456", "ORA-14551", "ORA-16000"];
    let output = user.run(&sql);
    let wrong = by_statement(&output, |line| codes.iter().any(|code| line.contains(code)));
    assert!(wrong.is_empty(), "{}", report(&wrong, &statements));
}

#[test]
#[ignore = "needs scripts/test-db.sh up oracle"]
fn what_writes_never_counts_as_reading_in_oracle() {
    let user = Oracle::create();
    let statements = pieces(include_str!("live/oracle_writes.sql"), Dialect::Oracle);
    let mut sql = String::new();
    for (number, statement) in statements.iter().enumerate() {
        write!(
            sql,
            "prompt {MARK}{number}\ndelete from victim;\ncommit;\n{}\
             select 'written ' || count(*) from victim having count(*) > 0;\n",
            raw(statement)
        )
        .unwrap();
    }
    let output = user.run(&sql);
    let written = by_statement(&output, |line| line.starts_with("written "));
    never_reads(&written, &statements, DatabaseKind::Oracle);
}
