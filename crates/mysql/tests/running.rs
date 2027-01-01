//! Statements of the user: results, types, errors, limits, cancelling and transactions.

#![allow(clippy::unwrap_used, reason = "a test")]

mod common;

use std::{process::Command, sync::Arc, time::Duration};

use common::*;
use querent_core::{
    Cancel, Cell, ErrorKind, Limits, Output, Purpose, Session, TransactionState, ValueKind,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

fn limit(rows: usize, may_write: bool) -> Limits {
    Limits {
        rows,
        may_write,
        ..Limits::default()
    }
}

/// Ten to the power of `digits` rows, without a table of that size. Without the hint MySQL would
/// write a good part of them to its disk before it sends the first one.
fn numbers(digits: usize) -> String {
    let ten = "(select 0 n union all select 1 union all select 2 union all select 3 union all \
               select 4 union all select 5 union all select 6 union all select 7 union all \
               select 8 union all select 9)";
    let from: Vec<String> = (0..digits).map(|i| format!("{ten} d{i}")).collect();
    let sum: Vec<String> = (0..digits)
        .map(|i| format!("d{i}.n * {}", 10usize.pow(i as u32)))
        .collect();
    format!(
        "select /*+ no_bnl() */ {} as n from {}",
        sum.join(" + "),
        from.join(", ")
    )
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn one_statement_runs_and_never_two() {
    in_database(async |s, _| {
        run(s, "create table t (i int)").await;
        for sql in ["select 1;", "select 1; -- the end", "select ';'"] {
            run(s, sql).await;
        }
        for sql in [
            "select 1; insert into t values (1)",
            "insert into t values (1); insert into t values (2)",
            "select 1;/**/insert into t values (1)",
            "select 1 /*! ; insert into t values (1) */",
        ] {
            let error = fail(s, sql).await;
            assert_eq!(error.code.as_deref(), Some("1064"), "{sql}: {error:?}");
        }
        for sql in [
            "select 1; select 2",
            "select 1; select 1",
            "select 1;/**/insert into t values (1)",
            "select 1; -- and\nselect 1;",
        ] {
            let error = fail(s, sql).await;
            assert_eq!(error.kind, ErrorKind::SeveralStatements, "{sql}: {error:?}");
        }
        assert_eq!(value(s, "select count(*) from t").await, "0");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn errors_carry_the_code_and_the_position() {
    in_database(async |s, _| {
        let error = fail(s, "select *\nfrom t where é =").await;
        assert_eq!(error.code.as_deref(), Some("1064"));
        assert_eq!(error.position, Some(25));
        for (sql, position) in [
            ("select a from t where from t", 22),
            ("select a from t where from t;", 22),
            ("select from from", 7),
            ("select * form t where a = 1 and b = 2 and c = 3 and d = 4 and e = 5 and f = 6 and g = 7 and h = 8", 9),
        ] {
            let error = fail(s, sql).await;
            assert_eq!(error.position, Some(position), "{sql}: {error:?}");
        }
        let error = fail(s, "select * from nothing").await;
        assert_eq!(error.code.as_deref(), Some("1146"));
        assert_eq!(error.kind, ErrorKind::Statement);
        // The session goes on.
        assert_eq!(value(s, "select 1").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn affected_rows_and_warnings_are_reported() {
    in_database(async |s, _| {
        assert_eq!(run(s, "create table t (i tinyint)").await.0.affected, None);
        let inserted = run(s, "insert into t values (1), (2), (3)").await.0;
        assert_eq!(inserted.affected, Some(3));
        let updated = run(s, "update t set i = i where i = 9").await.0;
        assert_eq!(updated.affected, Some(0));
        let (_, ran) = run(s, "insert ignore into t values (1000)").await;
        assert_eq!(ran.notices.len(), 1, "{:?}", ran.notices);
        assert_eq!(ran.notices[0].code.as_deref(), Some("1264"));
        let (_, ran) = run(s, "select 1/0 as x").await;
        assert_eq!(ran.notices[0].message, "Division by 0");
        assert_eq!(ran.texts(), [["∅"]]);
    })
    .await;
}

/// What the `mysql` client in the container prints for each column.
fn client_shows(database: &str, query: &str) -> Vec<String> {
    let mariadb = port() == 33079;
    let (container, program) = if mariadb {
        ("querent-mariadb-1", "mariadb")
    } else {
        ("querent-mysql-1", "mysql")
    };
    let output = Command::new("docker")
        .args(["exec", "-e", "MYSQL_PWD=querent", container, program])
        .args(["-uroot", "--batch", "--raw", "--skip-column-names"])
        .args(["--binary-as-hex", "--default-character-set=utf8mb4"])
        .args([database, "-e", query])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    text.trim_end_matches('\n')
        .split('\t')
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn every_type_is_written_as_the_client_of_the_server_writes_it() {
    let columns: &[(&str, &str)] = &[
        ("tinyint", "-128"),
        ("tinyint unsigned", "255"),
        ("boolean", "true"),
        ("smallint", "-32768"),
        ("mediumint unsigned", "16777215"),
        ("int", "-2147483648"),
        ("bigint", "-9223372036854775808"),
        ("bigint unsigned", "18446744073709551615"),
        ("decimal(65,30)", "-12345678901234567890.123456789"),
        ("decimal(5,0) unsigned", "99999"),
        ("float", "3.14159"),
        ("double", "1e300"),
        ("bit(1)", "b'1'"),
        ("bit(12)", "b'101010101010'"),
        ("date", "'0000-00-00'"),
        ("datetime(6)", "'2026-01-02 03:04:05.000006'"),
        ("timestamp", "'2026-01-02 03:04:05'"),
        ("time(3)", "'-838:59:58.5'"),
        ("year", "2026"),
        ("char(5)", "'ab'"),
        ("varchar(20)", "'é € 𝄞'"),
        ("varchar(20) character set latin1", "'é ü'"),
        ("varchar(20) character set utf16", "'é 𝄞'"),
        ("binary(4)", "x'00ff'"),
        ("varbinary(10)", "x'deadbeef'"),
        ("tinyblob", "x'01'"),
        ("blob", "'text in a blob'"),
        ("mediumblob", "x''"),
        ("longblob", "null"),
        ("tinytext", "'a'"),
        ("text", "'b'"),
        ("mediumtext", "'c'"),
        ("longtext", "''"),
        ("enum('x','y y')", "'y y'"),
        ("set('a','b')", "'a,b'"),
        ("json", "'{\"k\": [1, 2.5, \"é\", null]}'"),
        ("geometry", "st_geomfromtext('point(1 2)')"),
        ("point", "st_geomfromtext('point(3 4)')"),
        ("polygon", "st_geomfromtext('polygon((0 0,1 0,1 1,0 0))')"),
    ];
    in_database(async |s, database| {
        let definitions: Vec<String> = columns
            .iter()
            .enumerate()
            .map(|(i, (kind, _))| format!("c{i} {kind} null"))
            .collect();
        run(s, &format!("create table t ({})", definitions.join(", "))).await;
        let values: Vec<&str> = columns.iter().map(|(_, value)| *value).collect();
        // Zero dates need another mode.
        run(s, "set sql_mode = ''").await;
        run(s, &format!("insert into t values ({})", values.join(", "))).await;
        let query = "select * from t";
        let (_, ran) = run(s, query).await;
        let expected = client_shows(database, query);
        let mariadb = port() == 33079;
        let got: Vec<String> = ran.rows[0]
            .iter()
            .map(|cell| cell.as_str().unwrap_or("NULL").to_owned())
            .collect();
        for (i, (kind, _)) in columns.iter().enumerate() {
            // The client of MariaDB writes NULL of bytes as if there were none.
            if mariadb && got[i] == "NULL" && expected[i] == "0x" {
                continue;
            }
            assert_eq!(got[i], expected[i], "{kind}");
        }
        let described = ran.columns.unwrap();
        for (column, (kind, _)) in described.iter().zip(columns) {
            let expected = match *kind {
                "boolean" => "tinyint",
                "varchar(20) character set latin1" | "varchar(20) character set utf16" => {
                    "varchar(20)"
                }
                "point" | "polygon" if !mariadb => "geometry",
                // MariaDB keeps JSON as text.
                "json" if mariadb => "longtext",
                kind if kind.starts_with("enum") => "enum",
                kind if kind.starts_with("set") => "set",
                kind => kind,
            };
            assert_eq!(column.type_name, expected, "{kind}");
            let source = column.source.as_ref().unwrap();
            assert_eq!(source.relation, "t");
            assert_eq!(source.schema, database);
        }
        assert_eq!(described[0].kind, ValueKind::Number);
        assert_eq!(described[12].kind, ValueKind::Binary);
        assert_eq!(described[14].kind, ValueKind::Time);
        // An expression comes from no table.
        let (_, ran) = run(s, "select 1 + 1, binary 'a', 'x' as y").await;
        assert!(
            ran.columns
                .as_ref()
                .unwrap()
                .iter()
                .all(|c| c.source.is_none())
        );
        assert_eq!(ran.texts(), [["2", "0x61", "x"]]);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn long_values_are_cut() {
    in_database(async |s, _| {
        let limits = Limits {
            cell: 5,
            ..Limits::default()
        };
        let (result, ran) =
            run_with(s, "select repeat('é', 100), repeat(x'ab', 8000000)", limits).await;
        result.unwrap();
        assert_eq!(
            ran.rows[0],
            [
                Cell::Cut {
                    start: "ééééé".to_owned(),
                    length: 100
                },
                Cell::Cut {
                    start: "0xABA".to_owned(),
                    length: 16_000_002
                }
            ]
        );
        // Longer than one packet.
        let parts = ["repeat('a', 6000000)"; 3].join(", ");
        let (result, ran) = run_with(s, &format!("select {parts}, 7"), limits).await;
        result.unwrap();
        assert_eq!(ran.rows[0][3], Cell::Text("7".to_owned()));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_million_rows_with_a_small_limit_are_quick() {
    in_database(async |s, _| {
        let sql = numbers(9);
        let started = Instant::now();
        let (result, ran) = run_with(s, &sql, limit(100, false)).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 100);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(value(s, "select 1").await, "1");

        // All of them, in batches.
        let (result, ran) = run_with(s, &numbers(6), limit(2_000_000, false)).await;
        assert!(!result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 1_000_000);
        assert!(ran.batches >= 2_000);

        // A result just over the limit ends by itself.
        let (result, ran) = run_with(s, &numbers(3), limit(999, false)).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 999);
        let (result, _) = run_with(s, &numbers(3), limit(1_000, false)).await;
        assert!(!result.unwrap().truncated);

        // A statement that may write is never stopped.
        let (result, ran) = run_with(s, &numbers(5), limit(3, true)).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 3);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_closed_channel_ends_the_statement() {
    in_database(async |s, _| {
        let (sender, receiver) = mpsc::channel::<Output>(1);
        drop(receiver);
        let summary = s
            .run(&numbers(7), limit(5_000, false), sender)
            .await
            .unwrap();
        assert!(summary.truncated);
        assert_eq!(value(s, "select 1").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn ending_a_long_result_keeps_the_open_transaction() {
    in_database(async |s, _| {
        run(s, "create table t (i int) engine = innodb").await;
        run(s, "begin").await;
        run(s, "insert into t values (1)").await;
        let locking = format!("{} for update", numbers(7));
        for sql in [numbers(7), locking] {
            let (result, _) = run_with(s, &sql, limit(10, false)).await;
            assert!(result.unwrap().truncated);
            assert_eq!(s.transaction(), TransactionState::Open);
            assert_eq!(value(s, "select count(*) from t").await, "1");
        }
        run(s, "commit").await;
        assert_eq!(s.transaction(), TransactionState::Idle);
        assert_eq!(value(s, "select count(*) from t").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_transaction_state_follows_the_server() {
    in_database(async |s, _| {
        run(s, "create table t (i int primary key) engine = innodb").await;
        assert_eq!(s.transaction(), TransactionState::Idle);
        run(s, "start transaction").await;
        assert_eq!(s.transaction(), TransactionState::Open);
        run(s, "insert into t values (1)").await;
        fail(s, "insert into t values (1)").await;
        // An error undoes the statement only.
        assert_eq!(s.transaction(), TransactionState::Open);
        // This one commits.
        run(s, "create table u (i int)").await;
        assert_eq!(s.transaction(), TransactionState::Idle);
        run(s, "set autocommit = 0").await;
        assert_eq!(s.transaction(), TransactionState::Idle);
        run(s, "insert into t values (2)").await;
        assert_eq!(s.transaction(), TransactionState::Open);
        run(s, "rollback").await;
        assert_eq!(value(s, "select count(*) from t").await, "1");
    })
    .await;
}

/// Cancels after `delay`, and again until the statement ends, as the engine does.
async fn cancel_while(
    session: &mut dyn Session,
    sql: &str,
    limits: Limits,
    delay: Duration,
) -> Result<querent_core::Summary, querent_core::Error> {
    let canceler: Arc<dyn Cancel> = session.canceler();
    let mut work = Box::pin(run_with(session, sql, limits));
    if let Ok((result, _)) = timeout(delay, &mut work).await {
        return result;
    }
    loop {
        canceler.cancel().await.unwrap();
        if let Ok((result, _)) = timeout(Duration::from_millis(200), &mut work).await {
            return result;
        }
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_can_be_cancelled_at_any_time() {
    in_database(async |s, _| {
        run(s, "create table t (i int) engine = innodb").await;
        run(s, "insert into t values (1), (2), (3)").await;
        // Before it starts: the request has no effect on what comes later.
        s.canceler().cancel().await.unwrap();
        assert_eq!(value(s, "select sleep(0.2)").await, "0");

        // While it runs. `sleep` ends as if nothing had happened.
        let started = Instant::now();
        let error = cancel_while(
            s,
            "select sleep(30)",
            limit(10, false),
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
        let error = cancel_while(
            s,
            "update t set i = i + sleep(30)",
            limit(10, true),
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(25));
        assert_eq!(value(s, "select sum(i) from t").await, "6");

        // While rows stream, and right at the end.
        for delay in [1, 20, 80, 200] {
            let result = cancel_while(
                s,
                &numbers(6),
                limit(2_000_000, false),
                Duration::from_millis(delay),
            )
            .await;
            if let Err(error) = result {
                assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
            }
            assert_eq!(value(s, "select 1").await, "1");
        }
        for _ in 0..30 {
            let canceler = s.canceler();
            let (result, ()) = tokio::join!(
                run_with(s, "select sleep(0.002)", limit(10, false)),
                async {
                    sleep(Duration::from_millis(2)).await;
                    canceler.cancel().await.unwrap();
                }
            );
            if let Err(error) = result.0 {
                assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
            }
            assert_eq!(value(s, "select sleep(0.01)").await, "0");
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_time_limit_ends_a_statement_and_the_session_goes_on() {
    let limits = Limits {
        time: Some(Duration::from_millis(500)),
        may_write: false,
        ..Limits::default()
    };
    in_database(async |s, database| {
        for purpose in [Purpose::User, Purpose::Agent] {
            with_login(database, &[READ], async |login| {
                let mut session = connect(&profile_in(database, &login), purpose).await;
                for sql in [
                    "select sleep(30)",
                    "select count(*) from information_schema.columns a, \
                     information_schema.columns b, information_schema.columns c",
                    "do sleep(30)",
                ] {
                    let started = Instant::now();
                    let (result, _) = run_with(&mut *session, sql, limits).await;
                    let error = result.unwrap_err();
                    assert_eq!(error.kind, ErrorKind::Timeout, "{sql}: {error:?}");
                    assert!(started.elapsed() < Duration::from_secs(25));
                    assert_eq!(value(&mut *session, "select 1").await, "1");
                }
                session.close().await;
            })
            .await;
        }
        let _ = s;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_procedure_shows_its_first_result_and_says_that_there_are_more() {
    in_database(async |s, _| {
        run(s, "create table t (i int)").await;
        run(
            s,
            "create procedure p() begin select 1 as a; select 2 as b, 3 as c; \
             insert into t values (1); end",
        )
        .await;
        let (_, ran) = run(s, "call p()").await;
        assert_eq!(ran.texts(), [["1"]]);
        assert!(ran.notices[0].message.contains("1 more result"), "{ran:?}");
        assert_eq!(value(s, "select count(*) from t").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn another_character_set_is_set_back() {
    in_database(async |s, _| {
        run(
            s,
            "create table t (i int, v varchar(20) character set utf8mb4)",
        )
        .await;
        run(s, "insert into t values (0, 'x')").await;
        // The server itself puts the other two back after a function.
        run(
            s,
            "create function f_results() returns int deterministic begin \
             set character_set_results = latin1; return 1; end",
        )
        .await;
        let mut changes = vec![
            vec!["set names latin1"],
            vec!["set character_set_connection = latin1"],
            vec!["set character_set_results = binary"],
            vec!["\u{b}set names latin1"],
            vec!["/*!set names latin1 */"],
            vec!["prepare p from 'set names latin1'", "execute p"],
            // A function, in a statement that looks harmless.
            vec!["select f_results()"],
            vec!["update t set i = f_results() where i >= 0"],
            // Also when the user has switched off what the server would say.
            vec![
                "set session session_track_system_variables = ''",
                "select f_results()",
            ],
            vec!["prepare q from 'set names latin1'", "execute q"],
        ];
        if value(s, "select version() like '%MariaDB%'").await == "1" {
            changes.push(vec!["execute immediate 'set names latin1'"]);
            changes.push(vec![
                "set statement max_statement_time = 0 for set names latin1",
            ]);
            changes.push(vec!["begin not atomic set names latin1; end"]);
        }
        for (number, statements) in (1..).zip(changes) {
            let mut notices = Vec::new();
            for sql in &statements {
                notices.extend(run(s, sql).await.1.notices);
            }
            // `set statement` puts it back by itself on some versions.
            if !statements[0].starts_with("set statement") {
                assert_eq!(notices.len(), 1, "{statements:?}: {notices:?}");
            }
            run(s, &format!("insert into t values ({number}, '日本é')")).await;
            let stored = format!("select hex(v) from t where i = {number}");
            assert_eq!(
                value(s, &stored).await,
                "E697A5E69CACC3A9",
                "{statements:?}"
            );
            assert_eq!(value(s, "select '日本'").await, "日本", "{statements:?}");
        }
        // Nothing is asked after a plain write, which would change what this returns.
        run(s, "set session session_track_system_variables = default").await;
        run(s, "insert into t values (100, 'a'), (101, 'b')").await;
        assert_eq!(value(s, "select row_count()").await, "2");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_killed_connection_is_lost() {
    in_database(async |s, _| {
        let id = value(s, "select connection_id()").await;
        run(s, "begin").await;
        let mut admin = admin().await;
        run(&mut *admin, &format!("kill {id}")).await;
        let error = fail(s, "select 1").await;
        assert!(s.is_lost(), "{error:?}");
        assert_eq!(s.transaction(), TransactionState::Idle);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_dropped_session_stops_its_statement() {
    in_database(async |s, _| {
        let mut other = admin().await;
        let id = value(&mut *other, "select connection_id()").await;
        let sleeping = run_with(&mut *other, "do sleep(60)", Limits::default());
        assert!(timeout(Duration::from_millis(300), sleeping).await.is_err());
        drop(other);
        let busy = format!(
            "select count(*) from information_schema.processlist where id = {id} \
             and info is not null"
        );
        for _ in 0..50 {
            if value(s, &busy).await == "0" {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
        panic!("the statement goes on");
    })
    .await;
}

/// A query whose first `matching` rows come at once, while each of the other rows up to 100
/// takes half a second to be passed over. The server sends rows on when it has some kilobytes of them.
fn slow_tail(matching: usize, width: usize) -> String {
    format!("select i, repeat('x', {width}) from t where i <= {matching} or sleep(0.5) = 7")
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_ends_at_the_limit_also_when_further_rows_come_slowly() {
    in_database(async |s, _| {
        run(s, "create table t (i int primary key)").await;
        let values: Vec<String> = (1..=100).map(|i| format!("({i})")).collect();
        run(s, &format!("insert into t values {}", values.join(","))).await;
        let soon = Duration::from_secs(20);

        // Rows past the limit have arrived.
        let started = Instant::now();
        let (result, ran) = run_with(s, &slow_tail(30, 2_000), limit(10, false)).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 10);
        assert!(started.elapsed() < soon, "{:?}", started.elapsed());
        // The request to stop it has arrived by now. An interrupted `sleep` ends at once.
        let started = Instant::now();
        run(s, "do sleep(1)").await;
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );

        // They are still with the server when the time is up.
        let limits = Limits {
            time: Some(Duration::from_secs(1)),
            ..limit(10, false)
        };
        let (result, ran) = run_with(s, &slow_tail(11, 1), limits).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 10);

        // Rows are passed on while the statement goes on, which ends when nobody listens.
        let (sender, mut receiver) = mpsc::channel(4);
        let started = Instant::now();
        let listen = async {
            let mut rows = 0;
            while rows == 0 {
                if let Some(Output::Rows(more)) = receiver.recv().await {
                    rows += more.len();
                }
            }
            drop(receiver);
            started.elapsed()
        };
        let sql = slow_tail(11, 2_000);
        let (result, first) = tokio::join!(s.run(&sql, limit(1_000, false), sender), listen);
        assert!(first < soon, "{first:?}");
        assert!(result.unwrap().truncated);
        assert!(started.elapsed() < soon, "{:?}", started.elapsed());
        assert_eq!(value(s, "select count(*) from t").await, "100");
    })
    .await;
}

/// A row of this size is taken apart while it arrives.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_very_long_row_is_cut_like_any_long_value() {
    in_database(async |s, _| {
        run(s, "begin").await;
        // Each value is below what a server allows for one.
        let value = "repeat('é', 6000000)";
        let sql = format!(
            "select 1 as a, {value} as b, null as c, 'after' as d, {value} as e, {value} as f \
             union all select 2, 'short', 3, 'g', x'00', 'h'"
        );
        let (_, ran) = run(s, &sql).await;
        let Cell::Cut { start, length } = &ran.rows[0][1] else {
            panic!("{:?}", ran.rows[0][1]);
        };
        assert_eq!(start.chars().count(), Limits::default().cell);
        assert!(start.chars().all(|c| c == 'é'));
        assert_eq!(*length, 6_000_000);
        assert_eq!(ran.rows[0][2], Cell::Null);
        assert_eq!(ran.rows[0][3].as_str(), Some("after"));
        assert_eq!(ran.rows[1][1].as_str(), Some("short"));
        assert!(ran.notices.is_empty(), "{:?}", ran.notices);
        assert_eq!(s.transaction(), TransactionState::Open);
    })
    .await;
}

/// An interrupted `sleep` ends like any other.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_that_may_write_and_was_stopped_is_not_silently_a_success() {
    let mut session = admin().await;
    let limits = Limits {
        time: Some(Duration::from_millis(400)),
        ..Limits::default()
    };
    for sql in ["do sleep(3)", "select sleep(3)"] {
        match run_with(&mut *session, sql, limits).await {
            (Ok(_), ran) => assert!(
                ran.notices
                    .iter()
                    .any(|n| n.message.contains("asked to stop")),
                "{sql}: {ran:?}"
            ),
            (Err(error), _) => assert_eq!(error.kind, ErrorKind::Timeout, "{sql}: {error:?}"),
        }
    }
}

/// Stopping it would undo the write.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_that_may_write_is_not_stopped_at_the_limit() {
    in_database(async |s, _| {
        run(s, "create table t (i int)").await;
        run(s, "create table log (i int)").await;
        run(s, &format!("insert into t {}", numbers(4))).await;
        run(
            s,
            "create function writes(i int) returns int deterministic begin \
             insert into log values (i); return i; end",
        )
        .await;
        let (result, ran) = run_with(s, "select writes(i) from t", limit(10, true)).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 10);
        assert_eq!(value(s, "select count(*) from log").await, "10000");
    })
    .await;
}

/// A deadlock ends the transaction of one side, which its error doesn't say.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_error_that_ends_the_transaction_is_noticed() {
    in_database(async |s, database| {
        run(s, "create table t (i int primary key, n int)").await;
        run(s, "insert into t values (1, 0), (2, 0)").await;
        let mut other = admin().await;
        run(&mut *other, &format!("use {database}")).await;
        for (session, row) in [(&mut *s, 1), (&mut *other, 2)] {
            run(session, "begin").await;
            run(session, &format!("update t set n = 1 where i = {row}")).await;
        }
        let (first, second) = tokio::join!(
            run_with(s, "update t set n = 2 where i = 2", Limits::default()),
            async {
                sleep(Duration::from_millis(300)).await;
                run_with(
                    &mut *other,
                    "update t set n = 2 where i = 1",
                    Limits::default(),
                )
                .await
            }
        );
        let (error, loser) = match (first.0, second.0) {
            (Err(error), Ok(_)) => (error, s.transaction()),
            (Ok(_), Err(error)) => (error, other.transaction()),
            results => panic!("one of them has to lose: {results:?}"),
        };
        assert_eq!(error.code.as_deref(), Some("1213"), "{error:?}");
        assert_eq!(loser, TransactionState::Idle);
        run(s, "rollback").await;
        run(&mut *other, "rollback").await;
    })
    .await;
}

/// The protocol cuts what is longer than 16 MB into parts, and the length of such a value
/// begins with the same byte as the end of a result.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn statements_and_values_of_16_mb_arrive_whole() {
    let mut session = admin().await;
    let (_, ran) = run(&mut *session, "select repeat('x', 16777216), 'after'").await;
    assert!(
        matches!(
            ran.rows[0][0],
            Cell::Cut {
                length: 16_777_216,
                ..
            }
        ),
        "{:?}",
        ran.rows[0][1]
    );
    assert_eq!(ran.rows[0][1].as_str(), Some("after"));
    // With the byte that says it is a statement, exactly one full part, which an empty one has
    // to follow. And one that needs two parts, which is more than MariaDB takes by default.
    let mariadb = value(&mut *session, "select version() like '%MariaDB%'").await == "1";
    let two_parts = (!mariadb).then_some(0xff_ffff);
    for length in std::iter::once(0xff_fffe).chain(two_parts) {
        let text = "x".repeat(length - "select length('')".len());
        let sql = format!("select length('{text}')");
        assert_eq!(
            value(&mut *session, &sql).await,
            text.len().to_string(),
            "{length}"
        );
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn types_of_mariadb_have_their_names() {
    in_database(async |s, _| {
        if value(s, "select version() like '%MariaDB%'").await != "1" {
            return;
        }
        run(s, "create table t (a uuid, b inet4, c inet6, d int)").await;
        let (_, ran) = run(s, "select * from t").await;
        let names: Vec<String> = ran
            .columns
            .unwrap()
            .into_iter()
            .map(|c| c.type_name)
            .collect();
        assert_eq!(names, ["uuid", "inet4", "inet6", "int"]);
    })
    .await;
}
