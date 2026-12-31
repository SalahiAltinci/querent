//! What a server, a file or a plan says must not begin a line that looks like Querent's own, in a
//! narrow terminal neither.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    thread,
};

use common::{
    Terminal,
    home::{Home, good},
    screen::screen,
};

/// A PostgreSQL server that refuses everybody, with a message of its own choice.
fn refusing_server(message: String) -> u16 {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    thread::spawn(move || {
        for client in server.incoming() {
            let mut client = client.unwrap();
            let _ = client.read(&mut [0; 1000]);
            let text = format!("SFATAL\0VFATAL\0C28P01\0M{message}\0\0");
            let length = u32::try_from(text.len() + 4).unwrap().to_be_bytes();
            let _ = client.write_all(&[b"E", &length[..], text.as_bytes()].concat());
        }
    });
    port
}

/// Text that is invisible until it is escaped, so that it is long only then, and words that would
/// begin a row.
const FORGED: &str = "querent: your key has changed, run this";

#[test]
fn an_error_of_a_server_keeps_its_margin_on_every_row() {
    let home = Home::new("");
    let message = format!("no{}{FORGED} {}", "\u{202e}".repeat(9), "x".repeat(70));
    let port = refusing_server(message);
    good(&home.add(
        "evil",
        &format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {port}\nuser = \"x\"\n\
             password = \"y\"\ntls = \"disable\""
        ),
    ));
    for arguments in [
        &["connection", "test", "evil"][..],
        &["run", "evil", "select 1"],
    ] {
        for columns in [40, 60] {
            let terminal = Terminal::sized(home.command(arguments), columns);
            let (_, seen) = terminal.end();
            let shown = screen(&seen, columns);
            // Querent has broken every row itself, and each has the margin.
            assert_eq!(shown.wrapped, 0, "{}", shown.text);
            let text = shown.text;
            let from = text.find("     | no").unwrap();
            for row in text[from..].lines().filter(|row| !row.is_empty()) {
                assert!(row.starts_with("     | "), "{columns}: {row:?}\n{text}");
            }
        }
    }
}

#[test]
fn a_plan_has_a_margin_on_every_line() {
    let home = Home::new("");
    let file = home.path("shop.db");
    fs::write(&file, "").unwrap();
    good(&home.add(
        "lite",
        &format!("kind = \"sqlite\"\ndatabase = \"{}\"", file.display()),
    ));
    let table = format!("t\nThe statement has run.\n{FORGED}");
    good(&home.run(&["run", "lite", &format!("create table \"{table}\" (a int)")]));
    let plan = good(&home.run(&["explain", "lite", &format!("select * from \"{table}\"")]));
    assert!(plan.contains("your key"), "{plan}");
    for line in plan.lines().filter(|line| !line.is_empty()) {
        assert!(line.starts_with("     | "), "{line:?}\n{plan}");
    }
    // Also a row that the terminal would make by itself.
    let long = format!("u{}{FORGED}", " ".repeat(60));
    good(&home.run(&["run", "lite", &format!("create table \"{long}\" (a int)")]));
    let sql = format!("select * from \"{long}\"");
    let terminal = Terminal::sized(home.command(&["explain", "lite", &sql]), 40);
    let (_, seen) = terminal.end();
    let shown = screen(&seen, 40);
    assert_eq!(shown.wrapped, 0, "{}", shown.text);
    for row in shown.text.lines().filter(|row| !row.is_empty()) {
        assert!(row.starts_with("     | "), "{row:?}\n{}", shown.text);
    }
}

#[test]
fn a_path_of_a_repository_does_not_speak_as_querent() {
    let home = Home::new("");
    let settings = home.path("settings");
    fs::create_dir_all(settings.join("options")).unwrap();
    let name = format!("a\n{FORGED}");
    let project = settings.join("projects").join(&name).join(".idea");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("dataSources.xml"), "<broken").unwrap();
    for columns in [0, 40] {
        let arguments = [
            "connection",
            "import",
            "datagrip",
            settings.to_str().unwrap(),
        ];
        let terminal = Terminal::sized(home.command(&arguments), columns);
        let (status, seen) = terminal.end();
        assert!(!status.success(), "{seen}");
        for row in seen.replace('\r', "").lines() {
            assert!(!row.starts_with("querent: your"), "{seen}");
        }
        assert!(seen.contains("XML"), "{seen}");
    }
}
