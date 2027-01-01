//! Which tables are simple: a change of their rows then does what it says.
#![allow(clippy::unwrap_used)]

mod common;

use common::{DEVELOPER, as_user, connect, in_schema, run, value, with_user};
use querent_core::{
    Access, Profile, Purpose, Session,
    facts::{Change, Facts, FollowUp, ObjectName, Question, TableFacts},
};

const FUNCTION: &str = "has a column or an index with a function of somebody";
const TYPE: &str = "has a column of a type that can run something";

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

async fn run_all(session: &mut dyn Session, statements: &[&str]) {
    for statement in statements {
        run(session, statement).await;
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_table_that_can_run_something_is_not_simple() {
    in_schema(async |session, schema| {
        run_all(
            session,
            &[
                "create function f(a number) return number deterministic is begin return a; end;",
                "create package p is function f(a number) return number deterministic; end;",
                "create package body p is function f(a number) return number deterministic is
                    begin return a; end; end;",
                "create type o as object (a number, map member function m return number)",
                "create type names as varray(3) of varchar2(9)",
                "create table plain (id number primary key, name varchar2(9))",
                "create synonym another for plain",
            ],
        )
        .await;
        let unusual = "isn't an ordinary table";
        for (at, (create, why)) in [
            ("create table {} (id number, v number as (f(id)))", FUNCTION),
            (
                "create table {} (id number, v number as (1 + p.f(id)))",
                FUNCTION,
            ),
            ("create table {} (id number, v o)", TYPE),
            ("create table {} (id number, v names)", TYPE),
            ("create table {} of o", "has a type of its own"),
            (
                "create table {} (id number primary key) organization index",
                unusual,
            ),
            ("create global temporary table {} (id number)", unusual),
            ("create view {} as select * from plain", "is a view"),
            (
                "create materialized view {} as select * from plain",
                "is a view",
            ),
            (
                "create synonym {} for plain",
                "is another name for something else",
            ),
        ]
        .iter()
        .enumerate()
        {
            let name = format!("T{at}");
            run(session, &create.replace("{}", &name)).await;
            assert_eq!(table(session, &name).await.doubt, Some(*why), "{create}");
        }
        let follows = "has a materialized view that follows it";
        assert_eq!(table(session, "PLAIN").await.doubt, Some(follows));
        for (at, (more, why)) in [
            ("create index {}i on {} (f(id))", FUNCTION),
            (
                "create index {}i on {} (id, upper(name), p.f(id))",
                FUNCTION,
            ),
            ("create materialized view log on {} with rowid", follows),
        ]
        .iter()
        .enumerate()
        {
            let name = format!("M{at}");
            let create = format!("create table {name} (id number, name varchar2(9))");
            run(session, &create).await;
            assert_eq!(table(session, &name).await.doubt, None);
            run(session, &more.replace("{}", &name)).await;
            assert_eq!(table(session, &name).await.doubt, Some(*why), "{more}");
        }
        let facts = ask(session, &["NOTHING", "NO.WHERE", "plain"]).await;
        assert_eq!(facts.tables, [None, None, None]);
        assert_eq!((facts.doubt, facts.definition_doubt), (None, None));
        assert_eq!(facts.new_schema, schema);
        assert!(!facts.ignores_case);
    })
    .await;
}

/// Everything here rests on it: only virtual columns are searched for functions.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_server_takes_no_function_of_somebody_into_a_default_or_a_check() {
    in_schema(async |session, _| {
        run(
            session,
            "create function f(a number) return number deterministic is begin return a; end;",
        )
        .await;
        for refused in [
            "create table a (id number default f(1))",
            "create table a (id number default on null f(1))",
            "create table a (id number, check (f(id) > 0))",
            "create table a (id number, check (id > 0 or f(id) > 0))",
        ] {
            common::fail(session, refused).await;
        }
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
                "create table a (id number primary key, n number, m number, unique (n, m))",
                "create table b (a_id number references a on delete cascade)",
                "create table c (x number, y number,
                    foreign key (x, y) references a (n, m) on delete set null)",
                "create table d (a_id number references a)",
                "create table e (a_id number references a disable)",
                "create trigger t1 before insert or delete on a begin null; end;",
                "create trigger t2 after update of n on a for each row begin null; end;",
                "alter trigger t2 disable",
                "create trigger t3 for insert on b compound trigger
                    after statement is begin null; end after statement; end;",
            ],
        )
        .await;
        let a = table(session, "A").await;
        assert_eq!(a.doubt, None);
        assert_eq!(a.columns, ["ID", "N", "M"]);
        assert_eq!(a.triggers, [Change::Insert, Change::Delete]);
        assert_eq!(table(session, "B").await.triggers, [Change::Insert]);
        let references: Vec<_> = a
            .referred_by
            .iter()
            .map(|one| (&*one.schema, &*one.name, one.on_delete))
            .collect();
        assert_eq!(
            references,
            [
                (schema, "B", FollowUp::Cascade),
                (schema, "C", FollowUp::Set),
                (schema, "D", FollowUp::Nothing),
            ]
        );
        assert_eq!(a.referred_by[1].columns, ["X", "Y"]);
        assert_eq!(a.referred_by[1].target_columns, ["N", "M"]);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn policies_and_the_tables_of_others_are_not_simple() {
    with_user(DEVELOPER, "", async |admin, login| {
        let owner = login.user.to_uppercase();
        let mut user = connect(&as_user(login), Purpose::User).await;
        run_all(
            &mut *user,
            &[
                "create table a (id number)",
                "create table c (id number)",
                "create function f(a varchar2, b varchar2) return varchar2 is
                    begin return '1 = 1'; end;",
            ],
        )
        .await;
        let block = format!("begin dbms_rls.add_policy('{owner}', 'A', 'P', '{owner}', 'F'); end;");
        run(admin, &block).await;
        let facts = ask(&mut *user, &["A", "C"]).await;
        let doubts: Vec<_> = facts
            .tables
            .iter()
            .map(|one| one.as_ref().unwrap().doubt)
            .collect();
        assert_eq!(doubts, [Some("has policies"), None]);

        // The administrator sees every trigger, and another user doesn't.
        let path = format!("{owner}.C");
        assert_eq!(table(admin, &path).await.doubt, None);
        with_user("create session", "", async |admin, other| {
            let grant = format!("grant select, delete on {path} to {}", other.user);
            run(admin, &grant).await;
            let mut other = connect(&as_user(other), Purpose::User).await;
            let hidden = "belongs to another user, and can have triggers that this login can't see";
            assert_eq!(table(&mut *other, &path).await.doubt, Some(hidden));
            other.close().await;
        })
        .await;
        user.close().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn triggers_of_a_schema_make_definitions_doubtful() {
    in_schema(async |session, _| {
        let doubts = async |session: &mut dyn Session| {
            let facts = ask(session, &[]).await;
            (facts.doubt, facts.definition_doubt)
        };
        run(
            session,
            "create trigger t1 after logon on schema begin null; end;",
        )
        .await;
        assert_eq!(doubts(session).await, (None, None));
        run(
            session,
            "create trigger t2 after create on schema begin null; end;",
        )
        .await;
        let waits = Some("has triggers that wait for definitions");
        assert_eq!(doubts(session).await, (None, waits));
        run(
            session,
            "create trigger t3 after servererror on schema begin null; end;",
        )
        .await;
        let errors = Some("has triggers that wait for errors");
        assert_eq!(doubts(session).await, (errors, waits));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn names_that_can_be_called_are_looked_for() {
    in_schema(async |session, _| {
        run_all(
            session,
            &[
                "create function wipe return number is begin return 1; end;",
                "create sequence numbers",
                "create table a (id number)",
            ],
        )
        .await;
        let names = ["NUMBERS", "A"].map(|one| ObjectName {
            schema: None,
            name: one.to_owned(),
        });
        let question = Question {
            sequences: names.to_vec(),
            routines: ["WIPE", "UPPER", "ID", "A"].map(ToOwned::to_owned).to_vec(),
            ..Question::default()
        };
        let facts = session.facts(&question).await.unwrap();
        assert_eq!(facts.routines, ["WIPE"]);
        assert_eq!(facts.sequences, [true, false]);
    })
    .await;
}

/// A function can write in a transaction of its own, also while a query reads. Only a session that
/// the server has made read-only may count rows.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_session_says_that_it_refuses_writes_only_after_the_server_has_agreed() {
    with_user(DEVELOPER, "", async |_, login| {
        let profile = Profile {
            access: Access::ReadOnly,
            ..as_user(login.clone())
        };
        let mut writer = connect(&as_user(login), Purpose::User).await;
        ask(&mut *writer, &[]).await;
        assert!(!writer.refuses_writes());
        run_all(
            &mut *writer,
            &[
                "create table a (id number)",
                "insert into a values (1)",
                "create function wipe return number is pragma autonomous_transaction;
                    begin delete from a; commit; return 1; end;",
            ],
        )
        .await;
        let mut reader = connect(&profile, Purpose::User).await;
        assert!(!reader.refuses_writes());
        ask(&mut *reader, &["A"]).await;
        if reader.refuses_writes() {
            common::fail(&mut *reader, "select wipe from dual").await;
        }
        assert_eq!(value(&mut *writer, "select count(*) from a").await, "1");
        reader.close().await;
        writer.close().await;
    })
    .await;
}

/// The tables that Hibernate, Django, Rails and Laravel create for a small shop.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn tables_of_ordinary_projects_are_simple() {
    in_schema(async |session, _| {
        run_all(
            session,
            &[
                "create sequence order_seq start with 1 increment by 50",
                "create table customer (id number(19,0) not null, name varchar2(255 char), active
                    number(1,0) not null check (active in (0,1)), since date, primary key (id))",
                "create table invoice (id number(19,0) not null, customer_id number(19,0), total
                    number(38,2), state varchar2(255 char) check (state in ('OPEN','PAID')),
                    created timestamp(6) with time zone, note clob, primary key (id))",
                "alter table invoice add constraint fk1 foreign key (customer_id)
                    references customer",
                "create table shop_product (id number(19) generated by default on null as identity
                    not null primary key, name nvarchar2(200) null, price number(10, 2) not null,
                    data nclob null check (data is json), stock number(11) not null check
                    (stock >= 0))",
                "create index by_name on shop_product (upper(name), price desc)",
                "create table users (id number(38) not null primary key, email varchar2(255) not
                    null unique, token raw(16) default sys_guid(), created_at timestamp(6) default
                    current_timestamp not null)",
                "create table orders (id number primary key, user_id number not null references
                    users on delete cascade, placed date not null, total number as (round(id, 2)))
                    partition by range (placed) interval (numtoyminterval(1, 'MONTH'))
                    (partition p1 values less than (date '2020-01-01'))",
            ],
        )
        .await;
        let names = ["CUSTOMER", "INVOICE", "SHOP_PRODUCT", "USERS", "ORDERS"];
        let facts = ask(session, &names).await;
        for table in facts.tables {
            let table = table.unwrap();
            assert_eq!(table.doubt, None, "{}", table.name);
        }
    })
    .await;
}

/// Nobody has thought about what a column means that isn't on this list.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn every_property_of_a_table_was_looked_at() {
    in_schema(async |session, _| {
        let columns = "select listagg(column_name, ' ') within group (order by column_id)
            from all_tab_columns where owner = 'SYS' and table_name = 'ALL_TABLES'";
        let columns = value(session, columns).await;
        let known: Vec<&str> = querent_oracle::KNOWN_COLUMNS.split_whitespace().collect();
        let new = columns.split(' ').filter(|one| !known.contains(one));
        assert_eq!(new.collect::<Vec<_>>(), [""; 0]);
    })
    .await;
}
