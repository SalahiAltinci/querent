//! `querent import`, and the way of all values into a file and back.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    process::{Child, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use querent_core::DatabaseKind;

use common::{
    CTRL_C, Terminal,
    home::{Home, add_server, bad, good, sql, text, unique},
    script::run_all,
};

/// A file of its own.
const SQLITE: &str = "lite";

fn home() -> Home {
    let home = Home::new("");
    let path = home.path("lite.db").display().to_string();
    good(&home.add(
        SQLITE,
        &format!("kind = \"sqlite\"\ndatabase = \"{path}\"\n[options]\ncreate = \"true\"\n"),
    ));
    home
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < Duration::from_secs(90), "never: {what}");
        sleep(Duration::from_millis(50));
    }
}

fn orders(home: &Home) {
    sql(
        home,
        SQLITE,
        "create table orders (id integer primary key, first_name text not null, \
         total numeric(10,2), placed date, note varchar(20))",
    );
}

#[test]
fn a_file_goes_into_a_table_after_a_question_that_shows_it() {
    let home = home();
    orders(&home);
    let file =
        "\u{feff}ID;First Name;total;placed\r\n1;Ada;1,50;31.12.2024\r\n2;\"a;\"\"b\"\"\";;\r\n";
    fs::write(home.path("o.csv"), file).unwrap();
    let import = [
        "import",
        SQLITE,
        "orders",
        "o.csv",
        "--decimal-comma",
        "--dates",
        "day-first",
    ];
    // Nobody is there to say which column is meant.
    let said = bad(&home.run(&import));
    assert!(said.contains("--map 'First Name=first_name'"), "{said}");
    let mapped = [&import[..], &["--map", "First Name=first_name"]].concat();
    let said = bad(&home.run(&mapped));
    assert!(said.contains("Say --yes"), "{said}");
    assert_eq!(sql(&home, SQLITE, "select count(*) from orders"), "0");

    for (answer, count) in [("", "0"), ("y", "2")] {
        let mut terminal = home.terminal(&import);
        terminal.answer("go into \"first_name\"? [Y/n]", "");
        terminal.expect("2024-12-31");
        terminal.expect("Not in the file: `note` (null)");
        terminal.answer("Import 2 rows into", answer);
        let (status, seen) = terminal.end();
        assert_eq!(status.success(), answer == "y", "{seen}");
        assert_eq!(sql(&home, SQLITE, "select count(*) from orders"), count);
    }
    assert_eq!(
        sql(&home, SQLITE, "select * from orders"),
        "1\tAda\t1.5\t2024-12-31\t\\N\n2\ta;\"b\"\t\\N\t\\N\t\\N"
    );
}

#[test]
fn whatever_is_wrong_in_a_file_is_told_before_anything_is_written() {
    let home = home();
    orders(&home);
    let mut long = "id,first_name\n".to_owned();
    for id in 1..5_000 {
        long += &format!("{id},x\n");
    }
    for (file, expected) in [
        (
            "id,first_name,total\n1,a,1.5\n2,b,1.505x\n",
            "line 3: `1.505x` is no number",
        ),
        (
            "id,first_name,placed\n1,a,03/02/2024\n",
            "--dates day-first",
        ),
        ("id,first_name\n1,\n", "line 2: there is no value"),
        ("id,first_name\nx,a\n", "line 2: `x` is no number"),
        ("id,first_name\n1,a", "Say --yes"),
        (
            "id\n1\n",
            "the table needs values that the file doesn't have: `first_name`",
        ),
        ("id,first_name,what\n1,a,b\n", "--map what=column"),
        ("id,first_name\n", "the file has no rows"),
        ("", "the file is empty"),
        (
            &format!("{long}5000\n"),
            "line 5001 has 1 value instead of 2",
        ),
    ] {
        fs::write(home.path("x.csv"), file).unwrap();
        let said = bad(&home.run(&["import", SQLITE, "orders", "x.csv"]));
        assert!(said.contains(expected), "{expected}: {said}");
    }
    fs::write(home.path("x.csv"), "id,first_name\n1,a\n").unwrap();
    let said = bad(&home.run(&["import", SQLITE, "ordres", "x.csv"]));
    assert!(
        said.contains("there is no table or view `ordres`"),
        "{said}"
    );
    assert_eq!(sql(&home, SQLITE, "select count(*) from orders"), "0");
}

#[test]
fn a_row_that_the_database_refuses_takes_all_others_back() {
    let home = home();
    orders(&home);
    sql(
        &home,
        SQLITE,
        "insert into orders (id, first_name) values (7000, 'old')",
    );
    let mut file = "id,first_name\n".to_owned();
    for id in 1..=9_000 {
        file += &format!("{id},\"line\nbreak\"\n");
    }
    fs::write(home.path("x.csv"), file).unwrap();
    let said = bad(&home.run(&["import", SQLITE, "orders", "x.csv", "--yes"]));
    // The header, and two lines for each row before.
    let line = 2 + 2 * 6_999;
    assert!(
        said.contains(&format!("refuses line {line} (id = \"7000\"")),
        "{said}"
    );
    assert!(said.contains("Nothing was imported."), "{said}");
    assert_eq!(sql(&home, SQLITE, "select count(*) from orders"), "1");
}

#[test]
fn a_new_table_gets_types_that_fit_and_goes_away_with_a_failed_import() {
    let home = home();
    let file =
        "id,Zip Code,price,day,ok\n1,01234,1.50,2024-01-31,true\n2,99999,,2024-02-01,false\n";
    fs::write(home.path("x.csv"), file).unwrap();
    let said = good(&home.run(&["import", SQLITE, "shops", "x.csv", "--create", "--yes"]));
    for line in [
        "id integer",
        "\"Zip Code\" text",
        "price real",
        "day date",
        "ok boolean",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    assert_eq!(
        sql(&home, SQLITE, "select * from shops"),
        "1\t01234\t1.5\t2024-01-31\t1\n2\t99999\t\\N\t2024-02-01\t0"
    );
    let said = bad(&home.run(&["import", SQLITE, "shops", "x.csv", "--create", "--yes"]));
    assert!(said.contains("exists already"), "{said}");
}

#[test]
fn a_file_that_changes_during_the_question_is_not_imported() {
    let home = home();
    orders(&home);
    fs::write(home.path("x.csv"), "id,first_name\n1,a\n").unwrap();
    let mut terminal = home.terminal(&["import", SQLITE, "orders", "x.csv"]);
    terminal.expect("Import 1 row into");
    fs::write(home.path("x.csv"), "id,first_name\n1,b\n").unwrap();
    terminal.press(b"y\n");
    let (status, seen) = terminal.end();
    assert!(
        !status.success() && seen.contains("the file has changed"),
        "{seen}"
    );
    assert_eq!(sql(&home, SQLITE, "select count(*) from orders"), "0");
}

#[test]
fn a_statement_that_fails_in_the_middle_leaves_no_file() {
    let home = home();
    let statement = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 90000) \
                     select case when i = 89999 then abs(-9223372036854775807 - 1) else i end from n";
    for _ in 0..5 {
        let said = bad(&home.run(&["export", SQLITE, statement, "-o", "x.csv"]));
        assert!(said.contains("overflow"), "{said}");
        let entries = fs::read_dir(home.0.path()).unwrap();
        let mut names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        assert!(!names.any(|name| name.contains("x.csv")));
    }
}

#[test]
fn an_agent_cannot_import() {
    let home = home();
    let arguments = ["import", SQLITE, "orders", "x.csv", "--yes"];
    let mut command = home.command_of(env!("CARGO_BIN_EXE_querent"), &arguments);
    let said = bad(&command.env("AI_AGENT", "test").output().unwrap());
    assert!(said.contains("only the user can use"), "{said}");
}

/// Exports a table, imports the file into an empty one of the same kind, and exports that.
fn there_and_back(
    home: &Home,
    (connection, kind, port): (&str, DatabaseKind, u16),
    table: &str,
    copy: &str,
    empty: &str,
) {
    // Whoever compares the tables afterwards looks at the way through CSV. In JSONL, line breaks
    // inside of a JSON value become blanks.
    let read = |name: &str| fs::read_to_string(home.path(name)).unwrap();
    sql(home, connection, empty);
    good(&home.run(&["export", connection, table, "--table", copy, "-o", "a.sql"]));
    run_all(kind, port, &read("a.sql"));
    for (name, table) in [("a.csv", table), ("b.csv", copy)] {
        good(&home.run(&["export", connection, table, "-o", name]));
    }
    assert_eq!(read("a.csv"), read("b.csv"), "insert");
    for format in ["jsonl", "json", "tsv", "csv"] {
        sql(home, connection, empty);
        let (first, second) = (format!("a.{format}"), format!("b.{format}"));
        good(&home.run(&["export", connection, table, "-o", &first, "--force"]));
        good(&home.run(&["import", connection, copy, &first, "--yes"]));
        good(&home.run(&["export", connection, copy, "-o", &second, "--force"]));
        assert_eq!(read(&first), read(&second), "{format}");
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn every_type_of_postgresql_survives_the_way_into_a_file_and_back() {
    let home = home();
    add_server(&home, "pg", "postgres", 54329);
    let schema = unique("types");
    sql(&home, "pg", &format!("create schema {schema}"));
    sql(
        &home,
        "pg",
        &format!("create type {schema}.mood as enum ('happy', 'sad face')"),
    );
    sql(
        &home,
        "pg",
        &format!("create domain {schema}.zip as varchar(5)"),
    );
    sql(
        &home,
        "pg",
        &format!(
            "create table {schema}.types (id bigint generated always as identity primary key, \
             n numeric, n2 numeric(10,2), r real, d double precision, m money, t text, c char(5), \
             b boolean, by bytea, dt date, tm time, tmz timetz, ts timestamp, tsz timestamptz, \
             iv interval, u uuid, j json, jb jsonb, x xml, ip inet, ta text[], bt bit(3), \
             mo {schema}.mood, z {schema}.zip, rg int4range, pt point, \"Mixed Case\" text)"
        ),
    );
    sql(
        &home,
        "pg",
        &format!(
            "insert into {schema}.types overriding system value values (1, \
             12345678901234567890123.4567890, 1.50, 0.1, 0.1, 1234.5, 'plain', 'c', true, \
             '\\x00ff0a', '2024-02-29', '12:30:05.25', '12:30:05+02', '2024-01-31 12:30:00.123456', \
             '2024-01-31 12:30:00.5+05:30', '1 year 2 mons 3 days 04:05:06.7', \
             'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', E'{{\"a\": 1,\\n \"b\": [1.10]}}', \
             '{{\"b\": 2.50}}', '<a>x</a>', '10.0.0.1/8', array['a,b','c\"d\\',null,'NULL',''], \
             '101', 'sad face', '12345', '[1,5)', '(1.5,2)', E'tab\\there\\n\"q\" \\\\ \\r\\nü 李 \\\\N'), \
             (2, 'NaN', -0.05, 'Infinity', '-Infinity', null, '', '', false, '', 'infinity', null, \
             null, '-infinity', '0044-03-15 12:00:00+00 BC', '-1 mons +2 days', null, null, \
             '\"text\"', null, null, '{{}}', null, null, '', null, null, '=1+1')"
        ),
    );
    sql(
        &home,
        "pg",
        &format!(
            "insert into {schema}.types (id, r, d) overriding system value values (3, 1e-45, 5e-324)"
        ),
    );
    let (table, copy) = (format!("{schema}.types"), format!("{schema}.copy"));
    sql(
        &home,
        "pg",
        &format!("create table {copy} (like {table} including identity)"),
    );
    there_and_back(
        &home,
        ("pg", DatabaseKind::Postgres, 54329),
        &table,
        &copy,
        &format!("truncate {copy}"),
    );
    let different = sql(
        &home,
        "pg",
        &format!(
            "select count(*) from {table} one full join {copy} two on one.id = two.id \
             where one::text is distinct from two::text"
        ),
    );
    sql(&home, "pg", &format!("drop schema {schema} cascade"));
    assert_eq!(different, "0");
}

#[test]
fn a_file_with_statements_makes_the_same_rows_again() {
    let home = home();
    let columns = "(id integer primary key, n numeric(10,2), t text, b blob, x, r real)";
    sql(&home, SQLITE, &format!("create table one {columns}"));
    sql(&home, SQLITE, &format!("create table two {columns}"));
    sql(
        &home,
        SQLITE,
        "insert into one values (1, 1.5, 'it''s\n\\', x'0aff', 'x', 0.1), \
         (2, null, '', x'', 5, 1e300), (3, -5, '5', null, x'00', 9e999)",
    );
    let said = good(&home.run(&["export", SQLITE, "one", "--table", "two", "-o", "o.sql"]));
    assert!(said.contains("3 rows"), "{said}");
    let file = fs::read_to_string(home.path("o.sql")).unwrap();
    good(&home.run_with(&["run", SQLITE, "-"], &file));
    let kinds = "select id, n, typeof(n), t, hex(b), x, typeof(x), r from";
    assert_eq!(
        sql(&home, SQLITE, &format!("{kinds} one")),
        sql(&home, SQLITE, &format!("{kinds} two"))
    );
    let said = bad(&home.run(&["export", SQLITE, "select 1", "--format", "insert"]));
    assert!(said.contains("Add --table"), "{said}");
    let said = bad(&home.run(&["import", SQLITE, "two", "o.sql"]));
    assert!(said.contains("doesn't read SQL"), "{said}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn every_type_of_mysql_survives_the_way_into_a_file_and_back() {
    every_type_survives(33069);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn every_type_of_mariadb_survives_the_way_into_a_file_and_back() {
    every_type_survives(33079);
}

fn every_type_survives(port: u16) {
    let home = home();
    add_server(&home, "my", "mysql", port);
    let table = unique("types");
    sql(
        &home,
        "my",
        &format!(
            "create table {table} (id bigint primary key auto_increment, b1 tinyint(1), \
             u8 bigint unsigned, de decimal(30,10), f float, d double, y year, dt date, t time(3), \
             ts timestamp(6) null, dtt datetime(6), c char(5), v varchar(20), bi binary(3), bl blob, \
             bt bit(9), e enum('a','b c',''), s set('x','y'), j json, g geometry, \
             z int(5) zerofill, `Mixed Case` text, ge int generated always as (b1 + 1) stored)"
        ),
    );
    sql(
        &home,
        "my",
        &format!(
            "insert into {table} (id, b1, u8, de, f, d, y, dt, t, ts, dtt, c, v, bi, bl, bt, e, s, \
             j, g, z, `Mixed Case`) values (1, 1, 18446744073709551615, 12345678901234567890.123, \
             16777217, 0.1, 2024, '2024-02-29', '-838:59:58.5', '2024-07-01 12:30:00.123456', \
             '2024-07-01 12:30:00.123456', 'c', '', x'0a', x'', b'101010101', 'b c', 'x,y', \
             '{{\"a\": [1.5, \"ü\"]}}', ST_GeomFromText('POINT(1 2)'), 7, \
             'tab\\tnl\\n\"q\" \\\\ ''李'), (3, 0, 0, -0.5, 3.4028234e38, 5e-324, 1901, '1000-01-01', \
             '00:00:00', '1970-01-01 12:00:01', '9999-12-31 23:59:59', '', ' x ', x'ffffff', \
             x'00', 0, '', '', '[]', null, 0, '=1+1')"
        ),
    );
    // A row with 0 as its number. Without a setting, the server makes the next number of it.
    sql(
        &home,
        "my",
        &format!("update {table} set id = 0 where id = 3"),
    );
    let copy = format!("{table}_copy");
    sql(&home, "my", &format!("create table {copy} like {table}"));
    there_and_back(
        &home,
        ("my", DatabaseKind::Mysql, port),
        &table,
        &copy,
        &format!("truncate table {copy}"),
    );
    // `f = f` compares what is stored and not what is shown.
    let same = sql(
        &home,
        "my",
        &format!(
            "select count(*) from {table} a join {copy} b on a.id = b.id and a.f = b.f \
             and a.d = b.d and a.ts = b.ts and binary a.`Mixed Case` = binary b.`Mixed Case` \
             and a.v = b.v and a.bl = b.bl and a.bt = b.bt"
        ),
    );
    sql(&home, "my", &format!("drop table {table}, {copy}"));
    assert_eq!(same, "2");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn every_type_of_oracle_survives_the_way_into_a_file_and_back() {
    let home = home();
    add_server(&home, "ora", "oracle", 15219);
    let table = unique("types");
    sql(
        &home,
        "ora",
        &format!(
            "create table {table} (id number(19) primary key, n number, n2 number(10,2), \
             bf binary_float, bd binary_double, v varchar2(50 char), c char(5), nv nvarchar2(20), \
             dt date, ts timestamp(9), tz timestamp with time zone, \
             ltz timestamp with local time zone, ids interval day to second, \
             iym interval year to month, r raw(10), cl clob, ncl nclob, bl blob, j json, b boolean, \
             \"Mixed Case\" varchar2(200))"
        ),
    );
    sql(
        &home,
        "ora",
        &format!(
            "insert into {table} values (1, 12345678901234567890.123456789, 1.5, 0.1, 0.1, 'ü李', \
             'c', n'nü', to_date('2024-02-29 13:14:15', 'YYYY-MM-DD HH24:MI:SS'), \
             timestamp '2024-01-31 12:30:00.123456789', timestamp '2024-01-31 12:30:00.5 +05:30', \
             timestamp '2024-01-31 12:30:00 +00:00', interval '-3 04:05:06.7' day to second, \
             interval '1-2' year to month, hextoraw('00FF0A'), \
             to_clob(rpad('x', 4000, 'xy')) || to_clob(rpad('ü', 2000, 'ü')), to_nclob('n李'), \
             to_blob(hextoraw('0A00FF')), json('{{\"a\": [1.5, null]}}'), true, \
             'tab' || chr(9) || 'nl' || chr(10) || '\"q\" \\N')"
        ),
    );
    sql(
        &home,
        "ora",
        &format!(
            "insert into {table} (id, n, bf, bd, tz, dt, b) values (2, 1e-100, \
             binary_float_infinity, binary_double_nan, timestamp '2024-07-01 12:00:00 Europe/Berlin', \
             date '-0044-03-15', false)"
        ),
    );
    let copy = format!("{table}_copy");
    sql(
        &home,
        "ora",
        &format!("create table {copy} as select * from {table} where 1 = 0"),
    );
    there_and_back(
        &home,
        ("ora", DatabaseKind::Oracle, 15219),
        &table,
        &copy,
        &format!("truncate table {copy}"),
    );
    for table in [&table, &copy] {
        sql(&home, "ora", &format!("drop table {table} purge"));
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn empty_large_values_of_oracle_stay_empty_in_an_insert() {
    let home = home();
    add_server(&home, "ora", "oracle", 15219);
    let table = unique("empties");
    let create = format!("create table {table} (id number, c clob, n nclob, b blob)");
    sql(&home, "ora", &create);
    let fill = format!("insert into {table} values (1, empty_clob(), empty_clob(), empty_blob())");
    sql(&home, "ora", &fill);
    sql(
        &home,
        "ora",
        &format!("insert into {table} (id) values (2)"),
    );
    good(&home.run(&["export", "ora", &table, "-o", "a.sql"]));
    sql(&home, "ora", &format!("truncate table {table}"));
    let script = fs::read_to_string(home.path("a.sql")).unwrap();
    run_all(DatabaseKind::Oracle, 15219, &script);
    let lengths = format!(
        "select id, dbms_lob.getlength(c) + dbms_lob.getlength(n) + dbms_lob.getlength(b) \
         from {table} order by id"
    );
    let found = sql(&home, "ora", &lengths);
    sql(&home, "ora", &format!("drop table {table} purge"));
    assert_eq!(found.trim_end(), "1\t0\n2\t\\N", "{script}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn rows_go_through_all_kinds_of_databases_to_mysql_and_mariadb() {
    rows_go_through(&[
        ("pg", "postgres", 54329),
        ("my", "mysql", 33069),
        ("maria", "mysql", 33079),
    ]);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn rows_go_through_all_kinds_of_databases_to_oracle_and_back() {
    rows_go_through(&[("ora", "oracle", 15219), ("pg", "postgres", 54329)]);
}

fn rows_go_through(servers: &[(&str, &str, u16)]) {
    let home = home();
    for &(name, kind, port) in servers {
        add_server(&home, name, kind, port);
    }
    let table = unique("cross");
    let file = "id,name,price,day,moment,ok\n1,\"ü, 李\",1.5,2024-02-29,2024-01-31 12:30:00.5,true\n\
                2,x,-20,1999-12-31,2024-07-01 00:00:00,false\n";
    fs::write(home.path("first.csv"), file).unwrap();
    good(&home.run(&["import", SQLITE, &table, "first.csv", "--create", "--yes"]));
    let mut from = SQLITE;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for &(to, _, _) in servers {
            let next = format!("{from}.jsonl");
            good(&home.run(&["export", from, &table, "-o", &next]));
            good(&home.run(&["import", to, &table, &next, "--create", "--yes"]));
            from = to;
        }
        text(&home.run(&["export", from, &table]).stdout)
    }));
    for (name, _, _) in servers {
        home.run(&["run", name, &format!("drop table {table}"), "--yes"]);
    }
    let last = result.unwrap().to_lowercase();
    // SQLite and MySQL have 1 and 0 for true and false.
    assert!(last.contains("1,\"ü, 李\",1.5,"), "{last}");
    // Some of them show zeros at the end.
    assert!(last.contains(",2024-01-31 12:30:00.5"), "{last}");
    assert!(last.contains("\n2,x,-20"), "{last}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_mistake_that_only_postgresql_finds_is_told_with_its_line() {
    a_mistake_is_told("pg", "postgres", 54329, "");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_mistake_that_only_mysql_finds_is_told_with_its_line() {
    a_mistake_is_told("my", "mysql", 33069, "");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_mistake_that_only_mariadb_finds_is_told_with_its_line() {
    a_mistake_is_told("maria", "mysql", 33079, "");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_mistake_that_only_oracle_finds_is_told_with_its_line() {
    a_mistake_is_told("ora", "oracle", 15219, " purge");
}

fn a_mistake_is_told(name: &str, kind: &str, port: u16, end: &str) {
    let home = home();
    add_server(&home, name, kind, port);
    let table = unique("refused");
    sql(
        &home,
        name,
        &format!("create table {table}_p (id integer primary key)"),
    );
    sql(&home, name, &format!("insert into {table}_p values (1)"));
    sql(
        &home,
        name,
        &format!(
            "create table {table} (id integer primary key, parent integer, \
                 foreign key (parent) references {table}_p (id), check (id <> 6001))"
        ),
    );
    let write = |bad: u32, row: &str| {
        let mut file = "id,parent\n".to_owned();
        for id in 1..=7_000 {
            file += &if id == bad {
                format!("{row}\n")
            } else {
                format!("{id},1\n")
            };
        }
        fs::write(home.path("x.csv"), file).unwrap();
    };
    let mut said = Vec::new();
    // A key that comes twice, a constraint, and a parent that isn't there.
    for (bad_row, row) in [(5_500, "17,1"), (6_001, "6001,1"), (3_000, "3000,2")] {
        // Without the row that the constraint is about, unless it is that one.
        write(bad_row, row);
        let path = home.path("x.csv");
        if bad_row != 6_001 {
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, text.replace("\n6001,1\n", "\n8001,1\n")).unwrap();
        }
        let output = home.run(&["import", name, &table, "x.csv", "--yes"]);
        said.push((bad_row, output));
    }
    let count = sql(&home, name, &format!("select count(*) from {table}"));
    for table in [table.clone(), format!("{table}_p")] {
        sql(&home, name, &format!("drop table {table}{end}"));
    }
    for (bad_row, output) in said {
        let said = bad(&output);
        let line = format!("line {} ", bad_row + 1);
        let other = format!("line {}, ", bad_row + 1);
        assert!(
            said.contains(&line) || said.contains(&other),
            "{name} {line}: {said}"
        );
        assert!(said.contains("Nothing was imported."), "{name}: {said}");
    }
    assert_eq!(count, "0", "{name}");
}

/// A long import that is at work.
fn start(home: &Home, connection: &str, table: &str) -> Child {
    let command = &mut home.command(&["import", connection, table, "long.csv", "--yes"]);
    command
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn nothing_is_left_when_the_client_the_engine_or_the_connection_ends() {
    let home = home();
    add_server(&home, "pg", "postgres", 54329);
    let table = unique("ends");
    sql(
        &home,
        "pg",
        &format!("create table {table} (id integer primary key, x text)"),
    );
    // Whoever has the last row waits for this lock, so the import is always in the middle.
    let mut file = "id,x\n".to_owned();
    for id in 1..=30_000 {
        file += &format!("{id},x\n");
    }
    fs::write(home.path("long.csv"), file).unwrap();
    let engine = || {
        let status = good(&home.run(&["status"]));
        let line = status.lines().find_map(|line| line.strip_prefix("process"));
        line.unwrap().trim().parse::<i32>().unwrap()
    };
    let activity = "select count(*) from pg_stat_activity where wait_event_type = 'Lock' and query";
    let waits = |home: &Home| sql(home, "pg", &format!("{activity} like 'copy %{table}%'")) != "0";
    // Another home has another engine, which holds the lock.
    let other = Home::new("");
    add_server(&other, "pg", "postgres", 54329);
    let mut outcomes = Vec::new();
    for what in ["ctrl-c", "client", "engine", "connection"] {
        let lock = format!(
            "do $$ begin insert into {table} values (25000, 'other'); \
             perform pg_sleep(600); end $$"
        );
        let mut holder = other
            .command(&["run", "pg", &lock])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let sleeps = format!(
            "select count(*) from pg_stat_activity where wait_event = 'PgSleep' and query like \
             'do %{table}%'"
        );
        wait_until("somebody holds the key", || {
            sql(&other, "pg", &sleeps) != "0"
        });
        let import = start(&home, "pg", &table);
        wait_until("the import waits", || waits(&other));
        let kill = |process: i32, signal| {
            // SAFETY: the test has started these programs itself.
            assert_eq!(unsafe { libc::kill(process, signal) }, 0);
        };
        match what {
            "ctrl-c" => kill(import.id() as i32, libc::SIGINT),
            "client" => kill(import.id() as i32, libc::SIGKILL),
            "engine" => kill(engine(), libc::SIGKILL),
            _ => {
                let end = activity.replace("count(*)", "pg_terminate_backend(pid)");
                sql(&other, "pg", &format!("{end} like 'copy %{table}%'"));
            }
        }
        let output = import.wait_with_output().unwrap();
        // Without the engine, the server notices the end of the connection only when it wants to
        // read more, so it waits for the lock to the end.
        if what != "engine" {
            wait_until("the database has let go", || !waits(&other));
        }
        kill(holder.id() as i32, libc::SIGKILL);
        holder.wait().unwrap();
        wait_until("the lock is gone", || sql(&other, "pg", &sleeps) == "0");
        let works = format!("{activity} like 'copy %{table}%'")
            .replace("wait_event_type = 'Lock'", "state = 'active'");
        wait_until("nobody imports any more", || {
            sql(&other, "pg", &works) == "0"
        });
        let count = sql(&other, "pg", &format!("select count(*) from {table}"));
        outcomes.push((what, output, count));
    }
    sql(&other, "pg", &format!("drop table {table}"));
    for (what, output, count) in outcomes {
        assert_eq!(count, "0", "{what}");
        let said = bad(&output);
        if what != "client" {
            assert!(said.contains("Nothing was imported"), "{what}: {said}");
        }
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn mysql_takes_back_a_new_table_and_refuses_one_that_can_undo_nothing() {
    for port in [33069, 33079] {
        takes_back_or_refuses(port);
    }
}

fn takes_back_or_refuses(port: u16) {
    let home = home();
    add_server(&home, "my", "mysql", port);
    let table = unique("undo");
    fs::write(home.path("x.csv"), "id,x\n1,a\n2,b\n").unwrap();
    sql(
        &home,
        "my",
        &format!("create table {table} (id integer, x text) engine = myisam"),
    );
    let refused = home.run(&["import", "my", &table, "x.csv", "--yes"]);
    sql(&home, "my", &format!("drop table {table}"));
    let said = bad(&refused);
    assert!(said.contains("MyISAM, has no transactions"), "{said}");

    let mut file = "id,x\n".to_owned();
    for id in 1..=200_000 {
        file += &format!("{id},{}\n", "x".repeat(100));
    }
    fs::write(home.path("x.csv"), file).unwrap();
    let mut terminal = Terminal::sized(
        home.command(&["import", "my", &table, "x.csv", "--create", "--yes"]),
        80,
    );
    terminal.wait_for("0 of 200,000 rows, ");
    terminal.press(CTRL_C);
    let (status, seen) = terminal.end();
    let found = sql(
        &home,
        "my",
        &format!("select count(*) from information_schema.tables where table_name = '{table}'"),
    );
    if status.success() {
        sql(&home, "my", &format!("drop table {table}"));
        panic!("too fast: {seen}");
    }
    assert!(seen.contains("cancelled. Nothing was imported."), "{seen}");
    assert_eq!(found, "0");
}
