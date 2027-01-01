//! Has the database make a plan in a session of the user, and leaves nothing of it behind.
//!
//! A database can compute parts of a statement while it plans it, and with them functions that
//! write. So a plan gets a transaction that can't write, or one that is undone. A transaction that
//! the user has open stays as it is: there the plan gets a savepoint. `querent explain` does the
//! same in a session of its own, see `explain.rs` there.

use querent_core::{
    Access, Cell, Column, DatabaseKind, Error, ErrorKind, Limits, Row, Session as Database,
    StatementClass, TransactionState,
    catalog::{Catalog, RelationKind},
    plan,
};
use querent_protocol::{
    RpcError, code,
    methods::{ConnectionRules, ExplainResult, PlanKind, PlanResult},
};
use querent_sql::classify;
use tokio_util::sync::CancellationToken;

use crate::{
    results::Collector,
    session::{Ended, run},
};

/// What MySQL and MariaDB answer to a write in a read-only transaction.
const READ_ONLY_TRANSACTION: &str = "1792";

/// Before version 23 Oracle has no sessions that can't write: these are its errors then.
const NO_READ_ONLY_SESSIONS: [&str; 2] = ["ORA-02248", "ORA-02096"];

/// What Oracle answers to a write in such a session.
const READ_ONLY_SESSION: &str = "ORA-28193";

/// How much of a plan an answer has, in bytes. JSON can need six for one, and a message has to stay
/// below 64 MB: after a change was measured, nothing else tells the user that it has run.
const MAX_PLAN: usize = 8 * 1024 * 1024;

/// The statement that shows the plan of another one. `catalog` is needed to measure in MySQL and
/// MariaDB.
pub fn explain(
    kind: DatabaseKind,
    catalog: Option<&Catalog>,
    sql: &str,
    how: PlanKind,
) -> Result<ExplainResult, RpcError> {
    let is_maria = catalog.is_some_and(|catalog| catalog.server.contains("MariaDB"));
    let text = match (how, kind) {
        (PlanKind::Shown, _) => plan::statement(kind, sql),
        (PlanKind::Measured, DatabaseKind::Sqlite) => Err(
            "SQLite can't measure a statement while it runs. `:Querent explain` shows its plan"
                .to_owned(),
        ),
        (PlanKind::Measured, DatabaseKind::Oracle) => Err(
            "Querent can't measure statements of Oracle. `:Querent explain` shows the plan"
                .to_owned(),
        ),
        (PlanKind::Measured, DatabaseKind::Mysql)
            if !is_maria && catalog.is_some_and(|catalog| changes_one_table(sql, catalog)) =>
        {
            Err(
                "MySQL can't measure a change of one table. `:Querent explain` shows its plan"
                    .to_owned(),
            )
        }
        (PlanKind::Measured, _) => plan::measured(kind, sql, is_maria),
    };
    let text = match kind {
        DatabaseKind::Postgres => has_plan(sql).and(text),
        _ => text,
    };
    let text = text.map_err(|problem| RpcError::new(code::INVALID_PARAMS, problem))?;
    let class = match how {
        PlanKind::Shown => StatementClass::Read,
        PlanKind::Measured => classify(sql, kind),
    };
    let doubtful = classify(&text, kind).may_write();
    Ok(ExplainResult {
        text,
        class,
        doubtful,
    })
}

/// Whether this is certainly a change of one table without a query in it. MySQL finds these rows in
/// another way than those of a query, which it can't measure. Of all others only MySQL knows, also of
/// a view, which can have several tables.
fn changes_one_table(sql: &str, catalog: &Catalog) -> bool {
    const OTHERS: [&str; 7] = [
        "select",
        "table",
        "values",
        "with",
        "using",
        "join",
        "straight_join",
    ];
    const MODIFIERS: [&str; 3] = ["low_priority", "quick", "ignore"];
    let words: Vec<String> = sql
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    // In a text these say nothing, and a comment can have any word. Then it is only asked as before.
    let has_comment = ["/*", "--", "#"].iter().any(|one| sql.contains(one));
    if has_comment || words.iter().any(|word| OTHERS.contains(&&**word)) {
        return false;
    }
    let text = sql.to_lowercase();
    let mut relations = catalog.schemas.iter().flat_map(|schema| &schema.relations);
    if relations.any(|it| it.kind == RelationKind::View && text.contains(&it.name.to_lowercase())) {
        return false;
    }
    let mut behind = words.iter().skip(1).map(String::as_str);
    match words.first().map(String::as_str) {
        Some("delete") => behind.find(|word| !MODIFIERS.contains(word)) == Some("from"),
        Some("update") => {
            for part in sql.split_whitespace() {
                if part.eq_ignore_ascii_case("set") {
                    return true;
                } else if part.contains([',', '(']) {
                    return false;
                }
            }
            false
        }
        _ => false,
    }
}

/// Whether PostgreSQL has a plan of this. It calls everything else a mistake in the statement, and
/// an editor would mark that in the file.
fn has_plan(sql: &str) -> Result<(), String> {
    const WORDS: [&str; 10] = [
        "select", "with", "table", "values", "insert", "update", "delete", "merge", "execute",
        "declare",
    ];
    if fills_a_table(sql) {
        return Ok(());
    }
    plan::begins(sql, &WORDS)
}

/// `create table t as select …`, or a materialized view. Of what creates something, only these get
/// rows from a query, and so they have a plan.
fn fills_a_table(sql: &str) -> bool {
    const KINDS: [&str; 5] = ["global", "local", "temporary", "temp", "unlogged"];
    const QUERIES: [&str; 5] = ["select", "with", "table", "values", "execute"];
    let words: Vec<String> = sql
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut behind = words.iter().skip(1).map(String::as_str);
    words.first().is_some_and(|word| word == "create")
        && matches!(
            behind.find(|word| !KINDS.contains(word)),
            Some("table" | "materialized")
        )
        && words
            .windows(2)
            .any(|pair| pair[0] == "as" && QUERIES.contains(&&*pair[1]))
}

/// What runs before and after a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Guard {
    before: &'static [&'static str],
    after: &'static [&'static str],
}

const NONE: Guard = Guard {
    before: &[],
    after: &[],
};

/// For a query in Oracle. It can't be a read-only transaction, because the plan is written into a
/// temporary table.
const READ_ONLY_IN_ORACLE: Guard = Guard {
    before: &["alter session set read_only = true"],
    after: &["alter session set read_only = false"],
};

/// `sql` is the statement itself, without the words that ask for its plan.
fn guard(kind: DatabaseKind, sql: &str, access: Access, transaction: TransactionState) -> Guard {
    let is_read_only = access == Access::ReadOnly;
    let first = plan::first_word(sql);
    let (before, after): (&[&str], &[&str]) = match (kind, transaction) {
        // The database refuses everything now, and says so.
        (_, TransactionState::Failed) => return NONE,
        // After a query, nothing can make the transaction read-write again.
        (DatabaseKind::Postgres, TransactionState::Idle) => {
            (&["begin transaction read only", "select 1"], &["rollback"])
        }
        // It is read-only up to the end of the savepoint.
        (DatabaseKind::Postgres, TransactionState::Open) => (
            &[
                "savepoint querent_plan",
                "set transaction read only",
                "select 1",
            ],
            &[
                "rollback to savepoint querent_plan",
                "release savepoint querent_plan",
            ],
        ),
        // `start transaction` would commit what the user has open.
        (DatabaseKind::Mysql, TransactionState::Open) => (
            &["savepoint querent_plan"],
            &[
                "rollback to savepoint querent_plan",
                "release savepoint querent_plan",
            ],
        ),
        // MySQL and MariaDB refuse the plan of a write in a read-only transaction.
        (DatabaseKind::Mysql, TransactionState::Idle)
            if is_read_only
                || ["select", "table", "values"].contains(&&*first)
                // It can stand in front of a change too.
                || first == "with" && classify(sql, kind) != StatementClass::Write
                || !classify(sql, kind).may_write() =>
        {
            (&["start transaction read only"], &["rollback"])
        }
        (DatabaseKind::Mysql, TransactionState::Idle) => (&["start transaction"], &["rollback"]),
        // Its driver makes the session read-only for each statement.
        (DatabaseKind::Oracle, _) if is_read_only => return NONE,
        (DatabaseKind::Oracle, TransactionState::Open) => (
            &["savepoint querent_plan"],
            &["rollback to savepoint querent_plan"],
        ),
        // Oracle refuses the plan of a change of rows in a read-only session.
        (DatabaseKind::Oracle, TransactionState::Idle)
            if !["select", "with"].contains(&&*first) =>
        {
            (&["set transaction read write"], &["rollback"])
        }
        (DatabaseKind::Oracle, TransactionState::Idle) => return READ_ONLY_IN_ORACLE,
        // SQLite computes nothing of a statement while it plans, and the others have no plans.
        (DatabaseKind::Sqlite | DatabaseKind::Redis | DatabaseKind::Demo, _) => return NONE,
    };
    Guard { before, after }
}

/// Runs the plan of a statement, which is text that [`explain`] has made.
pub async fn show(
    database: &mut dyn Database,
    rules: &ConnectionRules,
    sql: &str,
    limits: Limits,
    cancel: &CancellationToken,
    collector: &mut Collector,
) -> Ended {
    let kind = rules.kind;
    let Some(explained) = plan::explained(kind, sql) else {
        let message = "this isn't the plan of a statement, so nothing was run";
        return Ended::Normally(Err(Error::new(ErrorKind::Unsupported, message)));
    };
    let mut guard = guard(kind, explained, rules.access, database.transaction());
    if guard == READ_ONLY_IN_ORACLE && is_read_only(database, limits, cancel).await {
        // The user has made it so, and it has to stay so.
        guard = NONE;
    }
    let mut problem = None;
    for (at, statement) in guard.before.iter().enumerate() {
        match step(database, statement, limits, cancel).await {
            Ended::Normally(Ok(_)) => {}
            Ended::Normally(Err(error)) => {
                let is_old = error
                    .code
                    .as_deref()
                    .is_some_and(|code| NO_READ_ONLY_SESSIONS.contains(&code));
                if at == 0 {
                    // Nothing has begun that would have to end.
                    guard = NONE;
                }
                if !is_old {
                    problem = Some(Ended::Normally(Err(error)));
                }
                break;
            }
            ended => return ended,
        }
    }
    let mut ended = match problem {
        Some(problem) => problem,
        None => run(database, sql, limits, cancel, collector).await,
    };
    if let Ended::Normally(Err(error)) = &mut ended
        && kind == DatabaseKind::Mysql
        && error.code.as_deref() == Some(READ_ONLY_TRANSACTION)
    {
        error.hint = Some(
            "Querent plans a query in a read-only transaction, because functions can write while \
             they are planned. This one writes or locks something. After `start transaction` the \
             plan is made there, and what comes of it is undone"
                .to_owned(),
        );
    }
    if matches!(ended, Ended::GivenUp) {
        return ended;
    }
    for statement in guard.after {
        // Also after a cancelled plan.
        let never = CancellationToken::new();
        let done = step(database, statement, Limits::default(), &never).await;
        if !matches!(done, Ended::Normally(Ok(_))) {
            return if database.is_lost() {
                ended
            } else {
                Ended::NotUndone
            };
        }
    }
    ended
}

/// Whether a session of Oracle is read-only. Somebody without special rights learns that only from a
/// write that is refused. This one deletes no row from the table that Oracle writes its plans into.
async fn is_read_only(
    database: &mut dyn Database,
    limits: Limits,
    cancel: &CancellationToken,
) -> bool {
    let write = "delete from plan_table where 1 = 0";
    let ended = step(database, write, limits, cancel).await;
    matches!(ended, Ended::Normally(Err(error)) if error.code.as_deref() == Some(READ_ONLY_SESSION))
}

async fn step(
    database: &mut dyn Database,
    sql: &str,
    limits: Limits,
    cancel: &CancellationToken,
) -> Ended {
    run(database, sql, limits, cancel, &mut Collector::default()).await
}

/// The error for a statement that the database should measure and didn't run.
pub fn not_measured(kind: DatabaseKind, sql: &str, rows: &[Row]) -> Option<Error> {
    plan::did_not_run(kind, sql, rows).then(|| {
        // It runs queries in the statement while it plans, with the functions in them.
        let message = "MySQL can't measure this statement. It changed no row itself, but functions \
                       in it may have run. `:Querent explain` shows its plan";
        Error::new(ErrorKind::Unsupported, message)
    })
}

/// What a client shows of an answer with a plan, and whether a part of the plan is missing there.
pub fn answer(
    kind: DatabaseKind,
    how: PlanKind,
    sql: &str,
    columns: &[Column],
    rows: &[Row],
) -> (PlanResult, bool) {
    let mut text = plan::lines(kind, rows).or_else(|| {
        // The one long text of `explain analyze` in MySQL.
        (columns.len() == 1).then(|| {
            let lines = rows.iter().flatten().filter_map(Cell::as_str);
            lines.collect::<Vec<_>>().join("\n")
        })
    });
    let mut is_cut = false;
    if let Some(text) = &mut text {
        is_cut = rows
            .iter()
            .flatten()
            .any(|cell| matches!(cell, Cell::Cut { .. }));
        if text.len() > MAX_PLAN {
            is_cut = true;
            text.truncate(text.floor_char_boundary(MAX_PLAN));
            if let Some(end) = text.rfind('\n') {
                text.truncate(end);
            }
        }
    }
    let note = (how == PlanKind::Measured).then(|| plan::ran(kind, sql, rows).to_owned());
    (PlanResult { text, note }, is_cut)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use querent_core::{AgentAccess, Cancel, Output, Summary, catalog::ObjectPath};
    use tokio::sync::mpsc;

    use super::*;

    /// A database that fails at one statement, and maybe loses its connection with it.
    struct Fails {
        at: &'static str,
        loses: bool,
        ran: Vec<String>,
    }

    struct Nothing;

    #[async_trait]
    impl Cancel for Nothing {
        async fn cancel(&self) -> Result<(), Error> {
            Ok(())
        }
    }

    #[async_trait]
    impl Database for Fails {
        async fn run(
            &mut self,
            sql: &str,
            _: Limits,
            _: mpsc::Sender<Output>,
        ) -> Result<Summary, Error> {
            self.ran.push(sql.to_owned());
            if sql == self.at {
                return Err(Error::new(ErrorKind::Statement, "it failed"));
            }
            Ok(Summary::default())
        }

        fn canceler(&self) -> Arc<dyn Cancel> {
            Arc::new(Nothing)
        }

        fn transaction(&self) -> TransactionState {
            TransactionState::Idle
        }

        fn is_lost(&self) -> bool {
            self.loses && self.ran.last().is_some_and(|sql| sql == self.at)
        }

        async fn catalog(&mut self) -> Result<Catalog, Error> {
            Ok(Catalog::default())
        }

        async fn definition(&mut self, _: &ObjectPath) -> Result<String, Error> {
            Ok(String::new())
        }

        async fn close(self: Box<Self>) {}
    }

    /// The plan of a query in MySQL, where one statement fails, and what has run.
    async fn with_failure(at: &'static str, loses: bool) -> (Ended, Vec<String>) {
        let mut database = Fails {
            at,
            loses,
            ran: Vec::new(),
        };
        let rules = ConnectionRules {
            kind: DatabaseKind::Mysql,
            access: Access::ReadWrite,
            agents: AgentAccess::None,
            production: false,
        };
        let sql = plan::statement(rules.kind, "select 1").unwrap();
        let (cancel, mut collector) = (CancellationToken::new(), Collector::default());
        let limits = Limits::default();
        let ended = show(&mut database, &rules, &sql, limits, &cancel, &mut collector).await;
        (ended, database.ran)
    }

    #[tokio::test]
    async fn a_session_that_cannot_undo_what_a_plan_needed_is_given_up() {
        let (ended, ran) = with_failure("rollback", false).await;
        assert!(matches!(ended, Ended::NotUndone));
        assert_eq!(ran.len(), 3, "{ran:?}");
        // Without a connection, the database undoes it, and what came before still counts.
        let (ended, _) = with_failure("rollback", true).await;
        assert!(matches!(ended, Ended::Normally(Ok(_))));
        // A plan that fails is undone too, and where nothing has begun, nothing ends.
        let (ended, ran) = with_failure("explain format=traditional select 1", false).await;
        assert!(matches!(ended, Ended::Normally(Err(_))));
        assert_eq!(ran.last().unwrap(), "rollback");
        let (ended, ran) = with_failure("start transaction read only", false).await;
        assert!(matches!(ended, Ended::Normally(Err(_))));
        assert_eq!(ran.len(), 1, "{ran:?}");
    }

    #[test]
    fn a_plan_that_is_too_long_for_a_message_is_cut_at_a_line() {
        let line = |length: usize| vec![Cell::Text("x".repeat(length))];
        let shown = |rows: &[Row]| {
            let (kind, sql) = (DatabaseKind::Postgres, "explain (analyze, buffers) delete");
            let (plan, is_cut) = answer(kind, PlanKind::Measured, sql, &[], rows);
            assert_eq!(plan.note.unwrap(), "The statement has run.");
            (plan.text.unwrap(), is_cut)
        };
        let (text, is_cut) = shown(&vec![line(1000); 20]);
        assert_eq!((text.len(), is_cut), (20 * 1001 - 1, false));
        let (text, is_cut) = shown(&vec![line(1_000_000); 20]);
        assert_eq!((text.len(), is_cut), (8 * 1_000_001 - 1, true));
        let (text, is_cut) = shown(&[line(2 * MAX_PLAN)]);
        assert_eq!((text.len(), is_cut), (MAX_PLAN, true));
        let start = "Seq Scan".to_owned();
        let (text, is_cut) = shown(&[vec![Cell::Cut { start, length: 90 }]]);
        assert_eq!((&*text, is_cut), ("Seq Scan", true));
    }

    #[test]
    fn a_transaction_of_the_user_is_never_ended_by_a_plan() {
        let kinds = [
            DatabaseKind::Postgres,
            DatabaseKind::Mysql,
            DatabaseKind::Oracle,
            DatabaseKind::Sqlite,
        ];
        for kind in kinds {
            for sql in ["select 1", "delete from t", "(select f(1))"] {
                for access in [Access::ReadWrite, Access::ReadOnly] {
                    let guard = guard(kind, sql, access, TransactionState::Open);
                    for statement in guard.before.iter().chain(guard.after) {
                        let is_safe = statement.contains("savepoint")
                            || *statement == "select 1"
                            || *statement == "set transaction read only"
                                && guard.before[0].starts_with("savepoint");
                        assert!(is_safe, "{kind} {sql}: {statement}");
                    }
                }
            }
            let failed = guard(
                kind,
                "select 1",
                Access::ReadWrite,
                TransactionState::Failed,
            );
            assert_eq!(failed, NONE);
        }
    }

    #[test]
    fn what_has_no_plan_is_not_called_a_mistake() {
        let explain = |sql| explain(DatabaseKind::Postgres, None, sql, PlanKind::Shown);
        for sql in [
            "(select 1)",
            "TABLE t",
            "merge into t using u on true when matched then delete",
            "create table t as select 1",
            "create materialized view v\nas select 1",
            "CREATE TEMP TABLE t (a, b) AS (VALUES (1, 2))",
        ] {
            assert!(explain(sql).is_ok(), "{sql}");
        }
        for sql in [
            "begin",
            "create table t (id int)",
            "create table t (id int generated always as identity)",
            "create view v as select 1",
            "create function f() returns int language sql as 'select 1'",
            "call f()",
            "explain select 1",
            "vacuum",
        ] {
            let error = explain(sql).unwrap_err();
            assert!(error.message.contains("begins with select"), "{sql}");
        }
    }

    #[test]
    fn a_change_of_one_table_is_not_measured_by_mysql() {
        use querent_core::catalog::{Relation, Schema};

        let catalog = |server: &str| {
            let view = Relation {
                name: "Both".to_owned(),
                kind: RelationKind::View,
                ..Relation::default()
            };
            Catalog {
                server: server.to_owned(),
                schemas: vec![Schema {
                    relations: vec![Relation::default(), view],
                    ..Schema::default()
                }],
                ..Catalog::default()
            }
        };
        let (mysql, mariadb) = (catalog("MySQL 8.4.13"), catalog("MariaDB 11.8.3"));
        let explain =
            |catalog, sql| explain(DatabaseKind::Mysql, Some(catalog), sql, PlanKind::Measured);
        for sql in [
            "delete from t",
            "DELETE QUICK FROM shop.t where id = 1 limit 3",
            "update t set a = 1",
            "update low_priority `t` as x\nSET x.a = 1, b = f(2) where x.id in (1, 2)",
        ] {
            let error = explain(&mysql, sql).unwrap_err();
            assert!(error.message.contains("a change of one table"), "{error}");
            assert!(explain(&mariadb, sql).is_ok(), "{sql}");
        }
        // MySQL measures these, or only it knows.
        for sql in [
            "delete t from t where id = 1",
            "delete from t using t join u on t.id = u.id",
            "delete from t where id in (select id from u)",
            "update t, u set t.a = 1 where t.id = u.id",
            "update t join u using (id) set t.a = 1",
            "update (t, u) set t.a = 1",
            "update t /* set */, u set t.a = 1",
            "update t set a = (select max(a) from u)",
            "with c as (select 1 as id) update t, c set t.a = 1",
            "insert into t set a = 1",
            "replace into t values (1)",
            // A view can have several tables.
            "update both set a = 1",
            "select 1",
        ] {
            assert!(explain(&mysql, sql).is_ok(), "{sql}");
        }
    }

    #[test]
    fn only_a_change_is_planned_where_it_could_write() {
        let first = |kind, sql, access| {
            guard(kind, sql, access, TransactionState::Idle)
                .before
                .first()
                .copied()
        };
        let (free, fixed) = (Access::ReadWrite, Access::ReadOnly);
        let mysql = DatabaseKind::Mysql;
        for (kind, sql, access, expected) in [
            (mysql, "select f(1)", free, "start transaction read only"),
            (mysql, "  (SELECT 1)", free, "start transaction read only"),
            (
                mysql,
                "with a as (select f(1)) select * from a",
                free,
                "start transaction read only",
            ),
            (
                mysql,
                "with a as (select 1 as id) update t, a set t.n = 1 where t.id = a.id",
                free,
                "start transaction",
            ),
            (mysql, "delete from t", free, "start transaction"),
            (mysql, "delete from t", fixed, "start transaction read only"),
            (
                DatabaseKind::Postgres,
                "delete from t",
                free,
                "begin transaction read only",
            ),
            (
                DatabaseKind::Oracle,
                "with a as (select 1 from dual) select * from a",
                free,
                "alter session set read_only = true",
            ),
            (
                DatabaseKind::Oracle,
                "merge into t using u on (1 = 1)",
                free,
                "set transaction read write",
            ),
        ] {
            assert_eq!(first(kind, sql, access), Some(expected), "{kind} {sql}");
        }
        assert_eq!(
            first(DatabaseKind::Oracle, "select 1 from dual", fixed),
            None
        );
        assert_eq!(first(DatabaseKind::Sqlite, "delete from t", free), None);
    }
}
