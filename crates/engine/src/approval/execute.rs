//! Runs what the user has approved: all statements in one transaction, as far as the database can
//! do that. What it says about the outcome is certain, or it says that nobody knows. A wrong
//! "nothing is saved" would make an agent do everything twice.

use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use querent_core::{
    DatabaseKind, Error, ErrorKind, Limits, Notice, Session, StatementClass, TransactionState,
};
use querent_protocol::methods::{ChangeOutcome, ChangeResult, ChangeStatement, Undo};
use querent_sql::{first_words, may_commit};
use tokio_util::sync::CancellationToken;

use crate::{
    results::Collector,
    session::{self, Ended},
};

/// What MySQL and MariaDB warn about after a rollback: a table without transactions was changed.
const NOT_ROLLED_BACK: &str = "1196";

/// What is undone when one of these statements fails. The user is told before they agree.
pub fn undo(statements: &[ChangeStatement], kind: DatabaseKind) -> Undo {
    if kind == DatabaseKind::Redis {
        Undo::Nothing
    } else if statements.iter().any(|one| is_loose(one, kind)) {
        Undo::Partly
    } else {
        Undo::All
    }
}

/// Whether nothing but our own `commit` can end a transaction for good.
fn is_strict(kind: DatabaseKind) -> bool {
    matches!(
        kind,
        DatabaseKind::Postgres | DatabaseKind::Sqlite | DatabaseKind::Demo
    )
}

/// Whether a statement could save what was before it, or undo it, by itself.
fn is_loose(statement: &ChangeStatement, kind: DatabaseKind) -> bool {
    !is_strict(kind)
        && may_commit(&statement.text, kind)
        && first_words(&statement.text, kind) != "replace"
}

/// Whether a loose statement is one that saves what was before it, and does nothing else to the
/// transaction. A procedure can also undo it.
fn saves(statement: &ChangeStatement, kind: DatabaseKind) -> bool {
    statement.class == StatementClass::Schema || first_words(&statement.text, kind) == "truncate"
}

fn begin(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::Mysql => "start transaction",
        DatabaseKind::Oracle => "set transaction read write",
        DatabaseKind::Redis => "multi",
        DatabaseKind::Postgres | DatabaseKind::Sqlite | DatabaseKind::Demo => "begin",
    }
}

struct Failure {
    error: Box<Error>,
    /// Nobody will hear how the statement has ended.
    is_lost: bool,
}

struct Runner<'a> {
    database: &'a mut dyn Session,
    kind: DatabaseKind,
    statements: &'a [ChangeStatement],
    affected: Vec<Option<u64>>,
    notices: Vec<Notice>,
}

/// Runs the statements once. `stop` ends the one that is running, but never the commit.
pub async fn execute(
    database: &mut dyn Session,
    kind: DatabaseKind,
    statements: &[ChangeStatement],
    stop: &CancellationToken,
) -> ChangeResult {
    let mut runner = Runner {
        database,
        kind,
        statements,
        affected: Vec::new(),
        notices: Vec::new(),
    };
    let work = async {
        match kind {
            DatabaseKind::Redis => runner.run_commands(stop).await,
            _ => runner.run_statements(stop).await,
        }
    };
    let ended = AssertUnwindSafe(work).catch_unwind().await;
    let mut result = ended.unwrap_or_else(|_| {
        result(
            ChangeOutcome::Unknown,
            "A part of the engine crashed. Nobody knows what is saved.",
        )
    });
    if result.outcome == ChangeOutcome::Done {
        result.affected = runner.affected;
    }
    result.notices = runner.notices;
    result
}

pub fn result(outcome: ChangeOutcome, message: impl Into<String>) -> ChangeResult {
    ChangeResult {
        outcome,
        message: message.into(),
        affected: Vec::new(),
        error: None,
        failed: None,
        notices: Vec::new(),
    }
}

impl Runner<'_> {
    /// Runs one statement and throws its rows away.
    async fn one(&mut self, sql: &str, stop: &CancellationToken) -> Result<Option<u64>, Failure> {
        let limits = Limits {
            rows: 1,
            cell: 1,
            time: None,
            may_write: true,
        };
        let mut collector = Collector::default();
        let ended = session::run(self.database, sql, limits, stop, &mut collector).await;
        self.notices.extend(collector.take_notices());
        match ended {
            Ended::Normally(Ok(summary)) => Ok(summary.affected),
            Ended::Normally(Err(error)) => Err(Failure {
                is_lost: self.database.is_lost()
                    || matches!(error.kind, ErrorKind::Lost | ErrorKind::Internal),
                error: Box::new(error),
            }),
            Ended::GivenUp => Err(Failure {
                error: Box::new(Error::new(
                    ErrorKind::Lost,
                    "the statement did not react to cancelling, so its connection was dropped",
                )),
                is_lost: true,
            }),
        }
    }

    fn is_idle(&self) -> bool {
        self.database.transaction() == TransactionState::Idle
    }

    async fn run_statements(&mut self, stop: &CancellationToken) -> ChangeResult {
        let never = CancellationToken::new();
        let count = self.statements.len();
        // How many of the first statements the database has certainly saved by itself.
        let mut saved = 0;
        // Something may have been saved, or undone, that this can't know about.
        let mut may_be_saved = false;
        let mut may_be_undone = false;
        let statements = self.statements;
        for (number, statement) in statements.iter().enumerate() {
            let is_loose = is_loose(statement, self.kind);
            let ran = if stop.is_cancelled() {
                Err((Failure::stopped(), false))
            } else if self.is_idle()
                && let Err(failure) = self.one(begin(self.kind), stop).await
            {
                Err((failure, false))
            } else {
                let ran = self.one(&statement.text, stop).await;
                ran.map_err(|failure| (failure, is_loose))
            };
            match ran {
                Ok(affected) => {
                    self.affected.push(affected);
                    let has_ended = self.is_idle();
                    if has_ended && is_loose && saves(statement, self.kind) {
                        saved = number + 1;
                    } else if has_ended || is_loose && !saves(statement, self.kind) {
                        may_be_saved = true;
                        // There is nothing before the first one.
                        may_be_undone |= number > saved;
                    }
                }
                Err((failure, may_have_saved)) => {
                    let mut left = Left {
                        saved,
                        is_unknown: may_be_saved,
                    };
                    let is_schema = statement.class == StatementClass::Schema;
                    if may_have_saved {
                        let code = failure.error.code.as_deref().unwrap_or_default();
                        if self.kind == DatabaseKind::Oracle
                            && is_schema
                            && failure.error.kind == ErrorKind::Statement
                            && !code.starts_with("ORA-")
                        {
                            // It was created, and has mistakes in its code.
                            left.saved = number + 1;
                        } else if failure.is_lost || number > saved || !saves(statement, self.kind)
                        {
                            left.is_unknown = true;
                        }
                    }
                    left.is_unknown |= !failure.is_lost && self.roll_back().await;
                    return self.failed(number, failure, &left);
                }
            }
        }
        if self.is_idle() {
            if is_strict(self.kind) {
                // Nothing that is let through does this, so nobody knows what it has done.
                return result(
                    ChangeOutcome::Unknown,
                    "The statements ran, but one of them has ended the transaction by itself. \
                     Nobody knows what is saved.",
                );
            }
        } else if let Err(failure) = self.one("commit", &never).await {
            if failure.is_lost {
                let mut result = result(
                    ChangeOutcome::Unknown,
                    "The connection broke while the changes were being saved. Nobody knows \
                     whether they are.",
                );
                result.error = Some(*failure.error);
                return result;
            }
            let left = Left {
                saved,
                is_unknown: self.roll_back().await || may_be_saved,
            };
            return self.not_saved(failure, &left);
        }
        if may_be_undone {
            return result(
                ChangeOutcome::Unknown,
                "All statements ran. But one of them can end a transaction by itself, as a \
                 procedure can, so nobody knows whether what was before it is saved.",
            );
        }
        result(
            ChangeOutcome::Done,
            if count == 1 {
                "The statement ran, and what it changed is saved.".to_owned()
            } else {
                format!("All {count} statements ran, and what they changed is saved.")
            },
        )
    }

    /// True when the server says that something can't be undone.
    async fn roll_back(&mut self) -> bool {
        if self.is_idle() {
            return false;
        }
        let before = self.notices.len();
        // If it fails, the connection ends right after this, and with it the transaction.
        let _ = self.one("rollback", &CancellationToken::new()).await;
        let mut new = self.notices[before..].iter();
        new.any(|notice| notice.code.as_deref() == Some(NOT_ROLLED_BACK))
    }

    fn failed(&self, number: usize, failure: Failure, left: &Left) -> ChangeResult {
        let count = self.statements.len();
        let what = match count {
            1 => "The statement".to_owned(),
            _ => format!("Statement {} of {count}", number + 1),
        };
        let how = match failure.error.kind {
            ErrorKind::Cancelled => "was stopped",
            _ => "failed",
        };
        let (outcome, rest) = left.describe(count);
        ChangeResult {
            failed: Some(number),
            error: Some(*failure.error),
            ..result(outcome, format!("{what} {how}. {rest}"))
        }
    }

    fn not_saved(&self, failure: Failure, left: &Left) -> ChangeResult {
        let (outcome, rest) = left.describe(self.statements.len());
        ChangeResult {
            error: Some(*failure.error),
            ..result(
                outcome,
                format!("Everything ran, but the database refused to save it. {rest}"),
            )
        }
    }

    /// Redis runs several commands without another one in between, and undoes nothing.
    async fn run_commands(&mut self, stop: &CancellationToken) -> ChangeResult {
        let never = CancellationToken::new();
        if let [command] = self.statements {
            return match self.one(&command.text, stop).await {
                Ok(affected) => {
                    self.affected.push(affected);
                    result(ChangeOutcome::Done, "The command ran.")
                }
                Err(failure) => {
                    let left = Left {
                        saved: 0,
                        // A script keeps what it has done before its error.
                        is_unknown: failure.is_lost
                            || failure.error.kind == ErrorKind::Timeout
                            || command.class != StatementClass::Write
                                && failure.error.kind != ErrorKind::Cancelled,
                    };
                    self.failed(0, failure, &left)
                }
            };
        }
        const NOTHING: Left = Left {
            saved: 0,
            is_unknown: false,
        };
        if let Err(failure) = self.one(begin(self.kind), stop).await {
            return self.failed(0, failure, &NOTHING);
        }
        let mut is_unknown = false;
        for (number, command) in self.statements.iter().enumerate() {
            let queued = match stop.is_cancelled() {
                true => Err(Failure::stopped()),
                false => self.one(&command.text, stop).await,
            };
            is_unknown |= self.is_idle();
            if let Err(failure) = queued {
                if !failure.is_lost && !self.is_idle() {
                    let _ = self.one("discard", &never).await;
                }
                let left = Left {
                    saved: 0,
                    is_unknown,
                };
                return self.failed(number, failure, &left);
            }
            self.affected.push(None);
        }
        let before = self.notices.len();
        match self.one("exec", &never).await {
            Err(failure) => {
                let left = Left {
                    saved: 0,
                    is_unknown: is_unknown || failure.is_lost,
                };
                self.not_saved(failure, &left)
            }
            // The driver says so when some of the answers are errors.
            Ok(_)
                if self.notices[before..]
                    .iter()
                    .any(|notice| notice.severity == "WARNING") =>
            {
                result(
                    ChangeOutcome::Partly,
                    "Some of the commands failed. What the others changed stays, because Redis \
                     undoes nothing.",
                )
            }
            Ok(_) => result(
                ChangeOutcome::Done,
                format!("All {} commands ran.", self.statements.len()),
            ),
        }
    }
}

impl Failure {
    fn stopped() -> Self {
        Self {
            error: Box::new(Error::new(ErrorKind::Cancelled, "stopped before it began")),
            is_lost: false,
        }
    }
}

/// What a failure leaves behind.
struct Left {
    saved: usize,
    is_unknown: bool,
}

impl Left {
    fn describe(&self, count: usize) -> (ChangeOutcome, String) {
        match self {
            Self {
                is_unknown: true, ..
            } => (
                ChangeOutcome::Unknown,
                "Nobody knows how much is saved. Look at the data before you do any of it again."
                    .to_owned(),
            ),
            Self { saved: 0, .. } => (ChangeOutcome::Failed, "Nothing is saved.".to_owned()),
            Self { saved, .. } if *saved == count => (
                ChangeOutcome::Partly,
                "But the database has saved everything already.".to_owned(),
            ),
            Self { saved, .. } => (
                ChangeOutcome::Partly,
                format!(
                    "Saved is only what the first {} did, because this database saves by itself \
                     at statements such as `create table`.",
                    match saved {
                        1 => "statement".to_owned(),
                        saved => format!("{saved} statements"),
                    }
                ),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::Arc};

    use async_trait::async_trait;
    use querent_core::{
        Cancel, Output, Summary,
        catalog::{Catalog, ObjectPath},
    };
    use querent_sql::classify;
    use tokio::sync::mpsc;

    use super::*;
    use TransactionState::{Idle, Open};

    /// Answers with what the test has prepared, and leaves the transaction as the test says.
    struct Scripted {
        steps: VecDeque<(&'static str, Result<u64, Error>, TransactionState)>,
        state: TransactionState,
        lost: bool,
    }

    struct Nothing;

    #[async_trait]
    impl Cancel for Nothing {
        async fn cancel(&self) -> Result<(), Error> {
            Ok(())
        }
    }

    #[async_trait]
    impl Session for Scripted {
        async fn run(
            &mut self,
            statement: &str,
            _: Limits,
            _: mpsc::Sender<Output>,
        ) -> Result<Summary, Error> {
            let (expected, answer, state) = self.steps.pop_front().unwrap();
            assert_eq!(statement, expected);
            self.state = state;
            self.lost = matches!(&answer, Err(error) if error.kind == ErrorKind::Lost);
            answer.map(|affected| Summary {
                affected: Some(affected),
                truncated: false,
            })
        }

        fn canceler(&self) -> Arc<dyn Cancel> {
            Arc::new(Nothing)
        }

        fn transaction(&self) -> TransactionState {
            self.state
        }

        fn is_lost(&self) -> bool {
            self.lost
        }

        async fn catalog(&mut self) -> Result<Catalog, Error> {
            Ok(Catalog::default())
        }

        async fn definition(&mut self, _: &ObjectPath) -> Result<String, Error> {
            Ok(String::new())
        }

        async fn close(self: Box<Self>) {}
    }

    type Step = (&'static str, Result<u64, Error>, TransactionState);

    fn error(kind: ErrorKind) -> Result<u64, Error> {
        Err(Error::new(kind, "x").code("ORA-1"))
    }

    async fn outcome(kind: DatabaseKind, texts: &[&str], steps: Vec<Step>) -> ChangeResult {
        let statements: Vec<ChangeStatement> = texts
            .iter()
            .map(|text| ChangeStatement {
                text: (*text).to_owned(),
                class: classify(text, kind),
                every_row: false,
                estimate: None,
            })
            .collect();
        let mut database = Scripted {
            steps: steps.into(),
            state: Idle,
            lost: false,
        };
        let stop = CancellationToken::new();
        let result = execute(&mut database, kind, &statements, &stop).await;
        assert!(database.steps.is_empty(), "{:?}", database.steps);
        result
    }

    const INSERT: &str = "insert into t values (1)";
    const CREATE: &str = "create table u (a int)";
    const CALL: &str = "call p()";

    #[tokio::test]
    async fn what_a_statement_saves_by_itself_is_told_when_a_later_one_fails() {
        use DatabaseKind::{Mysql, Oracle, Postgres};
        let failed = || error(ErrorKind::Statement);
        let lost = || error(ErrorKind::Lost);
        let start = || ("start transaction", Ok(0), Open);
        let cases: Vec<(DatabaseKind, &[&str], Vec<Step>, ChangeOutcome)> = vec![
            (
                Mysql,
                &[INSERT, CREATE, INSERT],
                vec![
                    start(),
                    (INSERT, Ok(1), Open),
                    (CREATE, Ok(0), Idle),
                    start(),
                    (INSERT, failed(), Open),
                    ("rollback", Ok(0), Idle),
                ],
                ChangeOutcome::Partly,
            ),
            // The server commits before it tries.
            (
                Mysql,
                &[INSERT, CREATE],
                vec![start(), (INSERT, Ok(1), Open), (CREATE, failed(), Idle)],
                ChangeOutcome::Unknown,
            ),
            (
                Mysql,
                &[CREATE],
                vec![start(), (CREATE, failed(), Idle)],
                ChangeOutcome::Failed,
            ),
            // A deadlock undoes the whole transaction.
            (
                Mysql,
                &[INSERT, INSERT],
                vec![start(), (INSERT, Ok(1), Open), (INSERT, failed(), Idle)],
                ChangeOutcome::Failed,
            ),
            (
                Mysql,
                &[INSERT, CALL],
                vec![
                    start(),
                    (INSERT, Ok(1), Open),
                    (CALL, Ok(1), Open),
                    ("commit", Ok(0), Idle),
                ],
                ChangeOutcome::Unknown,
            ),
            (
                Mysql,
                &[CALL, INSERT],
                vec![
                    start(),
                    (CALL, Ok(1), Open),
                    (INSERT, Ok(1), Open),
                    ("commit", Ok(0), Idle),
                ],
                ChangeOutcome::Done,
            ),
            (
                Mysql,
                &[INSERT, CREATE],
                vec![start(), (INSERT, Ok(1), Open), (CREATE, Ok(0), Idle)],
                ChangeOutcome::Done,
            ),
            // In PostgreSQL everything is a part of the transaction.
            (
                Postgres,
                &[INSERT, CREATE],
                vec![
                    ("begin", Ok(0), Open),
                    (INSERT, Ok(1), Open),
                    (CREATE, failed(), TransactionState::Failed),
                    ("rollback", Ok(0), Idle),
                ],
                ChangeOutcome::Failed,
            ),
            (
                Postgres,
                &[INSERT],
                vec![("begin", Ok(0), Open), (INSERT, lost(), Open)],
                ChangeOutcome::Failed,
            ),
            (
                Postgres,
                &[INSERT],
                vec![
                    ("begin", Ok(0), Open),
                    (INSERT, Ok(1), Open),
                    ("commit", lost(), Open),
                ],
                ChangeOutcome::Unknown,
            ),
            (
                Postgres,
                &[INSERT],
                vec![
                    ("begin", Ok(0), Open),
                    (INSERT, Ok(1), Open),
                    ("commit", failed(), Idle),
                ],
                ChangeOutcome::Failed,
            ),
            (
                Oracle,
                &[CREATE],
                vec![
                    ("set transaction read write", Ok(0), Open),
                    (CREATE, lost(), Idle),
                ],
                ChangeOutcome::Unknown,
            ),
        ];
        for (number, (kind, texts, steps, expected)) in cases.into_iter().enumerate() {
            let result = outcome(kind, texts, steps).await;
            assert_eq!(result.outcome, expected, "case {number}: {result:?}");
        }
    }

    #[tokio::test]
    async fn redis_undoes_nothing_and_says_so() {
        use DatabaseKind::Redis;
        let (one, two) = ("set a 1", "incr a");
        let result = outcome(
            Redis,
            &[one, two],
            vec![
                ("multi", Ok(0), Open),
                (one, Ok(0), Open),
                (two, error(ErrorKind::Statement), Open),
                ("discard", Ok(0), Idle),
            ],
        )
        .await;
        assert_eq!(result.outcome, ChangeOutcome::Failed);
        let script = "eval 'x' 0";
        let result = outcome(
            Redis,
            &[script],
            vec![(script, error(ErrorKind::Statement), Idle)],
        )
        .await;
        assert_eq!(result.outcome, ChangeOutcome::Unknown);
    }
}
