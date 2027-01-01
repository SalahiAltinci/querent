//! A session: what surrounds a statement so that it obeys the time limit and can't write where
//! it must not.
//!
//! In a session for an agent, every statement runs between `begin transaction read only` and
//! `rollback`. A transaction that is read-only can be made read-write again as long as no query
//! has run in it, so a query always runs first. After the rollback, `discard all` removes what a
//! rollback leaves behind, such as advisory locks.
//!
//! A read-only transaction doesn't stop a login that may write files or run programs on the
//! server, so statements of agents don't run at all with one.
//!
//! In a session of the user with `access = "read-only"`, a statement outside of a transaction
//! runs in the same way, but with a commit, so that `set` lasts. Before each statement in a
//! transaction of the user, that transaction is made read-only.

use std::{pin::pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use querent_core::{
    Access, Cancel, Converted, Error, ErrorKind, Limits, LoadError, LoadRow, LoadTarget, Notice,
    Output, Purpose, Session, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    facts::{Facts, ObjectName, Question},
};
use tokio::{
    runtime::Handle,
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

use crate::{
    catalog,
    connect::Canceler,
    definition,
    error::{CANCELLED, not_run},
    facts, load,
    names::{LOCK_READ_ONLY, POWERS},
    statement::{self, Ending},
    wire::{TextRow, Wire, notice},
    words::{first_word, first_words},
};

/// Time between two requests to cancel a statement that has taken too long.
const CANCEL_AGAIN: Duration = Duration::from_millis(500);
/// After this long without an effect the connection is given up.
const CANCEL_PATIENCE: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
/// A request to cancel can hit what the driver does after a statement. Then it tries again.
const ATTEMPTS: usize = 5;

/// How often the server looks whether an agent is still there, in milliseconds.
const CHECK_CLIENT: &str = "set local client_connection_check_interval = 2000";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    ReadWrite,
    /// The user's own session with a profile that only allows reading.
    ReadOnly,
    Agent,
}

pub struct PostgresSession {
    wire: Wire,
    canceler: Arc<Canceler>,
    mode: Mode,
    /// Stays true when a call is dropped before it has ended.
    busy: bool,
    /// Whether the server can do that, once it is known.
    checks_client: Option<bool>,
}

impl PostgresSession {
    pub fn new(mut wire: Wire, canceler: Canceler, purpose: Purpose, access: Access) -> Self {
        if purpose == Purpose::Agent {
            // It could do nothing about a connection without encryption.
            wire.notices.clear();
        }
        Self {
            wire,
            canceler: Arc::new(canceler),
            mode: match (purpose, access) {
                (Purpose::Agent, _) => Mode::Agent,
                (Purpose::User, Access::ReadOnly) => Mode::ReadOnly,
                (Purpose::User, Access::ReadWrite) => Mode::ReadWrite,
            },
            busy: false,
            checks_client: None,
        }
    }

    async fn guarded(
        &mut self,
        text: &str,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        match (self.mode, self.wire.state) {
            (Mode::ReadWrite, state) => {
                let ending = Ending::outside(state);
                self.statement(text, limits, ending, output).await
            }
            (Mode::Agent, _) => {
                refuse_for_agents(text)?;
                self.probe_check_client().await?;
                self.begin_read_only(limits.time).await?;
                let result = self.statement(text, limits, Ending::Cancel, output).await;
                self.clean_up(&["rollback", "discard all"]).await;
                if result.is_ok() && first_word(text) == "set" {
                    let _ = output.send(Output::Notice(set_has_no_effect())).await;
                }
                result
            }
            (Mode::ReadOnly, TransactionState::Failed) => {
                self.statement(text, limits, Ending::Suspend, output).await
            }
            // It can't write by itself, and has to stay open.
            (Mode::ReadOnly, TransactionState::Idle)
                if matches!(first_word(text).as_str(), "begin" | "start") =>
            {
                self.statement(text, limits, Ending::Cancel, output).await
            }
            (Mode::ReadOnly, TransactionState::Idle) => {
                self.begin_read_only(None).await?;
                let mut result = self.statement(text, limits, Ending::Cancel, output).await;
                if result.is_ok() && self.wire.state == TransactionState::Open {
                    let committed = self.wire.simple(&["commit"]).await;
                    result = committed.and(result);
                }
                if self.wire.state != TransactionState::Idle {
                    self.clean_up(&["rollback"]).await;
                }
                result
            }
            (Mode::ReadOnly, TransactionState::Open) => {
                self.wire
                    .simple(&["set transaction read only"])
                    .await
                    .map_err(not_run)?;
                // The settings of a transaction can only change before its first query.
                if first_word(text) != "set" {
                    self.lock_read_only(&[LOCK_READ_ONLY]).await?;
                }
                self.statement(text, limits, Ending::Suspend, output).await
            }
        }
    }

    async fn begin_read_only(&mut self, time: Option<Duration>) -> Result<(), Error> {
        // The driver watches the time itself. This is for the case that the engine dies, because
        // the server would go on without anybody to stop it.
        let backstop = time.map(|time| {
            let time = time.saturating_add(Duration::from_secs(5)).as_millis();
            // The server accepts no more, which is 24 days.
            format!(
                "set local statement_timeout = {}",
                time.min(i32::MAX as u128)
            )
        });
        let mut statements = vec!["begin transaction read only"];
        statements.extend(backstop.as_deref());
        if self.mode == Mode::Agent {
            if self.checks_client == Some(true) {
                statements.push(CHECK_CLIENT);
            }
            statements.push(POWERS);
        }
        statements.push(LOCK_READ_ONLY);
        let begun = self.lock_read_only(&statements).await;
        if begun.is_err() {
            self.clean_up(&["rollback"]).await;
        }
        begun
    }

    /// Runs the statements, of which the last one is `LOCK_READ_ONLY`, and believes only the
    /// server that nothing can be written now.
    async fn lock_read_only(&mut self, statements: &[&str]) -> Result<(), Error> {
        let mut rows = self.wire.simple(statements).await.map_err(not_run)?;
        let read_only = rows
            .pop()
            .and_then(|row| row.into_iter().next().flatten())
            .is_some_and(|value| value == "on");
        // All other rows come from `POWERS`.
        if let Some(role) = rows.first() {
            return Err(too_powerful(role, self.wire.version));
        }
        if read_only && self.wire.state == TransactionState::Open {
            Ok(())
        } else {
            Err(Error::new(
                ErrorKind::Internal,
                "the transaction could not be made read-only, so the statement was not run",
            ))
        }
    }

    /// A statement can catch the error that comes from cancelling and go on. It ends when the
    /// server notices that nobody is there any more, which it doesn't do by itself. Servers
    /// before version 14 can't look, and neither can those on some systems.
    async fn probe_check_client(&mut self) -> Result<(), Error> {
        if self.checks_client.is_some() {
            return Ok(());
        }
        let mut works = false;
        if self.wire.version >= 14 {
            let result = self.wire.simple(&["begin", CHECK_CLIENT]).await;
            self.clean_up(&["rollback"]).await;
            works = match result {
                Ok(_) => true,
                // Not a value that this setting can have, or no such setting.
                Err(error) if matches!(error.code.as_deref(), Some("22023" | "42704")) => false,
                Err(error) => return Err(not_run(error)),
            };
        }
        self.checks_client = Some(works);
        Ok(())
    }

    /// Tells the caller what came in since the last statement, or has no other place.
    async fn send_notices(&mut self, output: &mpsc::Sender<Output>) {
        for notice in std::mem::take(&mut self.wire.notices) {
            // Nobody may be listening any more.
            let _ = output.send(Output::Notice(notice)).await;
        }
    }

    /// Texts are read and written as UTF-8 here. The server converts them to another encoding
    /// if a statement such as `set client_encoding = 'LATIN1'` asks for it, and nobody would
    /// notice that they are wrong.
    async fn restore_encoding(&mut self) {
        if std::mem::take(&mut self.wire.garbled) {
            self.wire.notices.push(notice(
                "WARNING",
                "some characters are not UTF-8 and are shown as \u{fffd}",
            ));
        }
        if !std::mem::take(&mut self.wire.was_not_utf8) {
            return;
        }
        for _ in 0..ATTEMPTS {
            if self.wire.is_utf8 || self.wire.lost {
                break;
            }
            let _ = self.wire.simple(&["set client_encoding = 'UTF8'"]).await;
        }
        self.wire.was_not_utf8 = false;
        let mut restored = notice(
            "WARNING",
            "the statement changed `client_encoding`, and Querent only works with UTF8",
        );
        restored.detail = Some(if self.wire.is_utf8 {
            "It is UTF8 again. If the same statement returned rows, their texts can be wrong."
                .to_owned()
        } else {
            self.wire.lost = true;
            "It could not be set back, so this connection was given up.".to_owned()
        });
        self.wire.notices.push(restored);
    }

    async fn statement(
        &mut self,
        text: &str,
        limits: Limits,
        ending: Ending,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        statement::run(&mut self.wire, &self.canceler, text, limits, ending, output).await
    }

    /// Ends the transaction of the driver. If that is impossible the session is lost, because
    /// the next statement would run in the wrong state.
    async fn clean_up(&mut self, statements: &[&str]) {
        for _ in 0..ATTEMPTS {
            if self.wire.lost {
                return;
            }
            let done = self.wire.simple(statements).await.is_ok();
            if done && self.wire.state == TransactionState::Idle {
                return;
            }
        }
        self.wire.lost = true;
    }

    /// A consistent view of the catalog that leaves no trace: in a transaction of its own, or
    /// behind a savepoint in the user's.
    async fn begin_describing(&mut self) -> Result<Describing, Error> {
        match self.wire.state {
            TransactionState::Idle => {
                let begin = "begin transaction isolation level repeatable read read only";
                let begun = self.wire.simple(&[begin]).await;
                if begun.is_err() {
                    self.clean_up(&["rollback"]).await;
                }
                begun?;
                Ok(Describing::Transaction)
            }
            TransactionState::Open => {
                self.wire.simple(&["savepoint querent"]).await?;
                Ok(Describing::Savepoint)
            }
            TransactionState::Failed => Err(Error::new(
                ErrorKind::Statement,
                "the transaction has failed, and the database accepts nothing before it is \
                 rolled back",
            )
            .code("25P02")),
        }
    }

    async fn end_describing(&mut self, describing: Describing) {
        self.wire.leave_safe_path();
        match describing {
            Describing::Transaction => self.clean_up(&["rollback"]).await,
            Describing::Savepoint => {
                for _ in 0..ATTEMPTS {
                    let back = ["rollback to savepoint querent", "release savepoint querent"];
                    if self.wire.lost || self.wire.simple(&back).await.is_ok() {
                        return;
                    }
                }
            }
        }
    }

    async fn describe_all(&mut self) -> Result<Catalog, Error> {
        let mut attempt = 1;
        loop {
            let describing = self.begin_describing().await?;
            let result = catalog::load(&mut self.wire).await;
            self.end_describing(describing).await;
            match result {
                // The functions that print definitions look at the present, not at the
                // transaction, and fail when somebody drops an object at that moment.
                Err(error) if attempt < ATTEMPTS && is_race(&error) => attempt += 1,
                result => return result,
            }
        }
    }

    /// Like the catalog, but without repeating: the user looks at the answer next.
    async fn describe_names(&mut self, question: &Question) -> Result<Facts, Error> {
        let describing = self.begin_describing().await?;
        let result = facts::load(&mut self.wire, question).await;
        self.end_describing(describing).await;
        result
    }

    async fn describe_one(&mut self, object: &ObjectPath) -> Result<String, Error> {
        let describing = self.begin_describing().await?;
        let result = definition::load(&mut self.wire, object).await;
        self.end_describing(describing).await;
        result
    }
}

enum Describing {
    Transaction,
    Savepoint,
}

fn is_race(error: &Error) -> bool {
    matches!(
        error.code.as_deref(),
        // Internal error ("cache lookup failed"), and tables, schemas, functions and objects
        // that don't exist.
        Some("XX000" | "42P01" | "3F000" | "42883" | "42704")
    )
}

/// The first statements would only confuse an agent, whose transactions the driver controls. The
/// exception is `prepare transaction`, which would even outlive the rollback and keep its locks.
///
/// The others are allowed in a read-only transaction, but leave something behind or lock tables.
/// To refuse them prevents accidents and is no protection, because `do` can run most of them.
fn refuse_for_agents(text: &str) -> Result<(), Error> {
    let words = first_words(text, 2);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let message = match words[..] {
        [
            "begin" | "start" | "commit" | "end" | "rollback" | "abort" | "savepoint" | "release",
            ..,
        ]
        | ["prepare", "transaction"] => {
            "sessions of agents have no transactions of their own: every statement runs in a \
             read-only transaction that is rolled back"
                .to_owned()
        }
        [
            word @ ("analyze" | "analyse" | "vacuum" | "reindex" | "cluster" | "repack"
            | "checkpoint" | "load"),
            ..,
        ] => format!("agents can only read, and `{word}` changes something in the server"),
        _ => return Ok(()),
    };
    Err(Error::new(ErrorKind::ReadOnly, message))
}

/// For the first row of `POWERS`.
fn too_powerful(role: &TextRow, version: u32) -> Error {
    let value = |index: usize| role.get(index).cloned().flatten().unwrap_or_default();
    let (login, name) = (value(0), value(1));
    let power = if value(2) == "t" {
        "is a superuser"
    } else if value(3) == "t" {
        "may replicate"
    } else {
        "may use files or programs of the server"
    };
    let reason = if login == name {
        format!("{login} {power}")
    } else {
        format!("{login} can become {name}, which {power}")
    };
    let grants = if version >= 14 {
        "grant pg_read_all_data to querent_agent;"
    } else {
        "grant usage on schema public to querent_agent;\n\
         grant select on all tables in schema public to querent_agent;"
    };
    Error::new(
        ErrorKind::Profile,
        format!(
            "agents can't run statements with this login, because the database can't keep it \
             from changing things: {reason}"
        ),
    )
    .hint(format!(
        "Create a login that can only read, and name it in `agent-login` of the connection:\n\
         create role querent_agent login password '...';\n{grants}"
    ))
}

fn set_has_no_effect() -> Notice {
    notice(
        "WARNING",
        "in sessions of agents, settings end with the statement that makes them",
    )
}

/// Waits for the end of a statement and cancels it when the time is up. Nothing comes back when
/// the statement ignores that.
async fn in_time(
    work: impl Future<Output = Result<Summary, Error>>,
    time: Option<Duration>,
    canceler: &Canceler,
) -> Option<Result<Summary, Error>> {
    let mut work = pin!(work);
    let Some(time) = time else {
        return Some(work.await);
    };
    if let Ok(result) = timeout(time, &mut work).await {
        return Some(result);
    }
    let asked = Instant::now();
    while asked.elapsed() < CANCEL_PATIENCE {
        // The first request can come before the statement. Waiting for the end of each one
        // makes sure that none of them hits the next statement.
        let _ = canceler.cancel().await;
        if let Ok(result) = timeout(CANCEL_AGAIN, &mut work).await {
            return Some(result.map_err(|error| too_long(error, time)));
        }
    }
    None
}

fn too_long(error: Error, time: Duration) -> Error {
    if error.code.as_deref() != Some(CANCELLED) {
        return error;
    }
    Error {
        kind: ErrorKind::Timeout,
        message: format!(
            "the statement was cancelled because it took longer than {} seconds",
            time.as_secs_f64()
        ),
        ..error
    }
}

#[async_trait]
impl Session for PostgresSession {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        self.busy = true;
        let canceler = Arc::clone(&self.canceler);
        let work = async {
            self.send_notices(&output).await;
            let result = self.guarded(statement, limits, &output).await;
            self.restore_encoding().await;
            self.send_notices(&output).await;
            result
        };
        let result = in_time(work, limits.time, &canceler).await;
        let Some(result) = result else {
            // Still busy, so dropping the session asks once more.
            self.wire.lost = true;
            return Err(Error::new(
                ErrorKind::Lost,
                "the statement took too long and did not react to cancelling, so its connection \
                 was given up. Whether it took effect is unknown",
            ));
        };
        self.busy = false;
        result
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        Arc::clone(&self.canceler) as Arc<dyn Cancel>
    }

    fn transaction(&self) -> TransactionState {
        if self.wire.lost {
            // The server rolls back what was open.
            return TransactionState::Idle;
        }
        self.wire.state
    }

    fn is_lost(&self) -> bool {
        self.wire.lost
    }

    fn keeps_failed_schema_changes(&self) -> bool {
        // Every one of them is a part of the transaction.
        false
    }

    fn refuses_writes(&self) -> bool {
        self.mode != Mode::ReadWrite
    }

    async fn facts(&mut self, question: &Question) -> Result<Facts, Error> {
        self.busy = true;
        let result = self.describe_names(question).await;
        self.busy = false;
        result
    }

    async fn hold(&mut self, tables: &[ObjectName]) -> Result<(), Error> {
        self.busy = true;
        let result = facts::hold(&mut self.wire, tables).await;
        self.busy = false;
        result
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        self.busy = true;
        let result = self.describe_all().await;
        self.busy = false;
        result
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        self.busy = true;
        let result = self.describe_one(object).await;
        self.busy = false;
        result
    }

    async fn for_files(&mut self) -> Result<(), Error> {
        self.busy = true;
        let result = self.wire.simple(&load::FOR_FILES).await;
        self.busy = false;
        result.map(|_| ())
    }

    async fn load(&mut self, target: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError> {
        self.busy = true;
        let result = load::load(&mut self.wire, target, rows).await;
        self.busy = false;
        result
    }

    async fn structure(&mut self, target: &LoadTarget, lock: bool) -> Result<String, Error> {
        self.busy = true;
        let result = load::structure(&mut self.wire, target, lock).await;
        self.busy = false;
        result
    }

    async fn convert(
        &mut self,
        target: &LoadTarget,
        _: bool,
        rows: &[LoadRow],
    ) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
        self.busy = true;
        let result = load::convert(&mut self.wire, target, rows).await;
        self.busy = false;
        result
    }

    async fn close(mut self: Box<Self>) {
        let _ = timeout(CLOSE_TIMEOUT, self.wire.close()).await;
    }
}

impl Drop for PostgresSession {
    /// The server notices the end of the connection only when it wants to send something. Until
    /// then a long statement would go on and keep its locks.
    fn drop(&mut self) {
        if !self.busy {
            return;
        }
        if let Ok(runtime) = Handle::try_current() {
            let canceler = Arc::clone(&self.canceler);
            runtime.spawn(async move {
                let _ = canceler.cancel().await;
                sleep(CANCEL_AGAIN).await;
                let _ = canceler.cancel().await;
            });
        }
    }
}
