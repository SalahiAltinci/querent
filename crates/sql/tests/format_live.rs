//! Runs statements on real databases, as they are and as the formatter writes them, and compares
//! what comes out: the rows of queries, the tables after changes, and the codes of errors.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/live.rs"]
mod live;

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::Write as _,
    process::{self, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use querent_core::{DatabaseKind, Driver, Profile, Purpose, StatementClass};
use querent_sql::{Dialect, KeywordCase, Style, apply, classify, format, split};
use querent_sqlite::SqliteDriver;

/// A statement as it is and as it was formatted.
struct Pair {
    old: String,
    new: String,
    /// It changes rows, so the tables are compared afterwards.
    writes: bool,
}

/// Narrow and in upper case, so that as much as possible changes, and as people have it.
fn styles() -> [Style; 2] {
    let narrow = Style {
        width: 20,
        keywords: KeywordCase::Upper,
        ..Style::default()
    };
    [narrow, Style::default()]
}

/// What gives another result each time, or looks at what other tests change meanwhile.
const VOLATILE: [&str; 35] = [
    "now(",
    "random",
    "rand(",
    "current_",
    "localtime",
    "sysdate",
    "systimestamp",
    "uuid",
    "guid",
    "clock_",
    "nextval",
    "currval",
    "pg_",
    "information_schema",
    "set_config",
    "connection_id",
    "found_rows",
    "row_count",
    "last_insert_id",
    "version",
    "user",
    "database()",
    "v$",
    "sys_context",
    "curdate",
    "utc_",
    "outfile",
    "sample",
    "'now'",
    "changes(",
    "last_insert_rowid",
    "max_connections",
    "tableoid",
    // Times of the run.
    "analyze",
    "xmin",
];

/// The statements of the valid files and of `more` that only read or change rows, each with its
/// formatted form in every style where that differs.
fn pairs(kind: DatabaseKind, more: &str) -> Vec<Pair> {
    let dialect = Dialect::of(kind).unwrap();
    let mut statements: Vec<String> = common::statements(kind)
        .1
        .into_iter()
        .map(|(_, statement)| statement)
        .collect();
    let pieces = split(more, Some(dialect));
    let own = pieces.iter().filter(|piece| !piece.is_empty());
    statements.extend(own.map(|piece| more[piece.body.clone()].to_owned()));
    let mut pairs = Vec::new();
    for statement in statements {
        let lower = statement.to_ascii_lowercase();
        let first = lower.split_whitespace().next().unwrap_or_default();
        let writes = matches!(first, "insert" | "update" | "delete" | "merge" | "replace");
        let reads = classify(&statement, kind) == StatementClass::Read;
        if !reads && !writes || VOLATILE.iter().any(|word| lower.contains(word)) {
            continue;
        }
        for style in styles() {
            let done = format(&statement, dialect, true, None, &style);
            let new = apply(&statement, &done.edits);
            if new != statement {
                pairs.push(Pair {
                    old: statement.clone(),
                    new,
                    writes,
                });
            }
        }
    }
    pairs
}

/// Compares both forms of each statement, of which many have to give rows and not an error.
fn compare(
    pairs: &[Pair],
    before: &[Result<Vec<String>, String>],
    after: &[Result<Vec<String>, String>],
    at_least: usize,
) {
    let mut wrong = String::new();
    let mut rows = 0;
    for ((pair, one), two) in pairs.iter().zip(before).zip(after) {
        // Without `order by` the rows come in the order of the plan, and another text can get
        // another plan.
        let ordered = pair.old.to_ascii_lowercase().contains("order by");
        let sorted = |result: &Result<Vec<String>, String>| {
            let mut result = result.clone();
            if let Ok(lines) = &mut result
                && !ordered
            {
                lines.sort();
            }
            result
        };
        if sorted(one) != sorted(two) {
            writeln!(
                wrong,
                "{}\n--- formatted\n{}\n    {one:?}\n    {two:?}",
                pair.old, pair.new
            )
            .unwrap();
        }
        rows += usize::from(one.is_ok());
    }
    assert!(wrong.is_empty(), "{wrong}");
    println!(
        "{rows} of {} pairs gave results, the rest the same error",
        pairs.len()
    );
    assert!(
        rows >= at_least,
        "only {rows} of {} gave results",
        pairs.len()
    );
}

fn name() -> String {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("fmt_{}_{}_{number}", process::id(), time.subsec_nanos())
}

/// Rows for the tables of `tests/valid`, the same words for every database.
const DATA: &str = "\
insert into customers (id, name, email, referred_by) values (1, 'Ada', 'ada@example.com', null);
insert into customers (id, name, email, referred_by) values (2, 'Alan', '', 1);
insert into customers (id, name, email, referred_by) values (3, 'Grace', null, 1);
insert into products (id, name, price) values (1, 'Apple', 2.5);
insert into products (id, name, price) values (2, 'Pear', 120);
insert into products (id, name, price) values (3, 'Fig', 9.99);
";

/// Rows whose columns are written differently by each database.
fn orders(stamp: &str) -> String {
    let mut sql = String::new();
    for (id, customer, day, shipped, note) in [
        (1, 1, "2024-01-01", 0, "'first'"),
        (2, 1, "2024-01-02", 1, "null"),
        (3, 2, "2024-03-01", 1, "'x'"),
    ] {
        let at = match stamp {
            "" => format!("'{day} 10:00:00'"),
            _ => format!("timestamp '{day} 10:00:00'"),
        };
        // PostgreSQL has a type for truth, the others count.
        let shipped = match stamp {
            "timestamptz" => (shipped == 1).to_string(),
            _ => shipped.to_string(),
        };
        writeln!(
            sql,
            "insert into orders (id, customer_id, placed_at, shipped, note) values \
             ({id}, {customer}, {at}, {shipped}, {note});"
        )
        .unwrap();
    }
    sql += "insert into order_lines (order_id, product_id, quantity) values (1, 1, 2);\n\
            insert into order_lines (order_id, product_id, quantity) values (1, 2, 1);\n\
            insert into order_lines (order_id, product_id, quantity) values (2, 3, 5);\n\
            insert into order_lines (order_id, product_id, quantity) values (3, 1, 1);\n";
    sql
}

/// What shows that a statement has changed the same rows.
const STATE: [&str; 3] = [
    "select id, customer_id, shipped, note from orders order by 1, 2",
    "select id, name, email from customers order by 1, 2",
    "select order_id, product_id, quantity from order_lines order by 1, 2",
];

/// Queries that ask for a column by the text of its expression, as MySQL and SQLite name it.
const BY_NAME: &str = "\
select   `id+1` from (select id+1 from orders) x order by 1;
with x as (select count(*)   from orders) select `count(*)` from x;
select   `id*2`, `price +  1` from (select id*2, price +  1 from products) x order by 1;
select   `(id+1)` from (select (id+1) from orders) x order by 1;
select   `((id))` from (select ((id)) from orders) x order by 1;
select   `case when id=1 then 2 end` from (select case when id=1 then 2 end from orders) x order by 1;
select   `(select max(id+1) from orders)` from (select (select max(id+1) from orders)) x;
";

/// Queries with everything that the formatter lays out, for all databases.
const EVERYWHERE: &str = "\
select o.id,o.note,c.name,c.email,o.shipped from orders o join customers c on c.id=o.customer_id where o.id>0 and (c.name='Ada' or c.name='Alan') order by o.id;
select c.name, count(*) as n from customers c left join orders o on o.customer_id=c.id group by c.name having count(*)>0 order by n desc, c.name;
select id, case when price<5 then 'cheap' when price<100 then 'fair' when price<1000 then 'dear' else 'other' end as size from products order by id;
select name from customers where id in (select customer_id from orders where shipped=1 or note is null) order by name;
select name from customers c where not exists (select 1 from orders o where o.customer_id=c.id and o.id>1) order by 1;
select name, (select max(o.id) from orders o where o.customer_id=c.id) as last, (select count(*) from orders o where o.customer_id=c.id) from customers c order by name;
with a as (select 1 as x from customers), b as (select x+1 as y from a) select sum(y) from b;
select id from customers union select id from products order by id;
select id from customers union all select id from products union all select id from orders order by 1;
select id, row_number() over (partition by customer_id order by id desc) as nr, sum(id) over (order by id rows between unbounded preceding and current row) from orders order by id;
select id, price*2+1-price/4 as sum, - price, price - -1, price=-1 from products order by id;
select count(*) from orders where id between 1 and 2 and customer_id between 1 and 3 or note like 'f%';
select id from products where id in (1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25) order by id;
select coalesce(email, name, 'nobody at all', 'and nobody else either') from customers order by id;
select x.id, x.n from (select customer_id as id, count(*) as n from orders group by customer_id) x where x.n > 0 order by 1;
select o.id, l.quantity from orders o join order_lines l on l.order_id=o.id and l.quantity>0 and l.product_id>0 join products p on p.id=l.product_id order by 1, 2;
select distinct customer_id from orders order by customer_id;
select count(distinct customer_id), min(id), max(id), avg(id) from orders;
select id /* a comment */ from orders -- another
where id > 1 -- and one more
and id < 3;
select 'it''s', 'a  b', ' ', '' from customers where id = 1;
";

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn postgres_gives_the_same_results_for_formatted_statements() {
    const MORE: &str = "\
select payload->'a'->>0, payload #>> '{b,c}', payload @> '{\"a\": [1]}', payload ? 'a' from events order by id;
select array[1,2,3][1:2], '{1,2}'::int[] || 3, (array['a','b'])[2], 1 = any (array[1,2]) from customers order by 1 limit 1;
select name, tags && array['a'], tags[1] from products order by id;
select 1::int, '2'::numeric(10, 2), cast(3 as text), -1, - - 1, @ -5, |/ 25, 2 ^ 3, 5 % 2, 'a' || 'b' || 'c' from customers order by 1;
select c.name, o.id from customers c cross join lateral (select id from orders where customer_id = c.id order by id desc limit 1) o order by 1;
select customer_id, count(*) filter (where shipped), sum(id) from orders group by rollup (customer_id) order by 1 nulls last;
select * from (values (1, 'one'), (2, 'two')) as t (number, name) where number > 1;
with recursive n (i) as (values (1) union all select i + 1 from n where i < 5) select sum(i), string_agg(i::text, ',' order by i) from n;
select during @> timestamptz '2024-01-01 12:00', upper(during) - lower(during) from events;
select percentile_cont(0.5) within group (order by price) from products;
";
    let pairs = pairs(
        DatabaseKind::Postgres,
        &format!("{}{MORE}", EVERYWHERE.replace("shipped=1", "shipped")),
    );
    let (setup, _) = common::statements(DatabaseKind::Postgres);
    let mut admin = live::connect("querent").await;
    let database = name();
    let create = format!("create database {database} template template0");
    live::rows(&mut *admin, &create).await.unwrap();
    let mut session = live::connect(&database).await;
    let data = format!(
        "{DATA}{}\
         insert into events (kind, payload, at, during) values \
         ('a', '{{\"a\": [1, 2], \"b\": {{\"c\": 1}}}}', '2024-01-01', '[2024-01-01,2024-01-02)');\n\
         insert into \"Report Data\" values (1, 'a', 1.5);\n\
         insert into archive.orders values (9, 2, '2024-02-02');\n",
        orders("timestamptz")
    );
    let mut all = setup + "\n" + &data;
    all += "update products set tags = array['a', 'b'] where id < 3;";
    for piece in split(&all, Some(Dialect::Postgres)) {
        if !piece.is_empty() {
            live::rows(&mut *session, &all[piece.body]).await.unwrap();
        }
    }
    let mut results = [Vec::new(), Vec::new()];
    for pair in &pairs {
        for (statement, results) in [&pair.old, &pair.new].into_iter().zip(&mut results) {
            live::rows(&mut *session, "begin").await.unwrap();
            let mut result = live::rows(&mut *session, statement).await;
            if pair.writes && result.is_ok() {
                let rows = result.as_mut().unwrap();
                for query in STATE {
                    rows.extend(live::rows(&mut *session, query).await.unwrap());
                }
            }
            live::rows(&mut *session, "rollback").await.unwrap();
            results.push(match result {
                Ok(rows) => Ok(rows.into_iter().map(|row| row.join("\u{1f}")).collect()),
                Err(error) => Err(error.code.unwrap_or(error.message)),
            });
        }
    }
    session.close().await;
    let drop = format!("drop database {database} with (force)");
    live::rows(&mut *admin, &drop).await.unwrap();
    compare(&pairs, &results[0], &results[1], 100);
}

#[tokio::test]
#[ignore = "runs with the other comparisons on databases"]
async fn sqlite_gives_the_same_results_for_formatted_statements() {
    let pairs = pairs(DatabaseKind::Sqlite, &format!("{EVERYWHERE}{BY_NAME}"));
    let (setup, _) = common::statements(DatabaseKind::Sqlite);
    let file = std::env::temp_dir().join(format!("{}.db", name()));
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    profile.database = Some(file.display().to_string());
    fs::write(&file, "").unwrap();
    let mut session = SqliteDriver.connect(&profile, Purpose::User).await.unwrap();
    let data = format!("{setup}\n{DATA}{}", orders(""));
    for piece in split(&data, Some(Dialect::Sqlite)) {
        if !piece.is_empty() {
            live::rows(&mut *session, &data[piece.body]).await.unwrap();
        }
    }
    let mut results = [Vec::new(), Vec::new()];
    for pair in &pairs {
        for (statement, results) in [&pair.old, &pair.new].into_iter().zip(&mut results) {
            live::rows(&mut *session, "begin").await.unwrap();
            let mut result = live::rows(&mut *session, statement).await;
            if pair.writes && result.is_ok() {
                let rows = result.as_mut().unwrap();
                for query in STATE {
                    rows.extend(live::rows(&mut *session, query).await.unwrap());
                }
            }
            // Some statements end the transaction themselves.
            let _ = live::rows(&mut *session, "rollback").await;
            results.push(match result {
                Ok(rows) => Ok(rows.into_iter().map(|row| row.join("\u{1f}")).collect()),
                Err(error) => Err(error.code.unwrap_or(error.message)),
            });
        }
    }
    session.close().await;
    fs::remove_file(&file).unwrap();
    compare(&pairs, &results[0], &results[1], 40);
}

/// Runs a program in a container of `scripts/test-db.sh` and returns everything it prints.
fn inside(service: &str, command: &str, input: String) -> String {
    let mut child = Command::new("docker")
        .args(["exec", "-i", &format!("querent-{service}-1"), "sh", "-c"])
        .arg(format!("{command} 2>&1"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // Next to reading, because both sides wait when nobody reads the output.
    let write = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().unwrap();
    let _ = write.join().unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Stands in front of the number of a statement in the output.
const MARK: &str = "@@querent ";

/// What each numbered statement has printed: its lines, or the codes of its errors.
fn by_number(output: &str, count: usize, code: &str) -> Vec<Result<Vec<String>, String>> {
    let mut found = BTreeMap::<usize, Vec<&str>>::new();
    let mut current = usize::MAX;
    for line in output.lines() {
        if let Some((_, number)) = line.split_once(MARK) {
            current = number.trim().parse().unwrap_or(usize::MAX);
            found.entry(current).or_default();
        } else if let Some(lines) = found.get_mut(&current) {
            lines.push(line);
        }
    }
    (0..count)
        .map(|number| {
            let lines = found.remove(&number).expect("the output of each statement");
            let errors: Vec<&str> = lines
                .iter()
                .filter_map(|line| {
                    let at = line.find(code)?;
                    let end = line[at + code.len()..]
                        .find([' ', ':'])
                        .map_or(line.len(), |end| at + code.len() + end);
                    Some(&line[at..end])
                })
                .collect();
            match errors.is_empty() {
                true => Ok(lines.iter().map(|&line| line.to_owned()).collect()),
                false => Err(errors.join(" ")),
            }
        })
        .collect()
}

/// Removes the database or user at the end, also when the test fails.
struct Remove(&'static str, &'static str, String);

impl Drop for Remove {
    fn drop(&mut self) {
        inside(self.0, self.1, std::mem::take(&mut self.2));
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up mysql"]
fn mysql_gives_the_same_results_for_formatted_statements() {
    const CLIENT: &str = "mysql --force --unbuffered --skip-column-names --raw \
                          --default-character-set=utf8mb4 -uroot -pquerent";
    const MORE: &str = "\
select `id`, `order` from `Report Data` where `order` <> 'it\\'s' order by 1;
select count(*), sum(id), concat(name, ' <', ifnull(email, '?'), '>') from customers group by id order by 1, 3;
select if(shipped, 'yes', 'no'), id div 2, id mod 2, id <=> null, !shipped from orders order by id;
select group_concat(distinct name order by name desc separator ', ') from customers;
select 1 # a comment
+ 2 -- and another
, 5--1, 'a' 'b', \"c\" from customers where id = 1;
";
    let everywhere = EVERYWHERE.to_owned() + MORE + BY_NAME;
    let pairs = pairs(DatabaseKind::Mysql, &everywhere);
    let database = name();
    let output = inside("mysql", CLIENT, format!("create database {database};"));
    assert!(!output.contains("ERROR"), "is the database there? {output}");
    let _remove = Remove("mysql", CLIENT, format!("drop database {database};"));
    let setup = common::statements(DatabaseKind::Mysql).0;
    let more = include_str!("live/mysql.sql");
    let data = format!("use {database};\n{setup}\n{more}\n{DATA}{}", orders(""))
        .replace("shop.", &format!("{database}."));
    let output = inside("mysql", CLIENT, data);
    assert!(!output.contains("ERROR"), "{output}");
    let results = [false, true].map(|formatted| {
        let mut sql = format!("use {database};\n");
        for (number, pair) in pairs.iter().enumerate() {
            let statement = if formatted { &pair.new } else { &pair.old };
            let statement = statement.replace("shop.", &format!("{database}."));
            writeln!(
                sql,
                "select '{MARK}{number}';\nstart transaction;\n{statement}\n;"
            )
            .unwrap();
            if pair.writes {
                for query in STATE {
                    writeln!(sql, "{query};").unwrap();
                }
            }
            sql += "rollback;\nunlock tables;\n";
        }
        writeln!(sql, "select '{MARK}{}';", pairs.len()).unwrap();
        by_number(&inside("mysql", CLIENT, sql), pairs.len(), "ERROR ")
    });
    compare(&pairs, &results[0], &results[1], 100);
}

#[test]
#[ignore = "needs scripts/test-db.sh up oracle"]
fn oracle_gives_the_same_results_for_formatted_statements() {
    const CLIENT: &str = "sqlplus -S -L /nolog";
    const SETTINGS: &str = "set define off feedback off sqlblanklines on linesize 4000 \
                            trimspool on\nset serveroutput on size unlimited heading off long 100\n";
    const MORE: &str = "\
select o.id, c.name from orders o, customers c where c.id(+) = o.customer_id and o.id > 0 order by 1;
select id, level, sys_connect_by_path(name, '/') from customers start with manager_id is null connect by prior id = manager_id order siblings by name;
select listagg(name, ', ') within group (order by name), max(name) keep (dense_rank first order by id) from customers;
select nvl(note, '-'), decode(shipped, 1, 'yes', 0, 'no', '?'), q'[it's]' from orders order by id;
";
    let system = format!("connect system/querent@localhost/querent\n{SETTINGS}");
    let user = name();
    let output = inside(
        "oracle",
        CLIENT,
        format!(
            "{system}create user {user} identified by {user} quota unlimited on users;\n\
             grant connect, resource, create view, create materialized view, create synonym to \
             {user};\n"
        ),
    );
    assert!(!output.contains("ORA-"), "is the database there? {output}");
    let _remove = Remove(
        "oracle",
        CLIENT,
        format!("{system}drop user {user} cascade;\n"),
    );
    let connect = format!("connect {user}/{user}@localhost/querent\n{SETTINGS}");
    let setup = common::statements(DatabaseKind::Oracle).0;
    let more = include_str!("live/oracle.sql");
    let data = format!("{DATA}{}", orders("timestamp")).replace("referred_by", "manager_id");
    let setup = format!("{connect}{setup}\n{more}\n{data}commit;\n").replace("shop.", "");
    let output = inside("oracle", CLIENT, setup);
    assert!(!output.contains("ORA-"), "{output}");
    let everywhere = EVERYWHERE.to_owned() + MORE;
    let pairs = pairs(DatabaseKind::Oracle, &everywhere);
    let results = [false, true].map(|formatted| {
        let mut sql = connect.clone();
        for (number, pair) in pairs.iter().enumerate() {
            let statement = if formatted { &pair.new } else { &pair.old };
            let statement = statement.replace("shop.", &format!("{user}."));
            writeln!(sql, "prompt {MARK}{number}\n{statement}\n/").unwrap();
            if pair.writes {
                for query in STATE {
                    writeln!(sql, "{query};").unwrap();
                }
            }
            sql += "rollback;\n";
        }
        writeln!(sql, "prompt {MARK}{}", pairs.len()).unwrap();
        by_number(&inside("oracle", CLIENT, sql), pairs.len(), "ORA-")
    });
    compare(&pairs, &results[0], &results[1], 100);
}
