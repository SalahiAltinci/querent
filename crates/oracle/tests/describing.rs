//! The catalog and the definitions of objects.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]
#![allow(
    clippy::needless_update,
    reason = "another task can add a field to a type of the catalog"
)]

mod common;

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    time::{Duration, Instant},
};

use common::{DEVELOPER, admin, agent_as, as_user, connect, in_schema, run, value, with_user};
use futures_util::FutureExt;
use querent_core::{
    ErrorKind, Purpose, Session, TransactionState,
    catalog::{
        Argument, ArgumentMode, Catalog, Check, ForeignKey, Identity, Index, IndexPart, Key,
        ObjectKind, ObjectPath, Relation, RelationColumn, RelationKind, Routine, RoutineKind,
        Schema, Sequence, Trigger, Type, TypeKind,
    },
};

fn schema_of<'a>(catalog: &'a Catalog, name: &str) -> &'a Schema {
    let mut schemas = catalog.schemas.iter();
    schemas.find(|schema| schema.name == name).unwrap()
}

fn relation<'a>(schema: &'a Schema, name: &str) -> &'a Relation {
    let mut relations = schema.relations.iter();
    relations.find(|relation| relation.name == name).unwrap()
}

fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

fn strings(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

fn column(name: &str, type_name: &str) -> RelationColumn {
    RelationColumn {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: true,
        ..RelationColumn::default()
    }
}

/// Something of everything, in an order in which it can be created.
const OBJECTS: &[&str] = &[
    "create type mood as object (a number(5,2), b varchar2(10), member function f return number) \
     not final;",
    "create type body mood as member function f return number is begin return a; end; end;",
    "create type nums as table of number(10,2);",
    "create type few as varray(3) of mood;",
    "create domain positive as number(10,2) constraint above_zero check (value > 0)",
    "create sequence counter increment by -2 maxvalue 100 minvalue -5 start with 50 cache 3 cycle",
    "create table customers (
        id number generated always as identity (start with 100) primary key,
        email varchar2(200 char) not null unique,
        name varchar2(20) default 'it''s; me',
        total number(10,2) generated always as (length(name) * 2) virtual,
        m mood,
        created timestamp with time zone default systimestamp not null,
        big interval day(3) to second(2),
        hidden number invisible,
        constraint \"Odd name\" check (length(email) > 3))",
    "comment on table customers is 'People; who buy'",
    "comment on column customers.email is 'it''s unique'",
    "create table orders (
        id number(10) constraint orders_pk primary key,
        customer constraint to_customer references customers on delete cascade,
        parent number(10) constraint to_parent references orders,
        code varchar2(3),
        constraint once unique (customer, code) deferrable initially deferred)",
    "create index orders_expr on orders (upper(code) desc, customer desc, parent)",
    "create bitmap index orders_bit on orders (code)",
    "create table \"Weird name\" (\"select\" number primary key, \"a b\" clob)",
    "create table by_index (a number primary key, b number) organization index",
    "create table parts (at date, v number) partition by range (at) (partition p1 values less \
     than (date '2024-01-01'), partition p2 values less than (maxvalue))",
    "create index parts_v on parts (v) local",
    "create global temporary table temps (a number) on commit preserve rows",
    "create table moods of mood",
    "create view happy (id, feeling) as select id, name from customers where total > 1 with check \
     option",
    "create materialized view summary as select code, count(*) n from orders group by code",
    "create trigger touch before insert or update of code on orders for each row when (new.id > \
     1) begin null; end;",
    "alter trigger touch disable",
    "create trigger instead instead of insert on happy begin null; end;",
    "create procedure work(x in out number, y varchar2 default 'a') is begin x := 1; end;",
    "create function area(w number, m mood) return nums is begin return null; end;",
    "create package kit as
        type point is record (x number);
        c constant number := 1;
        function f(a number) return varchar2;
        function f(a date, b out pls_integer) return boolean;
        procedure p(p point);
     end;",
    "create package body kit as
        function f(a number) return varchar2 is begin return 1; end;
        function f(a date, b out pls_integer) return boolean is begin return true; end;
        procedure p(p point) is begin null; end;
     end kit;",
    "create package only_values as c constant number := 1; end;",
    "create synonym cust for customers",
    "create synonym tools for kit",
    "create synonym numbers for counter",
    "create synonym cust2 for cust",
    "create synonym do_work for work",
];

/// Rights beyond those of the role for developers.
const RIGHTS: &str = "create domain";

async fn with_objects(test: impl AsyncFnOnce(&mut dyn Session, &str)) {
    let rights = format!("{DEVELOPER}, {RIGHTS}");
    with_user(&rights, "", async |_, login| {
        let schema = login.user.to_uppercase();
        let mut session = connect(&as_user(login), Purpose::User).await;
        for sql in OBJECTS {
            run(&mut *session, sql).await;
        }
        test(&mut *session, &schema).await;
        session.close().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_catalog_holds_everything_that_the_shared_type_has_room_for() {
    with_objects(async |session, name| {
        run(
            session,
            "insert into \"Weird name\" select level, null from dual connect by level < 51",
        )
        .await;
        run(
            session,
            "begin dbms_stats.gather_table_stats(user, '\"Weird name\"'); end;",
        )
        .await;
        let catalog = session.catalog().await.unwrap();
        assert!(
            catalog.server.starts_with("Oracle Database "),
            "{}",
            catalog.server
        );
        assert_eq!(catalog.default_schemas, [name]);
        assert!(catalog.schemas.iter().all(|schema| !schema.system));
        let schema = schema_of(&catalog, name);

        let customers = relation(schema, "CUSTOMERS");
        assert_eq!(customers.kind, RelationKind::Table);
        assert_eq!(customers.comment.as_deref(), Some("People; who buy"));
        let columns = [
            RelationColumn {
                nullable: false,
                identity: Some(Identity::Always),
                ..column("ID", "NUMBER")
            },
            RelationColumn {
                nullable: false,
                comment: some("it's unique"),
                ..column("EMAIL", "VARCHAR2(200 CHAR)")
            },
            RelationColumn {
                default: some("'it''s; me'"),
                ..column("NAME", "VARCHAR2(20)")
            },
            RelationColumn {
                generated: some("LENGTH(\"NAME\")*2"),
                ..column("TOTAL", "NUMBER(10,2)")
            },
            column("M", "MOOD"),
            RelationColumn {
                nullable: false,
                default: some("systimestamp"),
                ..column("CREATED", "TIMESTAMP(6) WITH TIME ZONE")
            },
            column("BIG", "INTERVAL DAY(3) TO SECOND(2)"),
            column("HIDDEN", "NUMBER"),
        ];
        assert_eq!(customers.columns, columns);
        assert_eq!(customers.primary_key.as_ref().unwrap().columns, ["ID"]);
        assert_eq!(customers.unique_keys.len(), 1);
        assert_eq!(customers.unique_keys[0].columns, ["EMAIL"]);
        assert_eq!(
            customers.checks,
            [Check {
                name: some("Odd name"),
                expression: "length(email) > 3".to_owned(),
                ..Check::default()
            }]
        );

        let orders = relation(schema, "ORDERS");
        assert_eq!(
            orders.primary_key,
            Some(Key {
                name: some("ORDERS_PK"),
                columns: strings(&["ID"]),
                ..Key::default()
            })
        );
        assert_eq!(orders.unique_keys[0].columns, ["CUSTOMER", "CODE"]);
        let key = |name: &str, column: &str, target: &str, on_delete: Option<&str>| ForeignKey {
            name: some(name),
            columns: strings(&[column]),
            target_schema: schema.name.clone(),
            target_relation: target.to_owned(),
            target_columns: strings(&["ID"]),
            on_delete: on_delete.map(str::to_owned),
            ..ForeignKey::default()
        };
        assert_eq!(
            orders.foreign_keys,
            [
                key("TO_CUSTOMER", "CUSTOMER", "CUSTOMERS", Some("CASCADE")),
                key("TO_PARENT", "PARENT", "ORDERS", None),
            ]
        );
        let index = |name: &str| orders.indexes.iter().find(|index| index.name == name);
        assert_eq!(
            index("ORDERS_EXPR"),
            Some(&Index {
                name: "ORDERS_EXPR".to_owned(),
                unique: false,
                parts: vec![
                    IndexPart::Expression("UPPER(\"CODE\")".to_owned()),
                    IndexPart::Column("CUSTOMER".to_owned()),
                    IndexPart::Column("PARENT".to_owned()),
                ],
                method: some("btree"),
                ..Index::default()
            })
        );
        assert!(index("ORDERS_PK").unwrap().unique);
        assert_eq!(
            index("ORDERS_BIT").unwrap().method.as_deref(),
            Some("bitmap")
        );
        assert_eq!(
            orders.triggers,
            [Trigger {
                name: "TOUCH".to_owned(),
                action: "BEFORE INSERT OR UPDATE FOR EACH ROW WHEN (new.id > 1)".to_owned(),
                ..Trigger::default()
            }]
        );

        let kinds = |name: &str| relation(schema, name).kind;
        assert_eq!(kinds("PARTS"), RelationKind::PartitionedTable);
        assert_eq!(kinds("HAPPY"), RelationKind::View);
        assert_eq!(kinds("SUMMARY"), RelationKind::MaterializedView);
        assert_eq!(relation(schema, "SUMMARY").comment, None);
        assert_eq!(
            relation(schema, "HAPPY").triggers[0].action,
            "INSTEAD OF INSERT"
        );
        assert_eq!(relation(schema, "HAPPY").columns.len(), 2);
        assert_eq!(relation(schema, "BY_INDEX").columns.len(), 2);
        assert_eq!(relation(schema, "MOODS").columns.len(), 2);
        assert_eq!(relation(schema, "Weird name").row_estimate, Some(50));
        assert_eq!(relation(schema, "TEMPS").row_estimate, None);
        // Nothing twice, and nothing of what the server adds.
        let names: Vec<_> = schema.relations.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "BY_INDEX",
                "CUSTOMERS",
                "HAPPY",
                "MOODS",
                "ORDERS",
                "PARTS",
                "SUMMARY",
                "TEMPS",
                "Weird name",
                "CUST",
                "CUST2"
            ]
        );
        for synonym in ["CUST", "CUST2"] {
            let synonym = relation(schema, synonym);
            assert_eq!(synonym.columns, customers.columns);
            assert_eq!(
                synonym.comment,
                Some(format!("a synonym for {name}.CUSTOMERS"))
            );
        }

        let argument = |name, type_name: &str, mode, has_default| Argument {
            name: some(name),
            type_name: type_name.to_owned(),
            mode,
            has_default,
            ..Argument::default()
        };
        let named = |name: &str, package: Option<&str>| -> Vec<&Routine> {
            let is_it = |r: &&Routine| r.name == name && r.package.as_deref() == package;
            schema.routines.iter().filter(is_it).collect()
        };
        assert_eq!(
            named("WORK", None),
            [&Routine {
                name: "WORK".to_owned(),
                kind: RoutineKind::Procedure,
                arguments: vec![
                    argument("X", "NUMBER", ArgumentMode::InOut, false),
                    argument("Y", "VARCHAR2", ArgumentMode::In, true),
                ],
                ..Routine::default()
            }]
        );
        let area = named("AREA", None)[0];
        assert_eq!(area.returns.as_deref(), Some("NUMS"));
        assert_eq!(area.arguments[1].type_name, "MOOD");
        let overloads = named("F", Some("KIT"));
        assert_eq!(overloads.len(), 2);
        assert_ne!(overloads[0].signature, overloads[1].signature);
        assert_eq!(overloads[0].returns.as_deref(), Some("VARCHAR2"));
        assert_eq!(overloads[1].returns.as_deref(), Some("BOOLEAN"));
        assert_eq!(
            overloads[1].arguments[1],
            argument("B", "PLS_INTEGER", ArgumentMode::Out, false)
        );
        assert_eq!(
            named("P", Some("KIT"))[0].arguments[0].type_name,
            "KIT.POINT"
        );
        assert_eq!(named("F", Some("TOOLS")).len(), 2);
        assert_eq!(named("DO_WORK", None).len(), 1);

        let a_type = |name: &str| {
            schema
                .types
                .iter()
                .find(|a_type| a_type.name == name)
                .unwrap()
        };
        assert_eq!(
            a_type("MOOD"),
            &Type {
                name: "MOOD".to_owned(),
                kind: TypeKind::Composite,
                fields: vec![column("A", "NUMBER(5,2)"), column("B", "VARCHAR2(10)")],
                ..Type::default()
            }
        );
        assert_eq!(
            a_type("NUMS").base.as_deref(),
            Some("TABLE OF NUMBER(10,2)")
        );
        assert_eq!(a_type("FEW").base.as_deref(), Some("VARRAY(3) OF MOOD"));
        let positive = a_type("POSITIVE");
        assert_eq!(
            (positive.kind, positive.base.as_deref()),
            (TypeKind::Domain, Some("NUMBER(10,2)"))
        );
        for package in ["KIT", "ONLY_VALUES"] {
            assert_eq!(a_type(package).comment.as_deref(), Some("a package"));
        }
        assert_eq!(schema.types.len(), 7, "{:?}", schema.types);

        let sequence = |name: &str| schema.sequences.iter().find(|s| s.name == name);
        assert_eq!(
            sequence("COUNTER"),
            Some(&Sequence {
                name: "COUNTER".to_owned(),
                ..Sequence::default()
            })
        );
        assert!(sequence("NUMBERS").is_some());
        let owned = schema.sequences.iter().filter_map(|s| s.owned_by.clone());
        let owned: Vec<_> = owned.collect();
        assert_eq!(owned, [("CUSTOMERS".to_owned(), "ID".to_owned())]);
    })
    .await;
}

fn path(kind: ObjectKind, schema: &str, name: &str) -> ObjectPath {
    ObjectPath::new(kind, schema, name)
}

/// Every object that has a definition of its own, in an order in which they can be created.
fn objects(schema: &str) -> Vec<ObjectPath> {
    use ObjectKind::{Relation, Routine, Sequence, Type};
    [
        (Type, "MOOD"),
        (Type, "NUMS"),
        (Type, "FEW"),
        (Type, "POSITIVE"),
        (Sequence, "COUNTER"),
        (Relation, "CUSTOMERS"),
        (Relation, "ORDERS"),
        (Relation, "Weird name"),
        (Relation, "BY_INDEX"),
        (Relation, "PARTS"),
        (Relation, "TEMPS"),
        (Relation, "MOODS"),
        (Relation, "HAPPY"),
        (Relation, "SUMMARY"),
        (Routine, "WORK"),
        (Routine, "AREA"),
        (Routine, "KIT"),
        (Type, "ONLY_VALUES"),
        (Relation, "CUST"),
        (Routine, "TOOLS"),
        (Sequence, "NUMBERS"),
        (Relation, "CUST2"),
        (Routine, "DO_WORK"),
    ]
    .map(|(kind, name)| path(kind, schema, name))
    .to_vec()
}

/// Splits a definition as a script for `sqlplus` would be read.
fn statements(definition: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    for line in definition.lines() {
        let words = current.trim_start().to_lowercase();
        let is_code = words.starts_with("create or replace")
            && ["trigger", "type", "package", "function", "procedure"]
                .iter()
                .any(|word| words.split_whitespace().take(5).any(|found| found == *word));
        if line == "/" && is_code {
            statements.push(std::mem::take(&mut current));
            continue;
        }
        current.push_str(line);
        current.push('\n');
        let words = current.trim_start().to_lowercase();
        let begins_code = words.starts_with("create or replace editionable")
            && !words.contains(" view ")
            && !words.contains(" synonym ");
        if line.trim_end().ends_with(';') && !begins_code {
            statements.push(std::mem::take(&mut current));
        }
    }
    assert!(current.trim().is_empty(), "{current}");
    statements
}

fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

/// The catalog of a schema as text, without the name of the schema and made-up names.
async fn comparable(session: &mut dyn Session, name: &str) -> String {
    let catalog = session.catalog().await.unwrap();
    let schema = schema_of(&catalog, name);
    let text = format!("{schema:#?}").replace(name, "X");
    let made_up = |line: &&str| !line.contains("\"SYS_") && !line.contains("ISEQ$$");
    text.lines().filter(made_up).collect::<Vec<_>>().join("\n")
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn definitions_create_the_same_objects_again() {
    with_objects(async |session, first| {
        // The server takes seconds for each kind, so the others only run in
        // `scripts/test-oracle.sh`.
        let all = std::env::var_os("QUERENT_STRESS").is_some();
        let wanted = |path: &ObjectPath| {
            all || ["MOOD", "COUNTER", "CUSTOMERS"].contains(&path.name.as_str())
        };
        let mut original = Vec::new();
        for path in objects(first).into_iter().filter(wanted) {
            let definition = session.definition(&path).await.unwrap();
            assert!(!definition.contains("Put together"), "{definition}");
            for word in ["PCTFREE", "TABLESPACE", "STORAGE", "INITRANS"] {
                assert!(!definition.contains(word), "{definition}");
            }
            original.push(definition);
        }
        assert_eq!(session.transaction(), TransactionState::Idle);
        let rights = format!("{DEVELOPER}, {RIGHTS}");
        with_user(&rights, "", async |_, login| {
            let second = login.user.to_uppercase();
            let mut other = connect(&as_user(login), Purpose::User).await;
            for definition in &original {
                for sql in statements(&definition.replace(first, &second)) {
                    run(&mut *other, &sql).await;
                }
            }
            // What the server prints about both must be the same, and that includes much that
            // the catalog has no place for. The server takes seconds for each.
            let copies = objects(&second).into_iter().filter(wanted);
            for (path, original) in copies.zip(&original) {
                let copy = other.definition(&path).await.unwrap();
                // The server adds a space before the condition of a trigger each time.
                assert_eq!(
                    words(&copy.replace(&second, first)),
                    words(original),
                    "{original}"
                );
            }
            if all {
                assert_eq!(
                    comparable(&mut *other, &second).await,
                    comparable(session, first).await
                );
            }
            other.close().await;
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn single_objects_have_definitions_too() {
    with_objects(async |session, schema| {
        let part = |kind, name: &str, table: &str| ObjectPath {
            relation: some(table),
            ..path(kind, schema, name)
        };
        let index = part(ObjectKind::Index, "ORDERS_EXPR", "ORDERS");
        let definition = session.definition(&index).await.unwrap();
        assert_eq!(
            definition,
            format!(
                "CREATE INDEX \"{schema}\".\"ORDERS_EXPR\" ON \"{schema}\".\"ORDERS\" \
                 (UPPER(\"CODE\") DESC, \"CUSTOMER\" DESC, \"PARENT\");\n"
            )
        );
        let key = part(ObjectKind::Index, "ORDERS_PK", "ORDERS");
        let definition = session.definition(&key).await.unwrap();
        assert!(
            definition.contains("ADD CONSTRAINT \"ORDERS_PK\" PRIMARY KEY"),
            "{definition}"
        );
        let trigger = part(ObjectKind::Trigger, "TOUCH", "ORDERS");
        let definition = session.definition(&trigger).await.unwrap();
        assert!(
            definition.contains("before insert or update of code"),
            "{definition}"
        );
        assert!(definition.trim_end().ends_with("DISABLE;"), "{definition}");
        let member = ObjectPath {
            signature: some("KIT#2"),
            ..path(ObjectKind::Routine, schema, "F")
        };
        let definition = session.definition(&member).await.unwrap();
        assert!(definition.contains("PACKAGE BODY"), "{definition}");
        for missing in [
            path(ObjectKind::Relation, schema, "MISSING"),
            path(ObjectKind::Routine, schema, "ORDERS"),
            part(ObjectKind::Index, "ORDERS_PK", "CUSTOMERS"),
        ] {
            let error = session.definition(&missing).await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::NotFound);
        }
    })
    .await;
}

/// Neither `dbms_metadata` nor the objects of others work for such a login.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_sees_what_it_may_read_with_definitions_from_the_catalog() {
    with_objects(async |owner, schema| {
        with_user("create session", "read only", async |_, login| {
            let user = login.user.clone();
            for sql in [
                format!("grant read on orders to {user}"),
                format!("grant read on happy to {user}"),
                format!("grant read on summary to {user}"),
                format!("grant read on moods to {user}"),
            ] {
                run(owner, &sql).await;
            }
            let mut agent = agent_as(login).await;
            let catalog = agent.catalog().await.unwrap();
            let names: Vec<_> = catalog.schemas.iter().map(|s| s.name.as_str()).collect();
            assert!(names.contains(&schema) && names.contains(&&*user.to_uppercase()));
            let seen = schema_of(&catalog, schema);
            let relations: Vec<_> = seen.relations.iter().map(|r| r.name.as_str()).collect();
            assert_eq!(relations, ["HAPPY", "MOODS", "ORDERS", "SUMMARY"]);
            assert_eq!(relation(seen, "MOODS").columns[1].type_name, "VARCHAR2(10)");
            // Nothing is known of the table of customers.
            assert_eq!(relation(seen, "ORDERS").foreign_keys.len(), 1);

            assert_eq!(value(&mut *agent, "select 1 from dual").await, "1");
            let orders = path(ObjectKind::Relation, schema, "ORDERS");
            let definition = agent.definition(&orders).await.unwrap();
            println!("{definition}");
            for part in [
                "-- Put together",
                "\"ID\" NUMBER(10) NOT NULL,\n",
                "CONSTRAINT \"ORDERS_PK\" PRIMARY KEY (\"ID\"),\n",
                "CONSTRAINT \"ONCE\" UNIQUE (\"CUSTOMER\", \"CODE\"),\n",
                "CREATE BITMAP INDEX",
                "TRIGGER touch before insert or update of code",
            ] {
                assert!(definition.contains(part), "{part}\n{definition}");
            }
            let happy = path(ObjectKind::Relation, schema, "HAPPY");
            let definition = agent.definition(&happy).await.unwrap();
            assert!(
                definition.contains("(\"ID\", \"FEELING\") AS\nselect id, name from customers")
            );
            // What it can't see, and what is only for the owner.
            let work = path(ObjectKind::Routine, schema, "WORK");
            assert_eq!(
                agent.definition(&work).await.unwrap_err().kind,
                ErrorKind::NotFound
            );
            assert_eq!(agent.transaction(), TransactionState::Idle);
            let error = common::fail(&mut *agent, "select * from dual for update").await;
            assert!(error.code.is_some(), "{error:?}");
            agent.close().await;
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn describing_leaves_an_open_transaction_as_it_was() {
    in_schema(async |session, schema| {
        run(session, "create table t (a number)").await;
        run(session, "set transaction name 'mine'").await;
        run(session, "insert into t values (1)").await;
        let catalog = session.catalog().await.unwrap();
        relation(schema_of(&catalog, schema), "T");
        let table = path(ObjectKind::Relation, schema, "T");
        let definition = session.definition(&table).await.unwrap();
        assert!(definition.starts_with("CREATE TABLE"), "{definition}");
        assert_eq!(session.transaction(), TransactionState::Open);
        assert_eq!(value(session, "select count(*) from t").await, "1");
        run(session, "rollback").await;
        assert_eq!(value(session, "select count(*) from t").await, "0");
        run(session, "alter session set current_schema = system").await;
        let catalog = session.catalog().await.unwrap();
        assert_eq!(catalog.default_schemas, ["SYSTEM"]);
        assert!(schema_of(&catalog, "SYSTEM").system);
        let current = "select sys_context('userenv', 'current_schema') from dual";
        assert_eq!(value(session, current).await, "SYSTEM");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn tables_that_only_serve_others_are_left_out() {
    in_schema(async |session, schema| {
        let mut admin = admin().await;
        // Nothing reads or writes the file.
        let folder = format!("{schema}_FOLDER");
        run(&mut *admin, &format!("create directory {folder} as '/tmp'")).await;
        let grant = format!("grant read, write on directory {folder} to {schema}");
        run(&mut *admin, &grant).await;
        let outside = format!(
            "create table outside (a number) organization external (type oracle_loader default \
             directory {folder} location ('nothing.csv'))"
        );
        for sql in [
            "create table long_rows (a number primary key, b varchar2(4000)) organization index \
             including a overflow",
            "create type names as table of varchar2(20)",
            "create table teams (id number, members names) nested table members store as members",
            "create table dropped (a number)",
            "insert into dropped values (1)",
            "drop table dropped",
            "create table parts (a number) partition by range (a) (partition few values less than \
             (10), partition many values less than (maxvalue))",
            "create view shown as select a from parts",
            "create materialized view kept as select a from parts",
            &outside,
        ] {
            run(session, sql).await;
        }
        let served = "select count(*) from user_tables where iot_type = 'IOT_OVERFLOW' or nested = \
                      'YES' or dropped = 'YES'";
        let served = value(session, served).await;
        let catalog = session.catalog().await;
        run(&mut *admin, &format!("drop directory {folder}")).await;
        assert_ne!(served, "0");
        let catalog = catalog.unwrap();
        let relations = schema_of(&catalog, schema).relations.iter();
        let found: Vec<_> = relations
            .map(|found| (&found.name[..], found.kind))
            .collect();
        let wanted = [
            ("KEPT", RelationKind::MaterializedView),
            ("LONG_ROWS", RelationKind::Table),
            ("OUTSIDE", RelationKind::ForeignTable),
            ("PARTS", RelationKind::PartitionedTable),
            ("SHOWN", RelationKind::View),
            ("TEAMS", RelationKind::Table),
        ];
        assert_eq!(found, wanted);
    })
    .await;
}

/// Time says little about that on a busy server. But the server itself says which plans it will
/// replace the next time that somebody asks the same.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_server_keeps_its_plans_for_the_catalog() {
    with_objects(async |session, _| {
        let mut admin = admin().await;
        for _ in 0..2 {
            let now = "select to_char(sysdate, 'yyyymmddhh24miss') from dual";
            let started = value(&mut *admin, now).await;
            session.catalog().await.unwrap();
            // Only plans that somebody has used since then. The server is shared, and can still have
            // those of an engine that did it right. It notes the time late, and a load can take less
            // than a second, so a few seconds more.
            let plans = format!(
                "from v$sql where parsing_schema_name = 'SYS' \
                 and sql_text like 'select /*+ %sys.all\\_%' escape '\\' \
                 and last_active_time >= to_date('{started}', 'yyyymmddhh24miss') - 5 / 86400"
            );
            // Only to see that this finds them. How many there are says nothing, because other tests
            // push plans out of the server's memory: the large ones had left 5 of 20.
            let count = value(&mut *admin, &format!("select count(*) {plans}")).await;
            assert_ne!(count, "0");
            let replaced = format!(
                "select listagg(regexp_substr(sql_text, 'sys\\.all_[a-z_]+'), ' ') {plans} \
                 and is_reoptimizable = 'Y'"
            );
            assert_eq!(value(&mut *admin, &replaced).await, "∅");
        }
    })
    .await;
}

/// The queries name the schemas in lists of a fixed length, and these are more than fit into one. The
/// last schema has the name of the first in small letters, and comes into another list than that one.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn many_schemas_are_complete_and_hold_only_what_the_user_may_see() {
    let stress = std::env::var_os("QUERENT_STRESS").is_some();
    let (count, tables) = if stress { (60, 300) } else { (12, 2) };
    with_user("create session", "", async |admin, login| {
        let reader = login.user.to_uppercase();
        // The reader sees all tables of a schema but the last, and the routine and the type of all
        // schemas but the first.
        let make = "declare
              s varchar2(128);
              procedure run(what varchar2) is
              begin
                execute immediate replace(replace(replace(what, 'SCHEMA', s), 'READER', '<reader>'),
                  'NAME', trim('\"' from s));
              end;
            begin
              for i in 1..<count> loop
                s := '<reader>_' || i;
                if i = <count> then
                  s := '\"' || lower('<reader>_1') || '\"';
                end if;
                run('create user SCHEMA identified by \"only-a-test\"');
                run('grant unlimited tablespace to SCHEMA');
                for t in 1..<tables> loop
                  run('create table SCHEMA.t' || t || ' (id number primary key, parent number default 1 '
                    || 'references SCHEMA.t1, check (parent > 0)) segment creation deferred');
                  if t < <tables> then
                    run('grant read on SCHEMA.t' || t || ' to READER');
                  end if;
                end loop;
                run('comment on column SCHEMA.t1.id is ''of NAME''');
                run('create type SCHEMA.pair as object (a number, b number)');
                run('create procedure SCHEMA.work(a number) is begin null; end;');
                if i > 1 then
                  run('grant execute on SCHEMA.pair to READER');
                  run('grant execute on SCHEMA.work to READER');
                end if;
              end loop;
            end;";
        let make = make
            .replace("<reader>", &reader)
            .replace("<count>", &count.to_string())
            .replace("<tables>", &tables.to_string());
        let mut names: Vec<String> = (1..count).map(|i| format!("{reader}_{i}")).collect();
        names.push(format!("{reader}_1").to_lowercase());
        let catalogs = AssertUnwindSafe(async {
            run(admin, &make).await;
            let mut session = connect(&as_user(login), Purpose::User).await;
            let started = Instant::now();
            let catalog = session.catalog().await.unwrap();
            println!("{count} schemas: {:?}", started.elapsed());
            for setting in ["nls_sort = binary_ci", "nls_comp = linguistic"] {
                run(&mut *session, &format!("alter session set {setting}")).await;
            }
            let without_case = session.catalog().await.unwrap();
            session.close().await;
            [catalog, without_case]
        })
        .catch_unwind()
        .await;
        for name in &names {
            run(admin, &format!("drop user if exists \"{name}\" cascade")).await;
        }
        let catalogs = catalogs.unwrap_or_else(|panic| resume_unwind(panic));
        names.sort();
        for catalog in catalogs {
            let schemas = catalog.schemas.iter();
            let found: Vec<_> = schemas.filter(|s| names.contains(&s.name)).collect();
            assert_eq!(found.len(), count);
            for schema in found {
                assert_eq!(schema.relations.len(), tables - 1, "{}", schema.name);
                for table in &schema.relations {
                    assert_eq!(table.columns.len(), 2);
                    assert_eq!(table.columns[1].default.as_deref(), Some("1"));
                    assert!(table.primary_key.is_some());
                    assert_eq!(table.foreign_keys[0].target_columns, ["ID"]);
                    assert_eq!((table.checks.len(), table.indexes.len()), (1, 1));
                }
                let comment = relation(schema, "T1").columns[0].comment.clone();
                assert_eq!(comment, Some(format!("of {}", schema.name)));
                let seen = usize::from(schema.name != format!("{reader}_1"));
                assert_eq!((schema.types.len(), schema.routines.len()), (seen, seen));
                assert!(schema.types.iter().all(|pair| pair.fields.len() == 2));
                assert!(schema.routines.iter().all(|work| work.arguments.len() == 1));
            }
        }
    })
    .await;
}

/// Different queries find these, and the columns are only read for schemas that one of them has found.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_schema_of_which_only_a_view_or_an_object_table_is_seen_shows_their_columns() {
    with_user("unlimited tablespace", "", async |_, viewed| {
        with_user("unlimited tablespace", "", async |_, typed| {
            with_user("create session", "", async |admin, login| {
                let viewed = viewed.user.to_uppercase();
                let typed = typed.user.to_uppercase();
                let reader = &login.user;
                for sql in [
                    format!("create table {viewed}.hidden (a number, b number)"),
                    format!("create view {viewed}.seen as select a, b from {viewed}.hidden"),
                    format!("grant read on {viewed}.seen to {reader}"),
                    format!("create type {typed}.pair as object (a number, b number)"),
                    format!("create table {typed}.seen of {typed}.pair"),
                    format!("grant read on {typed}.seen to {reader}"),
                ] {
                    run(admin, &sql).await;
                }
                let mut session = connect(&as_user(login), Purpose::User).await;
                let catalog = session.catalog().await.unwrap();
                session.close().await;
                for (name, kind) in [(viewed, RelationKind::View), (typed, RelationKind::Table)] {
                    let relations = &schema_of(&catalog, &name).relations;
                    assert_eq!(relations.len(), 1, "{relations:?}");
                    assert_eq!((&relations[0].name[..], relations[0].kind), ("SEEN", kind));
                    let columns = relations[0].columns.iter();
                    let columns: Vec<_> = columns.map(|column| &column.name[..]).collect();
                    assert_eq!(columns, ["A", "B"]);
                }
            })
            .await;
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn many_packages_have_all_their_members() {
    in_schema(async |session, schema| {
        // Making so many takes minutes, see `scripts/test-oracle.sh`.
        let stress = std::env::var_os("QUERENT_STRESS").is_some();
        let count = if stress { 2_000 } else { 20 };
        let sql = "declare members varchar2(4000); begin for i in 1..20 loop members := members || \
                   'procedure p' || i || '(a number, b varchar2); '; end loop; for i in 1..COUNT \
                   loop execute immediate 'create package k' || i || ' as ' || members || 'end;'; \
                   execute immediate 'create synonym s' || i || ' for k' || i; end loop; end;";
        run(session, &sql.replace("COUNT", &count.to_string())).await;
        let started = Instant::now();
        let catalog = session.catalog().await.unwrap();
        println!("{count} packages: {:?}", started.elapsed());
        let schema = schema_of(&catalog, schema);
        // Once in the package, and once in its synonym.
        assert_eq!(schema.types.len(), 2 * count);
        assert_eq!(schema.routines.len(), 2 * 20 * count);
        assert!(schema.routines.iter().all(|one| one.arguments.len() == 2));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn many_tables_need_no_more_time_for_each() {
    in_schema(async |session, schema| {
        // Making so many takes minutes, see `scripts/test-oracle.sh`.
        let stress = std::env::var_os("QUERENT_STRESS").is_some();
        let count = if stress { 5_000 } else { 300 };
        let sql = "begin for i in 1..COUNT loop execute immediate 'create table t' || i || ' (id \
                   number generated by default as identity primary key, a varchar2(9) default \
                   ''x'' not null, b number references t1, check (b > 0)) segment creation \
                   deferred'; execute immediate 'create index i' || i || ' on t' || i || ' (a, b + \
                   1)'; end loop; end;";
        run(session, &sql.replace("COUNT", &count.to_string())).await;
        let started = Instant::now();
        let catalog = session.catalog().await.unwrap();
        println!("{count} tables: {:?}", started.elapsed());
        // On a quiet server it is a few seconds. A query for each table takes an hour with 5,000.
        assert!(started.elapsed() < Duration::from_secs(300));
        let schema = schema_of(&catalog, schema);
        assert_eq!(schema.relations.len(), count);
        for table in &schema.relations {
            assert_eq!(table.columns.len(), 3);
            assert_eq!(table.foreign_keys.len(), 1);
            assert_eq!(table.checks.len(), 1);
            assert_eq!(table.indexes.len(), 2);
        }
    })
    .await;
}
