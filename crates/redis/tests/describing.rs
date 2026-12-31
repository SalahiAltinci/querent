//! The catalog, which is a sample of the keys.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use common::{DATABASE, agent, run, user, value, with_keys};
use querent_core::catalog::{ObjectKind, ObjectPath};

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_catalog_shows_databases_and_groups_of_keys() {
    with_keys(async |session, p| {
        for number in 0..5 {
            run(session, &format!("set {p}:{number} x")).await;
        }
        let catalog = session.catalog().await.unwrap();
        assert!(catalog.server.starts_with("Redis "), "{}", catalog.server);
        let name = format!("db{DATABASE}");
        assert_eq!(catalog.default_schemas, std::slice::from_ref(&name));
        let schema = &catalog.schemas[0];
        assert_eq!(schema.name, name);
        assert!(schema.comment.as_deref().unwrap().contains("sample"));
        let group = format!("{p}:*");
        let found = schema.relations.iter().find(|r| r.name == group);
        let found = found.unwrap();
        assert!(found.comment.as_deref().unwrap().contains("string"));
        assert!(found.row_estimate.unwrap() >= 5);
        // The session is where it was.
        assert_eq!(value(session, &format!("get {p}:1")).await, "x");

        let path = ObjectPath::new(ObjectKind::Relation, &name, &group);
        let definition = session.definition(&path).await.unwrap();
        let command = format!("SCAN 0 MATCH {p}:* COUNT 100");
        assert!(definition.contains(&command), "{definition}");
        run(session, &definition).await;

        let mut agent = agent().await;
        let catalog = agent.catalog().await.unwrap();
        for schema in &catalog.schemas[1..] {
            assert!(schema.relations.is_empty(), "{}", schema.name);
        }
    })
    .await;
    drop(user().await);
}
