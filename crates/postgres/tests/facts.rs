//! Which tables are simple: a change of their rows does what it says. Each way of running
//! something besides that somebody knows is here, and so are the tables of ordinary projects, for
//! which a warning would teach people to read over it.
#![allow(clippy::unwrap_used)]

mod common;

use common::{in_database, in_schema, run, unique_name, user, value, with_role};
use querent_core::{
    Purpose, Session,
    facts::{Change, Facts, FollowUp, ObjectName, Question, TableFacts},
};

fn name(text: &str) -> ObjectName {
    match text.split_once('.') {
        Some((schema, name)) => ObjectName::of(schema, name),
        None => ObjectName {
            schema: None,
            name: text.to_owned(),
        },
    }
}

async fn ask(session: &mut dyn Session, tables: &[&str]) -> Facts {
    let question = Question {
        tables: tables.iter().map(|one| name(one)).collect(),
        ..Question::default()
    };
    session.facts(&question).await.unwrap()
}

async fn table(session: &mut dyn Session, name: &str) -> TableFacts {
    let found = ask(session, &[name]).await.tables.pop().unwrap();
    found.unwrap_or_else(|| panic!("there is no {name}"))
}

async fn run_all(session: &mut dyn Session, statements: &[&str]) {
    for statement in statements {
        run(session, statement).await;
    }
}

const CODE: [&str; 4] = [
    "create function f() returns int language sql as 'select 1'",
    "create function g(int) returns bool language sql immutable as 'select true'",
    "create function h(text) returns text language sql immutable as 'select $1'",
    "create function same(int, int) returns bool language sql as 'select true'",
];

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_table_that_can_run_something_is_not_simple() {
    const TYPE: &str = "has a column of a type that can run something";
    const FUNCTION: &str = "uses a function of somebody in a default, a check or an index";
    in_schema(async |session, schema| {
        run_all(session, &CODE).await;
        let lo = "lo_unlink(77)";
        let table_xml = "length(table_to_xml('pg_class'::regclass, true, true, '')::text)";
        let by_number = "('x'::cstring)";
        let definitions = [
            ("create table {} (a int default f())", FUNCTION),
            ("create table {} (a int default (1 + f()))", FUNCTION),
            ("create table {} (a int check (g(a)))", FUNCTION),
            (
                "create table {} (a int check (a is not null or g(a)))",
                FUNCTION,
            ),
            (
                "create table {} (a int, b text generated always as (h('x')) stored)",
                FUNCTION,
            ),
            (
                &*format!("create table {{}} (a int default {lo})"),
                FUNCTION,
            ),
            (
                &*format!("create table {{}} (a int default {table_xml})"),
                FUNCTION,
            ),
            (
                &*format!(
                    "create table {{}} (a int, b oid default pg_catalog.regclassin{by_number})"
                ),
                FUNCTION,
            ),
            ("create table {} (a int check (a <=!> 1))", FUNCTION),
            (
                "create table {} (a text check (xmlelement(name x, a) is not null))",
                FUNCTION,
            ),
            ("create table {} (a d1)", TYPE),
            ("create table {} (a d2)", TYPE),
            ("create table {} (a d1[])", TYPE),
            ("create table {} (a pair)", TYPE),
            ("create table {} (a span)", TYPE),
            ("create table {} (a d0 default ('1'::d1))", TYPE),
            ("create table {} (a int check (a::d1 is not null))", TYPE),
            (
                "create table {} (a int) partition by range (a)",
                "is partitioned",
            ),
            (
                "create table {} () inherits (parent)",
                "shares its rows with another table",
            ),
            ("create view {} as select 1 as a", "is a view"),
            ("create materialized view {} as select 1 as a", "is a view"),
            ("create table {} of pair", "has a type of its own"),
            ("create sequence {}", "isn't an ordinary table"),
        ];
        run_all(
            session,
            &[
                "create operator <=!> (function = same, leftarg = int, rightarg = int)",
                "create domain d0 as int check (value > 0)",
                "create domain d1 as int check (g(value))",
                "create domain d2 as d1",
                "create type pair as (a int, b text)",
                "create type span as range (subtype = float8)",
                "create table parent (a int)",
            ],
        )
        .await;
        for (at, (definition, why)) in definitions.iter().enumerate() {
            let name = format!("t{at}");
            run(session, &definition.replace("{}", &name)).await;
            let found = table(session, &name).await;
            assert_eq!(found.doubt, Some(*why), "{definition}");
        }
        assert_eq!(
            table(session, "parent").await.doubt,
            Some("has tables that share its rows")
        );
        for (at, (more, why)) in [
            ("create index on {} (h(b))", FUNCTION),
            ("create index on {} (a) where g(a)", FUNCTION),
            ("create statistics s on (h(b)), a from {}", FUNCTION),
            (
                "create rule r as on insert to {} do also select 1",
                "has rules",
            ),
            (
                "create rule r as on delete to {} do instead nothing",
                "has rules",
            ),
        ]
        .iter()
        .enumerate()
        {
            let name = format!("m{at}");
            run(session, &format!("create table {name} (a int, b text)")).await;
            assert_eq!(table(session, &name).await.doubt, None);
            run(session, &more.replace("{}", &name)).await;
            assert_eq!(table(session, &name).await.doubt, Some(*why), "{more}");
        }
        // Names of the server, and none at all.
        let system = table(session, "pg_class").await;
        assert_eq!(system.doubt, Some("belongs to the database itself"));
        let facts = ask(session, &["nothing", "nowhere.at_all", "t0"]).await;
        assert!(facts.tables[0].is_none() && facts.tables[1].is_none());
        assert_eq!(facts.tables[2].as_ref().unwrap().schema, schema);
        assert_eq!((facts.doubt, facts.definition_doubt), (None, None));
        assert_eq!(facts.new_schema, schema);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn policies_count_for_those_whom_they_hold_for() {
    let schema = unique_name();
    with_role(&common::profile(), "", async |admin, login| {
        let user = login.user.clone();
        run_all(
            admin,
            &[
                &format!("create schema {schema}"),
                &format!("grant usage on schema {schema} to {user}"),
                &format!("create table {schema}.a (id int)"),
                &format!("alter table {schema}.a enable row level security"),
                &format!("grant all on {schema}.a to {user}"),
            ],
        )
        .await;
        let path = format!("{schema}.a");
        let own = table(admin, &path).await.doubt;
        let profile = querent_core::Profile {
            user: Some(login.user),
            password: login.password,
            ..common::profile()
        };
        let mut other = common::connect(&profile, Purpose::User).await;
        let others = table(&mut *other, &path).await.doubt;
        run(admin, &format!("drop schema {schema} cascade")).await;
        assert_eq!(own, None, "a superuser");
        assert_eq!(others, Some("has policies that hold for this login"));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn triggers_and_the_keys_of_other_tables_are_told() {
    in_schema(async |session, schema| {
        run_all(
            session,
            &[
                "create function t() returns trigger language plpgsql as 'begin return null; end'",
                "create table a (id int primary key, n int unique, m int generated always as (id \
                 + 1) stored)",
                "create table b (id int, a_id int references a on delete cascade)",
                "create table c (n int references a (n) on delete set null on update cascade)",
                "create table d (a_id int references a)",
                "create trigger x after insert or delete on a execute function t()",
                "create trigger y after truncate on a execute function t()",
                "create trigger z after update on a for each row execute function t()",
                "alter table a disable trigger z",
            ],
        )
        .await;
        let a = table(session, "a").await;
        assert_eq!((a.doubt, &*a.schema, &*a.name), (None, schema, "a"));
        assert_eq!(a.columns, ["id", "n", "m"]);
        assert_eq!(a.also_change, ["m"]);
        assert_eq!(
            a.triggers,
            [Change::Insert, Change::Delete, Change::Truncate]
        );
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
        assert_eq!(a.referred_by[1].columns, ["n"]);
        assert_eq!(a.referred_by[1].target_columns, ["n"]);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn what_holds_for_the_whole_database_makes_everything_doubtful() {
    in_database(async |profile| {
        let mut session = common::connect(profile, Purpose::User).await;
        let session = &mut *session;
        run_all(session, &CODE).await;
        run(session, "create table a (id int)").await;
        let doubts = async |session: &mut dyn Session| {
            let facts = ask(session, &["a"]).await;
            assert_eq!(facts.tables[0].as_ref().unwrap().doubt, None);
            (facts.doubt, facts.definition_doubt)
        };
        assert_eq!(doubts(session).await, (None, None));

        // A sign that nothing of the server has can't be taken for another one.
        run(
            session,
            "create operator <=!> (function = same, leftarg = int, rightarg = int)",
        )
        .await;
        assert_eq!(doubts(session).await, (None, None));
        let sign = Some("has an operator of its own with a usual sign");
        run(session, "create type mood as enum ('a')").await;
        run(
            session,
            "create function moody(mood, mood) returns bool language sql as 'select true'",
        )
        .await;
        for (create, drop) in [
            (
                "create operator public.= (function = same, leftarg = int, rightarg = int)",
                "= (int, int)",
            ),
            (
                "create operator >= (function = moody, leftarg = mood, rightarg = mood)",
                ">= (mood, mood)",
            ),
            (
                "create operator - (function = g, rightarg = int)",
                "- (none, int)",
            ),
            (
                "create operator !~~ (function = same, leftarg = int, rightarg = int)",
                "!~~ (int, int)",
            ),
        ] {
            run(session, create).await;
            assert_eq!(doubts(session).await, (sign, None), "{create}");
            run(session, &format!("drop operator public.{drop}")).await;
        }
        let cast = Some("has a conversion of its own between types");
        run(
            session,
            "create function to_mood(int) returns mood language sql as $$ select 'a'::mood $$",
        )
        .await;
        run(
            session,
            "create cast (int as mood) with function to_mood(int) as implicit",
        )
        .await;
        assert_eq!(doubts(session).await, (cast, None));
        run(session, "drop cast (int as mood)").await;

        let path = Some("looks for usual names elsewhere first");
        run(session, "set search_path = public, pg_catalog").await;
        assert_eq!(doubts(session).await, (path, None));
        run(session, "set search_path = public").await;

        run_all(
            session,
            &[
                "create function e() returns event_trigger language plpgsql as 'begin end'",
                "create event trigger x on ddl_command_end execute function e()",
            ],
        )
        .await;
        let waits = Some("has triggers that wait for definitions");
        assert_eq!(doubts(session).await, (None, waits));
        run(session, "alter event trigger x disable").await;
        assert_eq!(doubts(session).await, (None, None));
    })
    .await;
}

/// An extension of the list is fine, and a function that somebody has added to it isn't.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn usual_extensions_are_trusted_as_far_as_they_are_in_c() {
    in_database(async |profile| {
        let mut session = common::connect(profile, Purpose::User).await;
        let session = &mut *session;
        for extension in [
            "citext",
            "hstore",
            "ltree",
            "pg_trgm",
            "\"uuid-ossp\"",
            "pgcrypto",
            "btree_gist",
            "btree_gin",
            "intarray",
            "unaccent",
            "dblink",
        ] {
            run(session, &format!("create extension {extension}")).await;
        }
        run_all(
            session,
            &[
                "create table a (id uuid primary key default uuid_generate_v4(), mail citext unique,
                    tags hstore, path ltree, name text, span tstzrange, room int,
                    exclude using gist (room with =, span with &&))",
                "create index on a using gin (name gin_trgm_ops)",
                "create index on a using gist (path)",
                "create table b (x text default dblink_exec('x', 'delete from a'))",
                "create function g(int) returns bool language sql immutable as 'select true'",
                "create table c (x int check (g(x)))",
                "alter extension hstore add function g(int)",
            ],
        )
        .await;
        let facts = ask(session, &["a", "b", "c"]).await;
        let doubts: Vec<_> = facts
            .tables
            .iter()
            .map(|one| one.as_ref().unwrap().doubt)
            .collect();
        let function = Some("uses a function of somebody in a default, a check or an index");
        assert_eq!(doubts, [None, function, function]);
        assert_eq!(facts.doubt, None);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn names_that_look_built_in_are_looked_for() {
    in_schema(async |session, _| {
        run_all(
            session,
            &[
                "create function lower(int) returns text language sql as 'select null::text'",
                "create function wipe() returns int language sql as 'select 1'",
                "create type mood as enum ('a')",
                "create domain rank as int",
                "create table abs (id int)",
                "create domain small as int check (value < 9)",
                "create domain own as int check (pg_catalog.length(wipe()::text) > 0)",
                "create sequence numbers",
                "create table a (id int)",
            ],
        )
        .await;
        let names = |all: &[&str]| all.iter().map(|one| name(one)).collect::<Vec<_>>();
        let question = Question {
            types: names(&["mood", "small", "own", "int4", "nothing"]),
            sequences: names(&["numbers", "a", "nothing"]),
            routines: ["lower", "upper", "wipe", "id", "rank", "abs", "mood"]
                .map(ToOwned::to_owned)
                .to_vec(),
            ..Question::default()
        };
        let facts = session.facts(&question).await.unwrap();
        let simple: Vec<bool> = facts.types.iter().map(Option::is_none).collect();
        assert_eq!(simple, [true, true, false, true, false]);
        assert_eq!(facts.sequences, [true, false, false]);
        let mut routines = facts.routines.clone();
        routines.sort();
        assert_eq!(routines, ["lower", "rank", "wipe"]);
    })
    .await;
}

/// The tables that frameworks create for a small shop.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn tables_of_ordinary_projects_are_simple() {
    in_schema(async |session, _| {
        let projects: [(&str, &[&str]); 5] = [
            (
                "django",
                &[
                    "create table auth_user (id integer not null primary key generated by default as
                        identity, password varchar(128) not null, last_login timestamp with time
                        zone null, is_superuser boolean not null, username varchar(150) not null
                        unique, email varchar(254) not null, date_joined timestamp with time zone
                        not null)",
                    "create table shop_product (id bigint not null primary key generated by default
                        as identity, name varchar(200) not null, slug varchar(50) not null unique,
                        price numeric(10, 2) not null, stock integer not null check (stock >= 0),
                        data jsonb not null, photo varchar(100) not null)",
                    "create table shop_order (id bigint not null primary key generated by default as
                        identity, state varchar(10) not null, created timestamp with time zone not
                        null, user_id integer not null references auth_user (id) deferrable
                        initially deferred)",
                    "create table shop_line (id bigint not null primary key generated by default as
                        identity, amount smallint not null check (amount >= 0), order_id bigint not
                        null references shop_order (id) deferrable initially deferred, product_id
                        bigint not null references shop_product (id) deferrable initially deferred,
                        constraint one_line unique (order_id, product_id))",
                    "create index shop_product_slug_like on shop_product (slug varchar_pattern_ops)",
                    "create index auth_user_username_like on auth_user (username varchar_pattern_ops)",
                    "create index shop_order_user on shop_order (user_id)",
                ],
            ),
            (
                "rails",
                &[
                    "create table users (id bigserial primary key, email character varying default
                        '' not null, encrypted_password character varying default '' not null,
                        reset_password_sent_at timestamp(6) without time zone, settings jsonb
                        default '{}' not null, created_at timestamp(6) without time zone not null,
                        updated_at timestamp(6) without time zone not null)",
                    "create type order_status as enum ('pending', 'paid', 'shipped')",
                    "create table orders (id uuid default gen_random_uuid() not null primary key,
                        user_id bigint not null constraint fk_rails_1 references users (id), status
                        order_status default 'pending' not null, total_cents integer default 0 not
                        null, tags character varying[] default '{}', created_at timestamp(6) not
                        null, updated_at timestamp(6) not null, constraint positive check
                        (total_cents >= 0))",
                    "create unique index index_users_on_email on users (lower(email))",
                    "create index index_orders_open on orders (user_id) where status = 'pending'",
                    "create index index_users_on_settings on users using gin (settings)",
                ],
            ),
            (
                "laravel",
                &[
                    "create table members (id bigserial not null primary key, name varchar(255) not
                        null, email varchar(255) not null, email_verified_at timestamp(0) without
                        time zone null, remember_token varchar(100) null, created_at timestamp(0)
                        without time zone null, updated_at timestamp(0) without time zone null)",
                    "create table posts (id bigserial not null primary key, member_id bigint not
                        null, status varchar(255) check (status in ('draft', 'published')) not null
                        default 'draft', body text not null, meta json null, published_at timestamp
                        default current_timestamp, deleted_at timestamp(0) null)",
                    "alter table posts add constraint posts_member_foreign foreign key (member_id)
                        references members (id) on delete cascade",
                    "create table jobs (id bigserial primary key, queue varchar(255) not null,
                        payload text not null, attempts smallint not null, reserved_at integer null)",
                    "create index jobs_queue_index on jobs (queue)",
                    "create index posts_search on posts using gin (to_tsvector('english', body))",
                ],
            ),
            (
                "prisma",
                &[
                    "create type \"Role\" as enum ('USER', 'ADMIN')",
                    "create table \"User\" (\"id\" text not null, \"email\" text not null, \"role\"
                        \"Role\" not null default 'USER', \"roles\" \"Role\"[] default
                        array['USER']::\"Role\"[], \"createdAt\" timestamp(3) not null default
                        current_timestamp, \"updatedAt\" timestamp(3) not null, constraint
                        \"User_pkey\" primary key (\"id\"))",
                    "create table \"Post\" (\"id\" serial not null primary key, \"title\" text not
                        null, \"price\" decimal(65,30) not null, \"data\" jsonb, \"authorId\" text
                        not null references \"User\" (\"id\") on delete cascade on update cascade)",
                    "create unique index \"User_email_key\" on \"User\" (\"email\")",
                ],
            ),
            (
                "hibernate",
                &[
                    "create sequence invoice_seq start with 1 increment by 50",
                    "create table customer (id bigint not null, active boolean not null, name
                        varchar(255), since date, version integer, primary key (id))",
                    "create table invoice (amount numeric(38,2), id bigint not null, customer_id
                        bigint, number uuid unique, created timestamp(6) with time zone, state
                        varchar(255) check (state in ('OPEN','PAID')), kind smallint check (kind
                        between 0 and 2), photo oid, content bytea, primary key (id))",
                    "alter table if exists invoice add constraint fk7 foreign key (customer_id)
                        references customer",
                ],
            ),
        ];
        let mut count = 0;
        for (project, statements) in projects {
            run_all(session, statements).await;
            let all = "select string_agg(c.relname, ',') from pg_class c
                where c.relkind = 'r' and c.relnamespace = current_schema()::regnamespace";
            let all = value(session, all).await;
            let names: Vec<&str> = all.split(',').collect();
            let facts = ask(session, &names).await;
            for table in facts.tables {
                let table = table.unwrap();
                assert_eq!(table.doubt, None, "{project}: {}", table.name);
                count += 1;
            }
        }
        assert!(count > 30, "{count}");
    })
    .await;
}

/// Nobody has thought about what a column means that isn't on this list.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn every_property_of_a_table_was_looked_at() {
    let mut session = user().await;
    let columns = "select string_agg(a.attname, ' ' order by a.attname) from pg_attribute a
        where a.attrelid = 'pg_class'::regclass and a.attnum > 0";
    let columns = value(&mut *session, columns).await;
    let known: Vec<&str> = querent_postgres::KNOWN_COLUMNS.split_whitespace().collect();
    let new = columns.split(' ').filter(|one| !known.contains(one));
    assert_eq!(new.collect::<Vec<_>>(), [""; 0]);
}

/// The lock lets others read and write, but nobody gives the table a trigger before the end.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn nobody_changes_a_table_that_is_held() {
    in_schema(async |session, schema| {
        run_all(
            session,
            &[
                "create table a (id int)",
                "create view v as select 1 as one",
                "create function t() returns trigger language plpgsql as 'begin return null; end'",
                "begin",
            ],
        )
        .await;
        let tables = [
            name(&format!("{schema}.a")),
            name(&format!("{schema}.v")),
            name("no.such"),
        ];
        session.hold(&tables).await.unwrap();
        assert_eq!(table(session, "a").await.doubt, None);
        let mut other = user().await;
        run(&mut *other, &format!("set search_path = {schema}")).await;
        run(&mut *other, "insert into a values (1)").await;
        run(&mut *other, "set lock_timeout = '100ms'").await;
        let create = "create trigger x after insert on a execute function t()";
        let error = common::fail(&mut *other, create).await;
        assert_eq!(error.code.as_deref(), Some("55P03"), "{error:?}");
        run(session, "insert into a values (2)").await;
        run(session, "commit").await;
        run(&mut *other, create).await;
        assert_eq!(table(session, "a").await.triggers, [Change::Insert]);
    })
    .await;
}
