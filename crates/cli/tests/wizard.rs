//! The questions of `connection add` and `edit`, as a person sees and answers them, in narrow
//! and wide terminals.
#![allow(clippy::unwrap_used)]

mod common;

use std::{fs, process::Command};

use common::{
    CTRL_C, Terminal,
    home::{Home, PASSPHRASE, bad, good},
    screen::{reflowed, screen},
};

const WIDTHS: [u16; 2] = [40, 100];
const UP: &[u8] = b"\x1b[A";
const ESC: &[u8] = b"\x1b";

fn add(home: &Home, name: &str, columns: u16) -> Terminal {
    Terminal::sized(home.command(&["connection", "add", name]), columns)
}

fn answer(terminal: &mut Terminal, answers: &[(&str, &str)]) {
    for (question, answer) in answers {
        terminal.answer(question, answer);
    }
}

/// Presses a key that is no line, at this question.
fn press(terminal: &mut Terminal, question: &str, keys: &[u8]) {
    terminal.expect(question);
    terminal.press(keys);
}

/// Ends the program well, and returns what a terminal of this width would show, after checking
/// that it never had to break a line itself.
fn finish(terminal: Terminal, columns: u16) -> String {
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    shown(&seen, columns)
}

fn shown(seen: &str, columns: u16) -> String {
    let screen = screen(seen, columns);
    assert_eq!(screen.wrapped, 0, "at {columns} columns:\n{}", screen.text);
    screen.text
}

/// Questions whose words don't depend on the width: the start of each is enough.
const REST: [(&str, &str); 5] = [
    ("Your own", ""),
    ("AI agents see", ""),
    ("Another user", ""),
    ("Agents may ask", ""),
    ("Production", ""),
];

#[test]
fn an_address_answers_most_of_the_questions() {
    for columns in WIDTHS {
        let home = Home::new("");
        let mut terminal = add(&home, "shop", columns);
        let address = "postgres://app:hunter%402@db.example.com:5433/shop?sslrootcert=/etc/x";
        answer(
            &mut terminal,
            &[("Database (", address), ("SSH server", "")],
        );
        answer(&mut terminal, &[("TLS (", "require")]);
        answer(&mut terminal, &REST);
        answer(&mut terminal, &[("Test it now?", "n")]);
        let text = finish(terminal, columns);
        for expected in [
            "Understood:",
            "host db.example.com",
            "port 5433",
            "database shop",
            "user app",
            "a password",
            "Added `shop`.",
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }
        assert!(!text.contains("hunter"), "{text}");
        let said = text.replace('\n', " ");
        assert!(said.contains("on the screen"), "{text}");
        assert!(said.contains("sslrootcert"), "{text}");
        // Only the rest was asked.
        for question in ["Host", "Port", "Name of the database", "User", "Password"] {
            assert!(
                !text.contains(&format!("{question} [")),
                "{question}\n{text}"
            );
        }
        let plain = home.plain("shop");
        for expected in [
            "kind = \"postgres\"",
            "host = \"db.example.com\"",
            "port = 5433",
            "database = \"shop\"",
            "user = \"app\"",
            "password = \"hunter@2\"",
            "tls = \"require\"",
        ] {
            assert!(plain.contains(expected), "{expected}\n{plain}");
        }
        assert!(!plain.contains("/etc/x"), "{plain}");
    }
}

/// A name, an address, the questions that are left, and lines of the file.
type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], &'a [&'a str]);

#[test]
fn every_kind_of_address_is_taken_at_the_question_for_the_host() {
    let home = Home::new("");
    let sqlite = home.path("shop.db");
    fs::write(&sqlite, "").unwrap();
    let sqlite_address = format!("sqlite://{}", sqlite.display());
    let cases: [Case; 7] = [
        (
            "one",
            "mysql://root@db:3307/shop",
            &[("Password", "x"), ("TLS (", "")],
            &["kind = \"mysql\"", "port = 3307", "user = \"root\""],
        ),
        (
            "two",
            "redis://cache:6380/3",
            &[("User, if any", ""), ("Password", ""), ("TLS (", "")],
            &["kind = \"redis\"", "port = 6380", "database = \"3\""],
        ),
        (
            "three",
            "rediss://:secret@cache",
            &[("Number", ""), ("File with", "")],
            &["tls = \"verify-full\"", "password = \"secret\""],
        ),
        (
            "four",
            "jdbc:oracle:thin:@db:1521:XE",
            &[("User", "scott"), ("Password", ""), ("TLS (", "")],
            &["kind = \"oracle\"", "sid = \"XE\""],
        ),
        (
            "five",
            "jdbc:postgresql://db/shop?user=app&password=p",
            &[("TLS (", "")],
            &["user = \"app\"", "password = \"p\""],
        ),
        (
            "six",
            "jdbc:mariadb://db/shop?sslMode=verify-ca",
            &[("User", "app"), ("Password", ""), ("File with", "")],
            &["kind = \"mysql\"", "tls = \"verify-ca\""],
        ),
        (
            "seven",
            &sqlite_address,
            &[],
            &["kind = \"sqlite\"", "shop.db"],
        ),
    ];
    for (name, address, questions, expected) in cases {
        let mut terminal = add(&home, name, 100);
        answer(
            &mut terminal,
            &[("Database (", ""), ("SSH server", ""), ("Host", address)],
        );
        answer(&mut terminal, questions);
        // SQLite has no login, so no question about one for agents.
        let rest = REST.iter().filter(|(question, _)| {
            !(address.starts_with("sqlite") && *question == "Another user")
        });
        answer(&mut terminal, &rest.copied().collect::<Vec<_>>());
        answer(&mut terminal, &[("Test it now?", "n")]);
        let text = finish(terminal, 100);
        assert!(text.contains("Understood:"), "{text}");
        let plain = home.plain(name);
        for expected in expected {
            assert!(plain.contains(expected), "{expected}\n{plain}");
        }
    }
}

#[test]
fn up_goes_back_and_the_old_answers_stay() {
    for columns in WIDTHS {
        let home = Home::new("");
        let mut terminal = add(&home, "shop", columns);
        press(&mut terminal, "Database (", UP);
        answer(
            &mut terminal,
            &[
                ("Database (", "postgres"),
                ("SSH server", ""),
                ("Host", "db.example.com"),
                ("Port", "5433"),
                ("Name of the database", "shop"),
                ("User", "app"),
                ("Password", "first"),
                ("TLS (", "disable"),
            ],
        );
        // Back to the port, past the questions in between.
        for question in ["Your own", "TLS (", "Password", "User"] {
            press(&mut terminal, question, UP);
        }
        press(&mut terminal, "Name of the database [shop]", UP);
        answer(
            &mut terminal,
            &[
                ("Port [5433]", "6000"),
                ("Name of the database [shop]", ""),
                ("User [app]", ""),
                ("Password for app at db.example.com (Enter keeps it", ""),
                ("[disable]", ""),
            ],
        );
        answer(&mut terminal, &REST);
        answer(&mut terminal, &[("Test it now?", "n")]);
        let text = finish(terminal, columns);
        assert!(text.contains("this is the first question"), "{text}");
        let plain = home.plain("shop");
        for expected in ["port = 6000", "\"first\"", "tls = \"disable\""] {
            assert!(plain.contains(expected), "{expected}\n{plain}");
        }
    }
}

#[test]
fn going_back_from_an_address_asks_what_it_had_answered() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 100);
    let address = "postgres://app:secret@db.example.com/shop";
    answer(
        &mut terminal,
        &[("Database (", address), ("SSH server", "")],
    );
    press(&mut terminal, "TLS (", UP);
    answer(
        &mut terminal,
        &[
            (
                "Password for app at db.example.com (Enter keeps it",
                "other",
            ),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    finish(terminal, 100);
    assert!(home.plain("shop").contains("password = \"other\""));
}

/// An address answers for its kind of database only.
#[test]
fn another_kind_after_an_address_asks_again() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 100);
    let address = "postgres://app:secret@db.example.com:5433/shop";
    answer(
        &mut terminal,
        &[("Database (", address), ("SSH server", "")],
    );
    // All the way back to the first question.
    for question in [
        "TLS (",
        "Password",
        "User",
        "Name of the database",
        "Port",
        "Host",
        "SSH server",
    ] {
        press(&mut terminal, question, UP);
    }
    answer(
        &mut terminal,
        &[
            ("Database (", "mysql"),
            ("SSH server", ""),
            ("Host", ""),
            ("Port [3306]", ""),
            ("Name of the database [shop]", ""),
            ("User [app]", ""),
            ("Password for app at db.example.com (Enter keeps it", ""),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    finish(terminal, 100);
    let plain = home.plain("shop");
    assert!(
        plain.contains("kind = \"mysql\"") && !plain.contains("port"),
        "{plain}"
    );
}

#[test]
fn esc_and_ctrl_c_leave_without_adding_anything() {
    let home = Home::new("");
    let questions = [
        ("Database (", "postgres"),
        ("SSH server", ""),
        ("Host", "db"),
        ("Port", ""),
        ("Name of the database", ""),
        ("User", "app"),
        ("Password", "secret"),
        ("TLS (", ""),
    ];
    let keys: [&[u8]; 2] = [ESC, CTRL_C];
    for leave in keys {
        for at in [0, 2, 6, 7] {
            let mut terminal = add(&home, "shop", 40);
            answer(&mut terminal, &questions[..at]);
            press(&mut terminal, questions[at].0, leave);
            let (status, seen) = terminal.end();
            assert_eq!(status.code(), Some(1), "{seen}");
            assert!(seen.contains("nothing was added"), "{seen}");
            assert!(!seen.contains("secret"), "{seen}");
            assert!(!home.path("config/connections/shop.age").exists());
        }
    }
    // The terminal is as before.
    let program = common::person();
    let script = format!("{program} connection add shop; echo status=$?; stty -a");
    let mut terminal = Terminal::start(home.command_of("sh", &["-c", &script]));
    press(&mut terminal, "Database (", ESC);
    let (_, seen) = terminal.end();
    assert!(seen.contains("status=1"), "{seen}");
    let flags: Vec<&str> = seen.split([' ', ';', '\r', '\n']).collect();
    for flag in ["echo", "icanon", "isig"] {
        assert!(flags.contains(&flag), "no {flag} in {seen}");
    }
}

#[test]
fn what_a_connection_cannot_work_without_is_asked_again() {
    let home = Home::new("");
    for (kind, port) in [("postgres", "5432"), ("mysql", "3306")] {
        let mut terminal = add(&home, kind, 40);
        answer(
            &mut terminal,
            &[
                ("Database (", kind),
                ("SSH server", ""),
                ("Host", "-"),
                ("needs an answer", ""),
                (port, ""),
                ("Name of the database", ""),
                ("User", ""),
                ("needs an answer", "-"),
                ("needs an answer", "app"),
            ],
        );
        press(&mut terminal, "Password", ESC);
        let (_, seen) = terminal.end();
        assert!(seen.contains("nothing was added"), "{seen}");
    }
    // Oracle needs a service or a SID, and a user.
    let mut terminal = add(&home, "ora", 100);
    answer(
        &mut terminal,
        &[
            ("Database (", "oracle"),
            ("SSH server", ""),
            ("Host", ""),
            ("Port [1521]", ""),
            ("Service name", ""),
            ("SID", ""),
            ("needs an answer", "XE"),
            ("User", ""),
            ("needs an answer", "scott"),
            ("Password", ""),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    finish(terminal, 100);
    assert!(home.plain("ora").contains("sid = \"XE\""));
}

/// Of the terminal of these tests, which made three wrong characters of one that came in two pieces.
#[test]
fn a_character_that_comes_in_two_pieces_is_one() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", r"printf 'a\342'; sleep 0.3; printf '\200\246b'"]);
    let (_, seen) = Terminal::start(command).end();
    assert_eq!(seen, "a…b");
}

#[test]
fn a_new_connection_is_tested_when_the_person_wants() {
    for columns in WIDTHS {
        let home = Home::new("");
        let file = home.path("shop.db");
        fs::write(&file, "").unwrap();
        let mut terminal = add(&home, "shop", columns);
        answer(
            &mut terminal,
            &[("Database (", "sqlite"), ("File", file.to_str().unwrap())],
        );
        answer(&mut terminal, &[REST[0], REST[1], REST[3], REST[4]]);
        answer(&mut terminal, &[("Test it now?", "")]);
        let text = finish(terminal, columns);
        assert!(text.contains("Connected to `shop`"), "{text}");
    }
}

#[test]
fn a_test_that_fails_offers_to_change_the_answers_or_to_keep_them() {
    for columns in WIDTHS {
        let home = Home::new("");
        let mut terminal = add(&home, "shop", columns);
        // Nothing listens on port 1.
        answer(
            &mut terminal,
            &[
                ("Database (", "postgres://app:hunter2@127.0.0.1:1/shop"),
                ("SSH server", ""),
                ("TLS (", ""),
            ],
        );
        answer(&mut terminal, &REST);
        answer(
            &mut terminal,
            &[
                ("Test it now?", ""),
                ("Change the answers?", ""),
                ("Database (", ""),
                ("SSH server", ""),
                ("Host", ""),
                ("Port [1]", "2"),
                ("Name of the database", ""),
                ("User", ""),
                ("Password for app at 127.0.0.1 (Enter keeps", ""),
                ("TLS (", ""),
            ],
        );
        answer(&mut terminal, &REST);
        answer(
            &mut terminal,
            &[("Test it now?", ""), ("Change the answers?", "n")],
        );
        let text = finish(terminal, columns);
        for expected in ["It didn't work:", "Changed `shop`: port.", "Kept `shop`"] {
            assert!(
                text.replace('\n', " ").contains(expected),
                "{expected}\n{text}"
            );
        }
        assert!(!text.contains("hunter"), "{text}");
        let plain = home.plain("shop");
        assert!(
            plain.contains("port = 2") && plain.contains("hunter2"),
            "{plain}"
        );
    }
}

#[test]
fn leaving_while_changing_the_answers_keeps_the_connection() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 40);
    answer(
        &mut terminal,
        &[
            ("Database (", "postgres://app@127.0.0.1:1/shop"),
            ("SSH server", ""),
            ("Password", ""),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    answer(
        &mut terminal,
        &[("Test it now?", "y"), ("Change the answers?", "y")],
    );
    press(&mut terminal, "Database (", ESC);
    let text = finish(terminal, 40);
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(home.plain("shop").contains("port = 1"));
}

#[test]
fn editing_takes_an_address_too() {
    let home = Home::new("");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nhost = \"db\"\nport = 6000\nuser = \"app\"\n\
         password = \"old-secret\"\ndatabase = \"shop\"",
    ));
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 40);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("SSH server", ""),
            ("Host", "other.example.com:6001"),
            ("Name of the database [shop]", ""),
            ("User [app]", ""),
            // The old password goes to the new host only when the person says so there.
            (
                "Password for app at other.example.com (Enter keeps the old",
                "",
            ),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    let text = finish(terminal, 40);
    assert!(!text.contains("old-secret"), "{text}");
    let plain = home.plain("shop");
    for expected in ["other.example.com", "port = 6001", "old-secret"] {
        assert!(plain.contains(expected), "{expected}\n{plain}");
    }
}

#[test]
fn a_password_in_an_address_stays_with_the_new_server() {
    let home = Home::new("");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nhost = \"db\"\nuser = \"app\"\npassword = \"old-secret\"",
    ));
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
    answer(
        &mut terminal,
        &[
            ("Database (", "postgres://app:new-secret@other/shop"),
            ("SSH server", "jump"),
            ("SSH port", ""),
            ("SSH user", ""),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    finish(terminal, 100);
    let plain = home.plain("shop");
    assert!(
        plain.contains("new-secret") && !plain.contains("old-secret"),
        "{plain}"
    );
}

#[test]
fn the_line_can_be_edited_before_enter() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 40);
    answer(&mut terminal, &[("Database (", ""), ("SSH server", "")]);
    // Home, Delete, End, Backspace, Ctrl-W, Ctrl-U.
    press(
        &mut terminal,
        "Host",
        b"xdb.old\x1b[H\x1b[3~\x1b[F\x7f\x7f\x7fnew\r",
    );
    press(&mut terminal, "Port", b"12\x1545 67\x17\x7f\r");
    press(
        &mut terminal,
        "Name of the database",
        b"sh\x1b[Dop\x1b[Co\r",
    );
    answer(&mut terminal, &[("User", "app")]);
    press(&mut terminal, "Password", b"abX\x7fc\r");
    answer(&mut terminal, &[("TLS (", "")]);
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    finish(terminal, 40);
    let plain = home.plain("shop");
    for expected in [
        "host = \"db.new\"",
        "port = 45",
        // Typed around two letters, with the arrows.
        "database = \"sopho\"",
        "password = \"abc\"",
    ] {
        assert!(plain.contains(expected), "{expected}\n{plain}");
    }
}

/// Whatever ends the line, a password in it doesn't stay on the screen.
#[test]
fn a_typed_password_is_overwritten_also_when_the_person_leaves() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 100);
    press(
        &mut terminal,
        "Database (",
        b"postgres://app:hunter2@db/shop\x1b",
    );
    let (_, seen) = terminal.end();
    let screen = screen(&seen, 100);
    assert!(screen.text.contains("postgres://***"), "{}", screen.text);
    assert!(!screen.text.contains("hunter"), "{}", screen.text);
}

/// Nothing can tell for sure whether a line that is left or refused holds a password, so only
/// its beginning stays.
#[test]
fn a_line_that_is_left_or_refused_keeps_only_its_beginning() {
    let home = Home::new("");
    // At the question for the database, or for the host.
    let cases: [(&[&str], &[u8]); 11] = [
        (&["Host"], b"postgres://app:Hunter2x\x1b"),
        (&["Host"], b"postgres://app:Hunter2x\x03"),
        (&["Host"], b"postgres://app:Hunter2x\x1b[A"),
        (&["Host"], b"postgres://app:Hunter2x\r"),
        (&["Host"], b"jdbc:oracle:thin:app/Hunter2x\x03"),
        (&[], b" jdbc:oracle:thin:app/Hunter2x@tcps://db/s\r"),
        (&["Host"], b"app/Hunter2x@db/s\r"),
        (&[], b"host=db user=a password = Hunter2x\r"),
        (&["Host"], b"app:Hunter2x\x03"),
        (&["Host"], b"app:Hunter2x\r"),
        // An address that is taken, with a secret under another name.
        (&["Host"], b"postgres://db/s?user=a&pass=Hunter2x\r"),
    ];
    for (before, keys) in cases {
        let mut terminal = add(&home, "shop", 100);
        if !before.is_empty() {
            answer(&mut terminal, &[("Database (", ""), ("SSH server", "")]);
        }
        let question = before.first().copied().unwrap_or("Database (");
        press(&mut terminal, question, keys);
        // Whatever comes next, leave there.
        std::thread::sleep(std::time::Duration::from_millis(600));
        terminal.press(ESC);
        std::thread::sleep(std::time::Duration::from_millis(300));
        terminal.press(ESC);
        let (_, seen) = terminal.end();
        let text = screen(&seen, 100).text;
        let typed = String::from_utf8_lossy(keys);
        assert!(!text.contains("Hunter"), "{typed:?}\n{text}");
    }
    // A password at the question for the user is refused, and not said again.
    let mut terminal = add(&home, "shop", 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("SSH server", ""),
            ("Host", "db"),
            ("Port", ""),
            ("Name of the database", ""),
            ("User", "app:Hunter2x@db"),
            ("holds a password", "app"),
        ],
    );
    press(&mut terminal, "Password", ESC);
    let (_, seen) = terminal.end();
    let text = screen(&seen, 100).text;
    assert!(!text.contains("Hunter"), "{text}");
}

#[test]
fn a_window_that_becomes_narrower_leaves_no_password_behind() {
    let home = Home::new("");
    for keys in [&b"\r"[..], ESC] {
        let mut terminal = add(&home, "shop", 100);
        answer(&mut terminal, &[("Database (", ""), ("SSH server", "")]);
        press(
            &mut terminal,
            "Host",
            b"postgres://app:Hunter2x-and-more-of-it",
        );
        terminal.wait_for("more-of-it");
        let at = terminal.seen().len();
        terminal.resize(30);
        terminal.press(b"@db.example.com/shop");
        std::thread::sleep(std::time::Duration::from_millis(300));
        terminal.press(keys);
        std::thread::sleep(std::time::Duration::from_millis(600));
        terminal.press(ESC);
        let (_, seen) = terminal.end();
        let text = reflowed(&seen, at, 100, 30);
        let whole: String = text.lines().collect();
        assert!(
            !whole.contains("Hunter") && !whole.contains("more-of"),
            "{text}"
        );
    }
}

#[test]
fn a_pasted_text_answers_one_question() {
    let home = Home::new("");
    // With bracketed paste, line breaks in a pasted text are nothing.
    let mut terminal = add(&home, "shop", 100);
    press(
        &mut terminal,
        "Database (",
        b"\x1b[200~postgres://app:sec\nret@db.example.com/shop\n\n\n\n\x1b[201~\r",
    );
    answer(&mut terminal, &[("SSH server", ""), ("TLS (", "")]);
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    let text = finish(terminal, 100);
    assert!(
        home.plain("shop").contains("password = \"secret\""),
        "{text}"
    );
    // Without it, what comes at once behind an address doesn't answer the next question.
    let mut terminal = add(&home, "other", 100);
    press(
        &mut terminal,
        "Database (",
        b"postgres://app@db.example.com/shop\n\n\n\n\n\n\n\n\n\n",
    );
    terminal.wait_for("left out");
    press(&mut terminal, "SSH server", ESC);
    let (_, seen) = terminal.end();
    assert!(!seen.contains("Added"), "{seen}");
    // Every way out turns bracketed paste off again.
    for keys in [ESC, CTRL_C] {
        let mut terminal = add(&home, "third", 100);
        press(&mut terminal, "Database (", keys);
        let (_, seen) = terminal.end();
        assert!(
            seen.rfind("\x1b[?2004l") > seen.rfind("\x1b[?2004h"),
            "{seen:?}"
        );
    }
    let mut terminal = add(&home, "third", 100);
    terminal.expect("Database (");
    terminal.send_signal(libc::SIGTERM);
    let (_, seen) = terminal.end();
    assert!(
        seen.rfind("\x1b[?2004l") > seen.rfind("\x1b[?2004h"),
        "{seen:?}"
    );
}

#[test]
fn what_is_seen_as_one_character_is_removed_as_one() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("SSH server", ""),
            ("Host", ""),
            ("Port", ""),
        ],
    );
    // A family of two, a letter with its accent, and Backspace twice.
    let name = "shop\u{1f468}\u{200d}\u{1f469}e\u{301}";
    press(
        &mut terminal,
        "Name of the database",
        format!("{name}\x7f\x7f\r").as_bytes(),
    );
    answer(
        &mut terminal,
        &[("User", "app"), ("Password", ""), ("TLS (", "")],
    );
    answer(&mut terminal, &REST);
    answer(&mut terminal, &[("Test it now?", "n")]);
    finish(terminal, 100);
    assert!(home.plain("shop").contains("database = \"shop\""));
}

#[test]
fn an_address_in_quotes_is_taken_and_one_without_a_user_asks_for_it() {
    let home = Home::new("");
    for (name, address) in [
        ("one", "\"postgres://:secret@db.example.com/shop\""),
        ("two", "jdbc:mysql://db.example.com/shop?password=secret"),
    ] {
        let mut terminal = add(&home, name, 100);
        answer(
            &mut terminal,
            &[
                ("Database (", address),
                ("SSH server", ""),
                ("User", ""),
                ("needs an answer", "app"),
                ("TLS (", ""),
            ],
        );
        answer(&mut terminal, &REST);
        answer(&mut terminal, &[("Test it now?", "n")]);
        let text = finish(terminal, 100);
        assert!(!text.contains("secret"), "{text}");
        let plain = home.plain(name);
        assert!(
            plain.contains("user = \"app\"") && plain.contains("password = \"secret\""),
            "{plain}"
        );
    }
}

#[test]
fn a_long_answer_stays_on_one_line() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 40);
    let host = "a-very-long-name-of-a-server.in-some-department.example.com";
    answer(
        &mut terminal,
        &[("Database (", ""), ("SSH server", ""), ("Host", host)],
    );
    press(&mut terminal, "Port", ESC);
    let (_, seen) = terminal.end();
    let screen = screen(&seen, 40);
    assert_eq!(screen.wrapped, 0, "{}", screen.text);
    assert!(screen.text.contains("example.com"), "{}", screen.text);
}

/// A connection whose login for agents has a password of its own.
fn with_agent_login(home: &Home, name: &str, port: u16, agents: &str) {
    good(&home.add(
        name,
        &format!(
            "kind = \"redis\"\nhost = \"127.0.0.1\"\nport = {port}\nuser = \"querent\"\n\
             password = \"querent\"\nagents = \"{agents}\"\n\
             agent-login = {{ user = \"robot\", password = \"agent-secret\" }}"
        ),
    ));
}

/// With `agents = none` nobody asks for the password of agents at a new server, so it doesn't go
/// there.
#[test]
fn a_login_for_agents_that_see_nothing_does_not_move_to_another_server() {
    let home = Home::new("");
    for (name, host, agents) in [
        ("port", "127.0.0.1:2", "none"),
        ("host", "other.example.com:1", "none"),
        // Set while editing, after the connection had another rule.
        ("rule", "127.0.0.1:2", "schema"),
    ] {
        with_agent_login(&home, name, 1, agents);
        let mut terminal = Terminal::sized(home.command(&["connection", "edit", name]), 100);
        answer(
            &mut terminal,
            &[
                ("Database (", ""),
                ("SSH server", ""),
                ("Host", host),
                ("Number", ""),
                ("User", ""),
                ("Password for querent", ""),
                ("TLS (", ""),
                ("Your own", ""),
                ("AI agents see", "none"),
                ("Production", ""),
                ("Test it now?", "n"),
            ],
        );
        let text = finish(terminal, 100);
        assert!(text.contains("login isn't kept"), "{text}");
        let plain = home.plain(name);
        assert!(!plain.contains("agent-"), "{plain}");
    }
    // At the same server it stays, for when agents may see the connection again.
    with_agent_login(&home, "same", 1, "none");
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "same"]), 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("SSH server", ""),
            ("Host", ""),
            ("Port", ""),
            ("Number", ""),
            ("User", ""),
            ("Password for querent", ""),
            ("TLS (", ""),
            ("Your own", "read-only"),
            ("AI agents see", ""),
            ("Production", ""),
            ("Test it now?", "n"),
        ],
    );
    finish(terminal, 100);
    assert!(home.plain("same").contains("agent-secret"));
}

/// Also `edit --stdin`, for a password that the text doesn't mention.
#[test]
fn a_text_that_names_another_server_leaves_the_password_of_blind_agents() {
    let home = Home::new("");
    with_agent_login(&home, "shop", 1, "none");
    let text = "kind = \"redis\"\nhost = \"127.0.0.1\"\nport = 2\nuser = \"querent\"\n\
                agents = \"none\"\nagent-login = { user = \"robot\" }";
    let said = good(&home.run_with(&["connection", "edit", "shop", "--stdin"], text));
    assert!(said.contains("login isn't kept"), "{said}");
    assert!(!home.plain("shop").contains("agent-secret"));
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_test_does_not_use_a_login_that_agents_cannot_use() {
    let home = Home::new("");
    with_agent_login(&home, "shop", 63799, "none");
    let said = good(&home.run(&["connection", "test", "shop"]));
    assert!(
        said.contains("Connected to `shop`") && !said.contains("AI agents"),
        "{said}"
    );
    // Where agents may see it, their login is tried.
    with_agent_login(&home, "seen", 63799, "schema");
    let said = bad(&home.run(&["connection", "test", "seen"]));
    assert!(said.contains("login for AI agents doesn't work"), "{said}");
}

/// After a test of a changed connection that fails, the old values are offered first.
#[test]
fn a_failed_test_of_a_change_offers_to_put_the_old_values_back() {
    let home = Home::new("");
    let [good_file, other_file] = ["good.db", "other.db"].map(|name| home.path(name));
    fs::write(&good_file, "").unwrap();
    fs::write(&other_file, "").unwrap();
    good(&home.add(
        "shop",
        &format!("kind = \"sqlite\"\ndatabase = \"{}\"", good_file.display()),
    ));
    let original = fs::read(home.path("config/connections/shop.age")).unwrap();
    let missing = home.path("missing.db").display().to_string();
    let change = |answers: &[(&str, &str)]| {
        let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
        answer(
            &mut terminal,
            &[
                ("Database (", ""),
                ("File", &missing),
                ("Your own", ""),
                ("AI agents", ""),
                ("Agents may ask", ""),
                ("Production", ""),
                ("Test it now?", ""),
            ],
        );
        answer(&mut terminal, answers);
        finish(terminal, 100)
    };
    // Enter puts them back, and so does Esc: the file is the one from before.
    let text = change(&[("Put the old values back", "")]);
    assert!(text.contains("`shop` is as it was before."), "{text}");
    assert_eq!(
        fs::read(home.path("config/connections/shop.age")).unwrap(),
        original
    );
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("File", &missing),
            ("Your own", ""),
            ("AI agents", ""),
            ("Agents may ask", ""),
            ("Production", ""),
            ("Test it now?", ""),
        ],
    );
    press(&mut terminal, "[back]", ESC);
    finish(terminal, 100);
    assert_eq!(
        fs::read(home.path("config/connections/shop.age")).unwrap(),
        original
    );
    // Changing the answers, leaving them, and putting back what was there before the change.
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("File", &missing),
            ("Your own", ""),
            ("AI agents", ""),
            ("Agents may ask", ""),
            ("Production", ""),
            ("Test it now?", ""),
            ("[back]", "change"),
        ],
    );
    press(&mut terminal, "Database (", ESC);
    answer(&mut terminal, &[("[back]", "back")]);
    finish(terminal, 100);
    assert_eq!(
        fs::read(home.path("config/connections/shop.age")).unwrap(),
        original
    );
    let text = change(&[("[back]", "keep")]);
    assert!(text.contains("has the new values"), "{text}");
    assert!(home.plain("shop").contains("missing.db"));
    // Changed again after another failed test, until it works.
    let [other, gone] = [other_file, home.path("gone.db")].map(|path| path.display().to_string());
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("File", &gone),
            ("Your own", ""),
            ("AI agents", ""),
            ("Agents may ask", ""),
            ("Production", ""),
            ("Test it now?", ""),
            ("[back]", "change"),
            ("Database (", ""),
            ("File", &other),
            ("Your own", ""),
            ("AI agents", ""),
            ("Agents may ask", ""),
            ("Production", ""),
            ("Test it now?", ""),
        ],
    );
    let text = finish(terminal, 100);
    assert!(text.contains("Connected to `shop`"), "{text}");
}

/// Whatever refuses a line, and whatever is printed about it: what was typed is blanked first.
#[test]
fn a_refused_line_is_blanked_before_anything_is_said_about_it() {
    let home = Home::new("");
    let file = home.path("x.db").display().to_string();
    fs::write(&file, "").unwrap();
    good(&home.add(
        "old",
        &format!("kind = \"sqlite\"\ndatabase = \"{file}\"\noptions = {{ x = \"y\" }}"),
    ));
    // Each command, the answers up to the question, the question, and what is typed there.
    type Case<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)], &'a str, &'a [u8]);
    const PASTED: &[u8] = b"postgres://app:Hunter2x\r";
    const BROKEN: &[u8] = b"postgres://app:Hunter2x\rzz@db/shop\r";
    const NOT_UTF8: &[u8] = b"postgres://app:\xfcHunter2x\r";
    const SERVER: [(&str, &str); 2] = [("Database (", ""), ("SSH server", "")];
    let add: &[&str] = &["connection", "add", "new"];
    let edit: &[&str] = &["connection", "edit", "old"];
    let cases: [Case<'_>; 12] = [
        (edit, &[], "Is all of this right?", PASTED),
        (edit, &[], "Is all of this right?", BROKEN),
        (edit, &[], "Is all of this right?", NOT_UTF8),
        (add, &[], "Database (", BROKEN),
        (add, &[], "Database (", NOT_UTF8),
        (add, &SERVER, "Host", BROKEN),
        (add, &SERVER, "Host", NOT_UTF8),
        (
            add,
            &[("Database (", ""), ("SSH server", ""), ("Host", "")],
            "Port",
            PASTED,
        ),
        (add, &[("Database (", "")], "SSH server", PASTED),
        (add, &[("Database (", "sqlite")], "File", NOT_UTF8),
        (
            add,
            &[("Database (", "sqlite"), ("File", &file)],
            "Your own",
            PASTED,
        ),
        (
            add,
            &[
                ("Database (", "sqlite"),
                ("File", &file),
                ("Your own", ""),
                ("AI agents see", ""),
                ("Agents may ask", ""),
                ("Production", ""),
            ],
            "Test it now?",
            BROKEN,
        ),
    ];
    for (command, before, question, keys) in cases {
        let mut terminal = Terminal::sized(home.command(command), 100);
        answer(&mut terminal, before);
        press(&mut terminal, question, keys);
        std::thread::sleep(std::time::Duration::from_millis(600));
        terminal.press(ESC);
        std::thread::sleep(std::time::Duration::from_millis(300));
        terminal.press(ESC);
        let (_, seen) = terminal.end();
        let text = screen(&seen, 100).text;
        let typed = String::from_utf8_lossy(keys);
        for part in ["Hunter", "zz@"] {
            assert!(!text.contains(part), "{question} {typed:?}\n{text}");
        }
        // The one connection that was added has been removed for the next round.
        home.run(&["connection", "remove", "new", "--yes"]);
    }
}

/// A whole address is no user name, and no name of anything else.
#[test]
fn an_address_is_refused_where_one_value_is_asked_for() {
    let home = Home::new("");
    let mut terminal = add(&home, "shop", 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("SSH server", ""),
            ("Host", "db"),
            ("Port", ""),
            ("Name of the database", "postgres://app:Hunter2x"),
            ("whole address", "shop"),
            ("User", "postgres://app@db/shop"),
            ("whole address", "app"),
        ],
    );
    press(&mut terminal, "Password", ESC);
    let (_, seen) = terminal.end();
    let text = screen(&seen, 100).text;
    assert!(!text.contains("Hunter"), "{text}");
    assert!(!text.contains("app@db"), "{text}");
}

/// Whatever goes wrong while the answers are changed after a failed test, the old values can
/// still be put back.
#[test]
fn an_error_while_changing_the_answers_keeps_the_old_values_at_hand() {
    let home = Home::new("");
    good(&home.add(
        "shop",
        "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 1\ndatabase = \"x\"\nuser = \"app\"\n\
         password = \"the-old-one\"",
    ));
    let original = fs::read(home.path("config/connections/shop.age")).unwrap();
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
    answer(
        &mut terminal,
        &[
            ("Database (", ""),
            ("SSH server", ""),
            ("Host", ""),
            ("Port", "2"),
            ("Name of the database", ""),
            ("User", ""),
            ("Password", "a-wrong-one"),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    answer(
        &mut terminal,
        &[
            ("Test it now?", ""),
            ("[back]", "change"),
            ("Database (", ""),
            ("SSH server", "jump.example.com"),
            ("SSH port", ""),
            ("SSH user", ""),
            ("Host", "/tmp"),
            ("Port", ""),
            ("Name of the database", ""),
            ("User", ""),
            ("Password", ""),
            ("TLS (", ""),
        ],
    );
    answer(&mut terminal, &REST);
    // Refused as a whole, and back at the choices.
    terminal.expect("a Unix socket can't be reached through SSH");
    answer(&mut terminal, &[("[back]", "")]);
    let text = finish(terminal, 100);
    assert!(text.contains("`shop` is as it was before."), "{text}");
    assert_eq!(
        fs::read(home.path("config/connections/shop.age")).unwrap(),
        original
    );
}

/// With a wrong passphrase nothing was tested, so nothing speaks for the old values.
#[test]
fn a_test_that_never_reached_the_database_offers_to_keep_the_new_values() {
    let home = Home::new(PASSPHRASE);
    let [old, new] = ["old.db", "new.db"].map(|name| home.path(name).display().to_string());
    good(&home.add("shop", &format!("kind = \"sqlite\"\ndatabase = \"{old}\"")));
    let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
    answer(
        &mut terminal,
        &[
            ("Passphrase", PASSPHRASE),
            ("Database (", ""),
            ("File", &new),
            ("Your own", ""),
            ("AI agents", ""),
            ("Agents may ask", ""),
            ("Production", ""),
            ("Test it now?", ""),
            ("Passphrase", "wrong"),
            ("Passphrase", "wrong"),
            ("Passphrase", "wrong"),
        ],
    );
    // Enter takes what is offered.
    answer(&mut terminal, &[("[keep]", "")]);
    let text = finish(terminal, 100);
    assert!(text.contains("has the new values"), "{text}");
}

/// The permission to ask for changes goes with the question about it: whoever takes the connection
/// away from agents, or makes it read-only, takes the permission too.
#[test]
fn agents_may_ask_for_changes_only_after_somebody_has_said_so() {
    let home = Home::new("");
    let file = home.path("x.db").display().to_string();
    fs::write(&file, "").unwrap();
    good(&home.add("shop", &format!("kind = \"sqlite\"\ndatabase = \"{file}\"")));
    assert!(!home.plain("shop").contains("agent-changes"));
    let change = |answers: &[(&str, &str)]| {
        let mut terminal = Terminal::sized(home.command(&["connection", "edit", "shop"]), 100);
        answer(&mut terminal, &[("Database (", ""), ("File", "")]);
        answer(&mut terminal, answers);
        answer(&mut terminal, &[("Production", ""), ("Test it now?", "n")]);
        finish(terminal, 100)
    };
    let text = change(&[
        ("Your own", ""),
        ("AI agents see", ""),
        ("Agents may ask", "ask"),
    ]);
    assert!(text.contains("Changed `shop`: agent-changes."), "{text}");
    assert!(home.plain("shop").contains("agent-changes = \"ask\""));
    let shown = good(&home.run(&["connection", "show", "shop"]));
    assert!(shown.contains("agent-changes = \"ask\""), "{shown}");
    for answers in [
        [("Your own", "read-only"), ("AI agents see", "")],
        [("Your own", "read-write"), ("AI agents see", "none")],
    ] {
        good(&home.run_with(
            &["connection", "edit", "shop", "--stdin"],
            &format!("kind = \"sqlite\"\ndatabase = \"{file}\"\nagent-changes = \"ask\""),
        ));
        assert!(home.plain("shop").contains("agent-changes"));
        change(&answers);
        assert!(!home.plain("shop").contains("agent-changes"));
    }
}
