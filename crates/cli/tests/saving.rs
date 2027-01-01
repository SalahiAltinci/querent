//! Changes the rows of results in all databases, as the Neovim plugin does.
#![allow(clippy::unwrap_used)]

mod common;

use std::{fs, io::Write, process::Command, process::Stdio};

use querent_core::{Cell, NewValue, Origin, Row, RowChange, Theirs, TransactionState, Unset};
use querent_protocol::{Client, ClientError, ClientKind, RpcError, code, methods::*};
use tempfile::TempDir;
use tokio::net::UnixStream;

const KINDS: [&str; 5] = ["postgres", "mysql", "mariadb", "sqlite", "oracle"];

/// Whether `QUERENT_TEST_SKIP` doesn't leave this database out. Only the workflow on GitHub sets it,
/// which has no Oracle.
fn is_there(kind: &str) -> bool {
    let skipped = std::env::var("QUERENT_TEST_SKIP").unwrap_or_default();
    !skipped.split(',').any(|skipped| skipped == kind)
}

fn kinds() -> impl Iterator<Item = &'static str> {
    KINDS.into_iter().filter(|kind| is_there(kind))
}

/// An engine with a connection to each database, and tables that only this test has.
struct Home {
    folder: TempDir,
    client: Client,
    tail: String,
}

impl Home {
    async fn new() -> Self {
        // The path of a socket is short.
        let folder = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let path = |name: &str| folder.path().join(name);
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
            .arg(path("key"))
            .status();
        assert!(made.unwrap().success());
        fs::write(path("lite.db"), "").unwrap();
        let person = |arguments: &[&str]| {
            let mut command = Command::new(common::person());
            command
                .args(arguments)
                .env("QUERENT_STATE_DIR", path("s"))
                .env("QUERENT_CONFIG_DIR", path("c"))
                .env("QUERENT_SSH_KEY", path("key"))
                .env_remove("QUERENT_SOCKET")
                .env_remove("QUERENT_DEMO")
                .env_remove("SSH_AUTH_SOCK")
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            command
        };
        for (name, kind, port) in [
            ("postgres", "postgres", 54329),
            ("mysql", "mysql", 33069),
            ("mariadb", "mysql", 33079),
            ("oracle", "oracle", 15219),
            ("sqlite", "sqlite", 0),
        ] {
            let mut lines = format!("kind = \"{kind}\"\n");
            if kind == "sqlite" {
                lines.push_str(&format!("database = \"{}\"\n", path("lite.db").display()));
            } else {
                lines.push_str(&format!(
                    "host = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
                     user = \"querent\"\npassword = \"querent\"\n"
                ));
            }
            for (name, more) in [
                (name.to_owned(), ""),
                (format!("{name}-live"), "production = true\n"),
                (format!("{name}-read"), "access = \"read-only\"\n"),
            ] {
                let mut add = person(&["connection", "add", &name, "--stdin"])
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                let text = format!("{lines}{more}");
                add.stdin
                    .take()
                    .unwrap()
                    .write_all(text.as_bytes())
                    .unwrap();
                assert!(add.wait().unwrap().success());
            }
        }
        // Any command starts the engine.
        assert!(person(&["connection", "list"]).status().unwrap().success());
        let stream = UnixStream::connect(path("s/engine.sock")).await.unwrap();
        let client = Client::initialize(stream, ClientKind::Editor)
            .await
            .unwrap();
        let tail = folder.path().file_name().unwrap().to_string_lossy();
        let tail = tail.trim_start_matches(".tmp").to_lowercase();
        Self {
            client,
            tail,
            folder,
        }
    }

    fn add(&self, name: &str, lines: &str) {
        let path = |name: &str| self.folder.path().join(name);
        let mut add = Command::new(common::person())
            .args(["connection", "add", name, "--stdin"])
            .env("QUERENT_STATE_DIR", path("s"))
            .env("QUERENT_CONFIG_DIR", path("c"))
            .env("QUERENT_SSH_KEY", path("key"))
            .env_remove("QUERENT_SOCKET")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = add.stdin.take().unwrap();
        stdin.write_all(lines.as_bytes()).unwrap();
        drop(stdin);
        assert!(add.wait().unwrap().success());
    }

    async fn open(&self, connection: &str) -> Shop<'_> {
        let params = OpenParams {
            connection: connection.to_owned(),
        };
        let opened = self.client.request::<Open>(params).unwrap().await.unwrap();
        let first = connection.split('-').next();
        Shop {
            home: self,
            connection: connection.to_owned(),
            kind: KINDS.into_iter().find(|kind| Some(*kind) == first).unwrap(),
            session: opened.session,
            version: opened.version,
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = Command::new(common::person())
            .arg("stop")
            .env("QUERENT_STATE_DIR", self.folder.path().join("s"))
            .env("QUERENT_CONFIG_DIR", self.folder.path().join("c"))
            .env("QUERENT_SSH_KEY", self.folder.path().join("key"))
            .env_remove("QUERENT_SOCKET")
            .stdout(Stdio::null())
            .status();
    }
}

/// A session.
struct Shop<'h> {
    home: &'h Home,
    connection: String,
    kind: &'static str,
    session: u64,
    version: ProfileVersion,
}

fn rpc<T: std::fmt::Debug>(result: Result<T, ClientError>) -> RpcError {
    match result.unwrap_err() {
        ClientError::Rpc(error) => error,
        other => panic!("{other}"),
    }
}

impl Shop<'_> {
    fn table(&self, name: &str) -> String {
        format!("q6b_{name}_{}", self.home.tail)
    }

    async fn try_run(&self, sql: &str) -> Result<RunResult, ClientError> {
        let params = RunParams {
            confirmed: true,
            ..RunParams::new(self.session, sql)
        };
        self.home.client.request::<Run>(params).unwrap().await
    }

    async fn run(&self, sql: &str) -> RunResult {
        let result = self.try_run(sql).await;
        result.unwrap_or_else(|error| panic!("{}: {sql}: {error}", self.connection))
    }

    async fn rows(&self, sql: &str) -> Vec<Vec<String>> {
        texts(&self.run(sql).await.rows)
    }

    async fn origin(&self, result: u64) -> Origin {
        let params = OriginParams { result, hold: true };
        let asked = self.home.client.request::<GetOrigin>(params);
        asked.unwrap().await.unwrap()
    }

    async fn changes(&self, result: u64, changes: &[RowChange]) -> ChangesResult {
        let params = ChangesParams {
            result,
            changes: changes.to_vec(),
        };
        let asked = self.home.client.request::<Changes>(params);
        asked.unwrap().await.unwrap()
    }

    async fn save_as(
        &self,
        result: u64,
        changes: &[RowChange],
        edit: impl FnOnce(&mut SaveParams),
    ) -> Result<SaveResult, ClientError> {
        let planned = self.changes(result, changes).await;
        assert_eq!(planned.problems, [], "{}", self.connection);
        let mut params = SaveParams {
            session: self.session,
            result,
            changes: changes.to_vec(),
            statements: planned.statements.into_iter().map(|one| one.text).collect(),
            confirmed: false,
            any_settings: false,
            connection: self.connection.clone(),
            version: self.version,
        };
        edit(&mut params);
        self.home.client.request::<Save>(params).unwrap().await
    }

    async fn save(&self, result: u64, changes: &[RowChange]) -> SaveResult {
        self.save_as(result, changes, |_| {}).await.unwrap()
    }

    /// `customers` with the names Ada, Eva and Bo.
    async fn fill(&self) -> String {
        let table = self.table("c");
        let _ = self.try_run(&format!("drop table {table}")).await;
        let (key, text, number) = match self.kind {
            "oracle" => ("number", "varchar2(20)", "number"),
            "sqlite" => ("integer", "text", "int"),
            _ => ("int", "varchar(20)", "int"),
        };
        self.run(&format!(
            "create table {table} (id {key} primary key, name {text}, points {number})"
        ))
        .await;
        for (id, name) in [(1, "Ada"), (2, "Eva"), (3, "Bo")] {
            self.run(&format!(
                "insert into {table} values ({id}, '{name}', {id}0)"
            ))
            .await;
        }
        table
    }

    fn begin(&self) -> &'static str {
        match self.kind {
            "oracle" => "set transaction read write",
            "mysql" | "mariadb" => "start transaction",
            _ => "begin",
        }
    }
}

/// `<null>` for a null.
fn texts(rows: &[Row]) -> Vec<Vec<String>> {
    let text = |cell: &Cell| cell.as_str().unwrap_or("<null>").to_owned();
    rows.iter()
        .map(|row| row.iter().map(text).collect())
        .collect()
}

fn values(list: &[(usize, Option<&str>)]) -> Vec<NewValue> {
    list.iter()
        .map(|(column, value)| NewValue {
            column: *column,
            value: value.map(str::to_owned),
        })
        .collect()
}

fn update(row: usize, list: &[(usize, Option<&str>)]) -> RowChange {
    RowChange::Update {
        row,
        values: values(list),
    }
}

fn insert(list: &[(usize, Option<&str>)]) -> RowChange {
    RowChange::Insert {
        values: values(list),
    }
}

/// The type of a column, whether it can be a key, and two values as a result shows them.
type Sample = (&'static str, bool, [&'static str; 2]);

fn samples(kind: &str) -> Vec<Sample> {
    match kind {
        "postgres" => vec![
            ("smallint", true, ["-3", "7"]),
            ("bigint", true, ["9223372036854775807", "0"]),
            (
                "numeric(30,10)",
                true,
                ["12345678901234567890.0000000001", "-1.5000000000"],
            ),
            ("real", false, ["0.1", "1e+20"]),
            ("double precision", false, ["0.30000000000000004", "NaN"]),
            ("text", true, ["it's \\ \"x\"\n\tü😀 $1 :id ? --", ""]),
            ("varchar(20)", true, [" a ", "null"]),
            ("char(5)", true, ["ab   ", "abcde"]),
            ("boolean", true, ["t", "f"]),
            ("date", true, ["2024-02-29", "0044-03-15"]),
            (
                "timestamp",
                true,
                ["2024-02-29 23:59:59.123456", "2024-01-01 00:00:00"],
            ),
            (
                "timestamptz",
                true,
                ["2024-02-29 23:59:59.123456+00", "2024-01-01 00:00:00+00"],
            ),
            ("time", true, ["23:59:59.5", "00:00:00"]),
            ("timetz", false, ["23:59:59+02", "00:00:00-05"]),
            ("interval", false, ["1 mon 2 days 03:04:05", "-00:00:01"]),
            (
                "uuid",
                true,
                [
                    "11111111-2222-3333-4444-555555555555",
                    "00000000-0000-0000-0000-000000000000",
                ],
            ),
            ("bytea", true, ["\\x00ff27", "\\x"]),
            ("json", false, ["{\"b\": 1,  \"a\": \"x\\\"y\"}", "[]"]),
            ("jsonb", false, ["{\"a\": \"x\\\"y\"}", "null"]),
            ("int[]", false, ["{1,NULL,3}", "{}"]),
            ("text[]", false, ["{\"a,b\",it's,\"\\\\\"}", "{NULL}"]),
            ("inet", false, ["10.0.0.0/8", "::1"]),
            ("point", false, ["(1,2.5)", "(0,0)"]),
            ("int4range", false, ["[1,5)", "empty"]),
            ("money", false, ["$1,234.50", "-$1.00"]),
            ("xml", false, ["<a>1</a>", "<b/>"]),
            ("bit(4)", false, ["0101", "1111"]),
            ("tsvector", false, ["'a' 'b'", "'c':1"]),
        ],
        "sqlite" => vec![
            ("int", true, ["-3", "9223372036854775807"]),
            ("text", true, ["it's \\ \"x\"\n\tü😀 $1 :id ? --", "007"]),
            ("varchar(20)", true, [" a ", ""]),
            ("numeric", false, ["1.5", "7"]),
            ("real", false, ["0.1", "7.0"]),
            ("date", true, ["2024-02-29", "2024-01-01"]),
            ("blob", true, ["X'00FF27'", "X''"]),
            ("json", false, ["{\"a\": \"x\\\"y\"}", "[1]"]),
        ],
        "oracle" => vec![
            ("number", true, ["-12345678901234567890.123456789", "7"]),
            ("number(10,2)", true, ["0.5", "-1"]),
            ("float", true, ["1.5", "100"]),
            ("binary_double", false, ["0.30000000000000004", "1e20"]),
            ("binary_float", false, ["0.1", "Nan"]),
            (
                "varchar2(60)",
                true,
                ["it's \\ \"x\"\n/\n\tü😀 $1 :id ? --", "&x"],
            ),
            ("nvarchar2(20)", true, ["ü😀", "a"]),
            ("char(5)", true, ["ab   ", "abcde"]),
            ("clob", false, ["it's\n/\nlong", "b"]),
            ("nclob", false, ["ü😀", "b"]),
            ("date", true, ["2024-02-29 23:59:59", "0044-03-15 00:00:00"]),
            (
                "timestamp",
                true,
                ["2024-02-29 23:59:59.123456", "2024-01-01 00:00:00.000000"],
            ),
            (
                "timestamp with time zone",
                false,
                [
                    "2024-02-29 23:59:59.123456 +02:00",
                    "2024-01-01 00:00:00.000000 -05:30",
                ],
            ),
            (
                "interval day to second",
                false,
                ["+01 02:03:04.500000", "-00 00:00:01.000000"],
            ),
            ("interval year to month", false, ["+01-02", "-03-00"]),
            ("raw(10)", true, ["00FF27", "AA"]),
            ("boolean", true, ["TRUE", "FALSE"]),
            ("json", false, ["{\"a\":\"x\\\"y\"}", "[1,2]"]),
        ],
        _ => vec![
            ("tinyint", true, ["-3", "7"]),
            ("bigint unsigned", true, ["18446744073709551615", "0"]),
            (
                "decimal(30,10)",
                true,
                ["12345678901234567890.0000000001", "-1.5000000000"],
            ),
            ("float", false, ["0.1", "1e20"]),
            ("double", false, ["0.30000000000000004", "-1.5"]),
            (
                "varchar(60)",
                true,
                ["it's \\ \"x\"\n\tü😀 $1 :id ? --", ""],
            ),
            ("char(5)", true, ["ab", "abcde"]),
            ("text", false, ["it's \\", "b"]),
            ("enum('a','it''s')", true, ["it's", "a"]),
            ("set('a','b')", true, ["a,b", ""]),
            ("date", true, ["2024-02-29", "1000-01-01"]),
            (
                "datetime(6)",
                true,
                ["2024-02-29 23:59:59.123456", "2024-01-01 00:00:00.000000"],
            ),
            (
                "timestamp",
                false,
                ["2024-02-29 23:59:59", "2024-01-01 00:00:00"],
            ),
            ("time", true, ["-23:59:59", "100:00:00"]),
            ("year", true, ["2024", "1999"]),
            ("varbinary(10)", true, ["0x00FF27", "0x"]),
            ("binary(2)", true, ["0x00FF", "0x2727"]),
            ("blob", false, ["0x00FF27", "0x27"]),
            ("bit(10)", false, ["0x0205", "0x0001"]),
            ("json", false, ["{\"a\": \"x\\\"y\"}", "[]"]),
        ],
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn values_of_every_type_come_back_as_they_were_saved() {
    let home = Home::new().await;
    for kind in kinds() {
        let (shop, other) = (home.open(kind).await, home.open(kind).await);
        let table = shop.table("t");
        let samples = samples(kind);
        let key = if kind == "sqlite" { "integer" } else { "int" };
        let columns: Vec<String> = samples
            .iter()
            .enumerate()
            .map(|(at, (type_name, ..))| format!("c{at} {type_name}"))
            .collect();
        shop.run(&format!(
            "create table {table} (id {key} primary key, {})",
            columns.join(", ")
        ))
        .await;
        shop.run(&format!("insert into {table} (id) values (1)"))
            .await;
        let select = format!("select * from {table}");
        let mut result = shop.run(&select).await.result.unwrap();
        let mut old = vec![None; samples.len()];
        // From null to one, to the other, back to null, all in one statement.
        for turn in [0, 1, 2] {
            let new: Vec<Option<&str>> = samples
                .iter()
                .map(|(.., values)| values.get(turn).copied())
                .collect();
            let list: Vec<_> = (1..).zip(new.iter().copied()).collect();
            let changes = [update(0, &list)];
            let texts_of = shop.changes(result, &changes).await.statements;
            let saved = shop.save(result, &changes).await;
            let sql = &texts_of[0].text;
            assert_eq!(
                saved.outcome,
                SaveOutcome::Saved,
                "{kind}: {saved:?}\n{sql}"
            );
            assert!(!saved.incomplete);
            let there = other.rows(&select).await;
            assert_eq!(texts(&saved.rows), there, "{kind}");
            for (at, (type_name, ..)) in samples.iter().enumerate() {
                // Oracle doesn't tell an empty text from null.
                let wanted = new[at].unwrap_or("<null>");
                // Some numbers have several ways to be written.
                let got = &there[0][at + 1];
                let same =
                    got == wanted || wanted.parse::<f64>().is_ok_and(|n| got.parse() == Ok(n));
                assert!(same, "{kind} {type_name}: {got:?} instead of {wanted:?}");
            }
            old = new;
            result = saved.result.unwrap();
        }
        assert!(old.iter().all(Option::is_none));
        shop.run(&format!("drop table {table}")).await;

        // The same types as the key.
        for (at, (type_name, is_key, values)) in samples.iter().enumerate() {
            let table = shop.table(&format!("k{at}"));
            let made = shop
                .try_run(&format!(
                    "create table {table} (k {type_name} not null primary key, name varchar(20))"
                ))
                .await;
            if made.is_err() {
                assert!(!is_key, "{kind} {type_name}: {made:?}");
                continue;
            }
            let select = format!("select * from {table}");
            let result = shop.run(&select).await.result.unwrap();
            let origin = shop.origin(result).await;
            assert_eq!(
                origin.table.is_some(),
                *is_key || (kind == "sqlite" && *type_name != "real"),
                "{kind} {type_name}: {origin:?}"
            );
            if *is_key {
                let changes = values.map(|value| insert(&[(0, Some(value)), (1, Some("x"))]));
                let saved = shop.save(result, &changes).await;
                assert_eq!(
                    saved.outcome,
                    SaveOutcome::Saved,
                    "{kind} {type_name}: {saved:?}"
                );
                assert_eq!(saved.row_count, 2, "{kind} {type_name}: {saved:?}");
                let result = saved.result.unwrap();
                let changes = [update(0, &[(1, Some("y"))]), RowChange::Delete { row: 1 }];
                let saved = shop.save(result, &changes).await;
                assert_eq!(
                    saved.outcome,
                    SaveOutcome::Saved,
                    "{kind} {type_name}: {saved:?}"
                );
                let there = other.rows(&select).await;
                assert_eq!((there.len(), there[0][1].as_str()), (1, "y"));
                let wanted = values[0];
                let same = there[0][0] == wanted || wanted.parse::<f64>().is_ok();
                assert!(same, "{kind} {type_name}: {there:?}");
            }
            shop.run(&format!("drop table {table}")).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn what_somebody_else_has_changed_is_never_overwritten() {
    let home = Home::new().await;
    for kind in kinds() {
        let (shop, other) = (home.open(kind).await, home.open(kind).await);
        let table = shop.fill().await;
        let select = format!("select * from {table} order by id");
        let read = async || shop.run(&select).await.result.unwrap();
        let set = async |what: &str| {
            other.run(&format!("update {table} set {what}")).await;
        };

        // The same value, only with other capitals, which is the same for some collations.
        let result = read().await;
        set("name = 'ADA' where id = 1").await;
        let changes = [update(0, &[(1, Some("Ida"))]), RowChange::Delete { row: 1 }];
        let saved = shop.save(result, &changes).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}");
        assert_eq!(saved.problems.len(), 1);
        assert_eq!(
            (saved.problems[0].change, saved.problems[0].column),
            (0, Some(1))
        );
        let theirs = Theirs {
            column: 1,
            value: Cell::Text("ADA".to_owned()),
        };
        assert_eq!(saved.problems[0].theirs, [theirs]);
        assert!(
            saved.problems[0]
                .message
                .contains("is 'ADA' in the database now"),
            "{saved:?}"
        );
        assert_eq!(
            other.rows(&select).await.len(),
            3,
            "{kind}: nothing is deleted"
        );
        // The result shows it now, so the user can decide again.
        assert_eq!(saved.rows[0][1], Cell::Text("ADA".to_owned()));
        let result = saved.result.unwrap();
        let statements = shop.changes(result, &changes).await.statements;
        assert!(statements[1].text.contains("'ADA'"), "{statements:?}");
        assert_eq!(
            shop.save(result, &changes).await.outcome,
            SaveOutcome::Saved
        );

        // Another value of the row, which this one doesn't overwrite. Afterwards it shows.
        let result = read().await;
        set("points = 11 where id = 1").await;
        let saved = shop.save(result, &[update(0, &[(1, Some("Ira"))])]).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}");
        assert_eq!(texts(&saved.rows)[0], ["1", "Ira", "11"]);

        // But who deletes a row has to have seen all of it.
        let result = saved.result.unwrap();
        set("points = 12 where id = 1").await;
        let saved = shop.save(result, &[RowChange::Delete { row: 0 }]).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}");

        // Another key, and a new row with the old one.
        let result = read().await;
        set("id = 7 where id = 1").await;
        other
            .run(&format!("insert into {table} values (1, 'New', 0)"))
            .await;
        let saved = shop.save(result, &[update(0, &[(1, Some("x"))])]).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}");

        // Gone.
        let result = read().await;
        other
            .run(&format!("delete from {table} where id = 1"))
            .await;
        let changes = [update(1, &[(1, Some("x"))]), update(0, &[(1, Some("x"))])];
        let saved = shop.save(result, &changes).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}");
        assert_eq!(
            (saved.problems[0].change, saved.problems[0].gone),
            (1, true)
        );
        assert!(saved.problems[0].message.contains("isn't in the table"));
        assert_eq!(saved.transaction, TransactionState::Idle);
        let names: Vec<String> = other
            .rows(&select)
            .await
            .into_iter()
            .map(|row| row[1].clone())
            .collect();
        assert!(!names.contains(&"x".to_owned()), "{kind}: {names:?}");
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_change_is_lost_when_several_programs_save_at_once() {
    const PROGRAMS: usize = 4;
    const TIMES: usize = 10;
    let home = Home::new().await;
    for kind in kinds() {
        let shop = home.open(kind).await;
        let table = shop.fill().await;
        let select = format!("select * from {table} order by id");
        shop.run(&format!("update {table} set points = 0 where id = 1"))
            .await;
        // Each adds one to the number that it sees, as often as it takes.
        let count = async || {
            let shop = home.open(kind).await;
            let mut read = shop.run(&select).await;
            let (mut result, mut rows) = (read.result.unwrap(), std::mem::take(&mut read.rows));
            let mut done = 0;
            while done < TIMES {
                let seen: usize = rows[0][2].as_str().unwrap().parse().unwrap();
                let next = (seen + 1).to_string();
                let saved = shop.save(result, &[update(0, &[(2, Some(&next))])]).await;
                if saved.outcome == SaveOutcome::Saved {
                    done += 1;
                }
                match saved.result {
                    Some(new) => (result, rows) = (new, saved.rows),
                    // Such as a deadlock, or a file that is locked for too long.
                    None => {
                        assert!(saved.error.is_some() || !saved.problems.is_empty());
                        read = shop.run(&select).await;
                        (result, rows) = (read.result.unwrap(), std::mem::take(&mut read.rows));
                    }
                }
            }
        };
        tokio::join!(count(), count(), count(), count());
        let rows = shop.rows(&select).await;
        assert_eq!(rows[0][2], (PROGRAMS * TIMES).to_string(), "{kind}");
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn all_changes_are_saved_or_none() {
    let home = Home::new().await;
    for kind in kinds() {
        let (shop, other) = (home.open(kind).await, home.open(kind).await);
        let table = shop.fill().await;
        let select = format!("select * from {table} order by id");
        let before = other.rows(&select).await;
        let bad = [
            update(0, &[(1, Some("x"))]),
            RowChange::Delete { row: 1 },
            insert(&[(0, Some("3")), (1, Some("twice"))]),
        ];
        let result = shop.run(&select).await.result.unwrap();
        let saved = shop.save(result, &bad).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}");
        assert_eq!(saved.problems[0].change, 2);
        assert!(saved.problems[0].error.is_some());
        assert_eq!(other.rows(&select).await, before, "{kind}");

        // What the user had done before in the transaction stays, and it stays open.
        shop.run(shop.begin()).await;
        shop.run(&format!("insert into {table} values (9, 'mine', 0)"))
            .await;
        let mine = shop.rows(&select).await;
        let result = shop.run(&select).await.result.unwrap();
        let saved = shop.save(result, &bad).await;
        let state = (saved.outcome, saved.transaction);
        assert_eq!(
            state,
            (SaveOutcome::NotSaved, TransactionState::Open),
            "{kind}"
        );
        assert_eq!(shop.rows(&select).await, mine, "{kind}");
        let saved = shop.save(result, &bad[..2]).await;
        let state = (saved.outcome, saved.transaction);
        assert_eq!(state, (SaveOutcome::Open, TransactionState::Open), "{kind}");
        assert_eq!(shop.rows(&select).await, texts(&saved.rows));
        if kind != "sqlite" {
            assert_eq!(other.rows(&select).await, before, "{kind}");
        }
        shop.run("rollback").await;
        assert_eq!(other.rows(&select).await, before, "{kind}");

        // Many rows are read in several portions.
        let result = shop.run(&select).await.result.unwrap();
        let list: Vec<RowChange> = (100..230)
            .map(|id| insert(&[(0, Some(&id.to_string())), (1, Some("many"))]))
            .collect();
        let saved = shop.save(result, &list).await;
        assert_eq!(
            (saved.outcome, saved.row_count),
            (SaveOutcome::Saved, 133),
            "{kind}"
        );
        let result = shop.run(&select).await.result.unwrap();
        let mut list: Vec<RowChange> = (3..133).map(|row| update(row, &[(1, Some("n"))])).collect();
        list.push(RowChange::Delete { row: 0 });
        let saved = shop.save(result, &list).await;
        assert_eq!(
            (saved.outcome, saved.row_count),
            (SaveOutcome::Saved, 132),
            "{kind}"
        );
        let rows = other.rows(&select).await;
        assert_eq!(
            rows.iter().filter(|row| row[1] == "n").count(),
            130,
            "{kind}"
        );
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_new_row_shows_what_the_database_has_filled_in() {
    let home = Home::new().await;
    for kind in kinds() {
        let shop = home.open(kind).await;
        let table = shop.table("n");
        let columns = match kind {
            "postgres" => {
                "id int generated by default as identity primary key, name varchar(20), at varchar(20) default 'now'"
            }
            "sqlite" => "id integer primary key, name varchar(20), at varchar(20) default 'now'",
            "oracle" => {
                "id number generated by default as identity primary key, name varchar2(20), at varchar2(20) default 'now'"
            }
            _ => {
                "id int auto_increment primary key, name varchar(20), at varchar(20) default 'now'"
            }
        };
        shop.run(&format!("create table {table} ({columns})")).await;
        let select = format!("select * from {table}");
        let result = shop.run(&select).await.result.unwrap();
        let changes = [insert(&[(1, Some("a"))]), insert(&[]), insert(&[(2, None)])];
        let saved = shop.save(result, &changes).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        assert_eq!(
            texts(&saved.rows),
            [
                ["1", "a", "now"],
                ["2", "<null>", "now"],
                ["3", "<null>", "<null>"]
            ],
            "{kind}"
        );
        // Whatever isn't from the table can't be read again alone.
        let wide = shop
            .run(&format!("select t.*, 1 as one from {table} t"))
            .await;
        let saved = shop
            .save(wide.result.unwrap(), &[update(0, &[(1, Some("b"))])])
            .await;
        assert!(saved.incomplete, "{kind}");
        shop.run(&format!("drop table {table}")).await;

        // Adding needs no key.
        shop.run(&format!("create table {table} (name varchar(20))"))
            .await;
        let result = shop.run(&select).await.result.unwrap();
        assert!(shop.origin(result).await.table.is_none());
        let changes = [insert(&[(0, Some("a"))]), insert(&[(0, Some("a"))])];
        let saved = shop.save(result, &changes).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        // MySQL can't say which rows these were.
        let is_mysql = matches!(kind, "mysql" | "mariadb");
        assert_eq!(
            (saved.incomplete, saved.row_count == 2),
            (is_mysql, !is_mysql)
        );
        assert_eq!(shop.rows(&select).await, [["a"], ["a"]], "{kind}");
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_that_would_change_something_else_does_not_run() {
    let home = Home::new().await;
    for kind in ["postgres", "sqlite"] {
        let shop = home.open(&format!("{kind}-live")).await;
        let table = shop.fill().await;
        let result = shop
            .run(&format!("select * from {table} order by id"))
            .await
            .result
            .unwrap();
        let changes = [update(0, &[(1, Some("x"))])];
        let error = rpc(shop.save_as(result, &changes, |_| {}).await);
        assert_eq!(error.code, code::NEEDS_CONFIRMATION);
        // Not what the changes mean.
        let error = rpc(shop
            .save_as(result, &changes, |params| {
                params.confirmed = true;
                params.statements = vec![format!("delete from {table}")];
            })
            .await);
        assert_eq!(error.code, code::OUTDATED);
        let error = rpc(shop
            .save_as(result, &changes, |params| {
                params.connection = kind.to_owned();
            })
            .await);
        assert_eq!(error.code, code::OUTDATED);
        let saved = shop
            .save_as(result, &changes, |params| params.confirmed = true)
            .await;
        assert_eq!(saved.unwrap().outcome, SaveOutcome::Saved);

        // A session of the same connection can save rows of another one, but not of another
        // connection.
        let reader = home.open(&format!("{kind}-read")).await;
        let result = reader
            .run(&format!("select * from {table}"))
            .await
            .result
            .unwrap();
        let origin = reader.origin(result).await;
        assert!(origin.table.is_none() && origin.problem.unwrap().contains("read-only"));
        assert!(origin.columns[1].source.is_some());
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_key_that_a_trigger_of_oracle_gives_may_be_left_out() {
    let home = Home::new().await;
    let shop = home.open("oracle").await;
    let (table, trigger) = (shop.table("g"), shop.table("gt"));
    shop.run(&format!(
        "create table {table} (id number primary key, name varchar2(20))"
    ))
    .await;
    shop.run(&format!(
        "create trigger {trigger} before insert on {table} for each row \
         begin select nvl(max(id), 0) + 41 into :new.id from {table}; end;"
    ))
    .await;
    let result = shop.run(&format!("select * from {table}")).await;
    let result = result.result.unwrap();
    assert_eq!(shop.origin(result).await.columns[0].unset, Unset::Default);
    let saved = shop.save(result, &[insert(&[(1, Some("a"))])]).await;
    assert_eq!(saved.outcome, SaveOutcome::Saved, "{saved:?}");
    assert_eq!(texts(&saved.rows), [["41", "a"]]);
    shop.run(&format!("drop table {table}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn sqlite_says_whether_it_checks_foreign_keys() {
    let home = Home::new().await;
    let shop = home.open("sqlite").await;
    let table = shop.fill().await;
    let child = shop.table("child");
    shop.run(&format!(
        "create table {child} (id integer primary key, parent int references {table} on delete cascade)"
    ))
    .await;
    let result = shop
        .run(&format!("select * from {table}"))
        .await
        .result
        .unwrap();
    let delete = [RowChange::Delete { row: 0 }];
    let notes = shop.changes(result, &delete).await.notes;
    assert!(notes[0].contains("doesn't check foreign keys"), "{notes:?}");
    shop.run("pragma foreign_keys = on").await;
    let notes = shop.changes(result, &delete).await.notes;
    assert!(notes[0].contains("go with it"), "{notes:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn agents_cannot_change_rows() {
    let home = Home::new().await;
    let stream = UnixStream::connect(home.folder.path().join("s/engine.sock")).await;
    let agent = Client::initialize(stream.unwrap(), ClientKind::Agent)
        .await
        .unwrap();
    let origin = OriginParams {
        result: 1,
        hold: false,
    };
    let changes = ChangesParams {
        result: 1,
        changes: Vec::new(),
    };
    let save = SaveParams {
        session: 1,
        result: 1,
        changes: Vec::new(),
        statements: Vec::new(),
        confirmed: true,
        any_settings: false,
        connection: "postgres".to_owned(),
        version: ProfileVersion::default(),
    };
    let codes = [
        rpc(agent.request::<GetOrigin>(origin).unwrap().await).code,
        rpc(agent.request::<Changes>(changes).unwrap().await).code,
        rpc(agent.request::<Save>(save).unwrap().await).code,
    ];
    assert_eq!(codes, [code::REFUSED; 3]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn mysql_never_stores_something_else_in_silence() {
    let home = Home::new().await;
    for kind in ["mysql", "mariadb"] {
        let shop = home.open(kind).await;
        let table = shop.fill().await;
        let select = format!("select * from {table} order by id");
        let before = shop.rows(&select).await;
        shop.run("set session sql_mode = ''").await;
        let result = shop.run(&select).await.result.unwrap();
        let saved = shop
            .save(result, &[update(0, &[(2, Some("99999999999"))])])
            .await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}: {saved:?}");
        assert!(saved.problems[0].message.contains("something else"));
        for value in [(1, "a text that is longer than the column"), (2, "abc")] {
            let changes = [update(0, &[(value.0, Some(value.1))])];
            assert_eq!(shop.changes(result, &changes).await.problems.len(), 1);
        }
        shop.run("set session sql_mode = 'NO_BACKSLASH_ESCAPES'")
            .await;
        let saved = shop.save(result, &[update(0, &[(1, Some("a\\"))])]).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved);
        assert!(
            saved
                .error
                .unwrap()
                .message
                .contains("NO_BACKSLASH_ESCAPES")
        );
        let saved = shop.save(result, &[update(0, &[(1, Some("it's"))])]).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved);
        // Rounding is no warning for the server, but the user hears of it.
        let result = saved.result.unwrap();
        let saved = shop.save(result, &[update(0, &[(2, Some("7.6"))])]).await;
        assert_eq!(
            saved.notes,
            ["`points` is '8' now, typed was '7.6'"],
            "{kind}"
        );
        assert_ne!(shop.rows(&select).await, before);
        // A temporary table hides the real one, and a new session would have only that.
        let hidden = home.open(kind).await;
        let result = hidden.run(&select).await.result.unwrap();
        hidden
            .run(&format!(
                "create temporary table {table} as select * from {table}"
            ))
            .await;
        let error = rpc(hidden
            .save_as(result, &[update(0, &[(1, Some("x"))])], |_| {})
            .await);
        assert_eq!(error.code, code::REFUSED, "{error}");
        let result = hidden.run(&select).await.result.unwrap();
        let origin = hidden.origin(result).await;
        assert!(origin.problem.unwrap().contains("temporary"), "{kind}");
        // A table that can't undo anything.
        shop.run(&format!("alter table {table} engine = MyISAM"))
            .await;
        let result = shop.run(&select).await.result.unwrap();
        let saved = shop.save(result, &[update(0, &[(1, Some("x"))])]).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved);
        assert!(saved.error.unwrap().message.contains("can't undo"));
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_connection_that_ends_tells_whether_anybody_can_know() {
    let home = Home::new().await;
    let shop = home.open("postgres").await;
    let other = home.open("postgres").await;
    let table = shop.fill().await;
    let select = format!("select * from {table} order by id");
    // The trigger ends the connection, at once or not before the commit.
    let function = shop.table("f");
    shop.run(&format!(
        "create function {function}() returns trigger language plpgsql as \
         'begin perform pg_terminate_backend(pg_backend_pid()); perform pg_sleep(10); return new; end'"
    ))
    .await;
    for (when, outcome) in [
        ("deferrable initially immediate", SaveOutcome::NotSaved),
        ("deferrable initially deferred", SaveOutcome::Unknown),
    ] {
        shop.run(&format!(
            "create constraint trigger t after update on {table} {when} \
             for each row execute function {function}()"
        ))
        .await;
        let ending = home.open("postgres").await;
        let result = ending.run(&select).await.result.unwrap();
        let changes = [update(0, &[(1, Some("x"))])];
        let saved = ending.save(result, &changes).await;
        assert_eq!((saved.outcome, saved.lost), (outcome, true), "{saved:?}");
        assert_eq!(other.rows(&select).await[0][1], "Ada");
        shop.run(&format!("drop trigger t on {table}")).await;
        // The rows are still in the engine, and another session of the connection can save them.
        let saved = shop.save(result, &changes).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{saved:?}");
        shop.run(&format!("update {table} set name = 'Ada' where id = 1"))
            .await;
    }
    shop.run(&format!("drop table {table}")).await;
    shop.run(&format!("drop function {function}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_table_whose_name_differs_only_in_capitals_is_left_alone() {
    let home = Home::new().await;
    for kind in kinds() {
        let shop = home.open(kind).await;
        let tail = &home.tail;
        let names = match kind {
            // The same table otherwise.
            "sqlite" => ["\"É\"".to_owned(), "\"é\"".to_owned()],
            "postgres" | "oracle" => ["O", "o"].map(|name| format!("\"q6b_{name}_{tail}\"")),
            _ => ["O", "o"].map(|name| format!("`q6b_{name}_{tail}`")),
        };
        for table in &names {
            shop.run(&format!(
                "create table {table} (id int primary key, name varchar(20))"
            ))
            .await;
            shop.run(&format!("insert into {table} values (1, 'x')"))
                .await;
        }
        for (at, table) in names.iter().enumerate() {
            let result = shop.run(&format!("select * from {table}")).await.result;
            let result = result.unwrap();
            let changes = [
                update(0, &[(1, Some("y"))]),
                insert(&[(0, Some("2")), (1, Some("new"))]),
            ];
            let saved = shop.save(result, &changes).await;
            assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
            let saved = shop
                .save(saved.result.unwrap(), &[RowChange::Delete { row: 0 }])
                .await;
            assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
            let rows = async |at: usize| {
                let sql = format!("select * from {} order by id", names[at]);
                shop.rows(&sql).await
            };
            assert_eq!(rows(at).await, [["2", "new"]], "{kind}");
            if at == 0 {
                assert_eq!(rows(1).await, [["1", "x"]], "{kind}");
            }
        }
        for table in &names {
            shop.run(&format!("drop table {table}")).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn sqlite_deletes_and_changes_no_other_row() {
    let home = Home::new().await;
    let shop = home.open("sqlite").await;
    shop.run("create table a (id integer primary key on conflict replace, email text unique on conflict replace)")
        .await;
    shop.run("insert into a values (1, 'a@x'), (2, 'b@x')")
        .await;
    let before = shop.rows("select * from a").await;
    let result = shop.run("select * from a").await.result.unwrap();
    for change in [
        update(1, &[(1, Some("a@x"))]),
        update(0, &[(0, Some("2"))]),
        insert(&[(1, Some("b@x"))]),
        insert(&[(0, Some("2")), (1, Some("new"))]),
    ] {
        let saved = shop.save(result, &[change]).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{saved:?}");
        assert_eq!(shop.rows("select * from a").await, before);
    }

    // Bytes, and a text that looks like them.
    shop.run("create table b (id blob primary key, name text)")
        .await;
    shop.run("insert into b values (x'0a', 'same'), ('X''0A''', 'same')")
        .await;
    let read = "select id, name from b order by typeof(id)";
    let result = shop.run(read).await.result.unwrap();
    for row in 0..2 {
        for change in [update(row, &[(1, Some("x"))]), RowChange::Delete { row }] {
            let saved = shop.save(result, &[change]).await;
            assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{saved:?}");
        }
    }
    // Also when the text is spelled in another way than the bytes are shown.
    shop.run("update b set id = 'X''0a''' where typeof(id) = 'text'")
        .await;
    let small = shop.run(read).await;
    let at = texts(&small.rows).iter().position(|row| row[0] == "X'0a'");
    let row = at.unwrap();
    for change in [update(row, &[(1, Some("x"))]), RowChange::Delete { row }] {
        let problems = shop
            .changes(small.result.unwrap(), &[change])
            .await
            .problems;
        assert_eq!(problems.len(), 1);
    }
    let left = shop
        .rows("select count(*) from b where name = 'same'")
        .await;
    assert_eq!(left, [["2"]]);
    shop.run("delete from b where typeof(id) = 'text'").await;
    let saved = shop.save(result, &[RowChange::Delete { row: 0 }]).await;
    assert_eq!(saved.outcome, SaveOutcome::Saved, "{saved:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn digits_that_got_lost_are_told() {
    let home = Home::new().await;
    for (kind, type_name, typed, stored) in [
        (
            "sqlite",
            "integer",
            "9223372036854775809",
            Some("9.2233720368547758e+18"),
        ),
        (
            "sqlite",
            "numeric(20,2)",
            "12345678901234567.89",
            Some("12345678901234568"),
        ),
        ("sqlite", "string", "007", Some("7")),
        ("sqlite", "text", "007", None),
        ("sqlite", "numeric(20,2)", "1e500", Some("Inf")),
        ("sqlite", "numeric(20,2)", "1.50", None),
        (
            "postgres",
            "double precision",
            "9007199254740993",
            Some("9.007199254740992e+15"),
        ),
        ("postgres", "double precision", "1e3", None),
        ("postgres", "numeric(9,1)", "1.25", Some("1.3")),
        (
            "mysql",
            "double",
            "9007199254740993",
            Some("9.007199254740992e15"),
        ),
        (
            "mysql",
            "json",
            "[12345678901234567890123.10]",
            Some("[1.2345678901234568e22]"),
        ),
        ("mysql", "json", "{\"b\":1,\"a\":[2.0]}", None),
        (
            "oracle",
            "number",
            "12345678901234567890123456789012345678901234567890",
            Some("12345678901234567890123456789012345678900000000000"),
        ),
    ]
    .into_iter()
    .filter(|(kind, ..)| is_there(kind))
    {
        let shop = home.open(kind).await;
        let table = shop.table("d");
        shop.run(&format!(
            "create table {table} (id int primary key, v {type_name})"
        ))
        .await;
        let result = shop.run(&format!("select * from {table}")).await.result;
        let change = insert(&[(0, Some("1")), (1, Some(typed))]);
        let saved = shop.save(result.unwrap(), &[change]).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        let note = stored.map(|stored| format!("`v` is '{stored}' now, typed was '{typed}'"));
        let note: Vec<String> = note.into_iter().collect();
        let notes: Vec<String> = saved
            .notes
            .iter()
            .map(|note| note.replacen("`V`", "`v`", 1))
            .collect();
        assert_eq!(notes, note, "{kind} {type_name}");
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_date_means_the_same_in_every_session() {
    let home = Home::new().await;
    for (kind, type_name, set, plain, whole) in [
        (
            "postgres",
            "timestamptz",
            "set time zone 'Asia/Tokyo'",
            "2024-02-01 10:00:00",
            "2024-02-01 10:00:00+00",
        ),
        (
            "mysql",
            "timestamp",
            "set time_zone = '+05:00'",
            "2024-02-01 10:00:00",
            "2024-02-01 10:00:00+00:00",
        ),
    ] {
        let (shop, other) = (home.open(kind).await, home.open(kind).await);
        let table = shop.table("z");
        shop.run(&format!(
            "create table {table} (id int primary key, at {type_name})"
        ))
        .await;
        let select = format!("select * from {table}");
        let add = |id, at| [insert(&[(0, Some(id)), (1, Some(at))])];
        let result = shop.run(&select).await.result.unwrap();
        let saved = other.save(result, &add("1", plain)).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}");
        assert!(saved.problems[0].message.contains("time zone") && saved.needs_settings);
        // A day without two digits for its month ends with no zone either.
        if kind == "mysql" {
            let saved = other.save(result, &add("1", "2024-1-31")).await;
            assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{saved:?}");
        }
        assert_eq!(
            other.save(result, &add("1", whole)).await.outcome,
            SaveOutcome::Saved
        );
        // The same session, but it has another zone since.
        let result = shop.run(&select).await.result.unwrap();
        shop.run(set).await;
        let saved = shop.save(result, &add("2", plain)).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}");
        // The user can say that it is meant like that.
        let agreed = shop
            .save_as(result, &add("3", plain), |params| {
                params.any_settings = true
            })
            .await
            .unwrap();
        assert_eq!(agreed.outcome, SaveOutcome::Saved, "{kind}: {agreed:?}");
        let result = shop.run(&select).await.result.unwrap();
        let saved = shop.save(result, &add("2", plain)).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        shop.run(&format!("drop table {table}")).await;
    }
    let shop = home.open("postgres").await;
    let table = shop.table("y");
    shop.run(&format!(
        "create table {table} (id int primary key, d date)"
    ))
    .await;
    let result = shop.run(&format!("select * from {table}")).await.result;
    let changes = [insert(&[(0, Some("1")), (1, Some("03/02/2024"))])];
    let problems = shop.changes(result.unwrap(), &changes).await.problems;
    assert!(problems[0].message.contains("`2024-01-31`"), "{problems:?}");
    shop.run(&format!("drop table {table}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn keys_can_move_up_but_not_trade_places() {
    let home = Home::new().await;
    for kind in kinds() {
        let shop = home.open(kind).await;
        let table = shop.fill().await;
        let select = format!("select * from {table} order by id");
        let result = shop.run(&select).await.result.unwrap();
        let moves = ["2", "3", "4"];
        let up: Vec<RowChange> = (0..3)
            .map(|row| update(row, &[(0, Some(moves[row]))]))
            .collect();
        let saved = shop.save(result, &up).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        let rows = shop.rows(&select).await;
        let ids: Vec<&str> = rows.iter().map(|row| row[0].as_str()).collect();
        assert_eq!(ids, moves, "{kind}");
        let result = shop.run(&select).await.result.unwrap();
        let swap = [update(0, &[(0, Some("3"))]), update(1, &[(0, Some("2"))])];
        let problems = shop.changes(result, &swap).await.problems;
        assert_eq!(problems.len(), 2, "{kind}");
        assert!(problems[0].message.contains("trade a value"));
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_long_value_next_to_a_change_is_no_conflict() {
    let home = Home::new().await;
    for kind in kinds() {
        let shop = home.open(kind).await;
        let table = shop.fill().await;
        shop.run(&format!(
            "update {table} set name = 'twelve chars' where id = 1"
        ))
        .await;
        let params = RunParams {
            max_cell: Some(5),
            ..RunParams::new(
                shop.session,
                format!("select * from {table} order by id").as_str(),
            )
        };
        let read = home.client.request::<Run>(params).unwrap().await.unwrap();
        assert!(matches!(read.rows[0][1], Cell::Cut { .. }), "{kind}");
        // The whole row is compared.
        let change = [RowChange::Delete { row: 0 }];
        let saved = shop.save(read.result.unwrap(), &change).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        shop.run(&format!("drop table {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_that_changes_the_schema_of_its_oracle_session_has_no_certain_table() {
    let home = Home::new().await;
    let shop = home.open("oracle").await;
    let table = shop.fill().await;
    let function = shop.table("s");
    shop.run(&format!(
        "create function {function} return number is begin \
         execute immediate 'alter session set current_schema = SYSTEM'; return 1; end;"
    ))
    .await;
    let result = shop
        .run(&format!("select t.*, {function} as x from {table} t"))
        .await
        .result
        .unwrap();
    let problem = shop.origin(result).await.problem.unwrap();
    assert!(problem.contains("which schema"), "{problem}");
    let shop = home.open("oracle").await;
    shop.run(&format!("drop table {table}")).await;
    shop.run(&format!("drop function {function}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_copy_of_a_row_gets_the_digits_that_the_result_hides() {
    let home = Home::new().await;
    for kind in kinds() {
        let shop = home.open(kind).await;
        let table = shop.table("f");
        let float = match kind {
            "postgres" => "real",
            "oracle" => "binary_float",
            _ => "float",
        };
        shop.run(&format!(
            "create table {table} (id int primary key, f {float}, g {float})"
        ))
        .await;
        for values in ["1, 3.14159274, 16777217", "2, 0.1, null"] {
            shop.run(&format!("insert into {table} values ({values})"))
                .await;
        }
        let select = format!("select * from {table} order by id");
        let read = shop.run(&select).await;
        let result = read.result.unwrap();
        let exact = async |row| {
            let params = ExactParams { result, row };
            let asked = home.client.request::<GetExact>(params);
            asked.unwrap().await.unwrap().values
        };
        let (mut copies, mut hidden) = (Vec::new(), 0);
        for (row, id) in [(0, "3"), (1, "4")] {
            let mut values = texts(&read.rows)[row].clone();
            id.clone_into(&mut values[0]);
            for its in exact(row).await {
                values[its.column] = its.value.unwrap();
                hidden += 1;
            }
            let list = values
                .iter()
                .map(|value| Some(value.as_str()).filter(|value| *value != "<null>"));
            let list: Vec<_> = list.enumerate().collect();
            copies.push(insert(&list));
        }
        let is_mysql = matches!(kind, "mysql" | "mariadb");
        assert_eq!(hidden, if is_mysql { 3 } else { 0 }, "{kind}");
        let changed = exact(0).await;
        let saved = shop.save(result, &copies).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        let same = format!(
            "select count(*) from {table} a join {table} b on a.id = b.id + 2 and a.f = b.f \
             and (a.g = b.g or a.g is null and b.g is null)"
        );
        assert_eq!(shop.rows(&same).await, [["2"]], "{kind}");
        if is_mysql {
            assert!(changed.iter().all(|its| its.value.is_some()));
            // Somebody else has changed it since.
            let read = shop.run(&select).await.result.unwrap();
            shop.run(&format!("update {table} set f = 7 where id = 1"))
                .await;
            let params = ExactParams {
                result: read,
                row: 0,
            };
            let asked = home.client.request::<GetExact>(params);
            let values = asked.unwrap().await.unwrap().values;
            assert_eq!((values[0].value.as_deref(), values.len()), (None, 2));
        }
        shop.run(&format!("drop table {table}")).await;
    }
}

fn add_value(value: &str) -> [RowChange; 1] {
    [insert(&[(0, Some("1")), (1, Some(value))])]
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_value_that_the_table_refuses_is_known_before_the_question() {
    let home = Home::new().await;
    for kind in kinds() {
        let shop = home.open(kind).await;
        let table = shop.table("a");
        shop.run(&format!(
            "create table {table} (id int primary key, \
             status varchar(20) check (status in ('new', 'it''s')))"
        ))
        .await;
        let result = shop.run(&format!("select * from {table}")).await.result;
        let result = result.unwrap();
        let add = |status| [insert(&[(0, Some("1")), (1, Some(status))])];
        let problems = shop.changes(result, &add("nwe")).await.problems;
        if kind == "sqlite" {
            // It has a setting that ignores checks, so the answer comes only when saving.
            assert_eq!(problems, []);
            continue;
        }
        assert_eq!(problems.len(), 1, "{kind}");
        assert!(
            problems[0].message.contains("only `new`, `it's`"),
            "{kind}: {problems:?}"
        );
        let saved = shop.save(result, &add("it's")).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        shop.run(&format!("drop table {table}")).await;
        let off = match kind {
            "mysql" => "not enforced",
            "oracle" => "disable",
            _ => continue,
        };
        shop.run(&format!(
            "create table {table} (id int primary key, \
             status varchar(20) check (status in ('new', 'old')) {off})"
        ))
        .await;
        let result = shop.run(&format!("select * from {table}")).await.result;
        let saved = shop.save(result.unwrap(), &add("nwe")).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        shop.run(&format!("drop table {table}")).await;
    }
    // What isn't plain is left to the database: letters that MySQL gives back garbled or takes for
    // others, and numbers that can be written in several ways.
    for (kind, column, value) in [
        ("mysql", "varchar(20) check (v in ('é','new'))", "é"),
        ("mariadb", "varchar(20) check (v in ('é','new'))", "é"),
        ("mysql", "enum('é','new')", "e"),
        ("mysql", "enum('low','high')", "2"),
        ("mysql", "enum('low','high')", "HIGH"),
        ("postgres", "int check (v::text in ('1','2'))", "01"),
        ("oracle", "number check (v in ('1','2'))", "1.0"),
        ("sqlite", "int check (v in ('1','2'))", "01"),
    ]
    .into_iter()
    .filter(|(kind, ..)| is_there(kind))
    {
        let shop = home.open(kind).await;
        let table = shop.table("w");
        shop.run(&format!(
            "create table {table} (id int primary key, v {column})"
        ))
        .await;
        let result = shop.run(&format!("select * from {table}")).await.result;
        let saved = shop.save(result.unwrap(), &add_value(value)).await;
        assert_eq!(
            saved.outcome,
            SaveOutcome::Saved,
            "{kind} {column}: {saved:?}"
        );
        shop.run(&format!("drop table {table}")).await;
    }
    let shop = home.open("postgres").await;
    let (table, name) = (shop.table("a"), shop.table("e"));
    shop.run(&format!("create type {name} as enum ('low', 'high')"))
        .await;
    shop.run(&format!(
        "create table {table} (id int primary key, level {name}, paid boolean)"
    ))
    .await;
    let result = shop.run(&format!("select * from {table}")).await.result;
    let result = result.unwrap();
    let changes = [insert(&[(0, Some("1")), (1, Some("hihg"))])];
    let problems = shop.changes(result, &changes).await.problems;
    assert!(problems[0].message.contains("only `low`, `high`"));
    let changes = [insert(&[(0, Some("1")), (2, Some("maybe"))])];
    let problems = shop.changes(result, &changes).await.problems;
    assert!(problems[0].message.contains("neither true nor false"));
    let changes = [insert(&[
        (0, Some("1")),
        (1, Some("low")),
        (2, Some("Yes")),
    ])];
    assert_eq!(
        shop.save(result, &changes).await.outcome,
        SaveOutcome::Saved
    );
    shop.run(&format!("drop table {table}")).await;
    shop.run(&format!("drop type {name}")).await;
}

/// Only an administrator can create databases and triggers there.
async fn as_root<'h>(home: &'h Home, kind: &'static str, port: u16) -> Shop<'h> {
    let name = format!("{kind}-root");
    let text = format!(
        "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
         user = \"root\"\npassword = \"querent\"\n"
    );
    home.add(&name, &text);
    home.open(&name).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn triggers_of_mysql_are_seen_and_errors_of_them_undo_everything() {
    let home = Home::new().await;
    for (kind, port) in [("mysql", 33069), ("mariadb", 33079)] {
        let shop = as_root(&home, kind, port).await;
        let database = shop.table("db");
        shop.run(&format!("create database {database}")).await;
        for sql in [
            "create table DB.t (id int primary key, name varchar(20), points int)",
            "create table DB.log (id int auto_increment primary key, name varchar(20))",
            "insert into DB.t values (1, 'Ada', 1), (2, 'Eva', 2), (3, 'Bo', 3)",
            "create trigger DB.changes before update on DB.t for each row \
             set new.points = old.points + 100",
            "create trigger DB.logs after update on DB.t for each row \
             insert into DB.log (name) values (new.name)",
            "create trigger DB.refuses before delete on DB.t for each row \
             begin if old.id = 3 then signal sqlstate '45000' set message_text = 'Bo stays'; \
             end if; end",
            "create trigger DB.fills before insert on DB.t for each row set new.name = upper(new.name)",
        ] {
            shop.run(&sql.replace("DB", &database)).await;
        }
        let select = format!("select * from {database}.t order by id");
        let log = format!("select name from {database}.log");
        let result = shop.run(&select).await.result.unwrap();
        // What a trigger makes of a row shows afterwards.
        let saved = shop.save(result, &[update(0, &[(1, Some("Ida"))])]).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        assert_eq!(texts(&saved.rows)[0], ["1", "Ida", "101"], "{kind}");
        assert_eq!(shop.rows(&log).await, [["Ida"]]);
        // An error in one undoes the others, and what they have written elsewhere.
        let result = saved.result.unwrap();
        let before = shop.rows(&select).await;
        let changes = [
            update(1, &[(1, Some("x"))]),
            insert(&[(0, Some("9")), (1, Some("new"))]),
            RowChange::Delete { row: 2 },
        ];
        let saved = shop.save(result, &changes).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{kind}: {saved:?}");
        let error = saved.problems[0].error.as_ref().unwrap();
        assert!(error.message.contains("Bo stays"), "{kind}: {error}");
        assert_eq!(shop.rows(&select).await, before, "{kind}");
        assert_eq!(shop.rows(&log).await, [["Ida"]], "{kind}");
        // The user hears that the database has changed what they typed.
        let saved = shop.save(result, &changes[..2]).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        assert_eq!(
            saved.notes,
            ["`name` is 'NEW' now, typed was 'new'"],
            "{kind}"
        );
        shop.run(&format!("drop database {database}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_same_table_name_in_two_databases_of_mysql_is_two_tables() {
    let home = Home::new().await;
    for (kind, port) in [("mysql", 33069), ("mariadb", 33079)] {
        let shop = as_root(&home, kind, port).await;
        // The second pair differs only in capitals.
        let [a, b, c] = ["da", "db", "DB"].map(|name| shop.table(name));
        for database in [&a, &b, &c] {
            shop.run(&format!("create database {database}")).await;
            shop.run(&format!(
                "create table {database}.t (id int primary key, name varchar(20))"
            ))
            .await;
            shop.run(&format!("insert into {database}.t values (1, 'x')"))
                .await;
        }
        let names = async || {
            let mut names = Vec::new();
            for database in [&a, &b, &c] {
                let rows = shop.rows(&format!("select name from {database}.t")).await;
                names.push(rows[0][0].clone());
            }
            names
        };
        let set = |name| [update(0, &[(1, Some(name))])];
        for (at, database) in [&a, &b, &c].into_iter().enumerate() {
            let result = shop
                .run(&format!("select * from {database}.t"))
                .await
                .result;
            let saved = shop.save(result.unwrap(), &set("named")).await;
            assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
            let mut wanted = ["x"; 3];
            wanted[at] = "named";
            assert_eq!(names().await, wanted, "{kind}");
            shop.run(&format!("update {database}.t set name = 'x'"))
                .await;
        }
        // Without its name, the table is that of the database in use at that time.
        shop.run(&format!("use {b}")).await;
        let result = shop.run("select * from t").await.result.unwrap();
        shop.run(&format!("use {a}")).await;
        let saved = shop.save(result, &set("used")).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
        assert_eq!(names().await, ["x", "used", "x"], "{kind}");
        // Both at once: each value is from its own.
        let both =
            format!("select p.id, p.name, q.name as other from {a}.t p join {b}.t q on true");
        let result = shop.run(&both).await.result.unwrap();
        let origin = shop.origin(result).await;
        let schemas = origin.columns.iter().map(|its| {
            let source = its.source.as_ref().unwrap();
            source.schema.clone()
        });
        assert_eq!(schemas.collect::<Vec<_>>(), [&a, &a, &b].map(String::clone));
        for database in [&a, &b, &c] {
            shop.run(&format!("drop database {database}")).await;
        }
    }
}
