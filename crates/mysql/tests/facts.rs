//! Which tables are simple: a change of their rows does what it says, and can be undone.
#![allow(clippy::unwrap_used)]

mod common;

use common::{admin, connect, in_database, profile_in, run, value, with_login};
use querent_core::{
    Login, Profile, Purpose, Session,
    facts::{Change, Facts, FollowUp, MissingRight, ObjectName, Question, TableFacts},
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

async fn table(session: &mut dyn Session, name: &str) -> TableFacts {
    let found = ask(session, &[name]).await.tables.pop().unwrap();
    found.unwrap_or_else(|| panic!("there is no {name}"))
}

const ENGINE: &str = "has an engine that can't undo a change, or keeps its rows elsewhere";

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn only_tables_with_transactions_and_rows_of_their_own_are_simple() {
    in_database(async |session, database| {
        for statement in [
            "create table a (id int primary key, n int as (id + 1), t datetime default now())",
            "create table moves (a int default 1, b int as (a + 1) stored, c datetime, d datetime \
             default now() on update now(), `on update` int)",
            "create table parts (id int) partition by hash (id) partitions 2",
            "create table plain (id int) engine = myisam",
            "create table many (id int) engine = merge union = (plain)",
            "create table kept (id int) engine = memory",
            "create view v as select * from a",
        ] {
            run(session, statement).await;
        }
        for (name, doubt, keeps_changes) in [
            ("a", None, false),
            ("parts", None, false),
            ("plain", Some(ENGINE), true),
            ("many", Some(ENGINE), true),
            ("kept", Some(ENGINE), true),
            ("v", Some("is a view"), false),
            ("mysql.user", Some("belongs to the database itself"), true),
        ] {
            let found = table(session, name).await;
            if name != "mysql.user" {
                assert_eq!(found.keeps_changes, keeps_changes, "{name}");
                assert_eq!(found.schema, database);
            }
            assert_eq!(found.doubt, doubt, "{name}");
        }
        let a = table(session, "a").await;
        assert_eq!(a.columns, ["id", "n", "t"]);
        assert_eq!(a.also_change, ["n"]);
        assert_eq!(table(session, "moves").await.also_change, ["b", "d"]);
        let facts = ask(session, &["nothing", "no.where", "it's \\ not"]).await;
        assert_eq!(facts.tables, [None, None, None]);
        assert_eq!(facts.new_schema, database);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn names_that_differ_in_capitals_are_the_same_only_where_the_server_says_so() {
    in_database(async |session, _| {
        let ignores_case = value(session, "select @@lower_case_table_names").await != "0";
        run(session, "create table Orders (id int)").await;
        run(session, "create table `été` (id int)").await;
        if !ignores_case {
            run(session, "create table orders (id int) engine = myisam").await;
        }
        let facts = ask(session, &["Orders", "orders", "ORDERS", "ete"]).await;
        assert_eq!(facts.ignores_case, ignores_case);
        let found: Vec<_> = facts
            .tables
            .iter()
            .map(|one| one.as_ref().map(|one| one.doubt))
            .collect();
        match ignores_case {
            true => assert_eq!(found, [Some(None), Some(None), Some(None), None]),
            false => assert_eq!(found, [Some(None), Some(Some(ENGINE)), None, None]),
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn triggers_and_the_keys_of_other_tables_are_told() {
    in_database(async |session, database| {
        for statement in [
            "create table a (id int primary key, n int, m int, unique (n, m))",
            "create table b (id int, a_id int, foreign key (a_id) references a (id) on delete cascade)",
            "create table c (x int, y int, foreign key (x, y) references a (n, m) on delete set null
                on update cascade)",
            "create table d (a_id int, foreign key (a_id) references a (id))",
            "create trigger t1 before insert on a for each row set new.n = 1",
            "create trigger t2 after delete on a for each row set @x = 1",
        ] {
            run(session, statement).await;
        }
        let a = table(session, "a").await;
        assert_eq!(a.doubt, None);
        assert_eq!(a.triggers.len(), 2);
        assert!(a.triggers.contains(&Change::Insert) && a.triggers.contains(&Change::Delete));
        let references: Vec<_> = a
            .referred_by
            .iter()
            .map(|one| (&*one.schema, &*one.name, one.on_delete, one.on_update))
            .collect();
        assert_eq!(
            references,
            [
                (database, "b", FollowUp::Cascade, FollowUp::Nothing),
                (database, "c", FollowUp::Set, FollowUp::Cascade),
                (database, "d", FollowUp::Nothing, FollowUp::Nothing),
            ]
        );
        assert_eq!(a.referred_by[1].columns, ["x", "y"]);
        assert_eq!(a.referred_by[1].target_columns, ["n", "m"]);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_login_that_may_not_see_triggers_is_told_so() {
    in_database(async |session, database| {
        run(session, "create table a (id int)").await;
        run(session, "create table b (id int)").await;
        run(
            session,
            "create trigger t after delete on a for each row set @x = 1",
        )
        .await;
        let as_user = |login: &Login| Profile {
            user: Some(login.user.clone()),
            password: login.password.clone(),
            agent_login: None,
            ..profile_in(database, login)
        };
        let hidden = Some("can have triggers that this login has no right to see");
        for (grants, expected) in [
            (
                &["grant select, insert, delete on {db}.* to '{user}'@'%'"][..],
                [hidden, hidden],
            ),
            (
                &[
                    "grant select, delete on {db}.* to '{user}'@'%'",
                    "grant trigger on {db}.b to '{user}'@'%'",
                ],
                [hidden, None],
            ),
            (&["grant all on {db}.* to '{user}'@'%'"], [None, None]),
        ] {
            with_login(database, grants, async |login| {
                let mut user = connect(&as_user(&login), Purpose::User).await;
                let facts = ask(&mut *user, &["a", "b"]).await;
                let doubts = facts.tables.iter().map(|one| one.as_ref().unwrap().doubt);
                assert_eq!(doubts.collect::<Vec<_>>(), expected, "{grants:?}");
                user.close().await;
            })
            .await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_login_without_the_right_learns_which_grant_ends_it() {
    in_database(async |session, database| {
        run(session, "create table a (id int)").await;
        run(session, "create table b (id int)").await;
        assert_eq!(session.missing_right().await.unwrap(), None);
        // `_` stands for any letter, and the server takes only one of the grants that fit.
        let pattern = database.replacen('_', "\\_", 1);
        let escaped = database.replace('_', "\\_");
        for (grants, place) in [
            (
                vec!["grant select on {db}.* to '{user}'@'%'".to_owned()],
                database,
            ),
            (
                vec![format!("grant select on `{pattern}`.* to '{{user}}'@'%'")],
                &*pattern,
            ),
            (
                vec![
                    "grant select on {db}.* to '{user}'@'%'".to_owned(),
                    "grant trigger on {db}.a to '{user}'@'%'".to_owned(),
                ],
                database,
            ),
            // Nothing names the whole database yet.
            (
                vec![
                    "grant select on {db}.a to '{user}'@'%'".to_owned(),
                    "grant select on {db}.b to '{user}'@'%'".to_owned(),
                ],
                &*escaped,
            ),
        ] {
            let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
            with_login(database, &grants, async |login| {
                let profile = Profile {
                    user: Some(login.user.clone()),
                    password: login.password.clone(),
                    agent_login: None,
                    ..profile_in(database, &login)
                };
                let mut user = connect(&profile, Purpose::User).await;
                let missing = user.missing_right().await.unwrap();
                let grant = format!("grant trigger on `{place}`.* to '{}'@'%'", login.user);
                let expected = MissingRight {
                    name: "TRIGGER".to_owned(),
                    grant: grant.clone(),
                };
                assert_eq!(missing, Some(expected), "{grants:?}");
                user.close().await;
                // And it does.
                let mut admin = admin().await;
                run(&mut *admin, &grant).await;
                admin.close().await;
                let mut user = connect(&profile, Purpose::User).await;
                assert_eq!(user.missing_right().await.unwrap(), None, "{grants:?}");
                assert_eq!(table(&mut *user, "b").await.doubt, None, "{grants:?}");
                user.close().await;
            })
            .await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_grant_that_is_shown_reaches_no_database_with_a_similar_name() {
    in_database(async |session, database| {
        run(session, "create table a (id int)").await;
        // Fits when `_` stands for any letter.
        let similar = database.replace('_', "x");
        let mut admin = admin().await;
        run(&mut *admin, &format!("create database {similar}")).await;
        run(&mut *admin, &format!("create table {similar}.a (id int)")).await;
        let grants = ["grant select on {db}.a to '{user}'@'%'"];
        with_login(database, &grants, async |login| {
            let profile = Profile {
                user: Some(login.user.clone()),
                password: login.password.clone(),
                agent_login: None,
                ..profile_in(database, &login)
            };
            let mut user = connect(&profile, Purpose::User).await;
            let missing = user.missing_right().await.unwrap().unwrap();
            user.close().await;
            run(&mut *admin, &missing.grant).await;
            let mut user = connect(&profile, Purpose::User).await;
            let other = format!("{similar}.a");
            let found = ask(&mut *user, &["a", &other]).await.tables;
            user.close().await;
            run(&mut *admin, &format!("drop database {similar}")).await;
            admin.close().await;
            assert_eq!(found[0].as_ref().unwrap().doubt, None);
            // It isn't even there for this login.
            assert_eq!(found[1], None);
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn functions_of_somebody_are_known_by_their_names() {
    in_database(async |session, _| {
        run(
            session,
            "create function Lower_Of(a int) returns int deterministic no sql return a",
        )
        .await;
        let question = Question {
            routines: ["lower_of", "lower", "it's"]
                .map(ToOwned::to_owned)
                .to_vec(),
            ..Question::default()
        };
        let facts = session.facts(&question).await.unwrap();
        assert_eq!(facts.routines, ["lower_of"]);
        let is_mariadb = value(session, "select version()").await.contains("MariaDB");
        if is_mariadb {
            run(session, "create sequence numbers").await;
            run(session, "create table n (id int default nextval(numbers))").await;
            run(
                session,
                "create table s (id int default setval(numbers, 5))",
            )
            .await;
            assert_eq!(table(session, "n").await.doubt, None);
            let doubt = Some("has a default that sets a sequence");
            assert_eq!(table(session, "s").await.doubt, doubt);
        }
    })
    .await;
}

/// Others read and write, but nobody gives the table a trigger before the end.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn nobody_changes_a_table_that_is_held() {
    in_database(async |session, database| {
        run(session, "create table a (id int) engine = innodb").await;
        run(session, "start transaction").await;
        let tables = [ObjectName::of(database, "a"), ObjectName::of("no", "such")];
        session.hold(&tables).await.unwrap();
        assert_eq!(table(session, "a").await.doubt, None);
        let mut other = admin().await;
        run(&mut *other, &format!("use {database}")).await;
        run(&mut *other, "insert into a values (1)").await;
        run(&mut *other, "set lock_wait_timeout = 1").await;
        let create = "create trigger t after insert on a for each row set @x = 1";
        let error = common::fail(&mut *other, create).await;
        assert_eq!(error.code.as_deref(), Some("1205"), "{error:?}");
        run(session, "insert into a values (2)").await;
        run(session, "commit").await;
        run(&mut *other, create).await;
        other.close().await;
    })
    .await;
}

/// The tables that Laravel, Django, Rails, Prisma and Hibernate create for a small shop.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn tables_of_ordinary_projects_are_simple() {
    in_database(async |session, _| {
        let tables = [
            (
                "users",
                "create table users (id bigint unsigned not null auto_increment primary key,
                name varchar(255) not null, email varchar(255) not null unique, settings json null,
                created_at timestamp null, updated_at timestamp null)
                default character set utf8mb4 collate 'utf8mb4_unicode_ci'",
            ),
            (
                "posts",
                "create table posts (id bigint unsigned not null auto_increment primary key,
                user_id bigint unsigned not null, status enum('draft', 'published') not null default
                'draft', body longtext not null, constraint posts_user foreign key (user_id)
                references users (id) on delete cascade)",
            ),
            (
                "shop_order",
                "create table shop_order (id bigint auto_increment not null primary key,
                state varchar(10) not null, created datetime(6) not null, amount int unsigned not
                null check (amount >= 0), total numeric(10, 2) not null)",
            ),
            (
                "orders",
                "create table orders (id char(36) primary key, total_cents int default 0 not
                null, created_at datetime(6) not null, updated_at datetime(6) not null default
                current_timestamp(6) on update current_timestamp(6), index by_date (created_at))
                engine=InnoDB default charset=utf8mb4",
            ),
            (
                "User",
                "create table `User` (`id` varchar(191) not null, `role` enum('USER', 'ADMIN')
                not null default 'USER', `createdAt` datetime(3) not null default
                current_timestamp(3), primary key (`id`)) default character set utf8mb4",
            ),
            (
                "customer",
                "create table customer (active bit not null, since date, id bigint not
                null, name varchar(255), primary key (id)) engine=InnoDB",
            ),
        ];
        for (name, create) in tables {
            run(session, create).await;
            assert_eq!(table(session, name).await.doubt, None, "{name}");
        }
    })
    .await;
}

/// Nobody has thought about what a column means that isn't on this list.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn every_property_of_a_table_was_looked_at() {
    let mut session = admin().await;
    let columns = "select group_concat(column_name) from information_schema.columns
        where table_schema = 'information_schema' and lower(table_name) = 'tables'";
    let columns = value(&mut *session, columns).await;
    let known: Vec<&str> = querent_mysql::KNOWN_COLUMNS.split_whitespace().collect();
    let new = columns.split(',').filter(|one| !known.contains(one));
    assert_eq!(new.collect::<Vec<_>>(), [""; 0]);
}
