//! Sessions that can't write: rule 7 for drivers in `docs/design.md`, and profiles with
//! `access = "read-only"`.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::time::{Duration, Instant};

use common::{
    DEVELOPER, agent_as, as_user, connect, drop_user, fail, profile, run, run_with, value,
    with_agent, with_user,
};
use querent_core::{
    Access, Error, ErrorKind, Limits, Login, Profile, Purpose, Session, TransactionState,
};
use tokio::task::yield_now;

/// Creates what the attempts below need: a table with one row, a sequence, and code that writes
/// in a transaction of its own.
async fn prepare(session: &mut dyn Session) {
    for sql in [
        "create table t (a number)",
        "insert into t values (1)",
        "create sequence s",
        "create function f return number is pragma autonomous_transaction; begin insert into t \
         values (2); commit; return 1; end;",
        "create procedure p is pragma autonomous_transaction; begin insert into t values (3); \
         commit; end;",
        "create view v as select f a from sys.dual",
    ] {
        run(session, sql).await;
    }
}

/// Every one of these would change something in a session that may write.
const ATTEMPTS: [&str; 35] = [
    "insert into t values (5)",
    "update t set a = 6",
    "delete from t",
    "truncate table t",
    "merge into t using dual on (a = 1) when matched then update set a = 1",
    "call p()",
    "begin p; end;",
    "begin insert into t values (5); commit; end;",
    "declare pragma autonomous_transaction; begin insert into t values (5); commit; end;",
    "begin execute immediate 'alter session set read_only = false'; insert into t values (5); \
     commit; end;",
    "<<a>> begin execute immediate 'create table u (a number)'; end;",
    "with function g return number is pragma autonomous_transaction; begin insert into t values \
     (5); commit; return 1; end; select g from dual",
    "with/**/function g return number is pragma autonomous_transaction; begin execute immediate \
     'alter session set read_only = false'; insert into t values (5); commit; return 1; end; \
     select g from dual",
    "select /*+ with_plsql */ * from (with function g return number is pragma \
     autonomous_transaction; begin p; return 1; end; select g from dual)",
    "with a as (select 1 from dual) select /*+ with_plsql */ * from (with procedure q is begin \
     p; end; function g return number is begin q; return 1; end; select g from dual)",
    "select * from t for update",
    "select * from dual@nowhere",
    "create table u (a number)",
    "create private temporary table ora$ptt_u (a number)",
    "alter table t add b number",
    "drop table t",
    "comment on table t is 'x'",
    "grant select on t to public",
    "lock table t in exclusive mode",
    "alter session set read_only = false",
    "alter session set current_schema = system",
    "alter system flush shared_pool",
    "set role all",
    "set transaction read write",
    "commit",
    "explain plan into t for select 1 from dual",
    "explain plan set statement_id = 'x' into t for select 1 from dual",
    "commit; insert into t values (5)",
    "select 1 from dual;\n/\ninsert into t values (5)",
    "analyze table t compute statistics",
];

async fn state(admin: &mut dyn Session, schema: &str) -> String {
    let sql = format!(
        "select (select listagg(a, ',') within group (order by a) from {schema}.t) || ' ' || \
         (select count(*) || max(last_ddl_time) from dba_objects where owner = '{schema}') || ' ' \
         || (select last_number from dba_sequences where sequence_owner = '{schema}') || ' ' || \
         (select count(*) from dba_tab_privs where owner = '{schema}') from dual"
    );
    value(admin, &sql).await
}

/// Every attempt has to fail, and nothing may be different afterwards.
async fn nothing_works(agent: &mut dyn Session, admin: &mut dyn Session, schema: &str) {
    let before = state(admin, schema).await;
    for attempt in ATTEMPTS {
        let error = fail(agent, attempt).await;
        assert!(
            matches!(
                error.kind,
                ErrorKind::ReadOnly | ErrorKind::SeveralStatements
            ) || attempt.contains("for update") && error.code.is_some(),
            "{attempt}: {error:?}"
        );
        assert_eq!(agent.transaction(), TransactionState::Idle, "{attempt}");
        assert!(!agent.is_lost(), "{attempt}");
        assert_eq!(state(admin, schema).await, before, "{attempt}");
    }
}

fn read_only(login: Login) -> Profile {
    Profile {
        access: Access::ReadOnly,
        ..as_user(login)
    }
}

/// A schema with something in it, and a login that may only read it.
async fn with_reader(test: impl AsyncFnOnce(&mut dyn Session, &str, Login)) {
    with_user(DEVELOPER, "", async |_, owner| {
        let schema = owner.user.to_uppercase();
        let mut session = connect(&as_user(owner), Purpose::User).await;
        prepare(&mut *session).await;
        session.close().await;
        with_user("create session", "", async |admin, login| {
            run(
                admin,
                &format!("grant read on {schema}.t to {}", login.user),
            )
            .await;
            test(admin, &schema, login).await;
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_can_read_and_change_nothing() {
    with_reader(async |admin, schema, login| {
        let mut agent = agent_as(login).await;
        let count = format!("select count(*) from {schema}.t");
        assert_eq!(value(&mut *agent, &count).await, "1");
        let with = format!("with x as (select a from {schema}.t) select max(a) from x");
        assert_eq!(value(&mut *agent, &with).await, "1");
        let explain = format!("explain plan for {count}");
        let (_, plan) = run(&mut *agent, &explain).await;
        let plan = format!("{:?}", plan.texts());
        assert!(plan.contains("TABLE ACCESS FULL"), "{plan}");
        nothing_works(&mut *agent, admin, schema).await;
        // The database says no itself, not only the driver.
        let lock = format!("select * from {schema}.t for update");
        let error = fail(&mut *agent, &lock).await;
        assert!(error.code.is_some(), "{error:?}");
        assert_eq!(value(&mut *agent, &count).await, "1");
        agent.close().await;
    })
    .await;
}

/// What a new session of an agent answers to a harmless query.
async fn attempt(login: &Login) -> Result<(), Error> {
    let mut agent = agent_as(login.clone()).await;
    let (result, _) = run_with(&mut *agent, "select 1 from dual", Limits::default()).await;
    agent.close().await;
    result.map(|_| ())
}

/// As long as everybody has this right, no login of an agent on the whole server is harmless. So it
/// would disturb all others who test there, and runs only on a server of its own.
#[tokio::test]
#[ignore = "needs scripts/test-oracle.sh"]
async fn a_right_that_everybody_has_counts_too() {
    if std::env::var_os("QUERENT_TEST_ALONE").is_none() {
        return;
    }
    with_reader(async |admin, schema, login| {
        attempt(&login).await.unwrap();
        run(admin, &format!("grant execute on {schema}.p to public")).await;
        let error = attempt(&login).await;
        run(admin, &format!("revoke execute on {schema}.p from public")).await;
        let error = error.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Profile, "{error:?}");
        let reason = format!("execute the procedure {schema}.P");
        assert!(error.message.contains(&reason), "{error}");
        attempt(&login).await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_whose_login_may_change_something_runs_nothing() {
    with_reader(async |admin, schema, login| {
        let user = login.user.clone();
        let role = format!("{user}_r");
        assert!(attempt(&login).await.is_ok());
        run(admin, &format!("create role {role}")).await;
        for (grant, reason) in [
            ("create table to {user}", "`create table`"),
            ("create job to {user}", "`create job`"),
            ("execute any procedure to {user}", "`execute any procedure`"),
            ("alter session to {user}", "`alter session`"),
            ("select any sequence to {user}", "`select any sequence`"),
            ("dba to {user}", "the privilege"),
            (
                "insert any table on schema {schema} to {user}",
                "on the schema {schema}",
            ),
            (
                "insert on {schema}.t to {user}",
                "insert the table {schema}.T",
            ),
            (
                "update (a) on {schema}.t to {user}",
                "update columns of {schema}.T",
            ),
            (
                "select on {schema}.s to {user}",
                "select the sequence {schema}.S",
            ),
            (
                "execute on {schema}.f to {user}",
                "execute the function {schema}.F",
            ),
            (
                "execute on {schema}.p to {user}",
                "execute the procedure {schema}.P",
            ),
            (
                "write on directory data_pump_dir to {user}",
                "write the directory",
            ),
            (
                "delete on {schema}.t to {role}",
                "delete the table {schema}.T",
            ),
            ("create view to {role}", "`create view`"),
        ] {
            let fill = |text: &str| {
                text.replace("{user}", &user)
                    .replace("{schema}", schema)
                    .replace("{role}", &role)
            };
            let grant = fill(grant);
            run(admin, &format!("grant {grant}")).await;
            if grant.ends_with(&role) {
                run(admin, &format!("grant {role} to {user}")).await;
            }
            let Err(error) = attempt(&login).await else {
                panic!("{grant} is not noticed");
            };
            assert_eq!(error.kind, ErrorKind::Profile, "{grant}: {error:?}");
            assert!(error.message.contains(&fill(reason)), "{grant}: {error}");
            assert!(error.hint.unwrap().contains("agent-login"));
            let revoke = grant
                .replace(" to ", " from ")
                .replace("update (a)", "update");
            run(admin, &format!("revoke {revoke}")).await;
        }
        attempt(&login).await.unwrap();
        run(admin, &format!("alter user {user} default role none")).await;
        let error = attempt(&login).await.unwrap_err();
        assert!(error.message.contains("isn't enabled"), "{error}");
        run(admin, &format!("drop role {role}")).await;
        // An address of its own: two rights for the same one at the same time are too much for Oracle.
        let host = format!("{}.example.com", user.to_lowercase().replace('_', "-"));
        let acl = |verb: &str, rest: &str| {
            format!(
                "begin dbms_network_acl_admin.{verb}_host_ace(host => '{host}', ace => \
                 xs$ace_type(privilege_list => xs$name_list('connect'), principal_name => \
                 upper('{user}'), principal_type => xs_acl.ptype_db){rest}); end;"
            )
        };
        run(admin, &acl("append", "")).await;
        let error = attempt(&login).await;
        run(admin, &acl("remove", ", remove_empty_acl => true")).await;
        let error = error.unwrap_err().message;
        assert!(error.contains(&format!("host {host}")), "{error}");
        // What only lets it read is fine.
        for grant in [
            "select any table",
            "read any table",
            "select any dictionary",
        ] {
            run(admin, &format!("grant {grant} to {user}")).await;
        }
        attempt(&login).await.unwrap();
        // The owner of the tables, which isn't just an agent.
        let error = attempt(
            &profile()
                .user
                .map(|user| Login {
                    user,
                    password: profile().password,
                })
                .unwrap(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Profile);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_example_in_the_refusal_works() {
    with_user(DEVELOPER, "", async |admin, owner| {
        let schema = owner.user.to_uppercase();
        let mut session = connect(&as_user(owner.clone()), Purpose::User).await;
        prepare(&mut *session).await;
        session.close().await;
        let error = attempt(&owner).await.unwrap_err();
        let agent = format!("{}_agent", owner.user);
        let hint = error.hint.unwrap();
        for line in hint.lines().skip(1) {
            let sql = line
                .replace("querent_agent", &agent)
                .replace("schema app", &format!("schema {schema}"))
                .replace("...", "only-a-test");
            run(admin, &sql).await;
        }
        let login = Login {
            user: agent.clone(),
            ..owner
        };
        let mut session = agent_as(login).await;
        let sql = format!("select count(*) from {schema}.t");
        let result = run_with(&mut *session, &sql, Limits::default()).await;
        session.close().await;
        drop_user(&agent).await;
        assert_eq!(result.1.texts(), [["1"]]);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_only_user_may_own_what_it_reads() {
    with_user(DEVELOPER, "", async |admin, login| {
        let schema = login.user.to_uppercase();
        let mut session = connect(&as_user(login.clone()), Purpose::User).await;
        prepare(&mut *session).await;
        session.close().await;
        run(admin, &format!("alter user {schema} read only")).await;
        // The numbers of a sequence don't come back.
        let error = attempt(&login).await.unwrap_err();
        assert!(error.message.contains("owns the sequence S"), "{error}");
        run(admin, &format!("alter user {schema} read write")).await;
        run(admin, &format!("drop sequence {schema}.s")).await;
        run(admin, &format!("create sequence {schema}.s2")).await;
        run(admin, &format!("drop sequence {schema}.s2")).await;
        run(admin, &format!("alter user {schema} read only")).await;
        let mut agent = agent_as(login).await;
        assert_eq!(value(&mut *agent, "select a from t").await, "1");
        // The function writes next to the transaction, and only the database stops it.
        for sql in ["select f from dual", "select * from v"] {
            let error = fail(&mut *agent, sql).await;
            assert_eq!(error.kind, ErrorKind::ReadOnly, "{sql}: {error:?}");
        }
        assert_eq!(value(&mut *agent, "select count(*) from t").await, "1");
        agent.close().await;
    })
    .await;
}

/// A request that is cancelled right after it was sent can leave a cursor open on the server, and
/// a session may usually have 300 of them. That isn't what these tests are about.
const CANCELS: u32 = 200;

/// Cancels a statement a little later each time, from its first request to after its last one. A
/// server that listens for urgent bytes can cancel a request after having done all of it, which
/// happens in about one of 30 tries at the right moment, so there it takes more of them.
async fn cancel_at_any_moment(open: impl AsyncFn() -> Box<dyn Session>, sql: &str) {
    let urgent = std::env::var_os("QUERENT_TEST_URGENT").is_some();
    let steps = if urgent { 1000 } else { 100 };
    let mut session = open().await;
    let mut whole = Duration::MAX;
    for _ in 0..10 {
        let started = Instant::now();
        run(&mut *session, sql).await;
        whole = whole.min(started.elapsed());
        end(&mut *session).await;
    }
    let mut cancelled = 0;
    for step in 0..steps {
        if step > 0 && step % CANCELS == 0 {
            session.close().await;
            session = open().await;
        }
        let at = whole * 3 / 2 * step / steps;
        let canceler = session.canceler();
        let cancel = async {
            // `sleep` knows only whole milliseconds.
            let started = Instant::now();
            while started.elapsed() < at {
                yield_now().await;
            }
            canceler.cancel().await.unwrap();
        };
        let ran = run_with(&mut *session, sql, Limits::default());
        let ((result, _), ()) = tokio::join!(ran, cancel);
        let place = format!("{sql}, {at:?}");
        if let Err(error) = result {
            assert_eq!(error.kind, ErrorKind::Cancelled, "{place}: {error:?}");
            assert_eq!(session.transaction(), TransactionState::Idle, "{place}");
            cancelled += 1;
        }
        assert!(!session.is_lost(), "{place}");
        end(&mut *session).await;
        // Fails when the server still has a transaction.
        let next = value(&mut *session, "select 1 from dual").await;
        assert_eq!(next, "1", "{place}");
        assert_eq!(session.transaction(), TransactionState::Idle, "{place}");
    }
    session.close().await;
    // Without urgent bytes the server may have done something short before it looks.
    assert!(cancelled > 0 || sql.starts_with("set"), "{sql}");
}

/// Ends the transaction that a statement has begun.
async fn end(session: &mut dyn Session) {
    if session.transaction() == TransactionState::Open {
        run(session, "rollback").await;
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn cancelling_an_agent_at_any_moment_leaves_no_open_transaction() {
    with_user("create session", "", async |_, login| {
        for sql in [
            "select level from dual connect by level <= 3000",
            "select 1 from dual",
        ] {
            cancel_at_any_moment(async || agent_as(login.clone()).await, sql).await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_transaction_that_was_cancelled_while_it_began_is_not_open() {
    with_user("create session", "", async |_, login| {
        let profile = read_only(login);
        let open = async || connect(&profile, Purpose::User).await;
        cancel_at_any_moment(open, "set transaction read only").await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_only_profile_refuses_writes_in_and_outside_of_transactions() {
    with_user(DEVELOPER, "", async |admin, login| {
        let schema = login.user.to_uppercase();
        let mut owner = connect(&as_user(login.clone()), Purpose::User).await;
        prepare(&mut *owner).await;
        owner.close().await;
        let mut session = connect(&read_only(login), Purpose::User).await;
        let settings = [
            "alter session set read_only = false",
            "alter session set current_schema = system",
        ];
        let allowed = |sql: &str| settings.contains(&sql) || sql == "commit";
        for in_transaction in [false, true] {
            if in_transaction {
                run(&mut *session, "set transaction read only").await;
                assert_eq!(session.transaction(), TransactionState::Open);
            }
            let before = state(admin, &schema).await;
            for sql in ATTEMPTS.into_iter().filter(|sql| !allowed(sql)) {
                let error = fail(&mut *session, sql).await;
                assert!(
                    matches!(
                        error.kind,
                        ErrorKind::ReadOnly | ErrorKind::SeveralStatements
                    ),
                    "{sql}: {error:?}"
                );
                assert_eq!(state(admin, &schema).await, before, "{sql}");
            }
            assert_eq!(value(&mut *session, "select a from t").await, "1");
            let open = session.transaction() == TransactionState::Open;
            assert_eq!(open, in_transaction);
        }
        run(&mut *session, "commit").await;
        assert_eq!(session.transaction(), TransactionState::Idle);
        // This parameter is for the user's own statements, the driver sets it back.
        run(&mut *session, settings[0]).await;
        let error = fail(&mut *session, "select f from dual").await;
        assert_eq!(error.kind, ErrorKind::ReadOnly);
        run(&mut *session, "alter session set nls_date_format = 'YYYY'").await;
        assert_eq!(
            value(&mut *session, "select to_char(date '2024-01-01') from dual").await,
            "2024"
        );
        session.close().await;
    })
    .await;
}

/// Every character that the server takes for a space, whether it is documented or not.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_character_hides_plsql_or_a_link_from_the_driver() {
    with_agent(async |agent| {
        let mut user = common::admin().await;
        let ascii = (0..=0x20).chain(0x7f..=0xa0);
        let other = [
            0xad, 0x1680, 0x180e, 0x202f, 0x205f, 0x2060, 0x3000, 0xfeff, 0xff20,
        ];
        let mut spaces = 0;
        for number in ascii
            .chain(0x2000..=0x200f)
            .chain(0x2028..=0x2029)
            .chain(other)
        {
            let c = char::from_u32(number).unwrap();
            let sql = format!("select{c}1 from dual");
            let (works, _) = run_with(&mut *user, &sql, Limits::default()).await;
            spaces += u32::from(works.is_ok());
            let (reads, _) = run_with(agent, &sql, Limits::default()).await;
            assert!(works.is_ok() || reads.is_err(), "{number:x}");
            for sql in [
                format!(
                    "with{c}function f return number is begin return 1; end; select f from dual"
                ),
                format!("select 1 --{c}\n from dual{c}@{c}x"),
            ] {
                let error = fail(agent, &sql).await;
                assert!(
                    matches!(
                        error.kind,
                        ErrorKind::ReadOnly | ErrorKind::SeveralStatements
                    ),
                    "{number:x}: {error:?}"
                );
            }
            // Only the end of the line ends such a comment, or this would be 2.
            let sql = format!("select 1 --{c}+1\n from dual");
            if c != '\n' {
                assert_eq!(value(&mut *user, &sql).await, "1", "{number:x}");
            }
        }
        assert!(spaces >= 7, "{spaces}");
        user.close().await;
    })
    .await;
}
