//! Plans in a session of the user, as the Neovim plugin asks for them: an open transaction stays as
//! it is, and nothing is kept of what a function writes while its statement is planned.
//! `querent explain` has a session of its own, see `explain.rs`.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use common::home::{Home, good};
use querent_core::{Cell, StatementClass, TransactionState};
use querent_protocol::{Client, ClientError, ClientKind, RpcError, code, methods::*};
use tokio::net::UnixStream;

const SERVERS: [(&str, &str, u16, &str); 6] = [
    ("postgres", "postgres", 54329, "querent"),
    ("mysql", "mysql", 33069, "querent"),
    ("mariadb", "mysql", 33079, "querent"),
    ("oracle", "oracle", 15219, "querent"),
    ("mysql-root", "mysql", 33069, "root"),
    ("mariadb-root", "mysql", 33079, "root"),
];

/// Whether `QUERENT_TEST_SKIP` doesn't leave this database out, as on GitHub, which has no Oracle.
fn is_there(connection: &str) -> bool {
    let skipped = std::env::var("QUERENT_TEST_SKIP").unwrap_or_default();
    !skipped.split(',').any(|skipped| skipped == connection)
}

/// A name of its own for what a test makes on a shared server.
fn unique() -> String {
    static LAST: AtomicU32 = AtomicU32::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let number = LAST.fetch_add(1, Ordering::Relaxed);
    format!("q6c3_{:x}_{number}", now.as_nanos() % (1 << 48))
}

fn add(home: &Home, name: &str, user: &str, password: &str, more: &str) {
    let server = name.split('-').next().unwrap();
    let (_, kind, port, _) = SERVERS.iter().find(|it| it.0 == server).unwrap();
    // The administrators of MySQL reach all databases.
    let database = match user {
        "root" => String::new(),
        _ => "database = \"querent\"\n".to_owned(),
    };
    good(&home.add(
        name,
        &format!(
            "kind = \"{kind}\"\nhost = \"127.0.0.1\"\nport = {port}\n{database}user = \"{user}\"\n\
             password = \"{password}\"\n{more}"
        ),
    ));
}

/// Connections to all databases, and to an empty file of SQLite.
fn home() -> Home {
    let home = Home::new("");
    for (name, _, _, user) in SERVERS {
        add(&home, name, user, "querent", "");
    }
    let file = home.path("lite.db");
    fs::write(&file, "").unwrap();
    good(&home.add(
        "sqlite",
        &format!("kind = \"sqlite\"\ndatabase = \"{}\"\n", file.display()),
    ));
    home
}

/// A statement for the end of the test, also when it fails. It has to be made before the client,
/// whose sessions hold locks until it goes.
struct Afterwards<'a>(&'a Home, &'static str, String);

impl Drop for Afterwards<'_> {
    fn drop(&mut self) {
        // The sessions need a moment until they are gone.
        for _ in 0..50 {
            let output = self.0.run(&["run", self.1, &self.2, "--yes"]);
            if output.status.success() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

async fn connect(home: &Home) -> Client {
    // This starts the engine.
    good(&home.run(&["connection", "list"]));
    let socket = home.path("state/engine.sock");
    let stream = UnixStream::connect(socket).await.unwrap();
    Client::initialize(stream, ClientKind::Editor)
        .await
        .unwrap()
}

struct Session<'a> {
    client: &'a Client,
    connection: &'a str,
    id: u64,
}

impl<'a> Session<'a> {
    async fn open(client: &'a Client, connection: &'a str) -> Self {
        let params = OpenParams {
            connection: connection.to_owned(),
        };
        let opened = client.request::<Open>(params).unwrap().await.unwrap();
        Self {
            client,
            connection,
            id: opened.session,
        }
    }

    async fn send(&self, params: RunParams) -> Result<RunResult, ClientError> {
        self.client.request::<Run>(params).unwrap().await
    }

    async fn run(&self, sql: &str) -> RunResult {
        let result = self.send(RunParams::new(self.id, sql)).await;
        result.unwrap_or_else(|error| panic!("{} {sql}: {error}", self.connection))
    }

    async fn count(&self, table: &str) -> String {
        let result = self.run(&format!("select count(*) from {table}")).await;
        let Cell::Text(count) = &result.rows[0][0] else {
            panic!("no count");
        };
        count.clone()
    }

    async fn asked(&self, sql: &str, how: PlanKind) -> ExplainResult {
        let params = ExplainParams {
            connection: self.connection.to_owned(),
            sql: sql.to_owned(),
            how,
        };
        self.client
            .request::<Explain>(params)
            .unwrap()
            .await
            .unwrap()
    }

    /// The plan of a statement, as it is only shown.
    async fn plan(&self, sql: &str) -> Result<RunResult, RpcError> {
        let text = self.asked(sql, PlanKind::Shown).await.text;
        let params = RunParams {
            plan: Some(PlanKind::Shown),
            ..RunParams::new(self.id, text)
        };
        self.send(params).await.map_err(|error| match error {
            ClientError::Rpc(error) => error,
            other => panic!("{other}"),
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_plan_leaves_the_transaction_of_the_user_as_it_is() {
    let home = home();
    let connections = ["postgres", "mysql", "mariadb", "sqlite", "oracle"];
    for connection in connections.into_iter().filter(|it| is_there(it)) {
        let table = unique();
        let _afterwards = Afterwards(&home, connection, format!("drop table {table}"));
        let client = connect(&home).await;
        let session = Session::open(&client, connection).await;
        let other = Session::open(&client, connection).await;
        session
            .run(&format!("create table {table} (id int primary key)"))
            .await;
        let statements = [
            format!("select * from {table} where id > 1"),
            format!("delete from {table} where id = 1"),
        ];
        for sql in &statements {
            let result = session.plan(sql).await.unwrap();
            assert_eq!(
                result.transaction,
                TransactionState::Idle,
                "{connection} {sql}"
            );
            let plan = result.plan.unwrap();
            assert_eq!(plan.note, None);
            let is_table = connection.starts_with("m");
            assert_eq!(plan.text.is_none(), is_table, "{connection} {sql}");
        }
        assert!(session.plan("select * from nowhere_6c3").await.is_err());
        // It still writes, and keeps that at once.
        session
            .run(&format!("insert into {table} values (1)"))
            .await;
        assert_eq!(other.count(&table).await, "1", "{connection}");

        let begin = match connection {
            "oracle" => "set transaction read write",
            _ => "begin",
        };
        session.run(begin).await;
        session
            .run(&format!("insert into {table} values (2)"))
            .await;
        for sql in &statements {
            let result = session.plan(sql).await.unwrap();
            assert_eq!(
                result.transaction,
                TransactionState::Open,
                "{connection} {sql}"
            );
        }
        // Not even a plan that fails ends it.
        assert!(session.plan("select * from nowhere_6c3").await.is_err());
        let result = session
            .run(&format!("insert into {table} values (3)"))
            .await;
        assert_eq!(result.transaction, TransactionState::Open, "{connection}");
        assert_eq!(session.count(&table).await, "3", "{connection}");
        assert_eq!(other.count(&table).await, "1", "{connection}");
        session.run("rollback").await;
        assert_eq!(session.count(&table).await, "1", "{connection}");
    }
}

/// PostgreSQL computes functions that say they are immutable while it plans, and those can lie.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_plan_in_postgres_cannot_write_through_a_function() {
    let home = home();
    let schema = unique();
    let _afterwards = Afterwards(&home, "postgres", format!("drop schema {schema} cascade"));
    let client = connect(&home).await;
    let session = Session::open(&client, "postgres").await;
    session.run(&format!("create schema {schema}")).await;
    session.run(&format!("set search_path = {schema}")).await;
    session.run("create table t (id int)").await;
    session.run("create table log (line text)").await;
    session
        .run(
            "create function w() returns int language plpgsql volatile as \
             $$ begin insert into log values ('written'); return 1; end $$",
        )
        .await;
    // The second one first tries to get out of what the plan is made in.
    for (name, first) in [
        ("plain", ""),
        (
            "sly",
            "perform set_config('transaction_read_only', 'off', true);",
        ),
    ] {
        session
            .run(&format!(
                "create function {name}() returns int language plpgsql immutable as \
                 $$ begin {first} return (select w()); end $$"
            ))
            .await;
        session
            .run(&format!(
                "create view v_{name} as select * from t where id = {name}()"
            ))
            .await;
    }
    for begin in [None, Some("begin")] {
        if let Some(begin) = begin {
            session.run(begin).await;
        }
        for name in ["plain", "sly"] {
            let error = session
                .plan(&format!("select * from v_{name}"))
                .await
                .unwrap_err();
            let is_refused = error.message.contains("read-only transaction")
                || error.message.contains("read-write mode must be set before");
            assert!(is_refused, "{begin:?} {name}: {error}");
            assert_eq!(session.count("log").await, "0", "{begin:?} {name}");
        }
        // Afterwards the session writes as before.
        session.run("insert into t values (1)").await;
    }
    session.run("commit").await;
    assert_eq!(session.count("t").await, "2");
    assert_eq!(session.count("log").await, "0");
}

/// MariaDB runs parts of a statement while it plans it, also functions that write.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn nothing_stays_of_what_a_function_writes_while_mysql_plans() {
    let home = home();
    for connection in ["mysql-root", "mariadb-root"] {
        let name = unique();
        let _afterwards = Afterwards(&home, connection, format!("drop database {name}"));
        let client = connect(&home).await;
        let session = Session::open(&client, connection).await;
        session.run(&format!("create database {name}")).await;
        session
            .run(&format!(
                "create table {name}.t (id int primary key, n int)"
            ))
            .await;
        session
            .run(&format!("create table {name}.log (n int)"))
            .await;
        session
            .run(&format!("insert into {name}.t values (1, 1)"))
            .await;
        session
            .run(&format!(
                "create function {name}.f() returns int deterministic modifies sql data begin \
                 insert into {name}.log values (1); return 1; end"
            ))
            .await;
        let query = format!("select * from (select {name}.f() as x) a");
        let change = format!("update {name}.t set n = {name}.f() where id = {name}.f()");
        let log = format!("{name}.log");
        // A query is planned where nothing can write, and the server may say so.
        if let Err(error) = session.plan(&query).await {
            let data = error.data.unwrap_or_default().to_string();
            assert!(data.contains("After `start transaction`"), "{data}");
        }
        session.plan(&change).await.unwrap();
        assert_eq!(session.count(&log).await, "0", "{connection}");
        session.run("start transaction").await;
        session
            .run(&format!("insert into {name}.t values (2, 2)"))
            .await;
        session.plan(&query).await.unwrap();
        let result = session.plan(&change).await.unwrap();
        assert_eq!(result.transaction, TransactionState::Open);
        session.run("commit").await;
        assert_eq!(session.count(&log).await, "0", "{connection}");
        let rows = format!("{name}.t where n in (1, 2)");
        assert_eq!(session.count(&rows).await, "2", "{connection}");
    }
}

/// Oracle runs SQL macros while it parses, so also while it explains.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_plan_in_oracle_cannot_write_through_a_macro() {
    let home = home();
    add(&home, "oracle-system", "system", "querent", "");
    let owner = unique();
    good(&home.run(&[
        "run",
        "oracle-system",
        &format!("create user {owner} identified by \"only-a-test\" quota unlimited on users"),
    ]));
    let _afterwards = Afterwards(&home, "oracle-system", format!("drop user {owner} cascade"));
    good(&home.run(&[
        "run",
        "oracle-system",
        &format!("grant create session, create table, create view, create procedure to {owner}"),
    ]));
    add(&home, "oracle-owner", &owner, "only-a-test", "");
    let client = connect(&home).await;
    let session = Session::open(&client, "oracle-owner").await;
    session.run("create table t (a number)").await;
    session.run("create table log (line varchar2(10))").await;
    session
        .run(
            "create function m return varchar2 sql_macro(scalar) is pragma autonomous_transaction; \
             begin insert into log values ('written'); commit; return '1'; end;",
        )
        .await;
    session
        .run("create view v as select * from t where a = m()")
        .await;
    // Making the view has run the macro already.
    let before = session.count("log").await;
    let _ = session.plan("select * from v").await;
    assert_eq!(session.count("log").await, before);
    session.run("insert into t values (1)").await;
    session.plan("delete from t").await.unwrap();
    assert_eq!(session.count("t").await, "1");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_session_of_oracle_that_its_user_has_made_read_only_stays_so() {
    let home = home();
    let table = unique();
    let _afterwards = Afterwards(&home, "oracle", format!("drop table {table}"));
    let client = connect(&home).await;
    let session = Session::open(&client, "oracle").await;
    session
        .run(&format!("create table {table} (a number)"))
        .await;
    let query = format!("select * from {table}");
    let write = || RunParams::new(session.id, format!("insert into {table} values (1)"));
    session.plan(&query).await.unwrap();
    session.send(write()).await.unwrap();
    session.run("alter session set read_only = true").await;
    session.plan(&query).await.unwrap();
    let Err(ClientError::Rpc(error)) = session.send(write()).await else {
        panic!("the plan has made the session read-write");
    };
    assert!(error.message.contains("read operations only"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_client_learns_what_a_plan_does_before_it_runs() {
    let home = home();
    add(
        &home,
        "postgres-live",
        "querent",
        "querent",
        "production = true\n",
    );
    add(
        &home,
        "mariadb-live",
        "querent",
        "querent",
        "production = true\n",
    );
    let client = connect(&home).await;
    let (shown, measured) = (PlanKind::Shown, PlanKind::Measured);
    for (connection, sql, how, text, class, doubtful) in [
        (
            "postgres-live",
            "delete from t",
            shown,
            "explain (costs on) delete from t",
            StatementClass::Read,
            false,
        ),
        (
            "postgres-live",
            "select f(1)",
            shown,
            "explain (costs on) select f(1)",
            StatementClass::Read,
            true,
        ),
        (
            "postgres-live",
            "select 1",
            measured,
            "explain (analyze, buffers) select 1",
            StatementClass::Read,
            false,
        ),
        (
            "postgres-live",
            "delete from t",
            measured,
            "explain (analyze, buffers) delete from t",
            StatementClass::Write,
            true,
        ),
        // For MySQL, `analyze` is a change of a table.
        (
            "mariadb-live",
            "select 1",
            measured,
            "analyze select 1",
            StatementClass::Read,
            true,
        ),
        (
            "oracle",
            "select 1 from dual",
            shown,
            "explain plan for select 1 from dual",
            StatementClass::Read,
            true,
        ),
    ]
    .into_iter()
    .filter(|(connection, ..)| is_there(connection))
    {
        let session = Session::open(&client, connection).await;
        let asked = session.asked(sql, how).await;
        assert_eq!(asked.text, text);
        assert_eq!((asked.class, asked.doubtful), (class, doubtful), "{text}");
        if doubtful && connection.ends_with("-live") {
            let params = RunParams {
                plan: Some(how),
                ..RunParams::new(session.id, text)
            };
            let Err(ClientError::Rpc(error)) = session.send(params).await else {
                panic!("{text} ran on production without a question");
            };
            assert_eq!(error.code, code::NEEDS_CONFIRMATION, "{text}");
        }
    }
    // Only what comes from `querent/explain` is run like a plan.
    let session = Session::open(&client, "postgres").await;
    let params = RunParams {
        plan: Some(shown),
        ..RunParams::new(session.id, "select 1")
    };
    let Err(ClientError::Rpc(error)) = session.send(params).await else {
        panic!("it ran");
    };
    assert!(error.message.contains("nothing was run"), "{error}");
    // What is measured has run.
    let asked = session.asked("select 1 as one", measured).await;
    let params = RunParams {
        plan: Some(measured),
        ..RunParams::new(session.id, asked.text)
    };
    let plan = session.send(params).await.unwrap().plan.unwrap();
    assert!(plan.text.unwrap().contains("actual time"));
    assert_eq!(plan.note.as_deref(), Some("The statement has run."));
}
