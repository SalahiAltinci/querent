//! Whatever a server sends, a session ends with an error and the engine goes on. A long result
//! doesn't fill the memory, and a statement that only waits can be cancelled. Runs only in a
//! virtual machine, because a missing limit would use up the memory:
//! `scripts/vm.sh run 'QUERENT_STRESS=1 cargo test -p querent-oracle --test anything'`. It needs a
//! test database in there, and `ulimit -v` shows a limit that is missing.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use common::{connect, in_schema, port, profile, run, run_with, value};
use querent_core::{Driver, ErrorKind, Limits, Output, Profile, Purpose, TlsMode};
use querent_oracle::OracleDriver;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::{sleep, timeout},
};

/// Numbers that look random, and are the same again for the same seed.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut number = self.0;
        number = (number ^ (number >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        number = (number ^ (number >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        number ^ (number >> 31)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}

/// Passes everything on, but changes some bytes that the server sends between `from` and `to`.
async fn mangle(client: TcpStream, mut numbers: Numbers, from: u64, to: u64) {
    let Ok(server) = TcpStream::connect(("127.0.0.1", port())).await else {
        return;
    };
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let forth = async move {
        let _ = copy(&mut from_client, &mut to_server).await;
    };
    let mut places: Vec<u64> = (0..=numbers.below(4))
        .map(|_| from + numbers.below(to - from))
        .collect();
    places.sort_unstable();
    let back = async move {
        let mut at = 0;
        let mut buffer = vec![0; 16 * 1024];
        while let Ok(count @ 1..) = from_server.read(&mut buffer).await {
            let mut bytes = buffer[..count].to_vec();
            let end = at + count as u64;
            for place in places.iter().filter(|&&place| (at..end).contains(&place)) {
                let index = usize::try_from(place - at).unwrap().min(bytes.len() - 1);
                match numbers.below(8) {
                    0 => bytes[index] = 0,
                    1 => bytes[index] = 0xff,
                    2 => bytes[index] = 0xfe,
                    3 => bytes[index] ^= 1 << numbers.below(8),
                    4 => bytes[index] = bytes[index].wrapping_add(1),
                    5 if bytes.len() > 1 => drop(bytes.remove(index)),
                    6 => bytes.insert(index, numbers.next() as u8),
                    _ => bytes[index] = numbers.next() as u8,
                }
            }
            at = end;
            if to_client.write_all(&bytes).await.is_err() {
                return;
            }
        }
    };
    tokio::select! { () = forth => {}, () = back => {} }
}

const STATEMENTS: [&str; 6] = [
    "select 1.5 a, date '2020-01-01' b, systimestamp c, interval '1' day d, hextoraw('ff') e, \
     to_clob('long') f, rowid g, 1.5f h, json('{\"a\": 1}') i, true j, \
     cursor(select level x from dual connect by level < 4) k, \
     xmltype('<a/>') l, sys.odcinumberlist(1, 2, 3) m, null n from dual",
    "select level, rpad('x', 40, 'x') from dual connect by level < 300",
    "begin dbms_output.put_line('a'); end;",
    "select nope from dual",
    "begin nope; end;",
    "begin raise_application_error(-20001, 'x'); end;",
];

async fn use_everything(profile: &Profile, connected: &AtomicU64) {
    let Ok(mut session) = OracleDriver.connect(profile, Purpose::User).await else {
        return;
    };
    connected.fetch_add(1, Ordering::Relaxed);
    for sql in STATEMENTS {
        let _ = run_with(&mut *session, sql, Limits::default()).await;
        if session.is_lost() {
            return;
        }
    }
    session.close().await;
}

/// `QUERENT_SEED=<number>` begins with another one, `QUERENT_STRESS=<seconds>` says for how long.
#[test]
fn stress_a_server_that_answers_nonsense_only_causes_errors() {
    let Some(seconds) = std::env::var("QUERENT_STRESS").ok() else {
        return;
    };
    let seconds = seconds.parse().unwrap_or(60).max(10);
    let first: u64 = std::env::var("QUERENT_SEED").map_or(1, |seed| seed.parse().unwrap());
    let next = Arc::new(AtomicU64::new(first));
    let connected = Arc::new(AtomicU64::new(0));
    let stuck = Arc::new(AtomicU64::new(0));
    let slowest = Arc::new(AtomicU64::new(0));
    let end = Instant::now() + Duration::from_secs(seconds);
    let workers: Vec<_> = (0..6)
        .map(|_| {
            let (next, connected) = (Arc::clone(&next), Arc::clone(&connected));
            let (stuck, slowest) = (Arc::clone(&stuck), Arc::clone(&slowest));
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                while Instant::now() < end {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    let begin = Instant::now();
                    let round = std::panic::AssertUnwindSafe(|| {
                        runtime.block_on(async {
                            let mut numbers = Numbers(seed);
                            // Half of them hit the way in, the others what comes later.
                            let (from, to) = match numbers.below(4) {
                                0 => (0, 400),
                                1 => (0, 5_000),
                                _ => (4_000, 40_000),
                            };
                            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                            let profile = Profile {
                                port: Some(listener.local_addr().unwrap().port()),
                                tls: TlsMode::Disable,
                                ..profile()
                            };
                            let serve = async {
                                let (client, _) = listener.accept().await.unwrap();
                                mangle(client, numbers, from, to).await;
                                std::future::pending::<()>().await;
                            };
                            let work = use_everything(&profile, &connected);
                            // A length that is too large makes both sides wait for each other.
                            let waited = timeout(Duration::from_secs(3), async {
                                tokio::select! { () = work => {}, () = serve => {} }
                            });
                            if waited.await.is_err() {
                                stuck.fetch_add(1, Ordering::Relaxed);
                            }
                        });
                    });
                    let result = std::panic::catch_unwind(round);
                    assert!(result.is_ok(), "seed {seed}");
                    let took = u64::try_from(begin.elapsed().as_millis()).unwrap();
                    slowest.fetch_max(took, Ordering::Relaxed);
                    assert!(took < 8_000, "seed {seed} took {took} ms");
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    println!(
        "{} rounds, {} got in, {} waited in vain, the slowest took {} ms",
        next.load(Ordering::Relaxed) - first,
        connected.load(Ordering::Relaxed),
        stuck.load(Ordering::Relaxed),
        slowest.load(Ordering::Relaxed),
    );
}

#[tokio::test]
async fn stress_a_million_rows_do_not_fill_the_memory() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    let mut session = connect(&profile(), Purpose::User).await;
    let sql = "select rownum a, rpad('x', 1000, 'x') || rownum b from \
               (select 1 from dual connect by level <= 1000), \
               (select 1 from dual connect by level <= 1000)";
    for rows in [50, usize::MAX] {
        let limits = Limits {
            rows,
            may_write: false,
            ..Limits::default()
        };
        let (sender, mut receiver) = mpsc::channel(4);
        let started = Instant::now();
        let count = async {
            let mut count = 0;
            while let Some(output) = receiver.recv().await {
                if let Output::Rows(rows) = output {
                    count += rows.len();
                }
            }
            count
        };
        let (result, count) = tokio::join!(session.run(sql, limits, sender), count);
        result.unwrap();
        assert_eq!(count, rows.min(1_000_000));
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let most = status
            .lines()
            .find(|line| line.starts_with("VmHWM"))
            .unwrap();
        println!("{count} rows: {:?}, {most}", started.elapsed());
        let most: u64 = most.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert!(most < 200_000, "{most} KB");
    }
}

/// Needs a server that listens for urgent data, `QUERENT_TEST_URGENT=1` says that this one does.
/// The usual one for tests has `DISABLE_OOB=ON` in its `sqlnet.ora`.
#[tokio::test]
async fn stress_a_statement_that_only_waits_ends_too() {
    if std::env::var_os("QUERENT_TEST_URGENT").is_none() {
        return;
    }
    in_schema(async |session, _| {
        run(session, "create table t (a number)").await;
        for sql in [
            "begin dbms_session.sleep(120); end;",
            "begin loop null; end loop; end;",
        ] {
            let canceler = session.canceler();
            let cancel = async {
                sleep(Duration::from_millis(500)).await;
                canceler.cancel().await.unwrap();
                Instant::now()
            };
            let ((result, _), asked) =
                tokio::join!(run_with(session, sql, Limits::default()), cancel);
            assert!(asked.elapsed() < Duration::from_secs(1), "{sql}");
            assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled, "{sql}");
            assert_eq!(value(session, "select 1 from dual").await, "1");
        }
    })
    .await;
}
