//! One session of a client. A task of its own holds the connection and runs the statements,
//! one after the other in the order they came.

use std::{
    borrow::Cow,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::{FutureExt, future::BoxFuture};
use querent_core::{
    Access, Cancel, ChangeProblem, DatabaseKind, Error, ErrorKind, Limits, Notice, Row,
    Session as Database, TransactionState, plan,
};
use querent_protocol::{
    RpcError, code,
    methods::{
        ConnectionRules, PlanKind, RunParams, RunResult, SaveOutcome, SaveResult, TableName,
    },
};
use querent_sql::{Dialect, StatementClass, single_table};
use serde_json::json;
use tokio::{
    sync::{OwnedSemaphorePermit, mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::{
    Engine,
    arrange::Arranged,
    catalogs::{Change, Version},
    explain::{self, show},
    language::Unseen,
    policy,
    results::{Collector, FIRST_ROWS, Names, Results},
    room::{Room, Taken},
    save::{Order, save},
};

/// Batches between the driver and the engine.
const BATCHES: usize = 4;
/// Time between two requests to cancel the same statement.
const CANCEL_AGAIN: Duration = Duration::from_millis(500);
/// After this long without an effect the connection is given up.
const CANCEL_PATIENCE: Duration = Duration::from_secs(30);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Of each text in an error, in bytes.
const MAX_ERROR_TEXT: usize = 100_000;

pub struct Session {
    pub connection: String,
    /// As they were when the session was opened.
    pub rules: ConnectionRules,
    /// Of the profile, also from that moment.
    pub version: Version,
    jobs: mpsc::UnboundedSender<Job>,
    results: Arc<Mutex<Results>>,
}

/// With the memory that it takes until the client has read it.
pub type RunAnswer = (Result<RunResult, RpcError>, Option<Taken>);

pub type SaveAnswer = (Result<SaveResult, RpcError>, Option<Taken>);

/// Whether the client may still do this. Comes last of all, when it is the turn of the statement.
pub type Check = BoxFuture<'static, Result<(), RpcError>>;

/// Something that has the connection for itself until it is over.
pub type Work = Box<dyn for<'a> FnOnce(&'a mut dyn Database) -> BoxFuture<'a, After> + Send>;

/// What becomes of the session after such work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    GoesOn,
    /// The connection is fine, but nobody should use it any more.
    Ends,
    Lost,
}

impl After {
    pub fn usable(is_usable: bool) -> Self {
        if is_usable { Self::GoesOn } else { Self::Lost }
    }
}

enum Job {
    Run {
        params: Box<RunParams>,
        /// The result whose statement this is, with something around it.
        arranged: Option<Box<Arranged>>,
        limits: Limits,
        cancel: CancellationToken,
        room: Room,
        check: Check,
        answer: oneshot::Sender<RunAnswer>,
    },
    Work(Work),
    Save {
        order: Box<Order>,
        /// The number of the result whose place the new one takes, and where it is.
        replaces: (u64, Arc<Session>),
        cancel: CancellationToken,
        room: Room,
        check: Check,
        answer: oneshot::Sender<SaveAnswer>,
    },
    /// A question of the engine itself, with the row of the answer if there is just one.
    Ask {
        sql: String,
        answer: oneshot::Sender<Option<Row>>,
    },
    Close(oneshot::Sender<()>),
}

struct Worker {
    engine: Arc<Engine>,
    session: u64,
    connection: String,
    rules: ConnectionRules,
    results: Arc<Mutex<Results>>,
    /// The place among the sessions of agents, until the connection to the database is closed.
    /// Only agents need one.
    place: Option<OwnedSemaphorePermit>,
}

impl Session {
    /// The session ends, with a rollback, when the value is dropped.
    pub fn start(
        engine: &Arc<Engine>,
        session: u64,
        connection: String,
        (rules, version): (ConnectionRules, Version),
        database: Box<dyn Database>,
        place: Option<OwnedSemaphorePermit>,
    ) -> Self {
        let (jobs, receiver) = mpsc::unbounded_channel();
        let results = Arc::<Mutex<Results>>::default();
        info!(session, connection, kind = %rules.kind, "session opened");
        let worker = Worker {
            engine: Arc::clone(engine),
            session,
            connection: connection.clone(),
            rules,
            results: Arc::clone(&results),
            place,
        };
        engine.workers.spawn(worker.work(database, receiver));
        Self {
            connection,
            rules,
            version,
            jobs,
            results,
        }
    }

    /// Puts the statement in the queue right away. The future only waits for the answer.
    pub fn run(
        &self,
        params: RunParams,
        arranged: Option<Arranged>,
        limits: Limits,
        cancel: CancellationToken,
        room: Room,
        check: Check,
    ) -> impl Future<Output = RunAnswer> + use<> {
        let (answer, receiver) = oneshot::channel();
        let lost = lost(&self.connection);
        let sent = self.jobs.send(Job::Run {
            params: Box::new(params),
            arranged: arranged.map(Box::new),
            limits,
            cancel,
            room,
            check,
            answer,
        });
        async move {
            if sent.is_err() {
                return (Err(lost), None);
            }
            receiver.await.unwrap_or((Err(lost), None))
        }
    }

    /// Puts work in the queue, which has its own way to tell how it went. After the end of the
    /// session it is dropped.
    pub fn work(&self, work: Work) {
        let _ = self.jobs.send(Job::Work(work));
    }

    /// Reads one row in this session. `None` when the database doesn't answer with one.
    pub async fn ask(&self, sql: String) -> Option<Row> {
        let (answer, receiver) = oneshot::channel();
        self.jobs.send(Job::Ask { sql, answer }).ok()?;
        receiver.await.ok().flatten()
    }

    /// As `run`, for changes of rows.
    pub fn save(
        &self,
        order: Order,
        replaces: (u64, Arc<Session>),
        cancel: CancellationToken,
        room: Room,
        check: Check,
    ) -> impl Future<Output = SaveAnswer> + use<> {
        let (answer, receiver) = oneshot::channel();
        // Whoever hears this knows that nothing has run.
        let lost = lost(&self.connection);
        let sent = self.jobs.send(Job::Save {
            order: Box::new(order),
            replaces,
            cancel,
            room,
            check,
            answer,
        });
        async move {
            if sent.is_err() {
                return (Err(lost), None);
            }
            receiver.await.unwrap_or((Err(lost), None))
        }
    }

    /// Ends the session after the statements that are already in the queue.
    pub fn close(self: Arc<Self>) -> impl Future<Output = ()> {
        let (answer, receiver) = oneshot::channel();
        // An error, here or below, means that the session is already gone.
        let _ = self.jobs.send(Job::Close(answer));
        async move {
            let _ = receiver.await;
        }
    }

    pub fn results(&self) -> MutexGuard<'_, Results> {
        lock(&self.results)
    }
}

fn lock(results: &Mutex<Results>) -> MutexGuard<'_, Results> {
    results.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lost(connection: &str) -> RpcError {
    RpcError::new(
        code::NOT_FOUND,
        format!(
            "this session of `{connection}` is over or has lost its connection. Open a new one"
        ),
    )
}

/// Counts for as long as it lives, also when a driver panics.
struct Counted<'a>(&'a AtomicUsize);

impl<'a> Counted<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How a statement ended, apart from its rows.
pub enum Ended {
    Normally(Result<querent_core::Summary, Error>),
    /// It ignored all requests to stop.
    GivenUp,
    /// It was the plan of a statement, and what the session did for it can't be taken back.
    NotUndone,
}

impl Worker {
    async fn work(self, mut database: Box<dyn Database>, mut jobs: mpsc::UnboundedReceiver<Job>) {
        let _counted = Counted::new(&self.engine.sessions);
        let mut schema_changed = false;
        let mut unseen = Unseen::default();
        let mut closing = None;
        let mut usable = true;
        // Whether a temporary table can stand in front of another one of the same name.
        let mut may_hide = false;
        // How often a statement can have changed the settings of the session.
        let mut settings = 0;
        // What names mean here, and how that was before the open transaction.
        let mut names = Names {
            session: self.session,
            changes: 0,
        };
        let mut before_transaction = 0;
        while let Some(job) = jobs.recv().await {
            let (params, arranged, limits, cancel, room, check, answer) = match job {
                Job::Close(answer) => {
                    closing = Some(answer);
                    break;
                }
                Job::Work(work) => {
                    let done = AssertUnwindSafe(work(&mut *database)).catch_unwind().await;
                    // It has set how values are written, for files.
                    settings += 1;
                    // An import can also create a table.
                    names.changes += 1;
                    match done.unwrap_or(After::Lost) {
                        After::GoesOn => continue,
                        After::Ends => break,
                        After::Lost => {
                            usable = false;
                            info!(session = self.session, "session lost its connection");
                            break;
                        }
                    }
                }
                Job::Ask { sql, answer } => {
                    let (row, is_usable) = ask(&mut *database, &sql).await;
                    let _ = answer.send(row);
                    if !is_usable {
                        usable = false;
                        break;
                    }
                    continue;
                }
                Job::Save {
                    order,
                    replaces,
                    cancel,
                    room,
                    check,
                    answer,
                } => {
                    let mut checked = cancel.run_until_cancelled(check).await;
                    if may_hide {
                        checked = Some(Err(RpcError::new(code::REFUSED, MAY_HIDE)));
                    }
                    if let Some(Err(error)) = checked {
                        let _ = answer.send((Err(error), None));
                        continue;
                    }
                    let (result, owner) = (&order.result, &replaces.1);
                    let same_session = Arc::ptr_eq(&owner.results, &self.results);
                    let same_settings = same_session && result.settings == settings;
                    let is_doubtful = !same_settings && !order.any_settings;
                    if is_doubtful && !order.plan.settings.is_empty() {
                        let problems = order.plan.settings;
                        let mut refused = not_saved(problems, database.transaction());
                        refused.needs_settings = true;
                        let _ = answer.send((Ok(refused), None));
                        continue;
                    }
                    let saved = self.save(&mut *database, &order, replaces, &cancel, &room);
                    let result;
                    (result, usable) = AssertUnwindSafe(saved)
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| ((Ok(crashed_while_saving()), None), false));
                    let _ = answer.send(result);
                    if !usable {
                        info!(session = self.session, "session lost its connection");
                        break;
                    }
                    continue;
                }
                Job::Run {
                    params,
                    arranged,
                    limits,
                    cancel,
                    room,
                    check,
                    answer,
                } => (params, arranged, limits, cancel, room, check, answer),
            };
            let checked = cancel.run_until_cancelled(check).await;
            let refused = if cancel.is_cancelled() {
                let error = Error::new(ErrorKind::Cancelled, "cancelled before it started");
                Some(failure(error, database.transaction(), &[]))
            } else {
                checked.and_then(Result::err)
            };
            if let Some(error) = refused {
                let _ = answer.send((Err(error), None));
                continue;
            }
            if params.needs_escapes && self.rules.kind == DatabaseKind::Mysql {
                let mode = ask(&mut *database, "select @@sql_mode").await;
                let (row, is_usable) = mode;
                let mode = row.as_ref().and_then(|row| row.first()?.as_str());
                if mode.is_none_or(|mode| mode.contains("NO_BACKSLASH_ESCAPES")) {
                    let message = "a value has a backslash, and this session has \
                                   `NO_BACKSLASH_ESCAPES` in its `sql_mode`, with which it would be \
                                   stored twice. Nothing was run";
                    let error = Error::new(ErrorKind::Unsupported, message);
                    let error = failure(error, database.transaction(), &[]);
                    let _ = answer.send((Err(error), None));
                    if !is_usable {
                        usable = false;
                        break;
                    }
                    continue;
                }
            }
            if let Some(arranged) = &arranged
                && let Err(error) = arranged.check_names(names)
            {
                let error = failure(error, database.transaction(), &[]);
                let _ = answer.send((Err(error), None));
                continue;
            }
            let has_open_changes = names.changes > before_transaction;
            let renames = can_change_names(&params.sql, self.rules.kind, has_open_changes);
            names.changes += u64::from(renames);
            may_hide |= can_hide_tables(&params.sql, self.rules.kind);
            let sets = can_change_settings(&params.sql, self.rules.kind, settings > 0);
            settings += u64::from(sets);
            let seen = (may_hide, settings, names);
            let what = (&*params, arranged);
            let executed = self.execute(&mut *database, what, limits, &cancel, &room, seen);
            let result;
            (result, usable) = AssertUnwindSafe(executed)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| {
                    let error = Error::new(
                        ErrorKind::Lost,
                        "a part of the engine crashed, and the connection is gone. Whether the \
                         statement took effect is unknown",
                    );
                    let error = failure(error, TransactionState::Idle, &[]);
                    ((Err(error), None), false)
                });
            // What an agent does is rolled back, so nobody ever sees it.
            if self.place.is_none()
                && result.0.is_ok()
                && querent_sql::classify(&params.sql, self.rules.kind) == StatementClass::Schema
            {
                schema_changed = true;
                unseen.ran(&params.sql, self.rules.kind);
            }
            // Nobody else sees the change before the transaction ends.
            let idle = database.transaction() == TransactionState::Idle;
            if idle {
                before_transaction = names.changes;
                unseen.transaction_ended();
            }
            if schema_changed && idle {
                schema_changed = false;
                self.engine.catalogs.mark_changed(&self.connection);
            }
            self.tell_unseen(&unseen);
            // The client may be gone.
            let _ = answer.send(result);
            if !usable {
                info!(session = self.session, "session lost its connection");
                break;
            }
        }
        self.tell_unseen(&Unseen::default());
        // Whoever still waits in the queue learns that the session is gone.
        drop(jobs);
        if usable && timeout(CLOSE_TIMEOUT, database.close()).await.is_err() {
            info!(session = self.session, "session did not close in time");
        }
        info!(session = self.session, "session closed");
        if let Some(answer) = closing {
            let _ = answer.send(());
        }
    }

    /// Tells the language servers what no catalog can have, so that they don't call it missing.
    fn tell_unseen(&self, unseen: &Unseen) {
        let language = &self.engine.language;
        if language.set_unseen(&self.connection, self.session, unseen) {
            let change = Change::Catalog(self.connection.clone());
            self.engine.catalogs.announce(change);
        }
    }

    async fn save(
        &self,
        database: &mut dyn Database,
        order: &Order,
        (replaced, owner): (u64, Arc<Session>),
        cancel: &CancellationToken,
        room: &Room,
    ) -> (SaveAnswer, bool) {
        let started = Instant::now();
        let saved = save(database, order, cancel).await;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        info!(
            session = self.session,
            elapsed_ms,
            changes = order.plan.steps.len(),
            outcome = ?saved.outcome,
            "rows saved"
        );
        let mut answer = SaveResult {
            outcome: saved.outcome,
            problems: saved.problems,
            error: saved.error.map(shortened),
            result: None,
            rows: Vec::new(),
            row_count: 0,
            incomplete: saved.incomplete,
            notes: saved.notes,
            elapsed_ms,
            notices: saved.notices,
            transaction: saved.transaction,
            lost: !saved.usable,
            needs_settings: false,
        };
        for problem in &mut answer.problems {
            problem.error = problem.error.take().map(shortened);
        }
        let mut taken = None;
        if let Some(result) = saved.result {
            let result = Arc::new(result);
            let id = self.engine.next_id();
            {
                let mut results = owner.results();
                results.remove(replaced);
                results.add(id, Arc::clone(&result));
                if answer.outcome == SaveOutcome::NotSaved {
                    results.hold(id);
                }
            }
            let page = result.page(0, FIRST_ROWS);
            taken = room.take(page.size).await;
            answer.result = Some(id);
            answer.row_count = result.len();
            answer.rows = page.rows.into_iter().map(Cow::into_owned).collect();
        }
        ((Ok(answer), taken), saved.usable)
    }

    /// The answer for the client, and whether the connection is still usable.
    async fn execute(
        &self,
        database: &mut dyn Database,
        (params, arranged): (&RunParams, Option<Box<Arranged>>),
        limits: Limits,
        cancel: &CancellationToken,
        room: &Room,
        (may_hide, settings, names): (bool, u64, Names),
    ) -> (RunAnswer, bool) {
        let started = Instant::now();
        let mut collector = Collector::default();
        let schema = database.current_schema();
        // In PostgreSQL, a mistake ends the open transaction with all that it has changed. Nobody
        // expects that of a filter.
        let is_guarded = arranged.is_some()
            && self.rules.kind == DatabaseKind::Postgres
            && database.transaction() == TransactionState::Open
            && ask(database, "savepoint querent_rows").await.1;
        let ended = match params.plan {
            Some(PlanKind::Shown) => {
                let (sql, rules) = (&params.sql, &self.rules);
                show(database, rules, sql, limits, cancel, &mut collector).await
            }
            _ => run(database, &params.sql, limits, cancel, &mut collector).await,
        };
        if is_guarded && !matches!(ended, Ended::GivenUp | Ended::NotUndone) {
            if database.transaction() == TransactionState::Failed {
                ask(database, "rollback to savepoint querent_rows").await;
            }
            ask(database, "release savepoint querent_rows").await;
        }
        let ended = match ended {
            Ended::Normally(Ok(_)) if params.plan == Some(PlanKind::Measured) => {
                let (kind, sql) = (self.rules.kind, &params.sql);
                let problem = explain::not_measured(kind, sql, &collector.rows);
                problem.map_or(ended, |error| Ended::Normally(Err(error)))
            }
            ended => ended,
        };
        // A function in the statement can have changed it, and then nobody knows when.
        let schema = schema.filter(|before| database.current_schema().as_ref() == Some(before));
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let rows = collector.rows.len();
        let usable = matches!(ended, Ended::Normally(_)) && !database.is_lost();
        // Without a connection there is none, whatever the driver has seen last.
        let transaction = if usable {
            database.transaction()
        } else {
            TransactionState::Idle
        };
        let error = match ended {
            Ended::Normally(Ok(summary)) => {
                info!(session = self.session, elapsed_ms, rows, "statement done");
                let has_rows = collector.columns.is_some();
                let notices_size = collector.notices_size;
                let mut notices = collector.take_notices();
                let answer = params.plan.map(|how| {
                    notices = plan::remarks(std::mem::take(&mut notices));
                    let columns = collector.columns.as_deref().unwrap_or_default();
                    explain::answer(self.rules.kind, how, &params.sql, columns, &collector.rows)
                });
                let (plan, is_cut) = answer.unzip();
                let truncated = summary.truncated || collector.full || is_cut == Some(true);
                let mut stored =
                    collector.into_result(&params.sql, schema, limits.cell, params.show_cell);
                stored.may_hide = may_hide;
                stored.settings = settings;
                stored.names = names;
                stored.needs_escapes = params.needs_escapes;
                stored.truncated = truncated;
                if let Some(arranged) = arranged {
                    stored = match arranged.finish(stored).await {
                        Ok(stored) => stored,
                        Err(error) => {
                            return ((Err(failure(error, transaction, &notices)), None), usable);
                        }
                    };
                }
                let stored = Arc::new(stored);
                let result = has_rows.then(|| {
                    let id = self.engine.next_id();
                    lock(&self.results).add(id, Arc::clone(&stored));
                    id
                });
                let page = stored.page(0, FIRST_ROWS);
                // The next statement has to wait too. Otherwise a client that doesn't read
                // could pile up any number of answers.
                let plan_size = plan.as_ref().and_then(|plan| plan.text.as_ref());
                let plan_size = plan_size.map_or(0, String::len);
                let taken = room.take(page.size + notices_size + plan_size).await;
                let columns = has_rows.then(|| stored.columns.clone());
                let table = Dialect::of(self.rules.kind)
                    .and_then(|dialect| {
                        single_table(columns.as_deref()?, &stored.statement, dialect)
                    })
                    .map(|source| TableName {
                        schema: source.schema.clone(),
                        name: source.relation.clone(),
                    });
                let result = RunResult {
                    result,
                    table,
                    columns,
                    rows: page.rows.into_iter().map(Cow::into_owned).collect(),
                    row_count: stored.len(),
                    truncated,
                    affected: summary.affected,
                    elapsed_ms,
                    notices,
                    transaction,
                    plan,
                };
                return ((Ok(result), taken), usable);
            }
            Ended::Normally(Err(error)) => error,
            Ended::GivenUp => Error::new(
                ErrorKind::Lost,
                "the statement did not react to cancelling, so its connection was dropped. Whether \
                 it took effect is unknown",
            ),
            Ended::NotUndone => Error::new(
                ErrorKind::Lost,
                "what it took to plan the statement could not be taken back, so its connection was \
                 dropped. With it, the database undoes what wasn't saved",
            ),
        };
        info!(
            session = self.session,
            elapsed_ms,
            rows,
            kind = ?error.kind,
            code = error.code,
            "statement failed"
        );
        let error = match &arranged {
            Some(arranged) => arranged.explain(error),
            None => error,
        };
        let taken = room.take(collector.notices_size).await;
        let error = failure(error, transaction, &collector.take_notices());
        ((Err(error), taken), usable)
    }
}

/// Adds to the error what the client would have learned from a result. A cancelled statement
/// gets no `code::CANCELLED`: Neovim drops such an answer silently, and then nobody would know
/// that the statement is over and its transaction has failed.
pub fn failure(error: Error, transaction: TransactionState, notices: &[Notice]) -> RpcError {
    let mut error = RpcError::from(shortened(error));
    if let Some(data) = &mut error.data {
        data["transaction"] = json!(transaction);
        if !notices.is_empty() {
            data["notices"] = json!(notices);
        }
    }
    error
}

/// A statement can put any amount of data into its error, but the answer has to arrive.
fn shortened(mut error: Error) -> Error {
    let more = [&mut error.detail, &mut error.hint].into_iter().flatten();
    for text in more.chain([&mut error.message]) {
        if text.len() > MAX_ERROR_TEXT {
            text.truncate(text.floor_char_boundary(MAX_ERROR_TEXT));
            text.push('…');
        }
    }
    error
}

/// For whoever wants to change rows in such a session.
pub const MAY_HIDE: &str = "something that ran before in this session can have made a temporary table, which hides another \
     one of the same name. Read the rows in another file";

/// Only in MySQL, where the server names a temporary table like any other. A procedure can make
/// one too.
fn can_hide_tables(sql: &str, kind: DatabaseKind) -> bool {
    let sql = sql.to_ascii_lowercase();
    let first = sql
        .trim_start()
        .split(|c: char| !c.is_ascii_alphabetic())
        .next();
    kind == DatabaseKind::Mysql
        && (sql.contains("temporary") || matches!(first, Some("call" | "execute")))
}

/// `set time_zone`, and whatever can do the same out of sight.
fn can_change_settings(sql: &str, kind: DatabaseKind, has_before: bool) -> bool {
    match querent_sql::classify(sql, kind) {
        StatementClass::Unknown => true,
        // `set local` ends here, and a `rollback` takes back what was set.
        StatementClass::Transaction => has_before,
        _ => {
            let sql = sql.to_ascii_lowercase();
            let words: Vec<&str> = sql.split_whitespace().collect();
            sql.contains("set_config") || words.windows(2).any(|pair| pair == ["alter", "session"])
        }
    }
}

/// Whether a statement can give the names of tables another meaning in its session: another current
/// schema, a temporary table, or one that comes first in the `search_path`. In doubt it can, as
/// with any function or procedure that isn't known. `has_open_changes`: one before it in the same
/// transaction did, and the end of that can undo it.
///
/// What a trigger does isn't seen here, nor in a write of Oracle a function without parentheses.
fn can_change_names(sql: &str, kind: DatabaseKind, has_open_changes: bool) -> bool {
    match querent_sql::classify(sql, kind) {
        StatementClass::Read => false,
        StatementClass::Write => querent_sql::write_calls_unknown(sql, kind),
        StatementClass::Transaction => {
            has_open_changes && matches!(kind, DatabaseKind::Postgres | DatabaseKind::Sqlite)
        }
        // `alter session` is among those that change the schema.
        StatementClass::Schema | StatementClass::Unknown => !only_sets_something_else(sql),
    }
}

/// `set time_zone = '+00:00'`, `set @id = 5` and others that have nothing to do with names.
fn only_sets_something_else(sql: &str) -> bool {
    // A function could do anything, and behind a comma comes another setting.
    if sql
        .trim_end()
        .trim_end_matches(';')
        .contains(['(', ',', ';'])
    {
        return false;
    }
    let sql = sql.to_ascii_lowercase();
    let words = sql.split(|c: char| c.is_whitespace() || matches!(c, '=' | ';'));
    let mut words = words.filter(|word| !word.is_empty());
    let name = match words.next() {
        Some("set") => words.find(|word| !matches!(*word, "session" | "local")),
        Some("alter") => (words.next() == Some("session") && words.next() == Some("set"))
            .then(|| words.next())
            .flatten()
            .filter(|name| name.starts_with("nls_")),
        _ => None,
    };
    let name = name.unwrap_or_default().trim_end_matches(':');
    let is_variable = name.starts_with('@') && !name.starts_with("@@");
    let harmless = [
        "timezone",
        "time_zone",
        "time",
        "datestyle",
        "intervalstyle",
        "statement_timeout",
        "lock_timeout",
        "client_min_messages",
        "names",
        "foreign_key_checks",
        "unique_checks",
    ];
    is_variable || name.starts_with("nls_") || harmless.contains(&name)
}

/// Nobody knows how far it had come.
fn crashed_while_saving() -> SaveResult {
    SaveResult {
        outcome: SaveOutcome::Unknown,
        error: Some(Error::new(
            ErrorKind::Lost,
            "a part of the engine crashed, and the connection is gone",
        )),
        lost: true,
        ..not_saved(Vec::new(), TransactionState::Idle)
    }
}

fn not_saved(problems: Vec<ChangeProblem>, transaction: TransactionState) -> SaveResult {
    SaveResult {
        outcome: SaveOutcome::NotSaved,
        problems,
        error: None,
        result: None,
        rows: Vec::new(),
        row_count: 0,
        incomplete: false,
        notes: Vec::new(),
        elapsed_ms: 0,
        notices: Vec::new(),
        transaction,
        lost: false,
        needs_settings: false,
    }
}

pub async fn run(
    database: &mut dyn Database,
    sql: &str,
    limits: Limits,
    cancel: &CancellationToken,
    collector: &mut Collector,
) -> Ended {
    let (sender, mut receiver) = mpsc::channel(BATCHES);
    let done = CancellationToken::new();
    let mut stopping = stop_when_cancelled(database.canceler(), cancel.clone(), done.clone());
    let mut running = database.run(sql, limits, sender);
    let ended = loop {
        tokio::select! {
            result = &mut running => {
                break Ended::Normally(result.map_err(Error::while_connected));
            }
            Some(output) = receiver.recv() => {
                collector.add(output);
                if collector.full {
                    // Tells the driver to stop, see the contract of `run`.
                    receiver.close();
                }
            }
            // It returns before `done` only when it has given up.
            _ = &mut stopping => return Ended::GivenUp,
        }
    };
    drop(running);
    while let Ok(output) = receiver.try_recv() {
        collector.add(output);
    }
    // A request to cancel that is still on its way must not hit the next statement.
    done.cancel();
    let _ = stopping.await;
    ended
}

/// Reads one row. `None` when the database doesn't answer with one. Also whether the connection is
/// still usable.
async fn ask(database: &mut dyn Database, sql: &str) -> (Option<Row>, bool) {
    let mut collector = Collector::default();
    let limits = Limits {
        may_write: false,
        ..Limits::default()
    };
    let never = CancellationToken::new();
    let ended = run(&mut *database, sql, limits, &never, &mut collector).await;
    let row = (collector.rows.len() == 1).then(|| collector.rows.remove(0));
    (row, !matches!(ended, Ended::GivenUp) && !database.is_lost())
}

/// Once `cancel` fires, asks the database to stop until `done` fires. A single request can come
/// before the statement has even reached the database, where it has no effect.
pub fn stop_when_cancelled(
    canceler: Arc<dyn Cancel>,
    cancel: CancellationToken,
    done: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = done.cancelled() => return,
        }
        let asked = Instant::now();
        while asked.elapsed() < CANCEL_PATIENCE {
            // It may fail because the statement is already over. If not, the next one follows.
            let _ = timeout(CANCEL_TIMEOUT, canceler.cancel()).await;
            if timeout(CANCEL_AGAIN, done.cancelled()).await.is_ok() {
                return;
            }
        }
    })
}

/// What a client asks for, within what it may have.
pub fn limits(role: policy::Role, rules: &ConnectionRules, params: &RunParams) -> Limits {
    let usual = Limits::default();
    let writable = role == policy::Role::User && rules.access == Access::ReadWrite;
    Limits {
        rows: params.max_rows.unwrap_or(usual.rows),
        cell: params.max_cell.unwrap_or(usual.cell),
        time: policy::time_limit(role),
        may_write: writable && querent_sql::classify(&params.sql, rules.kind).may_write(),
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use querent_core::{
        AgentAccess, DatabaseKind, Output, Summary,
        catalog::{Catalog, ObjectPath},
    };
    use tokio::time::sleep;

    use super::*;

    #[test]
    fn what_can_give_a_name_another_meaning_is_noticed() {
        use DatabaseKind::{Mysql, Oracle, Postgres, Sqlite};
        for (kind, sql) in [
            (Mysql, "use other"),
            (Mysql, "USE `other`;"),
            (Mysql, "create temporary table t (id int)"),
            (Mysql, "drop temporary table t"),
            (Mysql, "call anything()"),
            (Mysql, "select my_function(1)"),
            (Mysql, "insert into t (id) values (my_function(1))"),
            (Mysql, "set @x = my_function()"),
            (Mysql, "set @x = 1, sql_mode = 'ANSI_QUOTES'"),
            (Mysql, "set @@sql_mode = 'ANSI_QUOTES'"),
            (Postgres, "set search_path = other"),
            (Postgres, "SET LOCAL \"search_path\" TO other"),
            (Postgres, "set schema 'other'"),
            (Postgres, "set role other"),
            (Postgres, "set session authorization other"),
            (Postgres, "reset all"),
            (Postgres, "discard all"),
            (Postgres, "select set_config('search_path', 'other', false)"),
            (Postgres, "select * into temp t from other.t"),
            (Postgres, "create temp table t as select 1"),
            (Postgres, "do $$ begin end $$"),
            (Postgres, "alter table t rename to u"),
            (Oracle, "alter session set current_schema = other"),
            (Oracle, "begin anything; end;"),
            (Oracle, "create private temporary table ora$ptt_t (id int)"),
            (Sqlite, "attach 'x.db' as x"),
            (Sqlite, "create temp table t (id int)"),
        ] {
            assert!(can_change_names(sql, kind, false), "{kind:?}: {sql}");
        }
        for (kind, sql) in [
            (Mysql, "select * from t"),
            (Mysql, "insert into t values (1)"),
            (
                Mysql,
                "insert into t (id, name) values (1, concat('a', 'b'))",
            ),
            (Mysql, "set @x = 5;"),
            (Mysql, "set @x := 'a'"),
            (Mysql, "set time_zone = '+00:00'"),
            (Mysql, "start transaction"),
            (Postgres, "update t set a = lower(b)"),
            (Postgres, "set timezone to 'UTC'"),
            (Postgres, "set time zone 'UTC'"),
            (Postgres, "set local statement_timeout = 5"),
            (Postgres, "commit"),
            (Oracle, "alter session set nls_date_format = 'YYYY'"),
            (Sqlite, "delete from t"),
        ] {
            assert!(!can_change_names(sql, kind, false), "{kind:?}: {sql}");
        }
        // The end of a transaction takes back what was set in it, but not in all databases.
        for (kind, expected) in [(Postgres, true), (Sqlite, true), (Mysql, false)] {
            assert_eq!(can_change_names("rollback", kind, true), expected);
        }
    }

    /// Reacts only to the request to cancel with this number, with an error of this kind.
    struct Stubborn {
        reacts_to: usize,
        kind: ErrorKind,
        requests: Arc<Requests>,
    }

    #[derive(Default)]
    struct Requests(AtomicUsize);

    #[async_trait]
    impl Cancel for Requests {
        async fn cancel(&self) -> Result<(), Error> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[async_trait]
    impl Database for Stubborn {
        async fn run(
            &mut self,
            _: &str,
            _: Limits,
            _: mpsc::Sender<Output>,
        ) -> Result<Summary, Error> {
            while self.requests.0.load(Ordering::SeqCst) < self.reacts_to {
                sleep(Duration::from_millis(10)).await;
            }
            Err(Error::new(self.kind, "stopped"))
        }

        fn canceler(&self) -> Arc<dyn Cancel> {
            Arc::clone(&self.requests) as Arc<dyn Cancel>
        }

        fn transaction(&self) -> TransactionState {
            TransactionState::Idle
        }

        fn is_lost(&self) -> bool {
            false
        }

        async fn catalog(&mut self) -> Result<Catalog, Error> {
            Ok(Catalog::default())
        }

        async fn definition(&mut self, _: &ObjectPath) -> Result<String, Error> {
            Ok(String::new())
        }

        async fn close(self: Box<Self>) {}
    }

    async fn cancel_at_once(reacts_to: usize, kind: ErrorKind) -> (Ended, usize) {
        let requests = Arc::<Requests>::default();
        let mut database = Stubborn {
            reacts_to,
            kind,
            requests: Arc::clone(&requests),
        };
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut collector = Collector::default();
        let limits = Limits::default();
        let ended = run(&mut database, "x", limits, &cancel, &mut collector).await;
        (ended, requests.0.load(Ordering::SeqCst))
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_to_cancel_that_comes_too_early_is_repeated() {
        let (ended, requests) = cancel_at_once(3, ErrorKind::Cancelled).await;
        assert!(matches!(ended, Ended::Normally(Err(_))));
        assert_eq!(requests, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_statement_cannot_fail_as_if_there_were_no_connection() {
        for (from_driver, expected) in [
            (ErrorKind::Tunnel, ErrorKind::Statement),
            (ErrorKind::Unreachable, ErrorKind::Statement),
            (ErrorKind::Authentication, ErrorKind::Statement),
            (ErrorKind::Tls, ErrorKind::Statement),
            (ErrorKind::NoDatabase, ErrorKind::Statement),
            (ErrorKind::Lost, ErrorKind::Lost),
        ] {
            let (ended, _) = cancel_at_once(1, from_driver).await;
            let Ended::Normally(Err(error)) = ended else {
                panic!("{from_driver:?} got lost");
            };
            assert_eq!(error.kind, expected);
        }
    }

    #[test]
    fn an_error_of_any_size_becomes_a_small_answer() {
        let error = Error::new(ErrorKind::Statement, "ü".repeat(1 << 20)).detail("x");
        let error = failure(error, TransactionState::Failed, &[]);
        assert!(serde_json::to_string(&error).unwrap().len() < 3 * MAX_ERROR_TEXT);
        let error = error.database_error().unwrap();
        assert!(error.message.starts_with("üü") && error.message.ends_with("ü…"));
        assert_eq!(error.detail.unwrap(), "x");
    }

    #[test]
    fn what_can_change_the_settings_of_a_session_is_told() {
        use DatabaseKind::{Mysql, Oracle, Postgres};
        for (kind, sql) in [
            (Postgres, "-- mine\nset datestyle = 'SQL, DMY'"),
            (Postgres, "reset all"),
            (Postgres, "do 'begin end'"),
            (Postgres, "select set_config('TimeZone', 'UTC', false)"),
            (Mysql, "set time_zone = '+05:00'"),
            (Mysql, "call p()"),
            (Oracle, "alter session set time_zone = 'UTC'"),
        ] {
            assert!(can_change_settings(sql, kind, false), "{sql}");
        }
        for sql in [
            "select 1",
            "update t set a = 1",
            "insert into t values (1)",
            "commit",
        ] {
            assert!(!can_change_settings(sql, Postgres, false), "{sql}");
        }
        assert!(can_change_settings("rollback", Postgres, true));
    }

    #[test]
    fn only_sessions_that_can_write_let_statements_finish() {
        let may_write = |role, access| {
            let rules = ConnectionRules {
                kind: DatabaseKind::Demo,
                access,
                agents: AgentAccess::Rows,
                production: false,
            };
            limits(role, &rules, &RunParams::new(1, "delete from orders")).may_write
        };
        assert!(may_write(policy::Role::User, Access::ReadWrite));
        assert!(!may_write(policy::Role::User, Access::ReadOnly));
        assert!(!may_write(policy::Role::Agent, Access::ReadWrite));
    }

    #[tokio::test(start_paused = true)]
    async fn a_statement_that_cannot_be_cancelled_is_given_up() {
        let started = Instant::now();
        let (ended, _) = cancel_at_once(usize::MAX, ErrorKind::Cancelled).await;
        assert!(matches!(ended, Ended::GivenUp));
        assert!(started.elapsed() < CANCEL_PATIENCE * 2);
    }
}
