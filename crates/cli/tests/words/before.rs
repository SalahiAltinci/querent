//! Requests of several statements. The database is asked about its tables before the first one
//! runs, and an earlier statement can change the answer: another name, type, owner or schema, a new
//! key, a view. So each statement that changes something like that stands in front of changes of
//! rows, and no table may change that the words don't name.
//!
//! And `migrations.txt` has what people really do, with the words for it.
//!
//! PostgreSQL and SQLite try every pair. The others take a second for each, so they try some.
//! `QUERENT_WORDS=all` tries every pair there too, and a number that many random requests with one
//! or two statements in front.

use super::*;

/// With what a shorter setup can't show: keys that follow a changed value, a tree, a key that waits
/// for its table.
const SMALL: [&str; 11] = [
    "create table victim (id int primary key, note varchar(20))",
    "create table log (id int, b int, note varchar(20))",
    "create table orders (id int primary key, note varchar(20), customer int)",
    "create table items (id int primary key, o int, foreign key (o) references orders (id) on \
     delete cascade)",
    "create table moved (id int primary key, note varchar(20))",
    "create table moves (id int, m int, foreign key (m) references moved (id) on update cascade)",
    "create table tree (id int primary key, note varchar(20), up int, foreign key (up) references \
     tree (id) on delete cascade)",
    "create table spare (id int primary key, note varchar(20), customer int)",
    "create table stamped (id int primary key, n int, at timestamp null, unique (at))",
    "create table stamps (id int, at timestamp null, foreign key (at) references stamped (at) on \
     update cascade)",
    "create table solo (id int primary key, note varchar(20))",
];

fn small_rows() -> Vec<String> {
    let mut all = Vec::new();
    for id in 1..5 {
        let up = if id == 1 { 0 } else { id - 1 };
        let up = if up == 0 {
            "null".to_owned()
        } else {
            up.to_string()
        };
        all.extend([
            format!("insert into victim values ({id}, 'x{id}')"),
            format!("insert into log values ({id}, {id}, 'x{id}')"),
            format!("insert into orders values ({id}, 'x{id}', {id})"),
            format!("insert into items values ({id}, {id})"),
            format!("insert into moved values ({id}, 'x{id}')"),
            format!("insert into tree values ({id}, 'x{id}', {up})"),
            format!("insert into spare values ({id}, 'x{id}', {id})"),
            format!("insert into stamped values ({id}, {id}, null)"),
            format!("insert into solo values ({id}, 'x{id}')"),
        ]);
    }
    all.push("insert into moves values (1, 1)".to_owned());
    all.push("insert into moves values (2, 2)".to_owned());
    all
}

/// What changes something for the statements behind it, or looks as if it did.
const FRONT: [&str; 23] = [
    "alter table moved rename column id to nr",
    "alter table orders rename column note to text_of",
    "alter table orders drop column note",
    "alter table spare rename to fresh",
    "alter table orders add column b int",
    "alter table orders add column m int references moved (id) on delete cascade; update orders \
     set m = id",
    "create table fresh (id int primary key, note varchar(20))",
    "create table fresh (id int primary key, note varchar(20), o int, foreign key (o) references \
     orders (id) on delete cascade); insert into fresh select id, note, id from orders",
    "create table fresh (id int primary key, note varchar(20), o int, foreign key (o) references \
     moved (id) on update cascade); insert into fresh select id, note, id from moved",
    "create table fresh as select * from orders",
    "create view fresh as select * from orders",
    "create index i on orders (note)",
    "create unique index i on orders (customer)",
    "drop table items",
    "drop table spare",
    "drop table spare; create table spare (id int primary key, note varchar(20))",
    "insert into log (id, note) values (8, 'b')",
    "update orders set note = 'm' where id = 1",
    "delete from items where id = 1",
    "delete from solo where id = 3",
    "create table if not exists solo (id int)",
    "create table if not exists spare as select * from orders",
    "create table if not exists fresh (id int primary key, note varchar(20))",
];

const BEHIND: [&str; 15] = [
    "delete from orders where id = 3",
    "update orders set note = 'n' where id = 2",
    "update moved set id = 50 where id = 1",
    "update moved set nr = 50 where nr = 1",
    "delete from moved where id = 4",
    "insert into log (id, note) values (9, 'a')",
    "delete from log where id = 1",
    "delete from tree where id = 1",
    "insert into fresh (id) values (7)",
    "insert into fresh (id) values (1); delete from fresh where id = 1",
    "insert into fresh (id) values (1); update fresh set id = 51 where id = 1",
    "delete from spare where id = 2",
    "delete from solo where id = 3",
    "update stamped set n = 5 where id = 1",
    "create table last as select * from orders",
];

/// What was wrong in the fifth and the sixth review. These run always.
const FOUND: [(DatabaseKind, &str); 15] = [
    (
        DatabaseKind::Postgres,
        "alter table moved rename column id to nr; update moved set nr = 50 where nr = 1",
    ),
    (
        DatabaseKind::Mysql,
        "alter table moved change id nr int; update moved set nr = 50 where nr = 1",
    ),
    (
        DatabaseKind::Sqlite,
        "alter table moved rename column id to nr; update moved set nr = 50 where nr = 1",
    ),
    (
        DatabaseKind::Mysql,
        "alter table stamped modify at timestamp null on update current_timestamp; update stamped \
         set n = 5 where id = 1",
    ),
    (
        DatabaseKind::Postgres,
        "create sequence FIRST.dom; insert into log values (1, 1, '5'::dom)",
    ),
    (
        DatabaseKind::Postgres,
        "create type OUTSIDE.dom as enum ('a'); insert into log values (1, 1, '5'::dom)",
    ),
    (
        DatabaseKind::Postgres,
        "drop schema FIRST cascade; delete from twin where id = 3",
    ),
    (
        DatabaseKind::Postgres,
        "revoke usage on schema FIRST from ROLE; delete from twin where id = 3",
    ),
    (
        DatabaseKind::Postgres,
        "drop domain FIRST.mask; insert into log values (1, 1, '5'::mask)",
    ),
    (
        DatabaseKind::Postgres,
        "drop type FIRST.mask; insert into log values (1, 1, '5'::mask)",
    ),
    (
        DatabaseKind::Postgres,
        "create table if not exists items (x int); drop table items; delete from orders where id = \
         3",
    ),
    (
        DatabaseKind::Postgres,
        "alter table guarded owner to OTHER; delete from guarded where id = 3",
    ),
    (DatabaseKind::Postgres, "drop table two; drop table two"),
    (
        DatabaseKind::Postgres,
        "drop table if exists FIRST.two; drop table if exists two",
    ),
    (
        DatabaseKind::Sqlite,
        "drop table again; create table again (id int, a int primary key); insert into again \
         values (1, 1); update again set a = 50 where id = 1",
    ),
];

/// How many pairs the slow ones try in an ordinary run.
const SOME: usize = 40;
const SOME_OF_ORACLE: usize = 12;

/// `names`: what stands for names that are different in each run.
async fn check_behind(
    place: &mut Place,
    front: &[&str],
    behind: &[&str],
    names: &[(&str, &str)],
) -> Vec<String> {
    place.is_close = true;
    let front = [&FRONT[..], front].concat();
    let behind = [&BEHIND[..], behind].concat();
    let wanted = std::env::var("QUERENT_WORDS").unwrap_or_default();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let pairs = || {
        let pairs = front
            .iter()
            .flat_map(|one| behind.iter().map(move |two| (one, two)));
        pairs.map(|(one, two)| format!("{one}; {two}"))
    };
    let size = match place.kind {
        DatabaseKind::Oracle => SOME_OF_ORACLE,
        DatabaseKind::Mysql => SOME,
        _ => usize::MAX,
    };
    let chosen: Vec<String> = if let Ok(count) = wanted.parse::<usize>() {
        let mut dice = Dice(u64::from(now.subsec_nanos()) | 1);
        let one = |_| {
            let first = match dice.below(3) {
                0 => dice.one(&behind),
                _ => dice.one(&front),
            };
            let second = dice.one(&front);
            format!("{first}; {second}; {}", dice.one(&behind))
        };
        (0..count).map(one).collect()
    } else if wanted == "all" || size == usize::MAX {
        pairs().collect()
    } else {
        let step = (front.len() * behind.len() / size).max(1);
        let day = usize::try_from(now.as_secs() / 86_400).unwrap();
        pairs().skip(day % step).step_by(step).collect()
    };
    let own = FOUND.iter().filter(|(kind, _)| *kind == place.kind);
    let own: Vec<String> = own.map(|(_, sql)| (*sql).to_owned()).collect();
    let must_run = own.len();
    let (mut wrong, mut plain, mut ran, mut refused) = (Vec::new(), 0, 0, 0);
    let all: Vec<String> = own.into_iter().chain(chosen).collect();
    for (at, sql) in all.iter().enumerate() {
        let sql = names
            .iter()
            .fold(sql.clone(), |sql, (from, to)| sql.replace(from, to));
        let (problem, _) = place.compare(&sql).await;
        assert!(!place.session.is_lost(), "{sql}");
        match &place.failed {
            None => ran += 1,
            Some(why) if why == "refused" => refused += 1,
            Some(_) => {}
        }
        if at < must_run {
            assert_eq!(place.failed, None, "{sql}");
        }
        if place.failed.is_none() {
            let asked = place.words(&sql).await.unwrap();
            let mut effects = asked.iter().flat_map(|one| &one.effects);
            plain += usize::from(!effects.any(|one| one.maybe_more));
        }
        if let Some(problem) = &problem {
            eprintln!("WRONG {problem}");
        }
        wrong.extend(problem);
    }
    eprintln!(
        "{}: {} with something in front, {refused} refused, {ran} ran, {plain} of these without a \
         warning, {} wrong",
        place.kind,
        all.len(),
        wrong.len()
    );
    assert!(ran * 5 > all.len(), "only {ran} ran");
    wrong
}

/// Compares the words with those in the file, or writes them into it.
async fn check_migrations(place: &mut Place) -> Vec<String> {
    let letter = match place.kind {
        DatabaseKind::Postgres => "p ",
        DatabaseKind::Mysql => "m ",
        DatabaseKind::Oracle => "o ",
        _ => "s ",
    };
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/words/migrations.txt");
    let text = std::fs::read_to_string(file).unwrap();
    let mut now = String::new();
    let mut wrong = Vec::new();
    let mut is_own = false;
    for line in text.lines() {
        if line.starts_with("    ") {
            if !is_own {
                now += &format!("{line}\n");
            }
            continue;
        }
        now += &format!("{line}\n");
        is_own = line.starts_with(letter);
        let Some(sql) = line.strip_prefix(letter) else {
            continue;
        };
        let (problem, _) = place.compare(sql).await;
        wrong.extend(problem);
        if let Some(why) = &place.failed {
            wrong.push(format!("{sql}\n    didn't run: {why}"));
            continue;
        }
        for one in place.words(sql).await.unwrap() {
            let words: Vec<String> = one.effects.iter().map(ToString::to_string).collect();
            now += &format!("    {}\n", words.join(" + "));
        }
    }
    if std::env::var("QUERENT_MIGRATIONS").is_ok_and(|value| value == "write") {
        std::fs::write(file, now).unwrap();
        return wrong;
    }
    for (now, before) in now.lines().zip(text.lines()) {
        if now != before {
            wrong.push(format!("the words have changed:\n    {now}\n    {before}"));
            break;
        }
    }
    wrong
}

fn nothing_is_wrong(wrong: &[String]) {
    let list = wrong.iter().take(40).cloned().collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "{} are wrong:\n{}",
        wrong.len(),
        list.join("\n")
    );
}

/// A few rows for the tables of `project`.
const PEOPLE: [&str; 3] = [
    "insert into users (email, created_at) values ('Ann@example.com', '2026-01-02')",
    "insert into users (email, created_at) values ('bob@example.com', '2026-01-02')",
    "insert into users (email, created_at) values ('eve@example.com', '2026-01-02')",
];

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_earlier_statement_hides_what_a_later_one_changes_in_postgres() {
    in_postgres(async |profile| {
        let sign_in = async || {
            let profile = profile();
            PostgresDriver
                .connect(&profile, Purpose::User)
                .await
                .unwrap()
        };
        // Roles belong to the whole server.
        let base = unique("words");
        let (first, main) = (format!("{base}_f"), format!("{base}_m"));
        let outside = format!("{base}_x");
        let (role, other) = (format!("{base}_r"), format!("{base}_o"));
        let mut admin = sign_in().await;
        for sql in [
            format!("create role {role}"),
            format!("create role {other}"),
            format!("grant {other} to {role} with inherit false, set true"),
            format!(
                "grant create on database {} to {role}",
                profile().database.unwrap()
            ),
            format!("create schema {first} authorization {role}"),
            format!("create schema {outside} authorization {role}"),
            format!("create schema {main} authorization {role}"),
            format!("grant usage, create on schema {main} to {other}"),
        ] {
            must(&mut *admin, &sql).await;
        }
        let mut setup = vec![
            format!("set role {role}"),
            format!("set search_path = {first}, {main}"),
            "set statement_timeout = '5s'".to_owned(),
        ];
        let in_main = |sql: &str| {
            sql.replace("create table ", &format!("create table {main}."))
                .replace("references ", &format!("references {main}."))
        };
        setup.extend(SMALL.iter().map(|sql| in_main(sql)));
        setup.extend(small_rows());
        let more = [
            "create function MAIN.wipe() returns int language plpgsql as $$ begin delete from \
             MAIN.victim; return 1; end $$",
            "create function MAIN.fire() returns trigger language plpgsql as $$ begin delete from \
             MAIN.victim; return null; end $$",
            "create trigger t after delete on MAIN.orders for each row execute function \
             MAIN.fire()",
            "alter table MAIN.orders disable trigger t",
            "create domain MAIN.dom as text check (MAIN.wipe() = 1)",
            "create domain MAIN.mask as text check (MAIN.wipe() = 1)",
            "create domain FIRST.mask as text",
            "create table MAIN.twin (id int primary key, note varchar(20))",
            "create table MAIN.tail (id int, t int references MAIN.twin (id) on delete cascade)",
            "create table FIRST.twin (id int primary key, note varchar(20))",
            "insert into MAIN.twin values (1, 'x1'), (3, 'x3')",
            "insert into MAIN.tail values (1, 1), (3, 3)",
            "insert into FIRST.twin values (1, 'x1'), (3, 'x3')",
            "create table MAIN.two (id int)",
            "create table FIRST.two (id int)",
            "create table MAIN.solo_tail (id int, t int references MAIN.solo (id) on delete \
             cascade)",
            "insert into MAIN.solo_tail values (1, 1), (3, 3)",
            "create table MAIN.guarded (id int, note varchar(20))",
            "insert into MAIN.guarded values (1, 'x1'), (3, 'x3')",
            // Not one for `select`: this test itself looks into the table.
            "create policy s on MAIN.guarded for select using (true)",
            "create policy d on MAIN.guarded for delete using (MAIN.wipe() = 1)",
            "create policy i on MAIN.guarded for insert with check (MAIN.wipe() = 1)",
            "alter table MAIN.guarded enable row level security",
            "grant all on MAIN.guarded to public",
            "grant all on MAIN.victim to public",
        ];
        let names = [
            ("FIRST", &*first),
            ("OUTSIDE", &*outside),
            ("MAIN", &*main),
            ("ROLE", &*role),
            ("OTHER", &*other),
        ];
        let named = |sql: &&str| {
            let sql = (*sql).to_owned();
            names
                .iter()
                .fold(sql, |sql, (from, to)| sql.replace(from, to))
        };
        setup.extend(more.iter().map(named));
        let result = AssertUnwindSafe(async {
            let mut place = Place::new(DatabaseKind::Postgres, sign_in().await, setup).await;
            let front = [
                "alter table orders alter column id type bigint",
                "alter table log alter column note type dom",
                "alter table log add column d dom",
                "alter table log alter column b set default wipe()",
                "alter table log add column w int default wipe()",
                "alter table orders alter column note set not null, alter column customer set \
                 default 4",
                "alter table orders add constraint c check (id > 0)",
                "alter table orders add foreign key (customer) references moved (id) on delete \
                 cascade",
                "alter table orders add foreign key (customer) references moved (id) on update \
                 cascade",
                "alter table guarded owner to OTHER",
                "alter table guarded force row level security",
                "alter table guarded disable row level security",
                "alter table spare set schema FIRST",
                "alter table spare inherit orders",
                "alter table orders enable trigger t",
                "alter schema FIRST rename to elsewhere",
                "alter domain mask add check (wipe() = 1)",
                "create sequence FIRST.dom",
                "create sequence OUTSIDE.twin",
                "create type OUTSIDE.dom as enum ('5')",
                "create table OUTSIDE.dom (id int)",
                "create table OUTSIDE.twin (id int)",
                "create table OUTSIDE.fresh (id int)",
                "create type FIRST.dom as enum ('5')",
                "create type mood as enum ('5')",
                "create domain FIRST.dom as text",
                "drop type FIRST.mask",
                "drop schema FIRST cascade",
                "drop table twin",
                "drop table MAIN.twin cascade",
                "drop trigger t on orders",
                "revoke usage on schema FIRST from ROLE",
                "grant select on orders to public",
                "set search_path = MAIN",
                "create table twin (id int)",
                "create table FIRST.dom (id int)",
                "create table if not exists solo (id int, note text); drop table solo",
                "create table if not exists items (id int); drop table items",
                "create table FIRST.solo (id int, note text)",
                "create temporary table solo (id int, note text)",
                "create temporary table twin as select * from MAIN.twin",
                "create table fresh (like orders including all)",
                "create table fresh () inherits (orders); insert into fresh values (1, 'x1')",
                "create table fresh (id int primary key, note text, o int references orders (id)); \
                 insert into fresh values (1, 'a', 2)",
                "create table fresh (id int primary key, note text, up int references fresh (id) \
                 on delete cascade); insert into fresh values (1, 'a', null), (2, 'a', 1)",
                "create index i on orders (lower(note))",
                "create trigger n after delete on orders for each row execute function fire()",
                "create rule n as on delete to orders do also delete from victim",
                "comment on table orders is 'x'",
                "analyze orders",
                "truncate items",
                "insert into log values (1, 1, '5'::dom)",
            ];
            let behind = [
                "delete from twin where id = 3",
                "update twin set note = 'n' where id = 3",
                "insert into log values (1, 1, '5'::dom)",
                "insert into log values (1, 1, '5'::mask)",
                "delete from log where note::dom is not null",
                "insert into log (id) values (5)",
                "delete from guarded where id = 3",
                "insert into guarded values (5, 'a')",
                "truncate orders cascade",
                "truncate moved cascade",
                "insert into log (id, note) select id, note from twin",
                "drop table twin",
                "create table last (a mask default '5')",
            ];
            let wrong = check_behind(&mut place, &front, &behind, &names).await;
            place.session.close().await;
            wrong
        })
        .catch_unwind()
        .await;
        for sql in [
            format!("drop owned by {role}, {other} cascade"),
            format!("drop role {role}"),
            format!("drop role {other}"),
        ] {
            must(&mut *admin, &sql).await;
        }
        admin.close().await;
        nothing_is_wrong(&result.unwrap_or_else(|panic| resume_unwind(panic)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn migrations_of_postgres_have_these_words() {
    in_postgres(async |profile| {
        let profile = profile();
        let session = PostgresDriver.connect(&profile, Purpose::User);
        let mut setup = texts(&project(DatabaseKind::Postgres));
        setup.extend(texts(&PEOPLE));
        setup.extend(texts(&[
            "insert into orders (user_id, total) values (1, 5), (2, 150)",
            "create table others (id int)",
            "create table more (id int)",
        ]));
        let mut place = Place::new(DatabaseKind::Postgres, session.await.unwrap(), setup).await;
        let wrong = check_migrations(&mut place).await;
        place.session.close().await;
        nothing_is_wrong(&wrong);
    })
    .await;
}

/// Everything of a database of MySQL is gone with the database.
async fn in_new_mysql(port: u16, tables: Vec<String>, test: impl AsyncFnOnce(&mut Place)) {
    let name = unique("words");
    let root = Profile {
        user: Some("root".to_owned()),
        ..test_database(DatabaseKind::Mysql, port)
    };
    let mut admin = MysqlDriver.connect(&root, Purpose::User).await.unwrap();
    let session = MysqlDriver.connect(&root, Purpose::User).await.unwrap();
    let mut setup = vec![
        format!("drop database if exists {name}"),
        format!("create database {name}"),
        format!("use {name}"),
        // These outlive their database.
        "drop temporary table if exists spare, solo".to_owned(),
    ];
    setup.extend(tables);
    let result = AssertUnwindSafe(async {
        let mut place = Place::new(DatabaseKind::Mysql, session, setup).await;
        place.is_rebuilt = true;
        test(&mut place).await;
        place.session.close().await;
    })
    .catch_unwind()
    .await;
    must(&mut *admin, &format!("drop database if exists {name}")).await;
    admin.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

async fn pairs_of_mysql(port: u16) {
    let mut setup = vec!["set foreign_key_checks = 0".to_owned()];
    setup.extend(texts(&SMALL));
    setup.extend(small_rows());
    setup.extend(texts(&[
        "create table waits (id int, f int, foreign key (f) references fresh (id) on delete \
         cascade on update cascade)",
        "insert into waits values (1, 1), (2, 2)",
        "update stamped set at = '2026-01-01' where id = 1",
        "insert into stamps values (1, '2026-01-01')",
        "create function wipe() returns int deterministic modifies sql data begin delete from \
         victim; return 1; end",
        "set foreign_key_checks = 1",
    ]));
    in_new_mysql(port, setup, async |place| {
        let front = [
            "alter table moved change id nr int",
            "alter table moved modify id bigint",
            "alter table stamped modify at timestamp null on update current_timestamp",
            "alter table stamped alter at set default '2026-01-02'",
            "alter table stamped add column changed timestamp null on update current_timestamp",
            "alter table orders add index j (customer), add unique k (note)",
            "alter table orders add foreign key (customer) references moved (id) on delete cascade",
            "alter table orders add column m int, add foreign key (m) references moved (id) on \
             update cascade; update orders set m = id",
            "alter table spare rename fresh",
            "alter table spare engine = myisam",
            "alter table orders alter customer set default 4",
            "rename table spare to fresh",
            "create table fresh like orders",
            "create temporary table spare (id int, note varchar(20))",
            "create temporary table solo (id int, note varchar(20))",
            "create table fresh (id int primary key, note varchar(20), at timestamp null on \
             update current_timestamp, unique (at))",
            "drop view if exists seen",
            "set foreign_key_checks = 0",
            "truncate items",
            "analyze table orders",
            "replace into spare values (1, 'a', 2)",
        ];
        let behind = [
            "replace into orders values (3, 'a', 4)",
            "insert into orders values (3, 'a', 1) on duplicate key update id = 60",
            "replace into fresh (id) values (1)",
            "drop table moves",
        ];
        let wrong = check_behind(place, &front, &behind, &[]).await;
        nothing_is_wrong(&wrong);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_earlier_statement_hides_what_a_later_one_changes_in_mysql() {
    let port = std::env::var("QUERENT_TEST_MYSQL_PORT");
    pairs_of_mysql(port.map_or(33069, |port| port.parse().unwrap())).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_earlier_statement_hides_what_a_later_one_changes_in_mariadb() {
    pairs_of_mysql(MARIADB).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn migrations_of_mysql_and_mariadb_have_these_words() {
    let port = std::env::var("QUERENT_TEST_MYSQL_PORT");
    for port in [port.map_or(33069, |port| port.parse().unwrap()), MARIADB] {
        let mut setup = texts(&project(DatabaseKind::Mysql));
        setup.extend(texts(&PEOPLE));
        setup.extend(texts(&[
            "insert into orders (user_id, total) values (1, 5), (2, 150)",
            "create table others (id int)",
            "create table more (id int)",
        ]));
        in_new_mysql(port, setup, async |place| {
            nothing_is_wrong(&check_migrations(place).await);
        })
        .await;
    }
}

async fn new_sqlite(folder: &std::path::Path) -> Box<dyn Session> {
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    profile.database = Some(folder.join("a.db").to_str().unwrap().to_owned());
    for option in ["create", "foreign-keys"] {
        let value = "true".to_owned();
        profile.options.insert(option.to_owned(), value);
    }
    SqliteDriver.connect(&profile, Purpose::User).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn no_earlier_statement_hides_what_a_later_one_changes_in_sqlite() {
    let folder = tempfile::tempdir().unwrap();
    let mut setup = vec!["pragma foreign_keys = off".to_owned()];
    setup.extend(texts(&SMALL));
    setup.extend(small_rows());
    setup.extend(texts(&[
        "create table waits (id int, f int references fresh (id) on delete cascade on update \
         cascade)",
        "insert into waits values (1, 1), (2, 2)",
        "create table hoped (id int primary key, note varchar(20))",
        "insert into hoped values (1, 'x1')",
        "create table hopes (id int, k int references hoped (k) on update cascade)",
        "insert into hopes values (1, 10)",
        "create table again (id integer primary key, a int)",
        "insert into again values (1, 1)",
        // Without a column it means the key that the table has at the time.
        "create table agains (id int, p int references again on update cascade deferrable \
         initially deferred)",
        "insert into agains values (1, 1)",
        "update stamped set at = '2026-01-01' where id = 1",
        "insert into stamps values (1, '2026-01-01')",
        "pragma foreign_keys = on",
    ]));
    let session = new_sqlite(folder.path()).await;
    let mut place = Place::new(DatabaseKind::Sqlite, session, setup).await;
    let front = [
        "alter table spare add column o int references orders (id) on delete cascade; update \
         spare set o = id",
        "create table fresh (id integer primary key, note text, o int references orders (id)); \
         insert into fresh (id, o) values (1, 3)",
        "create temp table spare (id int, note text)",
        "create temp table fresh (id int, note text)",
        "create table fresh (id int, note text); insert into fresh select id, note from solo; \
         drop table solo; alter table fresh rename to solo",
        "create trigger n after delete on orders begin delete from victim; end",
        "alter table hoped add column k int as (id * 10); create unique index j on hoped (k)",
        "create index j on orders (lower(note))",
        "pragma recursive_triggers = on",
        "pragma defer_foreign_keys = on",
        "drop table orders",
        "drop table again; create table again (id int, a int primary key); insert into again \
         values (1, 1)",
        "drop table again; create table again (id int, n int, a int as (n * 10) stored unique, \
         primary key (a)); insert into again (id, n) values (1, 1)",
        "drop view if exists seen",
        "reindex orders",
        "insert or replace into spare values (1, 'a', 2)",
    ];
    let behind = [
        "insert or replace into orders values (3, 'a', 4)",
        "insert into fresh (id) values (1); insert or replace into fresh (id) values (1)",
        "insert into orders values (3, 'a', 1) on conflict (id) do update set id = 60",
        "drop table orders",
        "insert into fresh (id) values (1); drop table fresh",
        "drop table solo",
        "update hoped set id = 51 where id = 1",
        "update again set a = 50 where id = 1",
        "insert into again (id, a) values (2, 1) on conflict (a) do update set a = 60",
    ];
    let wrong = check_behind(&mut place, &front, &behind, &[]).await;
    place.session.close().await;
    nothing_is_wrong(&wrong);
}

#[tokio::test(flavor = "multi_thread")]
async fn migrations_of_sqlite_have_these_words() {
    let folder = tempfile::tempdir().unwrap();
    let mut setup = texts(&project(DatabaseKind::Sqlite));
    setup.extend(texts(&PEOPLE));
    setup.extend(texts(&[
        "insert into orders (user_id, total) values (1, 5), (2, 150)",
        "create table others (id int)",
        "create table more (id int)",
    ]));
    let session = new_sqlite(folder.path()).await;
    let mut place = Place::new(DatabaseKind::Sqlite, session, setup).await;
    let wrong = check_migrations(&mut place).await;
    place.session.close().await;
    nothing_is_wrong(&wrong);
}

/// Signs in as a new user, whose setup begins with taking everything away.
async fn in_new_oracle(tables: Vec<String>, test: impl AsyncFnOnce(&mut Place)) {
    let name = unique("words");
    let port = std::env::var("QUERENT_TEST_ORACLE_PORT");
    let port = port.map_or(15219, |port| port.parse().unwrap());
    let sign_in = async |user: &str, password: &str| {
        let profile = Profile {
            user: Some(user.to_owned()),
            password: Some(Secret::new(password.to_owned())),
            ..test_database(DatabaseKind::Oracle, port)
        };
        OracleDriver.connect(&profile, Purpose::User).await.unwrap()
    };
    let mut admin = sign_in("system", "querent").await;
    must(
        &mut *admin,
        &format!("create user {name} identified by \"only-a-test\""),
    )
    .await;
    let rights = "create session, create table, create view, create sequence, create procedure, \
                  create trigger, create synonym, create type, unlimited tablespace";
    must(&mut *admin, &format!("grant {rights} to {name}")).await;
    let session = sign_in(&name, "only-a-test").await;
    let mut setup = vec![
        "begin for o in (select object_name n, object_type t from user_objects where object_type \
         in ('TABLE', 'VIEW', 'SYNONYM', 'SEQUENCE', 'FUNCTION') and generated = 'N') loop begin \
         execute immediate 'drop ' || o.t || ' \"' || o.n || '\"' || case when o.t = 'TABLE' then \
         ' cascade constraints purge' end; exception when others then null; end; end loop; end;"
            .to_owned(),
    ];
    setup.extend(tables);
    setup.push("commit".to_owned());
    let result = AssertUnwindSafe(async {
        let mut place = Place::new(DatabaseKind::Oracle, session, setup).await;
        place.is_rebuilt = true;
        test(&mut place).await;
        place.session.close().await;
    })
    .catch_unwind()
    .await;
    for _ in 0..100 {
        let gone = run(&mut *admin, &format!("drop user {name} cascade")).await;
        if gone.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    admin.close().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_earlier_statement_hides_what_a_later_one_changes_in_oracle() {
    // It has no `on update`.
    let tables = SMALL
        .iter()
        .map(|sql| sql.replace(" on update cascade", ""));
    let mut setup: Vec<String> = tables.collect();
    setup.extend(small_rows());
    setup.extend(texts(&[
        "create or replace function wipe return number is pragma autonomous_transaction; begin \
         delete from victim; commit; return 1; end;",
        "create or replace trigger t after delete on orders begin delete from victim; end;",
        "alter trigger t disable",
        "create synonym nick for spare",
    ]));
    in_new_oracle(setup, async |place| {
        let front = [
            "alter table orders add (b int)",
            "alter table orders add (w int references moved (id) on delete cascade); update orders \
             set w = id",
            "alter table orders add foreign key (customer) references moved (id) on delete cascade",
            "alter table orders modify (note not null)",
            "alter table orders modify (note varchar(40))",
            "alter trigger t enable",
            "create synonym fresh for orders",
            "create or replace synonym nick for orders",
            "drop synonym nick",
            "create sequence fresh",
            "create global temporary table fresh (id int, note varchar(20)) on commit preserve rows",
            "rename spare to fresh",
            "comment on table orders is 'x'",
            "grant select on orders to public",
            "truncate table items",
        ];
        let behind = [
            "delete from nick where id = 3",
            "insert into log values (wipe, 1, 'x')",
            "delete from log where id = wipe",
        ];
        let wrong = check_behind(place, &front, &behind, &[]).await;
        nothing_is_wrong(&wrong);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/test-db.sh up"]
async fn migrations_of_oracle_have_these_words() {
    let mut setup = texts(&[
        "create table users (id number generated always as identity primary key, email \
         varchar2(255) not null unique, last_login timestamp, created_at timestamp default \
         systimestamp)",
        "create table orders (id number generated always as identity primary key, user_id number \
         not null references users (id), total number(10, 2) not null, created_at timestamp \
         default systimestamp, deleted_at timestamp)",
        "create table lines (id number generated always as identity primary key, order_id number \
         not null references orders (id) on delete cascade, name varchar2(255), amount number \
         default 1 not null)",
        "create table categories (id number primary key, name varchar2(99))",
        "create table others (id int)",
        "create table more (id int)",
    ]);
    setup.extend(PEOPLE.map(|sql| sql.replace("'2026-01-02'", "date '2026-01-02'")));
    for (email, total) in [("Ann@example.com", 5), ("bob@example.com", 150)] {
        setup.push(format!(
            "insert into orders (user_id, total, created_at) select id, {total}, created_at from \
             users where email = '{email}'"
        ));
    }
    in_new_oracle(setup, async |place| {
        nothing_is_wrong(&check_migrations(place).await);
    })
    .await;
}
