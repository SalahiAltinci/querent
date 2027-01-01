//! The catalog, definitions, and files that are not what they should be.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::{
    fmt::Write,
    time::{Duration, Instant},
};

use common::{File, connect, run};
use querent_core::{
    DatabaseKind, ErrorKind, Profile, Purpose,
    catalog::{Identity, IndexPart, ObjectKind, ObjectPath, RelationKind},
};

const SHOP: &str = "
    create table customers(
        id integer primary key autoincrement,
        email text not null,
        region text not null default 'eu' check (region in ('eu', 'us')),
        domain text generated always as (substr(email, instr(email, '@') + 1)) virtual,
        unique (email, region)
    );
    create table orders(
        customer integer references customers on delete cascade,
        number integer,
        total numeric(10,2),
        primary key (customer, number)
    ) without rowid;
    create unique index by_email on customers(lower(email), region desc) where region = 'eu';
    create view big as select * from orders where total > 100;
    create view broken as select * from orders;
    create trigger stamp after insert on orders begin select 1; end;
    create virtual table words using fts5(body);
    insert into customers(email) values ('a@example.com');
    analyze;
    create table gone(a);
    create view orphan as select a from gone;
    drop table gone;
";

#[tokio::test]
async fn the_catalog_describes_the_database() {
    let file = File::new(SHOP);
    let mut session = file.agent().await;
    let catalog = session.catalog().await.unwrap();
    assert!(
        catalog.server.starts_with("SQLite 3."),
        "{}",
        catalog.server
    );
    assert_eq!(catalog.default_schemas, ["main"]);
    let relations = &catalog.schemas[0].relations;
    let names: Vec<_> = relations.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        names,
        ["big", "broken", "customers", "orders", "orphan", "words"]
    );
    let find = |name: &str| relations.iter().find(|r| r.name == name).unwrap();
    let customers = find("customers");
    assert_eq!(customers.row_estimate, Some(1));
    assert_eq!(customers.columns[0].identity, Some(Identity::ByDefault));
    assert!(!customers.columns[0].nullable && !customers.columns[1].nullable);
    assert_eq!(customers.columns[2].default.as_deref(), Some("'eu'"));
    assert_eq!(
        customers.columns[3].generated.as_deref(),
        Some("substr(email, instr(email, '@') + 1)")
    );
    assert_eq!(customers.checks[0].expression, "region in ('eu', 'us')");
    assert_eq!(customers.unique_keys[0].columns, ["email", "region"]);
    let index = customers.indexes.iter().find(|i| i.name == "by_email");
    let index = index.unwrap();
    assert!(index.unique);
    assert_eq!(
        index.parts,
        [
            IndexPart::Expression("lower(email)".to_owned()),
            IndexPart::Column("region".to_owned())
        ]
    );
    assert_eq!(index.condition.as_deref(), Some("region = 'eu'"));
    let orders = find("orders");
    assert_eq!(
        orders.primary_key.as_ref().unwrap().columns,
        ["customer", "number"]
    );
    let key = &orders.foreign_keys[0];
    assert_eq!(
        (key.target_relation.as_str(), &key.target_columns[..]),
        ("customers", &["id".to_owned()][..])
    );
    assert_eq!(key.on_delete.as_deref(), Some("CASCADE"));
    assert_eq!(orders.triggers[0].name, "stamp");
    assert!(
        orders.triggers[0]
            .action
            .starts_with("after insert on orders")
    );
    assert_eq!(find("big").kind, RelationKind::View);
    assert_eq!(find("big").columns.len(), 3);
    assert!(find("orphan").comment.as_deref().unwrap().contains("gone"));
    assert_eq!(find("words").columns[0].name, "body");

    let definition = |kind, name| ObjectPath::new(kind, "main", name);
    let sql = session
        .definition(&definition(ObjectKind::Relation, "orders"))
        .await
        .unwrap();
    assert!(
        sql.contains("CREATE TABLE orders") && sql.contains("TRIGGER stamp"),
        "{sql}"
    );
    let sql = session
        .definition(&definition(ObjectKind::Index, "by_email"))
        .await
        .unwrap();
    assert!(sql.starts_with("CREATE UNIQUE INDEX by_email"), "{sql}");
    let error = session
        .definition(&definition(ObjectKind::Relation, "nope"))
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn a_trigger_belongs_to_its_table_in_whatever_capitals() {
    let file = File::new(
        "create table Orders (id integer);
         create trigger t after insert on orders begin select 1; end;",
    );
    let catalog = file.user().await.catalog().await.unwrap();
    let orders = &catalog.schemas[0].relations[0];
    assert_eq!(orders.name, "Orders");
    assert_eq!(orders.triggers.len(), 1);
}

/// A view that takes the name of the table function of a pragma must not answer for it.
#[tokio::test]
async fn a_planted_view_does_not_answer_for_a_pragma() {
    let file = File::new(
        "create table t(a); \
         create view pragma_table_xinfo as select 1; create view pragma_table_list as select 1",
    );
    let mut session = file.user().await;
    let catalog = session.catalog().await.unwrap();
    let t = catalog.schemas[0].relations.iter().find(|r| r.name == "t");
    assert_eq!(t.unwrap().columns[0].name, "a");
}

#[tokio::test]
async fn five_thousand_tables_are_listed_quickly() {
    let mut script = "begin;".to_owned();
    for number in 0..5000 {
        let _ = write!(
            script,
            "create table t{number}(id integer primary key, name text); \
             create index i{number} on t{number}(name);"
        );
    }
    let file = File::new(&(script + "commit"));
    let mut session = file.user().await;
    let start = Instant::now();
    let catalog = session.catalog().await.unwrap();
    let took = start.elapsed();
    assert_eq!(catalog.schemas[0].relations.len(), 5000);
    assert!(took < Duration::from_secs(10), "{took:?}");
    println!("5000 tables in {took:?}");
}

#[tokio::test]
async fn a_path_without_a_database_is_an_error_and_makes_no_file() {
    let file = File::new("create table t(a)");
    let missing = file.folder.path().join("missing.db");
    let mut profile = Profile::new(DatabaseKind::Sqlite);
    profile.database = Some(missing.to_str().unwrap().to_owned());
    for purpose in [Purpose::User, Purpose::Agent] {
        let error = connect(&profile, purpose).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::NoDatabase);
    }
    assert!(!missing.exists());
    profile
        .options
        .insert("create".to_owned(), "true".to_owned());
    // Not for an agent.
    assert!(connect(&profile, Purpose::Agent).await.is_err());
    assert!(!missing.exists());
    let mut session = connect(&profile, Purpose::User).await.unwrap();
    run(&mut *session, "create table t(a)").await;
    assert!(missing.exists());
}

#[tokio::test]
async fn a_file_that_is_no_database_says_so() {
    let file = File::new("create table t(a)");
    let mut profile = file.profile();
    let other = file.folder.path().join("notes.txt");
    // Long enough to be read as a header, as an encrypted database also is.
    std::fs::write(&other, "Not a database. ".repeat(100)).unwrap();
    for path in [other.as_path(), file.folder.path()] {
        profile.database = Some(path.to_str().unwrap().to_owned());
        let error = connect(&profile, Purpose::User).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::NoDatabase, "{error:?}");
    }
    for bad in ["relative.db", ""] {
        profile.database = Some(bad.to_owned());
        let error = connect(&profile, Purpose::User).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::Profile);
    }
    let mut profile = file.profile();
    profile.options.insert("atach".to_owned(), "x".to_owned());
    let error = connect(&profile, Purpose::User).await.err().unwrap();
    assert_eq!(error.kind, ErrorKind::Profile);
}

#[tokio::test]
async fn a_foreign_key_has_the_names_of_what_it_points_to() {
    let file = File::new(
        "create table Customers(ID integer primary key, Code text unique);
         create table o1(
             id integer primary key,
             cust int references customers(id),
             c2 int references CUSTOMERS,
             code text references customers(CODE),
             other int references nowhere(Id)
         );",
    );
    let catalog = file.agent().await.catalog().await.unwrap();
    let relations = &catalog.schemas[0].relations;
    let orders = relations.iter().find(|it| it.name == "o1").unwrap();
    let keys = orders.foreign_keys.iter().map(|key| {
        let target = key.target_columns.join(", ");
        format!("{}: {}.{target}", key.columns[0], key.target_relation)
    });
    assert_eq!(
        keys.collect::<Vec<_>>(),
        [
            "cust: Customers.ID",
            "c2: Customers.ID",
            "code: Customers.Code",
            // SQLite doesn't mind, and nobody knows better names.
            "other: nowhere.Id",
        ]
    );
}
