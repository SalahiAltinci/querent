//! Many damaged files, and statements that try to use up the memory. Only for the virtual
//! machine: `scripts/vm.sh run 'cargo run --release -p querent-sqlite --example hostile'`.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

use std::time::{Duration, Instant};

use querent_core::{DatabaseKind, Driver, Limits, Profile, Purpose, Session};
use querent_sqlite::SqliteDriver;
use tokio::sync::mpsc;

async fn run(session: &mut dyn Session, statement: &str) -> Result<usize, String> {
    let (sender, mut receiver) = mpsc::channel(2);
    let limits = Limits {
        rows: 100,
        cell: 100,
        time: Some(Duration::from_secs(5)),
        may_write: false,
    };
    let mut rows = 0;
    let drain = async {
        while let Some(output) = receiver.recv().await {
            if let querent_core::Output::Rows(found) = output {
                rows += found.len();
            }
        }
    };
    let (result, ()) = tokio::join!(session.run(statement, limits, sender), drain);
    result
        .map(|_| rows)
        .map_err(|error| format!("{:?}: {}", error.kind, error.message))
}

/// The most memory that this process has used, in kilobytes.
fn peak() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|line| line.starts_with("VmHWM"));
    line.unwrap_or("unknown").to_owned()
}

/// Everything in which SQLite calls itself, as deep as its limits or ours let it go. A stack
/// that overflows ends this program, so reaching the end is the result. Run it in a release and
/// in a debug build.
async fn deep() {
    let folder = tempfile::TempDir::new().unwrap();
    let path = folder.path().join("deep.db");
    let chain = |from: usize, to: usize, each: &dyn Fn(usize) -> String| -> String {
        (from..=to).map(each).collect()
    };
    let views = chain(1, 990, &|n| {
        format!("create view v{n} as select (select x from v{}) x;", n - 1)
    });
    let triggers = chain(0, 999, &|n| format!("create table g{n}(a);"))
        + &chain(1, 999, &|n| {
            format!(
                "create trigger f{n} after insert on g{} begin insert into g{n} values (new.a); \
                 end;",
                n - 1
            )
        });
    let keys = "create table k0(a primary key); insert into k0 values (1);".to_owned()
        + &chain(1, 999, &|n| {
            format!(
                "create table k{n}(a primary key references k{} on delete cascade); \
                 insert into k{n} values (1);",
                n - 1
            )
        });
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(&format!(
            "begin; create view v0 as select 1 x; {views} {triggers} {keys} commit"
        ))
        .unwrap();
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    profile.database = Some(path.to_str().unwrap().to_owned());
    profile
        .options
        .insert("foreign-keys".to_owned(), "true".to_owned());
    let mut session = SqliteDriver.connect(&profile, Purpose::User).await.unwrap();

    // Just below the limit, with the two smallest ways to add a level.
    let table = |name: &str, level: &str| {
        let (before, after) = match level {
            "+1" => ("", level.repeat(495)),
            _ => (level, String::new()),
        };
        let before = before.repeat(if after.is_empty() { 990 } else { 0 });
        let columns = chain(1, 98, &|n| format!(", c{n} as ({before}c{}{after})", n - 1));
        format!("create table {name}(c0{columns})")
    };
    let open = "(".repeat(100_000);
    let statements = [
        format!("select hex(zeroblob(30000)) like '{}'", "%0".repeat(25_000)),
        format!("select hex(zeroblob(30000)) glob '{}'", "*0".repeat(25_000)),
        format!("select 1{}", "+1".repeat(998)),
        format!("select {open}1"),
        "select * from v990".to_owned(),
        format!("select json('{}1{}')", "[".repeat(1000), "]".repeat(1000)),
        format!("select 1{}", " union all select 1".repeat(499)),
        "insert into g0 values (1)".to_owned(),
        "delete from k0".to_owned(),
        table("plus", "+1"),
        "insert into plus(c0) values (1)".to_owned(),
        format!("select c98{} from plus", "+1".repeat(990)),
        table("tilde", "~"),
        "insert into tilde(c0) values (1)".to_owned(),
        "select c98 from tilde".to_owned(),
        format!("alter table plus add column d as (c98{})", "+1".repeat(990)),
        "select d from plus".to_owned(),
    ];
    for statement in statements {
        let result = run(&mut *session, &statement).await;
        let short: String = statement.chars().take(50).collect();
        let answer: String = format!("{result:?}").chars().take(100).collect();
        println!("{} bytes, {short}: {answer}", statement.len());
    }
    println!("{}", peak());
}

#[tokio::main]
async fn main() {
    deep().await;
    let folder = tempfile::TempDir::new().unwrap();
    let path = folder.path().join("test.db");
    let setup = rusqlite::Connection::open(&path).unwrap();
    setup
        .execute_batch(
            "pragma page_size = 512; create table t(a integer primary key, b); \
             create index i on t(b); create virtual table w using fts5(x); \
             create virtual table r using rtree(id, x0, x1); \
             with recursive n(x) as (select 1 union all select x + 1 from n where x < 500) \
             insert into t select x, 'row ' || x from n; \
             insert into w select b from t; insert into r select a, a, a + 1 from t; \
             create view v as select * from t join t using (a); \
             create trigger g after insert on t begin select 1; end",
        )
        .unwrap();
    drop(setup);
    let good = std::fs::read(&path).unwrap();
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    profile.database = Some(path.to_str().unwrap().to_owned());

    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % below
    };
    let started = Instant::now();
    let (mut rounds, mut opened, mut lost) = (0, 0, 0);
    while started.elapsed() < Duration::from_secs(60) {
        rounds += 1;
        let mut bad = good.clone();
        for _ in 0..1 + random(32) {
            let at = match random(3) {
                // The header and the schema, where most can go wrong.
                0 => random(100),
                1 => random(2048.min(bad.len())),
                _ => random(bad.len()),
            };
            bad[at] = random(256) as u8;
        }
        if random(20) == 0 {
            bad.truncate(random(bad.len()));
        }
        std::fs::write(&path, &bad).unwrap();
        let purpose = if rounds % 2 == 0 {
            Purpose::Agent
        } else {
            Purpose::User
        };
        let Ok(mut session) = SqliteDriver.connect(&profile, purpose).await else {
            continue;
        };
        opened += 1;
        for statement in [
            "select * from v",
            "select * from w where w match 'row'",
            "select * from r where x0 > 3",
            "pragma integrity_check",
            "select group_concat(sql) from sqlite_schema",
        ] {
            let _ = run(&mut *session, statement).await;
        }
        let _ = session.catalog().await;
        lost += usize::from(session.is_lost());
    }
    println!("{rounds} damaged files, {opened} opened, {lost} lost their connection");
    println!("{}", peak());

    std::fs::write(&path, &good).unwrap();
    for purpose in [Purpose::Agent, Purpose::User] {
        let mut session = SqliteDriver.connect(&profile, purpose).await.unwrap();
        let wide = vec!["zeroblob(60000000)||'x'"; 100].join(",");
        let mut statements = vec![
            format!("select {wide}"),
            "select length(group_concat(hex(zeroblob(1000000)))) from t, t".to_owned(),
            "select length(printf('%.*c', 2000000000, 'a'))".to_owned(),
        ];
        // Only for the agent, which sorts in memory: the user's sort goes to the disk until the
        // time is up, and the disk of the machine is shared.
        if purpose == Purpose::Agent {
            statements.push(
                "with recursive n(x, s) as (select 1, hex(zeroblob(100000)) union all \
                 select x + 1, s from n) select count(*) from (select * from n order by s, x)"
                    .to_owned(),
            );
        }
        for statement in statements {
            let start = Instant::now();
            let result = run(&mut *session, &statement).await;
            let short: String = statement.chars().take(60).collect();
            println!(
                "{purpose:?} {short}: {result:?} after {:?}",
                start.elapsed()
            );
            println!("{}", peak());
        }
        println!("after: {:?}", run(&mut *session, "select 1").await);
    }
}
