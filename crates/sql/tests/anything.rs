//! Whatever is in an editor, nothing here may panic or take long.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::LazyLock;

use proptest::prelude::*;
use querent_core::DatabaseKind;
use querent_sql::{Dialect, Index, check, classify, complete, hover, touched};

static SHOP: LazyLock<Index> = LazyLock::new(common::shop);

fn text() -> impl Strategy<Value = String> {
    let words = "select insert update delete merge create table view index from join left \
        natural on using where group by order having limit union with recursive as values set \
        into returning conflict do case when then else end and or not in is null like between \
        exists distinct over partition begin declare loop if function perform lateral cast \
        extract interval array row orders customers order_lines id name note o c t excluded \
        ( ) ( ) [ ] , , . . ; * = + - : :: ? | @ ' \" ` $$ $a$ -- /* */ 1 2.5 'a' \"b\" ä 😀 \n / \\";
    let parts: Vec<&str> = words.split(' ').filter(|word| !word.is_empty()).collect();
    let word = prop::sample::select(parts);
    prop::collection::vec((word, prop::bool::weighted(0.8)), 0..40).prop_map(|words| {
        let with_space = |(word, space): (&str, bool)| match space {
            true => format!("{word} "),
            false => word.to_owned(),
        };
        words.into_iter().map(with_space).collect()
    })
}

fn config() -> ProptestConfig {
    ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn nothing_panics(text in text(), number in 0..4_usize) {
        let (dialect, kind) = [
            (Dialect::Postgres, DatabaseKind::Postgres),
            (Dialect::Oracle, DatabaseKind::Oracle),
            (Dialect::Mysql, DatabaseKind::Mysql),
            (Dialect::Sqlite, DatabaseKind::Sqlite),
        ][number];
        let index = Index::new(SHOP.catalog().clone(), kind).unwrap();
        classify(&text, kind);
        touched(&text, dialect);
        for mark in check(&text, dialect, Some(&index)) {
            prop_assert!(text.get(mark.at.clone()).is_some(), "{mark:?}");
        }
        for (cursor, _) in text.char_indices().chain([(text.len(), ' ')]) {
            let found = complete(&text, cursor, dialect, Some(&index));
            prop_assert!(found.replace.start <= cursor && found.replace.end == cursor);
            let typed = &text[found.replace.clone()];
            for item in &found.items {
                prop_assert!(item.filter.starts_with(typed), "{typed}: {item:?}");
            }
            if let Some(found) = hover(&text, cursor, dialect, &index) {
                prop_assert!(text.get(found.at).is_some());
            }
        }
    }
}

#[test]
fn deep_nesting_is_no_problem() {
    // Just beyond what the parser follows. Much more could use up the stack if this failed.
    let shop = &*SHOP;
    for (open, close) in [
        ("(", ")"),
        ("(select ", ")"),
        ("f(", ")"),
        ("case when ", " end"),
        ("array[", "]"),
    ] {
        let text = format!("select {}1{}", open.repeat(150), close.repeat(150));
        check(&text, Dialect::Postgres, Some(shop));
        complete(&text, 7 + open.len() * 150, Dialect::Postgres, Some(shop));
        classify(&text, DatabaseKind::Postgres);
    }
}
