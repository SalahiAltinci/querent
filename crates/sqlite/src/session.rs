//! A session: a thread that owns the connection, and the async side that sends it work.
//!
//! In a session for an agent the file is open for reading only, an authorizer refuses whatever
//! is not reading, and every statement runs in a transaction that is rolled back.

use std::{
    collections::HashSet,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use querent_core::{
    Access, Cancel, Converted, Error, ErrorKind, Limits, LoadError, LoadRow, LoadTarget, Output,
    Profile, Purpose, Session, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    facts::{Facts, Question},
};
use rusqlite::{Connection, InterruptHandle, hooks::AuthAction};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

use crate::{
    catalog,
    connect::{self, Files},
    error::{from_sqlite, internal},
    facts, load, run,
};

/// The stack of the thread that runs SQLite, which calls itself once per level of what it
/// reads. A stack that overflows ends the whole engine. It is only reserved: memory is used as
/// far as a statement goes. Measured on arm64, in debug and release builds, the deepest that
/// SQLite's own limits allow needs:
///
/// - a `like` or `glob` pattern of 50,000 bytes: 4 MB,
/// - triggers or cascading foreign keys, 1,000 in a chain: 2 MB,
/// - views, common table expressions, `json` and compound `select`: 1 MB,
/// - generated columns that use each other, up to [`connect::LONGEST_TABLE`]: 33 MB, and
///   twice that if every byte of the definition is a level of its own.
///
/// `create table` compiles them too, so the text of such a statement has the same limit.
const STACK: usize = 128 << 20;
const CONNECT: Duration = Duration::from_secs(15);
/// The longest that the catalog or a definition may take.
const CATALOG: Duration = Duration::from_secs(30);

/// What the canceler and the handlers of SQLite share with the thread.
#[derive(Default)]
pub struct Control {
    cancelled: AtomicBool,
    /// Set for good when the session is dropped. The thread may then still be on its way to a
    /// statement, so this can't be a request to interrupt, which only reaches a running one.
    dropped: AtomicBool,
    deadline: Mutex<Option<Instant>>,
    /// True while a request to cancel may interrupt. It is held while interrupting, so that
    /// none arrives at what the driver does afterwards.
    running: Mutex<bool>,
    interrupt: OnceLock<InterruptHandle>,
}

impl Control {
    fn start(&self, time: Option<Duration>) {
        let mut running = lock(&self.running);
        self.cancelled.store(false, Ordering::SeqCst);
        *lock(&self.deadline) = time.map(|time| Instant::now() + time);
        *running = true;
    }

    /// Returns why the work was stopped, if it was.
    fn finish(&self) -> Option<ErrorKind> {
        let mut running = lock(&self.running);
        *running = false;
        let cancelled = self.cancelled.swap(false, Ordering::SeqCst);
        let late = lock(&self.deadline)
            .take()
            .is_some_and(|deadline| Instant::now() >= deadline);
        match (cancelled, late) {
            (true, _) => Some(ErrorKind::Cancelled),
            (false, true) => Some(ErrorKind::Timeout),
            (false, false) => None,
        }
    }

    /// Brings the time limit of what is running closer.
    pub fn stop_within(&self, time: Duration) {
        let mut deadline = lock(&self.deadline);
        let sooner = Instant::now() + time;
        *deadline = Some(deadline.map_or(sooner, |deadline| deadline.min(sooner)));
    }

    pub fn was_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn should_stop(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.dropped.load(Ordering::SeqCst)
            || lock(&self.deadline).is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn interrupt(&self) {
        let running = lock(&self.running);
        if *running {
            self.cancelled.store(true, Ordering::SeqCst);
            if let Some(handle) = self.interrupt.get() {
                handle.interrupt();
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the authorizer reads and writes.
#[derive(Default)]
pub struct Guard {
    /// Set while the statement of an agent is prepared and runs.
    pub agent: AtomicBool,
    pub denied: AtomicBool,
    /// The statement inserts, updates or deletes rows of a table of the user.
    pub rows_changed: AtomicBool,
    pub schema_changed: AtomicBool,
    /// The statement creates or changes a table.
    pub table_changed: AtomicBool,
    /// See `Session::for_files`.
    pub for_files: AtomicBool,
    /// For agents, the shadow tables of virtual tables.
    pub shadows: OnceLock<HashSet<String>>,
}

impl Guard {
    /// The module `rtree` prepares its statements that write as soon as it is used, also for
    /// reading. They never run: the file is open for reading, and in defensive mode nobody but
    /// the module itself may write to these tables.
    pub fn is_for_shadow_table(&self, action: &AuthAction<'_>) -> bool {
        use AuthAction as A;
        let (A::Insert { table_name } | A::Delete { table_name } | A::Update { table_name, .. }) =
            action
        else {
            return false;
        };
        self.shadows
            .get()
            .is_some_and(|shadows| shadows.contains(*table_name))
    }

    pub fn note(&self, action: &AuthAction<'_>) {
        use AuthAction as A;
        if matches!(
            action,
            A::CreateTable { .. } | A::CreateTempTable { .. } | A::AlterTable { .. }
        ) {
            self.table_changed.store(true, Ordering::Relaxed);
        }
        match action {
            A::Insert { table_name } | A::Delete { table_name } | A::Update { table_name, .. }
                if !table_name.starts_with("sqlite_") =>
            {
                self.rows_changed.store(true, Ordering::Relaxed);
            }
            A::CreateTable { .. }
            | A::CreateTempTable { .. }
            | A::CreateIndex { .. }
            | A::CreateTempIndex { .. }
            | A::CreateView { .. }
            | A::CreateTempView { .. }
            | A::CreateTrigger { .. }
            | A::CreateTempTrigger { .. }
            | A::CreateVtable { .. }
            | A::DropTable { .. }
            | A::DropTempTable { .. }
            | A::DropIndex { .. }
            | A::DropTempIndex { .. }
            | A::DropView { .. }
            | A::DropTempView { .. }
            | A::DropTrigger { .. }
            | A::DropTempTrigger { .. }
            | A::DropVtable { .. }
            | A::AlterTable { .. } => self.schema_changed.store(true, Ordering::Relaxed),
            _ => {}
        }
    }
}

/// What the thread owns.
struct Worker {
    connection: Connection,
    purpose: Purpose,
    access: Access,
    control: Arc<Control>,
    guard: Arc<Guard>,
    attached: Vec<String>,
}

impl Worker {
    /// Runs work that can be cancelled and has a time limit.
    fn limited<T>(
        &mut self,
        time: Option<Duration>,
        work: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.control.start(time);
        if self.control.dropped.load(Ordering::SeqCst) {
            // Nobody waits for it any more.
            self.control.finish();
            return Err(Error::new(ErrorKind::Cancelled, "cancelled"));
        }
        let result = work(self);
        let stopped = self.control.finish();
        result.map_err(|mut error| {
            // An interrupted statement and a wait for a lock that was given up look alike.
            let interrupted =
                error.kind == ErrorKind::Cancelled || error.code.as_deref() == Some("SQLITE_BUSY");
            match stopped {
                Some(ErrorKind::Timeout) if interrupted => {
                    Error::new(ErrorKind::Timeout, "the statement took too long")
                }
                Some(ErrorKind::Cancelled) if interrupted => {
                    Error::new(ErrorKind::Cancelled, "cancelled")
                }
                _ => {
                    if error.kind == ErrorKind::Cancelled {
                        error.kind = ErrorKind::Statement;
                    }
                    error
                }
            }
        })
    }

    fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        let agent = self.purpose == Purpose::Agent;
        let read_only = !agent && self.access == Access::ReadOnly;
        if agent {
            self.connection
                .execute_batch("begin")
                .map_err(|error| from_sqlite(error, ""))?;
        }
        let in_transaction = !self.connection.is_autocommit();
        let result = self.limited(limits.time, |worker| {
            connect::check_depth(&worker.connection)?;
            worker.guard.denied.store(false, Ordering::Relaxed);
            worker.guard.agent.store(agent, Ordering::Relaxed);
            run::statement(
                &worker.connection,
                &worker.control,
                &worker.guard,
                read_only,
                statement,
                limits,
                output,
            )
        });
        self.guard.agent.store(false, Ordering::Relaxed);
        if agent && !self.connection.is_autocommit() {
            self.connection
                .execute_batch("rollback")
                .map_err(|error| from_sqlite(error, ""))?;
        }
        // Some errors, and a write that is interrupted, end the transaction with everything in
        // it, and the next statement would commit by itself.
        let undone = in_transaction && !agent && self.connection.is_autocommit();
        result.map_err(|mut error| {
            if undone {
                error.message += ". SQLite has rolled back the whole transaction, also what \
                                  earlier statements in it had changed";
            }
            if self.guard.denied.load(Ordering::Relaxed) {
                Error::new(
                    ErrorKind::ReadOnly,
                    "agents may only read, and this statement does something else",
                )
                .detail(error.message)
            } else {
                error
            }
        })
    }

    fn transaction(&self) -> TransactionState {
        if self.purpose == Purpose::Agent || self.connection.is_autocommit() {
            TransactionState::Idle
        } else {
            TransactionState::Open
        }
    }
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

pub struct SqliteSession {
    jobs: std::sync::mpsc::Sender<Job>,
    control: Arc<Control>,
    transaction: TransactionState,
    lost: bool,
    refuses_writes: bool,
}

impl SqliteSession {
    pub async fn open(profile: &Profile, purpose: Purpose) -> Result<Self, Error> {
        let files: Files = connect::files(profile)?;
        let refuses_writes = purpose == Purpose::Agent || profile.access == Access::ReadOnly;
        let profile = profile.clone();
        let control = Arc::new(Control::default());
        let shared = Arc::clone(&control);
        let (jobs, inbox) = std::sync::mpsc::channel::<Job>();
        let (ready, opened) = oneshot::channel();
        let spawned = thread::Builder::new()
            .name("querent-sqlite".to_owned())
            .stack_size(STACK)
            .spawn(move || {
                let guard = Arc::new(Guard::default());
                let attached = files.attached_names();
                let connection = connect::open(&profile, purpose, &files, &shared, &guard);
                let mut worker = match connection {
                    Ok(connection) => {
                        let _ = shared.interrupt.set(connection.get_interrupt_handle());
                        if ready.send(Ok(())).is_err() {
                            return;
                        }
                        Worker {
                            connection,
                            purpose,
                            access: profile.access,
                            control: shared,
                            guard,
                            attached,
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                for job in inbox {
                    job(&mut worker);
                }
            });
        if let Err(error) = spawned {
            return Err(internal(&format!("can't start a thread: {error}")));
        }
        match timeout(CONNECT, opened).await {
            Ok(Ok(result)) => result?,
            Ok(Err(_)) => return Err(internal("opening the database crashed")),
            Err(_) => {
                let message = "opening the file took too long";
                return Err(Error::new(ErrorKind::Unreachable, message));
            }
        }
        Ok(Self {
            jobs,
            control,
            transaction: TransactionState::Idle,
            lost: false,
            refuses_writes,
        })
    }

    /// Runs `work` on the thread. A crash there, which a damaged file could cause, loses the
    /// connection.
    async fn call<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&mut Worker) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let (answer, answered) = oneshot::channel();
        let job: Job = Box::new(move |worker| {
            let result = catch_unwind(AssertUnwindSafe(|| work(worker)));
            let _ = answer.send(result.ok().map(|result| (result, worker.transaction())));
        });
        if self.jobs.send(job).is_ok()
            && let Ok(Some((result, transaction))) = answered.await
        {
            self.transaction = transaction;
            return result;
        }
        self.lost = true;
        Err(Error::new(
            ErrorKind::Lost,
            "a part of the driver crashed. Whether the statement took effect is unknown",
        ))
    }
}

impl SqliteSession {
    /// The same for work whose error can be about one row.
    async fn for_rows<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&mut Worker) -> Result<T, LoadError> + Send + 'static,
    ) -> Result<T, LoadError> {
        let (tell, told) = oneshot::channel();
        let result = self
            .call(move |worker| {
                worker.limited(None, |worker| {
                    work(worker).map_err(|LoadError { error, row, .. }| {
                        let _ = tell.send(row);
                        *error
                    })
                })
            })
            .await;
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(LoadError {
                error: Box::new(error),
                row: told.await.ok().flatten(),
                column: None,
            }),
        }
    }
}

impl Drop for SqliteSession {
    fn drop(&mut self) {
        // The thread ends when the channel closes, and dropping the connection rolls back.
        // The handlers of SQLite look at this while a statement runs or waits.
        self.control.dropped.store(true, Ordering::SeqCst);
    }
}

struct Canceler(Arc<Control>);

#[async_trait]
impl Cancel for Canceler {
    async fn cancel(&self) -> Result<(), Error> {
        self.0.interrupt();
        Ok(())
    }
}

#[async_trait]
impl Session for SqliteSession {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        let statement = statement.to_owned();
        self.call(move |worker| worker.run(&statement, limits, &output))
            .await
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        Arc::new(Canceler(Arc::clone(&self.control)))
    }

    fn transaction(&self) -> TransactionState {
        self.transaction
    }

    fn is_lost(&self) -> bool {
        self.lost
    }

    fn keeps_failed_schema_changes(&self) -> bool {
        false
    }

    fn refuses_writes(&self) -> bool {
        self.refuses_writes
    }

    async fn facts(&mut self, question: &Question) -> Result<Facts, Error> {
        let question = question.clone();
        self.call(move |worker| {
            worker.limited(Some(CATALOG), |worker| {
                facts::load(&worker.connection, &worker.attached, &question)
            })
        })
        .await
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        self.call(|worker| {
            worker.limited(Some(CATALOG), |worker| {
                catalog::load(&worker.connection, &worker.attached)
            })
        })
        .await
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        let object = object.clone();
        self.call(move |worker| {
            worker.limited(Some(CATALOG), |worker| {
                catalog::definition(&worker.connection, &object)
            })
        })
        .await
    }

    async fn for_files(&mut self) -> Result<(), Error> {
        self.call(|worker| {
            worker.guard.for_files.store(true, Ordering::Relaxed);
            Ok(())
        })
        .await
    }

    async fn load(&mut self, target: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError> {
        let (target, rows) = (target.clone(), rows.to_vec());
        self.for_rows(move |worker| load::load(&worker.connection, &worker.control, &target, &rows))
            .await
    }

    async fn structure(&mut self, target: &LoadTarget, _: bool) -> Result<String, Error> {
        let target = target.clone();
        self.call(move |worker| {
            worker.limited(None, |worker| load::structure(&worker.connection, &target))
        })
        .await
    }

    async fn convert(
        &mut self,
        target: &LoadTarget,
        exists: bool,
        rows: &[LoadRow],
    ) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
        let (target, rows) = (target.clone(), rows.to_vec());
        self.for_rows(move |worker| load::convert(&worker.connection, &target, exists, &rows))
            .await
    }

    async fn close(mut self: Box<Self>) {
        let _ = self
            .call(|worker| {
                if !worker.connection.is_autocommit() {
                    let _ = worker.connection.execute_batch("rollback");
                }
                Ok(())
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

    use super::*;

    /// Between two statements the driver rolls back and asks about the transaction. A request
    /// to cancel that comes late must not reach that, or what is still running then.
    #[test]
    fn a_late_cancel_does_not_reach_what_runs_after_the_statement() {
        let connection = Connection::open_in_memory().unwrap();
        let control = Control::default();
        control
            .interrupt
            .set(connection.get_interrupt_handle())
            .ok()
            .unwrap();
        control.start(None);
        control.finish();
        let mut statement = connection
            .prepare("with n(x) as (values (1), (2)) select x from n")
            .unwrap();
        let mut rows = statement.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());
        control.interrupt();
        assert!(!control.should_stop());
        assert!(rows.next().unwrap().is_some(), "it was interrupted");
    }
}
