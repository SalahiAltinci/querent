//! Runs what the user has approved: all statements in one transaction, as far as the database can
//! do that. What it says about the outcome is certain, or it says that nobody knows. A wrong
//! "nothing is saved" would make an agent do everything twice.

use std::{panic::AssertUnwindSafe, time::Duration};

use futures_util::FutureExt;
use querent_core::{
    DatabaseKind, Error, ErrorKind, Limits, Notice, Session, StatementClass, TransactionState,
};
use querent_protocol::methods::{ChangeOutcome, ChangeResult, RequestedStatement, Undo};
use querent_sql::{first_word, may_commit, most_rows};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use crate::{
    approval::words::Words,
    results::Collector,
    session::{self, Ended},
};

/// What MySQL and MariaDB warn about after a rollback: a table without transactions was changed.
const NOT_ROLLED_BACK: &str = "1196";

/// How long a commit may still take after the user has said that they don't want to wait.
const LAST_WAIT: Duration = Duration::from_secs(10);

/// Who wants the end of it.
#[derive(Clone, Copy)]
pub struct Stops<'a> {
    /// The user, the agent or the engine. Cancels a statement, but never a commit.
    pub any: &'a CancellationToken,
    /// The user or the engine. A commit gets `LAST_WAIT` after that.
    pub impatient: &'a CancellationToken,
}

/// Whether this is a single statement that its database refuses in a transaction.
fn is_alone(statements: &[RequestedStatement]) -> bool {
    matches!(statements, [one] if one.alone)
}

/// What is undone when one of these statements fails. The user is told before they agree.
/// `may_stay` says that one of the tables has no transactions.
pub fn undo(statements: &[RequestedStatement], kind: DatabaseKind, may_stay: bool) -> Undo {
    if kind == DatabaseKind::Redis || is_alone(statements) {
        Undo::Nothing
    } else if may_stay || statements.iter().any(|one| is_loose(one, kind)) {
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
fn is_loose(statement: &RequestedStatement, kind: DatabaseKind) -> bool {
    !is_strict(kind)
        && !statement.setting
        && may_commit(&statement.text, kind)
        && first_word(&statement.text, kind) != "replace"
}

/// Whether a loose statement is one that saves what was before it, and does nothing else to the
/// transaction. A procedure can also undo it.
fn saves(statement: &RequestedStatement, kind: DatabaseKind) -> bool {
    statement.class == StatementClass::Schema || first_word(&statement.text, kind) == "truncate"
}

fn begin(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::Mysql => "start transaction",
        DatabaseKind::Oracle => "set transaction read write",
        DatabaseKind::Redis => "multi",
        // Nobody else can write from here on, so the words stay true until the end.
        DatabaseKind::Sqlite => "begin immediate",
        DatabaseKind::Postgres | DatabaseKind::Demo => "begin",
    }
}

struct Failure {
    error: Box<Error>,
    /// Nobody will hear how the statement has ended.
    is_lost: bool,
    /// It ran, and the user hasn't agreed to so many rows.
    is_too_much: bool,
}

struct Runner<'a> {
    database: &'a mut dyn Session,
    /// `None` for Redis, whose commands have no names to look up.
    words: Option<&'a Words>,
    kind: DatabaseKind,
    statements: &'a [RequestedStatement],
    stops: Stops<'a>,
    affected: Vec<Option<u64>>,
    notices: Vec<Notice>,
    /// Nobody waits for its answer any more, so not even saying goodbye would work.
    is_given_up: bool,
}

/// Runs the statements once. The flag says that the connection can only be dropped.
pub async fn execute(
    database: &mut dyn Session,
    words: Option<&Words>,
    kind: DatabaseKind,
    statements: &[RequestedStatement],
    stops: Stops<'_>,
) -> (ChangeResult, bool) {
    let mut runner = Runner {
        database,
        words,
        kind,
        statements,
        stops,
        affected: Vec::new(),
        notices: Vec::new(),
        is_given_up: false,
    };
    let work = async {
        match kind {
            DatabaseKind::Redis => runner.run_commands().await,
            _ if is_alone(statements) => runner.run_alone().await,
            _ => runner.run_statements().await,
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
    (result, runner.is_given_up)
}

pub fn result(outcome: ChangeOutcome, message: impl Into<String>) -> ChangeResult {
    ChangeResult {
        outcome,
        message: message.into(),
        affected: Vec::new(),
        error: None,
        failed: None,
        said: None,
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
            Ended::Normally(Err(mut error)) => {
                let is_lost = self.database.is_lost()
                    || matches!(error.kind, ErrorKind::Lost | ErrorKind::Internal);
                if is_lost {
                    without_verdict(&mut error);
                }
                Err(Failure {
                    is_lost,
                    error: Box::new(error),
                    is_too_much: false,
                })
            }
            // The second is only for the plan of a statement.
            Ended::GivenUp | Ended::NotUndone => Err(Failure {
                error: Box::new(Error::new(
                    ErrorKind::Lost,
                    "the statement did not react to cancelling, so its connection was dropped",
                )),
                is_lost: true,
                is_too_much: false,
            }),
        }
    }

    /// Ends the transaction. Nothing cancels that, because then nobody would know how it has ended.
    /// It can take minutes, for example with triggers that wait for the commit. But when the user
    /// doesn't want to wait any longer, a server that gives no answer doesn't hold them up.
    async fn end(&mut self, sql: &str) -> Result<Option<u64>, Failure> {
        let impatient = self.stops.impatient;
        let too_long = async {
            impatient.cancelled().await;
            sleep(LAST_WAIT).await;
        };
        let never = CancellationToken::new();
        tokio::select! {
            biased;
            ended = self.one(sql, &never) => return ended,
            () = too_long => {}
        }
        self.is_given_up = true;
        Err(Failure {
            error: Box::new(Error::new(
                ErrorKind::Lost,
                format!("the database gave no answer to `{sql}`, so its connection was dropped"),
            )),
            is_lost: true,
            is_too_much: false,
        })
    }

    /// Whether the words still hold, in the session that runs the statements and right before the
    /// first one. Otherwise nothing runs.
    async fn check_words(&mut self) -> Result<(), Box<ChangeResult>> {
        let Some(words) = self.words else {
            return Ok(());
        };
        let checked = words.check(self.database, self.statements);
        let why = match self.stops.any.run_until_cancelled(checked).await {
            Some(Ok(())) => return Ok(()),
            Some(Err(why)) => result(ChangeOutcome::Ended, why),
            None => ChangeResult {
                error: Some(Error::new(ErrorKind::Cancelled, "stopped before it began")),
                ..result(ChangeOutcome::Ended, "Nothing was run.")
            },
        };
        // Nothing has changed, and a question may still be open.
        self.is_given_up = true;
        Err(Box::new(why))
    }

    /// One statement that can't be in a transaction.
    async fn run_alone(&mut self) -> ChangeResult {
        if let Err(ended) = self.check_words().await {
            return *ended;
        }
        match self.one(&self.statements[0].text, self.stops.any).await {
            Ok(affected) => {
                self.affected.push(affected);
                result(
                    ChangeOutcome::Done,
                    "The statement ran, without a transaction. What it did stays.",
                )
            }
            Err(failure) => {
                let how = how_it_ended(&failure);
                ChangeResult {
                    failed: Some(0),
                    error: Some(*failure.error),
                    ..result(
                        ChangeOutcome::Unknown,
                        format!(
                            "The statement {how}. It ran without a transaction, so nobody knows \
                             how much of it is left, for example an index that isn't valid. Look \
                             before you do it again."
                        ),
                    )
                }
            }
        }
    }

    fn is_idle(&self) -> bool {
        self.database.transaction() == TransactionState::Idle
    }

    async fn run_statements(&mut self) -> ChangeResult {
        let stop = self.stops.any;
        // How many of the first statements the database has certainly saved by itself.
        let mut saved = 0;
        // Something may have been saved, or undone, that this can't know about.
        let mut may_be_saved = false;
        let mut may_be_undone = false;
        let statements = self.statements;
        for (number, statement) in statements.iter().enumerate() {
            let is_loose = is_loose(statement, self.kind);
            let begun = match self.is_idle() && !stop.is_cancelled() {
                true => self.one(begin(self.kind), stop).await.map(|_| ()),
                false => Ok(()),
            };
            if number == 0
                && begun.is_ok()
                && !stop.is_cancelled()
                && let Err(ended) = self.check_words().await
            {
                return *ended;
            }
            let ran = if stop.is_cancelled() {
                Err((Failure::stopped(), false))
            } else if let Err(failure) = begun {
                Err((failure, false))
            } else {
                match self.one(&statement.text, stop).await {
                    Err(failure) => Err((failure, is_loose)),
                    Ok(affected) => match Failure::too_much(statement, affected) {
                        Some(failure) => Err((failure, false)),
                        None => Ok(affected),
                    },
                }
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
                Err((failure, is_loose)) => {
                    let mut left = Left {
                        saved,
                        is_unknown: may_be_saved,
                    };
                    if is_loose {
                        self.look_at_loose(number, &failure, &mut left);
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
        } else if stop.is_cancelled() {
            // The last statement was faster than the wish to stop it.
            let left = Left {
                saved,
                is_unknown: self.roll_back().await || may_be_saved,
            };
            return self.failed(statements.len() - 1, Failure::stopped(), &left);
        } else if let Err(failure) = self.end("commit").await {
            if failure.is_lost {
                return ChangeResult {
                    error: Some(*failure.error),
                    ..result(
                        ChangeOutcome::Unknown,
                        "There was no answer while the changes were being saved. Nobody knows \
                         whether they are.",
                    )
                };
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
        let changes = statements.iter().filter(|one| !one.setting).count();
        let message = match (statements.len(), changes) {
            (1, _) => "The statement ran, and what it changed is saved.".to_owned(),
            (count, changes) if count == changes => {
                format!("All {count} statements ran, and what they changed is saved.")
            }
            (count, _) => format!(
                "All {count} statements ran, and what they changed is saved. The time limits and \
                 constraints that they set have ended with the request."
            ),
        };
        result(ChangeOutcome::Done, message)
    }

    /// What a statement that can save by itself has left behind when it failed.
    fn look_at_loose(&self, number: usize, failure: &Failure, left: &mut Left) {
        let statement = &self.statements[number];
        let code = failure.error.code.as_deref().unwrap_or_default();
        if !saves(statement, self.kind) || failure.is_lost {
            left.is_unknown = true;
        } else if self.kind == DatabaseKind::Oracle
            && statement.class == StatementClass::Schema
            && failure.error.kind == ErrorKind::Statement
            && !code.starts_with("ORA-")
        {
            // It was created, and has mistakes in its code.
            left.saved = number + 1;
        } else if self.is_idle() {
            // First it saves what was before it. Then it has failed, maybe halfway.
            left.saved = number;
            left.is_unknown |= self.database.keeps_failed_schema_changes();
        }
        // In a transaction that is still open, it hasn't even begun, as after a wrong word.
    }

    /// True when something can't be undone.
    async fn roll_back(&mut self) -> bool {
        if self.is_idle() {
            return false;
        }
        let before = self.notices.len();
        // Without an answer the connection ends right after this, and with it the transaction.
        // Then only the warning is missing.
        if self.end("rollback").await.is_err() {
            return self.kind == DatabaseKind::Mysql;
        }
        let mut new = self.notices[before..].iter();
        new.any(|notice| notice.code.as_deref() == Some(NOT_ROLLED_BACK))
    }

    fn failed(&self, number: usize, failure: Failure, left: &Left) -> ChangeResult {
        let count = self.statements.len();
        let what = match count {
            1 => "The statement".to_owned(),
            _ => format!("Statement {} of {count}", number + 1),
        };
        let how = how_it_ended(&failure);
        let (outcome, rest) = left.describe(count);
        ChangeResult {
            failed: Some(number),
            error: Some(*failure.error),
            ..result(outcome, format!("{what} {how}. {rest}"))
        }
    }

    fn not_saved(&self, failure: Failure, left: &Left) -> ChangeResult {
        let (outcome, rest) = left.describe(self.statements.len());
        let what = match failure.is_lost {
            true => "There was no answer while it was being saved.",
            false => "Everything ran, but the database refused to save it.",
        };
        ChangeResult {
            error: Some(*failure.error),
            ..result(outcome, format!("{what} {rest}"))
        }
    }

    /// Redis runs several commands without another one in between, and undoes nothing.
    async fn run_commands(&mut self) -> ChangeResult {
        let stop = self.stops.any;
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
                    let _ = self.end("discard").await;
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
        match self.end("exec").await {
            Err(failure) => {
                let left = Left {
                    saved: 0,
                    is_unknown: is_unknown || failure.is_lost,
                };
                self.not_saved(failure, &left)
            }
            Ok(_) => {
                // The driver says how many of the answers are errors, and the first of them.
                let is_warning = |notice: &Notice| notice.severity == "WARNING";
                match self.notices[before..].iter().position(is_warning) {
                    Some(at) => ChangeResult {
                        error: Some(Error::new(
                            ErrorKind::Statement,
                            self.notices.remove(before + at).message,
                        )),
                        ..result(
                            ChangeOutcome::Partly,
                            "Some of the commands failed. What the others changed stays, because \
                             Redis undoes nothing.",
                        )
                    },
                    None => result(
                        ChangeOutcome::Done,
                        format!("All {} commands ran.", self.statements.len()),
                    ),
                }
            }
        }
    }
}

fn how_it_ended(failure: &Failure) -> &'static str {
    match failure.error.kind {
        _ if failure.is_too_much => "changed more rows than the user has agreed to",
        ErrorKind::Cancelled => "was stopped",
        _ => "failed",
    }
}

/// Drivers say whether the one statement took effect. Here that isn't the whole story, and next to
/// the outcome of all of them it can sound like the opposite.
fn without_verdict(error: &mut Error) {
    const VERDICTS: [&str; 3] = [
        "Whether the statement took effect is unknown",
        "Whether it took effect is unknown",
        "The statement was not run",
    ];
    for text in VERDICTS {
        if let Some(rest) = error.message.trim_end_matches('.').strip_suffix(text) {
            error.message = rest.trim_end_matches([' ', '.']).to_owned();
        }
        let is_this = |detail: &String| detail.trim_end_matches('.') == text;
        if error.detail.as_ref().is_some_and(is_this) {
            error.detail = None;
        }
    }
}

impl Failure {
    fn stopped() -> Self {
        Self {
            error: Box::new(Error::new(ErrorKind::Cancelled, "stopped before it began")),
            is_lost: false,
            is_too_much: false,
        }
    }

    /// Rows that came in while the user was reading, or that a condition finds only now.
    fn too_much(statement: &RequestedStatement, affected: Option<u64>) -> Option<Self> {
        let agreed = most_rows(&statement.does)?;
        let affected = affected.filter(|rows| *rows > agreed)?;
        let error = format!("it changed {affected} rows, and the user has agreed to {agreed}");
        Some(Self {
            error: Box::new(Error::new(ErrorKind::Statement, error)),
            is_lost: false,
            is_too_much: true,
        })
    }
}

fn some(statements: usize) -> String {
    match statements {
        1 => "statement".to_owned(),
        count => format!("{count} statements"),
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
                is_unknown: true,
                saved,
            } => {
                let known = match saved {
                    0 => String::new(),
                    saved => format!("What the first {} did is saved. ", some(*saved)),
                };
                let unknown = match saved {
                    0 => "Nobody knows how much is saved.",
                    _ => "Nobody knows how much of the rest is.",
                };
                (
                    ChangeOutcome::Unknown,
                    format!("{known}{unknown} Look at the data before you do any of it again."),
                )
            }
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
                    some(*saved)
                ),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use async_trait::async_trait;
    use querent_core::{
        Cancel, ChangedRows, Effect, Output, Summary,
        catalog::{Catalog, ObjectPath},
    };
    use querent_sql::{StatementPlace, classify, place};
    use tokio::{sync::mpsc, time::timeout};

    use super::*;
    use TransactionState::{Idle, Open};

    /// Answers with what the test has prepared, and leaves the transaction as the test says.
    struct Scripted {
        steps: VecDeque<Step>,
        state: TransactionState,
        lost: bool,
        /// As MariaDB does.
        keeps: bool,
        /// The rollback says that it couldn't undo everything.
        warns: bool,
        /// This statement gets no answer.
        silent: Option<&'static str>,
        cancels: Arc<Cancels>,
    }

    #[derive(Default)]
    struct Cancels(AtomicUsize);

    #[async_trait]
    impl Cancel for Cancels {
        async fn cancel(&self) -> Result<(), Error> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[async_trait]
    impl Session for Scripted {
        async fn run(
            &mut self,
            statement: &str,
            _: Limits,
            output: mpsc::Sender<Output>,
        ) -> Result<Summary, Error> {
            if self.silent == Some(statement) {
                return std::future::pending().await;
            }
            let (expected, answer, state) = self.steps.pop_front().unwrap();
            assert_eq!(statement, expected);
            if self.warns && statement == "rollback" {
                let notice = Notice {
                    severity: "Warning".to_owned(),
                    code: Some(NOT_ROLLED_BACK.to_owned()),
                    message: "some tables".to_owned(),
                    detail: None,
                    hint: None,
                };
                output.send(Output::Notice(notice)).await.unwrap();
            }
            self.state = state;
            self.lost = matches!(&answer, Err(error) if error.kind == ErrorKind::Lost);
            answer.map(|affected| Summary {
                affected: Some(affected),
                truncated: false,
            })
        }

        fn canceler(&self) -> Arc<dyn Cancel> {
            Arc::clone(&self.cancels) as Arc<dyn Cancel>
        }

        fn transaction(&self) -> TransactionState {
            self.state
        }

        fn is_lost(&self) -> bool {
            self.lost
        }

        fn keeps_failed_schema_changes(&self) -> bool {
            self.keeps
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

    fn scripted(steps: Vec<Step>) -> Scripted {
        Scripted {
            steps: steps.into(),
            state: Idle,
            lost: false,
            keeps: false,
            warns: false,
            silent: None,
            cancels: Arc::default(),
        }
    }

    fn error(kind: ErrorKind) -> Result<u64, Error> {
        Err(Error::new(kind, "x").code("ORA-1"))
    }

    fn statements(texts: &[&str], kind: DatabaseKind) -> Vec<RequestedStatement> {
        let one = |text: &&str| RequestedStatement {
            text: (*text).to_owned(),
            class: classify(text, kind),
            does: Vec::new(),
            every_row: false,
            alone: place(text, kind) == StatementPlace::Alone,
            setting: place(text, kind) == StatementPlace::Setting,
        };
        texts.iter().map(one).collect()
    }

    async fn outcome_of(
        kind: DatabaseKind,
        texts: &[&str],
        mut database: Scripted,
    ) -> ChangeResult {
        let never = CancellationToken::new();
        let stops = Stops {
            any: &never,
            impatient: &never,
        };
        let statements = statements(texts, kind);
        let (result, is_given_up) = execute(&mut database, None, kind, &statements, stops).await;
        assert!(
            database.steps.is_empty() && !is_given_up,
            "{:?}",
            database.steps
        );
        result
    }

    async fn outcome(kind: DatabaseKind, texts: &[&str], steps: Vec<Step>) -> ChangeResult {
        outcome_of(kind, texts, scripted(steps)).await
    }

    const INSERT: &str = "insert into t values (1)";
    const CREATE: &str = "create table u (a int)";
    const TRUNCATE: &str = "truncate t";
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
            (
                Mysql,
                &[INSERT, TRUNCATE, INSERT],
                vec![
                    start(),
                    (INSERT, Ok(1), Open),
                    (TRUNCATE, Ok(0), Idle),
                    start(),
                    (INSERT, failed(), Open),
                    ("rollback", Ok(0), Idle),
                ],
                ChangeOutcome::Partly,
            ),
            // The server saves before it tries.
            (
                Mysql,
                &[INSERT, CREATE],
                vec![start(), (INSERT, Ok(1), Open), (CREATE, failed(), Idle)],
                ChangeOutcome::Partly,
            ),
            // But not when it doesn't even understand it.
            (
                Mysql,
                &[INSERT, CREATE],
                vec![
                    start(),
                    (INSERT, Ok(1), Open),
                    (CREATE, failed(), Open),
                    ("rollback", Ok(0), Idle),
                ],
                ChangeOutcome::Failed,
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
                &[CALL],
                vec![start(), (CALL, Ok(1), Open), ("commit", Ok(0), Idle)],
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
            // Nothing that is let through ends it, so nobody knows what this was.
            (
                Postgres,
                &[INSERT],
                vec![("begin", Ok(0), Open), (INSERT, Ok(1), Idle)],
                ChangeOutcome::Unknown,
            ),
            // Without a transaction.
            (
                Postgres,
                &["vacuum"],
                vec![("vacuum", Ok(0), Idle)],
                ChangeOutcome::Done,
            ),
            (
                Postgres,
                &["vacuum"],
                vec![("vacuum", failed(), Idle)],
                ChangeOutcome::Unknown,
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
    async fn a_database_that_keeps_a_part_of_a_failed_schema_change_leaves_doubt() {
        let steps = |first: Vec<Step>| {
            let mut steps = vec![("start transaction", Ok(0), Open)];
            steps.extend(first);
            steps.push((CREATE, error(ErrorKind::Statement), Idle));
            Scripted {
                keeps: true,
                ..scripted(steps)
            }
        };
        let kind = DatabaseKind::Mysql;
        let result = outcome_of(kind, &[CREATE], steps(vec![])).await;
        assert_eq!(result.outcome, ChangeOutcome::Unknown, "{result:?}");
        let first = vec![(INSERT, Ok(1), Open)];
        let result = outcome_of(kind, &[INSERT, CREATE], steps(first)).await;
        assert_eq!(result.outcome, ChangeOutcome::Unknown, "{result:?}");
        assert!(
            result
                .message
                .contains("What the first statement did is saved. Nobody knows"),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_table_without_transactions_leaves_doubt_after_a_rollback() {
        let steps = vec![
            ("start transaction", Ok(0), Open),
            (INSERT, Ok(1), Open),
            (INSERT, error(ErrorKind::Statement), Open),
            ("rollback", Ok(0), Idle),
        ];
        let database = Scripted {
            warns: true,
            ..scripted(steps)
        };
        let result = outcome_of(DatabaseKind::Mysql, &[INSERT, INSERT], database).await;
        assert_eq!(result.outcome, ChangeOutcome::Unknown, "{result:?}");
    }

    #[tokio::test]
    async fn oracle_keeps_a_procedure_with_mistakes() {
        let procedure = "create procedure p as begin nope; end;";
        let mistake = Error::new(ErrorKind::Statement, "x").code("PLS-00201");
        let steps = vec![
            ("set transaction read write", Ok(0), Open),
            (procedure, Err(mistake), Idle),
        ];
        let result = outcome(DatabaseKind::Oracle, &[procedure], steps).await;
        assert_eq!(result.outcome, ChangeOutcome::Partly, "{result:?}");
    }

    #[tokio::test]
    async fn a_time_limit_is_not_called_saved() {
        let set = "set lock_timeout = '5s'";
        let steps = vec![
            ("begin", Ok(0), Open),
            (set, Ok(0), Open),
            (INSERT, Ok(1), Open),
            ("commit", Ok(0), Idle),
        ];
        let result = outcome(DatabaseKind::Postgres, &[set, INSERT], steps).await;
        assert_eq!(result.outcome, ChangeOutcome::Done);
        assert!(
            result.message.contains("have ended with the request"),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn an_error_does_not_say_the_opposite_of_the_outcome() {
        for (message, detail) in [
            ("broke. The statement was not run", None),
            ("broke. Whether the statement took effect is unknown", None),
            ("broke", Some("The statement was not run.")),
        ] {
            let mut lost = Error::new(ErrorKind::Lost, message);
            lost.detail = detail.map(str::to_owned);
            let steps = vec![("begin", Ok(0), Open), (INSERT, Err(lost), Open)];
            let result = outcome(DatabaseKind::Postgres, &[INSERT], steps).await;
            let error = result.error.unwrap();
            assert_eq!((&*error.message, error.detail), ("broke", None));
        }
    }

    /// The end of a transaction that gets no answer, and who has lost patience by then.
    async fn silent_end(kind: DatabaseKind, texts: &[&str], steps: Vec<Step>, end: &'static str) {
        for is_user in [true, false] {
            let mut database = Scripted {
                silent: Some(end),
                ..scripted(steps.clone())
            };
            let cancels = Arc::clone(&database.cancels);
            let (any, impatient) = (CancellationToken::new(), CancellationToken::new());
            let stops = Stops {
                any: &any,
                impatient: &impatient,
            };
            let statements = statements(texts, kind);
            let work = execute(&mut database, None, kind, &statements, stops);
            let mut work = std::pin::pin!(work);
            let hour = Duration::from_secs(3600);
            assert!(timeout(hour, &mut work).await.is_err(), "it may take long");
            any.cancel();
            if is_user {
                impatient.cancel();
            }
            let ended = timeout(hour, &mut work).await;
            assert_eq!(ended.is_ok(), is_user, "the agent has no say in this");
            assert_eq!(
                cancels.0.load(Ordering::SeqCst),
                0,
                "nobody cancels a commit"
            );
            if let Ok((result, is_given_up)) = ended {
                assert!(is_given_up);
                assert_eq!(result.outcome, ChangeOutcome::Unknown, "{result:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_commit_is_never_cancelled_but_the_user_does_not_wait_for_it_forever() {
        let steps = vec![("begin", Ok(0), Open), (INSERT, Ok(1), Open)];
        silent_end(DatabaseKind::Postgres, &[INSERT], steps, "commit").await;
        let steps = vec![
            ("multi", Ok(0), Open),
            ("set a 1", Ok(0), Open),
            ("set b 1", Ok(0), Open),
        ];
        silent_end(DatabaseKind::Redis, &["set a 1", "set b 1"], steps, "exec").await;
    }

    #[tokio::test]
    async fn more_rows_than_the_user_has_seen_are_rolled_back() {
        let sql = "delete from t where a = 1";
        for (affected, expected) in [(2, ChangeOutcome::Done), (3, ChangeOutcome::Failed)] {
            let mut statements = statements(&[sql], DatabaseKind::Postgres);
            statements[0].does = vec![Effect {
                what: "delete".to_owned(),
                rows: Some(ChangedRows::Some(2)),
                of: "of “t”".to_owned(),
                rank: 3,
                why: Vec::new(),
                maybe_more: false,
            }];
            let end = match expected {
                ChangeOutcome::Done => "commit",
                _ => "rollback",
            };
            let mut database = scripted(vec![
                ("begin", Ok(0), Open),
                (sql, Ok(affected), Open),
                (end, Ok(0), Idle),
            ]);
            let never = CancellationToken::new();
            let stops = Stops {
                any: &never,
                impatient: &never,
            };
            let kind = DatabaseKind::Postgres;
            let (result, _) = execute(&mut database, None, kind, &statements, stops).await;
            assert_eq!(result.outcome, expected, "{result:?}");
            assert!(database.steps.is_empty());
            if let Some(error) = result.error {
                assert!(error.message.contains("3 rows"), "{error:?}");
                assert_eq!(
                    result.message,
                    "The statement changed more rows than the user has agreed to. Nothing is saved."
                );
            }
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
        // Nobody knows whether the server got `exec`, so it can't have refused.
        let steps = vec![
            ("multi", Ok(0), Open),
            (one, Ok(0), Open),
            (two, Ok(0), Open),
            ("exec", error(ErrorKind::Lost), Idle),
        ];
        let result = outcome(Redis, &[one, two], steps).await;
        assert_eq!(result.outcome, ChangeOutcome::Unknown);
        assert!(
            result.message.starts_with("There was no answer"),
            "{result:?}"
        );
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
