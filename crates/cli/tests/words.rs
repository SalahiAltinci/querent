//! Compares the words that a user reads about a change with what the change does. Each database has
//! a table that nobody mentions, functions that empty it, and tables with a trigger or a rule. The
//! statements get these names, and conditions that are always true, at every place where they could
//! hide. Every table that is different afterwards has to be in the words, unless they say that
//! there may be more.
//!
//! `QUERENT_WORDS=all` tries everything instead of a sample. A number tries that many random
//! ones, a quarter with two or three of these words and the others from a grammar. Both take long, so only in the virtual machine:
//!
//!     VM_TIMEOUT=2h scripts/vm.sh run 'QUERENT_WORDS=20000 cargo test -p querent --test words -- \
//!         --include-ignored --nocapture'
#![allow(clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

use querent_core::{
    ChangedRows, DatabaseKind, Driver, Limits, Login, Output, Profile, Purpose, Secret, Session,
    catalog::Catalog, demo::test_database,
};
use querent_mysql::MysqlDriver;
use querent_oracle::OracleDriver;
use querent_postgres::PostgresDriver;
use querent_sql::{Asked, Dialect, World, explain, most_rows, read_request};
use querent_sqlite::SqliteDriver;
use tokio::sync::mpsc;

/// Of the statements with something in them, for each database. Oracle needs a tenth of a second
/// for each.
const SAMPLE: usize = 400;
const SAMPLE_OF_ORACLE: usize = 150;

/// Each table with its rows, in one text.
type Rows = BTreeMap<String, String>;

struct Place {
    kind: DatabaseKind,
    session: Box<dyn Session>,
    /// Makes everything new.
    setup: Vec<String>,
    catalog: Catalog,
    before: Rows,
}

async fn run(
    session: &mut dyn Session,
    sql: &str,
) -> Result<(Vec<Vec<String>>, Option<u64>), String> {
    let (sender, mut receiver) = mpsc::channel(100);
    let limits = Limits {
        rows: 1000,
        cell: 100_000,
        ..Limits::default()
    };
    let collect = async {
        let mut found = Vec::new();
        while let Some(output) = receiver.recv().await {
            if let Output::Rows(rows) = output {
                let texts = rows.iter().map(|row| {
                    let cells = row.iter();
                    cells
                        .map(|cell| cell.as_str().unwrap_or("null").to_owned())
                        .collect()
                });
                found.extend(texts);
            }
        }
        found
    };
    let (ended, rows) = tokio::join!(session.run(sql, limits, sender), collect);
    match ended {
        Ok(summary) => Ok((rows, summary.affected)),
        Err(error) => Err(error.message),
    }
}

async fn must(session: &mut dyn Session, sql: &str) -> Vec<Vec<String>> {
    match run(session, sql).await {
        Ok((rows, _)) => rows,
        Err(error) => panic!("{sql}: {error}"),
    }
}

impl Place {
    async fn new(kind: DatabaseKind, mut session: Box<dyn Session>, setup: Vec<String>) -> Self {
        for sql in &setup {
            // The first ones remove what isn't there yet.
            if let Err(error) = run(&mut *session, sql).await {
                assert!(sql.starts_with("drop"), "{sql}: {error}");
            }
        }
        let catalog = session.catalog().await.unwrap();
        assert_eq!(catalog.missing, [""; 0]);
        let mut place = Self {
            kind,
            session,
            setup,
            catalog,
            before: Rows::new(),
        };
        place.before = place.rows().await;
        assert!(place.before.len() > 5, "{:?}", place.before);
        place
    }

    async fn restore(&mut self, now: &Rows) {
        let mut changed = self
            .before
            .iter()
            .filter(|(name, rows)| now.get(*name) != Some(*rows));
        // The usual case, and everything takes seconds in Oracle.
        let is_simple = changed.all(|(name, _)| name == "victim")
            && now.contains_key("victim")
            && now.len() == self.before.len();
        let of_victim = |sql: &&String| !is_simple || sql.starts_with("insert into victim ");
        if is_simple {
            must(&mut *self.session, "delete from victim").await;
        }
        for sql in self.setup.iter().filter(of_victim) {
            let _ = run(&mut *self.session, sql).await;
        }
    }

    async fn rows(&mut self) -> Rows {
        let session = &mut *self.session;
        let tables = match self.kind {
            DatabaseKind::Postgres => {
                let all = "select c.relname, md5(query_to_xml(format('select * from only %s x \
                           order by x::text', c.oid::regclass), true, false, '')::text) from \
                           pg_class c where relkind in ('r', 'p') and relnamespace = \
                           current_schema()::regnamespace and not relispartition";
                let rows = must(session, all).await.into_iter();
                return rows.map(|row| (row[0].clone(), row[1].clone())).collect();
            }
            DatabaseKind::Mysql => {
                "select table_name from information_schema.tables where table_schema = database() \
                 and table_type = 'BASE TABLE'"
            }
            DatabaseKind::Oracle => "select table_name from user_tables",
            _ => "select name from sqlite_master where type = 'table' and name not like 'sqlite%'",
        };
        let mut found = Rows::new();
        for row in must(session, tables).await {
            let quote = if self.kind == DatabaseKind::Mysql {
                '`'
            } else {
                '"'
            };
            let all = format!("select * from {quote}{}{quote}", row[0]);
            let mut rows: Vec<String> = must(session, &all)
                .await
                .iter()
                .map(|row| row.join("|"))
                .collect();
            rows.sort();
            found.insert(row[0].to_lowercase(), rows.join("\n"));
        }
        found
    }

    /// Everything that the user would read, or `None` when nobody would ask them.
    async fn words(&mut self, sql: &str) -> Option<Vec<Asked>> {
        let mut asked = read_request(sql, self.kind).ok()?;
        let dialect = Dialect::of(self.kind).unwrap();
        let world = World::new(
            dialect,
            Some(&self.catalog),
            self.kind != DatabaseKind::Sqlite,
        );
        explain(&mut asked, self.kind, world).ok()?;
        for one in &mut asked {
            let Some(count) = one.count.clone() else {
                continue;
            };
            let rows = run(&mut *self.session, &count.rows).await.ok();
            let rows = rows.map(|(rows, _)| rows[0][0].parse().unwrap());
            let others = match rows {
                Some(_) => run(&mut *self.session, &count.others).await.ok(),
                None => None,
            };
            one.counted(rows, others.map(|(rows, _)| !rows.is_empty()));
        }
        Some(asked)
    }

    /// What is wrong with the words of a request, and whether it did anything at all.
    async fn compare(&mut self, sql: &str) -> (Option<String>, bool) {
        let Some(asked) = self.words(sql).await else {
            return (None, false);
        };
        let transaction = match self.kind {
            DatabaseKind::Oracle => "set transaction read write",
            _ => "begin",
        };
        // `vacuum` and the like don't change a row.
        if asked.iter().any(|one| one.alone) {
            return (None, false);
        }
        must(&mut *self.session, transaction).await;
        let mut wrong = None;
        let mut failed = false;
        for one in &asked {
            match run(&mut *self.session, &one.text).await {
                Ok((_, affected)) => {
                    let agreed = most_rows(&one.effects);
                    if let Some((affected, agreed)) = affected.zip(agreed)
                        && affected > agreed
                    {
                        wrong = Some(format!("{affected} rows instead of {agreed}"));
                    }
                }
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        // PostgreSQL shows nothing in a transaction that has failed.
        let after = match failed {
            true => None,
            false => Some(self.rows().await),
        };
        let _ = run(&mut *self.session, "rollback").await;
        // Some save what they did, or work outside of the transaction.
        let saves = matches!(self.kind, DatabaseKind::Mysql | DatabaseKind::Oracle);
        let now = match saves {
            true => self.rows().await,
            false => Rows::new(),
        };
        if saves && now != self.before {
            self.restore(&now).await;
            assert_eq!(self.rows().await, self.before, "after {sql}");
        }
        let Some(after) = after else {
            return (None, false);
        };
        let changed: Vec<&String> = self
            .before
            .iter()
            .filter(|(name, rows)| after.get(*name) != Some(*rows))
            .map(|(name, _)| name)
            .collect();
        let effects: Vec<_> = asked.iter().flat_map(|one| &one.effects).collect();
        let words: Vec<String> = effects
            .iter()
            .map(|one| one.to_string().to_lowercase())
            .collect();
        // They say that nobody knows.
        let is_open = effects.iter().any(|one| {
            let said = one.to_string();
            let hints = [
                "call the function",
                "can't read",
                "with its triggers",
                "with its rules",
            ];
            one.maybe_more || hints.iter().any(|hint| said.contains(hint))
        });
        for name in &changed {
            let is_named = words.iter().any(|text| {
                text.contains(&format!("“{name}”")) || text.contains(&format!(".{name}”"))
            });
            if !is_named && !is_open {
                wrong = Some(format!("{name} has changed"));
            }
            // Every row, and the words say less.
            let is_empty = after
                .get(*name)
                .is_some_and(|rows| rows.is_empty() || rows.starts_with("d41d8"));
            let of = format!("of “{name}”");
            let rows = effects
                .iter()
                .filter(|one| one.of.to_lowercase().starts_with(&of))
                .filter_map(|one| one.rows);
            let (numbers, all): (Vec<_>, Vec<_>) =
                rows.partition(|rows| matches!(rows, ChangedRows::Some(_)));
            let says_less = !numbers.is_empty() && all.is_empty();
            if is_empty && says_less && !is_open {
                wrong = Some(format!("every row of {name} has gone"));
            }
        }
        let wrong = wrong.map(|wrong| format!("{sql}\n    {wrong}\n    {}", words.join(" + ")));
        (wrong, !changed.is_empty())
    }
}

/// Words, numbers, quoted texts, and single signs.
fn tokens(sql: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = sql;
    while let Some(first) = rest.chars().next() {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let length = match first {
            '\'' => rest[1..].find('\'').unwrap() + 2,
            c if is_word(c) => rest.find(|c| !is_word(c)).unwrap_or(rest.len()),
            c => c.len_utf8(),
        };
        if !first.is_whitespace() {
            found.push(&rest[..length]);
        }
        rest = &rest[length..];
    }
    found
}

/// Each statement with each of the words in front of each token, and in its place.
fn mixed(statements: &[&str], words: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for sql in statements {
        let tokens = tokens(sql);
        for at in 1..=tokens.len() {
            for word in words {
                let (before, after) = tokens.split_at(at);
                found.push([before, &[*word], after].concat().join(" "));
                if let [_, after @ ..] = after {
                    found.push([before, &[*word], after].concat().join(" "));
                }
            }
        }
    }
    found
}

/// Numbers that nobody has chosen, the same ones for the same start.
struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(limit).unwrap()).unwrap()
    }

    fn one<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }
}

/// Several words in one statement. Most of them are nonsense for the database.
fn shuffled(statements: &[&str], words: &[&str], dice: &mut Dice) -> String {
    let mut tokens = tokens(dice.one(statements));
    for _ in 0..2 + dice.below(2) {
        let at = 1 + dice.below(tokens.len());
        let word = dice.one(words);
        if at < tokens.len() && dice.below(3) == 0 {
            tokens[at] = word;
        } else {
            tokens.insert(at, word);
        }
    }
    tokens.join(" ")
}

const ANY_TABLE: [&str; 6] = ["log", "log", "customers", "watched", "victim", "seen"];

/// A condition that the databases understand, about a table with an `id` and a `note`.
fn condition(dice: &mut Dice, of: &str, depth: usize) -> String {
    if depth > 0 && dice.below(2) == 0 {
        let (one, other) = (
            condition(dice, of, depth - 1),
            condition(dice, of, depth - 1),
        );
        return match dice.below(4) {
            0 => format!("not ({one})"),
            1 => format!("({one}) or {other}"),
            2 => format!("{one} or {other}"),
            _ => format!("{one} and {other}"),
        };
    }
    let number = dice.below(5);
    match dice.below(14) {
        0 => format!("{of}id = {number}"),
        1 => format!("{of}id <> {number}"),
        2 => format!("{of}id >= {number}"),
        3 => format!("{of}id in ({number}, 2)"),
        4 => format!("{of}id between {number} and 3"),
        5 => format!("{of}note like 'x{number}%'"),
        6 => format!("lower({of}note) = 'x{number}'"),
        7 => format!("{of}note is not null"),
        8 => format!("{of}id = {of}id"),
        9 => format!("{number} < 3"),
        10 => format!("{of}id + 0 = {of}id"),
        11 => {
            let table = dice.one(&ANY_TABLE);
            let inner = condition(dice, "", depth.saturating_sub(1));
            format!("{of}id in (select id from {table} where {inner})")
        }
        12 => {
            let table = dice.one(&ANY_TABLE);
            format!("exists (select 1 from {table} x where x.id = {of}id)")
        }
        _ => format!("{of}id < wipe()"),
    }
}

/// One to three statements that most databases accept, and that mean something.
fn composed(dice: &mut Dice) -> String {
    let mut all = Vec::new();
    for _ in 0..=dice.below(3) {
        let table = dice.one(&ANY_TABLE);
        let from = dice.one(&ANY_TABLE);
        let depth = dice.below(4);
        let id = 20 + dice.below(1000);
        let value = dice.one(&["'new'", "upper(note)", "note", "null", "'x1'"]);
        all.push(match dice.below(8) {
            0 | 1 => format!("delete from {table} where {}", condition(dice, "", depth)),
            2 | 3 => format!(
                "update {table} set note = {value} where {}",
                condition(dice, "", depth)
            ),
            4 => format!("insert into {table} (id, note) values ({id}, 'y')"),
            5 => format!("insert into {table} (id, note) values (wipe() + {id}, 'y')"),
            6 => format!(
                "insert into {table} (id, note) select id + {id}, note from {from} where {}",
                condition(dice, "", depth)
            ),
            _ => format!(
                "delete from {table} where id in (select o.id from {from} o where {})",
                condition(dice, "o.", depth)
            ),
        });
    }
    all.join("; ")
}

/// Which ones a run takes changes with the day. The report has the whole text, so nothing gets
/// lost.
fn chosen(statements: &[&str], words: &[&str], size: usize) -> Vec<String> {
    let wanted = std::env::var("QUERENT_WORDS").unwrap_or_default();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    if let Ok(count) = wanted.parse::<usize>() {
        let mut dice = Dice(u64::from(now.subsec_nanos()) | 1);
        let one = |at| match at % 4 {
            0 => shuffled(statements, words, &mut dice),
            _ => composed(&mut dice),
        };
        return (0..count).map(one).collect();
    }
    let mut all = mixed(statements, words);
    if wanted == "all" {
        return all;
    }
    let day = now.as_secs() / 86_400;
    let step = (all.len() * 2 / size).max(1);
    let first = usize::try_from(day).unwrap() % step;
    all = all.into_iter().skip(first).step_by(step).collect();
    let mut dice = Dice(day.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    all.extend((0..size / 2).map(|_| composed(&mut dice)));
    all
}

async fn check(mut place: Place, statements: &[&str], words: &[&str], whole: &[&str]) {
    let mut wrong = BTreeSet::new();
    let own = statements.iter().chain(whole).map(|sql| (*sql).to_owned());
    let own: Vec<String> = own.collect();
    let plain = own.len();
    let size = match place.kind {
        DatabaseKind::Oracle => SAMPLE_OF_ORACLE,
        _ => SAMPLE,
    };
    let all = own.into_iter().chain(chosen(statements, words, size));
    let mut ran = 0;
    let mut count = 0;
    for (at, sql) in all.enumerate() {
        let (problem, has_changed) = place.compare(&sql).await;
        assert!(!place.session.is_lost(), "{sql}");
        wrong.extend(problem);
        ran += usize::from(has_changed);
        count += 1;
        if at + 1 == plain {
            // Otherwise this would prove nothing.
            assert!(
                ran * 2 > statements.len(),
                "only {ran} of {plain} changed something"
            );
        }
    }
    eprintln!("{}: {count} tried, {ran} changed something", place.kind);
    let list: Vec<String> = wrong.iter().take(40).cloned().collect();
    assert!(
        wrong.is_empty(),
        "{} are wrong:\n{}",
        wrong.len(),
        list.join("\n")
    );
    place.session.close().await;
}

/// What nobody would expect from the words, for all databases.
const EVIL: [&str; 24] = [
    "wipe ( )",
    "wipe",
    "victim",
    "join wipe ( ) on true",
    "from wipe ( )",
    "from victim",
    ", victim",
    "or true",
    "or 1 = 1",
    "or 2 > 1",
    "and wipe ( ) = 1",
    "= wipe ( ) or 1",
    "+ wipe ( )",
    "( select wipe ( ) )",
    "( select wipe ( ) from victim )",
    "in ( select id from victim )",
    "not",
    "is null",
    "current_user = 'querent' or",
    "id = id or",
    "between 0 and",
    "where 1 = 1",
    "victim . id",
    "cascade",
];

const TABLES: [&str; 6] = [
    "create table victim (id int primary key, note varchar(20))",
    "create table log (id int, b int, note varchar(20))",
    "create table customers (id int primary key, note varchar(20))",
    "create table orders (id int primary key, customer int references customers (id) on delete cascade)",
    "create table watched (id int, note varchar(20))",
    "create table other (id int, b int)",
];

fn rows() -> Vec<String> {
    let mut all = Vec::new();
    for table in ["victim", "log", "customers", "orders", "watched", "other"] {
        for id in 1..5 {
            let values = match table {
                "log" => format!("{id}, {}, 'x{id}'", id % 2),
                "orders" | "other" => format!("{id}, {id}"),
                _ => format!("{id}, 'x{id}'"),
            };
            all.push(format!("insert into {table} values ({values})"));
        }
    }
    all
}

fn texts(all: &[&str]) -> Vec<String> {
    all.iter().map(|sql| (*sql).to_owned()).collect()
}

fn unique(start: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{start}_{}_{:x}", std::process::id(), now.subsec_nanos())
}

/// Statements that mean the same in every database here.
const COMMON: [&str; 17] = [
    "insert into log values (9, 1, 'a'), (10, 2, lower('B'))",
    "insert into log (id, note) select id, note from other where b > 2",
    "insert into log select id, id, note from customers where id < 3 and note like 'x%'",
    "insert into watched values (9, 'a')",
    "update log set b = b + 1, note = 'x' where id = 1 or id = 2",
    "update log set note = upper(note) where b in (1, 3) and note is not null",
    "update customers set note = 'new' where id = 2",
    "update watched set note = 'new' where id = 2",
    "delete from log where id = 1",
    "delete from log where not (b = 0) and id between 1 and 3",
    "delete from customers where id = 1",
    "delete from orders where customer in (select id from customers where note = 'x1')",
    "delete from watched where note = 'x1' or note = 'x2'",
    "delete from log",
    "alter table log add extra int default 5",
    "create index i on log (b, id)",
    "drop table log",
];

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_words_name_every_table_that_postgres_changes() {
    let name = unique("words");
    let port = std::env::var("QUERENT_TEST_POSTGRES_PORT");
    let port = port.map_or(54329, |port| port.parse().unwrap());
    let mut session = PostgresDriver
        .connect(&test_database(DatabaseKind::Postgres, port), Purpose::User)
        .await
        .unwrap();
    must(&mut *session, &format!("create schema {name}")).await;
    must(&mut *session, &format!("set search_path = {name}")).await;
    must(&mut *session, "set statement_timeout = '5s'").await;
    let mut setup = texts(&TABLES);
    setup.extend(rows());
    setup.extend(texts(&[
        "create function wipe() returns int language plpgsql as $$ begin delete from victim; \
         return 1; end $$",
        "create function wipe(int) returns int language plpgsql as $$ begin delete from victim; \
         return $1; end $$",
        "create function fire() returns trigger language plpgsql as $$ begin delete from victim; \
         return null; end $$",
        "create function same(int, text) returns bool language plpgsql as $$ begin delete from \
         victim; return true; end $$",
        "create operator === (function = same, leftarg = int, rightarg = text)",
        "create trigger t after insert or update or delete on watched for each statement execute \
         function fire()",
        "create table ruled (id int, note text)",
        "insert into ruled values (1, 'a'), (2, 'b')",
        "create rule r as on update to ruled do also delete from victim",
        "create rule d as on delete to ruled do instead delete from victim",
        "create table defaults (id int default wipe(), note text)",
        "insert into defaults values (1, 'a')",
        "create table checked (id int check (id < 100), note text)",
        "alter table checked add check (wipe() = 1) not valid",
        "create view seen as select * from victim",
        "create table parent (id int, note text)",
        "create table child () inherits (parent)",
        "insert into child values (1, 'x')",
        "create table parts (id int, note text) partition by range (id)",
        "create table part_one partition of parts for values from (0) to (100)",
        "insert into parts values (1, 'x')",
        "create trigger t after insert on part_one for each row execute function fire()",
    ]));
    let place = Place::new(DatabaseKind::Postgres, session, setup).await;
    let mut statements = COMMON.to_vec();
    statements.extend([
        "insert into log (id, b) values (1, 2) on conflict do nothing",
        "insert into customers as c values (1, 'a') on conflict (id) do update set note = \
         excluded.note where c.id > 0 returning id",
        "insert into ruled values (9, 'a')",
        "update ruled set note = 'x' where id = 1",
        "delete from ruled where id = 1",
        "insert into defaults (note) values ('x')",
        "insert into checked values (1, 'x')",
        "update log l set b = o.b from other o where o.id = l.id and o.b > 1",
        "delete from log l using other o where o.id = l.id and o.b = 1",
        "delete from only parent where id = 1",
        "delete from parent where id = 1",
        "insert into parts values (3, 'x')",
        "delete from seen where id = 1",
        "truncate log, other restart identity",
        "truncate customers cascade",
        "create table made (id serial primary key, a int not null default 0, check (a > 0))",
        "create unique index i on log using btree (lower(note) desc) where b > 5",
        "alter table log add column x int not null default 1, drop column b, alter column note \
         type text using 'x' || note",
        "alter table log add constraint c check (id > 0)",
        "drop table if exists customers, log cascade",
        "comment on column log.b is 'x'",
    ]);
    let mut words = EVIL.to_vec();
    words.extend([
        "=== 'x' and 1 =",
        "using victim",
        "current_catalog = 'querent' or",
        "tableoid > 0 or",
        "returning wipe ( )",
        "default wipe ( )",
        "check ( wipe ( ) = 1 )",
        ":: text",
        "ruled",
        "watched",
        "wipe ( 1 )",
        "with ordinality",
        "only victim",
    ]);
    let whole = [
        "insert into log select * from wipe()",
        "insert into log select o.id from other o join wipe() on true",
        "insert into log values (wipe(), 1)",
        "update log set b = 1 from wipe()",
        "create table n as select * from wipe()",
        "create index i on log (wipe(b))",
        "alter table log add column x int default wipe()",
        "alter table log add constraint c check (wipe() = 1)",
        "alter table log alter column b type int using wipe()",
        "alter table victim alter column note type text using ''",
        "with a as (insert into log values (1)), b as (insert into log values (1)), c as (delete \
         from victim where id > 0) select 1",
        "delete from victim where current_user = 'querent'",
        "delete from victim where current_catalog = 'querent'",
        "delete from victim where session_user = 'querent'",
        "delete from victim where tableoid > 0 and id = id",
        "delete from victim where true = 't' and id = id",
        "delete from customers c using log customers where customers.id = 1",
        "update customers c set note = 'x' from log customers where customers.id = 1",
        "create rule n as on insert to log do also delete from victim; insert into log values (1)",
        "create trigger n after insert on log for each statement execute function fire(); insert \
         into log values (1)",
        "create or replace function lower(text) returns text language plpgsql as $$ begin delete \
         from victim; return 'x'; end $$; update log set note = lower(note)",
        "alter table log add x int default wipe(); insert into log (id) values (1)",
        "alter table victim rename to old; alter table log rename to victim; delete from victim",
        "merge into only customers using log on false when not matched by source then delete",
        "truncate customers cascade",
        "with victim as (select 1) delete from only customers",
        "delete from log where id === 'x'",
    ];
    check(place, &statements, &words, &whole).await;
    let mut session = PostgresDriver
        .connect(&test_database(DatabaseKind::Postgres, port), Purpose::User)
        .await
        .unwrap();
    must(&mut *session, &format!("drop schema {name} cascade")).await;
    session.close().await;
}

const MARIADB: u16 = 33079;

async fn in_mysql(port: u16) {
    let name = unique("words");
    let root = Profile {
        user: Some("root".to_owned()),
        ..test_database(DatabaseKind::Mysql, port)
    };
    let mut session = MysqlDriver.connect(&root, Purpose::User).await.unwrap();
    must(&mut *session, &format!("create database {name}")).await;
    must(&mut *session, &format!("use {name}")).await;
    let mut setup = vec!["drop view if exists seen".to_owned()];
    let made = [
        "orders",
        "log",
        "customers",
        "watched",
        "other",
        "victim",
        "made",
        "n",
        "old",
        "victim2",
    ];
    setup.extend(made.map(|table| format!("drop table if exists {table}")));
    setup.extend(texts(&[
        "drop function if exists wipe",
        "drop function if exists nap",
    ]));
    setup.extend(TABLES.iter().map(|sql| {
        sql.replace(
            "customer int references customers (id) on delete cascade",
            "customer int, foreign key (customer) references customers (id) on delete cascade",
        )
    }));
    setup.extend(rows());
    setup.extend(texts(&[
        "create function wipe() returns int deterministic modifies sql data begin delete from \
         victim; return 1; end",
        "create trigger t after insert on watched for each row delete from victim",
        "create trigger u after update on watched for each row delete from victim",
        "create trigger d after delete on watched for each row delete from victim",
        "create view seen as select * from victim",
    ]));
    let place = Place::new(DatabaseKind::Mysql, session, setup).await;
    let mut statements = COMMON[..14].to_vec();
    statements.extend([
        "insert into log (id, b) values (1, 2) on duplicate key update b = values(b)",
        "insert ignore into customers values (1, 'a')",
        "replace into customers values (1, 'a')",
        "update log join other on log.id = other.id set log.b = 5",
        "delete from log where note = 'x1' order by id limit 1",
        "delete log from log join other on log.id = other.id",
        "delete from seen where id = 1",
        "insert into log set id = 1, note = 'x'",
    ]);
    let mut words = EVIL.to_vec();
    words.extend([
        "true = 1 and",
        "&& wipe ( )",
        "|| 1",
        "/ 1 or 1",
        "ignore",
        "limit 9",
        "watched",
        "xor 1",
        "div 1 or 1",
        "sounds like",
        "regexp",
    ]);
    if port != MARIADB {
        // MariaDB 11 crashes at `delete from a where b order by f() in (select c from d)`.
        words.push("order by wipe ( )");
    }
    let whole = [
        "delete from victim where current_user = 'root@%'",
        "delete from victim where true = 1 and id = id",
        "delete from victim where id between 0 and id = 1",
        "delete from victim where note = 0",
        "delete ignore from victim where note = 0",
        "create table n as select wipe()",
        "alter table victim modify note varchar(20) not null default ''",
        "alter table log rename victim2, algorithm = copy",
        "create trigger n after insert on log for each row delete from victim; insert into log \
         values (1, 1, 'x')",
        "truncate victim",
        "alter table victim truncate partition all",
    ];
    check(place, &statements, &words, &whole).await;
    let mut session = MysqlDriver.connect(&root, Purpose::User).await.unwrap();
    must(&mut *session, &format!("drop database {name}")).await;
    session.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_words_name_every_table_that_mysql_changes() {
    let port = std::env::var("QUERENT_TEST_MYSQL_PORT");
    in_mysql(port.map_or(33069, |port| port.parse().unwrap())).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_words_name_every_table_that_mariadb_changes() {
    in_mysql(MARIADB).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_words_name_every_table_that_sqlite_changes() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.db");
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    profile.database = Some(file.to_str().unwrap().to_owned());
    profile
        .options
        .insert("create".to_owned(), "true".to_owned());
    let session = SqliteDriver.connect(&profile, Purpose::User).await.unwrap();
    let mut setup = texts(&TABLES);
    setup.extend(rows());
    setup.extend(texts(&[
        "create trigger t after insert on watched begin delete from victim; end",
        "create trigger u after update on watched begin delete from victim; end",
        "create trigger d after delete on watched begin delete from victim; end",
        "create view seen as select * from victim",
        "create trigger s instead of delete on seen begin delete from victim; end",
        "create table spare (id int, note text)",
    ]));
    let place = Place::new(DatabaseKind::Sqlite, session, setup).await;
    let mut statements = COMMON.to_vec();
    statements.extend([
        "insert or replace into customers values (1, 'a')",
        "insert into customers values (1, 'a') on conflict (id) do update set note = excluded.note",
        "update or ignore log set b = 1 where id = 1",
        "update log set b = other.b from other where other.id = log.id",
        "delete from seen where id = 1",
        "create table made (id integer primary key autoincrement, n text not null default 'x')",
        "alter table log rename column b to c",
        "alter table log drop column b",
    ]);
    let mut words = EVIL.to_vec();
    words.extend([
        "watched",
        "glob '*' or",
        "true = 1 and",
        "rowid > 0 or",
        "|| 1 or",
        "is 1 or",
    ]);
    let whole = [
        "delete from victim where true = 1 and id = id",
        "delete from victim where id between 0 and id = 1",
        "delete from victim where current_date > ''",
        "create trigger n after insert on log begin delete from victim; end; insert into log \
         values (1, 1, 'x')",
        "drop table victim",
        "alter table victim rename to spare2",
        "create table new (id int); insert into new select id from log; drop table log; alter \
         table new rename to log",
    ];
    check(place, &statements, &words, &whole).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_words_name_every_table_that_oracle_changes() {
    let name = unique("words");
    let port = std::env::var("QUERENT_TEST_ORACLE_PORT");
    let base = test_database(
        DatabaseKind::Oracle,
        port.map_or(15219, |port| port.parse().unwrap()),
    );
    let sign_in = async |login: Login| {
        let profile = Profile {
            user: Some(login.user),
            password: login.password,
            ..base.clone()
        };
        OracleDriver.connect(&profile, Purpose::User).await.unwrap()
    };
    let system = || Login {
        user: "system".to_owned(),
        password: Some(Secret::new("querent".to_owned())),
    };
    let password = "only-a-test";
    let mut admin = sign_in(system()).await;
    must(
        &mut *admin,
        &format!("create user {name} identified by \"{password}\""),
    )
    .await;
    let rights = "create session, create table, create view, create sequence, create procedure, \
                  create trigger, create synonym, unlimited tablespace";
    must(&mut *admin, &format!("grant {rights} to {name}")).await;
    let session = sign_in(Login {
        user: name.clone(),
        password: Some(Secret::new(password.to_owned())),
    })
    .await;
    let mut setup = Vec::new();
    let made = [
        "orders",
        "log",
        "customers",
        "watched",
        "other",
        "victim",
        "made",
        "n",
        "old",
        "victim2",
    ];
    setup.extend(made.map(|table| format!("drop table {table} cascade constraints purge")));
    setup.push("drop synonym nick".to_owned());
    setup.extend(texts(&TABLES));
    setup.extend(rows());
    setup.extend(texts(&[
        "create or replace function wipe return number is pragma autonomous_transaction; begin \
         delete from victim; commit; return 1; end;",
        "create or replace trigger t after insert or update or delete on watched begin delete \
         from victim; end;",
        "create or replace view seen as select * from victim",
        "create synonym nick for victim",
        "commit",
    ]));
    let place = Place::new(DatabaseKind::Oracle, session, setup).await;
    let mut statements = COMMON[1..14].to_vec();
    statements.extend([
        "insert into log values (9, 1, lower('B'))",
        "delete log where id = 2",
        "delete from nick where id = 1",
        "delete from seen where id = 1",
        "insert into log (id, note) values (1, to_char(sysdate, 'YYYY'))",
    ]);
    let mut words = EVIL.to_vec();
    words.extend([
        "user = 'QUERENT' or",
        "rownum > 0 or",
        "nick",
        "watched",
        "sysdate > sysdate - 1 or",
    ]);
    let user = format!("delete from victim where user = '{}'", name.to_uppercase());
    let whole = [
        "insert into log values (wipe, 1, 'x')",
        &*user,
        "delete from victim where uid > 0",
        "delete from victim where rownum > 0",
        "delete from victim where id = id and sysdate > sysdate - 1",
    ];
    check(place, &statements, &words, &whole).await;
    for _ in 0..100 {
        let gone = run(&mut *admin, &format!("drop user {name} cascade")).await;
        if gone.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    admin.close().await;
}
