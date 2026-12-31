//! The rules for every driver, and how values are written.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::{
    process::Command,
    time::{Duration, Instant},
};

use common::{File, connect, refusal, run, run_with, value};
use querent_core::{
    Access, Cell, ErrorKind, Limits, Purpose, Session, TransactionState, ValueKind,
};
use tokio::{sync::mpsc, time::sleep};

const SLOW: &str = "with recursive n(x) as (select 1 union all select x + 1 from n) \
                    select count(*) from n";
const MANY: &str = "with recursive n(x) as (select 1 union all select x + 1 from n \
                    where x < 1000000) select x, 'row ' || x from n";

#[tokio::test]
async fn one_statement_runs_and_a_hidden_second_one_is_refused() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    for text in [
        "insert into t values (1); insert into t values (2)",
        "select 1; pragma user_version = 7",
        "select 1 -- \n; delete from t",
    ] {
        let error = refusal(&mut *session, text).await;
        assert_eq!(error.kind, ErrorKind::SeveralStatements, "{text}");
    }
    assert_eq!(value(&mut *session, "select count(*) from t").await, "0");
    // Not even prepared, which would carry the pragma out.
    assert_eq!(value(&mut *session, "pragma user_version").await, "0");
    let error = refusal(&mut *session, "select 1\0; delete from t").await;
    assert_eq!(error.kind, ErrorKind::Statement);
    run(&mut *session, "select 1; -- fine").await;
    run(&mut *session, "  -- nothing\n").await;
}

/// Only numbers that every version of SQLite writes in the same way: newer ones show more digits.
#[tokio::test]
async fn values_are_written_as_the_sqlite3_program_writes_them() {
    let file = File::new(
        "create table t(i integer, r real, n numeric(10,2), s text, b blob, d datetime, \
         f boolean, j json, any_); \
         insert into t values (9223372036854775807, 1.0, 1.25, 'a b', x'00ff', \
         '2026-01-02 03:04:05', 1, '{\"a\":1}', 0.1), \
         (-9223372036854775808, 1e300, 100, '', x'', null, 0, null, 0.125), \
         (null, -9e999, 1e19, 'ä€𝄞', zeroblob(3), 0, null, null, 'x');",
    );
    let mut session = file.user().await;
    let outcome = run(&mut *session, "select * from t").await;
    let cli = |column: &str| {
        let output = Command::new("sqlite3")
            .arg(file.path())
            .arg(format!("select {column} from t"))
            .output()
            .expect("this test needs the program sqlite3");
        String::from_utf8(output.stdout).unwrap()
    };
    for (at, column) in ["i", "r", "n", "s", "d", "f", "j", "any_"]
        .iter()
        .enumerate()
    {
        let at = if at >= 4 { at + 1 } else { at };
        let ours: String = outcome
            .rows
            .iter()
            .map(|row| format!("{}\n", row[at].as_str().unwrap_or("")))
            .collect();
        assert_eq!(ours, cli(column), "{column}");
    }
    let blobs: Vec<_> = outcome.rows.iter().map(|row| row[4].as_str()).collect();
    assert_eq!(blobs, [Some("X'00FF'"), Some("X''"), Some("X'000000'")]);
    assert_eq!(outcome.rows[1][5], Cell::Null);
    let kinds: Vec<_> = outcome.columns.iter().map(|c| c.kind).collect();
    use ValueKind::{Binary, Boolean, Json, Number, Text, Time};
    assert_eq!(
        kinds,
        [
            Number, Number, Number, Text, Binary, Time, Boolean, Json, Number
        ]
    );
    assert_eq!(outcome.columns[2].type_name, "numeric(10,2)");
    assert_eq!(outcome.columns[8].type_name, "real");
    let source = outcome.columns[3].source.as_ref().unwrap();
    assert_eq!((&*source.relation, &*source.column), ("t", "s"));
}

#[tokio::test]
async fn long_and_broken_texts_and_long_blobs_are_cut() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let limits = Limits {
        cell: 6,
        ..Limits::default()
    };
    let outcome = run_with(
        &mut *session,
        "select 'ääääääää', zeroblob(1000000), cast(x'41ff42' as text)",
        limits,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome.rows[0],
        [
            Cell::Cut {
                start: "ääääää".to_owned(),
                length: 8
            },
            Cell::Cut {
                start: "X'0000".to_owned(),
                length: 2_000_003
            },
            Cell::Text("A\u{fffd}B".to_owned()),
        ]
    );
    assert!(outcome.notices[0].message.contains("UTF-8"));
}

#[tokio::test]
async fn a_million_rows_with_a_small_limit_are_quick() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let limits = Limits {
        rows: 10,
        may_write: false,
        ..Limits::default()
    };
    let start = Instant::now();
    let outcome = run_with(&mut *session, MANY, limits).await.unwrap();
    assert_eq!(outcome.rows.len(), 10);
    assert!(outcome.summary.truncated);
    assert!(start.elapsed() < Duration::from_millis(500));
}

#[tokio::test]
async fn a_write_at_the_limit_finishes() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let limits = Limits {
        rows: 2,
        ..Limits::default()
    };
    let insert = "insert into t with recursive n(x) as (select 1 union all select x + 1 from n \
                  where x < 100) select x from n returning a";
    let outcome = run_with(&mut *session, insert, limits).await.unwrap();
    assert_eq!(outcome.rows.len(), 2);
    assert!(outcome.summary.truncated);
    assert_eq!(outcome.summary.affected, Some(100));
    assert_eq!(value(&mut *session, "select count(*) from t").await, "100");
    // A closed channel is the same as the limit.
    let (sender, receiver) = mpsc::channel(1);
    drop(receiver);
    let summary = session.run(insert, Limits::default(), sender).await;
    assert_eq!(summary.unwrap().affected, Some(100));
}

#[tokio::test]
async fn affected_rows_are_counted_for_changes_only() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    for (statement, affected) in [
        ("insert into t values (1), (2)", Some(2)),
        ("update t set a = 3 where a = 9", Some(0)),
        ("delete from t", Some(2)),
        ("create table u(a)", None),
        ("drop table u", None),
        ("select 1", None),
        ("pragma user_version = 3", None),
    ] {
        let outcome = run(&mut *session, statement).await;
        assert_eq!(outcome.summary.affected, affected, "{statement}");
    }
}

#[tokio::test]
async fn transactions_show_their_state_and_roll_back_on_close() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    assert_eq!(session.transaction(), TransactionState::Idle);
    run(&mut *session, "begin").await;
    run(&mut *session, "insert into t values (1)").await;
    assert_eq!(session.transaction(), TransactionState::Open);
    run(&mut *session, "commit").await;
    assert_eq!(session.transaction(), TransactionState::Idle);
    run(&mut *session, "begin").await;
    run(&mut *session, "insert into t values (2)").await;
    session.close().await;
    let mut session = file.user().await;
    assert_eq!(value(&mut *session, "select count(*) from t").await, "1");
}

#[tokio::test]
async fn errors_name_their_place() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let error = refusal(&mut *session, "select 'ää' from nope").await;
    assert_eq!(error.kind, ErrorKind::Statement);
    assert_eq!(error.code.as_deref(), Some("SQLITE_ERROR"));
    assert!(error.message.contains("nope"), "{error:?}");
    let error = refusal(&mut *session, "select 'ää', wrong from t").await;
    assert_eq!(error.position, Some(13), "{error:?}");
    let error = refusal(&mut *session, "select ?").await;
    assert_eq!(error.kind, ErrorKind::Unsupported);
}

async fn cancel_after(session: &mut dyn Session, statement: &str, after: Duration) -> ErrorKind {
    let canceler = session.canceler();
    let stop = tokio::spawn(async move {
        sleep(after).await;
        // As the engine does, again and again.
        loop {
            canceler.cancel().await.unwrap();
            sleep(Duration::from_millis(20)).await;
        }
    });
    let error = refusal(session, statement).await;
    stop.abort();
    error.kind
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_statement_leaves_the_session_usable() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    // Before it starts, while it runs, and while rows stream.
    for after in [Duration::ZERO, Duration::from_millis(100)] {
        let kind = cancel_after(&mut *session, SLOW, after).await;
        assert_eq!(kind, ErrorKind::Cancelled);
        assert_eq!(value(&mut *session, "select 1").await, "1");
    }
    let endless = "with recursive n(x) as (select 1 union all select x + 1 from n) \
                   select x from n";
    let limits = Limits {
        rows: usize::MAX,
        ..Limits::default()
    };
    let (sender, mut receiver) = mpsc::channel(1);
    let canceler = session.canceler();
    let reading = tokio::spawn(async move {
        let mut batches = 0;
        while receiver.recv().await.is_some() {
            batches += 1;
            if batches > 3 {
                canceler.cancel().await.unwrap();
            }
        }
    });
    let result = session.run(endless, limits, sender).await;
    assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled);
    reading.await.unwrap();
    assert_eq!(value(&mut *session, "select 1").await, "1");
    // At its end, and when nothing runs.
    session.canceler().cancel().await.unwrap();
    assert_eq!(value(&mut *session, "select 1").await, "1");
    assert!(!session.is_lost());
}

#[tokio::test]
async fn a_statement_that_takes_too_long_ends() {
    let file = File::new("create table t(a)");
    for purpose in [Purpose::User, Purpose::Agent] {
        let mut session = file.connect(purpose).await;
        let limits = Limits {
            time: Some(Duration::from_millis(200)),
            ..Limits::default()
        };
        let start = Instant::now();
        let error = run_with(&mut *session, SLOW, limits).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Timeout);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(value(&mut *session, "select 1").await, "1");
    }
}

#[tokio::test]
async fn a_locked_database_says_so_and_can_be_cancelled() {
    let file = File::new("create table t(a)");
    let other = rusqlite::Connection::open(file.path()).unwrap();
    let mut session = file.user().await;
    other.execute_batch("begin exclusive").unwrap();
    let kind = cancel_after(&mut *session, "select * from t", Duration::from_millis(100)).await;
    assert_eq!(kind, ErrorKind::Cancelled);
    let start = Instant::now();
    let error = refusal(&mut *session, "insert into t values (1)").await;
    assert_eq!(error.code.as_deref(), Some("SQLITE_BUSY"), "{error:?}");
    assert!(error.message.starts_with("the database is locked"));
    assert!(start.elapsed() > Duration::from_secs(4));
    other.execute_batch("commit").unwrap();
    run(&mut *session, "insert into t values (1)").await;
}

#[tokio::test]
async fn a_read_only_connection_of_the_user_writes_nothing() {
    let file = File::new("create table t(a)");
    let mut profile = file.profile();
    profile.access = Access::ReadOnly;
    let before = file.bytes();
    let mut session = connect(&profile, Purpose::User).await.unwrap();
    let target = file.folder.path().join("copy.db");
    let vacuum = format!("vacuum into '{}'", target.display());
    for statement in [
        "insert into t values (1)",
        "create table u(a)",
        "pragma user_version = 3",
        &vacuum,
    ] {
        refusal(&mut *session, statement).await;
    }
    assert!(!target.exists());
    assert_eq!(file.bytes(), before);
    run(&mut *session, "begin").await;
    assert_eq!(value(&mut *session, "select count(*) from t").await, "0");
}

/// On POSIX, closing any descriptor of a file drops all locks that the process holds on it. So
/// nothing in this process may open a database but SQLite, which knows about that.
#[tokio::test]
async fn a_failed_connect_leaves_the_locks_of_other_sessions_alone() {
    let file = File::new("create table t(a)");
    let mut writer = file.user().await;
    run(&mut *writer, "begin exclusive").await;
    run(&mut *writer, "insert into t values (1)").await;
    let failed = connect(&file.profile(), Purpose::User).await;
    assert!(failed.is_err(), "the file is locked");
    // Another process, which the locks have to keep out.
    let outside = Command::new("sqlite3")
        .arg(file.path())
        .arg("insert into t values (2)")
        .output()
        .expect("this test needs the program sqlite3");
    let errors = String::from_utf8_lossy(&outside.stderr);
    assert!(
        errors.contains("locked"),
        "another process could write: {errors}"
    );
    run(&mut *writer, "commit").await;
    assert_eq!(value(&mut *writer, "pragma integrity_check").await, "ok");
}

/// The usual way to rebuild a table. With enforced keys, `drop table` would delete its rows and
/// with them those of the other table.
#[tokio::test]
async fn foreign_keys_are_enforced_only_with_the_option() {
    let file = File::new(
        "create table customers(id integer primary key); \
         create table orders(customer references customers on delete cascade); \
         insert into customers values (1); insert into orders values (1)",
    );
    let rebuild = [
        "begin",
        "create table new(id integer primary key, name text)",
        "insert into new(id) select id from customers",
        "drop table customers",
        "alter table new rename to customers",
        "commit",
    ];
    let mut session = file.user().await;
    for statement in rebuild {
        run(&mut *session, statement).await;
    }
    assert_eq!(
        value(&mut *session, "select count(*) from orders").await,
        "1"
    );
    run(&mut *session, "insert into orders values (99)").await;

    let mut profile = file.profile();
    profile
        .options
        .insert("foreign-keys".to_owned(), "true".to_owned());
    let mut enforcing = connect(&profile, Purpose::User).await.unwrap();
    let error = refusal(&mut *enforcing, "insert into orders values (98)").await;
    assert_eq!(
        error.code.as_deref(),
        Some("SQLITE_CONSTRAINT"),
        "{error:?}"
    );
    run(&mut *enforcing, "delete from customers where id = 1").await;
    let left = value(
        &mut *enforcing,
        "select count(*) from orders where customer = 1",
    )
    .await;
    assert_eq!(left, "0");
}

/// The endless statement holds the lock for writing. Its thread has to let go of it, however
/// early the session is dropped.
#[tokio::test]
async fn a_dropped_session_stops_its_statement() {
    const ENDLESS: &str = "insert into t with recursive n(x) as (select 1 union all \
                           select x + 1 from n) select sum(x) from n";
    let file = File::new("create table t(a)");
    let limits = Limits {
        time: None,
        ..Limits::default()
    };
    for wait in [None, Some(Duration::from_millis(200))] {
        let mut session = file.user().await;
        let (sender, _receiver) = mpsc::channel(1);
        let mut running = session.run(ENDLESS, limits, sender);
        // Once polled, the statement is on its way to the thread.
        tokio::select! {
            biased;
            _ = &mut running => panic!("it never ends"),
            () = sleep(wait.unwrap_or_default()) => {}
        }
        drop(running);
        drop(session);
        let mut other = file.user().await;
        run(&mut *other, "insert into t values (1)").await;
    }
    let mut session = file.user().await;
    assert_eq!(value(&mut *session, "select count(*) from t").await, "2");
}

#[tokio::test]
async fn a_cancel_around_the_end_of_a_statement_leaves_the_next_one_alone() {
    const QUICK: &str = "insert into t with recursive n(x) as (select 1 union all \
                         select x + 1 from n where x < 3000) select x from n";
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let mut kept = 0;
    for round in 0..300_u64 {
        let cancel = session.canceler();
        let (result, ()) = tokio::join!(run_with(&mut *session, QUICK, Limits::default()), async {
            sleep(Duration::from_micros(round % 60 * 40)).await;
            cancel.cancel().await.unwrap();
        });
        match result {
            Ok(_) => kept += 3000,
            Err(error) => assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}"),
        }
        let count = value(&mut *session, "select count(*) from t").await;
        assert_eq!(count, kept.to_string(), "round {round}");
    }
}

#[tokio::test]
async fn a_rollback_of_the_whole_transaction_is_said() {
    let file = File::new("create table t(a unique)");
    let mut session = file.user().await;
    run(&mut *session, "begin").await;
    run(&mut *session, "insert into t values (1)").await;
    // One that only undoes itself.
    let error = refusal(&mut *session, "insert into t values (1)").await;
    assert!(!error.message.contains("rolled back"), "{error:?}");
    let error = refusal(&mut *session, "insert or rollback into t values (1)").await;
    assert!(
        error.message.contains("rolled back the whole transaction"),
        "{error:?}"
    );
    assert_eq!(session.transaction(), TransactionState::Idle);

    run(&mut *session, "begin").await;
    run(&mut *session, "insert into t values (2)").await;
    let cancel = session.canceler();
    let endless = "insert into t with recursive n(x) as (select 3 union all \
                   select x + 1 from n) select x from n where x < 0";
    let (result, ()) = tokio::join!(run_with(&mut *session, endless, Limits::default()), async {
        sleep(Duration::from_millis(100)).await;
        cancel.cancel().await.unwrap();
    });
    let error = result.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert!(
        error.message.contains("rolled back the whole transaction"),
        "{error:?}"
    );
    assert_eq!(value(&mut *session, "select count(*) from t").await, "0");
}

#[tokio::test]
async fn a_transaction_that_is_behind_is_told_to_roll_back() {
    let file = File::new("pragma journal_mode = wal; create table t(a)");
    let mut behind = file.user().await;
    run(&mut *behind, "begin").await;
    run(&mut *behind, "select * from t").await;
    let mut other = file.user().await;
    run(&mut *other, "insert into t values (1)").await;
    let error = refusal(&mut *behind, "insert into t values (2)").await;
    assert!(
        error.hint.unwrap().contains("rollback"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn the_row_limit_also_ends_a_statement_whose_next_row_never_comes() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let limits = Limits {
        rows: 10,
        time: None,
        may_write: false,
        ..Limits::default()
    };
    let endless = "with recursive n(x) as (select 1 union all select x + 1 from n) \
                   select x from n where x <= 10";
    let outcome = run_with(&mut *session, endless, limits).await.unwrap();
    assert_eq!((outcome.rows.len(), outcome.summary.truncated), (10, true));
    let exact = "with recursive n(x) as (values (1) union all select x + 1 from n where x < 10) \
                 select x from n";
    let outcome = run_with(&mut *session, exact, limits).await.unwrap();
    assert_eq!((outcome.rows.len(), outcome.summary.truncated), (10, false));
}

#[tokio::test]
async fn a_profile_with_a_tunnel_is_refused() {
    let file = File::new("create table t(a)");
    let mut profile = file.profile();
    profile.ssh = Some(querent_core::SshTunnel {
        host: "jump".to_owned(),
        port: None,
        user: None,
    });
    let error = connect(&profile, Purpose::User).await.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Profile, "{error:?}");
}
