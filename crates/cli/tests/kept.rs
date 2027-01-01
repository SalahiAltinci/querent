//! What `querent import` and `querent export` promise: no value, row or column is lost or changed
//! without a word.
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;

use querent_core::DatabaseKind;

use common::{
    home::{Home, add_server, bad, good, sql, text, unique},
    script::run_all,
};

const SQLITE: &str = "lite";
/// Both kinds of server that the driver of MySQL is for.
const MYSQL: [(&str, u16); 2] = [("my", 33069), ("maria", 33079)];

fn home(settings: &str) -> Home {
    let home = Home::new("");
    let path = home.path("lite.db").display().to_string();
    good(&home.add(
        SQLITE,
        &format!(
            "{settings}kind = \"sqlite\"\ndatabase = \"{path}\"\n[options]\ncreate = \"true\"\n"
        ),
    ));
    home
}

/// Imports a file with one column `v` into a new table with one column of this type. Returns what
/// the program says, and what is in the table then.
fn into(
    home: &Home,
    connection: &str,
    type_name: &str,
    value: &str,
    options: &[&str],
) -> (bool, String, String) {
    let table = unique("into");
    sql(
        home,
        connection,
        &format!("create table {table} (v {type_name})"),
    );
    fs::write(home.path("v.csv"), format!("v\n{value}\n")).unwrap();
    let arguments = [&["import", connection, &table, "v.csv", "--yes"], options].concat();
    let output = home.run(&arguments);
    let stored = home.run(&["run", connection, &format!("select v from {table}")]);
    sql(home, connection, &format!("drop table {table}"));
    let stored = good(&stored).lines().skip(1).collect::<Vec<_>>().join("\n");
    let said = text(&output.stdout) + &text(&output.stderr);
    (output.status.success(), said, stored)
}

/// Each of these is refused with the value that the database would store, and taken with `--round`.
fn is_told(home: &Home, connection: &str, cases: &[(&str, &str, &str)]) {
    for (type_name, value, stored) in cases {
        let case = format!("{connection}: {value} in {type_name}");
        let (is_taken, said, rows) = into(home, connection, type_name, value, &[]);
        let made = format!("the database would make `{stored}` of");
        assert!(!is_taken && said.contains(&made), "{case}: {said}");
        assert!(!rows.contains(stored), "{case}: {rows}");
        let (is_taken, said, rows) = into(home, connection, type_name, value, &["--round"]);
        assert!(
            is_taken && said.contains("will be changed"),
            "{case}: {said}"
        );
        assert!(rows.contains(stored), "{case}: {rows}");
    }
}

#[test]
fn an_answer_from_before_the_question_does_not_count() {
    let home = home("production = true\n");
    sql(&home, SQLITE, "create table t (id integer)");
    fs::write(
        home.path("x.csv"),
        "id\n".to_owned() + &"1\n".repeat(200_000),
    )
    .unwrap();
    for (typed, question) in [
        (vec!["import", SQLITE, "t", "x.csv"], "Import 200,000 rows"),
        (vec!["run", SQLITE, "insert into t values (1)"], "Run it?"),
    ] {
        let mut terminal = home.terminal(&typed);
        terminal.press(b"y\n");
        terminal.answer(question, "");
        let (status, seen) = terminal.end();
        assert!(!status.success(), "{seen}");
        assert_eq!(sql(&home, SQLITE, "select count(*) from t"), "0");
    }
}

#[test]
fn a_table_or_a_connection_that_changes_during_the_question_takes_nothing() {
    let home = home("");
    sql(&home, SQLITE, "create table t (v numeric(10,2))");
    fs::write(home.path("x.csv"), "v\n1.75\n").unwrap();
    let import = ["import", SQLITE, "t", "x.csv"];

    let mut terminal = home.terminal(&import);
    terminal.expect("Import 1 row into");
    sql(&home, SQLITE, "drop table t");
    sql(&home, SQLITE, "create table t (v integer)");
    terminal.press(b"y\n");
    let (status, seen) = terminal.end();
    assert!(!status.success(), "{seen}");
    assert!(seen.contains("has changed"), "{seen}");
    assert!(seen.contains("nothing was imported"), "{seen}");
    assert_eq!(sql(&home, SQLITE, "select count(*) from t"), "0");

    // The same name, but another database with the same table.
    let mut terminal = home.terminal(&["import", SQLITE, "t", "x.csv", "--round"]);
    terminal.expect("Import 1 row into");
    good(&home.run(&["connection", "remove", SQLITE, "--yes"]));
    let other = home.path("other.db").display().to_string();
    let other =
        format!("kind = \"sqlite\"\ndatabase = \"{other}\"\n[options]\ncreate = \"true\"\n");
    good(&home.add(SQLITE, &other));
    sql(&home, SQLITE, "create table t (v integer)");
    terminal.press(b"y\n");
    let (status, seen) = terminal.end();
    assert!(!status.success(), "{seen}");
    assert_eq!(sql(&home, SQLITE, "select count(*) from t"), "0");
    let first = home.path("lite.db").display().to_string();
    good(&home.add(
        "first",
        &format!("kind = \"sqlite\"\ndatabase = \"{first}\"\n"),
    ));
    assert_eq!(sql(&home, "first", "select count(*) from t"), "0");
}

#[test]
fn rows_go_into_the_table_that_was_named_and_never_into_a_view() {
    let home = home("");
    for statement in [
        "create table \"É\" (id integer)",
        "create view v as select id from \"É\"",
        "create trigger x instead of insert on v begin insert into \"É\" values (new.id); end",
    ] {
        sql(&home, SQLITE, statement);
    }
    fs::write(home.path("x.csv"), "id\n1\n").unwrap();
    // SQLite itself tells these apart.
    let said = bad(&home.run(&["import", SQLITE, "é", "x.csv", "--yes"]));
    assert!(said.contains("there is no table or view `é`"), "{said}");
    let said = bad(&home.run(&["import", SQLITE, "v", "x.csv", "--yes"]));
    assert!(said.contains("is a view"), "{said}");
    assert_eq!(sql(&home, SQLITE, "select count(*) from \"É\""), "0");
    sql(&home, SQLITE, "create table \"é\" (id integer)");
    good(&home.run(&["import", SQLITE, "é", "x.csv", "--yes"]));
    let counts = "select (select count(*) from \"É\"), (select count(*) from \"é\")";
    assert_eq!(sql(&home, SQLITE, counts), "0\t1");
}

/// A table can say that new rows replace old ones, or that they are left out.
#[test]
fn an_import_into_sqlite_replaces_no_row_and_leaves_none_out() {
    let home = home("");
    fs::write(home.path("x.csv"), "id,x\n1,new\n2,new\n").unwrap();
    for conflict in ["replace", "ignore"] {
        let create =
            format!("create table t (id integer primary key on conflict {conflict}, x text)");
        sql(&home, SQLITE, &create);
        sql(&home, SQLITE, "insert into t values (2, 'old')");
        let said = bad(&home.run(&["import", SQLITE, "t", "x.csv", "--yes"]));
        assert!(said.contains("refuses line 3"), "{conflict}: {said}");
        assert_eq!(sql(&home, SQLITE, "select * from t"), "2\told");
        sql(&home, SQLITE, "drop table t");
    }
}

#[test]
fn notes_count_the_values_and_show_what_becomes_of_them() {
    let home = home("");
    sql(&home, SQLITE, "create table t (a numeric(5,2), b any)");
    fs::write(
        home.path("x.csv"),
        "a,b\n1.239,007\n1.5,x\n2.111,0123\n3.999,7\n",
    )
    .unwrap();
    let said = good(&home.run(&["import", SQLITE, "t", "x.csv", "--yes", "--round"]));
    assert!(
        said.contains("\"a\": 3 values longer than the type says"),
        "{said}"
    );
    assert!(said.contains("\"b\": 2 values will be"), "{said}");
    assert!(said.contains("such as `007` as `7`"), "{said}");
    let (is_taken, said, _) = into(&home, SQLITE, "json", "12345678901234567890", &[]);
    assert!(!is_taken && said.contains("would make"), "{said}");
}

#[test]
fn whole_numbers_with_an_exponent_are_refused() {
    let home = home("");
    let (is_taken, said, _) = into(&home, SQLITE, "integer", "1.2E+11", &[]);
    assert!(!is_taken && said.contains("has an exponent"), "{said}");
    fs::write(home.path("x.csv"), "v\n1.2E+11\n").unwrap();
    let said = good(&home.run(&["import", SQLITE, "n", "x.csv", "--create", "--yes"]));
    assert!(said.contains("v text"), "{said}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn postgresql_changes_no_value_without_a_word() {
    let home = home("");
    add_server(&home, "pg", "postgres", 54329);
    is_told(
        &home,
        "pg",
        &[
            ("numeric(5,1)[]", "{1.25}", "{1.3}"),
            ("interval year", "1 year 11 mons", "1 year"),
            ("\"char\"", "abc", "a"),
            ("money", "1.239", "1.24"),
            ("jsonb", "\"{\"\"a\"\":1,\"\"a\"\":2}\"", "{\"a\": 2}"),
        ],
    );
    for (type_name, value, stored) in [
        ("numeric(5,2)[]", "\"{1.5,2}\"", "{1.50,2.00}"),
        ("inet", "::FFFF:1", "::255.255.0.1"),
    ] {
        let (is_taken, said, rows) = into(&home, "pg", type_name, value, &[]);
        assert!(is_taken, "{type_name}: {said}");
        assert_eq!(rows, stored);
    }
    // A plain column of this type takes them too.
    for (type_name, value, stored) in [
        ("real[]", "{16777217}", "{1.6777216e+07}"),
        ("double precision[]", "{0.10000000000000001}", "{0.1}"),
    ] {
        let (is_taken, said, rows) = into(&home, "pg", type_name, value, &[]);
        assert!(
            is_taken && said.contains("will lose digits that a floating point number can't hold"),
            "{type_name}: {said}"
        );
        assert_eq!(rows, stored);
    }
    for options in [&[][..], &["--round"]] {
        let (is_taken, said, _) = into(&home, "pg", "money", "\"1,50\"", options);
        assert!(
            !is_taken && said.contains("reads `1,50` as `150.00`"),
            "{said}"
        );
    }
    // `--round` doesn't help here, so nobody says so.
    for (type_name, value) in [
        ("bit varying(3)", "1011"),
        ("character varying(3)[]", "{abcd}"),
    ] {
        for options in [&[][..], &["--round"]] {
            let (is_taken, said, _) = into(&home, "pg", type_name, value, options);
            let reason = format!("the database refuses `{value}`, because it doesn't fit into");
            assert!(!is_taken && said.contains(&reason), "{type_name}: {said}");
            assert!(!said.contains("--round"), "{type_name}: {said}");
        }
    }
}

/// Looking for each one takes a while, so it ends after some of them and says so.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_list_of_refused_values_that_has_an_end_says_that_there_can_be_more() {
    let home = home("");
    add_server(&home, "pg", "postgres", 54329);
    for (count, said_of) in [(3, "\"v\", 3 values:"), (30, "\"v\", at least 10 values:")] {
        let values = vec!["nowhere"; count].join("\n");
        let (is_taken, said, _) = into(&home, "pg", "inet", &values, &[]);
        assert!(!is_taken && said.contains(said_of), "{said}");
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn mysql_and_mariadb_change_no_value_without_a_word() {
    let home = home("");
    for (name, port) in MYSQL {
        add_server(&home, name, "mysql", port);
    }
    is_told(
        &home,
        "my",
        &[
            ("json", "\"{\"\"a\"\":1,\"\"a\"\":2}\"", "{\"a\": 2}"),
            ("json", "12345678901234567890123", "1.2345678901234568e22"),
        ],
    );
    let (is_taken, said, rows) = into(&home, "my", "json", "0.10000000000000001", &[]);
    assert!(
        is_taken && said.contains("will lose digits that a floating point number can't hold"),
        "{said}"
    );
    assert_eq!(rows, "0.1");
    // More than the server has for sorting.
    let long = format!("\"[\"\"{}\"\"]\"", "x".repeat(1_000_000));
    let (is_taken, said, rows) = into(&home, "my", "json", &long, &[]);
    assert!(is_taken && !said.contains("compared"), "{said}");
    assert_eq!(rows.len(), 1_000_004);
    for (name, _) in MYSQL {
        for (type_name, value, reason) in [
            ("decimal(20,0)", "1.2E+11", "has an exponent"),
            ("decimal(5,2)", "1.239", "would be rounded"),
            ("varchar(3)", "abc  ", "there is room for 3"),
            ("text character set latin1", "aşb", "Incorrect string value"),
        ] {
            let (is_taken, said, rows) = into(&home, name, type_name, value, &[]);
            assert!(
                !is_taken && said.contains(reason),
                "{name} {type_name}: {said}"
            );
            assert_eq!(rows, "", "{name} {type_name}");
        }
        let (is_taken, said, rows) = into(&home, name, "set('x','y')", "\"y,x\"", &[]);
        assert!(
            is_taken && said.contains("written in another way"),
            "{name}: {said}"
        );
        assert_eq!(rows, "x,y");
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn mysql_finds_the_table_with_the_same_capitals_and_exports_all_columns() {
    let home = home("");
    for (name, port) in MYSQL {
        add_server(&home, name, "mysql", port);
        let table = unique("Names");
        let small = table.to_lowercase();
        // Only one of them can take back rows.
        for (table, engine) in [(&table, "myisam"), (&small, "innodb")] {
            let columns = "(id int, hidden int invisible, x text)";
            sql(
                &home,
                name,
                &format!("create table {table} {columns} engine = {engine}"),
            );
        }
        fs::write(home.path("x.csv"), "id,hidden,x\n1,2,a\n").unwrap();
        let refused = home.run(&["import", name, &table, "x.csv", "--yes"]);
        let taken = home.run(&["import", name, &small, "x.csv", "--yes"]);
        let file = home.run(&["export", name, &small]);
        let count = sql(&home, name, &format!("select count(*) from {table}"));
        sql(&home, name, &format!("drop table {table}, {small}"));
        let said = bad(&refused);
        assert!(said.contains("has no transactions"), "{name}: {said}");
        good(&taken);
        assert_eq!(count, "0", "{name}");
        assert_eq!(text(&file.stdout), "id,hidden,x\n1,2,a\n", "{name}");
    }
}

/// The values lean on no setting of the server, and the file leaves none of its own behind.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_file_with_statements_for_mysql_works_in_every_mode() {
    let home = home("");
    for (name, port) in MYSQL {
        add_server(&home, name, "mysql", port);
        let table = unique("modes");
        sql(
            &home,
            name,
            &format!("create table {table} (id int primary key, x text)"),
        );
        sql(
            &home,
            name,
            &format!("insert into {table} values (0, 'a\\\\b''c\\nd')"),
        );
        let export = ["export", name, &table, "--format", "insert"];
        let file = text(&home.run(&export).stdout);
        let copy = format!("{table}_copy");
        sql(&home, name, &format!("create table {copy} like {table}"));
        let script = format!(
            "set sql_mode = 'NO_BACKSLASH_ESCAPES';\n{}select concat('it is ', @@sql_mode);",
            file.replace(&table, &copy)
        );
        let mode = run_all(DatabaseKind::Mysql, port, &script);
        let same = sql(
            &home,
            name,
            &format!("select count(*) from {table} a join {copy} b on a.id = b.id and a.x = b.x"),
        );
        sql(&home, name, &format!("drop table {table}, {copy}"));
        assert_eq!(same, "1", "{name}: {file}");
        assert_eq!(mode, "it is NO_BACKSLASH_ESCAPES", "{name}");
    }
}

/// Exports what a function returns that writes into a table, and returns what is said.
fn export_what_writes(home: &Home, name: &str, creator: &str, body: &str, call: &str) -> String {
    let table = unique("writes");
    let filled = |text: &str| {
        let function = format!("{table}_f");
        text.replace("{t}", &table).replace("{f}", &function)
    };
    sql(home, name, &format!("create table {table} (id int)"));
    sql(home, creator, &filled(&format!("create function {body}")));
    let output = home.run(&["export", name, &filled(call)]);
    let count = sql(home, name, &format!("select count(*) from {table}"));
    sql(home, creator, &filled("drop function {f}"));
    sql(home, name, &format!("drop table {table}"));
    assert_eq!(count, "0", "{name}");
    bad(&output)
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_function_cannot_write_in_an_export_from_mysql_and_mariadb() {
    let home = home("");
    for (name, port) in MYSQL {
        add_server(&home, name, "mysql", port);
        // Only this user may make functions that write.
        good(&home.add(
            "root",
            &format!(
                "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = {port}\n\
                 database = \"querent\"\nuser = \"root\"\npassword = \"querent\"\n"
            ),
        ));
        let body = "{f}() returns int deterministic modifies sql data \
                    begin insert into {t} values (1); return 1; end";
        let said = export_what_writes(&home, name, "root", body, "select {f}()");
        assert!(said.contains("READ ONLY transaction"), "{name}: {said}");
        good(&home.run(&["connection", "remove", "root", "--yes"]));
    }
}

/// It would even keep what it writes when the transaction ends.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_function_cannot_write_in_an_export_from_oracle() {
    let home = home("");
    add_server(&home, "ora", "oracle", 15219);
    let body = "{f} return number is pragma autonomous_transaction; \
                begin insert into {t} values (1); commit; return 1; end;";
    let said = export_what_writes(&home, "ora", "ora", body, "select {f} from dual");
    assert!(said.contains("read operations only"), "{said}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn an_export_from_postgresql_tells_of_more_and_fewer_rows_than_the_table_has() {
    let home = home("");
    add_server(&home, "pg", "postgres", 54329);
    let schema = unique("rows");
    let run = |statement: String| sql(&home, "pg", &statement);
    run(format!("create schema {schema}"));
    run(format!("create table {schema}.parent (id int)"));
    run(format!(
        "create table {schema}.child () inherits ({schema}.parent)"
    ));
    run(format!("insert into {schema}.child values (1)"));
    run(format!(
        "create table {schema}.parts (id int) partition by range (id)"
    ));
    run(format!(
        "create table {schema}.part partition of {schema}.parts for values from (0) to (9)"
    ));
    let parent = home.run(&["export", "pg", &format!("{schema}.parent")]);
    let parts = home.run(&["export", "pg", &format!("{schema}.parts")]);
    // Someone who may see only some of the rows.
    run(format!("create role {schema} login password 'querent'"));
    run(format!("grant usage on schema {schema} to {schema}"));
    run(format!("grant select on {schema}.parent to {schema}"));
    run(format!(
        "alter table {schema}.parent enable row level security"
    ));
    run(format!(
        "create policy few on {schema}.parent using (id > 5)"
    ));
    good(&home.add(
        "guest",
        &format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 54329\ndatabase = \"querent\"\n\
             user = \"{schema}\"\npassword = \"querent\"\n"
        ),
    ));
    let guest = home.run(&["export", "guest", &format!("{schema}.parent")]);
    home.run(&["disconnect", "guest"]);
    run(format!("drop schema {schema} cascade"));
    run(format!("drop role {schema}"));
    let said = good(&parent);
    assert!(said.contains("rows of the tables below this one"), "{said}");
    assert!(said.contains("child"), "{said}");
    let said = good(&parts);
    assert!(!said.contains("below this one"), "{said}");
    let said = bad(&guest);
    assert!(said.contains("may see only some of the rows"), "{said}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn oracle_keeps_the_moments_of_a_region_and_all_columns() {
    let home = home("");
    add_server(&home, "ora", "oracle", 15219);
    let table = unique("regions");
    let copy = format!("{table}_copy");
    let run = |statement: String| sql(&home, "ora", &statement);
    run(format!(
        "create table {table} (id number primary key, z timestamp with time zone, \
         h number invisible)"
    ));
    // The same time of day twice, once in summer and once an hour later.
    for (id, utc) in [(1, "00:30"), (2, "01:30")] {
        run(format!(
            "insert into {table} (id, z, h) values ({id}, \
             (timestamp '2024-10-27 {utc}:00 +00:00') at time zone 'Europe/Berlin', 7)"
        ));
    }
    run(format!(
        "create table {copy} (id number, z timestamp with time zone, h number)"
    ));
    let exported = home.run(&["export", "ora", &table, "-o", "x.csv"]);
    let imported = home.run(&["import", "ora", &copy, "x.csv", "--yes"]);
    let same = run(format!(
        "select count(*) from {table} a join {copy} b on a.id = b.id and a.h = b.h and \
         sys_extract_utc(a.z) = sys_extract_utc(b.z) and \
         extract(timezone_region from a.z) = extract(timezone_region from b.z)"
    ));
    for table in [&table, &copy] {
        run(format!("drop table {table} purge"));
    }
    good(&exported);
    good(&imported);
    assert_eq!(same, "2");
    for (type_name, value) in [("number", "1e-200"), ("date", "1582-10-10")] {
        let (is_taken, said, rows) = into(&home, "ora", type_name, value, &[]);
        assert!(!is_taken, "{type_name}: {said}");
        assert_eq!(rows, "");
    }
    is_told(
        &home,
        "ora",
        &[
            (
                "interval day to second(2)",
                "0 00:00:00.129",
                "+00 00:00:00.13",
            ),
            ("interval day to second(0)", "-1 02:00:00.5", "-01 02:00:01"),
        ],
    );
}
