//! What somebody sees who imports or exports a file: the plan, the advice, the questions and their
//! keys, in terminals of several widths.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs::{self, File},
    process::Stdio,
};

use common::{
    CTRL_C, Terminal,
    home::{Home, add_server, bad, good, sql, text, unique},
    person,
    screen::{Screen, screen},
};

const UP: &[u8] = b"\x1b[A";
const ESC: &[u8] = b"\x1b";

fn home(settings: &str) -> Home {
    let home = Home::new("");
    for name in ["shop", "shop-test"] {
        let path = home.path(&format!("{name}.db")).display().to_string();
        let options = "[options]\ncreate = \"true\"\n";
        let head = if name == "shop" { settings } else { "" };
        let toml = format!("{head}kind = \"sqlite\"\ndatabase = \"{path}\"\n{options}");
        good(&home.add(name, &toml));
        sql(
            &home,
            name,
            "create table customers (id integer primary key, full_name text not null, \
             email varchar(80), amount numeric(12,2), day date, seen timestamp, active boolean)",
        );
    }
    home
}

fn write(home: &Home, name: &str, text: &str) {
    fs::write(home.path(name), text).unwrap();
}

/// What is left on the screen, if no line of it was broken by the terminal. Only a command is, if
/// a single word of it is longer than a line.
fn shown(seen: &str, columns: u16) -> String {
    let seen = match seen.find("try again with:") {
        Some(end) if columns < 60 => &seen[..end],
        _ => seen,
    };
    let Screen { text, wrapped } = screen(seen, columns);
    assert_eq!(wrapped, 0, "{columns} columns:\n{text}");
    text
}

const GERMAN: &str = "id;full_name;amount;day\n\
    1;Ayşe Yılmaz;1.234,50;31.12.2026\n2;Björn Schröder;12,00;01.02.2026\n";

#[test]
fn every_screen_fits_into_its_terminal() {
    let home = home("production = true\n");
    write(&home, "g.csv", GERMAN);
    write(
        &home,
        "long.csv",
        "Customer number;Full name of the person;E-Mail;the_first_amount_of_the_year_2026;day;x\n\
         1;Ayşe Yılmaz, who has a very long name that no column can show completely;\
         a.very.long.address@an.even.longer.example.com;1.234,50;31.12.2026;漢字漢字漢字漢字漢字\n\
         2;Björn;NULL;12.5o;01.02.2026;y\n",
    );
    for columns in [40, 60, 80, 120] {
        let start = |arguments: &[&str]| Terminal::sized(home.command(arguments), columns);
        let mut terminal = start(&["import", "shop", "customers", "g.csv"]);
        terminal.answer("--dates day-first? [Y/n]", "");
        // The word in front of it can be red.
        terminal.answer("database? [y/N]", "");
        let seen = shown(&terminal.end().1, columns);
        assert!(seen.contains("PRODUCTION  shop"), "{seen}");
        assert!(seen.contains("Ayşe Yılmaz"), "{seen}");

        let mut terminal = start(&["import", "shop", "customers", "long.csv"]);
        terminal.answer("goes into:", "id");
        terminal.answer("goes into:", "full_name");
        terminal.answer("go into \"email\"? [Y/n]", "");
        terminal.answer("goes into:", "amount");
        terminal.answer("goes into:", "");
        let seen = shown(&terminal.end().1, columns).replace('\n', " ");
        assert!(seen.contains("--decimal-comma helps all but"), "{seen}");

        let mut terminal = start(&["import", "shop", "new", "long.csv", "--create"]);
        terminal.answer("database? [y/N]", "");
        let seen = shown(&terminal.end().1, columns);
        assert!(seen.contains("create table main.new"), "{seen}");
    }
}

#[test]
fn a_plan_shows_one_value_of_each_column_and_nothing_twice() {
    let home = home("");
    write(
        &home,
        "x.csv",
        "ID;full_name ;email;amount\n1;;\"\";\n2;Ada;\"\";\n",
    );
    sql(
        &home,
        "shop",
        "create table t (id integer, full_name text, email text, amount real, \
         at timestamp default current_timestamp)",
    );
    sql(&home, "shop", "insert into t (id) values (1), (2)");
    let mut terminal = Terminal::sized(home.command(&["import", "shop", "t", "x.csv"]), 80);
    terminal.answer("Import 2 rows into main.t on `shop`? [y/N]", "");
    let seen = shown(&terminal.end().1, 80);
    for line in [
        "main.t on `shop`, which has 2 rows now",
        "id        │ INTEGER │ 1",
        "full_name │ TEXT    │ Ada",
        // An empty text, and nothing at all.
        "email     │ TEXT    │ ''",
        "amount    │ REAL    │ ∅",
        "- Not in the file: `at` (current_timestamp).",
    ] {
        assert!(seen.contains(line), "{line}:\n{seen}");
    }
    assert!(!seen.contains("File "), "{seen}");
}

#[test]
fn one_question_reads_the_file_again_with_all_that_helps() {
    let home = home("");
    write(
        &home,
        "g.csv",
        "id;Name;amount;day;active;email\n\
         1;Ada;1.234,50;31.12.2026;ja;NULL\n2;Bob;12,00;01.02.2026;Nein;\n",
    );
    let import = ["import", "shop", "customers", "g.csv"];
    let question = "Read the file again with --decimal-comma --dates day-first --true ja \
                    --false Nein? [Y/n]";
    let mut terminal = home.terminal(&import);
    terminal.answer("\"Name\" (Ada, Bob) goes into:", "full_name");
    terminal.answer(question, "");
    // Nobody is asked twice about a column.
    terminal.expect("\"email\" has the text `NULL` once. --null NULL makes it null.");
    terminal.answer("Import 2 rows into", "y");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert!(
        seen.contains("2 rows imported into main.customers on `shop` ("),
        "{seen}"
    );
    let rows = "select id, full_name, amount, day, active from customers";
    let expected = "1\tAda\t1234.5\t2026-12-31\t1\n2\tBob\t12\t2026-02-01\t0";
    assert_eq!(sql(&home, "shop", rows), expected);

    // With no, the command has all that was said, and works as it is.
    let mut terminal = Terminal::sized(
        home.command(&["import", "shop-test", "customers", "g.csv"]),
        70,
    );
    terminal.answer("goes into:", "full_name");
    terminal.answer("[Y/n]", "n");
    let (status, seen) = terminal.end();
    assert!(!status.success());
    let seen = shown(&seen, 70);
    let (_, command) = seen.split_once("Try again with:\n").unwrap();
    let (command, _) = command.split_once("\n\n").unwrap();
    assert!(command.contains(" \\\n"), "{command}");
    assert!(command.contains("--map Name=full_name"), "{command}");
    let command = command.replacen("querent", person(), 1) + " --yes";
    let mut shell = home.command_of("/bin/sh", &["-c", &command]);
    good(&shell.stdin(Stdio::null()).output().unwrap());
    assert_eq!(sql(&home, "shop-test", rows), expected);
}

/// A column, its values, options, and what an import says about them and what it doesn't say.
type Case = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
);

fn advises(home: &Home, connection: &str, table: &str, cases: &[Case]) {
    for (column, values, options, wanted, unwanted) in cases {
        let mut file = format!("id;full_name;{column}\n");
        for (at, value) in values.iter().enumerate() {
            file += &format!("{at};x;{value}\n");
        }
        write(home, "a.csv", &file);
        let arguments = [&["import", connection, table, "a.csv"], *options].concat();
        let said = bad(&home.run(&arguments));
        let (_, said) = said.split_once("What doesn't fit").expect(&said);
        for part in *wanted {
            assert!(said.contains(part), "{values:?}, {part}: {said}");
        }
        for part in *unwanted {
            assert!(!said.contains(part), "{values:?}, {part}: {said}");
        }
    }
}

#[test]
fn an_option_is_only_named_if_the_whole_column_fits_with_it() {
    let home = home("");
    let cases: &[Case] = &[
        (
            "amount",
            &["1,5", "1.234,50"],
            &[],
            &["→ --decimal-comma\n", "a.csv --decimal-comma\n"],
            &["--thousands", "--round"],
        ),
        (
            "amount",
            &["5.25", "1,234.50"],
            &[],
            &["→ --thousands-comma\n"],
            &["--decimal-comma", "--round"],
        ),
        (
            "amount",
            &["1,5", "1.5"],
            &[],
            &["line 2: `1,5` is no number"],
            &["a.csv --", "Read the file again"],
        ),
        (
            "amount",
            &["12.5o"],
            &[],
            &["line 2: `12.5o` is no number"],
            &["--"],
        ),
        (
            "amount",
            &["1.5", "2.25"],
            &["--decimal-comma"],
            &["→ without --decimal-comma\n", "a.csv\n"],
            &["--thousands"],
        ),
        (
            "day",
            &["03/02/2026", "13/02/2026"],
            &[],
            &["--dates day-first, because `13/02/2026` in line 3 can't mean another day"],
            &["month-first"],
        ),
        (
            "day",
            &["03/02/2026", "01/13/2026"],
            &["--dates", "day-first"],
            &[
                "--dates month-first, because",
                "a.csv --dates month-first\n",
            ],
            &["a.csv --dates day-first"],
        ),
        (
            "day",
            &["03/02/2026"],
            &[],
            &["can be 2026-02-03 (--dates day-first) or 2026-03-02 (--dates month-first)"],
            &[", because `"],
        ),
        (
            "day",
            &["31/12/2026", "12/31/2026"],
            &[],
            &["written in two ways: `31/12/2026` in line 2, and `12/31/2026` in line 3"],
            &["a.csv --"],
        ),
        (
            "day",
            &["31.12.26"],
            &[],
            &[
                "→ --century-from 1950, so that 49 is 2049 and 50 is 1950. Another year is possible",
                "--dates day-first --century-from 1950\n",
            ],
            &["YEAR"],
        ),
        (
            "day",
            &["0000-00-00", "NULL", "2026-01-01"],
            &[],
            &["--null 0000-00-00 --null NULL\n"],
            &["--dates"],
        ),
        (
            "active",
            &["evet", "hayır"],
            &[],
            &["--true evet --false hayır\n"],
            &[],
        ),
        (
            "active",
            &["ja", "vielleicht"],
            &[],
            &["--true and --false say which words"],
            &["Try again"],
        ),
    ];
    advises(&home, "shop", "customers", cases);
}

#[test]
fn the_century_is_part_of_the_question() {
    let home = home("");
    write(
        &home,
        "x.csv",
        "id;full_name;day\n1;a;31.12.49\n2;b;01.02.50\n",
    );
    let mut terminal = home.terminal(&["import", "shop", "customers", "x.csv"]);
    terminal.answer(
        "Read the file again with --dates day-first --century-from 1950? [Y/n]",
        "",
    );
    terminal.answer("Import 2 rows into", "y");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    let days = sql(&home, "shop", "select day from customers order by id");
    assert_eq!(days, "2049-12-31\n1950-02-01");
}

#[test]
fn a_number_that_fits_but_can_mean_another_one_is_told() {
    let home = home("");
    sql(&home, "shop", "create table pair (a numeric, b numeric)");
    let german = "- \"a\": `1.234` goes in as 1.234, and all of its numbers with a point look like \
                  that. If 1234 is meant, add --decimal-comma.";
    for (file, options, note) in [
        (
            "a;b\n7;x\n1.234;y\n12.500;z\n",
            &["--create"][..],
            Some(german),
        ),
        ("a;b\n7;2\n1.234;\n", &[], Some(german)),
        // Nobody can read both of these with the option.
        (
            "a;b\n1.234;1.5\n",
            &[],
            Some(
                "If 1234 is meant, the file needs --decimal-comma, but then `1.5` in \"b\" is no \
                 number.",
            ),
        ),
        ("a;b\n1.234;2\n0.500;3\n", &[], None),
        ("a;b\n1.234;2\n", &["--decimal-comma"], None),
        ("a;b\n1.234;2\n", &["--thousands-comma"], None),
    ] {
        write(&home, "n.csv", file);
        let table = if options == ["--create"] {
            "made"
        } else {
            "pair"
        };
        let import = ["import", "shop", table, "n.csv", "--yes"];
        let said = good(&home.run(&[&import[..], options].concat()));
        match note {
            Some(note) => assert!(said.contains(note), "{file}: {said}"),
            None => assert!(!said.contains("is meant"), "{file}: {said}"),
        }
    }
}

#[test]
fn an_option_for_one_column_says_what_it_does_to_another() {
    let home = home("");
    sql(
        &home,
        "shop",
        "create table pair (a numeric, b numeric, c numeric)",
    );
    write(&home, "n.csv", "a;b;c\n7;2;1\n1.234;1,5;2.345\n");
    let mut terminal = home.terminal(&["import", "shop", "pair", "n.csv"]);
    terminal.expect(
        "→ with --decimal-comma, `1.234` in line 3 of \"a\" means 1234 and not 1.234. The same \
         happens in 1 more column",
    );
    terminal.answer("Read the file again with --decimal-comma? [Y/n]", "");
    terminal.answer("Import 2 rows into", "y");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    assert_eq!(
        sql(&home, "shop", "select a, b, c from pair where a > 7"),
        "1234\t1.5\t2345"
    );
    // Nothing changes here.
    write(&home, "n.csv", "a;b;c\n7;2;1\n8;1,5;2\n");
    let said = bad(&home.run(&["import", "shop", "pair", "n.csv"]));
    assert!(said.contains("→ --decimal-comma\n"), "{said}");
    assert!(!said.contains("and not"), "{said}");
}

#[test]
fn a_word_cant_mean_both_true_and_false() {
    let home = home("");
    write(&home, "x.csv", "id,full_name,active\n1,a,no\n");
    let import = ["import", "shop", "customers", "x.csv", "--yes"];
    let both = ["--true", "ja", "--true", "No", "--false", "no "];
    let said = bad(&home.run(&[&import[..], &both].concat()));
    assert!(
        said.contains("`no` can't mean both true and false"),
        "{said}"
    );
    assert_eq!(sql(&home, "shop", "select count(*) from customers"), "0");
}

/// SQLite keeps all digits, whatever the type says.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn postgresql_gets_a_number_that_can_be_two_only_after_a_choice() {
    let home = home("");
    add_server(&home, "pg", "postgres", 54329);
    let table = unique("advice");
    let create =
        format!("create table {table} (id int, full_name text, amount numeric(12,2), day date)");
    sql(&home, "pg", &create);
    let cases: &[Case] = &[
        // It can be two numbers, and nobody is told only one of them.
        (
            "amount",
            &["1.234", "7"],
            &[],
            &[
                "`1.234` in line 2 can be a rounded 1.23 (--round) or 1234 (--decimal-comma)",
                "the one that is meant:",
                "a.csv --round\n",
                "a.csv --decimal-comma\n",
            ],
            &[],
        ),
        (
            "amount",
            &["1.234", "1,5"],
            &[],
            &["→ --decimal-comma\n"],
            &["--round"],
        ),
        (
            "amount",
            &["12.345", "0.5"],
            &[],
            &["→ --round\n"],
            &["--decimal-comma"],
        ),
        (
            "day",
            &["2026-12-31 14:30:00"],
            &[],
            &["→ --round\n"],
            &["--dates"],
        ),
    ];
    advises(&home, "pg", &table, cases);
    sql(&home, "pg", &format!("drop table {table}"));
    // One of the two is too large for this one, which says nothing about what is meant.
    let create = format!("create table {table} (id int, full_name text, amount numeric(5,2))");
    sql(&home, "pg", &create);
    let cases: &[Case] = &[
        (
            "amount",
            &["1,505", "7"],
            &[],
            &[
                "→ `1,505` in line 2 can be a rounded 1.51 (--decimal-comma --round), or 1505 \
                 (--thousands-comma), which doesn't fit\n",
                "a.csv --decimal-comma --round\n",
            ],
            &[],
        ),
        (
            "amount",
            &["1.505"],
            &[],
            &["can be a rounded 1.51 (--round), or 1505 (--decimal-comma), which doesn't fit\n"],
            &[],
        ),
        // The second number can't be read with the other option.
        (
            "amount",
            &["1,505", "2,5"],
            &[],
            &["→ --decimal-comma --round\n"],
            &["--thousands-comma"],
        ),
    ];
    advises(&home, "pg", &table, cases);
    write(&home, "a.csv", "id;full_name;amount\n1;x;1,505\n");
    let mut terminal = home.terminal(&["import", "pg", &table, "a.csv"]);
    terminal.expect("Try again with:");
    let (status, seen) = terminal.end();
    assert!(!status.success() && !seen.contains("[Y/n]"), "{seen}");
    sql(&home, "pg", &format!("drop table {table}"));
}

#[test]
fn the_whole_file_is_checked_and_told_by_column() {
    let home = home("");
    let mut file = "id;full_name;amount;day\n".to_owned();
    for id in 2..=50_000 {
        let amount = if id == 48_211 { "x" } else { "1,5" };
        file += &format!("{id};a;{amount};2026-01-01\n");
    }
    write(&home, "x.csv", &file);
    let said = bad(&home.run(&["import", "shop", "customers", "x.csv"]));
    let (_, said) = said.split_once("What doesn't fit").unwrap();
    for part in [
        ", in 49,999 of 49,999 rows:\n  \"amount\", 49,999 values:\n    line 2: `1,5` is no number\n",
        "    and 49,998 more\n",
        "--decimal-comma helps all but line 48211: `x` is no number",
        "Correct the other values in the file, and then try again with:",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("\"day\""), "{said}");
    assert_eq!(sql(&home, "shop", "select count(*) from customers"), "0");
}

#[test]
fn keys_go_back_and_leave_at_every_question() {
    let home = home("");
    write(&home, "k.csv", "Nr.,Kunde,E-Mail\n1,Ada,a@example.com\n");
    let import = ["import", "shop", "customers", "k.csv"];
    let mut terminal = home.terminal(&import);
    terminal.answer("\"Nr.\" (1) goes into:", "emial");
    terminal.expect("the table has no column \"emial\". Did you mean \"email\"?");
    terminal.press(b"id\n");
    // Refused at once, not at the end.
    terminal.answer("\"Kunde\" (Ada) goes into:", "id");
    terminal.expect("\"Nr.\" goes into \"id\" already");
    terminal.press(UP);
    terminal.answer("\"Nr.\" (1) goes into:", "ID");
    terminal.answer("\"Kunde\" (Ada) goes into:", "full_name");
    terminal.expect("go into \"email\"? [Y/n]");
    terminal.press(UP);
    terminal.answer("\"Kunde\" (Ada) goes into:", "full_name");
    terminal.answer("go into \"email\"? [Y/n]", "");
    terminal.expect("Import 1 row into");
    terminal.press(CTRL_C);
    let (status, seen) = terminal.end();
    assert!(!status.success(), "{seen}");
    assert!(seen.contains("cancelled. Nothing was imported"), "{seen}");
    for key in [ESC, CTRL_C] {
        let mut terminal = home.terminal(&import);
        terminal.expect("goes into:");
        terminal.press(key);
        let (status, seen) = terminal.end();
        assert!(!status.success(), "{seen}");
        assert!(seen.contains("cancelled. Nothing was imported"), "{seen}");
    }
    assert_eq!(sql(&home, "shop", "select count(*) from customers"), "0");
}

#[test]
fn a_file_without_names_goes_in_by_the_order_of_the_table() {
    let home = home("");
    sql(
        &home,
        "shop",
        "create table small (item text, price numeric(10,2))",
    );
    write(&home, "n.csv", "Tea,12.50\nMilk,99.90\n");
    let mut terminal = home.terminal(&["import", "shop", "small", "n.csv"]);
    terminal.answer("Is that line a row already? [y/N]", "y");
    terminal.expect("\"2\" (12.50, 99.90) → \"price\"");
    terminal.answer("in this order? [y/N]", "y");
    terminal.answer("Import 2 rows into", "y");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    let rows = sql(&home, "shop", "select * from small");
    assert_eq!(rows, "Tea\t12.5\nMilk\t99.9");

    // A command that is offered later knows that too.
    write(&home, "n.csv", "Tea,\"12,50\"\nMilk,\"99,90\"\n");
    let mut terminal = home.terminal(&["import", "shop", "small", "n.csv"]);
    terminal.answer("Is that line a row already? [y/N]", "y");
    terminal.answer("in this order? [y/N]", "y");
    terminal.answer("with --decimal-comma? [Y/n]", "n");
    let (_, seen) = terminal.end();
    for option in [
        "--no-header",
        "--map 1=item",
        "--map 2=price",
        "--decimal-comma",
    ] {
        let (_, command) = seen.split_once("Try again with:").unwrap();
        assert!(command.contains(option), "{option}: {seen}");
    }
}

#[test]
fn columns_that_say_nothing_are_left_out_with_a_note() {
    let home = home("");
    sql(
        &home,
        "shop",
        "create table small (item text, price numeric(10,2))",
    );
    write(&home, "e.csv", "item,price,,\nTea,1,,\nMilk,2,,\n");
    let said = good(&home.run(&["import", "shop", "small", "e.csv", "--yes"]));
    let note = "- Column 3 of the file is left out: it has neither a name nor values.";
    assert!(said.contains(note), "{said}");
    // Far behind the rows that somebody looks at first.
    let file = format!("item,price,\n{}X,3,lost\n", "Tea,1,\n".repeat(100));
    write(&home, "e.csv", &file);
    let said = bad(&home.run(&["import", "shop", "small", "e.csv", "--yes"]));
    assert!(
        said.contains("line 102: `lost` stands below no name"),
        "{said}"
    );
    // There is nothing to ask when every column of the table has its own already.
    write(&home, "e.csv", "item,price,more\nTea,1,a\n");
    let mut terminal = home.terminal(&["import", "shop", "small", "e.csv"]);
    terminal.expect("\"more\" of the file is left out: every column of the table has one already.");
    terminal.answer("Import 1 row into", "");
    terminal.end();
    assert_eq!(sql(&home, "shop", "select count(*) from small"), "2");
}

#[test]
fn a_production_database_is_named_before_anything_else() {
    let home = home("production = true\n");
    write(&home, "x.csv", "id,full_name\n1,a\n");
    let import = |connection, color: bool| {
        let mut command = home.command(&["import", connection, "customers", "x.csv"]);
        command.env("TERM", "xterm");
        match color {
            true => command.env_remove("NO_COLOR"),
            false => command.env("NO_COLOR", "1"),
        };
        let mut terminal = Terminal::sized(command, 80);
        terminal.answer("? [y/N]", "");
        terminal.end().1
    };
    let seen = import("shop", true);
    assert!(
        seen.starts_with("\x1b[1;31mPRODUCTION\x1b[0m  shop\r\n"),
        "{seen}"
    );
    assert!(
        seen.contains(
            "Import 1 row into main.customers on `shop`, a \x1b[1;31mPRODUCTION\x1b[0m database?"
        ),
        "{seen}"
    );
    let seen = import("shop", false);
    assert!(seen.starts_with("PRODUCTION  shop\r\n"), "{seen}");
    assert!(seen.contains("on `shop`, a PRODUCTION database?"), "{seen}");
    assert!(!import("shop-test", true).contains("PRODUCTION"));
    // Neither in a file.
    let said = bad(&home.run(&["import", "shop", "customers", "x.csv"]));
    assert!(said.starts_with("PRODUCTION  shop\n"), "{said}");
    assert!(!said.contains('\x1b'), "{said}");
}

#[test]
fn a_mistake_in_a_name_gets_a_hint() {
    let home = home("");
    write(&home, "x.csv", "id,full_name\n1,a\n");
    write(&home, "x.xlsx", "PK\x03\x04");
    for (arguments, expected) in [
        (
            vec!["import", "shop_test", "customers", "x.csv"],
            "there is no connection named `shop_test`. Did you mean `shop-test`?",
        ),
        (vec!["export", "shpo", "customers"], "Did you mean `shop`?"),
        (
            vec!["import", "shop", "custmers", "x.csv"],
            "Did you mean `main.customers`? --create makes",
        ),
        (
            vec!["export", "shop", "custmers"],
            "Did you mean `main.customers`?",
        ),
        (
            vec!["import", "shop", "x.csv", "customers"],
            "Did you mean `querent import shop customers x.csv`?",
        ),
        (
            vec!["import", "shop", "customers", "y.csv"],
            "there is no file \"y.csv\"",
        ),
        (
            vec!["import", "shop", "customers", "-"],
            "it can't come from a pipe",
        ),
        (
            vec!["import", "shop", "customers", "x.xlsx"],
            "Save the sheet as \"CSV UTF-8\"",
        ),
        (
            vec!["export", "shop", "customers", "my file.csv"],
            "Did you mean `-o 'my file.csv'`?",
        ),
        (
            vec!["export", "shop", "select", "*", "from", "customers"],
            "A statement needs quotes around it",
        ),
        (
            vec!["export", "shop", "customers", "-o", "x.xlsx"],
            "`-o x.csv --excel`",
        ),
    ] {
        let said = bad(&home.run(&arguments));
        assert!(said.contains(expected), "{arguments:?}: {said}");
    }
    assert_eq!(fs::read(home.path("x.xlsx")).unwrap(), b"PK\x03\x04");
}

#[test]
fn a_new_table_says_why_a_column_became_a_text() {
    let home = home("");
    write(
        &home,
        "c.csv",
        "PLZ;Umsatz;Datum;Rest;Text\n01067;99,90;31.12.2026;1.5;a\n80331;7,5;01.02.2026;n/a;b\n\
         1;1;03.02.2026;2;c\n",
    );
    let create = ["import", "shop", "neu", "c.csv", "--create", "--yes"];
    let said = good(&home.run(&create));
    for note in [
        "- \"PLZ\" is a text, because some of its numbers have zeros in front, such as `01067`.",
        "- \"Umsatz\" is a text because of line 2, where `99,90` is no number. It is a `real` with \
         --decimal-comma.",
        "- \"Datum\" is a text because of line 2, where `31.12.2026` isn't in the form \
         2024-01-31. It is a `date` with --dates day-first.",
        "- \"Rest\" is a text because of line 3, where `n/a` is no number.",
    ] {
        assert!(said.contains(note), "{note}: {said}");
    }
    assert!(!said.contains("\"Text\" is a text"), "{said}");
    assert!(said.contains("neu on `shop`, a new table"), "{said}");
}

#[test]
fn the_first_of_many_rows_that_are_there_already_says_how_to_go_on() {
    let home = home("");
    write(&home, "x.csv", "id,full_name\n1,a\n1,b\n");
    let said = bad(&home.run(&["import", "shop", "customers", "x.csv", "--yes"]));
    for part in [
        "refuses line 3",
        "the first such row, and there can be more",
        "a table of its own with --create",
        "`insert into … select … on conflict`",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!(sql(&home, "shop", "select count(*) from customers"), "0");
}

#[test]
fn a_file_for_excel_has_its_mark_its_separator_and_its_comma() {
    let home = home("");
    sql(
        &home,
        "shop",
        "insert into customers (id, full_name, email, amount) values \
         (1, 'Çağrı', '+49 (0)30 123-4', 1234.5), (2, '=1+1', null, 2)",
    );
    let statement = "select full_name, email, amount, 1.5 as \"n\" from customers";
    let export = ["export", "shop", statement, "--excel", "--decimal-comma"];
    let output = home.run(&[&export[..], &["-o", "-"]].concat());
    good(&output);
    let file = text(&output.stdout);
    assert!(
        file.starts_with("\u{feff}full_name;email;amount;n\nÇağrı;"),
        "{file}"
    );
    assert!(file.contains(";1234,5;1,5\n"), "{file}");
    // The telephone number isn't one of them.
    let said = text(&output.stderr);
    assert!(
        said.starts_with("1 text begins with =, +, - or @"),
        "{said}"
    );
    assert!(!home.path("-").exists());
    // And back.
    good(&home.run(&[&export[..], &["-o", "x.csv"]].concat()));
    let import = ["import", "shop", "back", "x.csv", "--create", "--yes"];
    let said = good(&home.run(&[&import[..], &["--decimal-comma"]].concat()));
    assert!(said.contains("amount real"), "{said}");
    let back = sql(&home, "shop", "select full_name, amount from back");
    assert_eq!(back, "Çağrı\t1234.5\n=1+1\t2.0");
    let said = bad(&home.run(&["export", "shop", "customers", "-o", "x.json", "--excel"]));
    assert!(said.contains("--excel is only for CSV and TSV"), "{said}");
}

#[test]
fn a_file_behind_the_shell_gets_a_last_line_and_a_pipe_nothing() {
    let home = home("");
    sql(
        &home,
        "shop",
        "insert into customers (id, full_name) values (1, 'a'), (2, 'b')",
    );
    let shell = |line: &str| {
        let line = line.replace("querent", person());
        Terminal::start(home.command_of("/bin/sh", &["-c", &line]))
            .end()
            .1
    };
    let seen = shell("querent export shop customers > x.csv");
    let (said, _) = screen(&seen, 80)
        .text
        .split_once(" bytes, ")
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .unwrap();
    assert!(said.contains("2 rows ("), "{seen}");
    let seen = shell("querent export shop customers | wc -l");
    assert_eq!(seen.trim(), "3");
    // Nobody looks at this one.
    let status = home
        .command(&["export", "shop", "customers"])
        .stdin(Stdio::null())
        .stdout(File::create(home.path("y.csv")).unwrap())
        .stderr(File::create(home.path("errors")).unwrap())
        .status();
    assert!(status.unwrap().success());
    assert_eq!(fs::read(home.path("errors")).unwrap(), b"");
}

#[test]
fn nothing_that_writes_is_exported_from_production() {
    let home = home("production = true\n");
    for statement in ["delete from customers", "insert into customers values (1)"] {
        let said = bad(&home.run(&["export", "shop", statement, "-o", "x.csv"]));
        assert!(said.contains("querent: "), "{said}");
        assert!(!home.path("x.csv").exists());
    }
}

#[test]
fn the_help_fits_and_begins_with_examples() {
    let home = Home::new("");
    for (command, missing) in [("import", "insert"), ("export", "--bom")] {
        for columns in [80, 120] {
            let help = home.command(&[command, "--help"]);
            let seen = shown(&Terminal::sized(help, columns).end().1, columns);
            let (_, examples) = seen.split_once("\nExamples:\n").expect(&seen);
            let example = format!("\n  querent {command} shop ");
            assert_eq!(examples.matches(&example).count(), 4, "{seen}");
            assert!(!seen.contains(missing), "{seen}");
        }
    }
}

/// An import of a number that is taken says so, and the statement that it names sets right what
/// the database counts.
fn numbers_go_on(home: &Home, connection: &str, columns: &str, hint: &str) {
    let table = unique("numbers");
    sql(
        home,
        connection,
        &format!("create table {table} ({columns}, x varchar(9))"),
    );
    write(home, "x.csv", "id,x\n1,a\n7,b\n");
    let import = ["import", connection, &table, "x.csv", "--yes"];
    let said = good(&home.run(&import));
    let taken = bad(&home.run(&import));
    assert!(taken.contains(hint), "{taken}");
    let (_, statement) = said.split_once("one that is taken. `").unwrap();
    let (statement, _) = statement.split_once('`').unwrap();
    sql(home, connection, statement);
    sql(
        home,
        connection,
        &format!("insert into {table} (x) values ('new')"),
    );
    let next = sql(
        home,
        connection,
        &format!("select id from {table} where x = 'new'"),
    );
    sql(home, connection, &format!("drop table {table}"));
    assert_eq!(next, "8");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn postgresql_goes_on_counting_behind_the_rows_of_a_file() {
    let home = home("");
    add_server(&home, "pg", "postgres", 54329);
    for columns in [
        "id serial primary key",
        "id bigint generated by default as identity primary key",
    ] {
        numbers_go_on(&home, "pg", columns, "`insert into … select … on conflict`");
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn oracle_goes_on_counting_behind_the_rows_of_a_file() {
    let home = home("");
    add_server(&home, "ora", "oracle", 15219);
    let columns = "id number(9) generated by default as identity primary key";
    numbers_go_on(&home, "ora", columns, "`merge into … using …`");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn mysql_and_mariadb_say_how_to_change_rows_that_are_there() {
    let home = home("");
    for (name, port) in [("my", 33069), ("maria", 33079)] {
        add_server(&home, name, "mysql", port);
        let table = unique("taken");
        sql(
            &home,
            name,
            &format!("create table {table} (id int primary key)"),
        );
        write(&home, "x.csv", "id\n1\n1\n");
        let said = bad(&home.run(&["import", name, &table, "x.csv", "--yes"]));
        sql(&home, name, &format!("drop table {table}"));
        assert!(said.contains("on duplicate key update"), "{said}");
    }
}
