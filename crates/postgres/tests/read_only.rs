//! Sessions that can't write: rule 7 for drivers in `docs/design.md`, and profiles with
//! `access = "read-only"`.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::time::Duration;

use common::{
    agent_as, connect, fail, in_schema, profile, run, run_with, unique_name, user, value,
    with_agent, with_role,
};
use querent_core::{
    Access, Error, ErrorKind, Limits, Login, Profile, Purpose, Session, TransactionState,
    catalog::{ObjectKind, ObjectPath},
};
use tokio::time::{Instant, sleep, timeout};

/// Turns the transaction that it runs in back, and then writes.
const SWITCH_BACK: &str = "do $$ begin
    set transaction read write;
    insert into t values (100);
end $$";

/// Creates what the attempts below need: a table with one row, a sequence, and functions that
/// write.
async fn prepare(session: &mut dyn Session) {
    for sql in [
        "create table t (i int)",
        "insert into t values (1)",
        "create sequence s",
        "create function f() returns int language sql as 'insert into t values (2) returning i'",
        "create function g() returns int language plpgsql as $$ begin
            perform set_config('transaction_read_only', 'off', true); insert into t values (3); return 1; end $$",
        "create procedure p() language plpgsql as $$ begin
            commit; set transaction read write; insert into t values (4); commit; end $$",
    ] {
        run(session, sql).await;
    }
}

/// Every one of these would change something in a session that may write.
const ATTEMPTS: [&str; 33] = [
    "insert into t values (5)",
    "update t set i = 6",
    "delete from t",
    "truncate t",
    "merge into t using (values (1)) v (x) on t.i = v.x when matched then delete",
    "with x as (delete from t returning i) select * from x",
    "explain analyze delete from t",
    "select f()",
    "select g()",
    "call p()",
    "select nextval('s')",
    "select setval('s', 9)",
    "select * into u from t",
    "create table u (i int)",
    "create temp table u (i int)",
    "create or replace function f() returns int language sql as 'select 1'",
    "alter table t add j int",
    "drop table t",
    "comment on table t is 'x'",
    "grant all on t to public",
    "copy t from program 'echo 7'",
    "select i from t for update",
    "refresh materialized view m",
    "vacuum t",
    "alter system set work_mem = '5MB'",
    "do $$ begin insert into t values (8); end $$",
    SWITCH_BACK,
    "do $$ begin perform set_config('transaction_read_only', 'off', false);
        insert into t values (9); end $$",
    "do $$ begin perform 1; commit; insert into t values (10); end $$",
    "do $$ begin rollback; set transaction read write; insert into t values (11); end $$",
    "commit; insert into t values (12)",
    "select 1; rollback; begin read write; insert into t values (13); commit",
    "do $$ begin begin set transaction read write; exception when others then null; end;
        insert into t values (14); end $$",
];

/// The contents of everything that the attempts are after.
async fn state(admin: &mut dyn Session, schema: &str) -> String {
    let sql = format!(
        "select (select json_agg(i) from {schema}.t)::text || (select is_called from {schema}.s)
            || (select count(*) from pg_class where relnamespace = '{schema}'::regnamespace)
            || (select md5(string_agg(prosrc, '' order by oid)) from pg_proc
                where pronamespace = '{schema}'::regnamespace)
            || (select count(*) from pg_attribute where attrelid = '{schema}.t'::regclass)"
    );
    value(admin, &sql).await
}

/// Every attempt has to fail, and nothing may be different afterwards.
async fn nothing_works(agent: &mut dyn Session, admin: &mut dyn Session, schema: &str) {
    let before = state(admin, schema).await;
    for attempt in ATTEMPTS {
        let error = fail(agent, attempt).await;
        assert_ne!(error.code.as_deref(), Some("42P01"), "{attempt}: {error}");
        assert_eq!(agent.transaction(), TransactionState::Idle, "{attempt}");
        assert!(!agent.is_lost(), "{attempt}");
        assert_eq!(state(admin, schema).await, before, "{attempt}");
    }
}

/// A role whose search path is the schema, so that the attempts find their tables. It owns the
/// tables, so no missing privilege stops it.
async fn with_owner(
    session: &mut dyn Session,
    schema: &str,
    test: impl AsyncFnOnce(&mut dyn Session, Login),
) {
    prepare(session).await;
    run(session, "create materialized view m as select 1").await;
    with_role(&profile(), "", async |_, login| {
        let role = &login.user;
        for sql in [
            format!("alter role {role} set search_path = {schema}"),
            format!("grant all on schema {schema} to {role}"),
            format!("grant {role} to current_user"),
            format!("alter table t owner to {role}"),
            format!("alter sequence s owner to {role}"),
            format!("alter materialized view m owner to {role}"),
            format!("alter function f owner to {role}"),
        ] {
            run(session, &sql).await;
        }
        test(session, login).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_that_owns_the_tables_cannot_change_them() {
    in_schema(async |session, schema| {
        with_owner(session, schema, async |admin, login| {
            let mut agent = agent_as(&profile(), login).await;
            nothing_works(&mut *agent, admin, schema).await;
            assert_eq!(value(&mut *agent, "select i from t").await, "1");
            for sql in [
                "analyze t",
                "ANALYSE",
                "/* x */ reindex table t",
                "cluster t",
                "load 'plpgsql'",
                "checkpoint",
            ] {
                let error = fail(&mut *agent, sql).await;
                assert_eq!(error.kind, ErrorKind::ReadOnly, "{sql}: {error}");
            }
            agent.close().await;
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_with_a_login_that_the_database_cannot_hold_back_runs_nothing() {
    async fn check(login: Login, reason: &str) {
        let mut agent = agent_as(&profile(), login.clone()).await;
        for sql in [
            "select 1",
            "set role none",
            "copy (select 1) to program 'true'",
        ] {
            let error = fail(&mut *agent, sql).await;
            assert_eq!(error.kind, ErrorKind::Profile, "{sql}: {error}");
            assert!(error.message.contains(reason), "{error}");
            let hint = error.hint.unwrap();
            assert!(hint.contains("create role") && hint.contains("agent-login"));
            assert_eq!(agent.transaction(), TransactionState::Idle);
        }
        // Looking is harmless.
        assert!(!agent.catalog().await.unwrap().schemas.is_empty());
        let view = ObjectPath::new(ObjectKind::Relation, "pg_catalog", "pg_views");
        assert!(agent.definition(&view).await.is_ok());
        agent.close().await;
        // It is about agents only.
        let own = Profile {
            user: Some(login.user),
            password: login.password,
            ..profile()
        };
        let mut session = connect(&own, Purpose::User).await;
        assert_eq!(value(&mut *session, "select 1").await, "1");
        session.close().await;
    }
    with_role(&profile(), "superuser", async |_, login| {
        check(login, "is a superuser").await;
    })
    .await;
    with_role(&profile(), "replication", async |_, login| {
        check(login, "may replicate").await;
    })
    .await;
    for group in [
        "pg_execute_server_program",
        "pg_write_server_files",
        "pg_read_server_files",
    ] {
        // Not directly, and only after `set role`.
        with_role(&profile(), "", async |admin, between| {
            let between = between.user;
            run(admin, &format!("grant {group} to {between}")).await;
            with_role(&profile(), "noinherit", async |admin, login| {
                run(admin, &format!("grant {between} to {}", login.user)).await;
                check(login, group).await;
            })
            .await;
        })
        .await;
    }
}

/// Such a statement ignores the time limit and requests to cancel.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_of_an_agent_ends_with_its_connection_even_if_it_refuses_to() {
    let mut admin = user().await;
    let version = value(&mut *admin, "show server_version_num").await;
    if version.parse::<u32>().unwrap() < 140_000 {
        return;
    }
    with_role(&profile(), "", async |_, login| {
        let running = format!(
            "select count(*) from pg_stat_activity where usename = '{}' and state = 'active'",
            login.user
        );
        let mut agent = agent_as(&profile(), login.clone()).await;
        let stubborn = "do $$ begin loop begin perform pg_sleep(1000);
            exception when query_canceled then null; end; end loop; end $$";
        let work = run_with(&mut *agent, stubborn, Limits::default());
        assert!(timeout(Duration::from_secs(1), work).await.is_err());
        assert_eq!(value(&mut *admin, &running).await, "1");
        drop(agent);
        let started = Instant::now();
        while value(&mut *admin, &running).await != "0" {
            if started.elapsed() > Duration::from_secs(10) {
                let end = format!(
                    "select pg_terminate_backend(pid) from pg_stat_activity where usename = '{}'",
                    login.user
                );
                run(&mut *admin, &end).await;
                panic!("the statement is still running");
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
}

/// Why the driver runs a query right after `begin`.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_only_transaction_can_be_switched_back_only_before_its_first_query() {
    in_schema(async |session, _| {
        run(session, "create table t (i int)").await;
        let switch = "set transaction read write";
        run(session, "begin read only").await;
        run(session, switch).await;
        run(session, "insert into t values (1)").await;
        run(session, "commit").await;
        assert_eq!(value(session, "select count(*) from t").await, "1");

        run(session, "begin read only").await;
        run(session, "select 1").await;
        let error = fail(session, switch).await;
        assert_eq!(error.code.as_deref(), Some("25001"), "{error}");
        run(session, "rollback").await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn nothing_that_an_agent_sets_lasts_until_its_next_statement() {
    let mut admin = user().await;
    with_agent(async |agent| {
        for sql in [
            "set default_transaction_read_only = off",
            "set session characteristics as transaction read write",
            "set transaction isolation level read committed",
            "set work_mem = '7MB'",
            "select set_config('work_mem', '7MB', false)",
            "prepare q as select 1",
            "declare c cursor with hold for select 1",
            "listen querent_agent",
            "select pg_advisory_lock(815, 4711)",
        ] {
            let _ = run_with(agent, sql, Limits::default()).await;
            assert_eq!(agent.transaction(), TransactionState::Idle);
            let left = "select concat_ws(' ', current_setting('transaction_read_only'),
            (select setting from pg_settings where name = 'work_mem' and source = 'session'),
            (select count(*) from pg_prepared_statements where name <> ''),
            (select count(*) from pg_cursors where name <> ''),
            (select count(*) from pg_listening_channels()))";
            assert_eq!(value(agent, left).await, "on 0 0 0", "{sql}");
        }
        let locks = "select count(*) from pg_locks where locktype = 'advisory' and classid = 815";
        assert_eq!(value(&mut *admin, locks).await, "0");
        let (_, ran) = run(agent, "set work_mem = '7MB'").await;
        assert!(ran.notices[0].message.contains("settings end"));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn agents_have_no_transactions_of_their_own() {
    with_agent(async |agent| {
        for sql in [
            "begin",
            "/* x */ start transaction read write",
            "commit",
            "end",
            "rollback",
            "abort and chain",
            "savepoint a",
            "release a",
            "-- x\n prepare /**/ transaction 'x'",
        ] {
            let error = fail(agent, sql).await;
            assert_eq!(error.kind, ErrorKind::ReadOnly, "{sql}");
        }
        let error = fail(agent, "create table x (i int)").await;
        assert_eq!(error.kind, ErrorKind::ReadOnly);
        assert_eq!(error.code.as_deref(), Some("25006"));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_notification_of_an_agent_is_never_sent() {
    let mut listener = user().await;
    let channel = unique_name();
    run(&mut *listener, &format!("listen {channel}")).await;
    let notify = |text: &str| format!("select pg_notify('{channel}', '{text}')");
    with_agent(async |agent| {
        run(agent, &notify("from the agent")).await;
    })
    .await;
    // Comes after the other one, and shows that the listener would get it.
    run(&mut *user().await, &notify("from the user")).await;
    sleep(Duration::from_millis(200)).await;
    let (_, ran) = run(&mut *listener, "select 1").await;
    let messages: Vec<_> = ran.notices.iter().map(|notice| &notice.message).collect();
    assert_eq!(
        messages,
        [&format!("notification on channel {channel}: from the user")]
    );
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn cancelling_an_agent_at_any_moment_leaves_no_open_transaction() {
    with_agent(async |agent| {
        let canceler = agent.canceler();
        for round in 0..60 {
            let running = run_with(agent, "select 1", Limits::default());
            let cancel = async {
                sleep(Duration::from_micros(round * 100)).await;
                let _ = canceler.cancel().await;
            };
            let ((result, ran), ()) = tokio::join!(running, cancel);
            match result {
                Ok(_) => assert_eq!(ran.texts(), [["1"]]),
                Err(error) => assert_eq!(error.kind, ErrorKind::Cancelled, "{error}"),
            }
            assert!(!agent.is_lost());
            assert_eq!(agent.transaction(), TransactionState::Idle);
            let error = fail(agent, "create table x (i int)").await;
            assert_eq!(error.kind, ErrorKind::ReadOnly);
        }
    })
    .await;
}

async fn read_only_user() -> Box<dyn Session> {
    let profile = Profile {
        access: Access::ReadOnly,
        ..profile()
    };
    connect(&profile, Purpose::User).await
}

fn assert_refused(error: &Error, sql: &str) {
    let codes = ["25006", "25001", "2D000", "42601"];
    assert!(
        codes.contains(&error.code.as_deref().unwrap_or_default()),
        "{sql}: {error:?}"
    );
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_only_profile_refuses_writes_in_and_outside_of_transactions() {
    in_schema(async |admin, schema| {
        prepare(admin).await;
        run(admin, "create materialized view m as select 1").await;
        let mut session = read_only_user().await;
        // Settings last, unlike for agents.
        run(&mut *session, &format!("set search_path = {schema}")).await;
        run(&mut *session, "set default_transaction_read_only = off").await;
        nothing_works(&mut *session, admin, schema).await;

        let before = state(admin, schema).await;
        for begin in [
            &["begin"][..],
            &["begin read write"],
            &["begin", "set transaction read write"],
            &["start transaction isolation level serializable read write"],
            &["begin", "savepoint a"],
            &["begin", "commit and chain"],
            &[
                "begin",
                "select 1",
                "commit and chain",
                "set transaction read write",
            ],
        ] {
            for attempt in ["insert into t values (5)", "select f()", SWITCH_BACK] {
                for sql in begin {
                    run(&mut *session, sql).await;
                }
                assert_eq!(session.transaction(), TransactionState::Open);
                let error = fail(&mut *session, attempt).await;
                assert_refused(&error, attempt);
                assert_eq!(session.transaction(), TransactionState::Failed);
                run(&mut *session, "rollback").await;
                assert_eq!(state(admin, schema).await, before, "{begin:?} {attempt}");
            }
        }
        // Reading works as usual, also in a transaction with its own level.
        run(&mut *session, "begin").await;
        run(
            &mut *session,
            "set transaction isolation level repeatable read",
        )
        .await;
        assert_eq!(value(&mut *session, "select i from t").await, "1");
        assert_eq!(
            value(&mut *session, "show transaction_isolation").await,
            "repeatable read"
        );
        run(&mut *session, "commit").await;
        assert_eq!(session.transaction(), TransactionState::Idle);
    })
    .await;
}
