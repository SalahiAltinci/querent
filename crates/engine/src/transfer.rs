//! Rows on their way between a table and a file. Nothing of them is kept here, so a table can
//! have any size: while the client doesn't ask for more rows, the database waits.
//!
//! An import is one transaction. "Nothing is left" is only said when it is certain: no `commit`
//! was sent, or the database has refused it.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use querent_core::{
    Access, Cell, Column, DatabaseKind, Error, ErrorKind, Limits, LoadError, LoadRow, LoadTarget,
    Notice, Output, Row, Session as Database, TransactionState,
};
use querent_protocol::{
    RpcError, code,
    methods::{
        ConnectionRules, ImportEndResult, ImportFailure, ImportLeft, ImportParams,
        ImportRowsResult, MoreResult, ReadResult,
    },
};
use querent_sql::{Dialect, StatementClass, load_target};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    Engine, internal,
    results::Collector,
    session::{Check, Ended, Session, failure, run, stop_when_cancelled},
};

/// Batches between the driver and the client.
const BATCHES: usize = 4;
/// Of one answer, in bytes. JSON can need six bytes for one, and a message must stay below 64 MB.
const ENOUGH: usize = 1024 * 1024;
const MOST: usize = 8 * 1024 * 1024;
/// Rows of one answer.
const MOST_ROWS: usize = 5_000;
/// In characters. A longer value wouldn't fit into a message.
const LONGEST: usize = 60 * 1024 * 1024;
const SAVEPOINT: &str = "savepoint querent_rows";
/// A table that can't undo changes was changed, by a trigger for example.
const NOT_UNDONE: &str = "1196";

/// Of one client.
#[derive(Default)]
pub struct Transfers {
    readings: Mutex<HashMap<u64, Arc<Reading>>>,
    imports: Mutex<HashMap<u64, Import>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(message: impl Into<String>) -> RpcError {
    RpcError::new(code::REFUSED, message)
}

fn gone(what: &str, number: u64) -> RpcError {
    RpcError::new(code::NOT_FOUND, format!("there is no {what} {number}"))
}

impl Transfers {
    pub fn reading(&self, number: u64) -> Result<Arc<Reading>, RpcError> {
        let found = lock(&self.readings).get(&number).cloned();
        found.ok_or_else(|| gone("reading", number))
    }

    /// Puts rows or the end of an import in its queue, before the next message is read.
    fn step<T>(
        &self,
        number: u64,
        step: impl FnOnce(oneshot::Sender<T>) -> Step,
        is_last: bool,
    ) -> Result<oneshot::Receiver<T>, RpcError> {
        let mut imports = lock(&self.imports);
        let import = imports.get(&number).ok_or_else(|| gone("import", number))?;
        let (answer, receiver) = oneshot::channel();
        // An error means that the connection is gone, and then so is the answer.
        let _ = import.steps.send(step(answer));
        if is_last {
            imports.remove(&number);
        }
        Ok(receiver)
    }

    pub fn import_rows(
        &self,
        number: u64,
        rows: Vec<LoadRow>,
        cancel: CancellationToken,
    ) -> Result<impl Future<Output = Result<ImportRowsResult, RpcError>> + use<>, RpcError> {
        let answer = self.step(
            number,
            |answer| Step::Rows {
                rows,
                cancel,
                answer,
            },
            false,
        )?;
        // The worker has crashed. It had no `commit` yet.
        Ok(async move { answer.await.map_err(|_| crashed(false)) })
    }

    pub fn import_end(
        &self,
        number: u64,
        rows: u64,
    ) -> Result<impl Future<Output = Result<ImportEndResult, RpcError>> + use<>, RpcError> {
        let answer = self.step(number, |answer| Step::End { rows, answer }, true)?;
        Ok(async move { answer.await.map_err(|_| crashed(true)) })
    }

    /// Whoever still waits for something of this session learns that it has ended.
    pub fn forget(&self, session: u64) {
        lock(&self.readings).retain(|_, reading| reading.session != session);
        lock(&self.imports).retain(|_, import| import.session != session);
    }
}

fn crashed(at_the_end: bool) -> RpcError {
    internal(if at_the_end {
        "a part of the engine crashed while the rows were being kept. Whether they are in the \
         table is unknown"
    } else {
        "the import has ended because its connection is gone, and no row of it is kept"
    })
}

/// A statement whose rows somebody fetches.
pub struct Reading {
    session: u64,
    cancel: CancellationToken,
    incoming: AsyncMutex<Incoming>,
}

struct Incoming {
    output: mpsc::Receiver<Output>,
    end: oneshot::Receiver<Result<(), Error>>,
    /// What came from there.
    ended: Option<Result<(), Error>>,
    names: Vec<String>,
    /// Have come from the driver, and nobody has them yet.
    rows: VecDeque<Row>,
    handed_out: u64,
    /// Only for the notices.
    said: Collector,
}

/// Whether a statement may run for a file. It runs in a read-only transaction where there is one, so
/// a query that calls a function somebody has written is fine. Nobody asks the user about it, so on
/// a production database the text alone has to be certain.
fn check_reading(rules: &ConnectionRules, sql: &str) -> Result<(), RpcError> {
    let starts = |word: &str| {
        let start = sql.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
        let rest = start
            .get(..word.len())
            .filter(|start| start.eq_ignore_ascii_case(word));
        rest.is_some() && !start[word.len()..].starts_with(|c: char| c.is_alphanumeric())
    };
    let is_query = ["select", "with", "values", "table"]
        .into_iter()
        .any(starts);
    // MySQL runs some of its comments.
    let hides_something = rules.kind == DatabaseKind::Mysql && sql.contains("/*");
    let doubt = match querent_sql::classify(sql, rules.kind) {
        StatementClass::Read => return Ok(()),
        StatementClass::Unknown if !rules.production && is_query && !hides_something => {
            return Ok(());
        }
        StatementClass::Unknown => "and Querent isn't certain about this one",
        _ => "and this one may change something",
    };
    let hint = querent_sql::possible_call(sql, rules.kind).map_or(String::new(), |name| {
        format!(
            ". `{name}` could be a function. If it is a column, put its table in front of it, such \
             as `t.{name}`"
        )
    });
    let place = if rules.production {
        " from a production database"
    } else {
        ""
    };
    Err(refused(format!(
        "only a statement that certainly changes nothing can be exported{place}, {doubt}{hint}"
    )))
}

/// Runs a statement that only reads.
pub async fn read(
    engine: &Engine,
    transfers: &Transfers,
    (number, session): (u64, Arc<Session>),
    sql: String,
    (cancel, gone): (&CancellationToken, &CancellationToken),
) -> Result<ReadResult, RpcError> {
    let kind = session.rules.kind;
    if kind == DatabaseKind::Redis {
        return Err(refused(
            "Redis has no tables, so there is nothing to export. `querent run` prints what a \
             command returns",
        ));
    }
    check_reading(&session.rules, &sql)?;
    let (sender, output) = mpsc::channel(BATCHES);
    let (ended, end) = oneshot::channel();
    // The rows belong to the client and not to this request, which is over soon.
    let stop = gone.child_token();
    let work_stop = stop.clone();
    session.work(Box::new(move |database| {
        Box::pin(async move {
            let (result, usable) = run_reading(database, kind, &sql, &work_stop, sender).await;
            let _ = ended.send(result);
            usable
        })
    }));
    let mut incoming = Incoming {
        output,
        end,
        ended: None,
        names: Vec::new(),
        rows: VecDeque::new(),
        handed_out: 0,
        said: Collector::default(),
    };
    let first = async {
        loop {
            match incoming.output.recv().await {
                Some(Output::Columns(columns)) => return Ok(columns),
                Some(output) => incoming.said.add(output),
                None => {
                    let error = match incoming.end().await {
                        Err(error) => error,
                        Ok(()) => Error::new(
                            ErrorKind::Statement,
                            "this statement returns no rows, so there is nothing to export",
                        ),
                    };
                    return Err(incoming.failure(error));
                }
            }
        }
    };
    let columns: Vec<Column> = tokio::select! {
        columns = first => columns?,
        () = cancel.cancelled() => {
            stop.cancel();
            return Err(incoming.give_up().await);
        }
    };
    incoming.names = columns.iter().map(|column| column.name.clone()).collect();
    let reading = engine.next_id();
    lock(&transfers.readings).insert(
        reading,
        Arc::new(Reading {
            session: number,
            cancel: stop,
            incoming: AsyncMutex::new(incoming),
        }),
    );
    Ok(ReadResult { reading, columns })
}

impl Incoming {
    /// How the statement has ended. Comes after the last output. Dropping the future loses nothing.
    async fn end(&mut self) -> Result<(), Error> {
        if self.ended.is_none() {
            let gone = || Error::new(ErrorKind::Lost, "the connection to the database is gone");
            let end = (&mut self.end).await;
            self.ended = Some(end.unwrap_or_else(|_| Err(gone())));
        }
        self.ended.clone().unwrap_or(Ok(()))
    }

    fn failure(&mut self, error: Error) -> RpcError {
        failure(error, TransactionState::Idle, &self.said.take_notices())
    }

    /// Lets the statement end after somebody has cancelled it, and tells how it did.
    async fn give_up(&mut self) -> RpcError {
        // The driver can't stop while it waits for somebody who takes its rows.
        while self.output.recv().await.is_some() {}
        let error = match self.end().await {
            Err(error) => error,
            // It was faster, but its rows are gone.
            Ok(()) => cancelled(),
        };
        self.failure(error)
    }

    async fn more(&mut self) -> Result<MoreResult, RpcError> {
        let mut size = 0;
        let mut rows = Vec::new();
        loop {
            while let Some(row) = self.rows.front() {
                let larger = size + self.check(row)?;
                if !rows.is_empty() && (larger > MOST || rows.len() >= MOST_ROWS) {
                    return Ok(self.page(rows));
                }
                size = larger;
                rows.extend(self.rows.pop_front());
                self.handed_out += 1;
            }
            // Many small batches make one answer, but what is there doesn't wait for more.
            let next = if rows.is_empty() {
                self.output.recv().await
            } else if size >= ENOUGH || rows.len() >= MOST_ROWS {
                return Ok(self.page(rows));
            } else {
                match self.output.try_recv() {
                    Ok(output) => Some(output),
                    Err(_) => return Ok(self.page(rows)),
                }
            };
            match next {
                Some(Output::Rows(more)) => self.rows = more.into(),
                Some(output) => self.said.add(output),
                None => {
                    self.end().await.map_err(|error| self.failure(error))?;
                    return Ok(MoreResult {
                        rows,
                        done: true,
                        notices: self.said.take_notices(),
                    });
                }
            }
        }
    }

    fn page(&self, rows: Vec<Row>) -> MoreResult {
        MoreResult {
            rows,
            done: false,
            notices: Vec::new(),
        }
    }

    /// The size of a row, if all of it is there.
    fn check(&self, row: &Row) -> Result<usize, RpcError> {
        let mut size = 0;
        for (cell, name) in row.iter().zip(&self.names) {
            if let Cell::Cut { length, .. } = cell {
                return Err(internal(&format!(
                    "row {} has a value in `{name}` with {length} characters, which is too long \
                     for Querent to carry in full. Leave out the column or the row",
                    self.handed_out + 1
                )));
            }
            size += cell.as_str().map_or(4, |text| text.len() + 3);
        }
        Ok(size)
    }
}

impl Reading {
    /// Waits for the next rows. When somebody cancels that, the statement ends in the database.
    pub async fn more(
        &self,
        number: u64,
        transfers: &Transfers,
        cancel: &CancellationToken,
    ) -> Result<MoreResult, RpcError> {
        let mut incoming = self.incoming.lock().await;
        let result = tokio::select! {
            result = incoming.more() => result,
            () = cancel.cancelled() => {
                self.cancel.cancel();
                Err(incoming.give_up().await)
            }
        };
        if !matches!(&result, Ok(result) if !result.done) {
            lock(&transfers.readings).remove(&number);
        }
        result
    }

    /// After an answer that can't be sent.
    pub fn stop(&self, number: u64, transfers: &Transfers) {
        self.cancel.cancel();
        lock(&transfers.readings).remove(&number);
    }
}

fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, "cancelled")
}

fn given_up() -> Error {
    Error::new(
        ErrorKind::Lost,
        "the statement did not react to cancelling, so its connection was dropped",
    )
}

async fn run_reading(
    database: &mut dyn Database,
    kind: DatabaseKind,
    sql: &str,
    cancel: &CancellationToken,
    output: mpsc::Sender<Output>,
) -> (Result<(), Error>, bool) {
    if database.transaction() != TransactionState::Idle {
        return (Err(needs_idle()), true);
    }
    // A function can write although the statement only seems to read. In PostgreSQL nothing can
    // leave such a transaction once a query has run in it, and in Oracle a function can't
    // write in a query at all.
    let begin: &[&str] = match kind {
        DatabaseKind::Postgres => &["begin transaction read only", "select 1"],
        DatabaseKind::Mysql => &["start transaction read only"],
        _ => &[],
    };
    let ready = async {
        database.for_files().await?;
        for text in begin {
            quietly(database, text, cancel).await?;
        }
        Ok(())
    };
    if let Err(error) = ready.await {
        return (Err(error), undo(database).await);
    }
    let limits = Limits {
        rows: usize::MAX,
        cell: LONGEST,
        time: None,
        may_write: false,
    };
    let canceler = database.canceler();
    let work = database.run(sql, limits, output);
    let result = match until_cancelled(canceler, cancel, work).await {
        Some(result) => result.map_err(Error::while_connected),
        None => return (Err(given_up()), false),
    };
    let result = result.and_then(|summary| {
        // Nobody has set a limit, so this means that nobody listened any more.
        if summary.truncated {
            Err(cancelled())
        } else {
            Ok(())
        }
    });
    (result, undo(database).await)
}

fn needs_idle() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "this session has an open transaction. Open another session for this",
    )
}

/// Ends the transaction, if there is one. False when the connection is unusable then.
async fn undo(database: &mut dyn Database) -> bool {
    if !database.is_lost() && database.transaction() != TransactionState::Idle {
        let _ = quietly(database, "rollback", &CancellationToken::new()).await;
    }
    !database.is_lost() && database.transaction() == TransactionState::Idle
}

/// Waits for work of the database, and stops it when somebody cancels. `None` when it ignores that.
async fn until_cancelled<T>(
    canceler: Arc<dyn querent_core::Cancel>,
    cancel: &CancellationToken,
    work: impl Future<Output = T>,
) -> Option<T> {
    let done = CancellationToken::new();
    let mut stopping = stop_when_cancelled(canceler, cancel.clone(), done.clone());
    let result = tokio::select! {
        result = work => result,
        // It returns before `done` only when it has given up.
        _ = &mut stopping => return None,
    };
    // A request to cancel that is still on its way must not hit the next statement.
    done.cancel();
    let _ = stopping.await;
    Some(result)
}

struct Said {
    rows: Vec<Row>,
    notices: Vec<Notice>,
}

/// Runs a statement of the engine itself.
async fn quietly(
    database: &mut dyn Database,
    text: &str,
    cancel: &CancellationToken,
) -> Result<Said, Error> {
    let mut collector = Collector::default();
    match run(database, text, Limits::default(), cancel, &mut collector).await {
        Ended::Normally(result) => {
            let notices = collector.take_notices();
            result.map(|_| Said {
                rows: collector.rows,
                notices,
            })
        }
        Ended::GivenUp => Err(given_up()),
    }
}

/// An import that runs.
struct Import {
    session: u64,
    steps: mpsc::UnboundedSender<Step>,
}

enum Step {
    Rows {
        rows: Vec<LoadRow>,
        cancel: CancellationToken,
        answer: oneshot::Sender<ImportRowsResult>,
    },
    End {
        rows: u64,
        answer: oneshot::Sender<ImportEndResult>,
    },
}

pub fn check_import(rules: &ConnectionRules, params: &ImportParams) -> Result<(), RpcError> {
    let connection = &params.connection;
    if rules.access == Access::ReadOnly {
        return Err(refused(format!(
            "`{connection}` is only for reading. `querent connection edit {connection}` can change \
             that"
        )));
    }
    if params.columns.is_empty() {
        return Err(RpcError::new(
            code::INVALID_PARAMS,
            "an import needs at least one column",
        ));
    }
    if rules.production && !params.confirmed {
        return Err(RpcError::new(
            code::NEEDS_CONFIRMATION,
            format!("`{connection}` is a production database and an import changes it"),
        ));
    }
    Ok(())
}

/// Begins the transaction, and leaves the session to the rows that follow.
pub async fn begin_import(
    engine: &Arc<Engine>,
    transfers: &Transfers,
    (number, session): (u64, Arc<Session>),
    params: ImportParams,
    cancel: CancellationToken,
    check: Check,
) -> Result<u64, RpcError> {
    let kind = session.rules.kind;
    let Some(dialect) = Dialect::of(kind) else {
        return Err(refused("Redis has no tables, so nothing can be imported"));
    };
    let columns = params.columns.iter();
    let target = load_target(
        &params.table.schema,
        &params.table.name,
        columns.map(|column| (column.name.as_str(), column.type_name.as_str())),
        dialect,
    );
    let (steps, inbox) = mpsc::unbounded_channel();
    let (begun, answer) = oneshot::channel();
    let engine_of_work = Arc::clone(engine);
    let connection = session.connection.clone();
    session.work(Box::new(move |database| {
        Box::pin(async move {
            if let Err(error) = check.await {
                let _ = begun.send(Err(error));
                return true;
            }
            let mut importing = Importing {
                database,
                kind,
                target,
                schema: params.table.schema,
                create: params.create,
                created: false,
                given_up: false,
                taken: 0,
                notices: Vec::new(),
                failure: None,
            };
            let ready = importing.begin(&cancel).await;
            if let Err(error) = ready {
                let left = importing.undo().await;
                let error = failure(error, TransactionState::Idle, &[]);
                let error = match left {
                    ImportLeft::EmptyTable => RpcError {
                        message: format!("{}. The new table is there, without rows", error.message),
                        ..error
                    },
                    _ => error,
                };
                let _ = begun.send(Err(error));
            } else if begun.send(Ok(())).is_err() {
                importing.undo().await;
            } else {
                importing.work(inbox).await;
            }
            if importing.create.is_some() {
                engine_of_work.catalogs.mark_changed(&connection);
            }
            importing.is_usable()
        })
    }));
    answer.await.unwrap_or_else(|_| Err(crashed(false)))?;
    let import = engine.next_id();
    lock(&transfers.imports).insert(
        import,
        Import {
            session: number,
            steps,
        },
    );
    Ok(import)
}

struct Importing<'a> {
    database: &'a mut dyn Database,
    kind: DatabaseKind,
    target: LoadTarget,
    schema: String,
    create: Option<String>,
    /// The table was made outside of the transaction, so a rollback doesn't take it away.
    created: bool,
    /// The connection has ignored a request to cancel.
    given_up: bool,
    taken: u64,
    notices: Vec<Notice>,
    failure: Option<ImportFailure>,
}

impl Importing<'_> {
    fn is_usable(&self) -> bool {
        !self.given_up && !self.database.is_lost()
    }

    async fn ask(&mut self, text: &str, cancel: &CancellationToken) -> Result<Said, Error> {
        quietly(self.database, text, cancel).await
    }

    /// For what has to happen whatever the user has cancelled.
    async fn insist(&mut self, text: &str) -> Result<Said, Error> {
        quietly(self.database, text, &CancellationToken::new()).await
    }

    async fn begin(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        if self.database.transaction() != TransactionState::Idle {
            return Err(needs_idle());
        }
        self.database.for_files().await?;
        // These two commit whatever is open before they make a table.
        let commits = matches!(self.kind, DatabaseKind::Mysql | DatabaseKind::Oracle);
        let create = self.create.clone();
        if let Some(create) = create.as_ref().filter(|_| commits) {
            self.ask(create, cancel).await?;
            self.created = true;
        }
        self.check_engine(cancel).await?;
        let begin = match self.kind {
            DatabaseKind::Mysql => "start transaction",
            // The usual one takes no lock before the first change.
            DatabaseKind::Sqlite => "begin immediate",
            DatabaseKind::Oracle => "set transaction read write",
            _ => "begin",
        };
        self.ask(begin, cancel).await?;
        if self.database.transaction() != TransactionState::Open {
            // Each row would be kept at once.
            let message = "the database has begun no transaction, so nothing was imported";
            return Err(Error::new(ErrorKind::Internal, message));
        }
        if let Some(create) = create.filter(|_| !commits) {
            self.ask(&create, cancel).await?;
        }
        Ok(())
    }

    /// Not all tables of MySQL can undo changes.
    async fn check_engine(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        if self.kind != DatabaseKind::Mysql {
            return Ok(());
        }
        // As bytes, which no quote or backslash can end.
        let text = |name: &str| {
            let digits: String = name.bytes().map(|byte| format!("{byte:02x}")).collect();
            format!("convert(x'{digits}' using utf8mb4)")
        };
        let schema = match self.schema.as_str() {
            "" => "database()".to_owned(),
            schema => text(schema),
        };
        let question = format!(
            "select e.transactions, t.engine from information_schema.tables t \
             join information_schema.engines e on e.engine = t.engine \
             where t.table_schema = {schema} and t.table_name = {}",
            text(&self.target.name)
        );
        let said = self.ask(&question, cancel).await?;
        let value = |at: usize| said.rows.first()?.get(at)?.as_str();
        if value(0) == Some("NO") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "this table can't undo changes, because its engine, {}, has no transactions. \
                     An import that goes wrong would leave half of the rows",
                    value(1).unwrap_or_default()
                ),
            ));
        }
        Ok(())
    }

    async fn work(&mut self, mut inbox: mpsc::UnboundedReceiver<Step>) {
        while let Some(step) = inbox.recv().await {
            match step {
                Step::Rows {
                    rows,
                    cancel,
                    answer,
                } => {
                    if self.failure.is_none()
                        && let Err(problem) = self.rows(&rows, &cancel).await
                    {
                        self.fail(problem).await;
                    }
                    let _ = answer.send(ImportRowsResult {
                        rows: self.taken,
                        failure: self.failure.clone(),
                    });
                }
                Step::End { rows, answer } => {
                    if self.failure.is_none() {
                        self.end(rows).await;
                    }
                    let _ = answer.send(ImportEndResult {
                        rows: self.taken,
                        failure: self.failure.clone(),
                        notices: std::mem::take(&mut self.notices),
                    });
                    return;
                }
            }
        }
        // The client has gone.
        if self.failure.is_none() {
            self.undo().await;
        }
    }

    async fn fail(&mut self, problem: LoadError) {
        let before = self.taken;
        self.taken = 0;
        let left = self.undo().await;
        self.failure = Some(ImportFailure {
            error: problem.error.while_connected(),
            row: problem.row.map(|row| before + row as u64),
            column: problem.column,
            left,
        });
    }

    async fn load(
        &mut self,
        rows: &[LoadRow],
        cancel: &CancellationToken,
    ) -> Result<u64, LoadError> {
        let canceler = self.database.canceler();
        let work = self.database.load(&self.target, rows);
        let loaded = until_cancelled(canceler, cancel, work).await;
        loaded.unwrap_or_else(|| {
            self.given_up = true;
            Err(given_up().into())
        })
    }

    async fn rows(
        &mut self,
        rows: &[LoadRow],
        cancel: &CancellationToken,
    ) -> Result<(), LoadError> {
        if cancel.is_cancelled() {
            return Err(cancelled().into());
        }
        let width = self.target.columns.len();
        if let Some(row) = rows.iter().position(|row| row.len() != width) {
            let message = format!("this row doesn't have {width} values");
            return Err(LoadError {
                row: Some(row),
                ..Error::new(ErrorKind::Internal, message).into()
            });
        }
        self.insist(SAVEPOINT).await?;
        match self.load(rows, cancel).await {
            Ok(taken) if taken == rows.len() as u64 => {}
            Ok(taken) => {
                let message = format!(
                    "the database has taken {taken} of {} rows. A trigger may refuse some, or send \
                     them elsewhere",
                    rows.len()
                );
                return Err(Error::new(ErrorKind::Statement, message).into());
            }
            Err(problem) => return Err(self.find_row(rows, problem, cancel).await),
        }
        // Oracle has no such thing. There, the next savepoint takes the place of this one.
        if self.kind != DatabaseKind::Oracle {
            self.insist("release savepoint querent_rows").await?;
        }
        self.taken += rows.len() as u64;
        Ok(())
    }

    /// Not every error says which row it is about. Then this one looks for the shortest beginning
    /// of the rows that has it.
    async fn find_row(
        &mut self,
        rows: &[LoadRow],
        mut problem: LoadError,
        cancel: &CancellationToken,
    ) -> LoadError {
        let kind = problem.error.kind;
        if problem.row.is_some() || kind != ErrorKind::Statement {
            return problem;
        }
        let (mut good, mut bad) = (0, rows.len());
        while bad - good > 1 {
            // Some errors have ended the transaction.
            let is_open = self.database.transaction() != TransactionState::Idle;
            if !self.is_usable() || !is_open || cancel.is_cancelled() {
                return problem;
            }
            if self
                .insist("rollback to savepoint querent_rows")
                .await
                .is_err()
            {
                return problem;
            }
            let middle = good + (bad - good) / 2;
            match self.load(&rows[..middle], cancel).await {
                Ok(_) => good = middle,
                Err(error) if error.error.kind == ErrorKind::Statement => {
                    bad = middle;
                    problem = error;
                    if problem.row.is_some() {
                        return problem;
                    }
                }
                Err(_) => return problem,
            }
        }
        problem.row = Some(bad - 1);
        problem
    }

    async fn end(&mut self, rows: u64) {
        if rows != self.taken {
            let message = format!(
                "{} rows have arrived instead of {rows}, so nothing was imported",
                self.taken
            );
            self.fail(Error::new(ErrorKind::Internal, message).into())
                .await;
            return;
        }
        match self.insist("commit").await {
            Ok(said) => self.notices.extend(said.notices),
            Err(error) if !self.is_usable() => {
                self.failure = Some(ImportFailure {
                    error,
                    row: None,
                    column: None,
                    left: ImportLeft::Unknown,
                });
            }
            // A constraint that the database checks only now, for example.
            Err(error) => self.fail(error.into()).await,
        }
    }

    /// Takes everything back.
    async fn undo(&mut self) -> ImportLeft {
        let mut left = ImportLeft::Nothing;
        if self.is_usable() && self.database.transaction() != TransactionState::Idle {
            match self.insist("rollback").await {
                Ok(said) => {
                    let is_kept = |notice: &Notice| notice.code.as_deref() == Some(NOT_UNDONE);
                    if said.notices.iter().any(is_kept) {
                        left = ImportLeft::Something;
                    }
                }
                // Without its connection the database rolls back by itself.
                Err(_) => self.given_up = true,
            }
        }
        if !self.created {
            return left;
        }
        // It wasn't there before, or making it would have failed.
        let purge = match self.kind {
            DatabaseKind::Oracle => " purge",
            _ => "",
        };
        let drop = format!("drop table {}{purge}", self.target.table);
        if !self.is_usable() || self.insist(&drop).await.is_err() {
            return ImportLeft::EmptyTable;
        }
        self.created = false;
        left
    }
}
