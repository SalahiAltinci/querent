//! What somebody between the driver and the server can do. Runs only in a virtual machine:
//! `scripts/vm.sh run 'scripts/test-db.sh up mysql && QUERENT_STRESS=1 cargo test -p querent-mysql
//! --test hostile -- --include-ignored'`

#![allow(clippy::unwrap_used, reason = "a test")]

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use common::*;
use querent_core::{Cell, Limits, Profile, Purpose, Session, TransactionState};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Instant, sleep, timeout},
};

/// Passes connections on to the server. What clients send on every connection after the first
/// can be delayed.
struct Proxy {
    port: u16,
    /// Milliseconds before a command after the sign-in is passed on.
    delay: Arc<AtomicU64>,
}

impl Proxy {
    async fn start() -> Self {
        // Once over TLS, so that the server remembers the password, which the driver would not
        // send through here.
        admin().await.close().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Self {
            port: listener.local_addr().unwrap().port(),
            delay: Arc::default(),
        };
        let delay = Arc::clone(&proxy.delay);
        let count = Arc::new(AtomicU32::new(0));
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let delayed = count.fetch_add(1, Ordering::SeqCst) > 0;
                let delay = delayed.then(|| Arc::clone(&delay));
                tokio::spawn(pass(client, delay));
            }
        });
        proxy
    }

    fn profile(&self) -> Profile {
        Profile {
            port: Some(self.port),
            // So that the proxy can tell the commands apart.
            tls: querent_core::TlsMode::Disable,
            ..root()
        }
    }
}

async fn pass(client: TcpStream, delay: Option<Arc<AtomicU64>>) {
    let server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_client).await });
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(length @ 1..) = from_client.read(&mut buffer).await {
        // A command starts a new numbering, and `kill query` is the only one that matters.
        let sent = &buffer[..length];
        if let Some(delay) = &delay
            && sent.windows(10).any(|w| w == b"kill query")
        {
            sleep(Duration::from_millis(delay.load(Ordering::SeqCst))).await;
        }
        if to_server.write_all(&buffer[..length]).await.is_err() {
            break;
        }
    }
}

/// The request to stop a statement is slow, and whoever made it gives up, as the engine does.
/// What runs next in the same transaction must not be stopped by it.
async fn late_kill(delay: u64) -> (Box<dyn Session>, Result<Duration, querent_core::Error>) {
    let proxy = Proxy::start().await;
    let mut session = connect(&proxy.profile(), Purpose::User).await;
    run(&mut *session, "begin").await;
    proxy.delay.store(delay, Ordering::SeqCst);
    let canceler = session.canceler();
    let cancel = async {
        sleep(Duration::from_millis(200)).await;
        let _ = timeout(Duration::from_millis(500), canceler.cancel()).await;
    };
    let (_, ()) = tokio::join!(
        run_with(&mut *session, "do sleep(2)", Limits::default()),
        cancel
    );
    // Long enough for a late `kill` to hit. An interrupted `sleep` ends without an error, so the
    // time tells.
    let started = Instant::now();
    let (result, _) = run_with(&mut *session, "do sleep(12)", Limits::default()).await;
    let took = started.elapsed();
    (session, result.map(|_| took))
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_late_kill_stops_no_later_statement() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    // Longer than the driver waits for a sign-in, shorter than it waits for the answer.
    let (session, result) = late_kill(7_000).await;
    let took = result.unwrap();
    assert!(took >= Duration::from_secs(12), "{took:?}");
    assert!(!session.is_lost());
    assert_eq!(session.transaction(), TransactionState::Open);
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_kill_without_an_answer_costs_the_connection_and_runs_nothing() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    let started = Instant::now();
    let (session, result) = late_kill(60_000).await;
    let error = result.unwrap_err();
    assert_eq!(error.kind, querent_core::ErrorKind::Lost, "{error:?}");
    assert!(session.is_lost());
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
}

/// More than 256 MB, which uses up memory on both sides.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_row_of_300_mb_costs_neither_the_session_nor_its_transaction() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    let mut session = admin().await;
    run(&mut *session, "begin").await;
    let value = "repeat('x', 60000000)";
    let sql = format!("select {value}, {value}, {value}, {value}, {value}, 'after'");
    let (_, ran) = run(&mut *session, &sql).await;
    assert!(matches!(
        &ran.rows[0][4],
        Cell::Cut {
            length: 60_000_000,
            ..
        }
    ));
    assert_eq!(ran.rows[0][5].as_str(), Some("after"));
    // Also when it is past the limit of rows.
    let limits = Limits {
        rows: 0,
        ..Limits::default()
    };
    run_with(&mut *session, &sql, limits).await.0.unwrap();
    assert!(!session.is_lost());
    assert_eq!(session.transaction(), TransactionState::Open);
}

/// Changes a setting of the whole server, so only in a machine of its own.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn other_quotes_in_show_grants_hide_no_right() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    in_database(async |s, database| {
        run(s, "create table g (`a(b` int, x int)").await;
        let grant = "grant select (`a(b`), insert (x) on {db}.g to '{user}'@'%'";
        with_login(database, &[grant], async |login| {
            run(&mut *admin().await, "set global sql_mode = 'ANSI_QUOTES'").await;
            let mut agent = connect(&profile_in(database, &login), Purpose::Agent).await;
            let result = run_with(&mut *agent, "select 1", Limits::default()).await.0;
            run(&mut *admin().await, "set global sql_mode = default").await;
            let error = result.unwrap_err();
            assert!(error.message.contains("INSERT"), "{error:?}");
        })
        .await;
    })
    .await;
}
