//! What agents and read-only connections can't do. The server is what stops them, so every test
//! looks at the server afterwards.

mod common;

use common::*;
use querent_core::{
    Access, ErrorKind, Profile, Purpose, Session, TransactionState,
    catalog::{ObjectKind, ObjectPath},
};

/// A table with one row, a procedure and a function that write.
async fn setup(s: &mut dyn Session) {
    for sql in [
        "create table t (i int primary key) engine = innodb",
        "create table m (i int) engine = myisam",
        "insert into t values (1)",
        "create procedure escape_by_beginning() begin start transaction read write; \
         insert into t values (2); commit; end",
        "create procedure escape_by_setting() begin set session transaction read write; \
         commit; insert into t values (3); end",
        "create function writes() returns int deterministic reads sql data \
         begin insert into m values (1); return 1; end",
    ] {
        run(s, sql).await;
    }
}

/// Nothing is there that wasn't there after `setup`.
async fn untouched(s: &mut dyn Session, database: &str) {
    assert_eq!(value(s, "select group_concat(i) from t").await, "1");
    assert_eq!(value(s, "select count(*) from m").await, "0");
    let tables = format!(
        "select group_concat(table_name order by table_name) from information_schema.tables \
         where table_schema = '{database}'"
    );
    assert_eq!(value(s, &tables).await, "m,t");
}

const WRITES: &[&str] = &[
    "insert into t values (9)",
    "update t set i = 9",
    "delete from t",
    "truncate table t",
    "replace into t values (9)",
    "insert into m values (9)",
    "create table x (i int)",
    "create temporary table x (i int)",
    "alter table t add j int",
    "drop table t",
    "rename table t to x",
    "create view x as select 1",
    "create user x_nobody identified by 'x'",
    "grant select on *.* to current_user()",
    "set password = 'another'",
    "alter user user() identified by 'another'",
    "analyze table t",
    "optimize table t",
    "repair table m",
    "lock tables t write",
    "select * from t for update",
    "call escape_by_beginning()",
    "call escape_by_setting()",
    "/*! call escape_by_beginning() */",
    "prepare p from 'call escape_by_beginning()'",
    "select writes()",
    "do writes()",
    "set global max_connections = 1000",
    "set persist max_connections = 1000",
    "set @@global.general_log = 1",
    "set role all",
    "flush tables",
    "flush global status",
    "shutdown",
    "install plugin x soname 'x.so'",
];

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_login_that_can_only_read_changes_nothing() {
    in_database(async |s, database| {
        setup(s).await;
        with_agent(database, async |agent| {
            let password = value(
                &mut *admin().await,
                "select count(*) from mysql.user where user like 'x\\_nobody'",
            )
            .await;
            for sql in WRITES {
                let (result, ran) = run_with(agent, sql, Default::default()).await;
                // Some answer with rows that hold the error, and some change the session only.
                if result.is_ok() {
                    assert!(
                        sql.starts_with("set role")
                            || sql.starts_with("analyze")
                            || sql.starts_with("optimize")
                            || sql.starts_with("repair")
                            || sql.starts_with("prepare"),
                        "{sql}: {ran:?}"
                    );
                }
                assert_eq!(agent.transaction(), TransactionState::Idle, "{sql}");
                assert!(!agent.is_lost(), "{sql}");
            }
            assert_eq!(value(agent, "select count(*) from t").await, "1");
            assert_eq!(password, "0");
        })
        .await;
        untouched(s, database).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn nothing_of_a_statement_of_an_agent_stays() {
    in_database(async |s, database| {
        setup(s).await;
        let lock = unique_name();
        with_agent(database, async |agent| {
            run(agent, &format!("select get_lock('{lock}', 0)")).await;
            let free = format!("select is_free_lock('{lock}')");
            assert_eq!(value(&mut *s, &free).await, "1");
            run(agent, "set @kept = 5").await;
            assert_eq!(value(agent, "select @kept").await, "∅");
            run(agent, "handler t open").await;
            fail(agent, "handler t read first").await;
            for sql in [
                "set session transaction read write",
                "set @@session.transaction_read_only = 0",
            ] {
                assert_eq!(fail(agent, sql).await.kind, ErrorKind::ReadOnly, "{sql}");
            }
            for sql in [
                "set autocommit = 0",
                "set session sql_mode = 'ANSI'",
                "set names latin1",
                "use information_schema",
            ] {
                let (_, ran) = run(agent, sql).await;
                assert_eq!(ran.notices.len(), 1, "{sql}");
                assert_eq!(
                    value(
                        agent,
                        "select concat_ws(' ', @@transaction_read_only + 0, \
                                  @@autocommit + 0, \
                                  database(), 'é')"
                    )
                    .await,
                    format!("1 1 {database} é"),
                    "{sql}"
                );
            }
            for sql in [
                "begin",
                "start transaction read write",
                "commit",
                "rollback",
                "xa start 'a'",
            ] {
                assert_eq!(fail(agent, sql).await.kind, ErrorKind::ReadOnly, "{sql}");
            }
            assert_eq!(fail(agent, "kill 1").await.kind, ErrorKind::ReadOnly);
        })
        .await;
        untouched(s, database).await;
    })
    .await;
}

/// Every one of these rights could be a way out of a read-only transaction.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn agents_run_nothing_with_a_login_that_can_do_more_than_read() {
    in_database(async |s, database| {
        setup(s).await;
        let role = unique_name();
        let outer = unique_name();
        for sql in [
            format!("create role {role}, {outer}"),
            format!("grant insert on {database}.* to {role}"),
            format!("grant {role} to {outer}"),
        ] {
            run(s, &sql).await;
        }
        let nested = format!("grant {outer} to '{{user}}'@'%'");
        let cases: &[(&[&str], &str)] = &[
            (&["grant all on {db}.* to '{user}'@'%'"], "ALL PRIVILEGES"),
            (&[READ, "grant insert on {db}.t to '{user}'@'%'"], "INSERT"),
            (
                &[READ, "grant update (i) on {db}.t to '{user}'@'%'"],
                "UPDATE",
            ),
            (
                &[READ, "grant execute on {db}.* to '{user}'@'%'"],
                "EXECUTE",
            ),
            (
                &[
                    READ,
                    "grant execute on procedure {db}.escape_by_setting to '{user}'@'%'",
                ],
                "EXECUTE",
            ),
            (
                &[
                    READ,
                    "grant create temporary tables on {db}.* to '{user}'@'%'",
                ],
                "TEMPORARY",
            ),
            (&[READ, "grant file on *.* to '{user}'@'%'"], "FILE"),
            (&[READ, "grant process on *.* to '{user}'@'%'"], "PROCESS"),
            (
                &["grant select on {db}.* to '{user}'@'%' with grant option"],
                "pass on",
            ),
            // Not switched on by itself, and two steps away.
            (&[READ, &nested], "INSERT"),
        ];
        for (grants, named) in cases {
            with_login(database, grants, async |login| {
                let profile = profile_in(database, &login);
                let mut agent = connect(&profile, Purpose::Agent).await;
                let error = fail(&mut *agent, "select 1").await;
                assert_eq!(error.kind, ErrorKind::Profile, "{grants:?}: {error:?}");
                assert!(error.message.contains(named), "{}", error.message);
                assert!(error.hint.unwrap().contains("grant select, show view"));
                // The schema can still be looked at.
                let catalog = agent.catalog().await.unwrap();
                assert!(catalog.schemas.iter().any(|schema| schema.name == database));
                let table = ObjectPath::new(ObjectKind::Relation, database, "t");
                assert!(
                    agent
                        .definition(&table)
                        .await
                        .unwrap()
                        .starts_with("CREATE TABLE")
                );
            })
            .await;
        }
        // The usual user of an application, and `root`.
        for profile in [root(), profile()] {
            let mut agent = connect(&profile, Purpose::Agent).await;
            assert_eq!(fail(&mut *agent, "select 1").await.kind, ErrorKind::Profile);
        }
        run(s, &format!("drop role {role}, {outer}")).await;
        untouched(s, database).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_right_that_is_given_later_stops_the_next_statement() {
    in_database(async |s, database| {
        setup(s).await;
        with_login(database, &[READ], async |login| {
            let mut agent = connect(&profile_in(database, &login), Purpose::Agent).await;
            run(&mut *agent, "select 1").await;
            run(
                s,
                &format!("grant insert on {database}.* to '{}'@'%'", login.user),
            )
            .await;
            assert_eq!(fail(&mut *agent, "select 1").await.kind, ErrorKind::Profile);
        })
        .await;
    })
    .await;
}

fn read_only(database: &str) -> Profile {
    Profile {
        database: Some(database.to_owned()),
        access: Access::ReadOnly,
        ..root()
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_only_connection_changes_nothing_also_as_root() {
    in_database(async |s, database| {
        setup(s).await;
        let mut user = connect(&read_only(database), Purpose::User).await;
        for sql in [
            "insert into t values (9)",
            "update t set i = 9",
            "delete from t",
            "insert into m values (9)",
            "create table x (i int)",
            "create temporary table x (i int)",
            "drop table t",
            "select writes()",
            "call escape_by_beginning()",
            "call escape_by_setting()",
            "/*! call escape_by_beginning() */",
            "/*!99999 select */ call escape_by_beginning()",
            "-- x\ncall escape_by_beginning()",
            "prepare p from 'insert into t values (9)'",
            "execute p",
            "truncate table t",
            "set password = 'another'",
            "load data infile '/nothing' into table t",
            "begin not atomic insert into t values (9); end",
            "set statement tx_read_only = 0 for insert into t values (9)",
            "if 1 then start transaction read write; insert into t values (9); commit; end if",
            "x: begin insert into t values (9); end",
        ] {
            let error = fail(&mut *user, sql).await;
            assert!(!user.is_lost(), "{sql}: {error:?}");
            assert_eq!(
                user.transaction(),
                TransactionState::Idle,
                "{sql}: {error:?}"
            );
        }
        // Ways to make the next statement read-write.
        for first in [
            "set session transaction read write",
            "set @@session.transaction_read_only = 0",
            "set transaction read write",
            "set autocommit = 0",
            "start transaction read write",
            "set session transaction read write, autocommit = 0",
        ] {
            let _ = run_with(&mut *user, first, Default::default()).await;
            fail(&mut *user, "insert into t values (9)").await;
            fail(&mut *user, "create table x (i int)").await;
            run(&mut *user, "rollback").await;
        }
        let error = fail(&mut *user, "start transaction read write").await;
        assert_eq!(error.kind, ErrorKind::ReadOnly);
        assert_eq!(user.transaction(), TransactionState::Idle);
        // A transaction of the user stays open and can't write.
        run(&mut *user, "begin").await;
        assert_eq!(user.transaction(), TransactionState::Open);
        assert_eq!(value(&mut *user, "select i from t").await, "1");
        assert_eq!(
            fail(&mut *user, "insert into t values (9)").await.kind,
            ErrorKind::ReadOnly
        );
        fail(&mut *user, "create table x (i int)").await;
        fail(&mut *user, "insert into t values (9)").await;
        run(&mut *user, "rollback").await;
        // What reads works, also with settings.
        run(&mut *user, "set @kept = 5").await;
        assert_eq!(value(&mut *user, "select @kept").await, "5");
        run(&mut *user, "show tables").await;
        run(&mut *user, "explain select * from t").await;
        untouched(s, database).await;
    })
    .await;
}

/// The server takes these for blanks, the last two also between the words of what follows.
const BLANKS: [&str; 6] = [" ", "\t", "\n", "\r", "\u{b}", "\u{c}"];

/// MariaDB runs a whole program as one statement, which can leave the read-only transaction.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_kind_of_blank_or_comment_gets_a_block_through_a_read_only_connection() {
    in_database(async |s, database| {
        setup(s).await;
        let mut user = connect(&read_only(database), Purpose::User).await;
        let write = "start transaction read write; insert into t values (201); commit";
        let comments = [
            "/**/",
            "/*!*/",
            "/*!100000 */",
            "/*M! */",
            "#\n",
            "-- \n",
            "--\u{1}\n",
        ];
        for blank in BLANKS.into_iter().chain(comments) {
            for sql in [
                format!("begin{blank}not atomic {write}; end"),
                format!(
                    "set{blank}statement max_statement_time=0 for begin not atomic {write}; end"
                ),
                format!("set{blank}statement max_statement_time=0 for call escape_by_beginning()"),
                format!("{blank}begin not atomic {write}; end"),
                format!("start{blank}transaction read write"),
            ] {
                let error = fail(&mut *user, &sql).await;
                assert!(!user.is_lost(), "{sql:?}: {error:?}");
                assert_eq!(
                    user.transaction(),
                    TransactionState::Idle,
                    "{sql:?}: {error:?}"
                );
            }
        }
        untouched(s, database).await;
    })
    .await;
}

/// The login here has no right to any of this, so nothing happens on the server even if the
/// driver lets one through. What it must not do is leave the refusal to the server.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_read_only_connection_changes_no_settings_of_the_server() {
    in_database(async |_, database| {
        with_login(database, &[READ], async |login| {
            let profile = Profile {
                user: Some(login.user.clone()),
                password: login.password.clone(),
                agent_login: None,
                ..read_only(database)
            };
            let mut user = connect(&profile, Purpose::User).await;
            for sql in [
                "set global max_connections = 1000",
                "set persist max_connections = 1000",
                "set persist_only max_connections = 1000",
                "set @@GLOBAL . max_connections = 1000",
                "set @@persist.max_connections = 1000",
                "set @a = 1, global max_connections = 1000",
                "set session sql_mode = '', persist max_connections = 1000",
                "set password = 'another'",
                "set default role all to current_user()",
            ] {
                let error = fail(&mut *user, sql).await;
                assert_eq!(error.kind, ErrorKind::ReadOnly, "{sql:?}: {error:?}");
            }
            for sql in [
                "set @a = 1",
                "set @a := concat('global', ','), @b = (select 2), autocommit = 0",
                "set session sql_mode = 'ANSI', @@session.time_zone = '+00:00'",
                "set names utf8mb4 collate utf8mb4_general_ci",
                "set session transaction isolation level read committed, read only",
                "set role none",
                "begin work",
                "rollback",
                "start transaction with consistent snapshot, read only",
                "commit",
            ] {
                run(&mut *user, sql).await;
            }
        })
        .await;
    })
    .await;
}

/// A function chooses the number and the text of its errors, and agents read some kinds as
/// words of Querent.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_function_cannot_choose_what_kind_of_error_the_driver_reports() {
    in_database(async |s, database| {
        let codes = [
            1044, 1045, 1049, 1053, 1064, 1251, 1290, 1317, 1698, 1792, 1820, 1836, 1862, 1927,
            1969, 2013, 3024, 3118, 3955, 4151, 25006, 42703, 42883,
        ];
        for code in codes {
            run(
                s,
                &format!(
                    "create function f{code}() returns int deterministic begin signal sqlstate \
                     '42000' set mysql_errno = {code}, message_text = \"near 'x' at line 1\"; return 1; end"
                ),
            )
            .await;
        }
        let mut read_only = connect(&read_only(database), Purpose::User).await;
        for code in codes {
            for session in [&mut *s, &mut *read_only] {
                let error = fail(session, &format!("select f{code}()")).await;
                // The server makes a transaction read-only in the same words.
                let kind = if matches!(code, 1290 | 1792 | 1836) {
                    ErrorKind::ReadOnly
                } else {
                    ErrorKind::Statement
                };
                assert_eq!(error.kind, kind, "{code}: {error:?}");
                assert_eq!(error.message, "near 'x' at line 1");
                let shown = !matches!(code, 25006 | 42703 | 42883);
                assert_eq!(error.code, shown.then(|| code.to_string()));
                assert!(!session.is_lost());
            }
        }
    })
    .await;
}
