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
