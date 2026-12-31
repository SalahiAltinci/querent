//! Formatting: what it looks like, and that it changes nothing but blanks and line breaks.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use proptest::prelude::*;
use querent_core::DatabaseKind;
use querent_sql::{Dialect, KeywordCase, Style, apply, format, split};

const DATABASES: [DatabaseKind; 4] = [
    DatabaseKind::Postgres,
    DatabaseKind::Oracle,
    DatabaseKind::Mysql,
    DatabaseKind::Sqlite,
];

/// Without any look at tokens: only blanks may differ, and with `keywords` the case of letters.
fn assert_only_blanks(old: &str, new: &str, case: bool) {
    let bare = |text: &str| -> String {
        let bare = text.chars().filter(|char| !char.is_whitespace());
        match case {
            true => bare.collect::<String>().to_ascii_lowercase(),
            false => bare.collect(),
        }
    };
    assert_eq!(bare(old), bare(new), "of\n{old}\nto\n{new}");
}

/// Formats, and checks what has to hold for every text.
fn check(text: &str, dialect: Dialect, style: &Style, known: bool) -> String {
    let done = format(text, dialect, known, None, style);
    for pair in done.edits.windows(2) {
        assert!(pair[0].range.end <= pair[1].range.start, "{pair:?}");
    }
    let new = apply(text, &done.edits);
    let case = style.keywords != KeywordCase::Keep;
    assert_only_blanks(text, &new, case);
    let statements = |text: &str| {
        let pieces = split(text, Some(dialect));
        pieces.iter().filter(|piece| !piece.is_empty()).count()
    };
    assert_eq!(statements(text), statements(&new), "of\n{text}\nto\n{new}");
    let again = apply(&new, &format(&new, dialect, known, None, style).edits);
    assert_eq!(new, again, "not stable, from\n{text}");
    new
}

#[test]
fn the_cases_look_as_somebody_would_write_them() {
    let cases = include_str!("format/cases.txt");
    let mut wrong = String::new();
    let mut count = 0;
    for case in cases.split("\n=== ").skip(1) {
        let (header, rest) = case.split_once('\n').unwrap();
        let (options, name) = header.split_once(" | ").unwrap();
        let (before, after) = rest.split_once("\n---\n").unwrap();
        let mut style = Style::default();
        let mut words = options.split(' ');
        let database = words.next().unwrap();
        let dialect = DATABASES
            .into_iter()
            .find(|kind| kind.to_string() == database)
            .and_then(Dialect::of)
            .unwrap();
        for word in words {
            match word {
                "upper" => style.keywords = KeywordCase::Upper,
                "lower" => style.keywords = KeywordCase::Lower,
                width => style.width = width.strip_prefix("width=").unwrap().parse().unwrap(),
            }
        }
        let new = check(before, dialect, &style, true);
        if new.trim_end() != after.trim_end() {
            writeln!(
                wrong,
                "=== {name}\n{before}\n--- wanted\n{after}\n--- got\n{new}"
            )
            .unwrap();
        }
        count += 1;
    }
    assert!(wrong.is_empty(), "{wrong}");
    assert!(count >= 60, "only {count}");
}

fn styles() -> [Style; 4] {
    let normal = Style::default();
    [
        normal,
        Style {
            width: 30,
            ..normal
        },
        Style {
            width: 60,
            spaces: false,
            keywords: KeywordCase::Upper,
            ..normal
        },
        Style {
            tab_size: 2,
            keywords: KeywordCase::Lower,
            ..normal
        },
    ]
}

/// All valid statements of a database, as one file.
fn file(kind: DatabaseKind) -> (String, Vec<String>) {
    let statements: Vec<String> = common::statements(kind)
        .1
        .into_iter()
        .map(|(_, statement)| statement)
        .collect();
    (statements.join(";\n") + ";\n", statements)
}

#[test]
fn valid_statements_keep_their_tokens_in_every_style() {
    for kind in DATABASES {
        let dialect = Dialect::of(kind).unwrap();
        let (file, statements) = file(kind);
        for style in styles() {
            for statement in &statements {
                check(statement, dialect, &style, true);
                check(statement, dialect, &style, false);
            }
            check(&file, dialect, &style, true);
        }
        // Most of them are understood.
        let left = format(&file, dialect, true, None, &Style::default()).unclear();
        assert!(
            left * 4 < statements.len(),
            "{kind}: {left} of {} stay",
            statements.len()
        );
    }
}

#[test]
fn one_statement_of_a_range_changes_alone() {
    let text = "select  1;\nselect  a\n  from  t;\nselect  3;\n";
    let second = text.find("from").unwrap();
    let done = format(
        text,
        Dialect::Postgres,
        true,
        Some(second..second + 1),
        &Style::default(),
    );
    let new = apply(text, &done.edits);
    assert_eq!(new, "select  1;\nselect a from t;\nselect  3;\n");
    // A range that ends at the start of a line doesn't have that line.
    let done = format(
        text,
        Dialect::Postgres,
        true,
        Some(0..11),
        &Style::default(),
    );
    assert_eq!(
        apply(text, &done.edits),
        "select 1;\nselect  a\n  from  t;\nselect  3;\n"
    );
}

#[test]
fn line_ends_of_windows_stay() {
    let text = "select 1;\r\n\r\n\r\n\r\n\r\nselect a -- b\r\nfrom t;\r\n";
    let new = check(text, Dialect::Postgres, &Style::default(), true);
    assert_eq!(new, "select 1;\r\n\r\n\r\nselect a -- b\r\nfrom t;\r\n");
    for kind in DATABASES {
        let new = check(text, Dialect::of(kind).unwrap(), &Style::default(), true);
        assert!(!new.replace("\r\n", "").contains(['\r', '\n']), "{new:?}");
    }
}

#[test]
fn a_statement_that_means_something_else_to_another_database_stays_without_one() {
    // In MySQL, the backslash keeps the quote in the string.
    let text = "select 'a\\', 'b  ,c' ;  -- '";
    check(text, Dialect::Mysql, &Style::default(), false);
    // `#` begins a comment in MySQL only.
    let text = "select 1 # from t where a\n  and b";
    let new = check(text, Dialect::Postgres, &Style::default(), false);
    assert_eq!(new, text);
}

#[test]
fn parentheses_and_cases_up_to_the_limit_dont_use_up_the_stack() {
    for depth in [10, 39, 40, 41, 120] {
        for (open, close) in [
            ("(select ", ")"),
            ("case when a and b then ", " else 1 end"),
            ("f(a, b and c, ", ")"),
        ] {
            let text = format!(
                "select {}1{} from t where x = 1",
                open.repeat(depth),
                close.repeat(depth)
            );
            check(&text, Dialect::Postgres, &Style::default(), true);
        }
    }
}

/// How long the fastest of a few runs takes.
fn time(text: &str) -> Duration {
    (0..3)
        .map(|_| {
            let begin = Instant::now();
            format(text, Dialect::Postgres, true, None, &Style::default());
            begin.elapsed()
        })
        .min()
        .unwrap()
}

#[test]
fn a_text_that_is_eight_times_as_long_takes_about_eight_times_as_long() {
    for (begin, part, end) in [
        ("", "select a, b from t where x = 1; ", ""),
        ("", "select 1;\n-- c\n", ""),
        ("select a", " + b", ""),
        ("select ", "+-", "1"),
        ("select 1 from t where a = 1", " or b = 2 and c = 3", ""),
        ("select 1 from t", " join u on a = b", ""),
        ("insert into t values (1)", ", (2, 'x')", ""),
        ("select 1", " union select 1", ""),
        ("select case ", "when a then b ", "end"),
        ("select 1,\n", "-- c\n", "2"),
        ("select 1, ", "/**/ ", "2"),
        ("select 1 ", "with ", ""),
    ] {
        let text = |count: usize| format!("{begin}{}{end};", part.repeat(count));
        let short = time(&text(1000));
        let long = time(&text(8000));
        assert!(
            long < short * 30 + Duration::from_millis(100),
            "{part:?}: {short:?} and {long:?}"
        );
    }
}

/// Pieces that change what a text means when they appear in the middle of it.
fn scrap() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        " ",
        "\n",
        "\r\n",
        "\t",
        "(",
        ")",
        "[",
        "]",
        ",",
        ";",
        ".",
        "'",
        "\"",
        "`",
        "--",
        "/*",
        "*/",
        "$$",
        "$a$",
        "\\",
        "#",
        "@",
        ":",
        "::",
        "?",
        "&",
        "+",
        "-",
        "=",
        "<",
        ">",
        "!",
        "|",
        "*",
        "/",
        "%",
        "{",
        "}",
        "select ",
        " from ",
        " where ",
        " and ",
        " or ",
        " join ",
        " on ",
        " case ",
        " end ",
        " when ",
        " then ",
        " between ",
        " union ",
        " with ",
        " as ",
        "values",
        "insert into ",
        "update ",
        " set ",
        "delete ",
        "merge ",
        "create table ",
        "begin ",
        "delimiter ",
        "copy ",
        "q'[",
        "e'",
        "n'",
        "x'",
        "1",
        "a",
        "é",
        "/*+ x */",
        "/*!",
        "-- c\n",
        "\n\n\n\n",
        "over(",
        "exists",
        "not ",
        "in ",
        "explain ",
        "alter table ",
    ])
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 600,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn damaged_statements_keep_their_tokens(
        which in 0..4usize,
        first in any::<prop::sample::Index>(),
        second in any::<prop::sample::Index>(),
        changes in prop::collection::vec(
            (any::<prop::sample::Index>(), 0..6usize, prop::collection::vec(scrap(), 0..4)),
            0..6,
        ),
        style in 0..4usize,
        known in any::<bool>(),
    ) {
        let kind = DATABASES[which];
        let (_, statements) = file(kind);
        let mut text = format!(
            "{};\n{}",
            statements[first.index(statements.len())],
            statements[second.index(statements.len())]
        );
        for (at, length, new) in changes {
            let at = text.floor_char_boundary(at.index(text.len() + 1));
            let end = text.floor_char_boundary((at + length).min(text.len()));
            text.replace_range(at..end.max(at), &new.concat());
        }
        check(&text, Dialect::of(kind).unwrap(), &styles()[style], known);
    }

    #[test]
    fn a_soup_of_scraps_keeps_its_tokens(
        scraps in prop::collection::vec(scrap(), 0..40),
        which in 0..4usize,
        style in 0..4usize,
    ) {
        let text = scraps.concat();
        check(&text, Dialect::of(DATABASES[which]).unwrap(), &styles()[style], true);
    }
}

#[test]
fn a_statement_of_more_than_a_megabyte_is_data_and_stays() {
    let text = format!(
        "insert into t values {}(1);\nselect  1;",
        "(1), ".repeat(220_000)
    );
    let done = format(&text, Dialect::Postgres, true, None, &Style::default());
    assert_eq!(done.unclear(), 1);
    let new = apply(&text, &done.edits);
    assert!(new.ends_with("(1);\nselect 1;"));
    assert!(new.starts_with("insert into t values (1), (1),"));
}

/// Run it with `cargo test --release -p querent-sql --test format five`. A debug build is many
/// times slower.
#[cfg(not(debug_assertions))]
#[test]
fn five_megabytes_of_statements_take_less_than_a_second() {
    let (file, _) = file(DatabaseKind::Postgres);
    let text = file.repeat(5_000_000 / file.len() + 1);
    let took = time(&text);
    println!("{} bytes: {took:?}", text.len());
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn the_data_of_copy_is_not_a_part_of_the_layout() {
    let data = "copy t from stdin;\n1\t'a\n\n\n\n\n2\t;  ;\n\\.\n";
    let text = format!("select  1;\n{data}select  2;\n");
    let new = check(&text, Dialect::Postgres, &Style::default(), true);
    assert_eq!(new, format!("select 1;\n{data}select 2;\n"));
}

#[test]
fn keywords_change_their_case_and_names_never_do() {
    let upper = Style {
        keywords: KeywordCase::Upper,
        width: 200,
        ..Style::default()
    };
    for (dialect, text, wanted) in [
        (
            Dialect::Postgres,
            "select type, first, t.order, data as value from Status where key = 1 and name is null \
             order by first nulls last",
            "SELECT type, first, t.order, data AS value FROM Status WHERE key = 1 AND name IS NULL \
             ORDER BY first NULLS LAST",
        ),
        // In MySQL `Status` and `status` can be two tables, so only reserved words change.
        (
            Dialect::Mysql,
            "select type, first, t.order, data as value from Status where name is null",
            "SELECT type, first, t.order, data AS value FROM Status WHERE name IS NULL",
        ),
    ] {
        let new = check(text, dialect, &upper, true);
        assert_eq!(new, wanted, "{dialect:?}");
    }
}

#[test]
fn a_statement_that_moves_to_its_own_line_is_measured_there() {
    let narrow = Style {
        width: 30,
        ..Style::default()
    };
    for text in [
        ";select aaaa, bbbb, cccc from t",
        "select 1; select aaaa, bbbb from t",
        "copy t to stdout; select aaaa, bbbb from t",
        "\n; select aaaa, bbbb from t",
        "; /* x */ select aaaa, bbbb from t",
    ] {
        check(text, Dialect::Postgres, &narrow, true);
    }
}
