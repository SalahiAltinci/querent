//! Commands that would harm a server if the driver let them through, and servers that answer
//! what no server should. Only for the virtual machine, with a server of its own:
//!
//! ```text
//! scripts/vm.sh run 'docker run -d --rm --name querent-hostile-redis -p 127.0.0.1:63801:6379 \
//!     redis:8 redis-server --save "" --requirepass querent &&
//!     cargo run --release -p querent-redis --example hostile -- 63801;
//!     docker stop querent-hostile-redis'
//! ```
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

use std::time::{Duration, Instant};

use querent_core::{
    Access, DatabaseKind, Driver, ErrorKind, Limits, Output, Profile, Purpose, Secret, Session,
};
use querent_redis::RedisDriver;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};

async fn run(session: &mut dyn Session, command: &str) -> Result<usize, ErrorKind> {
    let (sender, mut receiver) = mpsc::channel(2);
    let limits = Limits {
        rows: 100,
        cell: 100,
        time: Some(Duration::from_secs(2)),
        may_write: false,
    };
    let mut rows = 0;
    let drain = async {
        while let Some(output) = receiver.recv().await {
            if let Output::Rows(found) = output {
                rows += found.len();
            }
        }
    };
    let (result, ()) = tokio::join!(session.run(command, limits, sender), drain);
    result.map(|_| rows).map_err(|error| error.kind)
}

/// The most memory that this process has used.
fn peak() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|line| line.starts_with("VmHWM"));
    line.unwrap_or("unknown").to_owned()
}

fn profile(port: u16) -> Profile {
    let mut profile = Profile::new(DatabaseKind::Redis);
    profile.host = Some("127.0.0.1".to_owned());
    profile.port = Some(port);
    profile.password = Some(Secret::new("querent".to_owned()));
    profile
}

async fn refusals(port: u16) {
    let mut user = RedisDriver
        .connect(&profile(port), Purpose::User)
        .await
        .unwrap();
    for command in ["set keep me", "set other me"] {
        run(&mut *user, command).await.unwrap();
    }
    let fill = "eval \"for i = 1, 20000 do redis.call('set', 'k' .. i, i) end\" 0";
    run(&mut *user, fill).await.unwrap();
    let mut read_only = profile(port);
    read_only.access = Access::ReadOnly;
    let commands = [
        "shutdown nosave",
        "SHUTDOWN",
        "flushall",
        "flushdb",
        "swapdb 0 1",
        "config set maxmemory 1",
        "config set requirepass x",
        "config rewrite",
        "debug sleep 100",
        "debug segfault",
        "eval \"while true do end\" 0",
        "evalsha 0000000000000000000000000000000000000000 0",
        "function flush",
        "script flush",
        "module load /tmp/none.so",
        "replicaof 127.0.0.1 1",
        "slaveof 127.0.0.1 1",
        "cluster reset hard",
        "failover",
        "save",
        "bgsave",
        "bgrewriteaof",
        "client kill type normal",
        "client pause 100000",
        "acl setuser default off",
        "latency reset",
        "slowlog reset",
        "memory purge",
        "migrate 127.0.0.1 1 keep 0 100",
        "restore new 0 x",
        "wait 1 0",
        "monitor",
    ];
    for (purpose, profile) in [(Purpose::Agent, profile(port)), (Purpose::User, read_only)] {
        let mut session = RedisDriver.connect(&profile, purpose).await.unwrap();
        for command in commands {
            let found = run(&mut *session, command).await;
            assert!(
                matches!(found, Err(ErrorKind::ReadOnly | ErrorKind::Unsupported)),
                "{purpose:?} {command}: {found:?}"
            );
        }
        let keys = run(&mut *session, "keys *").await;
        println!("{purpose:?}: all refused, `keys *` with 20,000 keys: {keys:?}");
    }
    assert_eq!(run(&mut *user, "get keep").await, Ok(1));
    assert_eq!(run(&mut *user, "dbsize").await, Ok(1));
    println!("the server is as it was");

    let start = Instant::now();
    let found = run(&mut *user, "eval \"while true do end\" 0").await;
    println!(
        "a script without an end: {found:?} after {:?}, lost: {}",
        start.elapsed(),
        user.is_lost()
    );
    let mut other = RedisDriver
        .connect(&profile(port), Purpose::User)
        .await
        .unwrap();
    println!("script kill: {:?}", run(&mut *other, "script kill").await);
}

/// Answers the sign-in as Redis would, and the first command with `reply`.
async fn liar(reply: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0; 4096];
        let _ = stream.read(&mut buffer).await;
        stream.write_all(b"%0\r\n").await.unwrap();
        let _ = stream.read(&mut buffer).await;
        // Again and again, so that the answer can be endless.
        while stream.write_all(&reply).await.is_ok() {
            if reply.len() < 1000 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    port
}

async fn liars() {
    let endless = |head: &str, part: &str| {
        let mut reply = head.as_bytes().to_vec();
        reply.extend(part.repeat(100_000).into_bytes());
        reply
    };
    let cases: [(&str, Vec<u8>); 9] = [
        ("a huge list", endless("*4000000000000\r\n", ":1\r\n")),
        ("a huge string", endless("$4000000000000\r\n", "aaaaaaaa")),
        (
            "a huge map in a list",
            endless("*1\r\n%4000000000000\r\n", ":1\r\n"),
        ),
        ("lists without end", endless("", "*1\r\n")),
        ("a line without end", endless("+", "aaaaaaaa")),
        ("pushes without end", endless("", ">1\r\n+x\r\n")),
        ("a negative length", b"*-7\r\n".to_vec()),
        ("another protocol", b"HTTP/1.1 200 OK\r\n\r\n".to_vec()),
        ("silence", Vec::new()),
    ];
    for (name, reply) in cases {
        let port = liar(reply).await;
        let mut profile = profile(port);
        profile.tls = querent_core::TlsMode::Disable;
        let mut session = RedisDriver.connect(&profile, Purpose::User).await.unwrap();
        let start = Instant::now();
        let found = run(&mut *session, "get a").await;
        println!(
            "{name}: {found:?} after {:?}, lost: {}. {}",
            start.elapsed(),
            session.is_lost(),
            peak()
        );
    }
}

#[tokio::main]
async fn main() {
    let port = std::env::args().nth(1).unwrap().parse().unwrap();
    refusals(port).await;
    liars().await;
}
