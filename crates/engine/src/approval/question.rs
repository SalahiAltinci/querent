//! What the user reads about a request: the login, and the few words in the window of the system.
//! No program can change that window, also not one that controls the user's editor or terminal. So
//! what matters most stands in it, and first what the agent hasn't written.

use querent_core::{DatabaseKind, Profile};
use querent_protocol::methods::ChangeStatement;
use querent_sql::{first_words, on_one_line};
use serde_json::Value;

/// Goes on from "querent is trying to", as every question.
pub const HARMLESS: &str = "show you this window once. Nothing runs after it";

/// Characters of the first statement, and of the list of what follows.
const BEGINNING: usize = 90;
const FOLLOWING: usize = 60;

/// The words of Querent first, then the beginning of what the agent has written.
pub fn question(connection: &str, profile: &Profile, statements: &[ChangeStatement]) -> String {
    let kind = profile.kind;
    let production = if profile.production {
        "PRODUCTION "
    } else {
        ""
    };
    let count = match statements.len() {
        1 => "1 statement".to_owned(),
        count => format!("{count} statements"),
    };
    let (first, rest) = match statements {
        [first, rest @ ..] => (beginning(&first.text, kind), rest),
        [] => (String::new(), statements),
    };
    let mut names: Vec<String> = Vec::new();
    for one in rest {
        let name = match first_words(&one.text, kind) {
            name if name.is_empty() => "something else".to_owned(),
            name => name,
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    // In front of the first statement, whose text could look like the end of the sentence.
    let mut notes = Vec::new();
    if statements.iter().any(|one| one.every_row) {
        notes.push("EVERY ROW of a table".to_owned());
    }
    if !names.is_empty() {
        let names = cut(&names.join(", "), FOLLOWING);
        notes.push(format!("later ones: {names}"));
    }
    let notes = match notes.is_empty() {
        true => String::new(),
        false => format!(" ({})", notes.join("; ")),
    };
    format!(
        "change the {production}database \u{201c}{connection}\u{201d} for an AI agent, with \
         {count}{notes}. It begins: {first}"
    )
}

/// Only letters that everybody can tell apart: nothing invisible, nothing that turns the direction
/// around, and no letters of other scripts that look like Latin ones.
fn beginning(statement: &str, kind: DatabaseKind) -> String {
    let is_plain = |c: char| c.is_ascii_graphic() || c == ' ' || c.is_alphabetic() && c < '\u{250}';
    let line = on_one_line(statement, kind);
    let line: String = line
        .chars()
        .map(|c| if is_plain(c) { c } else { '?' })
        .collect();
    cut(&line, BEGINNING)
}

fn cut(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// With which user the statements run, and where.
pub fn login(profile: &Profile) -> String {
    let database = profile.database.as_deref();
    let Some(host) = &profile.host else {
        return match database {
            Some(file) => format!("the file {file}"),
            None => format!("the {} database", profile.kind),
        };
    };
    let user = profile.user.as_deref().unwrap_or("no user");
    let port = profile.port.or(profile.kind.default_port());
    let port = port.map_or(String::new(), |port| format!(":{port}"));
    let database = database.map_or(String::new(), |name| format!(", database {name}"));
    let via = profile.ssh.as_ref();
    let via = via.map_or(String::new(), |ssh| format!(", through {}", ssh.host));
    format!("{user} at {host}{port}{database}{via}")
}

/// How many rows a change will touch by its plan, from the JSON of PostgreSQL. The step that
/// writes has no number of its own, the one below it has.
pub fn rows_of_plan(plan: &str) -> Option<u64> {
    let plan: Value = serde_json::from_str(plan).ok()?;
    let mut step = plan.get(0)?.get("Plan")?;
    if step.get("Node Type")? == "ModifyTable" {
        let below = step.get("Plans")?.as_array()?;
        // Others compute a value or a `with`.
        let is_source = |step: &&Value| {
            step.get("Parent Relationship")
                .is_some_and(|name| name == "Outer")
        };
        step = below.iter().find(is_source)?;
    }
    step.get("Plan Rows")?.as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::statements;

    fn of(sql: &str, production: bool) -> String {
        let profile = Profile {
            production,
            ..Profile::new(DatabaseKind::Postgres)
        };
        question(
            "shop",
            &profile,
            &statements(sql, DatabaseKind::Postgres).unwrap(),
        )
    }

    #[test]
    fn the_window_names_what_matters_before_the_words_of_the_agent() {
        assert_eq!(
            of("update orders set status = 1 where id = 2", false),
            "change the database “shop” for an AI agent, with 1 statement. It begins: update \
             orders set status = 1 where id = 2"
        );
        let long = "insert into log values (1); delete from orders; drop table a; drop table b";
        assert_eq!(
            of(long, true),
            "change the PRODUCTION database “shop” for an AI agent, with 4 statements (EVERY \
             ROW of a table; later ones: delete, drop table). It begins: insert into log values (1)"
        );
    }

    #[test]
    fn a_statement_cannot_make_the_window_say_something_else() {
        for sql in [
            "update a set b = 'x\u{202e}y'",
            "update a set b = '\n\n\n\n\n\nquerent is up to date'",
            "/* harmless */ delete /* harmless */ from a",
            // Cyrillic letters that look like Latin ones.
            "update \u{430} set b = 1",
            &format!("update a set b = '{}'", "x".repeat(5000)),
        ] {
            let text = of(sql, true);
            assert!(text.starts_with("change the PRODUCTION database “shop” for"));
            assert!(text.chars().count() < 250, "{text}");
            assert!(!text.contains('\n') && !text.contains("harmless"), "{text}");
            let plain = |c: char| c.is_ascii() || "“”…".contains(c);
            assert!(text.chars().all(plain), "{text}");
        }
    }

    #[test]
    fn the_expected_rows_are_those_of_the_step_below_the_change() {
        let plan = r#"[{"Plan": {"Node Type": "ModifyTable", "Plan Rows": 0, "Plans": [
            {"Node Type": "Result", "Parent Relationship": "InitPlan", "Plan Rows": 1},
            {"Node Type": "Seq Scan", "Parent Relationship": "Outer", "Plan Rows": 42}]}}]"#;
        assert_eq!(rows_of_plan(plan), Some(42));
        assert_eq!(rows_of_plan("[]"), None);
        assert_eq!(rows_of_plan("x"), None);
    }
}
