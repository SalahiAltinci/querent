//! Formatting: what it looks like, and that it changes nothing but blanks and line breaks.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use proptest::prelude::*;
use querent_core::DatabaseKind;
use querent_sql::{Dialect, KeywordCase, Style, apply, format, split, verbatim};

const DATABASES: [DatabaseKind; 4] = [
    DatabaseKind::Postgres,
    DatabaseKind::Oracle,
    DatabaseKind::Mysql,
    DatabaseKind::Sqlite,
];

/// Only blanks may differ, and with `keywords` the case of letters. Strings, quoted names and
/// comments stay as they are, byte for byte, as the database of the text reads them, or as all of
/// them do when it isn't known.
fn assert_only_blanks(old: &str, new: &str, case: bool, dialect: Option<Dialect>) {
    // What stands in the data of `copy` isn't read as SQL.
    if !old.to_ascii_lowercase().contains("copy") {
        let readings = [
            Dialect::Postgres,
            Dialect::Oracle,
            Dialect::Mysql,
            Dialect::Sqlite,
        ];
        for ((reading, one), two) in readings.iter().zip(verbatim(old)).zip(verbatim(new)) {
            if one.is_some() && dialect.is_none_or(|dialect| dialect == *reading) {
                assert_eq!(one, two, "of\n{old}\nto\n{new}");
            }
        }
    }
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
    assert_only_blanks(text, &new, case, known.then_some(dialect));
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
    // The line that was broken stays broken.
    assert_eq!(new, "select  1;\nselect a\nfrom t;\nselect  3;\n");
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

/// How long it takes to format `text` so many times, in the fastest of a few goes.
fn time(text: &str, known: bool, times: usize) -> Duration {
    (0..3)
        .map(|_| {
            let begin = Instant::now();
            for _ in 0..times {
                format(text, Dialect::Postgres, known, None, &Style::default());
            }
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
        // Another setting of the server reads these in its own way, which the check follows.
        (
            "",
            "select 1 where a like 'x' escape '\\'; select  'b';\n",
            "",
        ),
        ("", "select  'it\\'s';\n", ""),
        ("", "select  \"a\\\" x, '; y';\n", ""),
    ] {
        let text = |count: usize| format!("{begin}{}{end};", part.repeat(count));
        for known in [true, false] {
            // Both are the same work, so that a busy machine slows both alike. What takes
            // longer the longer the text is, takes eight times as long in the second.
            let short = time(&text(500), known, 8);
            let long = time(&text(4000), known, 1);
            assert!(
                long < short * 4 + Duration::from_millis(100),
                "{part:?}, known {known}: eight times {short:?}, and {long:?}"
            );
        }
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

/// `@.a` is one parameter, `@ .a` is not.
#[test]
fn a_lone_at_sign_keeps_the_blank_before_a_dot() {
    for dialect in [Dialect::Mysql, Dialect::Sqlite] {
        for text in [
            "select   t@ .a from t",
            "select   @ .a",
            "select   @@ .a, 1",
        ] {
            for style in styles() {
                check(text, dialect, &style, true);
                check(text, dialect, &style, false);
            }
        }
    }
}

/// `: :text` has a parameter in it.
#[test]
fn a_cast_without_a_value_stays_in_one_piece() {
    for text in [
        "alter table ::select 'e'",
        "alter table ::text",
        "alter table only ::text add b int",
        "alter table a.::text",
    ] {
        for style in styles() {
            check(text, Dialect::Postgres, &style, true);
            check(text, Dialect::Postgres, &style, false);
        }
    }
}

/// Random tests have found these. A blank more or less would make other tokens of them.
#[test]
fn nonsense_that_a_blank_would_change_stays() {
    for (dialect, text) in [
        (
            Dialect::Postgres,
            "select:coalesce(note, ''),   id from orders",
        ),
        (
            Dialect::Postgres,
            "select a   from t where b:: :c = 1 and d = 2",
        ),
        (Dialect::Mysql, "select---- a\n* from   orders"),
    ] {
        for style in styles() {
            let done = format(text, dialect, true, None, &style);
            assert_eq!(apply(text, &done.edits), text);
            assert_eq!(done.unclear(), 1, "{text}");
            check(text, dialect, &style, false);
        }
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
    let took = time(&text, true, 1);
    println!("{} bytes: {took:?}", text.len());
    println!("without a database: {:?}", time(&text, false, 1));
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

/// Cases in which a look at single statements, cut by one reading, had let strings, comments or
/// data change.
#[test]
fn what_another_reading_sees_as_text_stays() {
    let unknown = [
        "# off: truncate x;  delete   from t;",
        "insert into t values ('it\\'s'), ('x;  y');",
        "select [a;  b], `c;   d` from t;",
        "select q'[it's;   x]' from dual;",
        "create procedure p() is\nbegin\n    delete   from u;\nend;\n/\n",
        "delimiter //\ncreate trigger t before insert on x for each row\nbegin\n    delete   from u;\nend //\ndelimiter ;\n",
        "select 'O\\'Neil' as a, 'a\\\\b\\'cd' as b,'x\\\\y' as c;",
        "select 'C:\\' as a, ';  x' as b;",
    ];
    for text in unknown {
        for dialect in DATABASES.into_iter().filter_map(Dialect::of) {
            assert_eq!(check(text, dialect, &Style::default(), false), text);
        }
    }
    // The same with a server whose settings read them in another way.
    for (dialect, text) in [
        (
            Dialect::Postgres,
            "select 'O\\'Neil' as a, 'a\\\\b\\'cd' as b,'x\\\\y' as c;",
        ),
        (Dialect::Mysql, "select 'C:\\' as a, ';  x' as b;"),
    ] {
        let new = check(text, dialect, &Style::default(), true);
        assert!(!new.contains('\n'), "{new}");
    }
}

#[test]
fn the_data_of_copy_stays_byte_for_byte() {
    let psql = "\\copy t from stdin\nselect 1;  select   a from b;\n\n\n\n\n2\n\\.\n";
    let new = check(
        &format!("{psql}select   3;\n"),
        Dialect::Postgres,
        &Style::default(),
        true,
    );
    assert_eq!(new, format!("{psql}select 3;\n"));
    // Without an end, everything behind it can be data.
    let endless = "copy t from stdin;\n1;  x\n\n\n\n\n\nselect   2;\n";
    for known in [true, false] {
        let new = check(endless, Dialect::Postgres, &Style::default(), known);
        assert_eq!(new, endless);
    }
}

#[test]
fn in_mysql_and_sqlite_the_names_of_columns_stay() {
    for (text, wanted) in [
        (
            "select  \"a+b\" from (select a+b from t);",
            "select \"a+b\" from (select a+b from t);",
        ),
        (
            "create view v as select  a+1, count( * ) n, b+c as d from t;",
            "create view v as select a+1, count(*) n, b + c as d from t;",
        ),
        (
            "with x as (select count(*)   from t) select  a+b from x;",
            "with x as (select count(*) from t) select a + b from x;",
        ),
    ] {
        for dialect in [Dialect::Mysql, Dialect::Sqlite] {
            assert_eq!(check(text, dialect, &Style::default(), true), wanted);
        }
    }
    // PostgreSQL names them otherwise.
    let text = "select a from (select a+b from t) x;";
    let new = check(text, Dialect::Postgres, &Style::default(), true);
    assert_eq!(new, "select a from (select a + b from t) x;");
}

/// Expressions of every shape, with and without blanks where SQLite would show them.
#[rustfmt::skip]
const EXPRESSIONS: [&str; 71] = [
    "a+b", "(a+b)", "((a+b))", "( a +b )", "(a + b)", "-a", "- a", "+a", "~a", "not a", "(not a)",
    "a*2+b", "a||'x'", "a ||c", "max(a+1)", "count( * )", "count(distinct a)", "coalesce(a,b,0)",
    "cast(a as text)", "case when a=1 then 2 end", "case a when 1 then 'x'  else 'y' end",
    "(case when a then b end)", "(select max(a+b) from t)", "(select a+b)", "(select  1)",
    "exists(select 1)", "not exists (select 1 where 0)", "a in(1,2)", "a not in (1,2)",
    "a between 1 and 2", "a is null", "(a) is not null", "(a) isnull", "(a)notnull",
    "a like 'x%'", "(a) collate nocase", "(a)+(b)", "((a)+(b))*2", "sum(a) over (order by b)",
    "row_number() over()", "1", "'x  y'", "null", "true", "x'AB'", "1.5e3", "a<b", "a<=b", "a<>b",
    "a!=-1", "a = -1", "a&b", "a|b", "a<<1", "a%-2", "abs(-a)", "iif(a>1,a,b)", "(a,b)=(1,2)",
    "t.a", "t . b", "ifnull(a,0)+1", "group_concat(a,',')", "max(a,b)", "\"a\"", "[a]+1",
    "a+b+a+b+a+b+a+b+a+b+a+b+a+b", "coalesce(a,b,111111111,222222222,333333333)",
    "case\n when a=1 then 2 end", "a /*c*/+b", "(a+b) collate binary", "json_object('k',a)",
];

/// The kinds of queries where a column of an inner one can be asked for by name: what to run
/// first, the query, and what to run afterwards.
fn queries(expression: &str) -> [(String, String, &'static str); 11] {
    let e = expression;
    let query = |sql: String| (String::new(), sql, "");
    let view = |sql: String| {
        let create = format!("create view v as {sql}");
        (create, "select * from v".to_owned(), "drop view v")
    };
    [
        query(format!("select * from (select {e} from t)")),
        query(format!(
            "select * from (select {e},  b from t) x order by 2"
        )),
        query(format!("with w as (select {e} from t) select * from w")),
        view(format!("select {e} from t")),
        (
            format!("create table n as select {e} from t"),
            "select * from n".to_owned(),
            "drop table n",
        ),
        query(format!(
            "select * from (select {e} from t union all select {e} from t)"
        )),
        query(format!(
            "select * from t join (select {e} from t limit 1) y"
        )),
        query(format!(
            "select * from (select * from (select {e} from t where b>0))"
        )),
        query(format!(
            "with w as (select {e}  from t order by b) select * from w, w x"
        )),
        view(format!("with w as (select {e} from t) select * from w")),
        query(format!(
            "select y.* from (select {e} as z, {e} from t where a>0 or b>0) y"
        )),
    ]
}

type Answer = Result<(Vec<String>, Vec<Vec<rusqlite::types::Value>>), String>;

fn answer(database: &rusqlite::Connection, before: &str, query: &str, after: &str) -> Answer {
    let run = || {
        database.execute_batch(before)?;
        let mut statement = database.prepare(query)?;
        let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
        let mut rows = statement.query([])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let cells: Result<Vec<_>, _> = (0..names.len()).map(|at| row.get(at)).collect();
            found.push(cells?);
        }
        Ok::<_, rusqlite::Error>((names, found))
    };
    let result = run().map_err(|error| error.to_string());
    // It may not be there.
    let _ = database.execute_batch(after);
    result
}

#[test]
fn sqlite_names_its_columns_the_same_after_formatting() {
    let database = rusqlite::Connection::open_in_memory().unwrap();
    database
        .execute_batch(
            "create table t (a integer, b integer, c text); \
             insert into t values (1, 2, 'x'), (3, 4, 'y'), (null, 5, 'z');",
        )
        .unwrap();
    let (mut asked, mut answered, mut changed) = (0, 0, 0);
    let mut wrong = Vec::new();
    for expression in EXPRESSIONS {
        for (before, query, after) in queries(expression) {
            let old = answer(&database, &before, &query, after);
            asked += 1;
            answered += usize::from(old.is_ok());
            for style in styles() {
                let write = |text: &str| check(text, Dialect::Sqlite, &style, true);
                let (new_before, new_query) = (write(&before), write(&query));
                changed += usize::from(new_before != before || new_query != query);
                let new = answer(&database, &new_before, &new_query, after);
                if new != old {
                    let text = if before.is_empty() {
                        &new_query
                    } else {
                        &new_before
                    };
                    wrong.push(format!("{expression}:\n{text}\n{old:?}\n{new:?}"));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ, such as\n{}",
        wrong.len(),
        wrong[0]
    );
    assert!(
        answered * 10 > asked * 9,
        "only {answered} of {asked} queries run"
    );
    assert!(
        changed > asked,
        "formatting has changed only {changed} of them"
    );
}

/// Texts in which only a server with another setting sees a string where the usual one sees
/// statements. The string must not change.
#[test]
fn what_another_server_setting_reads_as_a_string_stays() {
    let long = format!(
        "select array[{}0], 'it\\'s;  select   1;  x' as d; -- don't",
        "1234567, ".repeat(9_000)
    );
    for (dialect, text, string) in [
        // Without backslash escapes.
        (
            Dialect::Mysql,
            "select 'C:\\' as a, ';  select   2;  x' as b; -- don't\nselect 'it\\'s';\nselect   1;",
            "';  select   2;  x'",
        ),
        (
            Dialect::Mysql,
            "insert into q values ('C:\\', ';\nselect   1;\n'); -- don't",
            "';\nselect   1;\n'",
        ),
        // With them, as `standard_conforming_strings = off` has it.
        (
            Dialect::Postgres,
            "select 'it\\'s;  x   y' as d; -- don't\nselect 'C:\\';\nselect   1;",
            "'it\\'s;  x   y'",
        ),
        (
            Dialect::Postgres,
            "values ('it\\'s;\nselect   1;\nselect   2; x\\'')",
            "'it\\'s;\nselect   1;\nselect   2; x\\''",
        ),
        // A statement longer than a quote out of step makes one.
        (Dialect::Postgres, &long, "'it\\'s;  select   1;  x'"),
    ] {
        let new = check(text, dialect, &Style::default(), true);
        assert!(new.contains(string), "{dialect:?}: {new}");
        let done = format(text, dialect, true, None, &Style::default());
        let why: Vec<String> = done.left.iter().map(|left| left.why.to_string()).collect();
        let setting = "a setting may change it";
        assert!(why.iter().any(|why| why == setting), "{dialect:?}: {why:?}");
    }
}

#[test]
fn a_first_line_ending_in_a_hyphen_is_not_made_for_oracle() {
    let style = Style::default();
    let text = "delete\nfrom t -- old rows ---\nwhere id = 1;";
    assert_eq!(check(text, Dialect::Oracle, &style, true), text);
    let done = format(text, Dialect::Oracle, true, None, &style);
    let why: Vec<String> = done.left.iter().map(|left| left.why.to_string()).collect();
    assert_eq!(why, ["first line ends in `-`"]);
    // Behind the `;` is on the same line.
    let behind = "select   1 from dual; -- ---";
    assert_eq!(check(behind, Dialect::Oracle, &style, true), behind);
    // Elsewhere nothing reads it so.
    assert_eq!(
        check(text, Dialect::Postgres, &style, true),
        "delete from t -- old rows ---\nwhere id = 1;"
    );
}

#[test]
fn a_line_of_oracle_that_ends_in_a_hyphen_is_not_broken_between_statements() {
    let style = Style::default();
    // The second and third statement don't change, and stay on the line all the same.
    for text in [
        "create table :: from ;`a;  b`-- ---",
        "select   1 from t;x;y -- -",
    ] {
        assert_eq!(check(text, Dialect::Oracle, &style, true), text);
    }
}

#[test]
fn signs_stick_to_their_value_also_behind_an_operator() {
    let style = Style::default();
    for (dialect, tight, right) in [
        (
            Dialect::Mysql,
            "select a!=-1, a%-1, a||-1, 5 div -3, ~-1;",
            "select a != -1, a % -1, a || -1, 5 div -3, ~-1;",
        ),
        (
            Dialect::Sqlite,
            "select a!=-1, a%-1, a||-1, ~-1;",
            "select a != -1, a % -1, a || -1, ~-1;",
        ),
        (
            Dialect::Oracle,
            "select a!=-1, a||-1, a**-1 from t;",
            "select a != -1, a || -1, a ** -1 from t;",
        ),
        (
            Dialect::Postgres,
            "select a<-1, a=-1, a*-1;",
            "select a < -1, a = -1, a * -1;",
        ),
        // Here `!=-` and `%-` are operators of their own.
        (
            Dialect::Postgres,
            "select a!=-1, a%-1;",
            "select a !=- 1, a %- 1;",
        ),
    ] {
        assert_eq!(check(tight, dialect, &style, true), right, "{dialect:?}");
    }
}

#[test]
fn the_word_after_as_is_a_keyword_where_a_query_follows() {
    let style = Style {
        keywords: KeywordCase::Upper,
        ..Style::default()
    };
    for dialect in [Dialect::Postgres, Dialect::Oracle, Dialect::Sqlite] {
        assert_eq!(
            check(
                "create view v as select a as b from t;",
                dialect,
                &style,
                true
            ),
            "CREATE VIEW v AS SELECT a AS b FROM t;"
        );
        assert_eq!(
            check(
                "create view v as with c as (select 1) select * from c;",
                dialect,
                &style,
                true
            )
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
            "CREATE VIEW v AS WITH c AS (SELECT 1) SELECT * FROM c;"
        );
    }
}

#[test]
fn statements_that_share_a_line_get_one_each() {
    let style = Style::default();
    for (dialect, before, after) in [
        (
            Dialect::Postgres,
            "begin; update t set a=1; commit;",
            "begin;\nupdate t set a = 1;\ncommit;",
        ),
        // One that has no layout moves too.
        (
            Dialect::Postgres,
            "select   1; drop table t;   select   2;",
            "select 1;\ndrop table t;\nselect 2;",
        ),
        // One that stays keeps what stands around it.
        (
            Dialect::Postgres,
            "select   1; selec 2;   select   3;",
            "select 1; selec 2;   select 3;",
        ),
        // Where more than blanks stands between, they stay together.
        (
            Dialect::Postgres,
            "select   1; /* c */ select   2;",
            "select 1; /* c */ select 2;",
        ),
    ] {
        assert_eq!(check(before, dialect, &style, true), after);
    }
    // In front of a `copy`, a new line moves nothing into its data.
    let narrow = styles()[1];
    let new = check(
        ",; select insert into a+b# a;  ;copy t from stdin;\n",
        Dialect::Postgres,
        &narrow,
        true,
    );
    assert!(new.starts_with(",;\nselect"), "{new:?}");
    // The data begins on the next line, and everything up to it belongs to the first.
    let copy = "copy t from stdin; select   2;\n1\n\\.\n";
    let done = format(copy, Dialect::Postgres, true, None, &style);
    assert!(
        apply(copy, &done.edits).starts_with("copy t from stdin; select"),
        "{:?}",
        done.edits
    );
}

/// Without backslash escapes the server's second statement begins inside a string of ours.
#[test]
fn a_statement_that_mysql_begins_in_the_middle_of_another_is_compared() {
    let new = check(
        "select 'C:\\' as a, ';\nselect 2, ' as b; select '  from   t   where   x =  ' as d; -- ';",
        Dialect::Mysql,
        &Style::default(),
        true,
    );
    assert!(new.contains("'  from   t   where   x =  '"), "{new}");
}

#[test]
fn a_statement_that_postgres_begins_in_the_middle_of_another_is_compared() {
    let new = check(
        "select 'it\\'s;\nselect 2, ' as b; select '  from   t   where   x =  ' as d; -- ';",
        Dialect::Postgres,
        &Style::default(),
        true,
    );
    assert!(new.contains("'  from   t   where   x =  '"), "{new}");
}

#[test]
fn a_comment_that_runs_past_the_semicolon_keeps_its_line_break() {
    for (dialect, text, line) in [
        // MariaDB as it is: `$$` is a name, so a comment begins behind `b`.
        (
            Dialect::Mysql,
            "select 1 as $$, '$$' as b -- don't; select 1\n, 2;",
            "-- don't; select 1\n",
        ),
        (
            Dialect::Mysql,
            "call $$('$$') -- don't; delete from t\n;",
            "-- don't; delete from t\n",
        ),
        // Without backslash escapes.
        (
            Dialect::Mysql,
            "select 'C:\\' as a -- don't; select 1\n, 2;",
            "-- don't; select 1\n",
        ),
        (
            Dialect::Mysql,
            "select 'C:\\' as a # don't; select 1\n, 2;",
            "# don't; select 1\n",
        ),
        // With them.
        (
            Dialect::Postgres,
            "select 'it\\'s' as a -- don't; select 1\n, 2;",
            "-- don't; select 1\n",
        ),
    ] {
        let new = check(text, dialect, &Style::default(), true);
        assert!(new.contains(line), "{dialect:?}: {new:?}");
        // Nor does a line break come behind the `;` inside of the comment.
        assert_eq!(
            new.matches('\n').count(),
            text.matches('\n').count(),
            "{new:?}"
        );
    }
}

#[test]
fn ordinary_mysql_with_escaped_quotes_apostrophes_and_semicolons_is_formatted() {
    for text in [
        "update  notes set body = 'it\\'s here' where id = 1; -- don't forget\n",
        "-- don't forget this one\ninsert into  notes (body) values ('it\\'s');\n",
        "insert into  notes (body) values ('a; b'), ('it\\'s; fine');\n",
        "select  * from notes where body = 'they\\'re;  done';\n-- isn't it\nselect  1;\n",
        "update  notes set a = 'x\\'y' where b = ';'; # can't be\ndelete from  notes where a = '\\';';\n",
        "-- the user's rows\nselect  'x;y', 'z\\'s' from t;\nselect  'a\\'; b' from t; -- it's so\n",
        // With `NO_BACKSLASH_ESCAPES` these are cut elsewhere, into what no server runs.
        "update  notes set b = 'x', t = 'a\\'s' where id = 1;\nselect  id from notes where b = 'y' and id > 7;\n-- don't forget this one\n",
        "select  id from notes where b = 'a\\'s' and id > 2;\nselect  id from notes where b = 'c' and id > 9;\nselect  id from notes where b = 'd ; e' and id > 7;\n",
        "update  notes set b = 'x', t = 'a\\'s' where id = 2;\nupdate  notes set b = 'o\\'s', t = 'o\\'s d ; r' where id = 1;\nupdate  notes set b = 'g ; n', t = 'r\\'s' where id = 4;\n-- don't forget this one\n",
        "select  id from notes where b = 's\\'s' and id > 6;\nupdate  notes set b = 'a\\'s', t = 'o\\'s ; g' where id = 1;\nselect  id from notes where b = 'n d' and id > 9;\nselect  id from notes where b = 'b ; s' and id > 1;\n",
    ] {
        let done = format(text, Dialect::Mysql, true, None, &Style::default());
        assert!(done.left.is_empty(), "{text:?}: {:?}", done.left);
        assert!(!done.edits.is_empty(), "{text:?}");
    }
}

/// Neovim says on one line why something stayed. In 80 columns that line has room for 41
/// characters, see `lua/querent/format.lua`.
#[test]
fn every_fixed_reason_fits_on_the_line_of_neovim() {
    let long = format!("select '{}';", "x".repeat(1 << 20));
    let mut seen = Vec::new();
    for (dialect, known, text) in [
        (
            Dialect::Mysql,
            true,
            "select 'C:\\' as a, ';  select   2;  x' as b; -- don't",
        ),
        (
            Dialect::Oracle,
            true,
            "delete\nfrom t -- old rows ---\nwhere id = 1;",
        ),
        (Dialect::Postgres, false, "select E'a\\'b';\nselect   1;"),
        (Dialect::Postgres, true, &long),
        (Dialect::Postgres, true, "select {x} from t;"),
        (Dialect::Postgres, true, "\\d orders"),
        (
            Dialect::Postgres,
            true,
            "create rule r as on delete to t do (delete from a; delete from b);",
        ),
        (Dialect::Oracle, true, "select &x from dual;"),
        (
            Dialect::Oracle,
            true,
            "select * from t match_recognize (whatever);",
        ),
        (
            Dialect::Mysql,
            true,
            "delimiter $$\nselect   1$$\ndelimiter ;\n",
        ),
        (Dialect::Mysql, true, "use shop;"),
        (Dialect::Mysql, true, "select 1 \\';"),
        (Dialect::Mysql, true, "use it's"),
    ] {
        let done = format(text, dialect, known, None, &Style::default());
        seen.extend(done.left.iter().map(|left| left.why.to_string()));
    }
    for why in &seen {
        let line = format!("line 1234 kept: {why}");
        assert!(line.chars().count() <= 41, "{line}");
    }
    seen.sort();
    seen.dedup();
    assert_eq!(
        seen,
        [
            "a `\\` outside of quotes",
            "a setting may change it",
            "an open quote at `use`",
            "first line ends in `-`",
            "its meaning might change",
            "longer than 1 MB",
            "no layout for `&`",
            "no layout for `\\` command",
            "no layout for `delimiter`",
            "no layout for a command",
            "no layout for code blocks",
            "no layout for patterns",
            "no layout for templates",
            "no layout for this",
        ]
    );
}

/// `mysql` and `sqlite3` end these lines at their end, so an apostrophe there opens nothing.
#[test]
fn a_line_command_keeps_its_apostrophe_to_itself() {
    use Dialect::{Mysql, Oracle, Sqlite};
    let comment = "select 1 as a; -- don't;  delete from t;";
    let old_comment = "select 1 as a; -- it's old;  select   2;  delete from t;";
    let string = "select 'a;  select   1;  b' as c; -- it's";
    // `None` is a database that nobody knows.
    for (dialect, command) in [
        (Some(Mysql), "prompt it's>"),
        (Some(Mysql), "system echo Don't"),
        (Some(Mysql), "source it's.sql"),
        (Some(Mysql), "tee it's.log"),
        (Some(Mysql), "warnings it's"),
        (Some(Mysql), "query_attributes a it's"),
        (Some(Mysql), "ssl_session_data_print it's.pem"),
        (Some(Mysql), "? it's"),
        (Some(Mysql), r"\! echo it's"),
        (Some(Mysql), r"\. it's.sql"),
        (Some(Mysql), r"\T it's.log"),
        (Some(Mysql), r"\C it's"),
        (Some(Mysql), r"\R it's>"),
        (Some(Sqlite), ".print Don't worry"),
        (Some(Sqlite), ".read it's.sql"),
        (Some(Oracle), "! echo it's"),
        (None, "system echo Don't"),
        (None, "source it's.sql"),
        (None, ".print Don't worry"),
        (None, "prompt it's>"),
        (None, r"\! echo it's"),
    ] {
        let reading = dialect.unwrap_or(Dialect::Postgres);
        for behind in [comment, old_comment, string] {
            // In front of the statements, and as a last line without a line break.
            for text in [
                format!("{command}\n{behind}\nselect count(*) from t;\n"),
                format!("{behind}\n{command}"),
            ] {
                for text in [text.replace('\n', "\r\n"), text] {
                    let done = format(&text, reading, dialect.is_some(), None, &Style::default());
                    let new = apply(&text, &done.edits);
                    assert!(new.contains(command), "{dialect:?}: {new:?}");
                    assert!(new.contains(behind), "{dialect:?}: {new:?}");
                    let why: Vec<String> =
                        done.left.iter().map(|left| left.why.to_string()).collect();
                    let command = match command.starts_with('\\') {
                        true => "no layout for `\\` command",
                        false => "no layout for a command",
                    };
                    assert!(why.iter().any(|why| why == command), "{text:?}: {why:?}");
                }
            }
        }
    }
}

#[test]
fn from_a_backslash_outside_of_quotes_on_mysql_statements_stay() {
    let string = "select 'a;  select   1;  b' as c;";
    for (backslash, why) in [
        (
            format!("select 1 \\'; {string}"),
            "a `\\` outside of quotes",
        ),
        (
            format!("select 1; \\' {string}"),
            "a `\\` outside of quotes",
        ),
        (
            format!("use it's\n{string} -- it's"),
            "an open quote at `use`",
        ),
    ] {
        let text = format!("select   1;\n{backslash}\nselect   2;\n");
        for text in [text.replace('\n', "\r\n"), text] {
            let new = check(&text, Dialect::Mysql, &Style::default(), true);
            assert_eq!(new, text.replacen("select   1", "select 1", 1));
            let done = format(&text, Dialect::Mysql, true, None, &Style::default());
            let reasons: Vec<String> = done.left.iter().map(|left| left.why.to_string()).collect();
            assert!(reasons.iter().all(|it| it == why), "{reasons:?}");
            assert!(!reasons.is_empty());
        }
    }
    // Without a database, `use` counts all the same.
    let text = format!("use it's\n{string} -- it's\nselect   2;\n");
    assert_eq!(
        check(&text, Dialect::Postgres, &Style::default(), false),
        text
    );
    // What is no `\` of that kind, and a `use` that shares its line.
    let text = "select   '\\\\'; use a; select   2\\G\nuse `b`\nselect   \\N;";
    let new = check(text, Dialect::Mysql, &Style::default(), true);
    assert!(new.contains("select 2\\G"), "{new:?}");
}

#[test]
fn a_statement_ended_by_a_command_of_mysql_is_compared() {
    let new = check(
        "select 'C:\\' as a, ';  select   1;  x' as b\\G -- don't",
        Dialect::Mysql,
        &Style::default(),
        true,
    );
    assert!(new.contains("';  select   1;  x'"), "{new}");
}

#[test]
fn a_statement_ended_by_a_command_of_psql_is_compared() {
    let new = check(
        "select 'it\\'s;  select   1;  x' as b \\g\n-- don't",
        Dialect::Postgres,
        &Style::default(),
        true,
    );
    assert!(new.contains("'it\\'s;  select   1;  x'"), "{new}");
}

#[test]
fn two_dollars_are_a_name_in_mariadb_and_open_nothing() {
    let new = check(
        "select 1 as $$, ' $$;  select   1;  x' as b; -- don't",
        Dialect::Mysql,
        &Style::default(),
        true,
    );
    assert!(new.contains("' $$;  select   1;  x'"), "{new}");
}

/// SQL*Plus joins the two lines, so that `- 2` is one number there and `-2` another.
#[test]
fn an_oracle_statement_whose_first_line_ends_in_a_hyphen_stays() {
    let text = "select 7, -\n 2 from dual";
    assert_eq!(check(text, Dialect::Oracle, &Style::default(), true), text);
}

#[test]
fn mysql_strings_with_escaped_quotes_are_formatted() {
    let text =
        "select  * from t where a='it\\'s' and b='that\\'s';\nvalues ('O\\'Neil','O\\'Hara');";
    let new = check(text, Dialect::Mysql, &Style::default(), true);
    assert_eq!(
        new,
        "select * from t where a = 'it\\'s' and b = 'that\\'s';\nvalues ('O\\'Neil', 'O\\'Hara');"
    );
}

#[test]
fn what_stays_is_said_with_its_reason() {
    let text = "select  1;\ngrant select on t to u;\nselect (1;\n";
    let done = format(text, Dialect::Postgres, true, None, &Style::default());
    let why: Vec<String> = done.left.iter().map(|left| left.why.to_string()).collect();
    assert_eq!(
        why,
        ["no layout for `grant`", "There is no `)` for this `(`"]
    );
    assert_eq!(done.unclear(), 1);
}

#[test]
fn templates_and_patterns_and_substitutions_stay() {
    for text in [
        "select * from t where x is %s and y = %(name)s and z like %d",
        "select  '&x' from t where a = &b",
        "select  * from t match_recognize (order by a pattern (x y) define x as a > 1)",
    ] {
        let dialect = if text.contains('%') {
            Dialect::Postgres
        } else {
            Dialect::Oracle
        };
        let new = check(text, dialect, &Style::default(), true);
        assert_eq!(new, text);
    }
}

#[test]
fn no_line_of_oracle_begins_with_a_slash() {
    let text = format!(
        "select {} from dual",
        ["a_long_column_name"; 12].join(" / ")
    );
    let new = check(&text, Dialect::Oracle, &Style::default(), true);
    for line in new.lines() {
        assert!(!line.trim_start().starts_with('/'), "{new}");
    }
}

#[test]
fn a_file_with_windows_line_ends_keeps_them_as_they_are() {
    let text = "select 1; -- a\r\n\r\nselect 2; -- b\r\n-- c\r\nselect 3;\r\n-- d\r\n";
    for kind in DATABASES {
        let dialect = Dialect::of(kind).unwrap();
        for known in [true, false] {
            assert_eq!(check(text, dialect, &Style::default(), known), text);
        }
        // More of them than a line needs become one.
        let new = check(
            "select 1; -- a\r\r\r\nselect 2;\r\n",
            dialect,
            &Style::default(),
            true,
        );
        assert_eq!(new, "select 1; -- a\r\nselect 2;\r\n", "{dialect:?}");
    }
}

#[test]
fn what_one_database_reads_as_one_text_stays_without_a_database() {
    // One string of PostgreSQL over two lines that Oracle reads as two statements.
    let text = "\\$a$select 1 from dual;\ndelete from o?$a$";
    assert_eq!(check(text, Dialect::Oracle, &Style::default(), false), text);
}

#[test]
fn a_break_that_the_layout_does_not_write_opens_nothing() {
    for text in [
        "explain values\n\n@#",
        "explain values\n(1)",
        "select * from (values\n(1)) v",
        "explain values (1),\n(2)",
    ] {
        // `check` formats twice and compares.
        check(text, Dialect::Postgres, &Style::default(), true);
    }
}

#[test]
fn keywords_that_are_phrases_change_their_case_together() {
    let upper = Style {
        keywords: KeywordCase::Upper,
        width: 300,
        ..Style::default()
    };
    for (dialect, text, wanted) in [
        (
            Dialect::Postgres,
            "insert into t values (1) on conflict do nothing",
            "INSERT INTO t VALUES (1) ON CONFLICT DO NOTHING",
        ),
        (
            Dialect::Mysql,
            "insert into t values (1) on duplicate key update a = 1",
            "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE a = 1",
        ),
        (
            Dialect::Postgres,
            "select at at time zone 'utc' from t group by grouping sets ((a))",
            "SELECT at AT TIME ZONE 'utc' FROM t GROUP BY GROUPING SETS ((a))",
        ),
        (
            Dialect::Postgres,
            "create table t (id int generated always as identity, b int references u initially deferred)",
            "CREATE TABLE t (\n    id int GENERATED ALWAYS AS IDENTITY,\n    b int REFERENCES u INITIALLY DEFERRED\n)",
        ),
        (
            Dialect::Mysql,
            "select a from t limit 5 offset 10",
            "SELECT a FROM t LIMIT 5 OFFSET 10",
        ),
        (Dialect::Postgres, "begin", "BEGIN"),
        (
            Dialect::Mysql,
            "drop table if exists a, b",
            "DROP TABLE IF EXISTS a, b",
        ),
    ] {
        assert_eq!(check(text, dialect, &upper, true), wanted);
    }
}
