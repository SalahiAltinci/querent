//! Running statements: rules 1 to 6 for drivers in `docs/design.md`.

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use common::{
    Proxy, Tls, connect, fail, in_database, in_schema, port, run, run_with, user, value, with_agent,
};
use querent_core::{
    Cell, ColumnSource, ErrorKind, Limits, Output, Profile, Purpose, Session, TlsMode,
    TransactionState, ValueKind,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

/// Not `from generate_series(...)`: that writes all rows to the disk of the server first.
const ENDLESS: &str = "select generate_series(1, 1000000000000)";

const READ: Limits = Limits {
    rows: 100,
    cell: 10_000,
    time: None,
    may_write: false,
};

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_text_with_several_statements_is_refused_and_nothing_runs() {
    in_schema(async |session, _| {
        run(session, "create table t (i int)").await;
        for text in [
            "insert into t values (1); insert into t values (2)",
            "select 1; commit; delete from t",
            "insert into t values (1);;/* x */ select 1",
            "insert into t values (1) -- ;\n; select 1",
            "select ';' as \";\"; insert into t values (1)",
            "begin; insert into t values (1); commit",
            "select $$;$$; insert into t values (1)",
            "select E'\\'; insert into t values (1); --'; insert into t values (2)",
        ] {
            let error = fail(session, text).await;
            assert_eq!(error.kind, ErrorKind::SeveralStatements, "{text}: {error}");
            assert_eq!(session.transaction(), TransactionState::Idle);
        }
        assert_eq!(value(session, "select count(*) from t").await, "0");
        // One statement stays one, whatever is in it.
        for text in [
            "select 1;",
            ";; select 1 ;; -- ; select 2",
            "select ';;'",
            "select $$ ; delete from t; $$",
        ] {
            run(session, text).await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_text_without_a_statement_does_nothing() {
    let mut session = user().await;
    for text in ["", " ;", "-- nothing", "/* nothing */"] {
        let (summary, ran) = run(&mut *session, text).await;
        assert_eq!(summary.affected, None);
        assert!(ran.columns.is_none());
    }
    let error = fail(&mut *session, "select $1::int").await;
    assert!(error.message.contains("$1"), "{error}");
    let error = fail(&mut *session, "select '\0'").await;
    assert_eq!(error.kind, ErrorKind::Statement);
    assert_eq!(value(&mut *session, "select 1").await, "1");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn values_are_written_as_psql_writes_them() {
    in_schema(async |session, schema| {
        run(session, "set timezone = 'Asia/Kolkata'").await;
        run(session, "create type mood as enum ('sad', 'very happy')").await;
        run(session, "create type pair as (a int, b text)").await;
        run(session, "create domain positive as int check (value > 0)").await;
        let mood = "mood".to_owned();
        let cases = [
            ("true", "t", "boolean", ValueKind::Boolean),
            (
                "(-32768)::smallint",
                "-32768",
                "smallint",
                ValueKind::Number,
            ),
            ("12345678901", "12345678901", "bigint", ValueKind::Number),
            (
                "0.10::numeric(10,2)",
                "0.10",
                "numeric(10,2)",
                ValueKind::Number,
            ),
            ("'NaN'::numeric", "NaN", "numeric", ValueKind::Number),
            (
                "1e300::float8",
                "1e+300",
                "double precision",
                ValueKind::Number,
            ),
            ("0.1::real", "0.1", "real", ValueKind::Number),
            ("'1.5'::money", "$1.50", "money", ValueKind::Number),
            ("'ab'::char(4)", "ab  ", "character(4)", ValueKind::Text),
            (
                "'ab'::varchar(9)",
                "ab",
                "character varying(9)",
                ValueKind::Text,
            ),
            ("'ü\n李'", "ü\n李", "text", ValueKind::Text),
            ("date '2024-02-29'", "2024-02-29", "date", ValueKind::Time),
            (
                "timestamptz '2024-01-01 00:00:00.5+00'",
                "2024-01-01 05:30:00.5+05:30",
                "timestamp with time zone",
                ValueKind::Time,
            ),
            (
                "timestamp(3) '2024-01-01 12:00'",
                "2024-01-01 12:00:00",
                "timestamp(3) without time zone",
                ValueKind::Time,
            ),
            (
                "interval '1 year 2 days 3:04'",
                "1 year 2 days 03:04:00",
                "interval",
                ValueKind::Time,
            ),
            (
                "array[[1,null],[3,4]]",
                "{{1,NULL},{3,4}}",
                "integer[]",
                ValueKind::Other,
            ),
            (
                "array['a b','']",
                "{\"a b\",\"\"}",
                "text[]",
                ValueKind::Other,
            ),
            (
                "'{\"b\": 1,  \"a\":2}'::json",
                "{\"b\": 1,  \"a\":2}",
                "json",
                ValueKind::Json,
            ),
            (
                "'{\"b\": 1,  \"a\":2}'::jsonb",
                "{\"a\": 2, \"b\": 1}",
                "jsonb",
                ValueKind::Json,
            ),
            (
                "int4range(1,5,'[]')",
                "[1,6)",
                "int4range",
                ValueKind::Other,
            ),
            ("'very happy'::mood", "very happy", &mood, ValueKind::Text),
            (
                "row(1,'x y')::pair",
                "(1,\"x y\")",
                "pair",
                ValueKind::Other,
            ),
            // The server itself reports the type below a domain.
            ("5::positive", "5", "integer", ValueKind::Number),
            (
                "'\\xdeadBEEF'::bytea",
                "\\xdeadbeef",
                "bytea",
                ValueKind::Binary,
            ),
            (
                "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid",
                "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
                "uuid",
                ValueKind::Other,
            ),
            ("inet '10.0.0.1/8'", "10.0.0.1/8", "inet", ValueKind::Other),
            ("point(1,2)", "(1,2)", "point", ValueKind::Other),
            ("'101'::bit(3)", "101", "bit(3)", ValueKind::Other),
        ];
        for (expression, text, type_name, kind) in cases {
            let (_, ran) = run(session, &format!("select {expression} as x")).await;
            assert_eq!(ran.texts(), [[text]], "{expression}");
            let column = &ran.columns.unwrap()[0];
            assert_eq!(
                (column.name.as_str(), column.type_name.as_str(), column.kind),
                ("x", type_name, kind),
                "{expression}"
            );
        }
        // Outside of the search path, a type is named with its schema.
        run(session, "reset search_path").await;
        let sql = format!("select 'sad'::{schema}.mood");
        let (_, ran) = run(session, &sql).await;
        assert_eq!(ran.columns.unwrap()[0].type_name, format!("{schema}.mood"));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_type_of_an_extension_has_its_name_and_text() {
    in_database(async |profile| {
        let mut session = connect(profile, Purpose::User).await;
        run(&mut *session, "create extension hstore").await;
        let (_, ran) = run(&mut *session, "select 'a=>1, b=>NULL'::hstore h").await;
        assert_eq!(ran.texts(), [["\"a\"=>\"1\", \"b\"=>NULL"]]);
        assert_eq!(ran.columns.unwrap()[0].type_name, "hstore");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn null_is_not_an_empty_text_and_long_values_are_cut() {
    let mut session = user().await;
    let limits = Limits {
        cell: 3,
        ..Limits::default()
    };
    let sql = "select null, '', 'äöü', 'äöüß', 'NULL'";
    let (_, ran) = run_with(&mut *session, sql, limits).await;
    let cut = |start: &str, length| Cell::Cut {
        start: start.to_owned(),
        length,
    };
    assert_eq!(
        ran.rows,
        [[
            Cell::Null,
            Cell::Text(String::new()),
            Cell::Text("äöü".to_owned()),
            cut("äöü", 4),
            cut("NUL", 4),
        ]]
    );
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn columns_name_the_table_column_that_they_come_from() {
    in_schema(async |session, schema| {
        run(
            session,
            "create table \"My T\" (id int, gone int, \"a b\" text)",
        )
        .await;
        run(session, "alter table \"My T\" drop column gone").await;
        let source = |column: &str| {
            Some(ColumnSource {
                schema: schema.to_owned(),
                relation: "My T".to_owned(),
                column: column.to_owned(),
            })
        };
        let sources = async |session: &mut dyn Session, sql: &str| -> Vec<Option<ColumnSource>> {
            let (_, ran) = run(session, sql).await;
            let columns = ran.columns.unwrap();
            columns.into_iter().map(|column| column.source).collect()
        };
        let sql = "select x.\"a b\" as other, id, id + 1, ctid, id from \"My T\" x";
        assert_eq!(
            sources(session, sql).await,
            [
                source("a b"),
                source("id"),
                None,
                source("ctid"),
                source("id")
            ]
        );
        // With the same table and number, but no old name.
        run(session, "alter table \"My T\" rename id to key").await;
        assert_eq!(
            sources(session, "select key from \"My T\"").await,
            [source("key")]
        );
        let (_, ran) = run(session, "select from \"My T\"").await;
        assert_eq!(ran.columns, Some(Vec::new()));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn rows_arrive_while_the_statement_still_runs() {
    let mut session = user().await;
    let (sender, mut receiver) = mpsc::channel(4);
    let sql = "select i, pg_sleep(case when i > 2000 then 0.5 else 0 end)
        from generate_series(1, 2010) i";
    let started = Instant::now();
    let mut first = None;
    let collect = async {
        let mut rows = 0;
        while let Some(output) = receiver.recv().await {
            if let Output::Rows(batch) = output {
                first.get_or_insert(started.elapsed());
                rows += batch.len();
            }
        }
        rows
    };
    let (result, rows) = tokio::join!(session.run(sql, Limits::default(), sender), collect);
    result.unwrap();
    assert_eq!(rows, 2010);
    let (first, all) = (first.unwrap(), started.elapsed());
    assert!(first + Duration::from_secs(1) < all, "{first:?} of {all:?}");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn at_the_limit_a_write_finishes_and_all_its_rows_are_there() {
    in_schema(async |session, _| {
        run(session, "create table t (i int)").await;
        let limits = Limits {
            rows: 10,
            ..Limits::default()
        };
        let insert = "insert into t select generate_series(1, 20000) returning i";
        let (result, ran) = run_with(session, insert, limits).await;
        let summary = result.unwrap();
        assert_eq!((summary.affected, summary.truncated), (Some(20_000), true));
        assert_eq!(ran.rows.len(), 10);
        assert_eq!(value(session, "select count(*) from t").await, "20000");

        // The same when nobody listens any more.
        let (sender, receiver) = mpsc::channel(4);
        drop(receiver);
        let summary = session.run(insert, limits, sender).await.unwrap();
        assert_eq!((summary.affected, summary.truncated), (Some(20_000), true));
        assert_eq!(value(session, "select count(*) from t").await, "40000");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn at_the_limit_a_read_ends_early_and_the_next_statement_is_not_hit() {
    let mut session = user().await;
    for round in 0..50 {
        let started = Instant::now();
        let (result, ran) = run_with(&mut *session, ENDLESS, READ).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 100);
        assert!(started.elapsed() < Duration::from_secs(30));
        assert_eq!(value(&mut *session, "select 7").await, "7", "round {round}");
    }
    let (sender, receiver) = mpsc::channel(4);
    drop(receiver);
    let ended = timeout(
        Duration::from_secs(30),
        session.run("select pg_sleep(60)", READ, sender),
    );
    assert!(ended.await.unwrap().unwrap().truncated);
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn exactly_as_many_rows_as_the_limit_are_not_truncated() {
    let mut session = user().await;
    for begin in [false, true] {
        if begin {
            run(&mut *session, "begin").await;
        }
        for (count, truncated) in [(99, false), (100, false), (101, true), (0, false)] {
            let sql = format!("select generate_series(1, {count})");
            for may_write in [false, true] {
                let limits = Limits { may_write, ..READ };
                let (result, ran) = run_with(&mut *session, &sql, limits).await;
                assert_eq!(result.unwrap().truncated, truncated, "{count}");
                assert_eq!(ran.rows.len(), count.min(100));
            }
        }
    }
    let nothing = Limits { rows: 0, ..READ };
    let (result, ran) = run_with(&mut *session, "select 1", nothing).await;
    assert!(result.unwrap().truncated && ran.rows.is_empty() && ran.columns.is_some());
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn reading_up_to_the_limit_does_not_undo_the_transaction_around_it() {
    in_schema(async |session, _| {
        run(session, "create table t (i int)").await;
        run(session, "begin").await;
        run(session, "insert into t values (1)").await;
        // More than one portion, too.
        for rows in [100, 12_000] {
            let limits = Limits { rows, ..READ };
            let (result, ran) = run_with(session, ENDLESS, limits).await;
            assert!(result.unwrap().truncated);
            assert_eq!(ran.rows.len(), rows);
            assert_eq!(session.transaction(), TransactionState::Open);
        }
        let last = "select i from generate_series(1, 7000) i";
        let limits = Limits {
            rows: 9_000,
            ..READ
        };
        let (result, ran) = run_with(session, last, limits).await;
        assert!(!result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 7_000);
        let (result, _) = run_with(session, "select 1/0", limits).await;
        assert_eq!(result.unwrap_err().code.as_deref(), Some("22012"));
        assert_eq!(session.transaction(), TransactionState::Failed);
        run(session, "rollback").await;

        run(session, "begin").await;
        run(session, "insert into t values (1)").await;
        run_with(session, ENDLESS, READ).await.0.unwrap();
        run(session, "commit").await;
        assert_eq!(value(session, "select count(*) from t").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_cancelled_statement_ends_soon_and_leaves_the_session_usable() {
    for begin in [false, true] {
        let mut session = user().await;
        if begin {
            run(&mut *session, "begin").await;
        }
        let canceler = session.canceler();
        // A request while nothing runs must not hit what comes next.
        canceler.cancel().await.unwrap();
        let started = Instant::now();
        let running = run_with(&mut *session, "select pg_sleep(60)", Limits::default());
        let cancel = async {
            sleep(Duration::from_millis(300)).await;
            canceler.cancel().await.unwrap();
        };
        let ((result, _), ()) = tokio::join!(running, cancel);
        assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(!session.is_lost());
        if begin {
            assert_eq!(session.transaction(), TransactionState::Failed);
            run(&mut *session, "rollback").await;
        }
        assert_eq!(value(&mut *session, "select 1").await, "1");
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_that_takes_too_long_is_ended_by_the_driver() {
    async fn check(session: &mut dyn Session) {
        let limits = Limits {
            time: Some(Duration::from_millis(400)),
            ..READ
        };
        let started = Instant::now();
        let (result, _) = run_with(session, "select pg_sleep(60)", limits).await;
        assert_eq!(result.unwrap_err().kind, ErrorKind::Timeout);
        assert!(started.elapsed() < Duration::from_secs(30));
        assert_eq!(session.transaction(), TransactionState::Idle);
        assert_eq!(value(session, "select 1").await, "1");
    }
    check(&mut *user().await).await;
    with_agent(check).await;
    // A limit that the user has set in the server.
    let mut session = user().await;
    run(&mut *session, "set statement_timeout = 200").await;
    let error = fail(&mut *session, "select pg_sleep(60)").await;
    assert_eq!(error.kind, ErrorKind::Timeout);
}

/// Waits until the server works on the statement of a session.
async fn until_it_runs(other: &mut dyn Session, pid: &str) {
    let active = format!(
        "select count(*) from pg_stat_activity where pid = {pid} and wait_event = 'PgSleep'"
    );
    let running = async {
        while value(other, &active).await != "1" {
            sleep(Duration::from_millis(20)).await;
        }
    };
    let has_begun = timeout(Duration::from_secs(30), running).await;
    assert!(has_begun.is_ok(), "the statement never ran");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_connection_that_ends_during_a_statement_is_lost_and_the_outcome_unknown() {
    let mut other = user().await;
    let mut session = user().await;
    let pid = value(&mut *session, "select pg_backend_pid()").await;
    let end = format!("select pg_terminate_backend({pid})");
    let running = run_with(&mut *session, "select pg_sleep(60)", Limits::default());
    let ending = async {
        until_it_runs(&mut *other, &pid).await;
        run(&mut *other, &end).await;
    };
    let ((result, _), ()) = tokio::join!(running, ending);
    let error = result.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Lost);
    assert_eq!(error.code.as_deref(), Some("57P01"));
    assert!(error.message.contains("unknown"), "{error}");
    assert!(session.is_lost());
    let error = fail(&mut *session, "select 1").await;
    assert_eq!(error.kind, ErrorKind::Lost);

    // While nothing runs, it is certain that the next statement does nothing.
    let mut session = user().await;
    let pid = value(&mut *session, "select pg_backend_pid()").await;
    run(&mut *other, &format!("select pg_terminate_backend({pid})")).await;
    let left = format!("select count(*) from pg_stat_activity where pid = {pid}");
    while value(&mut *other, &left).await != "0" {
        sleep(Duration::from_millis(20)).await;
    }
    // The news has to get here.
    sleep(Duration::from_millis(300)).await;
    let error = fail(&mut *session, "create table never (i int)").await;
    assert_eq!(error.kind, ErrorKind::Lost);
    assert!(error.message.contains("was not run"), "{error}");
    assert!(session.is_lost());

    let proxy = Proxy::start(Tls::Pass).await;
    let mut session = connect(&proxy.profile(), Purpose::User).await;
    let pid = value(&mut *session, "select pg_backend_pid()").await;
    let running = run_with(&mut *session, "select pg_sleep(60)", Limits::default());
    let cutting = async {
        until_it_runs(&mut *other, &pid).await;
        proxy.cut();
    };
    let ((result, _), ()) = tokio::join!(running, cutting);
    let error = result.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Lost);
    assert!(error.message.contains("unknown"), "{error}");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_dropped_session_does_not_leave_its_statement_running() {
    let mut other = user().await;
    let mut session = user().await;
    let pid = value(&mut *session, "select pg_backend_pid()").await;
    let running = run_with(&mut *session, "select pg_sleep(60)", Limits::default());
    assert!(timeout(Duration::from_millis(300), running).await.is_err());
    drop(session);
    let left = format!("select count(*) from pg_stat_activity where pid = {pid}");
    let started = Instant::now();
    while value(&mut *other, &left).await != "0" {
        assert!(started.elapsed() < Duration::from_secs(30));
        sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_transaction_state_is_what_the_server_says() {
    use TransactionState::{Failed, Idle, Open};
    in_schema(async |session, _| {
        run(session, "create table t (i int primary key)").await;
        for (sql, works, state) in [
            ("begin", true, Open),
            ("insert into t values (1)", true, Open),
            ("savepoint a", true, Open),
            ("insert into t values (1)", false, Failed),
            ("select 1", false, Failed),
            ("rollback to a", true, Open),
            ("commit and chain", true, Open),
            ("select nonsense", false, Failed),
            ("rollback and chain", true, Open),
            ("end", true, Idle),
            ("select 1/0", false, Idle),
            ("start transaction", true, Open),
            ("abort", true, Idle),
            // With a warning, as in psql.
            ("commit", true, Idle),
        ] {
            let (result, _) = run_with(session, sql, Limits::default()).await;
            assert_eq!(result.is_ok(), works, "{sql}: {result:?}");
            assert_eq!(session.transaction(), state, "{sql}");
        }
        assert_eq!(value(session, "select count(*) from t").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_commit_that_saves_nothing_is_an_error() {
    in_schema(async |session, _| {
        run(session, "create table t (i int)").await;
        for commit in [
            "commit",
            "/* x */ end",
            "commit and no chain",
            "prepare transaction 'x'",
        ] {
            run(session, "begin").await;
            run(session, "insert into t values (1)").await;
            fail(session, "select 1/0").await;
            let error = fail(session, commit).await;
            assert!(error.message.contains("nothing was saved"), "{error}");
            assert_eq!(session.transaction(), TransactionState::Idle);
        }
        // Asked for, so no error.
        run(session, "begin").await;
        fail(session, "select 1/0").await;
        run(session, "rollback").await;

        // Some constraints are only checked at the end, after the rows were counted.
        run(
            session,
            "create table u (i int unique deferrable initially deferred)",
        )
        .await;
        let error = fail(session, "insert into u values (1), (1)").await;
        assert_eq!(error.code.as_deref(), Some("23505"));
        run(session, "begin").await;
        run(session, "insert into u values (1), (1)").await;
        let error = fail(session, "commit").await;
        assert_eq!(error.code.as_deref(), Some("23505"));
        assert_eq!(session.transaction(), TransactionState::Idle);
        assert_eq!(value(session, "select count(*) from u").await, "0");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn copying_through_the_connection_is_refused_and_does_not_hang() {
    in_schema(async |session, _| {
        run(session, "create table t (i int)").await;
        let copies = [
            "copy t from stdin",
            "copy t to stdout",
            "copy (select generate_series(1, 5000000)) to stdout",
        ];
        for limits in [Limits::default(), READ] {
            for sql in copies {
                let running = run_with(session, sql, limits);
                let (result, _) = timeout(Duration::from_secs(60), running).await.unwrap();
                let error = result.unwrap_err();
                assert_eq!(error.kind, ErrorKind::Unsupported, "{sql}: {error}");
                assert_eq!(value(session, "select 1").await, "1");
                // Also in a transaction.
                run(session, "begin").await;
                let (result, _) = run_with(session, sql, limits).await;
                assert_eq!(result.unwrap_err().kind, ErrorKind::Unsupported);
                run(session, "rollback").await;
                assert_eq!(value(session, "select 2").await, "2");
            }
        }
        let error = fail(session, "copy missing from stdin").await;
        assert_eq!(error.code.as_deref(), Some("42P01"));
        // Between the server and its own files there is no stream.
        let (summary, ran) = run(session, "copy t from program 'echo 5'").await;
        assert_eq!(summary.affected, None);
        assert_eq!(ran.notices[0].message, "COPY 1");
        assert_eq!(value(session, "select i from t").await, "5");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn errors_and_notices_carry_what_the_server_says() {
    let mut session = user().await;
    let error = fail(&mut *session, "select 'äöü', nonsense from pg_class").await;
    assert_eq!(error.code.as_deref(), Some("42703"));
    assert_eq!(error.position, Some(14));
    let sql = "do $$ begin
        raise warning 'first' using hint = 'h1';
        raise exception 'second' using errcode = 'QU001', detail = 'd', hint = 'h2';
    end $$";
    let (result, ran) = run_with(&mut *session, sql, Limits::default()).await;
    let error = result.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Statement);
    assert_eq!(
        (error.message.as_str(), error.code.as_deref()),
        ("second", Some("QU001"))
    );
    assert_eq!(
        (error.detail.as_deref(), error.hint.as_deref()),
        (Some("d"), Some("h2"))
    );
    assert_eq!(error.position, None);
    let [notice] = &ran.notices[..] else {
        panic!("{:?}", ran.notices);
    };
    assert_eq!(
        (notice.severity.as_str(), notice.message.as_str()),
        ("WARNING", "first")
    );
    assert_eq!(notice.hint.as_deref(), Some("h1"));

    run(&mut *session, "listen querent_test").await;
    let (_, ran) = run(&mut *session, "notify querent_test, 'hello'").await;
    let (_, later) = run(&mut *session, "select 1").await;
    let heard = ran.notices.iter().chain(&later.notices);
    assert_eq!(heard.filter(|n| n.message.contains("hello")).count(), 1);
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn statements_of_every_kind_run() {
    in_schema(async |session, schema| {
        for (sql, affected) in [
            ("create table t (i int, x text)", None),
            (
                "insert into t select g, 'x' from generate_series(1, 10) g",
                Some(10),
            ),
            ("update t set x = 'y' where i < 3", Some(2)),
            ("delete from t where i = 100", Some(0)),
            ("create table u as select * from t", Some(10)),
            (
                "merge into t using u on t.i = u.i when matched then delete",
                Some(10),
            ),
            // These can't run in a transaction.
            ("vacuum t", None),
            ("create index concurrently t_i on t (i)", None),
            ("reindex table concurrently t", None),
            (
                "create procedure p() language plpgsql as $$ begin insert into t values (1);
              commit; insert into t values (2); rollback; end $$",
                None,
            ),
            ("call p()", None),
            (
                "create function f(out a int, out b int) as 'select 1, 2' language sql",
                None,
            ),
            ("prepare q (int) as select $1 + 1", None),
        ] {
            let (summary, ran) = run(session, sql).await;
            assert_eq!(summary.affected, affected, "{sql}");
            assert!(ran.columns.is_none(), "{sql}");
        }
        for (sql, rows) in [
            ("select count(*) from t", vec![vec!["1"]]),
            ("select * from f()", vec![vec!["1", "2"]]),
            ("execute q(41)", vec![vec!["42"]]),
            ("explain (costs off) select 1", vec![vec!["Result"]]),
            ("show search_path", vec![vec![schema]]),
            (
                "values (1, 'a'), (2, null)",
                vec![vec!["1", "a"], vec!["2", "∅"]],
            ),
            ("table t", vec![vec!["1", "∅"]]),
            ("insert into t values (3) returning i", vec![vec!["3"]]),
        ] {
            let (_, ran) = run(session, sql).await;
            assert_eq!(ran.texts(), rows, "{sql}");
        }
        // Not even a question of the driver may come between these.
        run(session, "begin").await;
        run(session, "show search_path").await;
        run(session, "set transaction isolation level serializable").await;
        run(session, "declare c cursor for select generate_series(1, 9)").await;
        let (_, ran) = run(session, "fetch 2 from c").await;
        assert_eq!(ran.texts(), [["1"], ["2"]]);
        run(session, "commit").await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn another_client_encoding_is_set_back_before_it_can_change_a_text() {
    in_schema(async |session, _| {
        run(session, "create table t (id int, name text)").await;
        // As in the files of old versions of pg_dump, and in other ways.
        for (id, change) in [
            "set client_encoding = 'LATIN1'",
            "select set_config('client_encoding', 'LATIN1', false)",
            "do $$ begin set client_encoding = 'WIN1252'; end $$",
        ]
        .iter()
        .enumerate()
        {
            let (_, ran) = run(session, change).await;
            let notice = ran.notices.last().unwrap();
            assert!(notice.message.contains("client_encoding"), "{change}");
            assert_eq!(value(session, "show client_encoding").await, "UTF8");
            run(session, &format!("insert into t values ({id}, 'Zoë ä €')")).await;
            let sql = format!("select name || length(name) from t where id = {id}");
            assert_eq!(value(session, &sql).await, "Zoë ä €7", "{change}");
        }
        // Inside of a transaction, and after going back in it.
        run(session, "begin").await;
        run(session, "savepoint a").await;
        run(session, "set local client_encoding = 'LATIN1'").await;
        assert_eq!(value(session, "select 'ä' || length('ä')").await, "ä1");
        run(session, "rollback to a").await;
        assert_eq!(value(session, "select 'ä' || length('ä')").await, "ä1");
        run(session, "commit").await;
        assert_eq!(value(session, "select 'ä' || length('ä')").await, "ä1");
        let (_, ran) = run(session, "set client_encoding = 'UTF8'").await;
        assert_eq!(ran.notices, []);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_learns_that_its_texts_came_in_another_encoding() {
    with_agent(async |agent| {
        let sql = "select set_config('client_encoding', 'LATIN1', false)";
        let (_, ran) = run(agent, sql).await;
        let notice = &ran.notices[0];
        assert!(notice.message.contains("client_encoding"), "{notice:?}");
        assert_eq!(value(agent, "select 'ä' || length('ä')").await, "ä1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn bytes_that_are_no_text_are_never_replaced_in_silence() {
    let name = common::unique_name();
    let mut admin = user().await;
    let create =
        format!("create database {name} encoding 'SQL_ASCII' locale 'C' template template0");
    run(&mut *admin, &create).await;
    let profile = Profile {
        database: Some(name.clone()),
        ..common::profile()
    };
    let mut session = connect(&profile, Purpose::User).await;
    // The server refuses to send them.
    let error = fail(&mut *session, "select e'\\344'").await;
    let clean = value(&mut *session, "select 'ä'").await;
    session.close().await;
    run(&mut *admin, &format!("drop database {name} with (force)")).await;
    assert_eq!(error.code.as_deref(), Some("22021"));
    assert_eq!(clean, "ä");

    // Unless the statement itself asks for another encoding.
    let sql = "select set_config('client_encoding', 'LATIN1', false), 'ä'";
    let (_, ran) = run(&mut *admin, sql).await;
    assert_eq!(ran.texts(), [["LATIN1", "\u{fffd}"]]);
    assert!(ran.notices[0].message.contains("not UTF-8"));
    let (_, ran) = run(&mut *admin, "select 'ä'").await;
    assert_eq!((ran.texts(), ran.notices.len()), (vec![vec!["ä"]], 0));
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_notification_that_arrives_between_statements_comes_with_the_next_one() {
    let channel = common::unique_name();
    let mut listener = user().await;
    let mut sender = user().await;
    run(&mut *listener, &format!("listen {channel}")).await;
    for text in ["one", "two"] {
        run(&mut *sender, &format!("notify {channel}, '{text}'")).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (_, ran) = run(&mut *listener, "select 1").await;
    let messages: Vec<_> = ran.notices.iter().map(|notice| &notice.message).collect();
    let expected = ["one", "two"].map(|text| format!("notification on channel {channel}: {text}"));
    assert_eq!(messages, expected.iter().collect::<Vec<_>>());
    // Its own arrive with the statement itself.
    let (_, ran) = run(&mut *listener, &format!("notify {channel}, 'own'")).await;
    assert_eq!(ran.notices.len(), 1);
    let (_, ran) = run(&mut *listener, "select 1").await;
    assert_eq!(ran.notices, []);
}

/// Passes everything on between one client and the test database. The description of the columns
/// at which `countdown` ends goes to the client twice.
#[allow(clippy::unwrap_used, reason = "a failure here is a failed test")]
async fn repeat_a_description(listener: TcpListener, countdown: Arc<AtomicU64>) {
    let (mut client, _) = listener.accept().await.unwrap();
    let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
    let (mut from_client, mut to_client) = client.split();
    let (mut from_server, mut to_server) = server.split();
    let answers = async {
        while let Ok(kind) = from_server.read_u8().await {
            let length = from_server.read_u32().await.unwrap();
            let mut message = vec![kind];
            message.extend(length.to_be_bytes());
            message.resize(length as usize + 1, 0);
            from_server.read_exact(&mut message[5..]).await.unwrap();
            let ends = |left: u64| left.checked_sub(1);
            let is_it = kind == b'T'
                && countdown.try_update(Ordering::SeqCst, Ordering::SeqCst, ends) == Ok(1);
            for _ in 0..1 + usize::from(is_it) {
                let _ = to_client.write_all(&message).await;
            }
        }
    };
    tokio::select! { () = answers => {}, _ = tokio::io::copy(&mut from_client, &mut to_server) => {} }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_server_that_describes_a_result_twice_is_not_trusted_any_more() {
    // Once before the statement runs, and once with its rows.
    for description in [1, 2] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile {
            port: Some(listener.local_addr().unwrap().port()),
            tls: TlsMode::Disable,
            ..common::profile()
        };
        let countdown = Arc::new(AtomicU64::new(0));
        let between = tokio::spawn(repeat_a_description(listener, Arc::clone(&countdown)));
        let mut session = connect(&profile, Purpose::User).await;
        assert_eq!(value(&mut *session, "select 1").await, "1");
        countdown.store(description, Ordering::SeqCst);
        let error = fail(&mut *session, "select 1 as a, 2 as b").await;
        assert_eq!(error.kind, ErrorKind::Lost, "{error}");
        assert!(error.message.contains("described"), "{error}");
        assert!(session.is_lost());
        between.abort();
    }
}
