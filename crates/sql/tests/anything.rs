//! Whatever is in an editor, nothing here may panic or take long.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::LazyLock;

use proptest::prelude::*;
use querent_core::DatabaseKind;
use querent_sql::{
    Dialect, Index, check, classify, complete, fill, holds_password, hover, origin, parameters,
    table_at, touched,
};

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
        holds_password(&text, kind);
        let count = parameters(&text, kind).len();
        for place in fill(&text, kind, &vec![Some("a'b"); count]).places {
            prop_assert!(text.get(place.source.clone()).is_some(), "{place:?}");
        }
        for mark in check(&text, dialect, Some(&index)) {
            prop_assert!(text.get(mark.at.clone()).is_some(), "{mark:?}");
        }
        origin(&[], &text, &index, true, |_| true);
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
            table_at(&text, cursor, dialect, &index);
        }
    }
}

/// Queries that each use the one before.
fn chain(length: usize, outputs: &str, from: impl Fn(usize) -> String) -> String {
    let mut text = "with t0 as (select 1 as a, 2 as b)".to_owned();
    for at in 1..length {
        text += &format!(", t{at} as (select {outputs} from {})", from(at - 1));
    }
    text
}

#[test]
fn queries_that_double_their_columns_stay_small() {
    let once = |before| format!("t{before} x");
    // Up to the limit, everything is known.
    let known = chain(45, "x.*", once) + " select nope from t44";
    assert_eq!(check(&known, Dialect::Postgres, Some(&SHOP)).len(), 1);
    // Beyond it, nothing is marked, because nobody has looked.
    let long = chain(70, "x.*", once) + " select nope from t69";
    assert_eq!(check(&long, Dialect::Postgres, Some(&SHOP)), []);
    // Only little more than the limit: this has to fit into memory also when the limit is gone.
    let twice = |before| format!("t{before} x, t{before} y");
    let double = chain(18, "*", twice) + " select nope from t17";
    let begin = std::time::Instant::now();
    assert_eq!(check(&double, Dialect::Postgres, Some(&SHOP)), []);
    assert!(begin.elapsed().as_secs() < 2, "{:?}", begin.elapsed());
}

/// Uses up the stack or the memory if a limit is missing, so it runs only in a virtual machine:
/// `scripts/vm.sh run 'QUERENT_STRESS=1 cargo test -p querent-sql --test anything'`
#[test]
fn stress_no_nesting_is_too_deep() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    let shop = &*SHOP;
    let mut texts: Vec<String> = Vec::new();
    for (begin, open, close) in [
        ("select ", "(", ")"),
        ("select ", "(select ", ")"),
        ("select ", "f(", ")"),
        ("select ", "case when ", " end"),
        ("select ", "array[", "]"),
        ("select ", "not ", ""),
        ("select ", "- ", ""),
        ("select ", "a.", ""),
        ("select ", "interval ", ""),
        ("select * from ", "(select * from ", ") x"),
        ("select * from ", "(orders join ", " on true)"),
        ("select * from orders ", "join orders ", "on true "),
        ("select * from ", "lateral (select * from ", ") x"),
        ("", "with a as (", ")"),
        ("", "with a as (insert into orders ", ")"),
        ("", "insert into orders with a as (insert into orders ", ")"),
        ("", "with a as (update orders set id = (", "))"),
        ("", "with a as (merge into orders using (", ") x on true)"),
        ("", "explain ", ""),
        ("", "explain (", ")"),
        ("", "explain analyze ", ""),
        ("", "create table a as ", ""),
        ("", "create view a as with b as (", ")"),
        ("", "select 1 union ", ""),
        ("", "select 1 union (", ")"),
        ("", "begin ", "end; "),
        ("", "/*! ", "*/"),
        ("", "/* ", "*/"),
        ("", "<<a>> ", ""),
        ("", "$$ ", ""),
        ("", "do $a$ begin ", " end $a$; "),
        ("create table a (b ", "int references c (", ")"),
        ("select cast(1 as ", "a(", ")"),
        ("select 1 over (", "partition by 1 over (", ")"),
    ] {
        for count in [100, 1_000, 30_000] {
            texts.push(format!(
                "{begin}{}1{}",
                open.repeat(count),
                close.repeat(count)
            ));
            texts.push(format!("{begin}{}", open.repeat(count)));
        }
    }
    texts.push(chain(4_000, "x.*", |before| format!("t{before} x")) + " select nope from t3999");
    texts.push(chain(200, "*", |before| format!("t{before} x, t{before} y")) + " select nope");
    for text in texts {
        for (dialect, kind) in [
            (Dialect::Postgres, DatabaseKind::Postgres),
            (Dialect::Oracle, DatabaseKind::Oracle),
            (Dialect::Mysql, DatabaseKind::Mysql),
            (Dialect::Sqlite, DatabaseKind::Sqlite),
        ] {
            let begin = std::time::Instant::now();
            check(&text, dialect, Some(shop));
            touched(&text, dialect);
            classify(&text, kind);
            let middle = (0..=text.len() / 2)
                .rev()
                .find(|&at| text.is_char_boundary(at));
            for cursor in [middle.unwrap(), text.len()] {
                complete(&text, cursor, dialect, Some(shop));
                hover(&text, cursor, dialect, shop);
            }
            querent_sql::split(&text, Some(dialect));
            let took = begin.elapsed();
            let start: String = text.chars().take(60).collect();
            if took.as_millis() > 300 {
                eprintln!("{dialect:?} {}: {took:?} {start}", text.len());
            }
            assert!(
                took.as_secs() < 20,
                "{dialect:?} {}: {took:?} {start}",
                text.len()
            );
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
