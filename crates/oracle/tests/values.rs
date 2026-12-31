//! Every type of data as text. The texts were compared with those of `sqlplus`, which only writes
//! numbers without the zero before the point, and dates in the format of the session.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use common::{Ran, admin, in_schema, run, run_with, value};
use querent_core::{Cell, Limits};

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn values_are_written_as_sqlplus_writes_them() {
    let mut session = admin().await;
    for (sql, text, type_name) in [
        (
            "12345678901234567890123456789012345678",
            "12345678901234567890123456789012345678",
            "NUMBER",
        ),
        ("-0.00001234", "-0.00001234", "NUMBER"),
        (
            "1e40",
            "10000000000000000000000000000000000000000",
            "NUMBER",
        ),
        ("cast(1/3 as float(20))", "0.3333333", "FLOAT(20)"),
        ("cast(12.5 as number(5,2))", "12.5", "NUMBER(5,2)"),
        ("cast(1200 as number(3,-2))", "1200", "NUMBER(3,-2)"),
        ("1.5f", "1.5", "BINARY_FLOAT"),
        ("-1e300d", "-1e300", "BINARY_DOUBLE"),
        ("binary_double_nan", "Nan", "BINARY_DOUBLE"),
        ("-binary_float_infinity", "-Inf", "BINARY_FLOAT"),
        ("cast('a' as char(3))", "a  ", "CHAR(3)"),
        ("cast(n'ä€😀' as nvarchar2(5))", "ä€😀", "NVARCHAR2(5)"),
        ("'ä€😀'", "ä€😀", "CHAR(3)"),
        ("''", "∅", "CHAR"),
        ("date '2024-02-29'", "2024-02-29 00:00:00", "DATE"),
        ("date '-0044-03-15'", "-0044-03-15 00:00:00", "DATE"),
        (
            "timestamp '2024-01-31 23:59:59.123456789'",
            "2024-01-31 23:59:59.123456789",
            "TIMESTAMP(9)",
        ),
        (
            "cast(timestamp '2024-01-31 23:59:59.5' as timestamp(0))",
            "2024-02-01 00:00:00",
            "TIMESTAMP(0)",
        ),
        (
            "cast(timestamp '2024-01-31 23:59:59.5' as timestamp(2))",
            "2024-01-31 23:59:59.50",
            "TIMESTAMP(2)",
        ),
        (
            "timestamp '2024-01-31 23:59:59 -03:30'",
            "2024-01-31 23:59:59.000000000 -03:30",
            "TIMESTAMP(9) WITH TIME ZONE",
        ),
        (
            "cast(timestamp '2024-07-01 12:00:00 Europe/Berlin' as timestamp(0) with time zone)",
            "2024-07-01 12:00:00 +02:00 EUROPE/BERLIN",
            "TIMESTAMP(0) WITH TIME ZONE",
        ),
        (
            "cast(timestamp '2024-12-31 23:30:00 America/New_York' as timestamp(0) with time zone)",
            "2024-12-31 23:30:00 -05:00 AMERICA/NEW_YORK",
            "TIMESTAMP(0) WITH TIME ZONE",
        ),
        (
            "interval '123-4' year(3) to month",
            "+123-04",
            "INTERVAL YEAR TO MONTH",
        ),
        ("interval '-5' month", "-00-05", "INTERVAL YEAR TO MONTH"),
        (
            "interval '1 2:3:4.123456789' day to second(9)",
            "+01 02:03:04.123456789",
            "INTERVAL DAY TO SECOND",
        ),
        (
            "interval '-0 0:0:0.5' day to second",
            "-00 00:00:00.500000",
            "INTERVAL DAY TO SECOND",
        ),
        ("hextoraw('00ffAB')", "00FFAB", "RAW(3)"),
        ("to_clob('clöb')", "clöb", "CLOB"),
        ("to_nclob('nclöb')", "nclöb", "NCLOB"),
        ("to_blob(hextoraw('00FF'))", "00FF", "BLOB"),
        (
            "bfilename('X', 'a.txt')",
            "bfilename('X', 'a.txt')",
            "BFILE",
        ),
        (
            r#"json('{"a": [1, 2.50, "ä"], "b": null}')"#,
            r#"{"a":[1,2.5,"ä"],"b":null}"#,
            "JSON",
        ),
        (
            "to_vector('[1.5, -2]', 2, float32)",
            "[1.5E+000,-2.0E+000]",
            "VECTOR",
        ),
        ("to_vector('[1,2,3]', 3, int8)", "[1,2,3]", "VECTOR"),
        ("true", "TRUE", "BOOLEAN"),
        ("1 = 2", "FALSE", "BOOLEAN"),
        (
            r#"xmltype('<a b="1"><c/>ä</a>')"#,
            r#"<a b="1"><c/>ä</a>"#,
            "XMLTYPE",
        ),
        (
            "sys.odcivarchar2list('a', null, 'it''s')",
            "ODCIVARCHAR2LIST('a', NULL, 'it''s')",
            "ODCIVARCHAR2LIST",
        ),
        ("sys.odcinumberlist()", "ODCINUMBERLIST()", "ODCINUMBERLIST"),
        (
            "sys.odcidatelist(date '2024-01-02')",
            "ODCIDATELIST(2024-01-02 00:00:00)",
            "ODCIDATELIST",
        ),
        (
            "cursor(select 1 a, 'x' b from dual union all select 2, null from dual)",
            "{<A=1,B=x>,<A=2,B=NULL>}",
            "CURSOR",
        ),
        ("cursor(select 1 a from dual where 1 = 0)", "{}", "CURSOR"),
        ("sys.anydata.convertnumber(5)", "(ANYDATA)", "ANYDATA"),
    ] {
        let (_, ran) = run(&mut *session, &format!("select {sql} from dual")).await;
        assert_eq!(ran.texts(), [[text]], "{sql}");
        assert_eq!(ran.columns.unwrap()[0].type_name, type_name, "{sql}");
    }
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn no_setting_of_the_session_changes_how_values_look() {
    let mut session = admin().await;
    let sql = "select date '2024-02-29', 1.5, timestamp '2024-02-29 01:02:03', \
               cast(timestamp '2024-07-01 12:00:00 +00:00' as timestamp(0) with local time zone) \
               from dual";
    for (zone, local) in [
        ("+00:00", "2024-07-01 12:00:00 +00:00"),
        ("-03:30", "2024-07-01 08:30:00 -03:30"),
        // Has another offset in winter.
        ("Europe/Berlin", "2024-07-01 14:00:00 +02:00"),
    ] {
        for setting in [
            "nls_date_format = 'DD.MM'",
            "nls_timestamp_format = 'HH24'",
            "nls_numeric_characters = ',.'",
            "nls_territory = 'GERMANY'",
            &format!("time_zone = '{zone}'"),
        ] {
            run(&mut *session, &format!("alter session set {setting}")).await;
        }
        let (_, ran) = run(&mut *session, sql).await;
        let row = [
            "2024-02-29 00:00:00",
            "1.5",
            "2024-02-29 01:02:03.000000000",
            local,
        ];
        assert_eq!(ran.texts(), [row], "{zone}");
    }
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn stored_objects_of_every_shape_are_readable() {
    in_schema(async |session, name| {
        for sql in [
            "create type inner_t as object (a number, b varchar2(10), c date)",
            "create type numbers as varray(5) of number",
            "create type inners as table of inner_t",
            "create type outer_t as object (i inner_t, n numbers, l inners, c clob, f binary_float, r raw(2), t timestamp with time zone)",
            "create type base_t as object (a number) not final",
            "create type sub_t under base_t (b varchar2(10))",
            "create table t (id number, o outer_t, x xmltype, b base_t) nested table o.l store as t_l",
            "insert into t values (1, outer_t(inner_t(1, 'x', null), numbers(1, null, 3), \
             inners(inner_t(2, null, date '2024-01-02')), 'text', 1.5, hextoraw('0a'), \
             timestamp '2024-01-02 03:04:05 +01:00'), xmltype('<a/>'), base_t(7))",
            "insert into t values (2, outer_t(null, null, null, null, null, null, null), null, null)",
            "insert into t values (3, null, xmltype('<a>' || rpad('x', 3000, 'x') || '</a>'), sub_t(1, 'y'))",
        ] {
            run(session, sql).await;
        }
        let (_, ran) = run(session, "select id, o, x, b from t order by id").await;
        let texts = ran.texts();
        assert_eq!(
            texts[0],
            [
                "1",
                "OUTER_T(INNER_T(1, 'x', NULL), NUMBERS(1, NULL, 3), INNERS(INNER_T(2, NULL, \
                 2024-01-02 00:00:00)), (CLOB), 1.5, 0A, 2024-01-02 03:04:05 +01:00)",
                // The server has added the end of the line.
                "<a/>\n",
                "BASE_T(7)"
            ]
        );
        assert_eq!(
            texts[1],
            [
                "2",
                "OUTER_T(NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
                "∅",
                "∅"
            ]
        );
        assert_eq!(texts[2][1], "∅");
        assert_eq!(texts[2][2].trim_end().len(), 3007);
        assert_eq!(texts[2][3], "SUB_T(1, 'y')");
        assert_eq!(ran.columns.unwrap()[1].type_name, format!("{name}.OUTER_T"));
        // The rows keep their order, although some need more questions.
        let sql = "select level, case mod(level, 7) when 0 then numbers(level) end from dual \
                   connect by level <= 1000";
        let (_, ran) = run(session, sql).await;
        for (index, row) in ran.texts().iter().enumerate() {
            assert_eq!(row[0], (index + 1).to_string());
        }
        assert_eq!(ran.texts()[6][1], "NUMBERS(7)");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn old_types_and_row_ids_of_every_kind_are_readable() {
    in_schema(async |session, _| {
        run(session, "create table l (id number, r long raw)").await;
        run(session, "insert into l values (1, hextoraw('00ff'))").await;
        run(session, "insert into l values (2, null)").await;
        let (_, ran) = run(session, "select r, id from l order by id").await;
        assert_eq!(ran.texts(), [["00FF", "1"], ["∅", "2"]]);
        assert_eq!(ran.columns.unwrap()[0].type_name, "LONG RAW");
        run(
            session,
            "create table i (a varchar2(30) primary key, b number) organization index",
        )
        .await;
        run(
            session,
            "insert into i select 'key ' || level, level from dual connect by level < 5",
        )
        .await;
        // The same text finds the row again, and it is what the server itself writes.
        for table in ["i", "l"] {
            let sql = format!("select rowid from {table} order by 1");
            for row in run(session, &sql).await.1.texts() {
                let sql = format!("select count(*) from {table} where rowid = '{}'", row[0]);
                assert_eq!(value(session, &sql).await, "1");
            }
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn values_that_repeat_are_there_in_each_row() {
    let mut session = admin().await;
    // The server sends them only once.
    let sql = "select mod(level, 2) a, 'same' b, trunc(level / 100) c, to_clob('x') d, \
               case when level > 1500 then 'late' end e, null f from dual connect by level <= 3000";
    let (_, ran): (_, Ran) = run(&mut *session, sql).await;
    assert_eq!(ran.rows.len(), 3000);
    for (index, row) in ran.texts().iter().enumerate() {
        let level = index + 1;
        let (odd, hundreds) = ((level % 2).to_string(), (level / 100).to_string());
        let expected: [&str; 6] = [
            &odd,
            "same",
            &hundreds,
            "x",
            if level > 1500 { "late" } else { "∅" },
            "∅",
        ];
        assert_eq!(row[..], expected, "row {level}");
    }
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn wide_rows_and_the_longest_texts_arrive_whole() {
    let mut session = admin().await;
    let columns: Vec<String> = (0..1000).map(|n| format!("{n} c{n}")).collect();
    let sql = format!(
        "select {} from dual connect by level <= 3",
        columns.join(", ")
    );
    let (_, ran) = run(&mut *session, &sql).await;
    assert_eq!(ran.rows.len(), 3);
    assert_eq!(ran.texts()[2][999], "999");
    let sql = "select rpad('ä', 4000, 'ä'), level from dual connect by level <= 500";
    let (result, ran) = run_with(&mut *session, sql, Limits::default()).await;
    result.unwrap();
    // The limit of the server is 4,000 bytes.
    assert!(ran.texts().iter().all(|row| row[0].len() == 4000));
    // A statement that is far longer than a packet.
    let long = format!("select '{}' from dual", "x".repeat(3000));
    let sql = vec![long; 100].join(" union all ");
    assert_eq!(run(&mut *session, &sql).await.1.rows.len(), 100);
    session.close().await;
}

/// The server counts such characters twice, and cuts them in half.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn large_texts_are_cut_between_characters() {
    in_schema(async |session, _| {
        run(session, "create table t (a clob, b nclob)").await;
        for text in [
            "😀".repeat(50),
            "ä😀".repeat(25),
            "x".to_owned() + &"😀".repeat(49),
        ] {
            let insert = format!("insert into t values ('{text}', '{text}')");
            run(session, &insert).await;
            for cell in [1, 4, 5, 49, 50, 60] {
                let limits = Limits {
                    cell,
                    ..Limits::default()
                };
                let (result, ran) = run_with(session, "select a, b from t", limits).await;
                result.unwrap();
                let expected: String = text.chars().take(cell).collect();
                for found in &ran.rows[0] {
                    match found {
                        Cell::Cut { start, length } if cell < 50 => {
                            assert_eq!(start, &expected);
                            // Each of the others counts for one or two.
                            assert!((50..=100).contains(length), "{length}");
                        }
                        Cell::Text(all) if cell >= 50 => assert_eq!(all, &expected),
                        _ => panic!("{cell}: {found:?}"),
                    }
                }
            }
            run(session, "delete from t").await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_object_keeps_what_its_own_type_adds_to_that_of_the_column() {
    in_schema(async |session, name| {
        for sql in [
            "create type base_t as object (a number) not final",
            "create type sub_t under base_t (b varchar2(10)) not final",
            "create type last_t under sub_t (c number)",
            "create type holder as object (x number, o base_t, z number)",
            "create type bases as table of base_t",
            "create table t of base_t",
            "insert into t values (last_t(1, 'y', 2))",
        ] {
            run(session, sql).await;
        }
        for (sql, expected) in [
            ("value(o)", "LAST_T(1, 'y', 2)"),
            ("base_t(1)", "BASE_T(1)"),
            ("holder(7, sub_t(1, 'y'), 8)", "HOLDER(7, SUB_T(1, 'y'), 8)"),
            ("holder(7, base_t(1), 8)", "HOLDER(7, BASE_T(1), 8)"),
            ("holder(7, null, 8)", "HOLDER(7, NULL, 8)"),
            (
                "bases(base_t(1), null, last_t(2, 'z', null), base_t(3))",
                "BASES(BASE_T(1), NULL, LAST_T(2, 'z', NULL), BASE_T(3))",
            ),
        ] {
            assert_eq!(
                value(session, &format!("select {sql} from t o")).await,
                expected
            );
        }
        let (_, ran) = run(session, "select ref(o), reftohex(ref(o)) from t o").await;
        assert_eq!(ran.rows[0][0], ran.rows[0][1]);
        assert_eq!(
            ran.columns.unwrap()[0].type_name,
            format!("REF {name}.BASE_T")
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_cursor_in_a_row_shows_a_hundred_rows_and_whether_there_are_more() {
    in_schema(async |session, _| {
        for (rows, ends) in [(99, "<A=99>}"), (100, "<A=100>}"), (101, "<A=100>,...}")] {
            let sql = format!(
                "select cursor(select level a from dual connect by level <= {rows}) from dual"
            );
            let text = value(session, &sql).await;
            assert!(text.ends_with(ends), "{rows}: {text}");
        }
    })
    .await;
}
