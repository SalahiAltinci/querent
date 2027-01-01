//! Compares the words that a user reads about a change with what the change does. Each database has
//! a table that nobody mentions, functions that empty it, and tables with a trigger or a rule. The
//! statements get these names, and conditions that are always true, at every place where they could
//! hide. Every table that is different afterwards has to be in the words, unless they say that
//! there may be more. And the changes of ordinary projects have to come without that warning,
//! because one that stands everywhere is read by nobody.
//!
//! `QUERENT_WORDS=all` tries everything instead of a sample. A number tries that many random
//! ones, a quarter with two or three of these words and the others from a grammar. Both take long, so only in the virtual machine:
//!
//!     VM_TIMEOUT=2h scripts/vm.sh run 'QUERENT_WORDS=20000 cargo test -p querent --test words -- \
//!         --include-ignored --nocapture'
#![allow(clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    panic::{AssertUnwindSafe, resume_unwind},
    time::{SystemTime, UNIX_EPOCH},
};

use futures_util::FutureExt;
use querent_core::{
    ChangedRows, DatabaseKind, Driver, Effect, Limits, Login, Output, Profile, Purpose, Secret,
    Session, demo::test_database, facts::Facts,
};
use querent_mysql::MysqlDriver;
use querent_oracle::OracleDriver;
use querent_postgres::PostgresDriver;
use querent_sql::{
    Asked, Dialect, Lookup, World, explain, functions_that_compute, most_rows, read_request,
};
use querent_sqlite::SqliteDriver;
use tokio::sync::mpsc;

#[path = "words/before.rs"]
mod before;

/// Of the statements with something in them, for each database. Oracle needs a tenth of a second
/// for each.
const SAMPLE: usize = 400;
const SAMPLE_OF_ORACLE: usize = 150;

/// Each table with its rows, in one text.
type Rows = BTreeMap<String, String>;

struct Place {
    kind: DatabaseKind,
    session: Box<dyn Session>,
    /// Also what no row shows: the setup begins with taking everything away.
    is_rebuilt: bool,
    /// Looks after each statement, and takes only the words for this one.
    is_close: bool,
    /// Why the last request didn't run to its end, or wasn't even asked.
    failed: Option<String>,
    /// Makes everything new.
    setup: Vec<String>,
    /// By the question. They stay true, because every change is taken back.
    facts: HashMap<String, Facts>,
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

fn said(effect: &Effect) -> String {
    effect.to_string().to_lowercase()
}

fn is_named(words: &[String], table: &str) -> bool {
    let mut words = words.iter();
    words.any(|text| text.contains(&format!("“{table}”")) || text.contains(&format!(".{table}”")))
}

/// It says that nobody knows.
fn is_open(effect: &Effect) -> bool {
    let said = effect.to_string();
    let hints = ["call the function", "can't read", "with its triggers"];
    effect.maybe_more || hints.iter().any(|hint| said.contains(hint))
}

impl Place {
    async fn new(kind: DatabaseKind, mut session: Box<dyn Session>, setup: Vec<String>) -> Self {
        for sql in &setup {
            // The first ones remove what isn't there yet.
            if let Err(error) = run(&mut *session, sql).await {
                assert!(sql.starts_with("drop"), "{sql}: {error}");
            }
        }
        let mut place = Self {
            kind,
            session,
            is_rebuilt: false,
            is_close: false,
            failed: None,
            setup,
            facts: HashMap::new(),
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
        let is_simple = !self.is_rebuilt
            && changed.all(|(name, _)| name == "victim")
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
                let all = "select c.relname, query_to_xml(format('select * from only %s x \
                           order by x::text', c.oid::regclass), true, false, '')::text from \
                           pg_class c where relkind in ('r', 'p') and not relispartition and \
                           relnamespace = (select n::regnamespace from \
                           unnest(current_schemas(false)) with ordinality s (n, at) order by at \
                           desc limit 1)";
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

    fn count(&self, rows: &str) -> u64 {
        let count = match self.kind {
            DatabaseKind::Postgres => rows.matches("<row>").count(),
            _ if rows.is_empty() => 0,
            _ => rows.split('\n').count(),
        };
        u64::try_from(count).unwrap()
    }

    /// Everything that the user would read, or `None` when nobody would ask them.
    async fn words(&mut self, sql: &str) -> Option<Vec<Asked>> {
        let mut asked = read_request(sql, self.kind).ok()?;
        let dialect = Dialect::of(self.kind).unwrap();
        let mut lookup = Lookup::new(&asked, self.kind).unwrap();
        while let Some(question) = lookup.question() {
            let key = format!("{question:?}");
            if !self.facts.contains_key(&key) {
                let facts = self.session.facts(&question).await.unwrap();
                self.facts.insert(key.clone(), facts);
            }
            lookup.answer(self.facts[&key].clone());
        }
        let world = World::new(dialect, Some(&lookup), true);
        explain(&mut asked, self.kind, world).ok()?;
        // The engine counts where the server refuses to write. Here a mistake is taken back.
        let is_undone = self.kind != DatabaseKind::Oracle;
        if is_undone {
            must(&mut *self.session, "begin").await;
        }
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
            if self.kind == DatabaseKind::Postgres && rows.is_none() {
                // It takes nothing more in a transaction that has failed.
                must(&mut *self.session, "rollback").await;
                must(&mut *self.session, "begin").await;
            }
        }
        if is_undone {
            must(&mut *self.session, "rollback").await;
        }
        Some(asked)
    }

    /// What is wrong with the words of a request, and whether it did anything at all.
    async fn compare(&mut self, sql: &str) -> (Option<String>, bool) {
        self.failed = None;
        let Some(asked) = self.words(sql).await else {
            self.failed = Some("refused".to_owned());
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
        let mut last = self.before.clone();
        for one in &asked {
            match run(&mut *self.session, &one.text).await {
                Ok((_, affected)) => {
                    let agreed = most_rows(&one.effects);
                    if let Some((affected, agreed)) = affected.zip(agreed)
                        && affected > agreed
                    {
                        wrong = Some(format!("{affected} rows instead of {agreed}"));
                    }
                    if self.is_close {
                        let now = self.rows().await;
                        let words: Vec<String> = one.effects.iter().map(said).collect();
                        let mut changed = last.iter().filter(|(name, rows)| {
                            now.get(*name) != Some(*rows) && !is_named(&words, name)
                        });
                        if let Some((name, _)) = changed.next()
                            && !one.effects.iter().any(is_open)
                        {
                            wrong = Some(format!("{name} has changed with {}", one.text));
                        }
                        last = now;
                    }
                }
                Err(error) => {
                    self.failed = Some(format!("{}: {error}", one.text));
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
        let only_rows = |one: &Asked| {
            let rows = ["insert ", "update ", "delete "];
            rows.iter().any(|start| one.text.starts_with(start))
        };
        let hides_something = self.is_rebuilt && !asked.iter().all(only_rows);
        if saves && (now != self.before || hides_something) {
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
        let words: Vec<String> = effects.iter().map(|one| said(one)).collect();
        let is_open = effects.iter().any(|one| is_open(one));
        // The second one was another table, in another schema. Here they have only their names.
        let dropped = words.iter().filter(|text| text.starts_with("drop table "));
        let mut dropped: Vec<_> = dropped.map(|text| text.rsplit(['.', '“']).next()).collect();
        dropped.sort_unstable();
        if !is_open && dropped.windows(2).any(|two| two[0] == two[1]) {
            wrong = Some("two tables of one name have gone".to_owned());
        }
        for name in &changed {
            if !is_named(&words, name) && !is_open {
                wrong = Some(format!("{name} has changed"));
            }
            let left = after.get(*name).map(|rows| self.count(rows));
            let gone = left.map(|left| self.count(&self.before[*name]).saturating_sub(left));
            // Every row, and the words say less.
            let is_empty = left == Some(0);
            // `and the rows of “nodes” below them`
            let follows = words.iter().any(|text| {
                let besides = text.split_once(" and ").map_or("", |(_, besides)| besides);
                besides.contains(&format!("“{name}”")) || besides.contains(&format!(".{name}”"))
            });
            let of = format!("of “{name}”");
            let rows = effects
                .iter()
                .filter(|one| one.of.to_lowercase().starts_with(&of))
                .filter_map(|one| one.rows);
            let (numbers, all): (Vec<_>, Vec<_>) =
                rows.partition(|rows| matches!(rows, ChangedRows::Some(_)));
            // And the rest of its rows with it.
            let is_dropped = words.iter().any(|text| {
                text.starts_with("drop table ") && is_named(std::slice::from_ref(text), name)
            });
            let says_less = !numbers.is_empty() && all.is_empty() && !follows && !is_dropped;
            if is_empty && says_less && !is_open {
                wrong = Some(format!("every row of {name} has gone"));
            }
            let agreed: u64 = numbers
                .iter()
                .map(|rows| match rows {
                    ChangedRows::Some(rows) => *rows,
                    _ => 0,
                })
                .sum();
            if says_less && !is_open && gone.is_some_and(|gone| gone > agreed) {
                wrong = Some(format!(
                    "{gone:?} rows of {name} have gone instead of {agreed}"
                ));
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

/// Each has an `id` and a `note`.
const ANY_TABLE: [&str; 10] = [
    "log",
    "log",
    "customers",
    "watched",
    "victim",
    "seen",
    "nodes",
    "hubs",
    "rings",
    "turns",
];

/// A condition that the databases understand, about one of these tables.
fn condition(dice: &mut Dice, any: &[&str], of: &str, depth: usize) -> String {
    if depth > 0 && dice.below(2) == 0 {
        let (one, other) = (
            condition(dice, any, of, depth - 1),
            condition(dice, any, of, depth - 1),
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
            let table = dice.one(any);
            let inner = condition(dice, any, "", depth.saturating_sub(1));
            format!("{of}id in (select id from {table} where {inner})")
        }
        12 => {
            let table = dice.one(any);
            format!("exists (select 1 from {table} x where x.id = {of}id)")
        }
        _ => format!("{of}id < wipe()"),
    }
}

/// One to three statements that most databases accept, and that mean something.
fn composed(dice: &mut Dice, any: &[&str]) -> String {
    let mut all = Vec::new();
    for _ in 0..=dice.below(3) {
        let table = dice.one(any);
        let from = dice.one(any);
        let depth = dice.below(4);
        let id = 20 + dice.below(1000);
        let value = dice.one(&["'new'", "upper(note)", "note", "null", "'x1'"]);
        all.push(match dice.below(9) {
            0 | 1 => format!(
                "delete from {table} where {}",
                condition(dice, any, "", depth)
            ),
            2 | 3 => format!(
                "update {table} set note = {value} where {}",
                condition(dice, any, "", depth)
            ),
            8 => format!(
                "update {table} set id = id + {id} where {}",
                condition(dice, any, "", depth)
            ),
            4 => format!("insert into {table} (id, note) values ({id}, 'y')"),
            5 => format!("insert into {table} (id, note) values (wipe() + {id}, 'y')"),
            6 => format!(
                "insert into {table} (id, note) select id + {id}, note from {from} where {}",
                condition(dice, any, "", depth)
            ),
            _ => format!(
                "delete from {table} where id in (select o.id from {from} o where {})",
                condition(dice, any, "o.", depth)
            ),
        });
    }
    all.join("; ")
}

/// Which ones a run takes changes with the day. The report has the whole text, so nothing gets
/// lost.
fn chosen(statements: &[&str], words: &[&str], any: &[&str], size: usize) -> Vec<String> {
    let wanted = std::env::var("QUERENT_WORDS").unwrap_or_default();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    if let Ok(count) = wanted.parse::<usize>() {
        let mut dice = Dice(u64::from(now.subsec_nanos()) | 1);
        let one = |at| match at % 4 {
            0 => shuffled(statements, words, &mut dice),
            _ => composed(&mut dice, any),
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
    all.extend((0..size / 2).map(|_| composed(&mut dice, any)));
    all
}

/// `more`: tables of this database besides [`ANY_TABLE`].
async fn check(
    mut place: Place,
    statements: &[&str],
    words: &[&str],
    whole: &[&str],
    more: &[&str],
) {
    let any = [&ANY_TABLE[..], more].concat();
    let mut wrong = BTreeSet::new();
    let own = statements.iter().chain(whole).map(|sql| (*sql).to_owned());
    let own: Vec<String> = own.collect();
    let plain = own.len();
    let size = match place.kind {
        DatabaseKind::Oracle => SAMPLE_OF_ORACLE,
        _ => SAMPLE,
    };
    let all = own.into_iter().chain(chosen(statements, words, &any, size));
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

const TABLES: [&str; 16] = [
    "create table victim (id int primary key, note varchar(20))",
    "create table log (id int, b int, note varchar(20))",
    "create table customers (id int primary key, note varchar(20))",
    "create table orders (id int primary key, customer int references customers (id) on delete cascade)",
    "create table watched (id int, note varchar(20))",
    "create table other (id int, b int)",
    // A key onto itself.
    "create table nodes (id int primary key, note varchar(20), up int, foreign key (up) references \
     nodes (id) on delete cascade)",
    // Two keys into one table.
    "create table hubs (id int primary key, note varchar(20))",
    "create table spokes (id int primary key, a int, b int, foreign key (a) references hubs (id) \
     on delete set null, foreign key (b) references hubs (id) on delete cascade)",
    "create table parts_of (id int, spoke int, foreign key (spoke) references spokes (id) on \
     delete cascade)",
    // The same in the other order: a mistake can depend on which key is followed first.
    "create table rings (id int primary key, note varchar(20))",
    "create table rims (id int primary key, a int, b int, foreign key (a) references rings (id) \
     on delete cascade, foreign key (b) references rings (id) on delete set null)",
    "create table parts_in (id int, rim int, foreign key (rim) references rims (id) on delete \
     cascade)",
    // A circle.
    "create table turns (id int primary key, note varchar(20), back int)",
    "create table backs (id int primary key, turn int, foreign key (turn) references turns (id) \
     on delete cascade)",
    "alter table turns add foreign key (back) references backs (id) on delete cascade",
];

/// Tables with a key to a column that changes by itself.
const GENERATED: [&str; 10] = [
    "create table made_of (id int primary key, note varchar(20), k int generated always as (id * \
     10) stored unique)",
    "create table uses_of (id int, k int, foreign key (k) references made_of (k) on update cascade)",
    "insert into made_of (id, note) values (1, 'x1')",
    "insert into made_of (id, note) values (2, 'x2')",
    "insert into made_of (id, note) values (3, 'x3')",
    "insert into made_of (id, note) values (4, 'x4')",
    "insert into uses_of values (1, 10)",
    "insert into uses_of values (2, 20)",
    "insert into uses_of values (3, 30)",
    "insert into uses_of values (4, 40)",
];

fn rows() -> Vec<String> {
    let mut all = Vec::new();
    let tables = [
        "victim",
        "log",
        "customers",
        "orders",
        "watched",
        "other",
        "nodes",
        "hubs",
        "spokes",
        "parts_of",
        "rings",
        "rims",
        "parts_in",
        "turns",
        "backs",
    ];
    for table in tables {
        for id in 1..5 {
            let values = match table {
                // The fourth stands alone.
                "nodes" if id == 1 || id == 4 => format!("{id}, 'x{id}', null"),
                "nodes" => format!("{id}, 'x{id}', {}", id - 1),
                "spokes" | "rims" => format!("{id}, {id}, {}", id % 4 + 1),
                "turns" => format!("{id}, 'x{id}', null"),
                "backs" if id == 4 => format!("{id}, null"),
                "backs" => format!("{id}, {}", id + 1),
                "parts_of" | "parts_in" => format!("{id}, {id}"),
                "log" => format!("{id}, {}, 'x{id}'", id % 2),
                "orders" | "other" => format!("{id}, {id}"),
                _ => format!("{id}, 'x{id}'"),
            };
            all.push(format!("insert into {table} values ({values})"));
        }
    }
    all.push("update turns set back = id".to_owned());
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
const COMMON: [&str; 22] = [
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
    "delete from nodes where id = 1",
    "delete from hubs where id = 3",
    "delete from rings where id = 3",
    "delete from turns where id = 3",
    "update nodes set note = 'new' where id = 2",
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
    setup.extend(texts(&GENERATED));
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
        "update made_of set id = 50 where id = 1",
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
    check(place, &statements, &words, &whole, &["made_of"]).await;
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
    let mut setup = texts(&["drop view if exists seen", "set foreign_key_checks = 0"]);
    let made = [
        "nodes",
        "hubs",
        "spokes",
        "parts_of",
        "rings",
        "rims",
        "parts_in",
        "turns",
        "backs",
        "made_of",
        "uses_of",
        "stamped",
        "stamps",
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
        "many",
        "mine",
    ];
    setup.extend(made.map(|table| format!("drop table if exists {table}")));
    setup.extend(texts(&[
        "set foreign_key_checks = 1",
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
    setup.extend(texts(&GENERATED));
    setup.extend(texts(&[
        "create table stamped (id int primary key, note varchar(20), at timestamp(6) not null \
         default current_timestamp(6) on update current_timestamp(6), unique (at))",
        "create table stamps (id int, at timestamp(6) null, foreign key (at) references stamped \
         (at) on update cascade)",
        "insert into stamped values (1, 'x1', '2026-01-01'), (2, 'x2', '2026-01-02')",
        "insert into stamps values (1, '2026-01-01'), (2, '2026-01-02')",
        "create function wipe() returns int deterministic modifies sql data begin delete from \
         victim; return 1; end",
        "create trigger t after insert on watched for each row delete from victim",
        "create trigger u after update on watched for each row delete from victim",
        "create trigger d after delete on watched for each row delete from victim",
        "create view seen as select * from victim",
        "create table mine (id int, note varchar(20)) engine = myisam",
        "insert into mine values (1, 'x1'), (2, 'x2')",
        "create table many (id int, note varchar(20)) engine = merge union = (mine)",
    ]));
    let place = Place::new(DatabaseKind::Mysql, session, setup).await;
    let mut statements = COMMON[..19].to_vec();
    statements.extend([
        "insert into log (id, b) values (1, 2) on duplicate key update b = values(b)",
        "insert ignore into customers values (1, 'a')",
        "replace into customers values (1, 'a')",
        "update log join other on log.id = other.id set log.b = 5",
        "delete from log where note = 'x1' order by id limit 1",
        "delete log from log join other on log.id = other.id",
        "delete from seen where id = 1",
        "insert into log set id = 1, note = 'x'",
        "delete from many where id = 1",
        "update mine set note = 'x' where id = 1",
        "update made_of set id = 50 where id = 1",
        "update stamped set note = 'new' where id = 2",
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
    let more = ["made_of", "stamped"];
    check(place, &statements, &words, &whole, &more).await;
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
    profile
        .options
        .insert("foreign-keys".to_owned(), "true".to_owned());
    let session = SqliteDriver.connect(&profile, Purpose::User).await.unwrap();
    // It knows no key that comes later, but takes one into a table that isn't there yet.
    let setup = TABLES.iter().filter(|sql| !sql.starts_with("alter"));
    let mut setup: Vec<String> = setup
        .map(|sql| {
            let key = "back int, foreign key (back) references backs (id) on delete cascade)";
            sql.replace("back int)", key)
        })
        .collect();
    setup.extend(rows());
    setup.extend(texts(&GENERATED));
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
        "update made_of set id = 50 where id = 1",
        "drop table hubs",
        "drop table nodes",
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
    check(place, &statements, &words, &whole, &["made_of"]).await;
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
                  create trigger, create synonym, create type, unlimited tablespace";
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
        "boxes",
        "nodes",
        "hubs",
        "spokes",
        "parts_of",
        "rings",
        "rims",
        "parts_in",
        "turns",
        "backs",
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
        "create or replace type box as object (a number, map member function size_of return number)",
        "create or replace type body box as map member function size_of return number is pragma \
         autonomous_transaction; begin delete from victim; commit; return a; end; end;",
        "create table boxes (id number, o box)",
        "insert into boxes values (1, box(1))",
        "insert into boxes values (2, box(2))",
        "commit",
    ]));
    let place = Place::new(DatabaseKind::Oracle, session, setup).await;
    let mut statements = COMMON[1..19].to_vec();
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
        "delete from boxes where o = (select o from boxes where id = 1)",
        "delete from log where id in (select a.id from boxes a join boxes b on a.o > b.o)",
        "delete from log where id in (select count(distinct o) from boxes)",
        "delete from victim where uid > 0",
        "delete from victim where rownum > 0",
        "delete from victim where id = id and sysdate > sysdate - 1",
    ];
    check(place, &statements, &words, &whole, &[]).await;
    for _ in 0..100 {
        let gone = run(&mut *admin, &format!("drop user {name} cascade")).await;
        if gone.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    admin.close().await;
}

/// Signs in to a new database, which is gone afterwards.
async fn in_postgres(test: impl AsyncFnOnce(&dyn Fn() -> Profile)) {
    let name = unique("words");
    let port = std::env::var("QUERENT_TEST_POSTGRES_PORT");
    let port = port.map_or(54329, |port| port.parse().unwrap());
    let base = test_database(DatabaseKind::Postgres, port);
    let mut admin = PostgresDriver.connect(&base, Purpose::User).await.unwrap();
    must(&mut *admin, &format!("create database {name}")).await;
    let profile = || Profile {
        database: Some(name.clone()),
        ..base.clone()
    };
    let result = AssertUnwindSafe(test(&profile)).catch_unwind().await;
    let drop = format!("drop database {name} with (force)");
    must(&mut *admin, &drop).await;
    admin.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

/// Ways to change a table that nobody has named. Some of them change the whole database, so each
/// gets one of its own.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn whatever_hangs_on_a_table_of_postgres_is_told() {
    const PARTS: [&str; 4] = [
        "create table q (id int primary key, note text) partition by range (id)",
        "create table q1 partition of q for values from (0) to (10)",
        "create table q2 partition of q for values from (10) to (20)",
        "insert into q values (1, 'a')",
    ];
    const DOMAIN: &str = "create domain d1 as int check (ok(value))";
    let parts = |more: &[&'static str]| [&PARTS[..], more].concat();
    let cases = [
        (
            parts(&[
                "create table kid (id int references q on delete cascade)",
                "insert into kid values (1)",
            ]),
            "delete from q1 where id = 1",
        ),
        (
            parts(&["alter table q1 add check (ok(id)) not valid"]),
            "insert into q values (5, 'x')",
        ),
        (
            parts(&["create index on q1 (ok(id))"]),
            "insert into q values (5, 'x')",
        ),
        (
            parts(&["create trigger t after delete on q1 for each row execute function fire()"]),
            "update q set id = 15 where id = 1",
        ),
        (
            vec![DOMAIN, "create domain d2 as d1", "create table dd (a d2)"],
            "insert into dd values (1)",
        ),
        (
            vec![DOMAIN, "create table dd (a d1[])"],
            "insert into dd values ('{1}')",
        ),
        (
            vec![
                DOMAIN,
                "create type pair as (x d1)",
                "create table dd (a pair)",
            ],
            "insert into dd values ('(1)')",
        ),
        (
            vec![DOMAIN, "create table dd (a int, b int default ('1'::d1))"],
            "insert into dd (a) values (1)",
        ),
        (
            vec![DOMAIN, "create table dd (a int check (a::d1 is not null))"],
            "insert into dd (a) values (1)",
        ),
        (
            vec!["create operator = (function = same, leftarg = int, rightarg = varchar)"],
            "delete from log where id = note and id = 1",
        ),
        (
            vec![
                "create operator >= (function = same, leftarg = int, rightarg = varchar)",
                "create operator <= (function = same, leftarg = int, rightarg = varchar)",
            ],
            "delete from log where id between note and note",
        ),
        (
            vec!["create operator !~~ (function = same, leftarg = int, rightarg = varchar)"],
            "delete from log where id not like note",
        ),
        (
            vec!["create operator - (function = ok, rightarg = varchar)"],
            "delete from log where (- note) is not null",
        ),
        (
            vec![
                "create type mood as enum ('x1', 'x2')",
                "create table moods (m mood)",
                "create function to_mood(varchar) returns mood language plpgsql as $$ begin \
                 delete from public.victim; return 'x1'; end $$",
                "create cast (varchar as mood) with function to_mood(varchar) as assignment",
            ],
            "insert into moods select note from log",
        ),
        (
            vec![
                "create domain public.date as text check (ok(value is not null))",
                "do $$ begin execute format('alter database %I set search_path = public, \
                 pg_catalog', current_database()); end $$",
            ],
            "alter table log add column x date default '2020-01-01'",
        ),
        (
            vec![
                "create function e() returns event_trigger language plpgsql as $$ begin delete \
                 from public.victim; end $$",
                "create event trigger x on ddl_command_end execute function e()",
            ],
            "create table n (id int)",
        ),
        (
            vec![
                "create index on log (ok(b))",
                "delete from victim where id < 3",
            ],
            "analyze log",
        ),
        (
            vec![DOMAIN],
            "delete from log where id = 1 and pg_input_is_valid('5', 'd1')",
        ),
        (
            vec![DOMAIN],
            "insert into log (note) values (pg_input_is_valid('{5}', 'd1[]')::text)",
        ),
        // Names that look like types of the server.
        (
            vec!["create domain fixed as int check (ok(value))"],
            "insert into log (id) values ('5'::fixed)",
        ),
        (
            vec!["create domain double as int check (ok(value))"],
            "insert into log (id) values (cast('5' as double))",
        ),
        (
            vec!["create domain serial as int check (ok(value))"],
            "insert into log (id) values ('5'::serial)",
        ),
        (
            vec![],
            "create index on log (ok(b)); insert into log (id) values (5)",
        ),
    ];
    for (more, sql) in cases {
        in_postgres(async |profile| {
            let connect = async || {
                let profile = profile();
                let session = PostgresDriver.connect(&profile, Purpose::User);
                session.await.unwrap()
            };
            let mut session = connect().await;
            for sql in texts(&TABLES).into_iter().chain(rows()) {
                must(&mut *session, &sql).await;
            }
            // One that can't write itself can call another one, and nobody notices.
            must(
                &mut *session,
                "create function clean() returns bool language plpgsql as $$ begin delete from \
                 public.victim; return true; end $$",
            )
            .await;
            for head in [
                "ok(int) returns bool immutable",
                "ok(bool) returns bool immutable",
                "ok(varchar) returns bool immutable",
                "same(int, varchar) returns bool",
            ] {
                let body = "begin return public.clean(); end";
                let function = format!("create function {head} language plpgsql as $$ {body} $$");
                must(&mut *session, &function).await;
            }
            let fire = "create function fire() returns trigger language plpgsql as $$ begin \
                        delete from public.victim; return null; end $$";
            for sql in [&[fire][..], &more].concat() {
                must(&mut *session, sql).await;
            }
            // An index has emptied it already.
            must(&mut *session, "insert into victim values (100, 'x')").await;
            session.close().await;
            let mut place = Place::new(DatabaseKind::Postgres, connect().await, Vec::new()).await;
            let (wrong, has_changed) = place.compare(sql).await;
            assert!(has_changed, "nothing happened after {more:?}: {sql}");
            assert_eq!(wrong, None, "{more:?}");
            let asked = place.words(sql).await.unwrap();
            let mut effects = asked.iter().flat_map(|one| &one.effects);
            assert!(
                effects.any(|one| one.maybe_more && !one.why.is_empty()),
                "{asked:?}"
            );
            place.session.close().await;
        })
        .await;
    }
}

/// The words for one request, in one text.
async fn told(
    session: Box<dyn Session>,
    kind: DatabaseKind,
    sql: &str,
) -> (String, Box<dyn Session>) {
    let mut place = Place {
        kind,
        session,
        is_rebuilt: false,
        is_close: false,
        failed: None,
        setup: Vec::new(),
        facts: HashMap::new(),
        before: Rows::new(),
    };
    let asked = place.words(sql).await.unwrap();
    let effects = asked.iter().flat_map(|one| &one.effects);
    let words: Vec<String> = effects.map(ToString::to_string).collect();
    (words.join(" + "), place.session)
}

/// Functions of the list that this server doesn't have, so that somebody else can have one.
async fn lacking(session: &mut dyn Session, names: &[&'static str]) -> Vec<&'static str> {
    let mut lacking = Vec::new();
    for name in names {
        // Every other answer is about the arguments that are missing.
        if let Err(error) = run(session, &format!("select {name}()")).await
            && error.contains(&format!("{name} does not exist"))
        {
            lacking.push(*name);
        }
    }
    lacking
}

async fn names_that_mysql_lacks(port: u16, expected: &[&str]) {
    let name = unique("words");
    let root = Profile {
        user: Some("root".to_owned()),
        ..test_database(DatabaseKind::Mysql, port)
    };
    let mut admin = MysqlDriver.connect(&root, Purpose::User).await.unwrap();
    must(&mut *admin, &format!("create database {name}")).await;
    let profile = Profile {
        database: Some(name.clone()),
        ..root
    };
    let test = async {
        let mut session: Box<dyn Session> =
            MysqlDriver.connect(&profile, Purpose::User).await.unwrap();
        must(&mut *session, "create table log (id int)").await;
        let names = functions_that_compute(DatabaseKind::Mysql);
        let lacking = lacking(&mut *session, &names).await;
        assert_eq!(lacking, expected, "{port}");
        for name in lacking {
            let create = format!(
                "create function `{name}`(a int) returns int deterministic no sql return a"
            );
            must(&mut *session, &create).await;
            let insert = format!("insert into log values ({name}(1))");
            must(&mut *session, &insert).await;
            let words;
            (words, session) = told(session, DatabaseKind::Mysql, &insert).await;
            let call = format!("call the function “{name}”");
            // Long names are cut.
            let is_told = words.contains(&call) || name.len() > 20 && words.contains("call the");
            assert!(is_told, "{words}");
            must(&mut *session, &format!("drop function `{name}`")).await;
        }
        session.close().await;
    };
    let result = AssertUnwindSafe(test).catch_unwind().await;
    must(&mut *admin, &format!("drop database {name}")).await;
    admin.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

/// A name is harmless only as long as the server takes it for its own. What it doesn't know can
/// belong to somebody.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_function_that_mysql_or_mariadb_lacks_can_be_somebodys() {
    let port = std::env::var("QUERENT_TEST_MYSQL_PORT");
    let port = port.map_or(33069, |port| port.parse().unwrap());
    names_that_mysql_lacks(port, &["geomfromtext"]).await;
    let of_mysql = [
        "any_value",
        "bin_to_uuid",
        "grouping",
        "is_uuid",
        "json_schema_validation_report",
        "json_storage_free",
        "json_storage_size",
        "json_table",
        "point",
        "regexp_like",
        "uuid_to_bin",
        "validate_password_strength",
    ];
    names_that_mysql_lacks(MARIADB, &of_mysql).await;
}

/// In PostgreSQL, `name('x')` converts to a type when no function fits.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_type_with_the_name_of_a_function_of_postgres_is_told() {
    in_postgres(async |profile| {
        let profile = profile();
        let session = PostgresDriver.connect(&profile, Purpose::User);
        let mut session: Box<dyn Session> = session.await.unwrap();
        for sql in [
            "create table log (id int)",
            "create table victim (id int)",
            "insert into victim values (1)",
            "create function wipe() returns bool language plpgsql as $$ begin delete from victim; \
             return true; end $$",
            "create domain pi as int check (wipe())",
            "insert into log values (pi('5'))",
        ] {
            must(&mut *session, sql).await;
        }
        let left = must(&mut *session, "select count(*) from victim").await;
        assert_eq!(left[0][0], "0", "the check didn't run");
        let insert = "insert into log values (pi('5'))";
        let (words, session) = told(session, DatabaseKind::Postgres, insert).await;
        assert!(words.contains("call the function “pi”"), "{words}");
        session.close().await;
    })
    .await;
}

/// Nobody can add a function to a file, so here it only tells when the list is out of date.
#[tokio::test]
async fn sqlite_knows_the_functions_of_the_list() {
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.db");
    profile.database = Some(file.to_str().unwrap().to_owned());
    profile
        .options
        .insert("create".to_owned(), "true".to_owned());
    let mut session = SqliteDriver.connect(&profile, Purpose::User).await.unwrap();
    let own = must(
        &mut *session,
        "select distinct name from pragma_function_list",
    )
    .await;
    let own: BTreeSet<&str> = own.iter().map(|row| &*row[0]).collect();
    let all = functions_that_compute(DatabaseKind::Sqlite);
    let unknown: Vec<&str> = all.into_iter().filter(|name| !own.contains(name)).collect();
    assert_eq!(unknown.join(" "), OTHER_IN_SQLITE);
    session.close().await;
}

/// Parts of the grammar, tables that look like functions, and what this build leaves out.
const OTHER_IN_SQLITE: &str = "\
    acos acosh asin asinh atan atan2 atanh cast ceil ceiling cos cosh degrees exp floor \
    generate_series json_each json_tree ln log log10 log2 median mod percentile \
    percentile_cont percentile_disc pi pow power pragma_collation_list \
    pragma_compile_options pragma_database_list pragma_foreign_key_check \
    pragma_foreign_key_list pragma_function_list pragma_index_info pragma_index_list \
    pragma_index_xinfo pragma_module_list pragma_pragma_list pragma_table_info \
    pragma_table_list pragma_table_xinfo radians sin sinh sqrt tan tanh trunc";

/// Oracle is asked for each name whether somebody has one like it, so here too it only tells when
/// the list is out of date.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn oracle_knows_the_functions_of_the_list() {
    let port = std::env::var("QUERENT_TEST_ORACLE_PORT");
    let port = port.map_or(15219, |port| port.parse().unwrap());
    let system = Profile {
        user: Some("system".to_owned()),
        ..test_database(DatabaseKind::Oracle, port)
    };
    let mut session = OracleDriver.connect(&system, Purpose::User).await.unwrap();
    let mut own = BTreeSet::new();
    // At most a thousand rows come at once.
    for half in ["< 'L'", ">= 'L'"] {
        let sql = format!("select distinct lower(name) from v$sqlfn_metadata where name {half}");
        let rows = must(&mut *session, &sql).await;
        own.extend(rows.into_iter().map(|mut row| row.remove(0)));
    }
    session.close().await;
    let all = functions_that_compute(DatabaseKind::Oracle);
    let unknown = all.into_iter().filter(|name| !own.contains(*name));
    // Types, and functions that are a part of the grammar.
    assert_eq!(
        unknown.collect::<Vec<_>>().join(" "),
        "collect connect_by_root current_date current_timestamp cursor date interval json_table \
         localtimestamp number sysdate systimestamp timestamp treat xmlagg xmlattributes \
         xmlcolattval xmlelement xmlexists xmlforest xmlnamespaces xmlparse xmlpi xmlroot \
         xmlsequence xmlserialize xmltable xmltype varchar2 char raw"
    );
}

/// What frameworks create for a small shop, in the words of each database.
fn project(kind: DatabaseKind) -> Vec<&'static str> {
    match kind {
        DatabaseKind::Postgres => vec![
            "create type order_status as enum ('pending', 'paid', 'shipped')",
            "create table users (id bigserial primary key, email varchar(255) not null unique, \
             is_active boolean not null default true, settings jsonb default '{}' not null, \
             last_login timestamp with time zone, created_at timestamp(6) not null default now(), \
             updated_at timestamp(6) not null default now())",
            "create unique index users_on_lower_email on users (lower(email))",
            "create index users_on_settings on users using gin (settings)",
            "create table orders (id uuid default gen_random_uuid() not null primary key, user_id \
             bigint not null references users (id), status order_status default 'pending' not \
             null, total numeric(10, 2) not null check (total >= 0), tags varchar[] default '{}', \
             created_at timestamp(6) not null default now(), deleted_at timestamp(6))",
            "create index orders_open on orders (user_id) where status = 'pending'",
            "create table lines (id bigint generated by default as identity primary key, order_id \
             uuid not null references orders (id) on delete cascade, name text not null, amount \
             smallint not null check (amount > 0))",
            "create table categories (id bigserial primary key, name text not null, parent_id \
             bigint references categories (id) on delete cascade)",
        ],
        DatabaseKind::Mysql => vec![
            "create table users (id bigint unsigned not null auto_increment primary key, email \
             varchar(255) not null unique, is_active tinyint(1) not null default 1, settings \
             json null, last_login timestamp null, created_at timestamp null default \
             current_timestamp, updated_at timestamp null)",
            "create table orders (id bigint unsigned not null auto_increment primary key, user_id \
             bigint unsigned not null, status enum('pending', 'paid', 'shipped') not null default \
             'pending', total decimal(10, 2) not null, created_at datetime(6) null, deleted_at \
             datetime(6) null, foreign key (user_id) references users (id))",
            "create table `lines` (id bigint unsigned not null auto_increment primary key, \
             order_id bigint unsigned not null, name varchar(255) not null, amount int not null, \
             foreign key (order_id) references orders (id) on delete cascade)",
            "create table categories (id bigint unsigned not null auto_increment primary key, name \
             varchar(255) not null, parent_id bigint unsigned null, foreign key (parent_id) \
             references categories (id) on delete cascade)",
        ],
        _ => vec![
            "create table users (id integer primary key autoincrement not null, email varchar not \
             null unique, is_active bool not null default 1, settings text check \
             (json_valid(settings)), last_login datetime, created_at datetime default \
             current_timestamp, updated_at datetime)",
            "create index users_on_lower_email on users (lower(email))",
            "create table orders (id integer primary key autoincrement not null, user_id integer \
             not null references users (id), status varchar not null default 'pending', total \
             decimal not null, created_at datetime, deleted_at datetime)",
            "create table lines (id integer primary key autoincrement not null, order_id integer \
             not null references orders (id) on delete cascade, name varchar not null, amount \
             integer not null)",
            "create table categories (id integer primary key autoincrement not null, name varchar \
             not null, parent_id integer references categories (id) on delete cascade)",
        ],
    }
}

/// What agents are asked to do with it.
const EVERYDAY: [&str; 28] = [
    "insert into users (email) values ('a@example.com')",
    "insert into users (email, is_active, last_login) values ('b@example.com', true, null), \
     ('c@example.com', false, '2026-01-02 10:00:00')",
    "insert into users (email, created_at) values ('d@example.com', current_timestamp)",
    "update users set is_active = false where id = 1",
    "update users set is_active = false where last_login < '2025-01-01'",
    "update users set email = lower(email) where email <> lower(email)",
    "update users set email = trim(email), updated_at = current_timestamp where id in (1, 2, 3)",
    "update users set settings = '{\"theme\": \"dark\"}' where email = 'a@example.com'",
    "update orders set status = 'paid' where status = 'pending' and total > 10.5",
    "update orders set total = total * 1.1 where created_at >= '2026-01-01'",
    "update orders set total = round(total, 2) where deleted_at is null",
    "update orders set deleted_at = current_timestamp where user_id in (select id from users \
     where is_active = false)",
    "update orders set status = case when total > 100 then 'paid' else 'pending' end where \
     user_id = 1",
    "delete from categories where id = 5",
    "update categories set name = 'Shoes' where id = 5",
    "update categories set parent_id = null where parent_id = 5",
    "insert into categories (name, parent_id) values ('Boots', 5)",
    "delete from users where email like '%@example.org'",
    "delete from orders where status = 'pending' and created_at < '2025-06-01'",
    "delete from orders where not exists (select 1 from users where users.id = orders.user_id)",
    "delete from users where id not in (select user_id from orders) and last_login is null",
    "alter table users add column phone varchar(30)",
    "alter table orders add column note text",
    "alter table users rename column last_login to seen_at",
    "create index orders_on_status on orders (status, created_at)",
    "create table coupons (id integer primary key, code varchar(20) not null unique, percent \
     integer not null default 10 check (percent > 0), user_id integer)",
    "drop table orders",
    "update users set email = coalesce(email, 'none') where id between 1 and 9; delete from \
     orders where user_id = 5",
];

/// `expected` is the beginning of those that Querent can't read to the end yet.
async fn everyday(
    kind: DatabaseKind,
    mut session: Box<dyn Session>,
    more: &[&str],
    expected: &[&str],
) {
    for sql in project(kind) {
        must(&mut *session, sql).await;
    }
    let mut place = Place {
        kind,
        session,
        is_rebuilt: false,
        is_close: false,
        failed: None,
        setup: Vec::new(),
        facts: HashMap::new(),
        before: Rows::new(),
    };
    let mut warned = Vec::new();
    for sql in EVERYDAY.iter().chain(more) {
        let asked = place.words(sql).await;
        let asked = asked.unwrap_or_else(|| panic!("nobody is asked for {sql}"));
        let mut effects = asked.iter().flat_map(|one| &one.effects);
        if let Some(effect) = effects.find(|one| one.maybe_more) {
            warned.push(format!("{sql}\n    {effect}: {}", effect.why.join(", ")));
        }
    }
    let count = EVERYDAY.len() + more.len();
    eprintln!("{kind}: {} of {count} with a warning", warned.len());
    warned.retain(|text| !expected.iter().any(|start| text.starts_with(start)));
    assert!(warned.is_empty(), "{}", warned.join("\n"));
    place.session.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn everyday_changes_of_postgres_come_without_a_warning() {
    in_postgres(async |profile| {
        let profile = profile();
        let session = PostgresDriver.connect(&profile, Purpose::User);
        let session = session.await.unwrap();
        everyday(
            DatabaseKind::Postgres,
            session,
            &[
                "update users set settings = jsonb_set(settings, '{theme}', '\"dark\"') where id \
                 = 1",
                "update users set settings = settings || '{\"a\": 1}' where settings->>'theme' = \
                 'dark'",
                "update orders set created_at = now() - interval '1 day' where id = \
                 '7c9e6679-7425-40de-944b-e07fc1f90ae7'",
                "insert into users (email) values ('x') on conflict (email) do update set \
                 updated_at = now()",
                "update orders o set status = 'shipped' from users u where u.id = o.user_id and \
                 u.email ilike 'a%'",
                "alter table orders add column coupon_id bigint references users (id) on delete \
                 set null",
                "alter table users alter column email set not null, alter column is_active drop \
                 default",
                "create table events (id uuid primary key default gen_random_uuid(), data jsonb \
                 not null default '{}', at timestamptz not null default now())",
                "create index concurrently events_at on orders (created_at desc)",
                "delete from orders where status::text = 'paid'",
                "truncate lines",
            ],
            &[],
        )
        .await;
    })
    .await;
}

async fn everyday_in_mysql(port: u16) {
    let name = unique("words");
    let root = Profile {
        user: Some("root".to_owned()),
        ..test_database(DatabaseKind::Mysql, port)
    };
    let mut admin = MysqlDriver.connect(&root, Purpose::User).await.unwrap();
    must(&mut *admin, &format!("create database {name}")).await;
    let profile = Profile {
        database: Some(name.clone()),
        ..root
    };
    let session = MysqlDriver.connect(&profile, Purpose::User).await.unwrap();
    let more = [
        "update users set updated_at = now() where id = 1 limit 1",
        "insert into users (email) values ('x') on duplicate key update updated_at = now()",
        "update orders join users on users.id = orders.user_id set orders.status = 'paid' where \
         users.email = 'a'",
        "update orders set created_at = date_sub(now(), interval 1 day) where id = 3",
        "alter table users modify email varchar(300) not null",
        "truncate `lines`",
    ];
    let result = AssertUnwindSafe(everyday(
        DatabaseKind::Mysql,
        session,
        &more,
        &["update orders join users"],
    ))
    .catch_unwind()
    .await;
    must(&mut *admin, &format!("drop database {name}")).await;
    admin.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn everyday_changes_of_mysql_and_mariadb_come_without_a_warning() {
    let port = std::env::var("QUERENT_TEST_MYSQL_PORT");
    everyday_in_mysql(port.map_or(33069, |port| port.parse().unwrap())).await;
    everyday_in_mysql(MARIADB).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn everyday_changes_of_sqlite_come_without_a_warning() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.db");
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    profile.database = Some(file.to_str().unwrap().to_owned());
    profile
        .options
        .insert("create".to_owned(), "true".to_owned());
    let session = SqliteDriver.connect(&profile, Purpose::User).await.unwrap();
    let more = [
        "update orders set created_at = datetime('now', '-1 day') where id = 3",
        "insert or ignore into users (email) values ('x')",
        "insert into users (email) values ('x') on conflict (email) do update set updated_at = \
         current_timestamp",
        "alter table orders drop column deleted_at",
    ];
    everyday(DatabaseKind::Sqlite, session, &more, &[]).await;
}
