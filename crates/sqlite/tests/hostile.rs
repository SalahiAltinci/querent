//! Files that are damaged or made to do harm. This is the small version, limited in size and
//! time. `examples/hostile.rs` does more, and runs only in the virtual machine.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::time::Duration;

use common::{File, connect, run_with, value};
use querent_core::{ErrorKind, Limits, Purpose, catalog::ObjectKind, catalog::ObjectPath};

fn limits() -> Limits {
    Limits {
        rows: 100,
        cell: 100,
        time: Some(Duration::from_millis(300)),
        may_write: false,
    }
}

#[tokio::test]
async fn a_view_that_never_ends_hits_the_time_limit() {
    let file = File::new(
        "create view v as with recursive n(x) as (select 1 union all select x from n) \
         select count(*) from n",
    );
    let mut session = file.agent().await;
    session.catalog().await.unwrap();
    let error = run_with(&mut *session, "select * from v", limits()).await;
    assert_eq!(error.unwrap_err().kind, ErrorKind::Timeout);
    assert_eq!(value(&mut *session, "select 1").await, "1");
}

#[tokio::test]
async fn damaged_bytes_give_errors_and_no_crash() {
    let file = File::new(
        "pragma page_size = 512; create table t(a integer primary key, b); create index i on t(b); \
         with recursive n(x) as (select 1 union all select x + 1 from n where x < 200) \
         insert into t select x, 'row ' || x from n; create view v as select * from t",
    );
    let good = file.bytes();
    // A fixed sequence, so that a failure comes again.
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % below
    };
    for _ in 0..200 {
        let mut bad = good.clone();
        for _ in 0..1 + random(8) {
            let at = random(bad.len());
            bad[at] = random(256) as u8;
        }
        std::fs::write(file.path(), &bad).unwrap();
        let Ok(mut session) = connect(&file.profile(), Purpose::Agent).await else {
            continue;
        };
        for statement in ["select * from v", "pragma integrity_check"] {
            let _ = run_with(&mut *session, statement, limits()).await;
        }
        let _ = session.catalog().await;
        let path = ObjectPath::new(ObjectKind::Relation, "main", "t");
        let _ = session.definition(&path).await;
        // A crash of the thread would have lost the connection.
        assert!(!session.is_lost());
    }
}

/// Small ones: what is deep enough to overflow a stack is in `examples/hostile.rs`, which runs
/// only in the virtual machine.
#[tokio::test]
async fn what_sqlite_reads_by_calling_itself_ends_in_an_answer() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let like = format!("select hex(zeroblob(3000)) like '{}'", "%0".repeat(2000));
    assert_eq!(value(&mut *session, &like).await, "1");
    let nested = format!("select {}1{}", "(".repeat(3000), ")".repeat(3000));
    let error = run_with(&mut *session, &nested, Limits::default())
        .await
        .unwrap_err();
    assert!(error.message.contains("nested too deeply"), "{error:?}");
}

/// 101 generated columns that use each other, in a definition of about 101,000 bytes.
fn long_table() -> String {
    let more = "+1".repeat(500);
    let columns: String = (1..=101)
        .map(|n| format!(", c{n} as (c{}{more})", n - 1))
        .collect();
    format!("create table deep(c0{columns})")
}

#[tokio::test]
async fn generated_columns_that_could_overflow_any_stack_are_refused() {
    // Written into the schema as text, so nothing here has to compile it.
    let file = File::new(&format!(
        "create table deep(c0); pragma writable_schema = on; \
         update sqlite_schema set sql = '{}' where name = 'deep'",
        long_table()
    ));
    for purpose in [Purpose::User, Purpose::Agent] {
        let mut session = file.connect(purpose).await;
        let error = run_with(&mut *session, "select 1", Limits::default())
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
        assert!(error.message.contains("`deep`"), "{error:?}");
    }
}

#[tokio::test]
async fn a_statement_that_would_make_such_a_table_does_not_run() {
    let file = File::new("create table t(a)");
    let mut session = file.user().await;
    let error = run_with(&mut *session, &long_table(), Limits::default())
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
    let count = "select count(*) from sqlite_schema";
    assert_eq!(value(&mut *session, count).await, "1");
}
