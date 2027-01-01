//! Running statements against the test database: one at a time, in batches, with limits, and
//! with values as text.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use common::{
    CANCELS, DEVELOPER, Proxy, SOON, admin, as_user, connect, fail, in_schema, run, run_with,
    until_running, value, with_user,
};
use querent_core::{
    Cell, ErrorKind, Limits, Output, Profile, Purpose, TransactionState, ValueKind,
};
use tokio::{sync::mpsc, time::sleep};

/// Computes for minutes, if nobody stops it.
const LONG: &str = "select count(*) from sys.all_objects a, sys.all_objects b, sys.all_objects c \
    where a.object_name || b.object_name || c.object_name like '%zz9%'";

fn read(rows: usize) -> Limits {
    Limits {
        rows,
        may_write: false,
        ..Limits::default()
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_text_with_several_statements_is_refused_and_nothing_runs() {
    in_schema(async |session, _| {
        run(session, "create table t (a number)").await;
        for sql in [
            "insert into t values (1); insert into t values (2)",
            "insert into t values (1);\n/\ninsert into t values (2)",
            "select 1 from dual; delete from t",
            "begin insert into t values (1); end;\n/\nbegin insert into t values (2); end;\n/",
        ] {
            assert_eq!(fail(session, sql).await.kind, ErrorKind::SeveralStatements);
        }
        // Here only the server can tell.
        for sql in [
            "begin insert into t values (1); end; begin insert into t values (2); end;",
            "begin insert into t values (1); end; insert into t values (2)",
            "insert into t values (1) insert into t values (2)",
        ] {
            assert_eq!(fail(session, sql).await.kind, ErrorKind::Statement);
        }
        assert_eq!(value(session, "select count(*) from t").await, "0");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_text_without_a_statement_does_nothing() {
    let mut session = admin().await;
    for text in ["", " ;", "/", "-- nothing", "/* nothing */"] {
        let (summary, ran) = run(&mut *session, text).await;
        assert_eq!(summary.affected, None);
        assert!(ran.columns.is_none());
    }
    let error = fail(&mut *session, "select :a from dual").await;
    assert_eq!(error.code.as_deref(), Some("ORA-01008"));
    assert!(error.hint.unwrap().contains("`:a`"));
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn statements_of_every_kind_run() {
    in_schema(async |session, _| {
        run(session, "create table t (a number, b varchar2(20));").await;
        let insert = "insert into t select level, 'x' from dual connect by level <= 3;";
        assert_eq!(run(session, insert).await.0.affected, Some(3));
        let (summary, _) = run(session, "update t set b = null where a > 5").await;
        assert_eq!(summary.affected, Some(0));
        let merge = "merge into t using dual on (a = 9) when not matched then insert values (9, 'y')";
        assert_eq!(run(session, merge).await.0.affected, Some(1));
        let (summary, _) = run(session, "begin delete from t where a = 9; end;").await;
        assert_eq!(summary.affected, None);
        run(session, "create or replace procedure p (x number) is\nbegin\n  delete from t where a = x;\nend;\n/\n").await;
        run(session, "call p(3)").await;
        run(session, "<<top>> begin p(2); end;").await;
        assert_eq!(value(session, "select count(*) from t").await, "1");
        let with = "with function f (x number) return number is begin return x + 1; end;\nselect f(a) from t;\n/";
        assert_eq!(value(session, with).await, "2");
        assert_eq!(value(session, "(select 1 from dual) union all select 2 from dual").await, "1");
        run(session, "comment on table t is 'a;b'").await;
        run(session, "truncate table t").await;
        let (_, ran) = run(session, "select * from t").await;
        assert_eq!(ran.columns.unwrap().len(), 2);
        assert!(ran.rows.is_empty());
        let (_, plan) = run(session, "explain plan for select * from t").await;
        assert!(plan.texts().iter().any(|row| row[0].contains("TABLE ACCESS FULL")), "{plan:?}");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_outside_of_a_transaction_is_saved_and_one_inside_is_not() {
    with_user(DEVELOPER, "", async |_, login| {
        let profile = as_user(login);
        let mut session = connect(&profile, Purpose::User).await;
        let mut other = connect(&profile, Purpose::User).await;
        let count = "select count(*) from t";
        run(&mut *session, "create table t (a number)").await;
        run(&mut *session, "insert into t values (1)").await;
        assert_eq!(session.transaction(), TransactionState::Idle);
        assert_eq!(value(&mut *other, count).await, "1");
        run(&mut *session, "begin insert into t values (2); end;").await;
        assert_eq!(value(&mut *other, count).await, "2");

        for begin in [
            "set transaction read write",
            "savepoint a",
            "lock table t in share mode",
        ] {
            run(&mut *session, begin).await;
            assert_eq!(session.transaction(), TransactionState::Open, "{begin}");
            run(&mut *session, "insert into t values (3)").await;
            assert_eq!(value(&mut *session, count).await, "3");
            assert_eq!(value(&mut *other, count).await, "2");
            fail(&mut *session, "insert into t values ('x')").await;
            assert_eq!(session.transaction(), TransactionState::Open);
            run(&mut *session, "rollback").await;
            assert_eq!(session.transaction(), TransactionState::Idle);
        }
        run(&mut *session, "savepoint a").await;
        run(&mut *session, "insert into t values (3)").await;
        run(&mut *session, "savepoint b").await;
        run(&mut *session, "insert into t values (4)").await;
        run(&mut *session, "rollback to b").await;
        assert_eq!(session.transaction(), TransactionState::Open);
        run(&mut *session, "commit").await;
        assert_eq!(session.transaction(), TransactionState::Idle);
        assert_eq!(value(&mut *other, count).await, "3");
        // Commits by itself.
        run(&mut *session, "savepoint a").await;
        run(&mut *session, "insert into t values (5)").await;
        run(&mut *session, "create table u (a number)").await;
        assert_eq!(session.transaction(), TransactionState::Idle);
        assert_eq!(value(&mut *other, count).await, "4");
        // Locks don't stay without a transaction.
        run(&mut *session, "select * from t for update").await;
        assert_eq!(session.transaction(), TransactionState::Idle);
        run(&mut *other, "delete from t").await;
        // A session that ends takes its transaction with it.
        run(&mut *session, "savepoint a").await;
        run(&mut *session, "insert into t values (6)").await;
        session.close().await;
        assert_eq!(value(&mut *other, count).await, "0");
        other.close().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn errors_carry_what_the_server_says_and_the_place() {
    in_schema(async |session, _| {
        let error = fail(session, "select 'ä' as a,\n  nope from dual").await;
        assert_eq!(error.kind, ErrorKind::Statement);
        assert_eq!(error.code.as_deref(), Some("ORA-00904"));
        assert_eq!(error.message, "\"NOPE\": invalid identifier");
        assert_eq!(error.position, Some(19));
        let error = fail(session, "begin\n  null;\n  nope;\nend;").await;
        assert_eq!(error.position, Some(16));
        assert!(error.message.contains("line 3, column 3"), "{error:?}");
        assert!(error.message.contains("PLS-00201"), "{error:?}");
        let error = fail(session, "exec p").await;
        assert_eq!((error.position, error.hint.is_some()), (Some(0), true));
        let error = fail(session, "select 1 from").await;
        assert!(error.position.is_some());
        let error = fail(
            session,
            "begin raise_application_error(-20123, 'Größe'); end;",
        )
        .await;
        assert_eq!(error.message, "Größe");
        assert_eq!(error.code.as_deref(), Some("ORA-20123"));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn what_cannot_be_compiled_is_an_error_with_its_place() {
    in_schema(async |session, _| {
        let sql = "create or replace function \"ä\" return number is\n  x number;\nbegin\n  \
                   return nope;\nend;\n/";
        let error = fail(session, sql).await;
        assert_eq!(error.code.as_deref(), Some("PLS-00201"), "{error:?}");
        let place: String = sql.chars().skip(error.position.unwrap()).collect();
        assert!(place.starts_with("nope"), "{place}");
        let detail = error.detail.unwrap();
        assert!(detail.contains("function ä was saved"), "{detail}");
        let error = fail(session, "create view v as select nope from dual").await;
        assert_eq!(error.code.as_deref(), Some("ORA-00904"));
        // In the first line, and in the body of a package.
        let error = fail(session, "create procedure p is begin nope; end;").await;
        assert_eq!(error.position, Some(28), "{error:?}");
        run(session, "create package q is procedure p; end;").await;
        let body = "create or replace\npackage body q is\n procedure p is begin nope; end;\nend;";
        let error = fail(session, body).await;
        assert_eq!(error.position, Some(body.find("nope").unwrap()));
        let error = fail(session, "alter package q compile body").await;
        assert_eq!(error.code.as_deref(), Some("PLS-00201"));
        assert_eq!(error.position, None);
        run(session, "create or replace procedure p is begin null; end;").await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn printed_lines_arrive_as_notices() {
    in_schema(async |session, _| {
        let lines = |ran: &common::Ran| -> Vec<String> {
            ran.notices
                .iter()
                .map(|notice| notice.message.clone())
                .collect()
        };
        let sql = "begin dbms_output.put_line('a ä'); dbms_output.put_line(''); \
                   dbms_output.put_line('b' || chr(10) || 'c'); end;";
        let (_, ran) = run(session, sql).await;
        assert_eq!(lines(&ran), ["a ä", "", "b\nc"]);
        assert!(
            run(session, "select 1 from dual")
                .await
                .1
                .notices
                .is_empty()
        );
        // More than fits into one variable, and lines of the greatest length.
        let sql = "begin for i in 1 .. 5000 loop dbms_output.put_line(rpad(i, 100, '.')); end \
                   loop; dbms_output.put_line(rpad('x', 32767, 'x')); \
                   dbms_output.put_line('y'); end;";
        let (_, ran) = run(session, sql).await;
        let printed = lines(&ran);
        assert_eq!(printed.len(), 5002);
        assert!(printed[4999].starts_with("5000."));
        assert_eq!(printed[5000].len(), 32767);
        assert_eq!(printed[5001], "y");
        // Also from a statement that fails, and from a function in a query.
        // The empty line is the one that doesn't fit any more.
        let sql = "begin dbms_output.put_line(rpad('x', 32766, 'x')); dbms_output.put_line(''); \
                   dbms_output.put_line('y'); end;";
        let (_, ran) = run(session, sql).await;
        let printed: Vec<_> = ran
            .notices
            .iter()
            .map(|notice| notice.message.len())
            .collect();
        assert_eq!(printed, [32766, 0, 1]);
        let sql = "begin dbms_output.put_line('before'); raise no_data_found; end;";
        let (result, ran) = run_with(session, sql, Limits::default()).await;
        assert!(result.is_err());
        assert_eq!(lines(&ran), ["before"]);
        run(
            session,
            "create function f return number is begin dbms_output.put_line('f'); return 1; end;",
        )
        .await;
        assert_eq!(lines(&run(session, "select f from dual").await.1), ["f"]);
        // Even if somebody has turned it off.
        run(session, "begin dbms_output.disable; end;").await;
        let (_, ran) = run(session, "begin dbms_output.put_line('again'); end;").await;
        assert_eq!(lines(&ran), ["again"]);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_current_schema_stays_as_the_user_has_set_it() {
    in_schema(async |session, name| {
        let current = "select sys_context('userenv', 'current_schema') from dual";
        assert_eq!(value(session, current).await, name);
        run(session, "alter session set current_schema = system").await;
        assert_eq!(value(session, current).await, "SYSTEM");
        run(
            session,
            "select systimestamp at time zone 'Europe/Berlin' from dual",
        )
        .await;
        assert_eq!(value(session, current).await, "SYSTEM");
        // The change stays when the statement fails, and the server tells it only later.
        let sql = format!(
            "begin execute immediate 'alter session set current_schema = {name}'; raise \
             no_data_found; end;"
        );
        fail(session, &sql).await;
        assert_eq!(value(session, current).await, name);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn rows_arrive_while_the_statement_still_runs() {
    in_schema(async |session, _| {
        // Each row takes a while, and the first ones must not wait for the last.
        run(session, "create function slow (x number) return number is begin dbms_session.sleep(0.02); return x; end;").await;
        let (sender, mut receiver) = mpsc::channel(4);
        let sql = "select slow(level) from dual connect by level <= 300";
        let started = Instant::now();
        let watch = async {
            let mut first = None;
            while let Some(output) = receiver.recv().await {
                if let Output::Rows(_) = output {
                    first.get_or_insert(started.elapsed());
                }
            }
            first.unwrap()
        };
        let (result, first) = tokio::join!(session.run(sql, Limits::default(), sender), watch);
        result.unwrap();
        // Not a part of the whole time: a busy server can take a while to begin. From the first
        // portion of 100 rows to the end, it takes 4 seconds.
        let total = started.elapsed();
        assert!(total - first > Duration::from_secs(2), "{first:?} of {total:?}");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_small_part_of_a_million_rows_is_there_at_once() {
    let proxy = Proxy::start().await;
    let mut session = connect(&proxy.profile(), Purpose::User).await;
    let sql = "select level a, rpad('x', 100, 'x') b from dual connect by level <= 1000000";
    let before = proxy.received.load(Ordering::SeqCst);
    let (result, ran) = run_with(&mut *session, sql, read(50)).await;
    assert!(result.unwrap().truncated);
    assert_eq!(ran.rows.len(), 50);
    // Of 100 MB.
    let received = proxy.received.load(Ordering::SeqCst) - before;
    assert!(received < 100_000, "{received} bytes");
    assert_eq!(value(&mut *session, "select 1 from dual").await, "1");
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn exactly_as_many_rows_as_the_limit_are_not_truncated() {
    let mut session = admin().await;
    for (rows, limit, truncated) in [
        (100, 100, false),
        (101, 100, true),
        (0, 1, false),
        (7, 0, true),
    ] {
        let sql = format!("select level from dual where {rows} > 0 connect by level <= {rows}");
        // The driver waits only for a moment for one more row than wanted, so a busy server can make
        // it call a complete result a cut one. Not every time, and never the other way round.
        let mut tries = 0;
        loop {
            let (result, ran) = run_with(&mut *session, &sql, read(limit)).await;
            assert_eq!(ran.rows.len(), rows.min(limit));
            tries += 1;
            if result.unwrap().truncated == truncated {
                break;
            }
            assert!(!truncated && tries < 20, "{rows} of {limit}");
        }
    }
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn at_the_limit_a_write_finishes() {
    in_schema(async |session, _| {
        run(session, "create table t (a number)").await;
        run(
            session,
            "create function f (x number) return number is pragma autonomous_transaction; begin \
             insert into t values (x); commit; return x; end;",
        )
        .await;
        let sql = "select f(level) from dual connect by level <= 700";
        let limits = Limits {
            rows: 10,
            ..Limits::default()
        };
        let (result, ran) = run_with(session, sql, limits).await;
        assert!(result.unwrap().truncated);
        assert_eq!(ran.rows.len(), 10);
        assert_eq!(value(session, "select count(*) from t").await, "700");
        // Without the promise that it reads, nobody who stops listening ends it either.
        let (sender, mut receiver) = mpsc::channel(1);
        let listen = async {
            receiver.recv().await;
            drop(receiver);
        };
        let (result, ()) = tokio::join!(session.run(sql, Limits::default(), sender), listen);
        assert!(result.unwrap().truncated);
        assert_eq!(value(session, "select count(*) from t").await, "1400");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn reading_up_to_the_limit_does_not_undo_the_transaction_around_it() {
    in_schema(async |session, _| {
        run(session, "create table t (a number)").await;
        run(session, "set transaction read write").await;
        run(session, "insert into t values (1)").await;
        let many = "select level from dual connect by level <= 100000";
        assert!(run_with(session, many, read(10)).await.0.unwrap().truncated);
        // Nobody listens any more.
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        assert!(session.run(LONG, read(10), sender).await.unwrap().truncated);
        assert_eq!(session.transaction(), TransactionState::Open);
        run(session, "commit").await;
        assert_eq!(value(session, "select count(*) from t").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_cancelled_statement_ends_on_the_server_too() {
    with_user(DEVELOPER, "", async |admin, login| {
        run(admin, &format!("grant select any dictionary to {}", login.user)).await;
        let mut session = connect(&as_user(login.clone()), Purpose::User).await;
        let canceler = session.canceler();
        for sql in [
            LONG,
            "begin loop null; end loop; end;",
            // Catches the error, but not this one.
            "begin loop begin loop null; end loop; exception when others then null; end; end loop; end;",
        ] {
            let cancel = async {
                until_running(admin, &login.user, true).await;
                canceler.cancel().await.unwrap();
                Instant::now()
            };
            let (error, cancelled) = tokio::join!(fail(&mut *session, sql), cancel);
            assert_eq!(error.kind, ErrorKind::Cancelled, "{sql}");
            assert!(cancelled.elapsed() < SOON, "{sql}");
            until_running(admin, &login.user, false).await;
            assert!(!session.is_lost());
            assert_eq!(value(&mut *session, "select 1 from dual").await, "1");
        }
        session.close().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn cancelling_at_any_moment_hits_only_the_statement_that_runs() {
    let mut session = admin().await;
    let canceler = session.canceler();
    // Too early and too late, nothing happens.
    canceler.cancel().await.unwrap();
    assert_eq!(value(&mut *session, "select 1 from dual").await, "1");
    canceler.cancel().await.unwrap();
    let sql = "select level, rpad('x', 50, 'x') from dual connect by level <= 3000";
    let mut cancelled = 0;
    for step in 0..60 {
        let cancel = async {
            sleep(Duration::from_micros(step * 200)).await;
            canceler.cancel().await.unwrap();
        };
        let ((result, ran), ()) =
            tokio::join!(run_with(&mut *session, sql, Limits::default()), cancel);
        match result {
            Ok(_) => assert_eq!(ran.rows.len(), 3000),
            Err(error) => {
                assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
                cancelled += 1;
            }
        }
        let number = format!("select {step} from dual");
        assert_eq!(value(&mut *session, &number).await, step.to_string());
    }
    assert!(cancelled > 0);
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_that_takes_too_long_is_ended_by_the_driver() {
    let mut session = admin().await;
    let limits = Limits {
        time: Some(Duration::from_millis(500)),
        ..Limits::default()
    };
    let started = Instant::now();
    let (result, _) = run_with(&mut *session, LONG, limits).await;
    let error = result.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(error.message.contains("0.5 seconds"), "{error}");
    assert!(started.elapsed() < SOON);
    assert_eq!(value(&mut *session, "select 1 from dual").await, "1");
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_connection_that_ends_during_a_statement_is_lost_and_the_outcome_unknown() {
    let proxy = Proxy::start().await;
    let mut session = connect(&proxy.profile(), Purpose::User).await;
    let cut = async {
        sleep(Duration::from_millis(500)).await;
        proxy.cut();
    };
    let (error, ()) = tokio::join!(fail(&mut *session, LONG), cut);
    assert_eq!(error.kind, ErrorKind::Lost);
    assert!(error.message.contains("is unknown"), "{error}");
    assert!(session.is_lost());
    assert_eq!(session.transaction(), TransactionState::Idle);
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_dropped_session_does_not_leave_its_statement_running() {
    with_user("create session", "", async |admin, login| {
        let mut session = connect(&as_user(login.clone()), Purpose::User).await;
        let sql = "begin loop null; end loop; end;";
        let (sender, _receiver) = mpsc::channel(1);
        tokio::select! {
            result = session.run(sql, Limits::default(), sender) => panic!("{result:?}"),
            () = until_running(admin, &login.user, true) => {}
        }
        drop(session);
        until_running(admin, &login.user, false).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn long_values_are_cut_without_loading_them() {
    with_user(DEVELOPER, "", async |_, login| {
        let proxy = Proxy::start().await;
        let profile = Profile {
            port: Some(proxy.port),
            ..as_user(login)
        };
        let mut session = connect(&profile, Purpose::User).await;
        let session = &mut *session;
        run(
            session,
            "create table t (id number, c clob, b blob, n nclob, l long)",
        )
        .await;
        run(
            session,
            "declare c clob; b blob; begin \
             dbms_lob.createtemporary(c, true); dbms_lob.createtemporary(b, true); \
             for i in 1 .. 300 loop dbms_lob.writeappend(c, 16000, rpad('ä', 16000, 'ä')); \
             dbms_lob.writeappend(b, 32000, utl_raw.copies('ab', 32000)); end loop; \
             insert into t values (1, c, b, c, 'long text'); \
             insert into t values (2, 'x', hextoraw('00ff'), n'é', null); \
             insert into t values (3, empty_clob(), empty_blob(), null, 'l'); end;",
        )
        .await;
        let limits = Limits {
            cell: 5,
            ..Limits::default()
        };
        let before = proxy.received.load(Ordering::SeqCst);
        let (_, ran) = run_with(session, "select * from t order by id", limits).await;
        // Of 24 MB.
        let received = proxy.received.load(Ordering::SeqCst) - before;
        assert!(received < 100_000, "{received} bytes");
        let cut = |start: &str, length| Cell::Cut {
            start: start.to_owned(),
            length,
        };
        let text = |text: &str| Cell::Text(text.to_owned());
        assert_eq!(
            ran.rows[0],
            [
                text("1"),
                cut("äääää", 4_800_000),
                cut("ABABA", 19_200_000),
                cut("äääää", 4_800_000),
                cut("long ", 9)
            ]
        );
        assert_eq!(
            ran.rows[1],
            [text("2"), text("x"), text("00FF"), text("é"), Cell::Null]
        );
        // Unlike an empty text, an empty large value isn't null.
        assert_eq!(
            ran.rows[2],
            [text("3"), text(""), text(""), Cell::Null, text("l")]
        );
        // All of it, if somebody wants that.
        let limits = Limits {
            cell: 20_000_000,
            ..Limits::default()
        };
        let (_, ran) = run_with(session, "select c from t where id = 1", limits).await;
        assert_eq!(ran.rows[0][0].as_str().unwrap().chars().count(), 4_800_000);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn large_values_that_were_shown_take_no_room_in_the_server() {
    let mut session = admin().await;
    for _ in 0..3 {
        run(
            &mut *session,
            "select to_clob(rpad('x', 100, 'x')), json('[1]') from dual connect by level <= 200",
        )
        .await;
    }
    let sql = "select nvl(sum(cache_lobs + nocache_lobs + abstract_lobs), 0) from v$temporary_lobs \
               where sid = sys_context('userenv', 'sid')";
    assert_eq!(value(&mut *session, sql).await, "0");
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn columns_have_types_and_kinds() {
    let mut session = admin().await;
    let (_, ran) = run(
        &mut *session,
        "select cast(1 as number(5,2)) a, cast('x' as varchar2(7 char)) b, sysdate c, \
         json('1') d, true e, hextoraw('00') f, systimestamp g, rowid h from dual",
    )
    .await;
    let columns = ran.columns.unwrap();
    let shown: Vec<_> = columns
        .iter()
        .map(|column| (column.name.as_str(), column.type_name.as_str(), column.kind))
        .collect();
    assert_eq!(
        shown,
        [
            ("A", "NUMBER(5,2)", ValueKind::Number),
            ("B", "VARCHAR2(7)", ValueKind::Text),
            ("C", "DATE", ValueKind::Time),
            ("D", "JSON", ValueKind::Json),
            ("E", "BOOLEAN", ValueKind::Boolean),
            ("F", "RAW(1)", ValueKind::Binary),
            ("G", "TIMESTAMP WITH TIME ZONE", ValueKind::Time),
            ("H", "ROWID", ValueKind::Other),
        ]
    );
    session.close().await;
}

/// PL/SQL can fail with the number of any error, and the driver must not believe what it says
/// about the session.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn code_that_raises_an_error_of_the_server_does_not_mislead_the_driver() {
    in_schema(async |session, _| {
        run(session, "create table t (a number)").await;
        // The server itself ends the session when code raises 28, 2396, 3113 or 3135.
        for number in [1012, 1013, 1456, 28193] {
            let sql = format!(
                "declare e exception; pragma exception_init(e, -{number}); begin raise e; end;"
            );
            let error = fail(session, &sql).await;
            assert_eq!(error.kind, ErrorKind::Statement, "{number}: {error:?}");
            assert_eq!(error.code, Some(format!("ORA-{number:05}")));
            assert!(!session.is_lost());
            assert_eq!(value(session, "select 1 from dual").await, "1");
        }
        let sql = "begin raise_application_error(-20001, 'the connection is lost'); end;";
        assert_eq!(fail(session, sql).await.kind, ErrorKind::Statement);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_block_that_returns_rows_fails_and_the_session_goes_on() {
    in_schema(async |session, _| {
        let sql = "declare c sys_refcursor; begin open c for select 1 a from dual; \
                   dbms_sql.return_result(c); end;";
        let error = fail(session, sql).await;
        assert_eq!(error.kind, ErrorKind::Statement, "{error:?}");
        assert_eq!(value(session, "select 1 from dual").await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_session_whose_schema_is_gone_goes_on() {
    in_schema(async |session, schema| {
        with_user("", "", async |_, gone| {
            let sql = format!("alter session set current_schema = {}", gone.user);
            run(session, &sql).await;
        })
        .await;
        // Not in another schema than the user expects, so this one fails.
        let (result, ran) = run_with(session, "create table t (a number)", Limits::default()).await;
        assert_eq!(result.unwrap_err().kind, ErrorKind::Statement);
        let said = format!("{:?}", ran.notices);
        assert!(said.contains("doesn't exist any more"), "{said}");
        let current = "select sys_context('userenv', 'current_schema') from dual";
        assert_eq!(value(session, current).await, schema);
        session.catalog().await.unwrap();
        assert_eq!(value(session, current).await, schema);
    })
    .await;
}

/// The last row that is wanted is there long before the server knows whether there is another.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn at_the_limit_nobody_waits_for_a_slow_row_that_is_not_wanted() {
    in_schema(async |session, _| {
        let slow = "create function slow(n number) return number is
            till number := dbms_utility.get_time + 30000;
        begin
            while n > 10 and dbms_utility.get_time < till loop null; end loop;
            return n;
        end;";
        run(session, slow).await;
        for (limit, sql) in [
            (10, "select slow(level) from dual connect by level <= 20"),
            (
                110,
                "select slow(level - 100) from dual connect by level <= 200",
            ),
        ] {
            let started = Instant::now();
            let (result, ran) = run_with(session, sql, read(limit)).await;
            assert!(result.unwrap().truncated);
            assert_eq!(ran.rows.len(), limit);
            assert!(started.elapsed() < SOON, "{sql}");
            assert_eq!(value(session, "select 1 from dual").await, "1");
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_cancelled_block_says_that_its_commits_stay() {
    with_user(DEVELOPER, "", async |admin, login| {
        let mut session = connect(&as_user(login.clone()), Purpose::User).await;
        run(&mut *session, "create table t (a number)").await;
        let sql = "begin insert into t values (1); commit; insert into t values (2); \
                   loop null; end loop; end;";
        let canceler = session.canceler();
        let saved = format!("select count(*) from {}.t", login.user);
        let cancel = async {
            let started = Instant::now();
            while value(admin, &saved).await == "0" {
                assert!(started.elapsed() < SOON);
                sleep(Duration::from_millis(50)).await;
            }
            canceler.cancel().await.unwrap();
        };
        let (error, ()) = tokio::join!(fail(&mut *session, sql), cancel);
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert!(error.hint.unwrap().contains("had committed"));
        assert_eq!(value(&mut *session, "select sum(a) from t").await, "1");
        session.close().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn long_values_come_whole_and_a_few_rows_at_a_time() {
    in_schema(async |session, _| {
        run(
            session,
            "create table t (a number, b clob, c timestamp with time zone)",
        )
        .await;
        let fill = "declare piece varchar2(32767) := rpad('x', 32767, 'x'); whole clob; begin
            dbms_lob.createtemporary(whole, true);
            for i in 1 .. 40 loop dbms_lob.append(whole, piece); end loop;
            for i in 1 .. 30 loop
              insert into t values (i, whole, timestamp '2020-01-01 00:00:00 Europe/Berlin');
            end loop; end;";
        run(session, fill).await;
        let limits = Limits {
            cell: usize::MAX,
            ..Limits::default()
        };
        let (result, ran) = run_with(session, "select a, b, c from t order by a", limits).await;
        result.unwrap();
        assert_eq!(ran.rows.len(), 30);
        for (row, number) in ran.rows.iter().zip(1..) {
            assert_eq!(row[0].as_str(), Some(number.to_string().as_str()));
            assert_eq!(row[1].as_str().unwrap().len(), 40 * 32767);
        }
    })
    .await;
}

/// As when the engine is killed.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_ends_when_its_connection_breaks() {
    with_user("create session", "", async |admin, login| {
        let proxy = Proxy::start().await;
        let profile = Profile {
            port: Some(proxy.port),
            ..as_user(login.clone())
        };
        let mut session = connect(&profile, Purpose::User).await;
        let cut = async {
            until_running(admin, &login.user, true).await;
            proxy.cut();
            until_running(admin, &login.user, false).await;
        };
        let (error, ()) = tokio::join!(fail(&mut *session, LONG), cut);
        assert_eq!(error.kind, ErrorKind::Lost);
    })
    .await;
}

/// Each of these needs more questions of the driver after the first answer.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_late_request_to_cancel_changes_neither_the_schema_nor_the_next_statement() {
    with_user(DEVELOPER, "", async |admin, login| {
        let rights = format!("grant select any dictionary to {}", login.user);
        run(admin, &rights).await;
        let proxy = Proxy::with_delay(Duration::from_millis(10)).await;
        let profile = Profile {
            port: Some(proxy.port),
            ..as_user(login.clone())
        };
        let mut session = connect(&profile, Purpose::User).await;
        run(
            &mut *session,
            "create type pair as object (a number, b date)",
        )
        .await;
        run(&mut *session, "create table t (a number)").await;
        let long = "create function longer return clob is c clob; begin
            dbms_lob.createtemporary(c, false);
            for i in 1 .. 5 loop dbms_lob.append(c, rpad('x', 32767, 'x')); end loop;
            return c; end;";
        run(&mut *session, long).await;
        let schema = login.user.to_uppercase();
        let work = [
            "select cursor(select 1 a from dual) from dual",
            "select pair(1, sysdate) from dual",
            "select longer from dual",
            "select timestamp '2020-01-01 00:00:00 Europe/Berlin' from dual",
            "insert into t values (1)",
        ]
        .map(async |sql| {
            let mut session = connect(&profile, Purpose::User).await;
            let canceler = session.canceler();
            let mut done = 0;
            for step in 0..30 {
                let cancel = async {
                    sleep(Duration::from_millis(step * 5)).await;
                    canceler.cancel().await.unwrap();
                };
                let limits = Limits::default();
                let ((result, ran), ()) =
                    tokio::join!(run_with(&mut *session, sql, limits), cancel);
                // Such as one that says that something else was cancelled.
                assert_eq!(ran.notices, [], "{sql}, after {step}");
                match result {
                    Ok(_) => done += 1,
                    Err(error) => assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}"),
                }
                let current = "select sys_context('userenv', 'current_schema') from dual";
                let now = value(&mut *session, current).await;
                assert_eq!(now, schema, "{sql}, after {step}");
            }
            if sql.starts_with("insert") {
                let saved = value(&mut *session, "select count(*) from t").await;
                assert_eq!(saved, done.to_string());
            }
            let open = "select value from v$mystat join v$statname using (statistic#) \
                        where name = 'opened cursors current'";
            let open: u32 = value(&mut *session, open).await.parse().unwrap();
            assert!(open < 20, "{open}");
            session.close().await;
        });
        futures_util::future::join_all(work).await;
        session.close().await;
    })
    .await;
}

/// Neither `create private temporary table` nor its opposite commit, unlike others of the kind.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn only_what_ends_the_transaction_in_the_server_ends_it_here() {
    in_schema(async |session, _| {
        run(session, "create table t (a number)").await;
        for (sql, ends) in [
            ("create private temporary table ora$ptt_a (a number)", false),
            ("drop table ora$ptt_a", false),
            ("create tabel u (a number)", false),
            ("insert into t values ('x')", false),
            ("begin null; end;", false),
            ("alter session set nls_language = 'AMERICAN'", false),
            ("select * from t for update", false),
            // Commits first, and then fails.
            ("create table t (a number)", true),
            ("create table u (a number)", true),
            ("begin commit; end;", true),
            ("begin execute immediate 'drop table u'; end;", true),
            ("comment on table t is 'x'", true),
            ("commit write nowait", true),
        ] {
            run(session, "set transaction read write").await;
            // The table has to be there to be dropped.
            if sql.starts_with("drop table ora$") {
                run(
                    session,
                    "create private temporary table ora$ptt_a (a number)",
                )
                .await;
            }
            run(session, "insert into t values (1)").await;
            let _ = run_with(session, sql, Limits::default()).await;
            let expected = if ends {
                TransactionState::Idle
            } else {
                TransactionState::Open
            };
            assert_eq!(session.transaction(), expected, "{sql}");
            run(session, "rollback").await;
            let kept = value(session, "select count(*) from t").await;
            assert_eq!(kept, if ends { "1" } else { "0" }, "{sql}");
            // Without a transaction, a statement is saved again.
            run(session, "insert into t values (2)").await;
            assert_eq!(session.transaction(), TransactionState::Idle);
            run(session, "rollback").await;
            let kept = value(session, "select count(*) from t where a = 2").await;
            assert_eq!(kept, "1", "{sql}");
            run(session, "delete from t").await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_commit_that_fails_ends_the_transaction() {
    in_schema(async |session, _| {
        let table = "create table t (a number constraint c unique deferrable initially deferred)";
        run(session, table).await;
        for commit in ["commit", "commit write wait"] {
            run(session, "set transaction read write").await;
            run(session, "insert into t values (1)").await;
            run(session, "insert into t values (1)").await;
            let error = fail(session, commit).await;
            assert_eq!(error.code.as_deref(), Some("ORA-02091"), "{commit}");
            assert_eq!(session.transaction(), TransactionState::Idle, "{commit}");
            run(session, "insert into t values (2)").await;
            run(session, "rollback").await;
            assert_eq!(value(session, "select count(*) from t").await, "1");
            run(session, "delete from t").await;
        }
        // The commit of a single statement can fail in the same way.
        let twice = "insert into t select 1 from dual connect by level < 3";
        assert_eq!(
            fail(session, twice).await.code.as_deref(),
            Some("ORA-02091")
        );
        assert_eq!(session.transaction(), TransactionState::Idle);
    })
    .await;
}

/// With urgent bytes (`scripts/test-oracle.sh`), a request to cancel can also arrive between the
/// commit and the answer to it.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn what_is_cancelled_was_not_saved_and_everything_else_was() {
    with_user(DEVELOPER, "", async |_, login| {
        let profile = as_user(login);
        let mut session = connect(&profile, Purpose::User).await;
        run(&mut *session, "create table t (a number)").await;
        for sql in [
            "insert into t values (1)",
            "insert into t select 1 from dual connect by level <= 3000",
            "begin insert into t values (1); end;",
        ] {
            run(&mut *session, "truncate table t").await;
            run(&mut *session, sql).await;
            let rows: usize = value(&mut *session, "select count(*) from t")
                .await
                .parse()
                .unwrap();
            run(&mut *session, "truncate table t").await;
            let mut done = 0;
            for step in 0..300 {
                if step % CANCELS == 0 {
                    session.close().await;
                    session = connect(&profile, Purpose::User).await;
                }
                let canceler = session.canceler();
                let cancel = async {
                    // Without a timer, which would only wake up once in a millisecond.
                    let started = std::time::Instant::now();
                    while started.elapsed() < Duration::from_micros(u64::from(step) * 10) {
                        tokio::task::yield_now().await;
                    }
                    canceler.cancel().await.unwrap();
                };
                let limits = Limits::default();
                let ((result, _), ()) = tokio::join!(run_with(&mut *session, sql, limits), cancel);
                match result {
                    Ok(_) => done += 1,
                    Err(error) => assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}"),
                }
            }
            let saved: usize = value(&mut *session, "select count(*) from t")
                .await
                .parse()
                .unwrap();
            assert_eq!(saved, done * rows, "{sql}");
        }
        session.close().await;
    })
    .await;
}
