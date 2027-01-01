//! The rules for every driver, and how answers become tables.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::time::{Duration, Instant};

use common::{connect, profile, refusal, run, run_with, user, value, with_keys, with_login};
use querent_core::{
    Access, Cell, ErrorKind, Limits, Output, Purpose, Secret, Session, TlsMode, TransactionState,
    ValueKind,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
    time::sleep,
};

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn every_shape_of_answer_becomes_a_table() {
    with_keys(async |s, p| {
        run(s, &format!("set {p}:s \"a b\\n\\x00\"")).await;
        let found = run(s, &format!("get {p}:s")).await;
        assert_eq!(found.texts(), [["\"a b\\n\\x00\""]]);
        assert_eq!(run(s, &format!("get {p}:none")).await.rows, [[Cell::Null]]);
        run(s, &format!("rpush {p}:l a b c")).await;
        let list = run(s, &format!("lrange {p}:l 0 -1")).await;
        assert_eq!(list.texts(), [["a"], ["b"], ["c"]]);
        assert_eq!(list.names(), ["value"]);
        let count = run(s, &format!("llen {p}:l")).await;
        assert_eq!(count.texts(), [["3"]]);
        assert_eq!(count.columns[0].kind, ValueKind::Number);
        run(s, &format!("hset {p}:h a 1 b 2")).await;
        let hash = run(s, &format!("hgetall {p}:h")).await;
        assert_eq!(hash.names(), ["field", "value"]);
        assert_eq!(hash.texts(), [["a", "1"], ["b", "2"]]);
        run(s, &format!("zadd {p}:z 1.5 x 2 y")).await;
        for command in [
            format!("zrange {p}:z 0 -1 withscores"),
            format!("zrangebyscore {p}:z -inf +inf WITHSCORES"),
        ] {
            let set = run(s, &command).await;
            assert_eq!(set.names(), ["member", "score"], "{command}");
            assert_eq!(set.texts(), [["x", "1.5"], ["y", "2"]], "{command}");
        }
        let popped = run(s, &format!("zpopmin {p}:z")).await;
        assert_eq!(popped.texts(), [["x", "1.5"]]);
        let empty = run(s, &format!("lrange {p}:none 0 -1")).await;
        assert!(empty.rows.is_empty() && empty.names() == ["value"]);
        run(s, &format!("sadd {p}:set m")).await;
        let scanned = run(s, &format!("sscan {p}:set 0")).await;
        assert_eq!(scanned.texts(), [["m"]]);
        assert_eq!(scanned.notices[0].message, "the scan is complete");
        let keys = run(s, &format!("scan 0 match {p}:* count 10000")).await;
        assert_eq!(keys.names(), ["key", "type"]);
        let mut found = keys.texts();
        found.sort_unstable();
        let set = format!("{p}:set");
        assert!(found.contains(&vec![set.as_str(), "set"]), "{found:?}");
        assert!(found.iter().all(|row| row.len() == 2), "{found:?}");
        // The answers to all the questions were read.
        assert_eq!(value(s, "ping").await, "PONG");
        let none = run(s, &format!("scan 0 match {p}none* count 10")).await;
        assert!(none.rows.is_empty() && none.names() == ["key", "type"]);
        let fields = run(s, &format!("hscan {p}:h 0")).await;
        assert_eq!(fields.texts(), [["a", "1"], ["b", "2"]]);
        run(s, &format!("xadd {p}:x 1-1 f v")).await;
        let stream = run(s, &format!("xrange {p}:x - +")).await;
        assert_eq!(stream.texts(), [[r#"["1-1", ["f", "v"]]"#]]);
        let info = run(s, "info server").await;
        let version = |r: &Vec<&str>| r[0].starts_with("redis_version:");
        assert!(info.texts().iter().any(version));
        assert_eq!(value(s, "ping").await, "PONG");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn errors_and_texts_that_are_not_one_command() {
    with_keys(async |s, p| {
        run(s, &format!("set {p}:s x")).await;
        let error = refusal(s, &format!("lpush {p}:s y")).await;
        assert_eq!(error.kind, ErrorKind::Statement);
        assert_eq!(error.code.as_deref(), Some("WRONGTYPE"));
        let error = refusal(s, "nosuchcommand").await;
        assert_eq!(error.kind, ErrorKind::Statement);
        let error = refusal(s, &format!("get {p}:s\ndel {p}:s")).await;
        assert_eq!(error.kind, ErrorKind::SeveralStatements);
        assert_eq!(value(s, &format!("# read it\nget {p}:s\n")).await, "x");
        for never in ["subscribe a", "hello 2", "reset", "client reply off"] {
            let error = refusal(s, never).await;
            assert_eq!(error.kind, ErrorKind::Unsupported, "{never}");
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn multi_keeps_the_state_of_the_transaction() {
    with_keys(async |s, p| {
        run(s, "multi").await;
        assert_eq!(s.transaction(), TransactionState::Open);
        assert_eq!(value(s, &format!("set {p}:a 1")).await, "QUEUED");
        assert_eq!(value(s, &format!("hgetall {p}:h")).await, "QUEUED");
        let done = run(s, "exec").await;
        assert_eq!(done.texts(), [["OK"], ["{}"]]);
        assert_eq!(s.transaction(), TransactionState::Idle);
        run(s, "multi").await;
        refusal(s, "set only-one-argument").await;
        assert_eq!(s.transaction(), TransactionState::Failed);
        let error = refusal(s, "exec").await;
        assert_eq!(error.code.as_deref(), Some("EXECABORT"));
        assert_eq!(s.transaction(), TransactionState::Idle);
        run(s, "multi").await;
        run(s, "discard").await;
        assert_eq!(s.transaction(), TransactionState::Idle);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn exec_says_when_it_or_a_command_in_it_did_nothing() {
    with_keys(async |s, p| {
        let mut other = user().await;
        run(s, &format!("set {p}:k 1")).await;
        run(s, &format!("watch {p}:k")).await;
        run(s, "multi").await;
        run(s, &format!("set {p}:k 2")).await;
        run(&mut *other, &format!("set {p}:k other")).await;
        let error = refusal(s, "exec").await;
        assert!(error.message.contains("did nothing"), "{error:?}");
        assert_eq!(s.transaction(), TransactionState::Idle);
        assert_eq!(value(s, &format!("get {p}:k")).await, "other");

        // The last one fails, behind the rows that anybody wants to see.
        run(s, "multi").await;
        run(s, &format!("set {p}:v 1")).await;
        run(s, &format!("get {p}:v")).await;
        run(s, &format!("incr {p}:k")).await;
        let limits = Limits {
            rows: 1,
            ..Limits::default()
        };
        let done = run_with(s, "exec", limits).await.unwrap();
        assert_eq!(done.texts(), [["OK"]]);
        assert_eq!(done.notices.len(), 1, "{:?}", done.notices);
        assert_eq!(done.notices[0].severity, "WARNING");
        assert!(
            done.notices[0]
                .message
                .starts_with("1 command of the transaction failed")
        );
        assert!(done.notices[0].message.contains("not an integer"));
        assert_eq!(value(s, &format!("get {p}:v")).await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_long_answer_is_read_without_keeping_it() {
    with_keys(async |s, p| {
        let values: Vec<String> = (0..1000).map(|n| n.to_string()).collect();
        let push = format!("rpush {p}:big {}", values.join(" "));
        for _ in 0..100 {
            run(s, &push).await;
        }
        let limits = Limits {
            rows: 10,
            may_write: false,
            ..Limits::default()
        };
        let start = Instant::now();
        let found = run_with(s, &format!("lrange {p}:big 0 -1"), limits).await;
        let found = found.unwrap();
        assert_eq!(found.rows.len(), 10);
        assert!(found.summary.truncated);
        assert!(start.elapsed() < Duration::from_secs(20));
        assert_eq!(value(s, "ping").await, "PONG");
        // A long value is cut, and its length is told.
        run(s, &format!("setrange {p}:long 1000000 x")).await;
        run(s, &format!("set {p}:text {}", "ä".repeat(100))).await;
        let limits = Limits {
            cell: 5,
            ..Limits::default()
        };
        let found = run_with(s, &format!("get {p}:text"), limits).await;
        assert_eq!(
            found.unwrap().rows[0][0],
            Cell::Cut {
                start: "äääää".to_owned(),
                length: 100
            }
        );
        let found = run_with(s, &format!("get {p}:long"), limits).await;
        let cell = &found.unwrap().rows[0][0];
        assert!(
            matches!(cell, Cell::Cut { start, .. } if start.len() == 5),
            "{cell:?}"
        );
    })
    .await;
}

async fn cancel_after(session: &mut dyn Session, statement: &str, after: Duration) -> ErrorKind {
    let canceler = session.canceler();
    let stop = tokio::spawn(async move {
        sleep(after).await;
        loop {
            canceler.cancel().await.unwrap();
            sleep(Duration::from_millis(100)).await;
        }
    });
    let error = refusal(session, statement).await;
    stop.abort();
    error.kind
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_cancelled_command_leaves_the_session_usable() {
    with_keys(async |s, p| {
        for after in [Duration::ZERO, Duration::from_millis(200)] {
            let start = Instant::now();
            let kind = cancel_after(s, &format!("blpop {p}:wait 30"), after).await;
            assert_eq!(kind, ErrorKind::Cancelled);
            assert!(start.elapsed() < Duration::from_secs(20));
            assert!(!s.is_lost());
            assert_eq!(value(s, "ping").await, "PONG");
        }
        let limits = Limits {
            time: Some(Duration::from_millis(300)),
            ..Limits::default()
        };
        let waiting = run_with(s, &format!("blpop {p}:wait 30"), limits).await;
        assert_eq!(waiting.unwrap_err().kind, ErrorKind::Timeout);
        assert_eq!(value(s, "ping").await, "PONG");
        // While rows stream, and when nothing runs.
        let values: Vec<String> = (0..1000).map(|n| n.to_string()).collect();
        let push = format!("rpush {p}:l {}", values.join(" "));
        for _ in 0..50 {
            run(s, &push).await;
        }
        let limits = Limits {
            rows: usize::MAX,
            ..Limits::default()
        };
        let (sender, mut receiver) = mpsc::channel(1);
        let canceler = s.canceler();
        let reading = tokio::spawn(async move {
            while receiver.recv().await.is_some() {
                canceler.cancel().await.unwrap();
            }
        });
        let result = s.run(&format!("lrange {p}:l 0 -1"), limits, sender).await;
        assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled);
        reading.await.unwrap();
        s.canceler().cancel().await.unwrap();
        assert_eq!(value(s, "ping").await, "PONG");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn failed_connections_say_what_failed() {
    let mut wrong = profile();
    wrong.password = Some(Secret::new("wrong-password".to_owned()));
    let error = connect(&wrong, Purpose::User).await.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Authentication);
    assert!(!format!("{error:?}").contains("wrong-password"));
    let mut wrong = profile();
    wrong.password = None;
    wrong.user = None;
    let error = connect(&wrong, Purpose::User).await.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Authentication);
    let mut wrong = profile();
    wrong.port = Some(1);
    let error = connect(&wrong, Purpose::User).await.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Unreachable);
    let mut wrong = profile();
    wrong.database = Some("5000".to_owned());
    let error = connect(&wrong, Purpose::User).await.err().unwrap();
    assert_eq!(error.kind, ErrorKind::NoDatabase);
    wrong.database = Some("shop".to_owned());
    let error = connect(&wrong, Purpose::User).await.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Profile);
    assert_eq!(user().await.transaction(), TransactionState::Idle);
}

/// Only commands that would harm nobody if they ran after all.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_only_connection_of_the_user_writes_nothing() {
    with_keys(async |s, p| {
        run(s, &format!("set {p}:a 1")).await;
        let mut read_only = profile();
        read_only.access = Access::ReadOnly;
        let mut reader = connect(&read_only, Purpose::User).await.unwrap();
        assert_eq!(value(&mut *reader, &format!("get {p}:a")).await, "1");
        run(&mut *reader, "info server").await;
        run(&mut *reader, "select 11").await;
        run(&mut *reader, "multi").await;
        run(&mut *reader, "discard").await;
        for write in [format!("set {p}:a 2"), format!("del {p}:a")] {
            let error = refusal(&mut *reader, &write).await;
            assert_eq!(error.kind, ErrorKind::ReadOnly, "{write}");
        }
        assert_eq!(value(s, &format!("get {p}:a")).await, "1");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_user_without_a_password_is_not_replaced_by_the_default_user() {
    // `nopass` makes a user that needs none.
    with_login("nopass +select +acl|whoami", async |_, login| {
        let mut profile = profile();
        profile.user = Some(login.user.clone());
        profile.password = None;
        let mut session = connect(&profile, Purpose::User).await.unwrap();
        assert_eq!(value(&mut *session, "acl whoami").await, login.user);
    })
    .await;
    with_login("+select +acl|whoami", async |_, login| {
        let mut profile = profile();
        profile.user = Some(login.user);
        profile.password = None;
        let refused = connect(&profile, Purpose::User).await.err().unwrap();
        assert_eq!(refused.kind, ErrorKind::Authentication, "{refused:?}");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_cancel_keeps_what_a_command_has_already_removed() {
    with_keys(async |s, p| {
        let values: Vec<String> = (0..3000).map(|n| n.to_string()).collect();
        run(s, &format!("rpush {p}:l {}", values.join(" "))).await;
        let (sender, mut receiver) = mpsc::channel(1);
        let limits = Limits {
            rows: 10_000,
            ..Limits::default()
        };
        let cancel = s.canceler();
        let statement = format!("lpop {p}:l 3000");
        let running = s.run(&statement, limits, sender);
        let receiving = async {
            // Nothing is taken until the cancel has arrived, so the answer is still coming.
            sleep(Duration::from_millis(200)).await;
            cancel.cancel().await.unwrap();
            let (mut rows, mut notices) = (0, Vec::new());
            while let Some(output) = receiver.recv().await {
                match output {
                    Output::Rows(found) => rows += found.len(),
                    Output::Notice(notice) => notices.push(notice.message),
                    Output::Columns(_) => {}
                }
            }
            (rows, notices)
        };
        let (summary, (rows, notices)) = tokio::join!(running, receiving);
        assert!(!summary.unwrap().truncated);
        assert_eq!(rows, 3000);
        assert!(notices[0].contains("had run"), "{notices:?}");
        assert_eq!(value(s, &format!("exists {p}:l")).await, "0");
    })
    .await;
}

/// Wherever the cancel lands, the answer says what happened, and the next command works.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_cancel_around_the_end_of_a_command_says_what_happened() {
    with_keys(async |s, p| {
        let values: Vec<String> = (0..500).map(|n| n.to_string()).collect();
        let fill = format!("rpush {p}:l {}", values.join(" "));
        for round in 0..150_u64 {
            run(s, &format!("unlink {p}:l")).await;
            run(s, &fill).await;
            let cancel = s.canceler();
            let statement = format!("lpop {p}:l 500");
            let (result, ()) = tokio::join!(run_with(s, &statement, Limits::default()), async {
                sleep(Duration::from_micros(round % 50 * 60)).await;
                cancel.cancel().await.unwrap();
            });
            let left = value(s, &format!("llen {p}:l")).await;
            match result {
                Ok(outcome) => assert_eq!((outcome.rows.len(), left.as_str()), (500, "0")),
                Err(error) => {
                    assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
                    let unknown = error.message.contains("unknown");
                    assert!(unknown || left == "500", "{left} left after: {error:?}");
                }
            }
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_state_of_multi_is_the_one_that_the_server_has() {
    use TransactionState::{Failed, Idle, Open};
    with_keys(async |s, p| {
        // What is refused, by the server or by the driver, and whether `exec` then runs.
        for (refused, state) in [
            ("monitor", Open),
            ("multi", Open),
            ("watch x", Open),
            ("discard foo", Failed),
            ("multi foo", Failed),
            ("nosuchcommand", Failed),
        ] {
            run(s, &format!("unlink {p}:k")).await;
            run(s, "multi").await;
            run(s, &format!("set {p}:k 1")).await;
            refusal(s, refused).await;
            assert_eq!(s.transaction(), state, "after {refused}");
            let executed = run_with(s, "exec", Limits::default()).await;
            assert_eq!(executed.is_ok(), state == Open, "after {refused}");
            assert_eq!(s.transaction(), Idle);
            let left = value(s, &format!("exists {p}:k")).await;
            assert_eq!(left == "1", state == Open, "after {refused}");
        }
        run(s, "multi").await;
        refusal(s, "exec foo").await;
        assert_eq!(s.transaction(), Idle);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_catalog_is_of_the_database_that_the_session_is_in() {
    with_keys(async |_, p| {
        let mut session = user().await;
        // Only reads from here on, so another database is left as it is.
        run(&mut *session, "select 12").await;
        let catalog = session.catalog().await.unwrap();
        assert_eq!(catalog.default_schemas, ["db12"], "{p}");
    })
    .await;
}

/// A server that answers whatever it is asked with one line.
async fn refusing_server(answer: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut asked = [0; 1024];
                while client.read(&mut asked).await.is_ok_and(|length| length > 0) {
                    if client.write_all(answer.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

#[tokio::test]
async fn why_the_server_refuses_everybody_is_said_with_and_without_the_probe() {
    for answer in [
        "-DENIED Redis is running in protected mode because no password is set.\r\n",
        "-ERR max number of clients reached\r\n",
    ] {
        let port = refusing_server(answer).await;
        for tls in [TlsMode::Disable, TlsMode::Prefer] {
            let mut profile = profile();
            profile.port = Some(port);
            profile.tls = tls;
            let error = connect(&profile, Purpose::User).await.err().unwrap();
            assert_eq!(error.kind, ErrorKind::Unreachable, "{tls:?} {error:?}");
            let said = answer[1..].trim_end();
            assert!(error.message.contains(said), "{tls:?} {error:?}");
        }
    }
}
