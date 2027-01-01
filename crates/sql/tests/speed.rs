//! How long typing takes in a large file with a large database. The limits hold for a release
//! build: `cargo test --release -p querent-sql --test speed -- --nocapture`.
#![allow(clippy::unwrap_used)]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use querent_core::{
    DatabaseKind,
    catalog::{Catalog, ForeignKey, Relation, RelationColumn, Schema},
};
use querent_sql::{Dialect, Document, Index, check, complete, hover, split};

/// 5,000 tables with 20 columns each.
fn catalog() -> Catalog {
    let relations = (0..5000).map(|table| Relation {
        name: format!("table_{table}"),
        columns: (0..20)
            .map(|column| RelationColumn {
                name: format!("column_{table}_{column}"),
                type_name: "integer".to_owned(),
                ..RelationColumn::default()
            })
            .collect(),
        foreign_keys: vec![ForeignKey {
            columns: vec![format!("column_{table}_1")],
            target_schema: "public".to_owned(),
            target_relation: format!("table_{}", table / 2),
            target_columns: vec![format!("column_{}_0", table / 2)],
            ..ForeignKey::default()
        }],
        ..Relation::default()
    });
    Catalog {
        default_schemas: vec!["public".to_owned()],
        schemas: vec![Schema {
            name: "public".to_owned(),
            relations: relations.collect(),
            ..Schema::default()
        }],
        ..Catalog::default()
    }
}

/// The slowest of several runs.
#[track_caller]
fn measure(what: &str, limit: Duration, mut work: impl FnMut()) {
    let slowest = (0..20)
        .map(|_| {
            let begin = Instant::now();
            work();
            begin.elapsed()
        })
        .max()
        .unwrap();
    println!("{what}: {slowest:?}");
    // A debug build is many times slower.
    let limit = limit * if cfg!(debug_assertions) { 50 } else { 1 };
    assert!(slowest < limit, "{what} took {slowest:?}");
}

/// Texts in which looking ahead from each statement or token to the end takes minutes.
#[test]
fn splitting_a_text_takes_as_long_as_it_is() {
    for (what, dialect, part) in [
        ("slashes on one line", Dialect::Oracle, "1 / "),
        (
            "copies without an end",
            Dialect::Postgres,
            "copy t from stdin;\n",
        ),
        ("settings on one line", Dialect::Oracle, "set role a; "),
        ("settings of the client", Dialect::Oracle, "set a b "),
        ("dollars", Dialect::Mysql, "$$ $a "),
        ("dollar quotes", Dialect::Postgres, "$a$ $b "),
        ("lines of the client", Dialect::Mysql, "select 1\\G "),
    ] {
        let text = part.repeat(400_000 / part.len());
        let begin = Instant::now();
        split(&text, Some(dialect));
        let took = begin.elapsed();
        println!("{what}: {took:?}");
        assert!(took < Duration::from_secs(20), "{what} took {took:?}");
    }
}

#[test]
fn typing_stays_fast() {
    let begin = Instant::now();
    let index = Index::new(Arc::new(catalog()), DatabaseKind::Postgres).unwrap();
    println!("index: {:?}", begin.elapsed());

    // 1,000 statements in 5,000 lines.
    let statements: Vec<String> = (0..1000)
        .map(|n| {
            format!(
                "select a.column_{n}_0, b.column_{m}_1\nfrom table_{n} a\n\
                 join table_{m} b on a.column_{n}_1 = b.column_{m}_0\nwhere a.column_{n}_2 = 'x';\n\n",
                m = n / 2
            )
        })
        .collect();
    let text = statements.concat();
    assert_eq!(text.lines().count(), 5000);
    let begin = Instant::now();
    let mut document = Document::new(text.clone(), Some(Dialect::Postgres));
    println!("open the file: {:?}", begin.elapsed());

    let limit = Duration::from_millis(20);
    let middle = text.find("select a.column_500_0").unwrap();
    for (what, new, cursor) in [
        ("complete a column", "select a. from table_500 a;", 9),
        ("complete a table", "select * from ;", 14),
        ("complete a table by one letter", "select * from t;", 15),
        ("complete a join", "select * from table_1 a join  b;", 29),
        ("complete a function", "select co from table_500 a;", 9),
    ] {
        let mut document = Document::new(text.clone(), Some(Dialect::Postgres));
        document.replace(middle..middle, new);
        measure(what, limit, || {
            // As the engine does it, with the letter that was typed before.
            document.replace(middle..middle + 1, "s");
            let piece = document.piece_around(middle + cursor).unwrap().clone();
            let statement = document.text()[piece.start..piece.end].to_owned();
            let at = middle + cursor - piece.start;
            let found = complete(&statement, at, Dialect::Postgres, Some(&index));
            assert!(!found.items.is_empty());
        });
    }

    let mut ids: Vec<u64> = document.pieces().iter().map(|piece| piece.id).collect();
    measure("type a letter", limit / 10, || {
        document.replace(middle + 7..middle + 7, "x");
        let new: Vec<u64> = document.pieces().iter().map(|piece| piece.id).collect();
        let changed = new.iter().zip(&ids).filter(|(new, old)| new != old).count();
        assert!(changed <= 1, "{changed} statements were read again");
        ids = new;
    });

    measure("check a statement", limit / 10, || {
        assert_eq!(check(&statements[500], Dialect::Postgres, Some(&index)), []);
    });
    measure("check the whole file", limit * 10, || {
        for statement in &statements {
            check(statement, Dialect::Postgres, Some(&index));
        }
    });
    measure("explain a name", limit / 10, || {
        hover(&statements[500], 10, Dialect::Postgres, &index).unwrap();
    });
}
