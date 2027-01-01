//! Which tables are simple: a change of their rows then does what it says.
#![allow(clippy::unwrap_used)]

mod common;

use common::{File, run, value};
use querent_core::{
    Access, Purpose, Session,
    facts::{Change, Facts, FollowUp, ObjectName, Question, TableFacts},
};

async fn ask(session: &mut dyn Session, tables: &[&str]) -> Facts {
    let name = |text: &&str| match text.split_once('.') {
        Some((schema, name)) => ObjectName::of(schema, name),
        None => ObjectName {
            schema: None,
            name: (*text).to_owned(),
        },
    };
    let question = Question {
        tables: tables.iter().map(name).collect(),
        ..Question::default()
    };
    session.facts(&question).await.unwrap()
}

fn all(facts: Facts) -> Vec<TableFacts> {
    facts.tables.into_iter().map(Option::unwrap).collect()
}

#[tokio::test]
async fn a_table_that_does_more_than_it_is_told_is_not_simple() {
    let file = File::new(
        "create table a (id integer primary key, n text unique, m as (n || 'x'), check (n <> ''));
         create table b (id integer primary key on conflict replace);
         create table c (id integer, n text unique /* so */ ON /* it */ Conflict ignore);
         create virtual table f using fts5(x);
         create view v as select 1 as one;
         create table s (id integer primary key autoincrement) strict;",
    );
    let mut session = file.user().await;
    let collide = Some("has its own rule for rows that collide");
    let own = Some("belongs to the database itself");
    for (name, doubt) in [
        ("a", None),
        ("A", None),
        ("MAIN.a", None),
        ("s", None),
        ("b", collide),
        ("c", collide),
        ("f", Some("isn't an ordinary table")),
        ("v", Some("is a view")),
        ("sqlite_schema", own),
        ("SQLITE_sequence", own),
    ] {
        let found = all(ask(&mut *session, &[name]).await).remove(0);
        assert_eq!(found.doubt, doubt, "{name}");
        assert_eq!(found.schema, "main");
    }
    let facts = ask(&mut *session, &["nothing", "no.a", "temp.a"]).await;
    assert_eq!(facts.tables, [None, None, None]);
    assert!(facts.ignores_case && facts.doubt.is_none());
}

#[tokio::test]
async fn triggers_and_the_keys_of_other_tables_are_told() {
    let file = File::new(
        "create table A (id integer primary key, n text, m integer as (id + 1) stored);
         create table b (a_id integer references a on delete cascade);
         create table c (x integer references \"a\" (id) on delete set null on update cascade);
         create table d (a_id integer references a (id) on delete restrict);
         create trigger \"update\" after /* delete */ insert on a begin select 1; end;
         create trigger t2 before delete on a begin select 1; end;",
    );
    let mut session = file.user().await;
    let a = all(ask(&mut *session, &["a"]).await).remove(0);
    assert_eq!((a.doubt, &*a.name), (None, "A"));
    assert_eq!(a.columns, ["id", "n", "m"]);
    assert_eq!(a.also_change, ["m"]);
    assert!(a.triggers.contains(&Change::Insert) && a.triggers.contains(&Change::Delete));
    assert_eq!(a.triggers.len(), 2);
    let references: Vec<_> = a
        .referred_by
        .iter()
        .map(|one| (&*one.name, one.on_delete, one.on_update))
        .collect();
    assert_eq!(
        references,
        [
            ("b", FollowUp::Cascade, FollowUp::Nothing),
            ("c", FollowUp::Set, FollowUp::Cascade),
            ("d", FollowUp::Nothing, FollowUp::Nothing),
        ]
    );
    assert_eq!(a.referred_by[0].target_columns, ["id"]);
}

#[tokio::test]
async fn only_a_session_that_cannot_write_says_so() {
    let file = File::new("create table a (id integer)");
    let mut profile = file.profile();
    assert!(!file.user().await.refuses_writes());
    assert!(file.agent().await.refuses_writes());
    profile.access = Access::ReadOnly;
    let mut reader = common::connect(&profile, Purpose::User).await.unwrap();
    assert!(reader.refuses_writes());
    common::refusal(&mut *reader, "insert into a values (1)").await;
}

/// The tables that Django, Rails, Laravel and Prisma create for a small shop.
#[tokio::test]
async fn tables_of_ordinary_projects_are_simple() {
    let file = File::new(
        "create table \"auth_user\" (\"id\" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
            \"username\" varchar(150) NOT NULL UNIQUE, \"is_active\" bool NOT NULL);
         create table \"shop_order\" (\"id\" integer NOT NULL PRIMARY KEY AUTOINCREMENT, \"data\"
            text NOT NULL CHECK ((JSON_VALID(\"data\") OR \"data\" IS NULL)), \"total\" decimal NOT
            NULL, \"user_id\" integer NOT NULL REFERENCES \"auth_user\" (\"id\") DEFERRABLE
            INITIALLY DEFERRED);
         create index \"shop_order_user\" on \"shop_order\" (\"user_id\");
         create table users (id integer primary key autoincrement not null, email varchar default
            '' not null, created_at datetime(6) not null);
         create unique index index_users_on_email on users (email);
         create index index_users_lower on users (lower(email)) where email <> '';
         create table posts (\"id\" integer primary key autoincrement not null, \"user_id\" integer
            not null, \"state\" varchar check (\"state\" in ('draft', 'done')) not null default
            'draft', foreign key(\"user_id\") references \"users\"(\"id\") on delete cascade);
         create table \"Profile\" (\"id\" TEXT NOT NULL PRIMARY KEY, \"createdAt\" DATETIME NOT NULL
            DEFAULT CURRENT_TIMESTAMP, \"userId\" INTEGER NOT NULL, CONSTRAINT \"Profile_userId\"
            FOREIGN KEY (\"userId\") REFERENCES \"users\" (\"id\") ON DELETE RESTRICT ON UPDATE
            CASCADE);",
    );
    let mut session = file.user().await;
    let names = ["auth_user", "shop_order", "users", "posts", "Profile"];
    for table in all(ask(&mut *session, &names).await) {
        assert_eq!(table.doubt, None, "{}", table.name);
    }
}

/// Nobody has thought about what a column means that isn't on this list.
#[tokio::test]
async fn every_property_of_a_table_was_looked_at() {
    let file = File::new("create table a (id integer)");
    let mut session = file.user().await;
    let known: Vec<&str> = querent_sqlite::KNOWN_COLUMNS.split_whitespace().collect();
    for statement in ["select * from sqlite_schema", "pragma table_list"] {
        let columns = run(&mut *session, statement).await.columns;
        let columns: Vec<String> = columns.into_iter().map(|one| one.name).collect();
        assert!(!columns.is_empty());
        let new = columns.iter().filter(|one| !known.contains(&&***one));
        assert_eq!(new.collect::<Vec<_>>(), [""; 0]);
    }
    assert_eq!(value(&mut *session, "select count(*) from a").await, "0");
}
