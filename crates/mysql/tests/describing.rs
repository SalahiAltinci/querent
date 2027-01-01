//! The catalog and definitions.

#![allow(clippy::unwrap_used, reason = "a test")]

mod common;

use std::time::{Duration, Instant};

use common::*;
use querent_core::{
    ErrorKind, Purpose, Session,
    catalog::{
        ArgumentMode, Catalog, Identity, IndexPart, ObjectKind, ObjectPath, RelationKind,
        RoutineKind, Schema,
    },
};

const OBJECTS: &[&str] = &[
    "create table `Odd ``name` (id int)",
    "create table p (id int auto_increment primary key, name varchar(20) not null \
     default 'a''b\\\\c' comment 'the name', size int default 5, made datetime default \
     current_timestamp, twice int generated always as (size * 2), unique key names (name), \
     key both_ (size, name), constraint positive check (size > 0))",
    "create table c (id int, parent int, constraint up foreign key (parent) references p (id) \
     on delete cascade)",
    "create view v as select id, name from p where name <> 'x'",
    "create trigger tidy before insert on p for each row set new.size = new.size",
    "create procedure work(in amount int, out answer varchar(3)) begin set answer = 'ok'; end",
    "create function work(a int) returns int deterministic return a",
];

fn schema<'a>(catalog: &'a Catalog, name: &str) -> &'a Schema {
    catalog.schemas.iter().find(|s| s.name == name).unwrap()
}

async fn setup(s: &mut dyn Session) {
    for sql in OBJECTS {
        run(s, sql).await;
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_catalog_has_all_objects() {
    in_database(async |s, database| {
        setup(s).await;
        let catalog = s.catalog().await.unwrap();
        assert_eq!(catalog.default_schemas, [database]);
        assert!(catalog.server.starts_with("MySQL") || catalog.server.starts_with("MariaDB"));
        assert_eq!(catalog.missing, Vec::<String>::new());
        assert!(schema(&catalog, "information_schema").system);
        let schema = schema(&catalog, database);
        assert!(!schema.system);
        let names: Vec<&str> = schema.relations.iter().map(|r| &*r.name).collect();
        assert_eq!(names, ["Odd `name", "c", "p", "v"]);

        let p = &schema.relations[2];
        let column = |name: &str| p.columns.iter().find(|c| c.name == name).unwrap();
        assert_eq!(column("id").identity, Some(Identity::ByDefault));
        assert_eq!(column("name").comment.as_deref(), Some("the name"));
        assert!(!column("name").nullable);
        let default = column("name").default.as_deref().unwrap();
        // Written as SQL, so it can be used as it is.
        assert_eq!(value(s, &format!("select {default}")).await, "a'b\\c");
        assert_eq!(column("size").default.as_deref(), Some("5"));
        assert!(
            column("twice")
                .generated
                .as_deref()
                .unwrap()
                .contains("`size` * 2")
        );
        assert_eq!(p.primary_key.as_ref().unwrap().columns, ["id"]);
        assert_eq!(p.unique_keys.len(), 1);
        assert_eq!(p.unique_keys[0].columns, ["name"]);
        let both = p.indexes.iter().find(|i| i.name == "both_").unwrap();
        assert_eq!(
            both.parts,
            [
                IndexPart::Column("size".to_owned()),
                IndexPart::Column("name".to_owned())
            ]
        );
        assert_eq!(p.checks.len(), 1);
        assert!(
            p.checks[0].expression.contains("`size` > 0"),
            "{:?}",
            p.checks
        );
        assert_eq!(p.triggers[0].name, "tidy");
        assert!(
            p.triggers[0]
                .action
                .starts_with("BEFORE INSERT FOR EACH ROW")
        );

        let key = &schema.relations[1].foreign_keys[0];
        assert_eq!(key.columns, ["parent"]);
        assert_eq!(key.target_schema, database);
        assert_eq!(key.target_relation, "p");
        assert_eq!(key.target_columns, ["id"]);
        assert_eq!(key.on_delete.as_deref(), Some("CASCADE"));
        assert_eq!(key.on_update, None);

        let view = &schema.relations[3];
        assert_eq!(view.kind, RelationKind::View);
        assert_eq!(view.columns.len(), 2);
        assert!(view.columns.iter().all(|c| c.default.is_none()));

        let [first, second] = &schema.routines[..] else {
            panic!("{:?}", schema.routines);
        };
        let (function, procedure) = if first.kind == RoutineKind::Function {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(function.signature, "function");
        assert_eq!(function.returns.as_deref().map(|t| &t[..3]), Some("int"));
        assert_eq!(function.arguments.len(), 1);
        assert_eq!(procedure.signature, "procedure");
        assert_eq!(procedure.returns, None);
        assert_eq!(procedure.arguments[1].mode, ArgumentMode::Out);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn definitions_create_the_objects_again() {
    in_database(async |s, database| {
        setup(s).await;
        let path = |kind, name: &str| ObjectPath::new(kind, database, name);
        let mut function = path(ObjectKind::Routine, "work");
        function.signature = Some("function".to_owned());
        let mut procedure = function.clone();
        procedure.signature = Some("procedure".to_owned());
        let mut trigger = path(ObjectKind::Trigger, "tidy");
        trigger.relation = Some("p".to_owned());
        let objects = [
            path(ObjectKind::Relation, "Odd `name"),
            path(ObjectKind::Relation, "p"),
            path(ObjectKind::Relation, "c"),
            path(ObjectKind::Relation, "v"),
            trigger,
            function,
            procedure,
        ];
        let mut made = Vec::new();
        for object in &objects {
            made.push(s.definition(object).await.unwrap());
        }
        let copy = unique_name();
        run(s, &format!("create database {copy}")).await;
        run(s, &format!("use {copy}")).await;
        for sql in &made {
            // Views and foreign keys name the database in full.
            run(s, &sql.replace(database, &copy)).await;
        }
        run(s, &format!("drop database {copy}")).await;

        for (name, start) in [
            ("names", "UNIQUE KEY"),
            ("both_", "KEY"),
            ("PRIMARY", "PRIMARY KEY"),
        ] {
            let mut index = path(ObjectKind::Index, name);
            index.relation = Some("p".to_owned());
            let text = s.definition(&index).await.unwrap();
            assert!(text.contains(&format!("add {start}")), "{text}");
        }
        for object in [
            path(ObjectKind::Relation, "nothing"),
            path(ObjectKind::Routine, "nothing"),
            path(ObjectKind::Type, "p"),
            ObjectPath::new(ObjectKind::Relation, "no such", "p"),
            path(ObjectKind::Relation, "p`; drop table p; `"),
        ] {
            let error = s.definition(&object).await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::NotFound, "{object:?}: {error:?}");
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_login_that_may_see_little_gets_the_rest_and_hears_what_is_missing() {
    in_database(async |s, database| {
        setup(s).await;
        with_login(
            database,
            &["grant select on {db}.p to '{user}'@'%'"],
            async |login| {
                let mut agent = connect(&profile_in(database, &login), Purpose::Agent).await;
                let catalog = agent.catalog().await.unwrap();
                assert_eq!(catalog.missing, ["triggers", "functions and procedures"]);
                let schema = schema(&catalog, database);
                assert_eq!(schema.relations.len(), 1);
                assert!(schema.routines.is_empty());
                let mut hidden = ObjectPath::new(ObjectKind::Routine, database, "work");
                hidden.signature = Some("procedure".to_owned());
                assert!(agent.definition(&hidden).await.is_err());
            },
        )
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn five_thousand_tables_are_described_in_time() {
    in_database(async |s, database| {
        run(
            s,
            "create procedure fill() begin declare i int default 0; while i < 5000 do \
             set @sql = concat('create table t', i, ' (id int primary key, a varchar(10), \
             key (a))'); prepare p from @sql; execute p; deallocate prepare p; \
             set i = i + 1; end while; end",
        )
        .await;
        let made = Instant::now();
        run(s, "call fill()").await;
        println!("made in {:?}", made.elapsed());
        let started = Instant::now();
        let catalog = s.catalog().await.unwrap();
        println!("loaded in {:?}", started.elapsed());
        assert_eq!(schema(&catalog, database).relations.len(), 5_000);
        assert!(started.elapsed() < Duration::from_secs(120));
    })
    .await;
}

/// The user's own settings must not change what the driver reads from the server.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_catalog_and_definitions_do_not_depend_on_the_settings_of_the_session() {
    in_database(async |s, database| {
        run(s, "create table t (a int, b int, key k (b))").await;
        let index = ObjectPath {
            schema: database.to_owned(),
            name: "k".to_owned(),
            kind: ObjectKind::Index,
            relation: Some("t".to_owned()),
            signature: None,
        };
        let usual = s.definition(&index).await.unwrap();
        let relations = |catalog: Catalog| {
            let mine = catalog
                .schemas
                .iter()
                .find(|schema| schema.name == database);
            format!("{:?}", mine.unwrap())
        };
        let catalog = relations(s.catalog().await.unwrap());
        run(
            s,
            "set sql_mode = 'ANSI_QUOTES', sql_quote_show_create = 0, sql_select_limit = 1",
        )
        .await;
        assert_eq!(s.definition(&index).await.unwrap(), usual);
        assert_eq!(relations(s.catalog().await.unwrap()), catalog);
        // And they are still as the user has set them.
        let settings = "select concat(@@sql_mode, ' ', @@sql_quote_show_create + 0, ' ', \
                        @@sql_select_limit)";
        assert_eq!(value(s, settings).await, "ANSI_QUOTES 0 1");
    })
    .await;
}
