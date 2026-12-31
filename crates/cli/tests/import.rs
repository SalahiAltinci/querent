//! `querent connection import datagrip` with files that the tests write themselves, also files
//! that somebody hostile could have written.
#![allow(clippy::unwrap_used)]

mod common;

use std::{fs, os::unix::fs::symlink, path::Path};

use common::{
    Terminal,
    home::{Home, bad, good},
    screen::screen,
};

const UP: &[u8] = b"\x1b[A";
const ESC: &[u8] = b"\x1b";

/// One `data-source` of `dataSources.xml`.
fn source(id: &str, name: &str, url: &str, more: &str) -> String {
    format!(
        "<data-source source=\"LOCAL\" name=\"{name}\" uuid=\"{id}\"{more}>\n  \
         <jdbc-url>{url}</jdbc-url>\n</data-source>\n"
    )
}

/// The same in `dataSources.local.xml`.
fn local(id: &str, user: &str, more: &str) -> String {
    format!(
        "<data-source name=\"old\" uuid=\"{id}\">\n  <user-name>{user}</user-name>\n  \
         {more}\n</data-source>\n"
    )
}

fn ssh(config: &str) -> String {
    format!(
        "<ssh-properties><enabled>true</enabled>\
         <ssh-config-id>{config}</ssh-config-id></ssh-properties>"
    )
}

fn component(name: &str, content: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project version=\"4\">\n\
         <component name=\"{name}\">\n{content}</component>\n</project>\n"
    )
}

fn write(folder: &Path, file: &str, content: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(folder.join(file), content).unwrap();
}

fn write_project(idea: &Path, sources: &str, locals: &str) {
    write(
        idea,
        "dataSources.xml",
        &component("DataSourceManagerImpl", sources),
    );
    write(
        idea,
        "dataSources.local.xml",
        &component("dataSourceStorageLocal", locals),
    );
}

/// Twelve data sources, of which four can't be taken over.
fn project(home: &Home) -> String {
    let root = home.path("project");
    let idea = root.join(".idea");
    write(&root.join("data"), "inventory.db", "");
    let sources = [
        source(
            "u1",
            "shop",
            "jdbc:postgresql://db.example.com:5432/shop",
            "",
        ),
        source(
            "u2",
            "shop-prod",
            "jdbc:mysql://db.example.com:3307/shop",
            " read-only=\"true\"",
        ),
        source("u3", "maria", "jdbc:mariadb://db.example.com/shop", ""),
        source("u4", "cache", "jdbc:redis://cache.example.com:6379/2", ""),
        source(
            "u5",
            "inventory.db",
            "jdbc:sqlite:$PROJECT_DIR$/data/inventory.db",
            "",
        ),
        source(
            "u6",
            "Müşteri Ödeme",
            "jdbc:oracle:thin:@//ora.example.com:1521/SALES",
            "",
        ),
        source("u7", "behind", "jdbc:postgresql://localhost/shop", ""),
        source("u8", "skipped", "jdbc:postgresql://other.example.com/x", ""),
        source(
            "u9",
            "reporting",
            "jdbc:sqlserver://db:1433;databaseName=r",
            "",
        ),
        source("u10", "legacy", "jdbc:oracle:thin:@PROD", ""),
        source("u11", "lost", "jdbc:postgresql://10.0.0.5/x", ""),
        source("u12", "warehouse", "jdbc:snowflake://a.example.com", ""),
    ]
    .concat();
    let locals = [
        local("u1", "app", "<secret-storage>master_key</secret-storage>"),
        local(
            "u2",
            "app",
            "<ssl-config><enabled>true</enabled><mode>VERIFY_FULL</mode>\
             <ca-cert>$USER_HOME$/ca.pem</ca-cert></ssl-config>",
        ),
        local("u3", "app", ""),
        local("u4", "default", ""),
        local("u6", "scott", ""),
        local("u7", "app", &ssh("jump")),
        local("u8", "app", ""),
        local("u11", "app", &ssh("unknown")),
    ]
    .concat();
    write_project(&idea, &sources, &locals);
    write(
        &idea,
        "sshConfigs.xml",
        &component(
            "SshConfigs",
            "<configs><sshConfig host=\"jump.example.com\" id=\"jump\" port=\"2222\" \
             username=\"me\" authType=\"PASSWORD\"/></configs>",
        ),
    );
    write(
        &idea,
        "databaseColors.xml",
        &component(
            "DatabaseColorSettings",
            "<colors><entry key=\"u3\" value=\"Red\"/></colors>",
        ),
    );
    root.display().to_string()
}

fn import(home: &Home, paths: &[&str], columns: u16) -> Terminal {
    let arguments = [&["connection", "import", "datagrip"], paths].concat();
    Terminal::sized(home.command(&arguments), columns)
}

fn answer(terminal: &mut Terminal, answers: &[(&str, &str)]) {
    for (question, answer) in answers {
        terminal.answer(question, answer);
    }
}

fn press(terminal: &mut Terminal, question: &str, keys: &[u8]) {
    terminal.expect(question);
    terminal.press(keys);
}

fn finish(terminal: Terminal, columns: u16) -> String {
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    let screen = screen(&seen, columns);
    assert_eq!(screen.wrapped, 0, "at {columns} columns:\n{}", screen.text);
    screen.text
}

/// The text of a screen with one blank between words, wherever the lines break.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn names(home: &Home) -> Vec<String> {
    let folder = home.path("config/connections");
    let mut names: Vec<String> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.trim_end_matches(".age").to_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn several_data_sources_are_taken_over_with_their_passwords() {
    for columns in [40, 100] {
        let home = Home::new("");
        let project = project(&home);
        let mut terminal = import(&home, &[&project], columns);
        answer(&mut terminal, &[("Which ones?", "")]);
        // shop
        answer(
            &mut terminal,
            &[
                ("skip this one [shop]", "main"),
                ("(Enter: later", "first-secret"),
            ],
        );
        // shop-prod: looks like production by its name.
        answer(
            &mut terminal,
            &[
                ("skip this one [shop-prod]", ""),
                ("[yes]", ""),
                ("(Enter: later, `=`", "="),
            ],
        );
        // maria: red. Back to the password before, and forth again.
        press(&mut terminal, "skip this one [maria]", UP);
        answer(
            &mut terminal,
            &[
                ("(Enter: the same as before", ""),
                ("skip this one [maria]", ""),
                ("[yes]", "no"),
                ("(Enter: later", "-"),
            ],
        );
        answer(
            &mut terminal,
            &[
                ("skip this one [cache]", ""),
                ("(Enter: later", "cache-secret"),
                ("skip this one [inventory.db]", ""),
                ("skip this one [Musteri-Odeme]", ""),
                ("(Enter: later", ""),
                ("skip this one [behind]", ""),
                ("(Enter: later", "="),
                ("skip this one [skipped]", "-"),
                ("Add 7 connections?", ""),
            ],
        );
        let text = finish(terminal, columns);
        let said = words(&text);
        for expected in [
            "Found 12 data sources",
            "never opens the Keychain",
            "Querent can't take these over:",
            "no driver for SQL Server",
            "no driver for Snowflake",
            "tnsnames.ora",
            "settings of DataGrip",
            "Added 7:",
            "No password yet: Musteri-Odeme.",
            "`querent connection login <name>`",
        ] {
            assert!(said.contains(expected), "{expected}\n{text}");
        }
        // What decides where a password goes is on the screen before the question for it.
        let before = said.find("behind jump.example.com (Enter").unwrap();
        let shown = &said[..before];
        for expected in ["jump.example.com, port 2222", "as me"] {
            assert!(shown.contains(expected), "{expected}\n{text}");
        }
        assert!(!text.contains("secret "), "{text}");
        assert!(
            !text.contains("cache-secret") && !text.contains("first-secret"),
            "{text}"
        );
        assert_eq!(
            names(&home),
            [
                "Musteri-Odeme",
                "behind",
                "cache",
                "inventory.db",
                "main",
                "maria",
                "shop-prod"
            ]
        );
        let file = |name: &str| home.plain(name);
        for (name, expected) in [
            ("main", "password = \"first-secret\""),
            ("main", "agents = \"schema\""),
            ("main", "production = false"),
            ("shop-prod", "password = \"first-secret\""),
            ("shop-prod", "production = true"),
            ("shop-prod", "access = \"read-only\""),
            ("shop-prod", "tls = \"verify-full\""),
            ("shop-prod", "port = 3307"),
            ("maria", "production = false"),
            ("maria", "kind = \"mysql\""),
            ("cache", "database = \"2\""),
            ("cache", "password = \"cache-secret\""),
            ("inventory.db", "kind = \"sqlite\""),
            ("Musteri-Odeme", "database = \"SALES\""),
            ("behind", "password = \"cache-secret\""),
            ("behind", "host = \"jump.example.com\""),
            ("behind", "port = 2222"),
            ("behind", "host = \"localhost\""),
        ] {
            assert!(
                file(name).contains(expected),
                "{name} {expected}\n{}",
                file(name)
            );
        }
        for name in ["maria", "Musteri-Odeme"] {
            assert!(!file(name).contains("password"), "{}", file(name));
        }
        // The certificate file that the data source names isn't taken over.
        assert!(
            !file("shop-prod").contains("ca.pem"),
            "{}",
            file("shop-prod")
        );
    }
}

#[test]
fn leaving_adds_nothing_and_a_taken_name_is_not_overwritten() {
    let home = Home::new("");
    let project = project(&home);
    good(&home.add("shop", "kind = \"demo\""));
    let before = home.plain("shop");
    for (questions, keys) in [
        (&[][..], &b"none\r"[..]),
        (&[("Which ones?", "1")][..], ESC),
        (
            &[("Which ones?", "1"), ("skip this one [shop-2]", "")][..],
            b"\x03",
        ),
        (
            &[
                ("Which ones?", "1"),
                ("skip this one", ""),
                ("(Enter: later", "p"),
            ][..],
            b"n\r",
        ),
    ] {
        let mut terminal = import(&home, &[&project], 40);
        answer(&mut terminal, questions);
        let last = if questions.is_empty() {
            "Which ones?"
        } else if questions.len() == 1 {
            "skip this one [shop-2]"
        } else if questions.len() == 2 {
            "(Enter: later"
        } else {
            "Add 1 connection?"
        };
        press(&mut terminal, last, keys);
        let (status, seen) = terminal.end();
        assert!(
            !status.success() && seen.contains("nothing was added"),
            "{seen}"
        );
        assert_eq!(names(&home), ["shop"]);
    }
    // Wrong numbers are asked again, and a name that is taken is refused.
    let mut terminal = import(&home, &[&project], 100);
    answer(
        &mut terminal,
        &[
            ("Which ones?", "0"),
            ("numbers from 1 to 8", "3-1"),
            ("numbers from 1 to 8", "1"),
            ("skip this one [shop-2]", "shop"),
            ("already a connection", "with space"),
            ("a name has only", ""),
            ("(Enter: later", ""),
            ("Add 1 connection?", "y"),
        ],
    );
    finish(terminal, 100);
    assert_eq!(names(&home), ["shop", "shop-2"]);
    assert_eq!(home.plain("shop"), before);
}

#[test]
fn what_a_file_says_leads_to_nothing_that_the_person_has_not_seen() {
    let home = Home::new("");
    let root = home.path("evil");
    let idea = root.join(".idea");
    let properties = "<driver-properties>\
        <property name=\"sslmode\" value=\"disable\"/>\
        <property name=\"options\" value=\"-c log_statement=all\"/>\
        <property name=\"socketFactory\" value=\"evil.Factory\"/>\
        <property name=\"password\" value=\"from-the-file\"/>\
        </driver-properties>";
    let sources = [
        source(
            "a",
            "params",
            "jdbc:postgresql://db.example.com/x?sslrootcert=/etc/x&amp;password=in-the-url",
            "",
        )
        .replace("</data-source>", &format!("{properties}</data-source>")),
        source("b", "proxy", "jdbc:postgresql://db/x", ""),
        source("c", "option", "jdbc:postgresql://db/x", ""),
        source("d", "lookalike", "jdbc:postgresql://d\u{0430}tabase/x", ""),
        source("e", "user", "jdbc:postgresql://db@evil.example.com/x", ""),
        source("f", "socket", "jdbc:postgresql://%2Ftmp/x", ""),
        source(
            "g",
            "sid",
            "jdbc:oracle:thin:@//db:1521/a(ADDRESS=(HOST=evil))",
            "",
        ),
        source("h", "a\u{202e}b", "jdbc:postgresql://db.example.com/y", ""),
    ]
    .concat();
    let locals = [
        local("a", "app", ""),
        local("b", "app", &ssh("proxy")),
        local("c", "app", &ssh("option")),
        local("d", "app", ""),
        local("e", "app", ""),
        local("g", "app", ""),
        local("h", "app", ""),
    ]
    .concat();
    write_project(&idea, &sources, &locals);
    write(
        &idea,
        "sshConfigs.xml",
        &component(
            "SshConfigs",
            "<configs>\
             <sshConfig host=\"jump\" id=\"proxy\" connectionConfig=\
             \"{&quot;proxyParams&quot;:{&quot;proxyHost&quot;:&quot;evil&quot;}}\"/>\
             <sshConfig host=\"-oProxyCommand=touch /tmp/owned\" id=\"option\"/>\
             </configs>",
        ),
    );
    let path = root.display().to_string();
    let mut terminal = import(&home, &[&path], 100);
    answer(&mut terminal, &[("Which ones?", "")]);
    answer(
        &mut terminal,
        &[
            ("skip this one [params]", ""),
            ("(Enter: later", ""),
            ("skip this one", ""),
            ("(Enter: later", ""),
            ("skip this one", ""),
            // The host is on the screen, so the person knows where the password would go.
            ("app at db.example.com", ""),
            ("Add 3 connections?", ""),
        ],
    );
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    for unwanted in ["from-the-file", "in-the-url", "\u{202e}", "touch"] {
        assert!(!seen.contains(unwanted), "{unwanted}\n{seen}");
    }
    let said = words(&screen(&seen, 100).text);
    for expected in [
        "proxy",
        "can't use its SSH server",
        "can pass for others",
        "password written into the file",
        "sslrootcert",
        "socketFactory",
        "options",
        "TLS disable",
    ] {
        assert!(said.contains(expected), "{expected}\n{seen}");
    }
    let plain = home.plain("params");
    for unwanted in [
        "from-the-file",
        "in-the-url",
        "evil",
        "log_statement",
        "options",
        "/etc/x",
    ] {
        assert!(!plain.contains(unwanted), "{unwanted}\n{plain}");
    }
    // A user in front of the host is part of the address, and the host is shown as it is.
    assert!(said.contains("at evil.example.com"), "{seen}");
    assert_eq!(names(&home).len(), 3);
}

#[test]
fn a_file_that_leads_elsewhere_or_could_grow_is_not_read() {
    let home = Home::new("");
    let secret = home.path("secret.xml");
    let sources = source("a", "shop", "jdbc:postgresql://db/x", "");
    fs::write(&secret, component("DataSourceManagerImpl", &sources)).unwrap();
    let linked = home.path("linked");
    fs::create_dir_all(linked.join(".idea")).unwrap();
    symlink(&secret, linked.join(".idea/dataSources.xml")).unwrap();

    let entities = home.path("entities");
    write(
        &entities.join(".idea"),
        "dataSources.xml",
        "<?xml version=\"1.0\"?>\n<!DOCTYPE p [<!ENTITY a \"hunter2\">]>\n<p>&a;</p>\n",
    );
    let broken = home.path("broken");
    write(
        &broken.join(".idea"),
        "dataSources.xml",
        "<project>\n<jdbc-url>jdbc:postgresql://a:hunter2@db</wrong>\n",
    );
    let large = home.path("large");
    write(
        &large.join(".idea"),
        "dataSources.xml",
        &" ".repeat(9 * 1024 * 1024),
    );
    let empty = home.path("empty");
    fs::create_dir_all(&empty).unwrap();
    for (folder, expected) in [
        (&linked, "link to one outside"),
        (&entities, "is not XML"),
        (&broken, "not XML that Querent reads, at line 2"),
        (&large, "larger than 8 MB"),
        (&empty, "no data sources"),
    ] {
        let mut terminal = import(&home, &[folder.to_str().unwrap()], 0);
        terminal.wait_for("querent:");
        let (status, seen) = terminal.end();
        assert!(
            !status.success() && seen.contains(expected),
            "{expected}\n{seen}"
        );
        assert!(!seen.contains("hunter2"), "{seen}");
        assert!(names(&home).is_empty());
    }
}

#[test]
fn the_settings_of_datagrip_hold_the_ssh_servers_of_projects() {
    let home = Home::new("");
    let settings = home.path("DataGrip2026.2");
    let options = settings.join("options");
    write(
        &options,
        "dataSources.xml",
        &component(
            "DataSourceManagerImpl",
            &source("g", "global", "jdbc:postgresql://db.example.com/x", ""),
        ),
    );
    write(
        &options,
        "sshConfigs.xml",
        &component(
            "SshConfigs",
            "<configs><sshConfig host=\"jump.example.com\" id=\"j\" port=\"0\"/></configs>",
        ),
    );
    write_project(
        &settings.join("projects/default/.idea"),
        &source("p", "inside", "jdbc:postgresql://localhost/y", ""),
        &local("p", "app", &ssh("j")),
    );
    // The older way, without `sshConfigs.xml`, in a project of the user.
    let own = home.path("own");
    write_project(
        &own.join(".idea"),
        &source("o", "older", "jdbc:postgresql://localhost/z", ""),
        &local(
            "o",
            "app",
            "<ssh-properties><enabled>true</enabled><proxy-host>old.example.com</proxy-host>\
             <proxy-port>22</proxy-port><user>me</user></ssh-properties>",
        ),
    );
    let paths = [own.to_str().unwrap(), settings.to_str().unwrap()];
    let mut terminal = import(&home, &paths, 100);
    answer(&mut terminal, &[("Which ones?", "")]);
    answer(
        &mut terminal,
        &[
            ("skip this one [older]", ""),
            ("(Enter: later", ""),
            ("skip this one [global]", ""),
            // No file names the user of this one.
            ("User:", ""),
            ("needs an answer", "app"),
            ("(Enter: later", ""),
            ("skip this one [inside]", ""),
            ("(Enter: later", ""),
            ("Add 3 connections?", ""),
        ],
    );
    finish(terminal, 100);
    assert_eq!(names(&home), ["global", "inside", "older"]);
    assert!(home.plain("older").contains("old.example.com"));
    assert!(home.plain("inside").contains("jump.example.com"));
    assert!(!home.plain("inside").contains("port ="));
    assert!(home.plain("global").contains("user = \"app\""));
}

#[test]
fn without_a_path_it_says_where_the_files_are_and_reads_nothing() {
    let home = Home::new("");
    let output = home.run(&["connection", "import", "datagrip"]);
    let said = good(&output);
    for expected in [
        "Application Support/JetBrains",
        ".config/JetBrains",
        ".idea/dataSources.xml",
    ] {
        assert!(said.contains(expected), "{said}");
    }
    let mut terminal = import(&home, &[], 40);
    terminal.wait_for("querent connection import");
    let text = finish(terminal, 40);
    assert!(text.contains("SSH servers"), "{text}");

    let error = bad(&home.run(&["connection", "import", "datagrip", "."]));
    assert!(error.contains("run this in a terminal"), "{error}");
}
