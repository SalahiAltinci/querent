//! How to ask each database for the plan of a statement, and what its answer looks like. The
//! tool `explain` and `querent explain` share this.
//!
//! Every database has a form that runs the statement to measure it, `explain analyze` or
//! `analyze`. Without `--analyze`, the text that somebody else has written must not be able to
//! turn the plain form into that one. PostgreSQL takes its options in parentheses, so nothing
//! behind them can add one. The others read options as words in front of the statement, so only
//! a text that begins with the statement itself is taken: no `analyze`, no `for connection`,
//! no comment that a server could run.

use querent_core::{Cell, DatabaseKind, Notice, Row};

/// MySQL, MariaDB, SQLite and Oracle: the words that a statement can begin with here. Behind
/// `(` there can only be a query.
const MYSQL: [&str; 7] = [
    "select", "with", "insert", "update", "delete", "replace", "table",
];
/// `analyze table` in MariaDB is maintenance of a table, so `table` is not among them.
const MYSQL_MEASURED: [&str; 6] = ["select", "with", "insert", "update", "delete", "replace"];
const SQLITE: [&str; 7] = [
    "select", "with", "insert", "update", "delete", "replace", "values",
];
const ORACLE: [&str; 6] = ["select", "with", "insert", "update", "delete", "merge"];

/// What to tell somebody who asks for the plan of a command of Redis.
pub const REDIS: &str = "Redis has no query plans: it runs each command as it is written. The \
     documentation of a command says how its time grows with the data, and `memory usage <key>` \
     and `object encoding <key>` tell about a key.";

/// The statement that shows the plan of `sql` without running it, or why there is none.
pub fn statement(kind: DatabaseKind, sql: &str) -> Result<String, String> {
    match kind {
        // With the parentheses, PostgreSQL doesn't accept `analyze` in the statement.
        DatabaseKind::Postgres => Ok(format!("explain (costs on) {sql}")),
        DatabaseKind::Mysql => {
            begins(sql, &MYSQL)?;
            Ok(format!("explain format=traditional {sql}"))
        }
        // Not without the check: some pragmas act while SQLite prepares them.
        DatabaseKind::Sqlite => {
            begins(sql, &SQLITE)?;
            Ok(format!("explain query plan {sql}"))
        }
        DatabaseKind::Oracle => {
            begins(sql, &ORACLE)?;
            Ok(format!("explain plan for {sql}"))
        }
        DatabaseKind::Redis => Err(REDIS.to_owned()),
        DatabaseKind::Demo => Err("the demo database has no query plans".to_owned()),
    }
}

/// The statement that runs `sql` and shows what that took. `maria` says that the server is
/// MariaDB, which spells it another way than MySQL.
pub fn measured(kind: DatabaseKind, sql: &str, maria: bool) -> Result<String, String> {
    match kind {
        DatabaseKind::Postgres => Ok(format!("explain (analyze, buffers) {sql}")),
        DatabaseKind::Mysql => {
            begins(sql, &MYSQL_MEASURED)?;
            let form = if maria { "analyze" } else { "explain analyze" };
            Ok(format!("{form} {sql}"))
        }
        DatabaseKind::Sqlite => Err("SQLite can't measure a statement while it runs. Leave out \
             --analyze for its plan, and `querent run` runs it"
            .to_owned()),
        DatabaseKind::Oracle => Err("Querent can't measure statements of Oracle. Leave out \
             --analyze for the plan"
            .to_owned()),
        DatabaseKind::Redis | DatabaseKind::Demo => statement(kind, sql),
    }
}

/// Whether the text begins with one of the words, or with `(`.
fn begins(sql: &str, words: &[&str]) -> Result<(), String> {
    let text = sql.trim_start_matches([' ', '\t', '\r', '\n']);
    let word: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if text.starts_with('(') || words.iter().any(|one| word.eq_ignore_ascii_case(one)) {
        return Ok(());
    }
    Err(format!(
        "a plan can only be shown of a statement that begins with {} or `(`, with no comment or \
         `explain` in front of it",
        words.join(", ")
    ))
}

/// What the database says about a plan, without the note in which MySQL repeats the whole
/// statement as it has understood it.
pub fn remarks(mut notices: Vec<Notice>) -> Vec<Notice> {
    notices.retain(|notice| !notice.message.starts_with("/* select#"));
    notices
}

/// The plan as lines of text, for the databases that answer with one. `None` for MySQL and
/// MariaDB, whose plan is a table.
pub fn lines(kind: DatabaseKind, rows: &[Row]) -> Option<String> {
    let text = |cell: &Cell| cell.as_str().unwrap_or_default().to_owned();
    match kind {
        DatabaseKind::Mysql => None,
        // `id`, `parent`, `notused` and `detail`: a tree, written as `sqlite3` draws it.
        DatabaseKind::Sqlite => {
            let mut depths: Vec<(String, usize)> = Vec::new();
            let lines = rows.iter().map(|row| {
                let [id, parent, _, detail] = &row[..] else {
                    return row.iter().map(text).collect::<Vec<_>>().join(" ");
                };
                let parent = text(parent);
                let depth = depths
                    .iter()
                    .rev()
                    .find(|(id, _)| *id == parent)
                    .map_or(0, |(_, depth)| depth + 1);
                depths.push((text(id), depth));
                format!("{}{}", "  ".repeat(depth), text(detail))
            });
            Some(lines.collect::<Vec<_>>().join("\n"))
        }
        _ => {
            let lines = rows.iter().flatten().map(text);
            Some(lines.collect::<Vec<_>>().join("\n"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [DatabaseKind; 3] = [
        DatabaseKind::Mysql,
        DatabaseKind::Sqlite,
        DatabaseKind::Oracle,
    ];

    #[test]
    fn a_text_cannot_turn_a_plan_into_a_run() {
        for kind in KINDS {
            for sql in [
                "analyze select 1",
                "ANALYZE FORMAT=JSON delete from t",
                "analyse select 1",
                "/*!analyze*/ select 1",
                "/*M!100000 analyze */ select 1",
                "-- a comment\nanalyze select 1",
                "# a comment\nanalyze select 1",
                "format=tree analyze select 1",
                "for connection 5",
                "into @x select 1",
                "explain analyze select 1",
                "pragma journal_mode = delete",
                "\u{a0}analyze select 1",
                "\u{b}analyze select 1",
                "selectx",
                "",
            ] {
                assert!(statement(kind, sql).is_err(), "{kind} {sql:?}");
                assert!(measured(kind, sql, true).is_err(), "{kind} {sql:?}");
            }
        }
        // Only PostgreSQL takes anything: behind its parentheses, `analyze` is no option.
        let plan = statement(DatabaseKind::Postgres, "analyze select 1").unwrap();
        assert_eq!(plan, "explain (costs on) analyze select 1");
    }

    #[test]
    fn statements_get_the_form_of_their_database() {
        let of = |kind, sql| statement(kind, sql).unwrap();
        assert_eq!(
            of(DatabaseKind::Mysql, "  SELECT 1"),
            "explain format=traditional   SELECT 1"
        );
        assert_eq!(
            of(DatabaseKind::Sqlite, "(select 1)"),
            "explain query plan (select 1)"
        );
        assert_eq!(
            of(DatabaseKind::Oracle, "merge into t using u on (1 = 1)"),
            "explain plan for merge into t using u on (1 = 1)"
        );
        assert!(statement(DatabaseKind::Redis, "get a").is_err());
        let mariadb = measured(DatabaseKind::Mysql, "select 1", true).unwrap();
        assert_eq!(mariadb, "analyze select 1");
        let mysql = measured(DatabaseKind::Mysql, "select 1", false).unwrap();
        assert_eq!(mysql, "explain analyze select 1");
        // In MariaDB, `analyze table t` is something else.
        assert!(measured(DatabaseKind::Mysql, "table t", true).is_err());
        assert!(measured(DatabaseKind::Sqlite, "select 1", false).is_err());
    }

    #[test]
    fn the_plan_of_sqlite_is_drawn_as_a_tree() {
        let row = |id: &str, parent: &str, detail: &str| {
            [id, parent, "0", detail]
                .map(|text| Cell::Text(text.to_owned()))
                .to_vec()
        };
        let rows = [
            row("3", "0", "SCAN t"),
            row("7", "3", "LIST SUBQUERY"),
            row("9", "7", "SCAN u"),
            row("12", "0", "USE TEMP B-TREE"),
        ];
        assert_eq!(
            lines(DatabaseKind::Sqlite, &rows).unwrap(),
            "SCAN t\n  LIST SUBQUERY\n    SCAN u\nUSE TEMP B-TREE"
        );
    }
}
