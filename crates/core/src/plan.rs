//! How to ask each database for the plan of a statement, and what its answer looks like. The engine,
//! the tool `explain` and `querent explain` share this.
//!
//! Every database has a form that runs the statement to measure it, `explain analyze` or
//! `analyze`. Without `--analyze`, the text that somebody else has written must not be able to
//! turn the plain form into that one. PostgreSQL takes its options in parentheses, so nothing
//! behind them can add one. The others read options as words in front of the statement, so only
//! a text that begins with the statement itself is taken: no `analyze`, no `for connection`,
//! no comment that a server could run.

use crate::{Cell, DatabaseKind, Notice, Row};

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

/// What stands in front of a statement to ask for its plan.
const POSTGRES_PLAN: &str = "explain (costs on) ";
const MYSQL_PLAN: &str = "explain format=traditional ";
const SQLITE_PLAN: &str = "explain query plan ";
const ORACLE_PLAN: &str = "explain plan for ";
/// In MySQL, and not in MariaDB.
const MYSQL_MEASURES: &str = "explain analyze ";

/// All that MySQL answers about a change of one table that it was asked to measure, and didn't
/// run.
const NOT_RUN: &str = "-> <not executable by iterator executor>";

/// What to tell somebody who asks for the plan of a command of Redis.
pub const REDIS: &str = "Redis has no query plans: it runs each command as it is written. The \
     documentation of a command says how its time grows with the data, and `memory usage <key>` \
     and `object encoding <key>` tell about a key.";

/// The statement that shows the plan of `sql` without running it, or why there is none.
pub fn statement(kind: DatabaseKind, sql: &str) -> Result<String, String> {
    match kind {
        // With the parentheses, PostgreSQL doesn't accept `analyze` in the statement.
        DatabaseKind::Postgres => Ok(format!("{POSTGRES_PLAN}{sql}")),
        DatabaseKind::Mysql => {
            begins(sql, &MYSQL)?;
            Ok(format!("{MYSQL_PLAN}{sql}"))
        }
        // Not without the check: some pragmas act while SQLite prepares them.
        DatabaseKind::Sqlite => {
            begins(sql, &SQLITE)?;
            Ok(format!("{SQLITE_PLAN}{sql}"))
        }
        DatabaseKind::Oracle => {
            begins(sql, &ORACLE)?;
            Ok(format!("{ORACLE_PLAN}{sql}"))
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
            let form = if maria { "analyze " } else { MYSQL_MEASURES };
            Ok(format!("{form}{sql}"))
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

/// The statement whose plan a text asks for that [`statement`] has made.
pub fn explained(kind: DatabaseKind, text: &str) -> Option<&str> {
    text.strip_prefix(match kind {
        DatabaseKind::Postgres => POSTGRES_PLAN,
        DatabaseKind::Mysql => MYSQL_PLAN,
        DatabaseKind::Sqlite => SQLITE_PLAN,
        DatabaseKind::Oracle => ORACLE_PLAN,
        DatabaseKind::Redis | DatabaseKind::Demo => return None,
    })
}

/// Whether MySQL has answered that it can't measure a statement, which did not run then. `text` is
/// from [`measured`], and `rows` are the answer.
pub fn did_not_run(kind: DatabaseKind, text: &str, rows: &[Row]) -> bool {
    // The words can also be a part of the statement, so only the whole answer counts.
    let mut cells = rows.iter().flatten().filter_map(Cell::as_str);
    kind == DatabaseKind::Mysql
        && text.starts_with(MYSQL_MEASURES)
        && cells.next().is_some_and(|first| first.trim() == NOT_RUN)
        && cells.next().is_none()
}

/// What has become of a statement that was measured, for the user. `text` is from [`measured`], and
/// `rows` are the answer.
pub fn ran(kind: DatabaseKind, text: &str, rows: &[Row]) -> &'static str {
    const RAN: &str = "The statement has run.";
    let sql = text.strip_prefix(MYSQL_MEASURES);
    // MariaDB runs what it measures. MySQL reads what a change would read, and stops there.
    let Some(sql) = sql.filter(|_| kind == DatabaseKind::Mysql) else {
        return RAN;
    };
    let mut cells = rows.iter().flatten().filter_map(Cell::as_str);
    let first = cells.next().map_or("", str::trim);
    if did_not_run(kind, text, rows) {
        "MySQL can only measure queries and changes of several tables. The statement itself did \
         not run, but functions in it may have."
    } else if is_change(sql, first) {
        "MySQL changes no row when it measures a change. Functions that the statement calls may \
         have run."
    } else {
        RAN
    }
}

/// Whether a measured statement of MySQL changes rows, by its words or by what its plan, which
/// begins the answer, says: `with` can stand in front of a change too.
fn is_change(sql: &str, plan: &str) -> bool {
    let changes = ["insert", "replace", "update", "delete"];
    changes.contains(&&*first_word(sql))
        || ["-> Insert", "-> Replace", "-> Update", "-> Delete"]
            .iter()
            .any(|start| plan.starts_with(start))
}

/// The first word of a statement that has no comment in front, in small letters.
pub fn first_word(sql: &str) -> String {
    let start = sql.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
    let word = start.chars().take_while(char::is_ascii_alphabetic);
    word.collect::<String>().to_ascii_lowercase()
}

/// Whether the text begins with one of the words, or with `(`. The error is for the user.
pub fn begins(sql: &str, words: &[&str]) -> Result<(), String> {
    let text = sql.trim_start_matches([' ', '\t', '\r', '\n']);
    let word: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if text.starts_with('(') || words.iter().any(|one| word.eq_ignore_ascii_case(one)) {
        return Ok(());
    }
    let more = if ["--", "/*", "#"].iter().any(|one| text.starts_with(one)) {
        ", with no comment in front of it".to_owned()
    } else if ["explain", "analyze", "analyse"].contains(&&*word.to_ascii_lowercase()) {
        format!(", without `{word}` in front of it")
    } else {
        String::new()
    };
    Err(format!(
        "a plan can only be shown of a statement that begins with {} or `(`{more}",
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
    fn the_statement_is_found_behind_the_words_that_ask_for_its_plan() {
        for kind in KINDS.into_iter().chain([DatabaseKind::Postgres]) {
            let text = statement(kind, "delete from t").unwrap();
            assert_eq!(explained(kind, &text), Some("delete from t"));
            assert_eq!(explained(kind, "delete from t"), None);
        }
        let text = measured(DatabaseKind::Postgres, "delete from t", false).unwrap();
        assert_eq!(explained(DatabaseKind::Postgres, &text), None);
    }

    #[test]
    fn whether_a_measured_statement_has_run_is_told() {
        let said = |kind, sql, maria, answer: &str| {
            let rows = [vec![Cell::Text(answer.to_owned())]];
            ran(kind, &measured(kind, sql, maria).unwrap(), &rows)
        };
        let mysql = DatabaseKind::Mysql;
        for (kind, sql, maria, answer, expected) in [
            (mysql, "select 1", false, "-> Rows fetched", "has run"),
            (mysql, "delete from t", false, NOT_RUN, "did not run"),
            (
                mysql,
                "delete a from a, b",
                false,
                "-> Delete from a",
                "changes no row",
            ),
            (
                mysql,
                "with c as (select 1) delete a from a, c",
                false,
                "-> Delete",
                "changes no row",
            ),
            (mysql, "delete from t", true, "1", "has run"),
            (
                DatabaseKind::Postgres,
                "delete from t",
                false,
                "Delete on t",
                "has run",
            ),
        ] {
            let said = said(kind, sql, maria, answer);
            assert!(said.contains(expected), "{sql}: {said}");
        }
    }

    #[test]
    fn why_a_text_has_no_plan_is_said_as_it_is() {
        let why = |sql| statement(DatabaseKind::Mysql, sql).unwrap_err();
        assert!(why("-- mine\nselect 1").ends_with("no comment in front of it"));
        assert!(why("Explain select 1").ends_with("without `Explain` in front of it"));
        assert!(why("begin").ends_with("or `(`"));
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
