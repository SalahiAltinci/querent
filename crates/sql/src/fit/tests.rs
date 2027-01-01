#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

use querent_core::catalog::{Schema, Type};

use super::*;

fn field(dialect: Dialect, type_name: &str) -> Field {
    let catalog = Catalog {
        schemas: vec![Schema {
            name: "shop".to_owned(),
            types: vec![
                Type {
                    name: "mood".to_owned(),
                    kind: TypeKind::Enum,
                    values: vec!["happy".to_owned(), "sad face".to_owned()],
                    ..Type::default()
                },
                Type {
                    name: "zip".to_owned(),
                    kind: TypeKind::Domain,
                    base: Some("character varying(5)".to_owned()),
                    ..Type::default()
                },
            ],
            ..Schema::default()
        }],
        ..Catalog::default()
    };
    Field::new(&catalog, dialect, type_name).unwrap()
}

/// The text, and the note behind a `|`.
fn fit(field: &Field, value: &str, reading: &Reading) -> Result<String, String> {
    let fitted = field.fit(Given::Text(value), reading);
    fitted.map_err(|misfit| misfit.text).map(|fitted| {
        let text = fitted.text.map_or("null".to_owned(), Cow::into_owned);
        match fitted.note {
            None => text,
            Some(note) => format!("{text}|{note:?}"),
        }
    })
}

fn check(dialect: Dialect, reading: Reading, cases: &[(&str, &str, Option<&str>)]) {
    for (type_name, value, expected) in cases {
        let found = fit(&field(dialect, type_name), value, &reading);
        match expected {
            Some(expected) => {
                assert_eq!(found.as_deref(), Ok(*expected), "{type_name}: {value}");
            }
            None => assert!(found.is_err(), "{type_name}: {value} became {found:?}"),
        }
    }
}

#[test]
fn postgresql_gets_only_what_it_keeps_as_it_is() {
    check(
        Dialect::Postgres,
        Reading::default(),
        &[
            ("integer", "2147483647", Some("2147483647")),
            ("integer", "2147483648", None),
            ("integer", " 5 ", Some("5")),
            ("integer", "5.00", Some("5")),
            ("integer", "5.5", None),
            ("integer", "007", Some("007|ZerosInFront")),
            ("integer", "", None),
            ("bigint", "1.23457E+11", None),
            (
                "numeric",
                "12345678901234567890.123456789",
                Some("12345678901234567890.123456789"),
            ),
            ("numeric", "NaN", Some("NaN")),
            ("numeric(10,2)", "1.50", Some("1.50")),
            ("numeric(10,2)", "1.500", Some("1.500")),
            ("numeric(10,2)", "1.505", None),
            ("numeric(10,2)", "123456789", None),
            ("numeric(10,2)", "1,5", None),
            ("numeric(10,2)", "1e3", None),
            ("numeric", "1.5e-3", Some("1.5e-3")),
            ("real", "0.1", Some("0.1")),
            ("real", "0.10000000149011612", Some("0.10000000149011612")),
            ("real", "0.123456789", Some("0.123456789|Digits")),
            ("real", "1e39", None),
            (
                "double precision",
                "9007199254740993",
                Some("9007199254740993|Digits"),
            ),
            ("double precision", "-Infinity", Some("-Infinity")),
            ("double precision", "1e-400", None),
            ("double precision", "0", Some("0")),
            ("double precision", "-0.0", Some("-0.0")),
            ("character varying(3)", "äöü", Some("äöü")),
            ("character varying(3)", "ab  ", None),
            ("shop.zip", "123456", None),
            ("zip", "12345", Some("12345")),
            ("mood", "sad face", Some("sad face")),
            ("mood", "Happy", None),
            ("text", "", Some("")),
            ("text", "a\0b", None),
            ("boolean", "TRUE", Some("true")),
            ("boolean", "0", Some("false")),
            ("boolean", "2", None),
            ("date", "2024-02-29", Some("2024-02-29")),
            ("date", "2024-02-29 00:00:00", Some("2024-02-29")),
            ("date", "2024-02-29 10:00:00", None),
            ("date", "2023-02-29", None),
            ("date", "03/02/2024", None),
            ("date", "infinity", Some("infinity")),
            ("date", "0044-03-15 BC", Some("0044-03-15 BC")),
            (
                "timestamp without time zone",
                "2024-01-31",
                Some("2024-01-31 00:00:00"),
            ),
            (
                "timestamp without time zone",
                "2024-01-31 12:00:00+01",
                None,
            ),
            (
                "timestamp(3) without time zone",
                "2024-01-31 12:00:00.1234",
                None,
            ),
            ("timestamp with time zone", "2024-01-31 12:00:00", None),
            (
                "timestamp with time zone",
                "2024-01-31T12:00:00.5Z",
                Some("2024-01-31 12:00:00.5+00:00"),
            ),
            ("time without time zone", "12:30:00", Some("12:30:00")),
            ("time without time zone", "1:30 PM", None),
            ("bytea", "0x0aFF", Some("\\x0aFF")),
            ("bytea", "0aff", None),
            ("bytea", "\\x0af", None),
            ("json", "{\"a\": 1}", Some("{\"a\": 1}")),
            ("json", "{a: 1}", None),
            ("money", "$1,234.50", Some("$1,234.50")),
            ("money", "1,50", Some("1,50")),
            ("integer[]", "{1,2}", Some("{1,2}")),
            ("date[]", "{2024-01-31,NULL}", Some("{2024-01-31,NULL}")),
            ("date[]", "{01/02/03}", None),
            ("time with time zone", "12:30:05+02", Some("12:30:05+02")),
            ("time with time zone", "12:30:05", None),
            (
                "tstzrange",
                "[\"2024-01-01 00:00:00+00\",)",
                Some("[\"2024-01-01 00:00:00+00\",)"),
            ),
            ("tstzrange", "[\"2024-01-01 00:00:00\",)", None),
            ("tsrange", "empty", Some("empty")),
            (
                "timestamp(3) with time zone[]",
                "{\"2024-01-01 00:00:00\"}",
                None,
            ),
        ],
    );
}

#[test]
fn options_say_what_can_mean_two_things() {
    let reading = Reading {
        numbers: Numbers::DecimalComma,
        dates: Some(DayOrder::DayFirst),
        zone: Some(3600),
        round: true,
        ..Reading::default()
    };
    check(
        Dialect::Postgres,
        reading,
        &[
            ("numeric(10,2)", "1.234,505", Some("1234.51|Rounded")),
            ("numeric(10,2)", "1.5", None),
            ("integer", "2,5", Some("3|Rounded")),
            ("date", "03/02/2024", Some("2024-02-03")),
            (
                "timestamp with time zone",
                "3.2.2024 08:15",
                Some("2024-02-03 08:15:00+01:00"),
            ),
            (
                "timestamp(0) with time zone",
                "2024-12-31 23:59:59.5Z",
                Some("2025-01-01 00:00:00+00:00|Rounded"),
            ),
        ],
    );
}

#[test]
fn mysql_gets_moments_in_utc_and_nothing_that_it_would_cut() {
    check(
        Dialect::Mysql,
        Reading::default(),
        &[
            ("tinyint(1)", "true", Some("1")),
            ("tinyint(1)", "5", Some("5")),
            ("tinyint(4)", "true", None),
            ("tinyint(4)", "128", None),
            (
                "bigint unsigned",
                "18446744073709551615",
                Some("18446744073709551615"),
            ),
            ("int unsigned", "-1", None),
            ("int(5) unsigned zerofill", "00007", Some("00007")),
            ("decimal(5,2) unsigned", "-1.00", None),
            ("decimal(5,2)", "1.234", None),
            ("float", "0.1", Some("0.10000000149011612")),
            ("float", "3.4028235e38", Some("3.4028234663852886e38")),
            ("float(7,3)", "3.1415", None),
            ("double", "NaN", None),
            ("year", "2024", Some("2024")),
            ("year", "24", None),
            ("year", "0", None),
            ("year", "0000", Some("0000")),
            ("date", "0000-00-00", None),
            ("time(3)", "-838:59:58.5", Some("-838:59:58.5")),
            ("time", "12:00:00.5", None),
            (
                "datetime",
                "2024-01-31 12:00:00",
                Some("2024-01-31 12:00:00"),
            ),
            (
                "timestamp(6)",
                "2024-01-01 00:30:00.123456+01:00",
                Some("2023-12-31 23:30:00.123456"),
            ),
            ("timestamp", "1950-01-01 00:00:00Z", None),
            ("char(3)", "a ", Some("a |Blanks")),
            ("varchar(3)", "abc ", None),
            ("tinytext", "é", Some("é")),
            ("enum('a','it''s')", "it's", Some("it's")),
            ("enum('a','b')", "A", None),
            ("enum('a','b')", "1", None),
            ("set('x','y')", "y,x", Some("y,x")),
            ("set('x','y')", "x,z", None),
            ("binary(3)", "0x0A", Some("0x0A|Filled")),
            ("varbinary(1)", "0x0A0B", None),
            ("bit(9)", "0x0155", Some("0x0155")),
            ("bit(9)", "5", Some("0x05")),
            ("bit(2)", "4", None),
            ("json", "[1]", Some("[1]")),
        ],
    );
    let long = "é".repeat(128);
    assert!(
        fit(
            &field(Dialect::Mysql, "tinytext"),
            &long,
            &Reading::default()
        )
        .is_err()
    );
}

#[test]
fn sqlite_gets_what_its_types_say_although_it_would_take_anything() {
    check(
        Dialect::Sqlite,
        Reading::default(),
        &[
            (
                "integer",
                "9223372036854775807",
                Some("9223372036854775807"),
            ),
            ("integer", "9223372036854775808", None),
            ("integer", "abc", None),
            ("real", "0.1", Some("0.1")),
            ("numeric(20,2)", "12.50", Some("12.50")),
            ("numeric(20,2)", "12345678901234567.89", None),
            ("numeric(20,2)", "1.505", Some("1.505|Longer")),
            ("numeric(20,2)", "1,5", None),
            ("decimal", "abc", None),
            ("string", "007", None),
            ("string", "x7", Some("x7")),
            ("string", "7", Some("7")),
            ("varchar(3)", "abcd", Some("abcd|Longer")),
            ("boolean", "true", Some("1")),
            ("boolean", "2", None),
            ("date", "2024-01-31", Some("2024-01-31")),
            ("date", "31.01.2024", None),
            ("datetime", "1700000000", Some("1700000000")),
            (
                "datetime",
                "2024-01-31T12:00:00Z",
                Some("2024-01-31T12:00:00Z"),
            ),
            ("blob", "0x0aff", Some("X'0AFF'")),
            ("blob", "text", Some("text|TextAsBytes")),
            ("", "text", Some("text")),
            ("json", "{", None),
        ],
    );
}

#[test]
fn oracle_gets_a_form_for_each_type_and_knows_no_empty_text() {
    check(
        Dialect::Oracle,
        Reading::default(),
        &[
            ("NUMBER", "1e-100", Some("1e-100")),
            ("NUMBER", "1e-200", None),
            ("NUMBER", "1.2E+11", None),
            ("DATE", "1582-10-10", None),
            ("DATE", "1582-10-15", Some("1582-10-15 00:00:00")),
            ("NUMBER", "123456789012345678901234567890123456789012", None),
            ("NUMBER(10,2)", "0.055", None),
            ("NUMBER(10,-2)", "150", None),
            ("NUMBER(10,-2)", "100", Some("100")),
            ("NUMBER(*,0)", "5.5", None),
            ("FLOAT(20)", "3.14159", Some("3.14159")),
            ("FLOAT(20)", "3.1415926", None),
            ("BINARY_DOUBLE", "Nan", Some("nan")),
            ("BINARY_FLOAT", "Inf", Some("inf")),
            ("VARCHAR2(3)", "éa", Some("éa")),
            ("VARCHAR2(3)", "éé", None),
            ("VARCHAR2(3 CHAR)", "ééé", Some("ééé")),
            ("NVARCHAR2(2)", "👩a", None),
            ("VARCHAR2(3)", "", Some("null|EmptyIsNull")),
            ("DATE", "2024-01-31", Some("2024-01-31 00:00:00")),
            ("DATE", "-0044-03-15 00:00:00", Some("-0044-03-15 00:00:00")),
            ("DATE", "2024-01-31 12:00:00.5", None),
            (
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-07-01 12:00:00.000000 +02:00 EUROPE/BERLIN",
                Some("2024-07-01 12:00:00 +02:00 EUROPE/BERLIN"),
            ),
            (
                "TIMESTAMP(6) WITH LOCAL TIME ZONE",
                "2024-07-01 12:00:00+02",
                Some("2024-07-01 12:00:00 +02:00"),
            ),
            ("RAW(2)", "0AFF", Some("0AFF")),
            ("RAW(2)", "0x0AFF", Some("0AFF")),
            ("BLOB", "0x", Some("null|EmptyIsNull")),
            ("BOOLEAN", "TRUE", Some("true")),
        ],
    );
    let catalog = Catalog::default();
    assert!(Field::new(&catalog, Dialect::Oracle, "SDO_GEOMETRY").is_err());
}

#[test]
fn a_text_of_a_json_file_is_a_json_text_in_a_column_for_json() {
    let reading = Reading::default();
    let json = field(Dialect::Postgres, "jsonb");
    let fitted = json.fit_json_text("a\"b", &reading).unwrap();
    assert_eq!(fitted.text.as_deref(), Some("\"a\\\"b\""));
    let text = field(Dialect::Postgres, "text");
    let fitted = text.fit_json_text("a\"b", &reading).unwrap();
    assert_eq!(fitted.text.as_deref(), Some("a\"b"));
}

#[test]
fn a_new_column_gets_the_narrowest_type_that_changes_nothing() {
    let guess = |values: &[&str], dialect| {
        let mut guess = Guess::default();
        for value in values {
            guess.add(Given::Text(value), 1, false, &Reading::default());
        }
        guess.type_name(dialect, 23)
    };
    for (values, postgres, mysql, oracle, sqlite) in [
        (
            &["1", "-20"][..],
            "bigint",
            "bigint",
            "number(19)",
            "integer",
        ),
        (&["1", "2.50"], "numeric", "decimal(17,2)", "number", "real"),
        (
            &["9223372036854775808"],
            "numeric",
            "decimal(19,0)",
            "number",
            "text",
        ),
        (&["01234", "5"], "text", "text", "varchar2(4000)", "text"),
        (&["+49123"], "text", "text", "varchar2(4000)", "text"),
        (
            &["true", "FALSE"],
            "boolean",
            "boolean",
            "boolean",
            "boolean",
        ),
        (&["true", "0"], "text", "text", "varchar2(4000)", "text"),
        (&["2024-01-31"], "date", "date", "date", "date"),
        (
            &["2024-01-31", "2024-01-31 12:00:00.5"],
            "timestamp",
            "datetime(3)",
            "timestamp(6)",
            "datetime",
        ),
        (
            &["2024-01-31 12:00:00Z"],
            "timestamp with time zone",
            "timestamp null",
            "timestamp(6) with time zone",
            "datetime",
        ),
        (
            &["2024-01-31 12:00:00Z", "2024-01-31 12:00:00"],
            "text",
            "text",
            "varchar2(4000)",
            "text",
        ),
        (&["03/02/2024"], "text", "text", "varchar2(4000)", "text"),
        (
            &["0.1", "0.12345678901234567890"],
            "numeric",
            "decimal(35,20)",
            "number",
            "text",
        ),
        (&["1,5"], "text", "text", "varchar2(4000)", "text"),
        (&[], "text", "text", "varchar2(4000)", "text"),
    ] {
        assert_eq!(guess(values, Dialect::Postgres), postgres, "{values:?}");
        assert_eq!(guess(values, Dialect::Mysql), mysql, "{values:?}");
        assert_eq!(guess(values, Dialect::Oracle), oracle, "{values:?}");
        assert_eq!(guess(values, Dialect::Sqlite), sqlite, "{values:?}");
    }
}

proptest::proptest! {
    /// Whatever comes out for a number or a date is one that means the same.
    #[test]
    fn no_value_crashes_or_becomes_another(value in "[-+0-9.,eE:/TZ '\\\\xXB]{0,24}|.{0,12}") {
        let readings = [
            Reading::default(),
            Reading { numbers: Numbers::DecimalComma, dates: Some(DayOrder::DayFirst), zone: Some(-3600), round: true, ..Reading::default() },
        ];
        let types = [
            (Dialect::Postgres, &["integer", "numeric", "numeric(5,2)", "real", "double precision",
                "date", "timestamp with time zone", "time without time zone", "bytea", "money"][..]),
            (Dialect::Mysql, &["bigint unsigned", "decimal(5,2)", "float", "timestamp(3)", "time",
                "bit(9)", "enum('a','b')", "year"]),
            (Dialect::Sqlite, &["integer", "numeric(5,2)", "string", "datetime", "blob", ""]),
            (Dialect::Oracle, &["NUMBER", "NUMBER(5,-2)", "FLOAT(20)", "DATE", "RAW(3)",
                "TIMESTAMP(3) WITH TIME ZONE", "BINARY_FLOAT"]),
        ];
        for (dialect, types) in types {
            for type_name in types {
                let field = field(dialect, type_name);
                for reading in &readings {
                    let Ok(fitted) = field.fit(Given::Text(&value), reading) else {
                        continue;
                    };
                    let _ = field.literal(fitted.text.as_deref());
                    // What fits is a value that fits again and stays the same.
                    if let Some(text) = &fitted.text
                        && dialect != Dialect::Mysql
                    {
                        let again = field.fit(Given::Text(text), &Reading { numbers: Numbers::Point, ..reading.clone() });
                        let again = again.unwrap().text;
                        proptest::prop_assert_eq!(again.as_deref(), Some(&**text), "{} {}", type_name, value);
                    }
                }
            }
        }
    }
}

#[test]
fn a_comma_is_never_looked_for_in_a_number_of_json() {
    let reading = Reading {
        numbers: Numbers::DecimalComma,
        ..Reading::default()
    };
    let field = field(Dialect::Postgres, "numeric");
    let fit = |given| {
        field
            .fit(given, &reading)
            .map(|fitted| fitted.text.unwrap().into_owned())
    };
    assert_eq!(fit(Given::Json("1.234")).as_deref(), Ok("1.234"));
    assert_eq!(fit(Given::Text("1.234")).as_deref(), Ok("1234"));
    let mut guess = Guess::default();
    guess.add(Given::Json("1.234"), 1, false, &reading);
    assert_eq!(guess.type_name(Dialect::Mysql, 8), "decimal(18,3)");
}

#[test]
fn the_database_is_asked_only_where_the_types_are_not_understood() {
    for (dialect, type_name, value, is_open) in [
        (Dialect::Postgres, "numeric(5,2)", "1.5", false),
        (
            Dialect::Postgres,
            "uuid",
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
            false,
        ),
        (
            Dialect::Postgres,
            "uuid",
            "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11",
            true,
        ),
        (Dialect::Postgres, "json", "[1]", false),
        (Dialect::Postgres, "jsonb", "[1]", true),
        (Dialect::Postgres, "text[]", "{a}", true),
        (Dialect::Postgres, "\"char\"", "abc", true),
        (Dialect::Postgres, "money", "5", true),
        (Dialect::Mysql, "json", "[1]", true),
        (Dialect::Mysql, "set('x','y')", "x,y", false),
        (Dialect::Mysql, "set('x','y')", "y,x", true),
        (Dialect::Mysql, "set('x','y')", "", false),
        (Dialect::Sqlite, "date", "2024-01-31", true),
        (Dialect::Sqlite, "text", "007", false),
        (
            Dialect::Oracle,
            "INTERVAL DAY(2) TO SECOND(2)",
            "0 00:00:00.129",
            true,
        ),
        (
            Dialect::Oracle,
            "TIMESTAMP(6) WITH TIME ZONE",
            "2024-01-01 00:00:00 +01:00",
            false,
        ),
        (
            Dialect::Oracle,
            "TIMESTAMP(6) WITH TIME ZONE",
            "2024-01-01 00:00:00 +01:00 CET",
            true,
        ),
    ] {
        let field = field(dialect, type_name);
        let fitted = field.fit(Given::Text(value), &Reading::default()).unwrap();
        assert_eq!(fitted.is_open, is_open, "{type_name}: {value}");
    }
}

#[test]
fn a_misfit_says_what_is_in_the_way_and_belongs_to_its_kind() {
    for (type_name, value, reason, text) in [
        ("numeric(10,2)", "1,5", Reason::Number, "`1,5` is no number"),
        (
            "numeric(10,2)",
            "1.234",
            Reason::Digits,
            "`1.234` would be rounded to 1.23, because `numeric(10,2)` has 2 digits behind the point",
        ),
        (
            "smallint",
            "40000",
            Reason::Range,
            "`40000` doesn't fit into `smallint`",
        ),
        (
            "date",
            "31.12.2026",
            Reason::Day,
            "`31.12.2026` isn't in the form 2024-01-31",
        ),
        (
            "date",
            "soon",
            Reason::Day,
            "`soon` is no date such as 2024-01-31",
        ),
        (
            "date",
            "2026-12-31 14:30",
            Reason::Digits,
            "`2026-12-31 14:30` has a time, which `date` can't keep",
        ),
        (
            "timestamp with time zone",
            "2026-12-31 14:30",
            Reason::Zone,
            "`2026-12-31 14:30` has no time zone, so nobody knows the moment",
        ),
        (
            "boolean",
            "ja",
            Reason::Truth,
            "`ja` is neither true nor false",
        ),
    ] {
        let field = field(Dialect::Postgres, type_name);
        let misfit = field
            .fit(Given::Text(value), &Reading::default())
            .unwrap_err();
        assert_eq!(misfit, Misfit::new(reason, text.to_owned()));
    }
    let flag = field(Dialect::Mysql, "tinyint(1)");
    let misfit = flag
        .fit(Given::Text("ja"), &Reading::default())
        .unwrap_err();
    assert_eq!(misfit.reason, Reason::Truth);
}

#[test]
fn words_centuries_and_times_are_read_as_somebody_says() {
    let reading = Reading {
        dates: Some(DayOrder::DayFirst),
        century_from: Some(1950),
        round: true,
        yes: vec!["ja".to_owned(), "doğru".to_owned()],
        no: vec!["nein".to_owned()],
        ..Reading::default()
    };
    check(
        Dialect::Postgres,
        reading.clone(),
        &[
            ("date", "24.12.26", Some("2026-12-24")),
            ("date", "24.12.86", Some("1986-12-24")),
            ("date", "24.12.49", Some("2049-12-24")),
            ("date", "24.12.50", Some("1950-12-24")),
            ("date", "24.12.2026 14:30", Some("2026-12-24|TimeLost")),
            ("date", "24.12.126", None),
            ("boolean", "JA", Some("true")),
            ("boolean", "Doğru", Some("true")),
            ("boolean", "nein", Some("false")),
            ("boolean", "no", Some("false")),
            ("boolean", "jein", None),
        ],
    );
    check(
        Dialect::Mysql,
        reading,
        &[("tinyint(1)", "Nein", Some("0"))],
    );
}

#[test]
fn a_column_that_becomes_a_text_can_say_why() {
    let odd = |values: &[&str], reading: &Reading| {
        let mut guess = Guess::default();
        for (line, value) in (2..).zip(values) {
            guess.add(Given::Text(value), line, false, reading);
        }
        let odd = guess.odd(Dialect::Postgres, 18);
        odd.map(|odd| (odd.like, odd.line, odd.text))
    };
    let point = Reading::default();
    for (values, like, line, text) in [
        (
            &["1.234,50", "2"][..],
            Like::Numbers,
            2,
            "`1.234,50` is no number",
        ),
        (
            &["99,90 €", "5 €"],
            Like::Numbers,
            2,
            "`99,90 €` is no number, because of the `€`",
        ),
        (&["1", "2", "n/a"], Like::Numbers, 4, "`n/a` is no number"),
        (
            &["31.12.2026"],
            Like::Dates,
            2,
            "`31.12.2026` isn't in the form 2024-01-31",
        ),
        (
            &["1", "01067"],
            Like::Numbers,
            0,
            "some of its numbers have zeros in front, such as `01067`",
        ),
    ] {
        assert_eq!(
            odd(values, &point),
            Some((like, Some(line).filter(|line| *line > 0), text.to_owned()))
        );
    }
    for values in [
        &["a", "b", "1"][..],
        &["+49 30 12", "+49 30 13"],
        &["1", "2"],
        &[],
        &["192.168.0.1"],
    ] {
        assert_eq!(odd(values, &point), None, "{values:?}");
    }
    let comma = Reading {
        numbers: Numbers::DecimalComma,
        ..Reading::default()
    };
    assert_eq!(odd(&["1.234,50", "2"], &comma), None);
}
