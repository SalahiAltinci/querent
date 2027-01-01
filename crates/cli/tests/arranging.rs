//! Sorts and filters the rows of results in all databases, as the Neovim plugin does.
#![allow(clippy::unwrap_used)]

mod common;

use std::{fs, time::Duration};

use common::home::{Home, good, is_there};
use querent_core::{Cell, NewValue, Row, RowChange, RowOrder, TransactionState};
use querent_protocol::{Client, ClientError, ClientKind, RpcError, code, methods::*};
use serde_json::Value;
use tokio::net::UnixStream;

const KINDS: [&str; 5] = ["postgres", "mysql", "mariadb", "sqlite", "oracle"];

fn kinds() -> impl Iterator<Item = &'static str> {
    KINDS.into_iter().filter(|kind| is_there(kind))
}

/// An engine with a connection to each database, and a name that only this test has.
struct World {
    client: Client,
    tail: String,
    home: Home,
}

impl World {
    async fn new() -> Self {
        let home = Home::new("");
        fs::write(home.path("lite.db"), "").unwrap();
        for (name, kind, port) in [
            ("postgres", "postgres", 54329),
            ("mysql", "mysql", 33069),
            ("mariadb", "mysql", 33079),
            ("oracle", "oracle", 15219),
            ("redis", "redis", 63799),
            ("sqlite", "sqlite", 0),
        ] {
            let lines = match kind {
                "sqlite" => format!("database = \"{}\"\n", home.path("lite.db").display()),
                "redis" => {
                    format!("host = \"127.0.0.1\"\nport = {port}\npassword = \"querent\"\n")
                }
                _ => format!(
                    "host = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
                     user = \"querent\"\npassword = \"querent\"\n"
                ),
            };
            for (name, more) in [
                (name.to_owned(), ""),
                (format!("{name}-live"), "production = true\n"),
                (format!("{name}-read"), "access = \"read-only\"\n"),
            ] {
                good(&home.add(&name, &format!("kind = \"{kind}\"\n{lines}{more}")));
            }
        }
        // Only an administrator can create databases there.
        for (name, port) in [("mysql", 33069), ("mariadb", 33079)] {
            let lines = format!(
                "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"querent\"\n\
                 user = \"root\"\npassword = \"querent\"\n"
            );
            good(&home.add(&format!("{name}-root"), &lines));
        }
        // Any command starts the engine.
        good(&home.run(&["connection", "list"]));
        let stream = UnixStream::connect(home.path("state/engine.sock"));
        let client = Client::initialize(stream.await.unwrap(), ClientKind::Editor);
        let tail = home.0.path().file_name().unwrap().to_string_lossy();
        Self {
            client: client.await.unwrap(),
            tail: tail.trim_start_matches(".tmp").to_lowercase(),
            home,
        }
    }

    async fn open(&self, connection: &str) -> Shop<'_> {
        let params = OpenParams {
            connection: connection.to_owned(),
        };
        let opened = self.client.request::<Open>(params).unwrap().await.unwrap();
        Shop {
            world: self,
            kind: connection.split('-').next().unwrap().to_owned(),
            connection: connection.to_owned(),
            session: opened.session,
            version: opened.version,
        }
    }
}

/// A session.
struct Shop<'w> {
    world: &'w World,
    connection: String,
    kind: String,
    session: u64,
    version: ProfileVersion,
}

fn rpc<T: std::fmt::Debug>(result: Result<T, ClientError>) -> RpcError {
    match result.unwrap_err() {
        ClientError::Rpc(error) => error,
        other => panic!("{other}"),
    }
}

/// `<null>` for a null.
fn texts(rows: &[Row]) -> Vec<Vec<String>> {
    let text = |cell: &Cell| cell.as_str().unwrap_or("<null>").to_owned();
    rows.iter()
        .map(|row| row.iter().map(text).collect())
        .collect()
}

fn by(column: usize, descending: bool) -> Option<RowOrder> {
    Some(RowOrder { column, descending })
}

/// Of an error of the database.
fn place(error: &RpcError) -> Option<u64> {
    error
        .data
        .as_ref()
        .and_then(|data| data["position"].as_u64())
}

impl Shop<'_> {
    fn table(&self, name: &str) -> String {
        format!("q6c2_{name}_{}", self.world.tail)
    }

    async fn run_as(
        &self,
        sql: &str,
        edit: impl FnOnce(&mut RunParams),
    ) -> Result<RunResult, ClientError> {
        let mut params = RunParams {
            confirmed: true,
            ..RunParams::new(self.session, sql)
        };
        edit(&mut params);
        self.world.client.request::<Run>(params).unwrap().await
    }

    async fn run(&self, sql: &str) -> RunResult {
        let result = self.run_as(sql, |_| {}).await;
        result.unwrap_or_else(|error| panic!("{}: {sql}: {error}", self.connection))
    }

    fn wanted(&self, result: u64, filter: &str, order: Option<RowOrder>) -> ArrangeParams {
        ArrangeParams {
            session: self.session,
            result,
            filter: Some(filter.to_owned()).filter(|filter| !filter.is_empty()),
            order,
            max_rows: None,
            max_cell: None,
            show_cell: None,
            connection: Some(self.connection.clone()),
            version: Some(self.version),
        }
    }

    async fn arrange(
        &self,
        result: u64,
        filter: &str,
        order: Option<RowOrder>,
    ) -> Result<RunResult, ClientError> {
        let params = self.wanted(result, filter, order);
        self.world.client.request::<Arrange>(params).unwrap().await
    }

    /// The first column of each row.
    async fn firsts(&self, result: u64, filter: &str, order: Option<RowOrder>) -> Vec<String> {
        let found = self.arrange(result, filter, order).await;
        let found = found.unwrap_or_else(|error| {
            panic!("{}: where {filter} by {order:?}: {error}", self.connection)
        });
        // The engine keeps only some.
        let params = ReleaseParams {
            result: found.result.unwrap(),
        };
        let released = self.world.client.request::<Release>(params);
        released.unwrap().await.unwrap();
        firsts(&found.rows)
    }

    async fn sort(&self, result: u64, order: Option<RowOrder>) -> Result<SortResult, ClientError> {
        let params = SortParams { result, order };
        self.world.client.request::<Sort>(params).unwrap().await
    }

    async fn condition(
        &self,
        result: u64,
        row: usize,
        column: usize,
    ) -> Result<String, ClientError> {
        let params = CellParams {
            result,
            row,
            column,
        };
        let found = self.world.client.request::<GetCondition>(params);
        found.unwrap().await.map(|found| found.text)
    }

    /// The engine sorts some values only with it, and otherwise soon leaves that to the database.
    async fn load_catalog(&self) {
        let params = CatalogParams {
            connection: self.connection.clone(),
            refresh: false,
        };
        let loaded = self.world.client.request::<GetCatalog>(params);
        loaded.unwrap().await.unwrap();
    }

    async fn drop(&self, table: &str) {
        self.run(&format!("drop table {table}")).await;
    }

    /// `id`, `name` and `points` for Ada, bob, Eve, Čapek and somebody without a name, who have
    /// 10, 9, 100, 9 and no points.
    async fn fill(&self) -> String {
        let table = self.table("c");
        let (text, more) = match self.kind.as_str() {
            "oracle" => ("varchar2(20)", ""),
            // The usual order of both knows accents, and that would hide mistakes here.
            "mysql" | "mariadb" => ("varchar(20)", " character set utf8mb4 collate utf8mb4_bin"),
            _ => ("varchar(20)", ""),
        };
        self.run(&format!(
            "create table {table} (id int primary key, name {text}, points int){more}"
        ))
        .await;
        for values in [
            "1, 'Ada', 10",
            "2, 'bob', 9",
            "3, 'Eve', 100",
            "4, 'Čapek', 9",
            "5, null, null",
        ] {
            self.run(&format!("insert into {table} values ({values})"))
                .await;
        }
        table
    }

    fn null_is_largest(&self) -> bool {
        matches!(self.kind.as_str(), "postgres" | "oracle")
    }

    /// What stands behind `select 1` in this database.
    fn dual(&self) -> &'static str {
        match self.kind.as_str() {
            "oracle" => " from dual",
            _ => "",
        }
    }
}

fn firsts(rows: &[Row]) -> Vec<String> {
    texts(rows)
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
}

/// The type of a column and some values as they are written in a statement. Without the sign `!`
/// in front of the type, the engine puts them in the same order as the database.
fn samples(kind: &str) -> Vec<(&'static str, Vec<&'static str>)> {
    match kind {
        "postgres" => vec![
            ("smallint", vec!["-3", "7", "10"]),
            (
                "bigint",
                vec!["9223372036854775807", "9223372036854775806", "-5"],
            ),
            (
                "numeric",
                vec![
                    "12345678901234567890.0000000001",
                    "-1.50",
                    "'NaN'",
                    "'Infinity'",
                ],
            ),
            (
                "numeric(30,10)",
                vec!["12345678901234567890.0000000001", "-1.5", "0.1"],
            ),
            ("real", vec!["0.1", "1e20", "'-Infinity'", "1.1754944e-38"]),
            (
                "double precision",
                vec!["0.30000000000000004", "'NaN'", "0.3", "1e-320"],
            ),
            (
                "!text",
                vec![
                    "E'it''s \\\\ \"x\"\\n\\tü😀 $1 :id ? --'",
                    "''",
                    "'abc'",
                    "'1'",
                ],
            ),
            ("!varchar(20)", vec!["' a '", "'null'", "'B'", "'a_b%c'"]),
            ("!char(5)", vec!["'ab'", "'abcde'"]),
            ("!name", vec!["'ab'", "'abcde'"]),
            ("boolean", vec!["true", "false"]),
            (
                "date",
                vec![
                    "'2024-02-29'",
                    "'0044-03-15 BC'",
                    "'0044-03-15'",
                    "'infinity'",
                ],
            ),
            (
                "timestamp",
                vec![
                    "'2024-02-29 23:59:59.123456'",
                    "'2024-01-01'",
                    "'-infinity'",
                ],
            ),
            (
                "timestamptz",
                vec![
                    "'2024-02-29 23:59:59.123456+00'",
                    "'2024-02-29 23:59:59+03'",
                    "'0001-01-01 BC'",
                ],
            ),
            ("time", vec!["'23:59:59.5'", "'00:00'", "'24:00'"]),
            (
                "timetz",
                vec!["'23:59:59+02'", "'00:00:00-05'", "'12:00+05:30'"],
            ),
            (
                "interval",
                vec![
                    "'1 mon 2 days 03:04:05'",
                    "'-1 second'",
                    "'32 days'",
                    "'-1 day 2:03'",
                    "'14 mons'",
                ],
            ),
            (
                "uuid",
                vec![
                    "'11111111-2222-3333-4444-555555555555'",
                    "'00000000-0000-0000-0000-000000000000'",
                    "'1e000000-0000-0000-0000-000000000000'",
                ],
            ),
            ("bytea", vec!["'\\x00ff27'", "'\\x'", "'\\x0a'"]),
            ("json", vec!["'{\"b\": 1,  \"a\": \"x\\\"y\"}'", "'[]'"]),
            ("!jsonb", vec!["'{\"a\": \"x\\\"y\"}'", "'null'", "'1.50'"]),
            ("int[]", vec!["'{1,3}'", "'{}'", "'{10}'", "'{1,20}'"]),
            ("!text[]", vec!["'{\"a,b\",it''s,\"\\\\\"}'", "'{NULL}'"]),
            (
                "inet",
                vec!["'10.0.0.10'", "'::1'", "'10.0.0.9'", "'9.1.1.1/8'"],
            ),
            ("cidr", vec!["'10.0.0.0/8'", "'::1'", "'10.0.0.0/24'"]),
            (
                "macaddr",
                vec!["'08:00:2b:01:02:03'", "'0a:00:2b:01:02:03'"],
            ),
            ("point", vec!["'(1,2.5)'", "'(0,0)'"]),
            ("int4range", vec!["'[1,5)'", "'[1,10)'", "'(,3)'", "'[2,)'"]),
            ("money", vec!["1234.5", "-1", "0.99", "-1000"]),
            ("xml", vec!["'<a>1</a>'", "'<b/>'"]),
            ("bit(4)", vec!["B'0101'", "B'1111'"]),
            ("!tsvector", vec!["'a b'", "'c:1'"]),
            ("oid", vec!["5", "4294967295"]),
        ],
        "sqlite" => vec![
            ("int", vec!["-3", "9223372036854775807", "10"]),
            (
                "!text",
                vec!["'it''s \\ \"x\" ü😀 $1 :id ? --'", "'007'", "''"],
            ),
            ("!varchar(20)", vec!["' a '", "''", "'B'"]),
            ("numeric", vec!["1.5", "7", "-10"]),
            ("real", vec!["0.1", "7.0", "1e300"]),
            ("date", vec!["'2024-02-29'", "'2024-01-01'", "1700000000"]),
            ("blob", vec!["x'00FF27'", "x''", "x'0a'"]),
            ("!json", vec!["'{\"a\": \"x\\\"y\"}'", "'[1]'"]),
            ("", vec!["5", "40", "1.25"]),
        ],
        "oracle" => vec![
            (
                "number",
                vec!["-12345678901234567890.123456789", "7", "1e-100"],
            ),
            ("number(10,2)", vec!["0.5", "-1", "-0.25"]),
            ("float", vec!["1.5", "100"]),
            (
                "binary_double",
                vec!["0.30000000000000004", "1e20", "binary_double_infinity"],
            ),
            ("binary_float", vec!["0.1", "binary_float_nan", "-5"]),
            (
                "!varchar2(60)",
                vec!["'it''s \\ \"x\" ü😀 $1 :id ? --'", "'&x'", "'a_b%c'"],
            ),
            ("!nvarchar2(20)", vec!["unistr('\\00fc')", "'a'"]),
            ("!char(5)", vec!["'ab'", "'abcde'"]),
            ("clob", vec!["'it''s' || chr(10) || 'long'", "'b'"]),
            ("nclob", vec!["'x'", "'b'"]),
            (
                "date",
                vec![
                    "timestamp '2024-02-29 23:59:59'",
                    "date '0044-03-15'",
                    "date '-0044-03-15'",
                ],
            ),
            (
                "timestamp",
                vec![
                    "timestamp '2024-02-29 23:59:59.123456'",
                    "timestamp '2024-01-01 00:00:00'",
                ],
            ),
            (
                "timestamp with time zone",
                vec![
                    "timestamp '2024-02-29 23:59:59.123456 +02:00'",
                    "timestamp '2024-02-29 22:30:00 +00:00'",
                    "timestamp '2024-02-29 23:00:00 Europe/Berlin'",
                ],
            ),
            (
                "timestamp with local time zone",
                vec![
                    "timestamp '2024-02-29 23:59:59 +02:00'",
                    "timestamp '2024-01-01 00:00:00 +00:00'",
                ],
            ),
            (
                "interval day to second",
                vec![
                    "interval '1 2:3:4.5' day to second",
                    "interval '-1' second",
                    "interval '11' day",
                ],
            ),
            (
                "interval year to month",
                vec![
                    "interval '1-2' year to month",
                    "interval '-3' year",
                    "interval '11' month",
                ],
            ),
            ("raw(10)", vec!["hextoraw('00FF27')", "hextoraw('AA')"]),
            ("boolean", vec!["true", "false"]),
            ("!json", vec!["'{\"a\":\"x\\\"y\"}'", "'[1,2]'"]),
        ],
        _ => vec![
            ("tinyint", vec!["-3", "7", "10"]),
            (
                "bigint unsigned",
                vec!["18446744073709551615", "0", "18446744073709551614"],
            ),
            (
                "decimal(30,10)",
                vec!["12345678901234567890.0000000001", "-1.5", "0.1"],
            ),
            ("float", vec!["0.1", "1e20", "-7"]),
            ("double", vec!["0.30000000000000004", "-1.5", "1e-300"]),
            (
                "!varchar(60)",
                vec!["'it''s \\\\ \"x\"\\n\\tü😀 $1 :id ? --'", "''", "'a_b%c'"],
            ),
            ("!char(5)", vec!["'ab'", "'abcde'"]),
            ("!text", vec!["'it''s \\\\'", "'b'"]),
            (
                "enum('z','it''s','a\\\\b,c','a')",
                vec!["'it''s'", "'a'", "'z'", "'a\\\\b,c'"],
            ),
            (
                "set('x','b','a')",
                vec!["'x,b,a'", "''", "'a'", "'x'", "'b'", "'x,b'"],
            ),
            ("date", vec!["'2024-02-29'", "'1000-01-01'"]),
            (
                "datetime(6)",
                vec!["'2024-02-29 23:59:59.123456'", "'2024-01-01'"],
            ),
            ("timestamp", vec!["'2024-02-29 23:59:59'", "'2024-01-01'"]),
            (
                "time",
                vec!["'-23:59:59'", "'100:00:00'", "'09:00:00'", "'-00:00:01'"],
            ),
            ("time(3)", vec!["'-23:59:59.5'", "'100:00:00.123'"]),
            ("year", vec!["2024", "1999"]),
            ("varbinary(10)", vec!["x'00FF27'", "x''", "x'0a'"]),
            ("binary(2)", vec!["x'00FF'", "x'2727'"]),
            ("blob", vec!["x'00FF27'", "x'27'"]),
            ("bit(10)", vec!["b'1000000101'", "1"]),
            ("!json", vec!["'{\"a\": \"x\\\\\"y\"}'", "'[]'"]),
        ],
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn every_value_is_found_by_the_condition_that_is_made_for_it() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.table("t");
        let samples = samples(kind);
        let columns = samples.iter().enumerate();
        let columns =
            columns.map(|(at, (name, _))| format!("c{at} {}", name.trim_start_matches('!')));
        let columns: Vec<String> = columns.collect();
        shop.run(&format!(
            "create table {table} (id int primary key, {})",
            columns.join(", ")
        ))
        .await;
        let most = samples
            .iter()
            .map(|(_, values)| values.len())
            .max()
            .unwrap();
        for row in 0..=most {
            let values = samples.iter();
            let values = values.map(|(_, values)| values.get(row).copied().unwrap_or("null"));
            let values: Vec<&str> = values.collect();
            shop.run(&format!(
                "insert into {table} values ({row}, {})",
                values.join(", ")
            ))
            .await;
        }
        let select = format!("select * from {table} order by id");
        let original = shop.run(&select).await;
        let result = original.result.unwrap();
        let before = texts(&original.rows);
        // Going through another query changes no value and no type.
        let all = shop.arrange(result, "1 = 1", None).await.unwrap();
        assert_eq!(texts(&all.rows), before, "{kind}");
        assert_eq!(all.columns, original.columns, "{kind}");

        for (at, (name, values)) in samples.iter().enumerate() {
            let column = at + 1;
            for row in 0..=values.len() {
                let about = format!("{kind} {name} {:?}", before[row][column]);
                let condition = shop.condition(result, row, column).await.unwrap();
                // Such as the infinity of Oracle, which no number stands for.
                if condition.ends_with(" = ") {
                    continue;
                }
                let found = shop.firsts(result, &condition, None).await;
                assert!(
                    found.contains(&row.to_string()),
                    "{about}: {condition}: {found:?}"
                );
                // Beginnings of long texts, and two values that are the same, can find more.
                let is_exact = condition.contains(" = ") || condition.ends_with("is null");
                let same = before
                    .iter()
                    .filter(|other| other[column] == before[row][column]);
                assert!(
                    !is_exact || found.len() == same.count(),
                    "{about}: {condition}: {found:?}"
                );
            }
        }
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_engine_sorts_as_the_database_does() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        for (at, (name, values)) in samples(kind).into_iter().enumerate() {
            if name.starts_with('!') {
                continue;
            }
            let table = shop.table(&format!("s{at}"));
            shop.run(&format!(
                "create table {table} (id int primary key, x {name})"
            ))
            .await;
            let all = [&values[..], &["null"]].concat();
            for (id, value) in all.iter().enumerate() {
                shop.run(&format!("insert into {table} values ({id}, {value})"))
                    .await;
            }
            if name.starts_with("enum") || name.starts_with("set") {
                shop.load_catalog().await;
            }
            let sql = format!("select * from {table} order by id");
            let result = shop.run(&sql).await.result.unwrap();
            for descending in [false, true] {
                let direction = if descending { " desc" } else { "" };
                let sql = format!("select id, x from {table} order by x{direction}, id");
                // Some types have no order.
                let Ok(expected) = shop.run_as(&sql, |_| {}).await else {
                    continue;
                };
                let sorted = shop.sort(result, by(1, descending)).await.unwrap();
                assert_eq!(
                    texts(&sorted.rows),
                    texts(&expected.rows),
                    "{kind} {name}{direction}"
                );
            }
            shop.drop(&table).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn texts_are_sorted_as_a_person_expects_it_everywhere() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let result = shop
            .run(&format!("select * from {table} order by id"))
            .await;
        let result = result.result.unwrap();
        let (up, down) = if shop.null_is_largest() {
            (["1", "2", "4", "3", "5"], ["5", "3", "4", "2", "1"])
        } else {
            (["5", "1", "2", "4", "3"], ["3", "4", "2", "1", "5"])
        };
        for (descending, expected) in [(false, up), (true, down)] {
            let sorted = shop.sort(result, by(1, descending)).await.unwrap();
            assert_eq!(firsts(&sorted.rows), expected, "{kind}");
            assert_eq!(sorted.row_count, 5);
            // The same when the database has to help, as soon as all rows are here.
            let found = shop.firsts(result, "1 = 1", by(1, descending)).await;
            assert_eq!(found, expected, "{kind}");
            let again = shop.sort(sorted.result, None).await.unwrap();
            assert_eq!(firsts(&again.rows), ["1", "2", "3", "4", "5"], "{kind}");
        }
        // Rows with the same value stay as they were.
        let sorted = shop.sort(result, by(2, true)).await.unwrap();
        let points: Vec<_> = firsts(&sorted.rows)
            .into_iter()
            .filter(|id| id != "5")
            .collect();
        assert_eq!(points, ["3", "1", "2", "4"], "{kind}");
        // The old result is as it was.
        let params = RowsParams {
            result,
            offset: 0,
            limit: 9,
        };
        let page = world.client.request::<Rows>(params).unwrap().await.unwrap();
        assert_eq!(firsts(&page.rows), ["1", "2", "3", "4", "5"]);
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_condition_and_an_order_go_around_any_query() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let dual = shop.dual();
        let limit = match kind {
            "oracle" => "fetch first 3 rows only",
            _ => "limit 3",
        };
        let recursive = match kind {
            "oracle" => "with",
            _ => "with recursive",
        };
        // The statement, a condition, the column for the order, and what comes first then.
        let mut queries = vec![
            (
                format!("select * from {table}"),
                "points = 9",
                0,
                vec!["4", "2"],
            ),
            (
                format!("SELECT * FROM {table};  -- all"),
                "points = 9",
                0,
                vec!["4", "2"],
            ),
            (
                format!("/* all */ select id, name -- and no more\nfrom {table} -- of it"),
                "id > 1 -- but the first",
                0,
                vec!["5", "4", "3", "2"],
            ),
            // Two columns of the same name, and one without any.
            (
                format!(
                    "select a.id, b.id, 7, a.points + b.points from {table} a \
                     join {table} b on b.id = a.id + 1"
                ),
                "id_2 > 2 and column_3 = 7",
                1,
                vec!["4", "3", "2"],
            ),
            // Its own order decides which rows there are, and the limit how many.
            (
                format!(
                    "select id, points from {table} where id < 5 order by points desc, id {limit}"
                ),
                "points < 100",
                0,
                vec!["2", "1"],
            ),
            (
                format!("with few as (select * from {table} where id < 4) select * from few"),
                "id > 1",
                0,
                vec!["3", "2"],
            ),
            (
                format!(
                    "{recursive} n (i) as (select 1{dual} union all select i + 1 from n where i < 5) \
                     select i, 'x' as x from n"
                ),
                "i between 2 and 4",
                0,
                vec!["4", "3", "2"],
            ),
            (
                format!("select 1 as a{dual} union select 2{dual} union all select 2{dual}"),
                "a = 2",
                0,
                vec!["2", "2"],
            ),
            (
                format!("select points, count(*) from {table} group by points having count(*) > 1"),
                "points = 9",
                0,
                vec!["9"],
            ),
            // The name that Querent would give to it.
            (
                format!("with result as (select * from {table}) select * from result"),
                "points = 9",
                0,
                vec!["4", "2"],
            ),
            // A condition with a query of its own, and one that isn't in parentheses.
            (
                format!("select * from {table}"),
                "1 = 2 or id in (select 3 from TABLE)",
                0,
                vec!["3"],
            ),
        ];
        if kind != "oracle" {
            queries.push((format!("(select * from {table})"), "id = 3", 0, vec!["3"]));
        }
        if kind != "oracle" {
            queries.push((
                "values (1, 'b'), (2, 'a')".to_owned(),
                "column_1 = 2",
                0,
                vec!["2"],
            ));
        }
        for (sql, condition, column, expected) in queries {
            // A parenthesis in front and a list of values have other names in each database.
            let run = match shop.run_as(&sql, |_| {}).await {
                Ok(run) => run,
                Err(_) if sql.starts_with(['(', 'v']) => continue,
                Err(error) => panic!("{kind}: {sql}: {error}"),
            };
            let columns = run.columns.unwrap();
            let condition = match columns[0].name.as_str() {
                "column1" => "column1 = 2",
                "1" if kind == "mysql" || kind == "mariadb" => "column_1 = 2",
                "column_0" => "column_0 = 2",
                _ => condition,
            };
            let condition = condition.replace("TABLE", &table);
            let result = run.result.unwrap();
            let found = shop.firsts(result, &condition, by(column, true)).await;
            assert_eq!(found, expected, "{kind}: {sql} where {condition}");
            // And each of them alone.
            let mut found = shop.firsts(result, &condition, None).await;
            found.sort_by(|a, b| b.cmp(a));
            assert_eq!(found, expected, "{kind}: {sql} where {condition}");
            let all = shop.firsts(result, "", by(0, false)).await;
            let sorted = shop.sort(result, by(0, false)).await.unwrap();
            assert_eq!(all, firsts(&sorted.rows), "{kind}: {sql}");
            // Every column can be named, whatever it is called.
            for column in 0..columns.len() {
                let condition = shop.condition(result, 0, column).await.unwrap();
                let found = shop.firsts(result, &condition, None).await;
                let first = run.rows[0][0].as_str().unwrap().to_owned();
                assert!(found.contains(&first), "{kind}: {sql} where {condition}");
            }
        }
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_condition_keeps_the_order_of_the_statement() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let mut statements = vec![
            (
                format!("select * from {table} order by points, id desc"),
                ["4", "2", "1", "3"],
            ),
            (
                format!(
                    "select a.id, b.id from {table} a join {table} b on a.id = b.id \
                     order by b.points, a.id desc"
                ),
                ["4", "2", "1", "3"],
            ),
            (
                format!("select id from {table} group by id, points order by points desc, id"),
                ["3", "1", "2", "4"],
            ),
            (
                format!("select * from {table} order by id desc -- x"),
                ["4", "3", "2", "1"],
            ),
        ];
        // The others don't know that.
        if matches!(kind, "postgres" | "mysql" | "mariadb") {
            let sql = format!("(select * from {table} order by id desc)");
            statements.push((sql, ["4", "3", "2", "1"]));
        }
        for (sql, expected) in statements {
            let run = shop.run(&sql).await;
            let result = run.result.unwrap();
            let filtered = shop.arrange(result, "id < 5", None).await.unwrap();
            assert_eq!(firsts(&filtered.rows), expected, "{kind}: {sql}");
            // Without the condition it is the statement again.
            let all = shop.firsts(filtered.result.unwrap(), "", None).await;
            assert_eq!(all, firsts(&run.rows), "{kind}: {sql}");
        }
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_database_sorts_what_was_cut() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let sql = format!("select * from {table} order by id");
        let cut = shop.run_as(&sql, |params| params.max_rows = Some(2)).await;
        let cut = cut.unwrap();
        assert!(cut.truncated);
        let result = cut.result.unwrap();
        let error = rpc(shop.sort(result, by(2, true)).await);
        assert_eq!(error.code, code::REFUSED);
        assert!(error.message.contains("only the first 2 rows"), "{error}");

        let params = ArrangeParams {
            max_rows: Some(2),
            ..shop.wanted(result, "points > 0", by(2, true))
        };
        let sorted = world.client.request::<Arrange>(params).unwrap();
        let sorted = sorted.await.unwrap();
        assert_eq!(firsts(&sorted.rows), ["3", "1"], "{kind}");
        assert!(sorted.truncated, "{kind}: there are two more");
        assert_eq!(sorted.row_count, 2);
        // Just as many as there are.
        let params = ArrangeParams {
            max_rows: Some(2),
            ..shop.wanted(result, "points > 9", by(2, false))
        };
        let sorted = world.client.request::<Arrange>(params).unwrap();
        let sorted = sorted.await.unwrap();
        assert_eq!(firsts(&sorted.rows), ["1", "3"], "{kind}");
        assert!(!sorted.truncated, "{kind}");
        // Now all rows are here, but not the order that they had without it.
        let result = sorted.result.unwrap();
        let again = shop.sort(result, by(1, true)).await.unwrap();
        assert_eq!(firsts(&again.rows), ["3", "1"], "{kind}");
        let error = rpc(shop.sort(again.result, None).await);
        assert_eq!(error.code, code::REFUSED);
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_enum_has_the_order_of_the_server_everywhere() {
    let world = World::new().await;
    for kind in ["postgres", "mysql", "mariadb"] {
        let shop = world.open(kind).await;
        let table = shop.table("enum");
        let values = "('low', 'normal', 'high', 'urgent')";
        let mut its = format!("enum {values}");
        if kind == "postgres" {
            let name = format!("{table}_p");
            shop.run(&format!("create type {name} as {its}")).await;
            its = name;
        }
        shop.run(&format!(
            "create table {table} (id int primary key, p {its})"
        ))
        .await;
        shop.run(&format!(
            "insert into {table} values (1, 'urgent'), (2, 'low'), (3, null), (4, 'high'), \
             (5, 'normal')"
        ))
        .await;
        let (up, down) = if shop.null_is_largest() {
            (["2", "5", "4", "1", "3"], ["3", "1", "4", "5", "2"])
        } else {
            (["3", "2", "5", "4", "1"], ["1", "4", "5", "2", "3"])
        };
        shop.load_catalog().await;
        let sql = format!("select id, p from {table} order by id");
        let all = shop.run(&sql).await.result.unwrap();
        let cut = shop.run_as(&sql, |params| params.max_rows = Some(2)).await;
        let cut = cut.unwrap().result.unwrap();
        for (descending, expected) in [(false, up), (true, down)] {
            let order = by(1, descending);
            let about = format!("{kind} {descending}");
            let sorted = shop.sort(all, order).await.unwrap();
            assert_eq!(firsts(&sorted.rows), expected, "{about}");
            // Filtered, and with the rows that weren't there before.
            for result in [all, cut] {
                let found = shop.firsts(result, "id > 0", order).await;
                assert_eq!(found, expected, "{about}");
            }
            let found = shop.firsts(cut, "", order).await;
            assert_eq!(found, expected, "{about}");
            // Cut once more, so that only the database has sorted them.
            let params = ArrangeParams {
                max_rows: Some(3),
                ..shop.wanted(all, "", order)
            };
            let sorted = world.client.request::<Arrange>(params).unwrap();
            assert_eq!(
                firsts(&sorted.await.unwrap().rows),
                expected[..3],
                "{about}"
            );
        }

        // A column of no table. PostgreSQL still has the enum there, and the others a text.
        let select = format!("select id, p from {table}");
        let union = format!("{select} union all {select}");
        let result = shop.run(&union).await.result.unwrap();
        let found = match shop.sort(result, by(1, false)).await {
            Ok(sorted) => firsts(&sorted.rows),
            Err(error) => {
                assert_eq!(rpc::<()>(Err(error)).code, code::REFUSED, "{kind}");
                shop.firsts(result, "", by(1, false)).await
            }
        };
        let up = if kind == "postgres" {
            up
        } else {
            ["3", "4", "2", "5", "1"]
        };
        let twice: Vec<&str> = up.iter().flat_map(|id| [*id, *id]).collect();
        assert_eq!(found, twice, "{kind}");
        shop.drop(&table).await;
        if kind == "postgres" {
            shop.run(&format!("drop type {its}")).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_column_with_its_table_is_told_without() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let sql = format!("select o.id, o.name from {table} o order by o.id");
        let result = shop.run(&sql).await.result.unwrap();
        for (condition, words) in [
            ("id > 0 and o.name = 'Ada'", "write `name` without `o.`"),
            (
                "id > 0 and o.points = 9",
                "this result has no column `points`",
            ),
        ] {
            let error = rpc(shop.arrange(result, condition, None).await);
            assert!(error.message.starts_with(words), "{kind}: {error}");
            assert_eq!(place(&error), Some(11), "{kind}: {condition}");
        }
        let error = rpc(shop.arrange(result, "id = 1 and and id = 2", None).await);
        assert_eq!(error.code, code::DATABASE, "{kind}: {error:?}");
        assert!(!error.message.contains("only reads"), "{kind}: {error}");
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn arranged_rows_can_still_be_changed() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let run = shop.run(&format!("select * from {table}")).await;
        let result = run.result.unwrap();
        let origin = async |result| {
            let params = OriginParams {
                result,
                hold: false,
            };
            let asked = world.client.request::<GetOrigin>(params);
            asked.unwrap().await.unwrap()
        };
        let before = origin(result).await;
        assert!(before.table.is_some(), "{kind}: {before:?}");
        let sorted = shop.sort(result, by(2, true)).await.unwrap().result;
        let filtered = shop.arrange(result, "points = 9", None).await.unwrap();
        assert_eq!(filtered.table, run.table, "{kind}");
        let both = shop.arrange(result, "points = 9", by(1, true)).await;
        let both = both.unwrap();
        assert_eq!(firsts(&both.rows), ["4", "2"], "{kind}");
        for (result, row, name) in [
            (sorted, usize::from(shop.null_is_largest()) + 1, "Ida"),
            (filtered.result.unwrap(), 0, "Ben"),
            (both.result.unwrap(), 0, "Karel"),
        ] {
            assert_eq!(origin(result).await, before, "{kind}");
            let changes = vec![RowChange::Update {
                row,
                values: vec![NewValue {
                    column: 1,
                    value: Some(name.to_owned()),
                }],
            }];
            let planned = world.client.request::<Changes>(ChangesParams {
                result,
                changes: changes.clone(),
            });
            let planned = planned.unwrap().await.unwrap();
            assert_eq!(planned.problems, [], "{kind}");
            let saved = world.client.request::<Save>(SaveParams {
                session: shop.session,
                result,
                changes,
                statements: planned.statements.into_iter().map(|one| one.text).collect(),
                confirmed: false,
                any_settings: false,
                connection: shop.connection.clone(),
                version: shop.version,
            });
            let saved = saved.unwrap().await.unwrap();
            assert_eq!(saved.outcome, SaveOutcome::Saved, "{kind}: {saved:?}");
            assert_eq!(texts(&saved.rows)[row][1], name, "{kind}");
            // Sorting goes on from what was saved.
            let again = shop.sort(saved.result.unwrap(), by(0, false)).await;
            let again = texts(&again.unwrap().rows);
            assert!(again.iter().any(|row| row[1] == name), "{kind}: {again:?}");
        }
        let rows = texts(
            &shop
                .run(&format!("select * from {table} order by id"))
                .await
                .rows,
        );
        let names: Vec<&str> = rows.iter().map(|row| row[1].as_str()).collect();
        assert_eq!(names, ["Ida", "Ben", "Eve", "Karel", "<null>"], "{kind}");
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_mistake_in_a_condition_shows_its_place_and_changes_nothing() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let begin = match kind {
            "oracle" => "set transaction read write",
            "mysql" | "mariadb" => "start transaction",
            _ => "begin",
        };
        let result = shop
            .run(&format!("select * from {table}"))
            .await
            .result
            .unwrap();
        shop.run(begin).await;
        shop.run(&format!("insert into {table} values (6, 'mine', 0)"))
            .await;
        for (condition, position, words) in [
            ("id = 1 and nam = 'x'", 11, "nam"),
            ("id = 1 and", 10, "missing"),
            ("id == = 1", 3, ""),
            ("(id = 1", 0, "`(`"),
            ("name = 'x", 7, "a quote"),
            ("id = 1 order by id", 7, "order by"),
            ("id = 1; drop table x", 6, "`;`"),
            ("id = 1) union (select 1", 6, "`)`"),
        ] {
            let error = rpc(shop.arrange(result, condition, None).await);
            assert_eq!(error.code, code::DATABASE, "{kind}: {condition}: {error:?}");
            // Oracle shows names in capitals.
            assert!(
                error.message.to_lowercase().contains(words),
                "{kind}: {condition}: {error}"
            );
            let found = place(&error);
            // Some point to the next word.
            assert!(
                found.is_some_and(|found| found.abs_diff(position) <= 3),
                "{kind}: {condition}: {error:?}"
            );
            // What the user has done before is still there.
            let rows = shop.firsts(result, "id = 6", None).await;
            assert_eq!(rows, ["6"], "{kind}: {condition}");
        }
        let run = shop.run(&format!("select * from {table}")).await;
        assert_eq!(run.transaction, TransactionState::Open, "{kind}");
        if kind == "postgres" {
            // What has kept the transaction alive is gone again.
            let release = shop.run_as("release savepoint querent_rows", |_| {}).await;
            let error = rpc(release);
            assert!(error.message.contains("does not exist"), "{error}");
        }
        shop.run("rollback").await;
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn only_what_certainly_reads_runs_again() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let result = shop
            .run(&format!("select * from {table}"))
            .await
            .result
            .unwrap();
        let condition = "id = nobody_knows(1)";
        let error = rpc(shop.arrange(result, condition, None).await);
        assert_eq!(error.code, code::DATABASE, "{kind}: {error:?}");
        assert!(
            error
                .message
                .contains("the function `nobody_knows` only reads"),
            "{kind}: {error}"
        );
        assert_eq!(place(&error), Some(5), "{kind}");

        let writes = match kind {
            "postgres" | "sqlite" | "mariadb" => {
                format!("insert into {table} values (7, 'x', 1) returning id, name")
            }
            // No write answers with rows there.
            _ => {
                shop.drop(&table).await;
                continue;
            }
        };
        let result = shop.run(&writes).await.result.unwrap();
        for filter in ["id = 7", ""] {
            let error = rpc(shop.arrange(result, filter, by(0, true)).await);
            assert!(error.message.contains("only a query"), "{kind}: {error}");
        }
        let error = rpc(shop.condition(result, 0, 0).await);
        assert!(error.message.contains("only a query"), "{kind}: {error}");
        // The engine has its rows, and needs nobody to sort them.
        let sorted = shop.sort(result, by(0, true)).await.unwrap();
        assert_eq!(firsts(&sorted.rows), ["7"]);
        let sql = format!("select * from {table} where id = 7");
        assert_eq!(shop.run(&sql).await.row_count, 1, "{kind}");
        shop.drop(&table).await;
    }
    let shop = world.open("postgres").await;
    let sequence = shop.table("seq");
    shop.run(&format!("create sequence {sequence}")).await;
    let next = format!("select nextval('{sequence}') as n");
    let result = shop.run(&next).await.result.unwrap();
    for error in [
        rpc(shop.arrange(result, "n = 1", None).await),
        rpc(shop.condition(result, 0, 0).await),
    ] {
        assert!(error.message.contains("may change something"), "{error}");
    }
    let next = shop.run(&next).await;
    assert_eq!(firsts(&next.rows), ["2"], "it has run only twice");
    shop.run(&format!("drop sequence {sequence}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_statement_with_another_meaning_by_now_is_refused() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let sql = format!("select * from {table} order by id");
        let result = shop.run(&sql).await.result.unwrap();
        // Somebody else changes the table. `add column` isn't for Oracle.
        let other = world.open(kind).await;
        other
            .run(&format!("alter table {table} add more int"))
            .await;
        let error = rpc(shop.arrange(result, "id = 1", None).await);
        assert!(
            error.message.contains("other columns by now"),
            "{kind}: {error:?}"
        );
        let result = shop.run(&sql).await.result.unwrap();
        assert_eq!(
            shop.firsts(result, "more is null and id = 1", None).await,
            ["1"]
        );
        shop.drop(&table).await;
    }
    // The same name means another table.
    let shop = world.open("postgres").await;
    let (table, schema) = (shop.fill().await, shop.table("schema"));
    shop.run(&format!("create schema {schema}")).await;
    shop.run(&format!(
        "create table {schema}.{table} as select * from {table}"
    ))
    .await;
    let sql = format!("select * from {table} order by id");
    let result = shop.run(&sql).await.result.unwrap();
    shop.run(&format!("set search_path = {schema}")).await;
    let error = rpc(shop.arrange(result, "id = 1", None).await);
    assert!(error.message.contains("other tables by now"), "{error:?}");
    shop.run(&format!("drop schema {schema} cascade")).await;
    shop.run("reset search_path").await;
    shop.drop(&table).await;
}

const AGAIN: &str = "Run the statement again first";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_filter_never_reads_another_table_of_the_same_name() {
    let world = World::new().await;
    for kind in ["mysql", "mariadb"] {
        let shop = world.open(&format!("{kind}-root")).await;
        let (a, b) = (shop.table("a"), shop.table("b"));
        for (database, rows) in [(&a, "(1, 'a'), (2, 'a')"), (&b, "(1, 'b')")] {
            for sql in [
                "create database DB",
                "create table DB.customers (id int primary key, name varchar(20))",
                &format!("insert into DB.customers values {rows}"),
            ] {
                shop.run(&sql.replace("DB", database)).await;
            }
        }
        shop.run(&format!("use {a}")).await;
        let read = async |sql: &str| shop.run(sql).await.result.unwrap();
        let all = read("select * from customers").await;
        let count = read("select count(*) as n from customers").await;
        // Nothing of this changes what the name means.
        for sql in [
            "set @id = 5",
            "set time_zone = '+00:00'",
            "update customers set name = 'x' where id = 9",
        ] {
            shop.run(sql).await;
        }
        assert_eq!(shop.firsts(all, "id < 9", None).await, ["1", "2"]);
        assert_eq!(shop.firsts(count, "n > 0", None).await, ["2"]);
        // A session that has always been there, but without this `use`.
        let second = world.open(&format!("{kind}-root")).await;
        let error = rpc(second.arrange(all, "id < 9", None).await);
        assert!(error.message.contains("an earlier session"), "{error}");

        shop.run(&format!("use {b}")).await;
        let culprit = format!("`use {b}` has run in this session");
        for result in [all, count] {
            // The last is how somebody gets more rows.
            for (filter, order) in [("1 = 1", None), ("", by(0, true)), ("", None)] {
                let error = rpc(shop.arrange(result, filter, order).await);
                assert!(error.message.contains(AGAIN), "{kind}: {error}");
                assert!(error.message.contains(&culprit), "{kind}: {error}");
                assert_eq!(place(&error), None);
            }
        }
        let all = read("select * from customers").await;
        assert_eq!(shop.firsts(all, "name = 'b'", None).await, ["1"]);
        shop.run("create temporary table customers (id int primary key)")
            .await;
        let error = rpc(shop.arrange(all, "id < 9", None).await);
        assert!(error.message.contains(AGAIN), "{kind}: {error}");
        for database in [a, b] {
            shop.run(&format!("drop database {database}")).await;
        }
    }

    let shop = world.open("postgres").await;
    let (table, schema) = (shop.fill().await, shop.table("names"));
    shop.run(&format!("create schema {schema}")).await;
    shop.run(&format!("create table {schema}.{table} (id int)"))
        .await;
    let count = format!("select count(*) as n from {table}");
    let read = async |sql: &str| shop.run(sql).await.result.unwrap();
    let all = read(&format!("select * from {table} order by id")).await;
    let before = read(&count).await;
    shop.run("set timezone = 'UTC'").await;
    assert_eq!(shop.firsts(before, "n > 0", None).await, ["5"]);
    shop.run("begin").await;
    shop.run(&format!("set search_path = {schema}")).await;
    let inside = read(&count).await;
    let error = rpc(shop.arrange(before, "true", None).await);
    assert!(error.message.contains(AGAIN), "{error}");
    shop.run("rollback").await;
    let error = rpc(shop.arrange(inside, "true", None).await);
    assert!(error.message.contains(AGAIN), "{error}");
    // Its columns say where they are from.
    assert_eq!(shop.firsts(all, "id < 3", None).await, ["1", "2"]);
    shop.run(&format!(
        "create temp table {table} (id int, name text, points int)"
    ))
    .await;
    let error = rpc(shop.arrange(all, "id < 3", None).await);
    assert!(error.message.contains("other tables by now"), "{error}");
    shop.run(&format!("drop table pg_temp.{table}")).await;
    shop.run(&format!("drop schema {schema} cascade")).await;
    shop.drop(&table).await;

    let shop = world.open("sqlite").await;
    let table = shop.fill().await;
    let read = async |sql: &str| shop.run(sql).await.result.unwrap();
    let all = read(&format!("select * from {table} order by id")).await;
    let count = read(&format!("select count(*) as n from {table}")).await;
    shop.run("create table unrelated (id int)").await;
    assert_eq!(shop.firsts(all, "id < 3", None).await, ["1", "2"]);
    shop.run(&format!(
        "create temp table {table} (id int, name text, points int)"
    ))
    .await;
    let error = rpc(shop.arrange(all, "id < 3", None).await);
    assert!(error.message.contains("other tables by now"), "{error}");
    let error = rpc(shop.arrange(count, "n > 0", None).await);
    assert!(error.message.contains(AGAIN), "{error}");

    // A column that is from no table any more is a sign too.
    shop.run(&format!("drop table temp.{table}")).await;
    let all = read(&format!("select * from {table} order by id")).await;
    shop.run(&format!(
        "create temp view {table} as select 1 as id, 'x' as name, 7 as points"
    ))
    .await;
    let error = rpc(shop.arrange(all, "id < 3", None).await);
    assert!(error.message.contains("other tables by now"), "{error}");
    shop.run(&format!("drop view temp.{table}")).await;

    // Two files can have the same name one after the other.
    let attach = async |file: &str| {
        let path = world.home.path(file);
        shop.run(&format!("attach '{}' as x", path.display())).await;
    };
    for (file, rows) in [("one.db", "(1), (2)"), ("two.db", "(7), (8)")] {
        fs::write(world.home.path(file), "").unwrap();
        attach(file).await;
        shop.run("create table x.t (id integer primary key)").await;
        shop.run(&format!("insert into x.t values {rows}")).await;
        shop.run("detach x").await;
    }
    attach("one.db").await;
    let all = read("select * from x.t").await;
    assert_eq!(shop.firsts(all, "id > 1", None).await, ["2"]);
    shop.run("detach x").await;
    attach("two.db").await;
    let error = rpc(shop.arrange(all, "id > 1", None).await);
    assert!(error.message.contains(AGAIN), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_filter_in_oracle_never_reads_another_table_of_the_same_name() {
    let world = World::new().await;
    let shop = world.open("oracle").await;
    let table = shop.fill().await;
    let sql = format!("select * from {table} order by id");
    let all = shop.run(&sql).await.result.unwrap();
    shop.run("alter session set nls_date_format = 'YYYY'").await;
    assert_eq!(shop.firsts(all, "id < 3", None).await, ["1", "2"]);
    for more in ["", "nls_date_format = 'YYYY' "] {
        let all = shop.run(&sql).await.result.unwrap();
        shop.run(&format!("alter session set {more}current_schema = SYSTEM"))
            .await;
        let error = rpc(shop.arrange(all, "id < 3", None).await);
        assert!(error.message.contains(AGAIN), "{more}: {error}");
        shop.run("alter session set current_schema = QUERENT").await;
    }

    // What has changed for good is the same in the next session.
    let (synonym, other) = (shop.table("s"), shop.table("o"));
    let shop = world.open("oracle").await;
    shop.run(&format!("create table {other} (id int)")).await;
    shop.run(&format!("create synonym {synonym} for {table}"))
        .await;
    let shop = world.open("oracle").await;
    let all = shop.run(&format!("select id from {synonym}")).await;
    shop.run(&format!("create or replace synonym {synonym} for {other}"))
        .await;
    let next = world.open("oracle").await;
    let error = rpc(next.arrange(all.result.unwrap(), "id < 3", None).await);
    assert!(error.message.contains("an earlier session"), "{error}");
    assert!(
        error.message.contains("create or replace synonym"),
        "{error}"
    );
    shop.run(&format!("drop synonym {synonym}")).await;
    shop.drop(&other).await;
    shop.drop(&table).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_function_can_rename_tables_wherever_it_runs() {
    let world = World::new().await;
    for kind in ["postgres", "mysql-root", "mariadb-root", "oracle"]
        .into_iter()
        .filter(|kind| is_there(kind))
    {
        let shop = world.open(kind).await;
        let (table, name) = (shop.fill().await, shop.table("f"));
        // What it does makes no difference, as long as nobody knows it.
        let create = match shop.kind.as_str() {
            "postgres" => "create function F() returns int language sql as 'select 1'",
            "oracle" => "create function F return number is begin return 1; end;",
            _ => "create function F() returns int deterministic return 1",
        };
        shop.run(&create.replace('F', &name)).await;
        let locks = format!("select id from {table} where {name}() = 1 for update");
        let statements = match shop.kind.as_str() {
            "postgres" => vec![
                locks,
                format!("explain analyze update {table} set points = {name}() where id = 9"),
            ],
            "oracle" => vec![locks],
            _ => vec![
                locks,
                format!("select id from {table} where {name}() = 1 lock in share mode"),
                format!("(select {name}()) for update"),
                format!("select {name}() into @x"),
            ],
        };
        for sql in statements {
            // No column says which table it is from.
            let count = shop
                .run(&format!("select count(*) as n from {table}"))
                .await;
            let count = count.result.unwrap();
            assert_eq!(shop.firsts(count, "n > 0", None).await, ["5"]);
            shop.run(&sql).await;
            let error = rpc(shop.arrange(count, "n > 0", None).await);
            assert!(error.message.contains(AGAIN), "{kind}: {sql}: {error}");
            assert!(error.message.contains(&sql[..15]), "{kind}: {sql}: {error}");
        }
        shop.run("rollback").await;
        shop.run(&format!("drop function {name}")).await;
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn whoever_makes_a_query_faster_can_filter_after_each_step() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let index = shop.table("i");
        let sql = format!("select a.id, b.name from {table} a join {table} b on a.id = b.id");
        let join = shop.run(&sql).await.result.unwrap();
        let mut steps = vec![format!("create index {index} on {table} (points, name)")];
        let more: &[&str] = match kind {
            "postgres" => &[
                "analyze T",
                "set work_mem = '8MB'",
                "set enable_seqscan = off",
                "reset enable_seqscan",
            ],
            "mysql" | "mariadb" => &[
                "analyze table T",
                "set sql_safe_updates = 0",
                "set autocommit = 1",
                "set optimizer_switch = 'mrr=on'",
            ],
            "oracle" => &[
                "analyze table T compute statistics",
                "alter session set optimizer_mode = first_rows_10",
            ],
            _ => &["analyze T"],
        };
        steps.extend(more.iter().map(|sql| sql.replace('T', &table)));
        steps.push(match kind {
            "mysql" | "mariadb" => format!("drop index {index} on {table}"),
            _ => format!("drop index {index}"),
        });
        for step in steps {
            shop.run(&step).await;
            let found = shop.firsts(join, "id < 3", by(0, false)).await;
            assert_eq!(found, ["1", "2"], "{kind}: {step}");
        }
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_import_can_give_a_name_another_meaning() {
    let world = World::new().await;
    let shop = world.open("mysql").await;
    let table = shop.fill().await;
    let all = shop.run(&format!("select id from {table}")).await;
    let params = ImportParams {
        session: shop.session,
        connection: shop.connection.clone(),
        version: shop.version,
        table: TableName {
            schema: String::new(),
            name: table.clone(),
        },
        columns: vec![ImportColumn {
            name: "id".to_owned(),
            type_name: "int".to_owned(),
        }],
        structure: None,
        create: None,
        confirmed: true,
    };
    let begun = world.client.request::<Import>(params).unwrap().await;
    let end = ImportEndParams {
        import: begun.unwrap().import,
        rows: 0,
    };
    let ended = world.client.request::<ImportEnd>(end).unwrap().await;
    assert_eq!(ended.unwrap().failure, None);
    let error = rpc(shop.arrange(all.result.unwrap(), "id < 3", None).await);
    assert!(error.message.contains("an import has run"), "{error}");
    shop.drop(&table).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn several_tables_behind_each_other_can_be_filtered_and_sorted() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let (one, two) = (shop.fill().await, shop.table("d"));
        shop.run(&format!("create table {two} as select * from {one}"))
            .await;
        shop.run(&format!("update {two} set id = id + 5")).await;
        let mut ways = vec!["union", "union all"];
        if matches!(kind, "postgres" | "sqlite") {
            ways.extend(["except", "intersect"]);
        }
        for way in ways {
            let sql = format!("select id, name from {one} {way} select id, name from {two}");
            let result = shop.run_as(&sql, |params| params.max_rows = Some(2)).await;
            let result = result.unwrap().result.unwrap();
            let expected: &[&str] = match way {
                "except" => &["4", "3"],
                "intersect" => &[],
                _ => &["6", "4", "3"],
            };
            let found = shop.firsts(result, "id in (3, 4, 6)", by(0, true)).await;
            assert_eq!(found, expected, "{kind} {way}");
            let sorted = shop.firsts(result, "", by(0, true)).await;
            let most = match way {
                "except" => Some("5"),
                "intersect" => None,
                _ => Some("10"),
            };
            let first = sorted.first().map(String::as_str);
            assert_eq!(first, most, "{kind} {way}");
        }
        for table in [one, two] {
            shop.drop(&table).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_function_of_oracle_without_parentheses_never_runs_from_a_condition() {
    let world = World::new().await;
    let shop = world.open("oracle").await;
    let (table, log, wipe) = (shop.fill().await, shop.table("log"), shop.table("w"));
    shop.run(&format!("create table {log} (id int)")).await;
    shop.run(&format!(
        "create function {wipe} return number is pragma autonomous_transaction; begin insert into \
         {log} values (1); commit; return 0; end;"
    ))
    .await;
    for statement in [
        format!("select * from {table}"),
        format!("select id, name from {table}"),
        format!("with x as (select * from {table}) select * from x"),
    ] {
        let result = shop.run(&statement).await.result.unwrap();
        for condition in [format!("{wipe} = 0"), format!("id = 1 or {wipe} = 0")] {
            let error = rpc(shop.arrange(result, &condition, None).await);
            let words = "is no column of this result";
            assert!(error.message.contains(words), "{statement}: {error}");
        }
    }
    let count = shop.run(&format!("select count(*) from {log}")).await;
    assert_eq!(firsts(&count.rows), ["0"]);
    shop.run(&format!("drop function {wipe}")).await;
    for table in [table, log] {
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn arranged_rows_keep_what_is_known_about_their_session() {
    let world = World::new().await;
    for kind in ["mysql", "mariadb"] {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let sql = format!("select id, name from {table} where name <> '\\\\'");
        let result = shop
            .run_as(&sql, |params| params.needs_escapes = true)
            .await;
        let result = result.unwrap().result.unwrap();
        let filtered = shop.arrange(result, "id < 3", None).await.unwrap().result;
        shop.run("set session sql_mode = 'NO_BACKSLASH_ESCAPES'")
            .await;
        for result in [result, filtered.unwrap()] {
            let error = rpc(shop.arrange(result, "id < 2", None).await);
            assert!(error.message.contains("NO_BACKSLASH_ESCAPES"), "{error}");
        }

        // A temporary table can be the one that these rows are from.
        let shop = world.open(kind).await;
        shop.run(&format!("create temporary table {table}_2 (id int)"))
            .await;
        let result = shop.run(&format!("select * from {table}")).await.result;
        let filtered = shop.arrange(result.unwrap(), "id < 3", None).await.unwrap();
        let params = OriginParams {
            result: filtered.result.unwrap(),
            hold: false,
        };
        let origin = world.client.request::<GetOrigin>(params).unwrap();
        let origin = origin.await.unwrap();
        let problem = origin.problem.unwrap_or_default();
        assert!(problem.contains("a temporary table"), "{kind}: {problem}");
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn other_connections_and_lost_results_are_told_apart() {
    let world = World::new().await;
    for kind in kinds() {
        // Nobody has to confirm a condition, not even here.
        for connection in [format!("{kind}-live"), format!("{kind}-read")] {
            let shop = world.open(&connection).await;
            let sql = format!("select 1 as a{0} union select 2{0}", shop.dual());
            let result = shop.run(&sql).await.result.unwrap();
            // In another session of the same connection, as when the first one is lost.
            let second = world.open(&connection).await;
            let found = second.firsts(result, "a > 1", None).await;
            assert_eq!(found, ["2"], "{connection}");
            let error = rpc(second.arrange(result + 1000, "a > 1", None).await);
            assert_eq!(error.code, code::OUTDATED, "{connection}");
            // Newer results have pushed its rows out, but the statement is still known.
            for _ in 0..25 {
                shop.run(&format!("select 7{}", shop.dual())).await;
            }
            let error = rpc(shop.sort(result, by(0, true)).await);
            assert_eq!(error.code, code::NOT_FOUND, "{connection}");
            let found = shop.firsts(result, "a < 9", by(0, true)).await;
            assert_eq!(found, ["2", "1"], "{connection}");
            let released = world.client.request::<Release>(ReleaseParams { result });
            let _ = released.unwrap().await;
            let error = rpc(shop.arrange(result, "a > 1", None).await);
            assert_eq!(error.code, code::OUTDATED, "{connection}");
            let other = world.open(kind).await;
            let error = rpc(other.arrange(result, "a > 1", None).await);
            assert_eq!(error.code, code::OUTDATED, "{connection}: {error}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn redis_can_only_sort() {
    let world = World::new().await;
    let shop = world.open("redis").await;
    let key = shop.table("list");
    shop.run(&format!("rpush {key} 10 9 b A")).await;
    let result = shop
        .run(&format!("lrange {key} 0 -1"))
        .await
        .result
        .unwrap();
    let sorted = shop.sort(result, by(0, false)).await.unwrap();
    assert_eq!(firsts(&sorted.rows), ["9", "10", "A", "b"]);
    for error in [
        rpc(shop.condition(result, 0, 0).await),
        rpc(shop.arrange(result, "x = 1", None).await),
    ] {
        assert!(
            error.message.starts_with("Redis knows no conditions"),
            "{error}"
        );
    }
    shop.run(&format!("del {key}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_condition_completes_the_columns_of_the_result() {
    let world = World::new().await;
    for kind in kinds() {
        let shop = world.open(kind).await;
        let table = shop.fill().await;
        let sql = format!("select id, name as nick, points from {table}");
        let result = shop.run(&sql).await.result.unwrap();
        let complete = async |text: &str| {
            let params = CompleteConditionParams {
                result,
                text: text.to_owned(),
                position: text.chars().count(),
            };
            let found = world.client.request::<CompleteCondition>(params);
            found.unwrap().await.unwrap()
        };
        let found = complete("name = 'ü' and ni").await;
        assert_eq!((found.start, found.end), (15, 17), "{kind}");
        assert_eq!(found.items[0].insert, "nick", "{kind}: {found:?}");
        assert_eq!(found.items[0].kind, "column");
        assert!(found.items[0].detail.is_some(), "{kind}: {found:?}");
        let all = complete("").await;
        let names: Vec<&str> = all.items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(names[..3], ["id", "nick", "points"], "{kind}: {names:?}");
        assert!(
            !names.contains(&"name") && !names.contains(&"result"),
            "{kind}: {names:?}"
        );
        shop.drop(&table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_condition_that_takes_too_long_can_be_cancelled() {
    let world = World::new().await;
    for kind in ["postgres", "mysql", "mariadb"] {
        let shop = world.open(kind).await;
        let result = shop.run("select 1 as a").await.result.unwrap();
        let slow = match kind {
            "postgres" => "pg_sleep(600) is not null",
            // No function that waits is known to only read.
            _ => {
                "(select count(*) from information_schema.columns a, information_schema.columns b, \
                 information_schema.columns c, information_schema.columns d) > 0"
            }
        };
        let params = shop.wanted(result, slow, None);
        let asked = world.client.request::<Arrange>(params).unwrap();
        // Whether it has begun by then makes no difference to the answer.
        tokio::time::sleep(Duration::from_millis(300)).await;
        asked.cancel();
        let error = rpc(asked.await);
        let data = error.data.clone().unwrap_or(Value::Null);
        assert_eq!(data["kind"], "cancelled", "{kind}: {error:?}");
        assert_eq!(shop.firsts(result, "a = 1", None).await, ["1"], "{kind}");
    }
}
