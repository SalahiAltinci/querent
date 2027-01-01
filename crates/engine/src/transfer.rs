//! Rows on their way between a table and a file. Nothing of them is kept here, so a table can
//! have any size: while the client doesn't ask for more rows, the database waits.
//!
//! An import is one transaction. "Nothing is left" is only said when it is certain: no `commit`
//! was sent, or the database has refused it.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures_util::future::BoxFuture;
use querent_core::{
    Access, Cell, Column, DatabaseKind, Error, ErrorKind, Limits, LoadError, LoadRow, LoadTarget,
    Notice, Output, Row, Session as Database, TransactionState,
};
use querent_protocol::{
    RpcError, code,
    methods::{
        ConnectionRules, ConvertFailure, ConvertParams, ConvertResult, ImportColumn,
        ImportEndResult, ImportFailure, ImportLeft, ImportParams, ImportRowsResult, MoreResult,
        ReadResult, TableName,
    },
};
use querent_sql::{Dialect, StatementClass, load_target};
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    Engine, internal,
    results::Collector,
    session::{After, Check, Ended, Session, failure, run, stop_when_cancelled},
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
/// How long an import may wait for its client, which can have been stopped or have lost its power.
/// All this time others can't change the table, and in SQLite nothing in the whole file.
const PATIENCE: Duration = Duration::from_secs(120);
/// Whoever may only insert can't lock a table or read nothing of it: PostgreSQL, MySQL and Oracle.
const MAY_NOT_LOCK: [&str; 5] = ["42501", "1142", "1143", "ORA-01031", "ORA-41900"];
/// Before version 23, Oracle has no sessions that can't write.
const NO_READ_ONLY_SESSIONS: [&str; 2] = ["ORA-02248", "ORA-02096"];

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

/// Whether a statement may run for a file, and whether its text alone is certain. It runs in a
/// read-only transaction where there is one, so a query that calls a function somebody has written
/// is fine. Nobody asks the user about it, so on a production database the text alone has to be
/// certain.
fn check_reading(rules: &ConnectionRules, sql: &str) -> Result<bool, RpcError> {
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
        StatementClass::Read => return Ok(true),
        StatementClass::Unknown if !rules.production && is_query && !hides_something => {
            return Ok(false);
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
    let is_certain = check_reading(&session.rules, &sql)?;
    let (sender, output) = mpsc::channel(BATCHES);
    let (ended, end) = oneshot::channel();
    // The rows belong to the client and not to this request, which is over soon.
    let stop = gone.child_token();
    let work_stop = stop.clone();
    session.work(Box::new(move |database| {
        Box::pin(async move {
            let (result, after) =
                run_reading(database, kind, (&sql, is_certain), &work_stop, sender).await;
            let _ = ended.send(result);
            after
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

/// The session ends with the statement: it can only read now, and a policy of the table makes its
/// statements fail. Nobody has to know that, and nothing has to put it back.
async fn run_reading(
    database: &mut dyn Database,
    kind: DatabaseKind,
    (sql, is_certain): (&str, bool),
    cancel: &CancellationToken,
    output: mpsc::Sender<Output>,
) -> (Result<(), Error>, After) {
    if database.transaction() != TransactionState::Idle {
        return (Err(needs_idle()), After::GoesOn);
    }
    // A function can write although the statement only seems to read. In PostgreSQL nothing can
    // leave such a transaction once a query has run in it. In Oracle a function can write with a
    // transaction of its own, which only a read-only session stops.
    let begin: &[&str] = match kind {
        DatabaseKind::Postgres => &[
            "begin transaction read only",
            // Without a word, a file would lack the rows that a policy hides.
            "set local row_security = off",
            "select 1",
        ],
        DatabaseKind::Mysql => &["start transaction read only"],
        DatabaseKind::Oracle => &["alter session set read_only = true"],
        _ => &[],
    };
    let ready = async {
        database.for_files().await?;
        for text in begin {
            match quietly(database, text, cancel).await {
                Err(error)
                    if NO_READ_ONLY_SESSIONS
                        .contains(&error.code.as_deref().unwrap_or_default()) =>
                {
                    if !is_certain {
                        let message = "this version of Oracle has no sessions that only read, and \
                                       Querent isn't certain that this statement changes nothing. \
                                       So it was not run";
                        return Err(Error::new(ErrorKind::Unsupported, message));
                    }
                }
                begun => {
                    begun?;
                }
            }
        }
        Ok(())
    };
    if let Err(error) = ready.await {
        return (Err(error), end(database).await);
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
        Some(result) => result.map_err(|error| explain_policy(error.while_connected())),
        None => return (Err(given_up()), After::Lost),
    };
    let result = result.and_then(|summary| {
        // Nobody has set a limit, so this means that nobody listened any more.
        if summary.truncated {
            Err(cancelled())
        } else {
            Ok(())
        }
    });
    (result, end(database).await)
}

/// The session has `row_security = off`, so that a file never lacks rows without a word.
fn explain_policy(error: Error) -> Error {
    if error.code.as_deref() == Some("42501") && error.message.contains("row-level security") {
        return error.hint(
            "This user may see only some of the rows, and the file would lack the others. Export \
             with a user who may see all of them.",
        );
    }
    error
}

fn needs_idle() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "this session has an open transaction. Open another session for this",
    )
}

/// Ends the transaction, if there is one, and then the session.
async fn end(database: &mut dyn Database) -> After {
    if !database.is_lost() && database.transaction() != TransactionState::Idle {
        let _ = quietly(database, "rollback", &CancellationToken::new()).await;
    }
    if database.is_lost() || database.transaction() != TransactionState::Idle {
        return After::Lost;
    }
    After::Ends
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
        // The second is only for the plan of a statement.
        Ended::GivenUp | Ended::NotUndone => Err(given_up()),
    }
}

fn target_of(
    table: &TableName,
    columns: &[ImportColumn],
    kind: DatabaseKind,
) -> Result<LoadTarget, RpcError> {
    let dialect = Dialect::of(kind)
        .ok_or_else(|| refused("Redis has no tables, so nothing can be imported"))?;
    let columns = columns.iter();
    Ok(load_target(
        &table.schema,
        &table.name,
        columns.map(|column| (column.name.as_str(), column.type_name.as_str())),
        dialect,
    ))
}

fn check_width(target: &LoadTarget, rows: &[LoadRow]) -> Result<(), LoadError> {
    let width = target.columns.len();
    let Some(row) = rows.iter().position(|row| row.len() != width) else {
        return Ok(());
    };
    let message = format!("this row doesn't have {width} values");
    Err(LoadError {
        row: Some(row),
        ..Error::new(ErrorKind::Internal, message).into()
    })
}

/// Asks the database something between two statements, outside of a transaction.
async fn ask_about<T: Send + 'static>(
    session: &Session,
    cancel: &CancellationToken,
    ask: impl for<'a> FnOnce(&'a mut dyn Database) -> BoxFuture<'a, T> + Send + 'static,
) -> Result<T, RpcError> {
    let (tell, told) = oneshot::channel();
    let cancel = cancel.clone();
    session.work(Box::new(move |database| {
        Box::pin(async move {
            let ready = if database.transaction() == TransactionState::Idle {
                database.for_files().await
            } else {
                Err(needs_idle())
            };
            if let Err(error) = ready {
                let _ = tell.send(Err(error));
                return After::usable(!database.is_lost());
            }
            let canceler = database.canceler();
            let answer = until_cancelled(canceler, &cancel, ask(database)).await;
            let is_usable = answer.is_some() && !database.is_lost();
            let _ = tell.send(answer.ok_or_else(given_up));
            After::usable(is_usable)
        })
    }));
    let answer = told.await.map_err(|_| crashed(false))?;
    answer.map_err(|error| failure(error, TransactionState::Idle, &[]))
}

pub async fn structure(
    session: &Session,
    table: TableName,
    cancel: &CancellationToken,
) -> Result<String, RpcError> {
    let target = target_of(&table, &[], session.rules.kind)?;
    let found = ask_about(session, cancel, move |database| {
        Box::pin(async move { database.structure(&target, false).await })
    });
    let found = found.await?;
    found.map_err(|error| failure(error, TransactionState::Idle, &[]))
}

pub async fn convert(
    session: &Session,
    params: ConvertParams,
    cancel: &CancellationToken,
) -> Result<ConvertResult, RpcError> {
    let target = target_of(&params.table, &params.columns, session.rules.kind)?;
    check_width(&target, &params.rows)
        .map_err(|problem| RpcError::new(code::INVALID_PARAMS, problem.error.message))?;
    let stopped = cancel.clone();
    let answer = ask_about(session, cancel, move |database| {
        Box::pin(async move { convert_all(database, &target, &params, &stopped).await })
    });
    let result = answer.await?;
    // Whoever has cancelled wants no result, and a lost connection is no answer about a value.
    if let Some(failure) = &result.failure
        && matches!(
            failure.error.kind,
            ErrorKind::Cancelled | ErrorKind::Lost | ErrorKind::Timeout
        )
    {
        let error = failure.error.clone();
        return Err(self::failure(error, TransactionState::Idle, &[]));
    }
    Ok(result)
}

/// The database can write a value longer than the file does.
pub fn too_long_to_compare() -> ConvertResult {
    let message = "what it makes of them is over the limit of 64 MB for one message";
    ConvertResult {
        rows: Vec::new(),
        failure: Some(ConvertFailure {
            error: Error::new(ErrorKind::Unsupported, message),
            row: None,
            column: None,
        }),
    }
}

/// Whether the statement fails whatever the values are, and why. Nulls pass through every type,
/// unless the type itself refuses them, and that says nothing about the others.
async fn cannot_compare(
    database: &mut dyn Database,
    target: &LoadTarget,
    exists: bool,
) -> Option<Error> {
    let nulls = vec![None; target.columns.len()];
    let error = *database
        .convert(target, exists, &[nulls])
        .await
        .err()?
        .error;
    let is_about_null = error.kind == ErrorKind::Statement
        && error
            .code
            .as_deref()
            .is_some_and(|code| code.starts_with("23") && code.len() == 5);
    (!is_about_null).then_some(error)
}

/// One bad value makes the database refuse all of them. Then this looks for the first bad one.
async fn convert_all(
    database: &mut dyn Database,
    target: &LoadTarget,
    params: &ConvertParams,
    cancel: &CancellationToken,
) -> ConvertResult {
    let rows = &params.rows;
    let mut problem = match database.convert(target, params.exists, rows).await {
        Ok(rows) => {
            return ConvertResult {
                rows,
                failure: None,
            };
        }
        Err(problem) => problem,
    };
    if problem.error.kind == ErrorKind::ReadOnly {
        problem.error = Box::new(Error::new(
            ErrorKind::Unsupported,
            "its type runs something that changes data, which nobody has agreed to yet",
        ));
        problem.row = None;
    } else if problem.error.kind == ErrorKind::Statement
        && let Some(error) = cannot_compare(database, target, params.exists).await
    {
        let kind = match error.kind {
            ErrorKind::Statement => ErrorKind::Unsupported,
            kind => kind,
        };
        let message = match kind {
            ErrorKind::Unsupported => format!("it says: {}", error.message),
            _ => error.message,
        };
        problem = Error {
            kind,
            message,
            ..error
        }
        .into();
    }
    let (mut good, mut bad) = (0, rows.len());
    while problem.row.is_none()
        && problem.error.kind == ErrorKind::Statement
        && bad - good > 1
        && !cancel.is_cancelled()
        && !database.is_lost()
    {
        let middle = good + (bad - good) / 2;
        match database
            .convert(target, params.exists, &rows[good..middle])
            .await
        {
            Ok(_) => good = middle,
            Err(found) => {
                bad = middle;
                problem = LoadError {
                    row: found.row.map(|row| good + row),
                    ..found
                };
            }
        }
    }
    if problem.row.is_none() && problem.error.kind == ErrorKind::Statement && bad - good == 1 {
        problem.row = Some(good);
    }
    ConvertResult {
        rows: Vec::new(),
        failure: Some(ConvertFailure {
            error: problem.error.while_connected(),
            row: problem.row,
            column: problem.column,
        }),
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
    let target = target_of(&params.table, &params.columns, kind)?;
    let (steps, inbox) = mpsc::unbounded_channel();
    let (begun, answer) = oneshot::channel();
    let engine_of_work = Arc::clone(engine);
    let connection = session.connection.clone();
    session.work(Box::new(move |database| {
        Box::pin(async move {
            if let Err(error) = check.await {
                let _ = begun.send(Err(error));
                return After::GoesOn;
            }
            let mut importing = Importing {
                database,
                kind,
                target,
                structure: params.structure,
                is_locked: true,
                create: params.create,
                created: false,
                given_up: false,
                taken: 0,
                notices: Vec::new(),
                failure: None,
            };
            let ready = importing.begin(&cancel).await;
            if let Err(mut error) = ready {
                let is_usable = importing.is_usable();
                if importing.undo().await == ImportLeft::EmptyTable {
                    error.hint = Some(if is_usable {
                        "No row was imported, but the new table is there.".to_owned()
                    } else {
                        "No row was imported, but the new table can be there.".to_owned()
                    });
                }
                let _ = begun.send(Err(failure(error, TransactionState::Idle, &[])));
            } else if begun.send(Ok(())).is_err() {
                importing.undo().await;
            } else {
                importing.work(inbox).await;
            }
            if importing.create.is_some() {
                engine_of_work.catalogs.mark_changed(&connection);
            }
            After::usable(importing.is_usable())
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
    /// As it was when the user has seen what would happen.
    structure: Option<String>,
    /// Nobody else can change the table. Otherwise it has to be looked at again after the first
    /// rows, which lock it too.
    is_locked: bool,
    create: Option<String>,
    /// The table was made outside of the transaction, so a rollback doesn't take it away. Also when
    /// nobody knows whether it was made.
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
            self.created = true;
            if let Err(error) = self.ask(create, cancel).await {
                // The database has refused it, so a table of this name isn't from here.
                self.created = !self.is_usable();
                return Err(error);
            }
        }
        let begin = match self.kind {
            DatabaseKind::Mysql => "start transaction",
            // The usual one takes no lock before the first change.
            DatabaseKind::Sqlite => "begin immediate",
            // Here and in PostgreSQL somebody can have set that a transaction sees everything as
            // it was at its beginning. Then the columns would look the same as before, whatever
            // had become of them while this one waited for the table.
            DatabaseKind::Oracle => "set transaction isolation level read committed",
            _ => "begin isolation level read committed",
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
        self.lock_table(cancel).await?;
        self.check_engine(cancel).await
    }

    /// Somebody can have changed the table while the user was reading. From here on nobody can.
    async fn lock_table(&mut self, cancel: &CancellationToken) -> Result<(), Error> {
        // SQLite is locked as a whole, and this could be a name that it doesn't know.
        if self.structure.is_none() {
            return Ok(());
        }
        self.ask(SAVEPOINT, cancel).await?;
        let checked = self.check_structure(true, cancel).await;
        let code = |error: &Error| error.code.clone().unwrap_or_default();
        match checked {
            Err(error) if MAY_NOT_LOCK.contains(&code(&error).as_str()) => {
                self.is_locked = false;
                self.insist("rollback to savepoint querent_rows").await?;
                Ok(())
            }
            checked => checked,
        }
    }

    async fn check_structure(
        &mut self,
        lock: bool,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let Some(before) = &self.structure else {
            return Ok(());
        };
        let canceler = self.database.canceler();
        let work = self.database.structure(&self.target, lock);
        let Some(now) = until_cancelled(canceler, cancel, work).await else {
            self.given_up = true;
            return Err(given_up());
        };
        let now = now?;
        if now == *before && !now.is_empty() {
            return Ok(());
        }
        Err(Error::new(
            ErrorKind::Statement,
            "the table has changed since the file was compared with it, so nothing was imported. Try \
             again",
        ))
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
        let schema = match self.target.schema.as_str() {
            "" => "database()".to_owned(),
            schema => text(schema),
        };
        let name = text(&self.target.name);
        // MySQL compares these names without capitals, although `orders` and `Orders` can be two
        // tables. Only a server that keeps all names in small letters has another one than here.
        let question = format!(
            "select e.transactions, t.engine from information_schema.tables t \
             left join information_schema.engines e on e.engine = t.engine \
             where t.table_schema = {schema} and cast(t.table_name as binary) = \
             cast(if(@@lower_case_table_names = 1, lower({name}), {name}) as binary)"
        );
        let said = self.ask(&question, cancel).await?;
        let [row] = &said.rows[..] else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "the database doesn't say whether this table can undo changes, so an import that \
                 goes wrong could leave half of the rows",
            ));
        };
        let value = |at: usize| row.get(at)?.as_str();
        if value(0) != Some("YES") {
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
        loop {
            // After a failure there is nothing that could be in the way of others.
            let step = if self.failure.is_some() {
                inbox.recv().await
            } else {
                match timeout(PATIENCE, inbox.recv()).await {
                    Ok(step) => step,
                    Err(_) => {
                        let message = format!(
                            "for {} seconds no rows have come, so the import was given up",
                            PATIENCE.as_secs()
                        );
                        self.fail(Error::new(ErrorKind::Timeout, message).into())
                            .await;
                        continue;
                    }
                }
            };
            let Some(step) = step else {
                break;
            };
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
        check_width(&self.target, rows)?;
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
        if !self.is_locked {
            self.check_structure(false, cancel).await?;
            self.is_locked = true;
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;
    use querent_core::{
        AgentAccess, Cancel, Converted, LoadColumn, Summary,
        catalog::{Catalog, ObjectPath},
    };

    use super::*;

    /// What goes wrong in a database that otherwise does what it is told.
    #[derive(Clone, Copy, Default, PartialEq)]
    enum Trouble {
        #[default]
        None,
        /// It takes one row less than it gets, without an error.
        SwallowsARow,
        LosesTheConnectionAtCommit,
        RefusesTheCommit,
        CannotUndoEverything,
        BeginsNothing,
        /// Refuses this row of all, and doesn't say which one it is.
        RefusesRow(usize),
        TableChanged,
        LosesTheConnectionAtCreate,
        RefusesToCreate,
        /// The user may only insert.
        RefusesToLock,
        /// The same, and the table is another one.
        RefusesToLockAnother,
    }

    #[derive(Default)]
    struct Scripted {
        trouble: Trouble,
        state: TransactionState,
        lost: bool,
        loaded: usize,
        /// Of `loaded`, at the savepoint.
        saved: usize,
        said: Arc<Mutex<Vec<String>>>,
    }

    struct Nothing;

    #[async_trait]
    impl Cancel for Nothing {
        async fn cancel(&self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl Scripted {
        fn lose(&mut self) -> Error {
            self.lost = true;
            Error::new(ErrorKind::Lost, "the connection broke")
        }
    }

    #[async_trait]
    impl Database for Scripted {
        async fn run(
            &mut self,
            text: &str,
            _: Limits,
            output: mpsc::Sender<Output>,
        ) -> Result<Summary, Error> {
            lock(&self.said).push(text.to_owned());
            let first = text.split(' ').next().unwrap_or_default();
            match (first, self.trouble) {
                ("begin" | "start", Trouble::BeginsNothing) => {}
                ("begin" | "start", _) => self.state = TransactionState::Open,
                ("savepoint", _) => self.saved = self.loaded,
                ("rollback", _) if text.contains("savepoint") => self.loaded = self.saved,
                ("rollback", trouble) => {
                    self.state = TransactionState::Idle;
                    if trouble == Trouble::CannotUndoEverything {
                        let warning = Notice {
                            severity: "Warning".to_owned(),
                            code: Some(NOT_UNDONE.to_owned()),
                            message: "some tables couldn't be rolled back".to_owned(),
                            detail: None,
                            hint: None,
                        };
                        let _ = output.send(Output::Notice(warning)).await;
                    }
                }
                ("commit", Trouble::LosesTheConnectionAtCommit) => return Err(self.lose()),
                ("commit", Trouble::RefusesTheCommit) => {
                    self.state = TransactionState::Idle;
                    return Err(Error::new(
                        ErrorKind::Statement,
                        "a constraint doesn't hold",
                    ));
                }
                ("commit", _) => self.state = TransactionState::Idle,
                ("create", Trouble::LosesTheConnectionAtCreate) => return Err(self.lose()),
                ("create", Trouble::RefusesToCreate) => {
                    return Err(Error::new(ErrorKind::Statement, "it exists"));
                }
                ("select", _) if text.contains("information_schema") => {
                    let cells = ["YES", "InnoDB"].map(|text| Cell::Text(text.to_owned()));
                    let _ = output.send(Output::Rows(vec![cells.to_vec()])).await;
                }
                _ => {}
            }
            Ok(Summary::default())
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

        async fn load(&mut self, _: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError> {
            if let Trouble::RefusesRow(bad) = self.trouble
                && (self.loaded..self.loaded + rows.len()).contains(&bad)
            {
                return Err(Error::new(ErrorKind::Statement, "no such parent").into());
            }
            self.loaded += rows.len();
            let swallowed = usize::from(self.trouble == Trouble::SwallowsARow);
            Ok((rows.len() - swallowed) as u64)
        }

        async fn structure(&mut self, _: &LoadTarget, lock: bool) -> Result<String, Error> {
            Ok(match self.trouble {
                Trouble::RefusesToLock | Trouble::RefusesToLockAnother if lock => {
                    return Err(Error::new(ErrorKind::Statement, "denied").code("42501"));
                }
                Trouble::TableChanged | Trouble::RefusesToLockAnother => "id text".to_owned(),
                _ => "id integer".to_owned(),
            })
        }

        async fn close(self: Box<Self>) {}
    }

    /// The parts of an import that a test looks at.
    struct Outcome {
        begun: Result<(), Error>,
        /// Before the end, when nothing was asked for that long.
        rows: Vec<ImportRowsResult>,
        end: Option<ImportEndResult>,
        said: Vec<String>,
    }

    async fn import(
        trouble: Trouble,
        kind: DatabaseKind,
        create: bool,
        batches: &[usize],
        waits: Duration,
        says: u64,
    ) -> Outcome {
        let said = Arc::<Mutex<Vec<String>>>::default();
        let mut database = Scripted {
            trouble,
            said: Arc::clone(&said),
            ..Scripted::default()
        };
        let mut importing = Importing {
            database: &mut database,
            kind,
            target: LoadTarget {
                table: "t".to_owned(),
                schema: String::new(),
                name: "t".to_owned(),
                columns: vec![LoadColumn {
                    name: "id".to_owned(),
                    written: "id".to_owned(),
                    type_name: "integer".to_owned(),
                }],
            },
            structure: (!create).then(|| "id integer".to_owned()),
            is_locked: true,
            create: create.then(|| "create table t (id integer)".to_owned()),
            created: false,
            given_up: false,
            taken: 0,
            notices: Vec::new(),
            failure: None,
        };
        let begun = importing.begin(&CancellationToken::new()).await;
        let mut outcome = Outcome {
            begun: begun.clone(),
            rows: Vec::new(),
            end: None,
            said: Vec::new(),
        };
        if begun.is_err() {
            let left = importing.undo().await;
            if left == ImportLeft::EmptyTable {
                outcome.said.push("table left".to_owned());
            }
        } else {
            let (steps, inbox) = mpsc::unbounded_channel();
            let client = async {
                let mut rows = Vec::new();
                for count in batches {
                    let (answer, told) = oneshot::channel();
                    let batch = vec![vec![Some("1".to_owned())]; *count];
                    let cancel = CancellationToken::new();
                    let step = Step::Rows {
                        rows: batch,
                        cancel,
                        answer,
                    };
                    assert!(steps.send(step).is_ok());
                    rows.push(told.await.unwrap());
                    tokio::time::sleep(waits).await;
                }
                let (answer, told) = oneshot::channel();
                assert!(steps.send(Step::End { rows: says, answer }).is_ok());
                (rows, told.await.unwrap())
            };
            let ((), (rows, end)) = tokio::join!(importing.work(inbox), client);
            outcome.rows = rows;
            outcome.end = Some(end);
        }
        outcome.said.extend(lock(&said).iter().cloned());
        outcome
    }

    async fn end_of(
        trouble: Trouble,
        batches: &[usize],
        says: u64,
    ) -> (ImportEndResult, Vec<String>) {
        let kind = DatabaseKind::Mysql;
        let outcome = import(trouble, kind, false, batches, Duration::ZERO, says).await;
        assert!(outcome.begun.is_ok());
        (outcome.end.unwrap(), outcome.said)
    }

    #[tokio::test]
    async fn rows_are_kept_only_when_all_of_them_have_arrived() {
        let (end, said) = end_of(Trouble::None, &[3, 2], 5).await;
        assert_eq!((end.rows, &end.failure), (5, &None));
        assert_eq!(said.last().unwrap(), "commit");

        let (end, said) = end_of(Trouble::None, &[3, 2], 6).await;
        assert_eq!(end.failure.unwrap().left, ImportLeft::Nothing);
        assert!(!said.contains(&"commit".to_owned()));
        assert_eq!(said.last().unwrap(), "rollback");

        let (end, said) = end_of(Trouble::SwallowsARow, &[3], 3).await;
        let failure = end.failure.unwrap();
        assert!(failure.error.message.contains("taken 2 of 3 rows"));
        assert!(!said.contains(&"commit".to_owned()));
    }

    #[tokio::test]
    async fn what_is_left_is_only_said_when_it_is_certain() {
        for (trouble, left) in [
            (Trouble::LosesTheConnectionAtCommit, ImportLeft::Unknown),
            (Trouble::RefusesTheCommit, ImportLeft::Nothing),
            (Trouble::RefusesRow(1), ImportLeft::Nothing),
        ] {
            let (end, _) = end_of(trouble, &[2], 2).await;
            assert_eq!(end.failure.unwrap().left, left);
        }
        // Here only the number of rows is wrong.
        let (end, _) = end_of(Trouble::CannotUndoEverything, &[2], 3).await;
        assert_eq!(end.failure.unwrap().left, ImportLeft::Something);
    }

    #[tokio::test]
    async fn the_row_is_found_when_the_database_does_not_name_it() {
        for bad in [0, 1, 4, 6] {
            let (end, said) = end_of(Trouble::RefusesRow(bad), &[2, 5], 7).await;
            assert_eq!(end.failure.unwrap().row, Some(bad as u64));
            assert_eq!(said.last().unwrap(), "rollback");
        }
    }

    #[tokio::test]
    async fn nothing_goes_into_a_table_without_a_transaction_or_into_another_one() {
        for trouble in [Trouble::BeginsNothing, Trouble::TableChanged] {
            for kind in [DatabaseKind::Postgres, DatabaseKind::Mysql] {
                let outcome = import(trouble, kind, false, &[1], Duration::ZERO, 1).await;
                assert!(outcome.begun.is_err());
                assert!(!outcome.said.contains(&"commit".to_owned()));
            }
        }
    }

    #[tokio::test]
    async fn without_the_right_to_lock_the_table_is_looked_at_after_the_first_rows() {
        let (end, said) = end_of(Trouble::RefusesToLock, &[2, 3], 5).await;
        assert_eq!((end.rows, end.failure), (5, None));
        assert_eq!(said.last().unwrap(), "commit");

        let (end, said) = end_of(Trouble::RefusesToLockAnother, &[2, 3], 5).await;
        let failure = end.failure.unwrap();
        assert!(failure.error.message.starts_with("the table has changed"));
        assert_eq!(failure.left, ImportLeft::Nothing);
        assert!(!said.contains(&"commit".to_owned()));
    }

    /// Says what it makes of a value, or why not.
    struct Converting(fn(Option<&str>) -> Result<(), Error>);

    #[async_trait]
    impl Database for Converting {
        async fn run(
            &mut self,
            _: &str,
            _: Limits,
            _: mpsc::Sender<Output>,
        ) -> Result<Summary, Error> {
            Ok(Summary::default())
        }

        fn canceler(&self) -> Arc<dyn Cancel> {
            Arc::new(Nothing)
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

        async fn convert(
            &mut self,
            _: &LoadTarget,
            _: bool,
            rows: &[LoadRow],
        ) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
            for row in rows {
                (self.0)(row[0].as_deref())?;
            }
            Ok(vec![vec![None]; rows.len()])
        }

        async fn close(self: Box<Self>) {}
    }

    async fn convert_with(
        judge: fn(Option<&str>) -> Result<(), Error>,
        values: &[&str],
    ) -> ConvertFailure {
        let table = TableName {
            schema: String::new(),
            name: "t".to_owned(),
        };
        let columns = vec![ImportColumn {
            name: "id".to_owned(),
            type_name: "shape".to_owned(),
        }];
        let target = target_of(&table, &columns, DatabaseKind::Postgres).unwrap();
        let rows = values.iter().map(|value| vec![Some((*value).to_owned())]);
        let params = ConvertParams {
            session: 1,
            table,
            exists: true,
            columns,
            rows: rows.collect(),
        };
        let mut database = Converting(judge);
        let never = CancellationToken::new();
        let result = convert_all(&mut database, &target, &params, &never).await;
        result.failure.unwrap()
    }

    #[tokio::test]
    async fn the_first_bad_value_is_named() {
        for bad in 0..7 {
            let mut values = ["good"; 7];
            values[bad] = "bad";
            let judge = |value: Option<&str>| match value {
                Some("bad") => Err(Error::new(ErrorKind::Statement, "no such shape")),
                // A type that takes no nulls, which says nothing about the statement.
                None => Err(Error::new(ErrorKind::Statement, "not null").code("23502")),
                _ => Ok(()),
            };
            let failure = convert_with(judge, &values).await;
            assert_eq!(failure.row, Some(bad));
            assert_eq!(failure.error.kind, ErrorKind::Statement);
            // And of several, the first one.
            values[6] = "bad";
            assert_eq!(convert_with(judge, &values).await.row, Some(bad));
        }
    }

    #[tokio::test]
    async fn no_value_is_blamed_for_what_is_wrong_with_the_type() {
        let refuses_all =
            |_: Option<&str>| Err(Error::new(ErrorKind::Statement, "out of sort memory"));
        let failure = convert_with(refuses_all, &["a", "b"]).await;
        assert_eq!((failure.row, failure.column), (None, None));
        assert_eq!(failure.error.kind, ErrorKind::Unsupported);
        assert_eq!(failure.error.message, "it says: out of sort memory");

        let writes = |value: Option<&str>| match value {
            Some(_) => Err(Error::new(ErrorKind::ReadOnly, "cannot execute DELETE").code("25006")),
            None => Ok(()),
        };
        let failure = convert_with(writes, &["a", "b"]).await;
        assert_eq!(failure.row, None);
        assert_eq!(failure.error.kind, ErrorKind::Unsupported);
    }

    #[tokio::test]
    async fn a_new_table_goes_away_again_or_somebody_hears_of_it() {
        for kind in [DatabaseKind::Mysql, DatabaseKind::Oracle] {
            let run = |trouble| import(trouble, kind, true, &[2], Duration::ZERO, 2);
            let outcome = run(Trouble::BeginsNothing).await;
            assert!(outcome.said.last().unwrap().starts_with("drop table t"));
            // Nobody knows whether it was made.
            let outcome = run(Trouble::LosesTheConnectionAtCreate).await;
            assert_eq!(outcome.said[0], "table left");
            // It isn't from here, so it stays.
            let outcome = run(Trouble::RefusesToCreate).await;
            assert!(!outcome.said.iter().any(|text| text.starts_with("drop")));
            assert_ne!(outcome.said[0], "table left");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_import_without_a_client_that_says_anything_is_given_up() {
        let run = |waits| {
            let kind = DatabaseKind::Postgres;
            import(Trouble::None, kind, false, &[1, 1], waits, 2)
        };
        let outcome = run(PATIENCE - Duration::from_secs(1)).await;
        assert_eq!(outcome.end.unwrap().failure, None);
        let outcome = run(PATIENCE + Duration::from_secs(1)).await;
        let failure = outcome.rows[1].failure.clone().unwrap();
        assert_eq!(failure.error.kind, ErrorKind::Timeout);
        assert_eq!(failure.left, ImportLeft::Nothing);
        assert_eq!(
            outcome
                .said
                .iter()
                .filter(|text| *text == "rollback")
                .count(),
            1
        );
        assert!(!outcome.said.contains(&"commit".to_owned()));
    }

    #[test]
    fn the_engine_itself_looks_after_the_rules_of_a_connection() {
        let rules = |access, production| ConnectionRules {
            kind: DatabaseKind::Postgres,
            access,
            agents: AgentAccess::Rows,
            production,
        };
        let params = |confirmed| ImportParams {
            session: 1,
            connection: "x".to_owned(),
            version: Default::default(),
            table: TableName {
                schema: String::new(),
                name: "t".to_owned(),
            },
            columns: vec![ImportColumn {
                name: "id".to_owned(),
                type_name: "integer".to_owned(),
            }],
            structure: None,
            create: None,
            confirmed,
        };
        let code = |access, production, confirmed| {
            let checked = check_import(&rules(access, production), &params(confirmed));
            checked.err().map(|error| error.code)
        };
        assert_eq!(code(Access::ReadWrite, false, false), None);
        assert_eq!(code(Access::ReadWrite, true, true), None);
        assert_eq!(code(Access::ReadOnly, false, true), Some(code::REFUSED));
        assert_eq!(
            code(Access::ReadWrite, true, false),
            Some(code::NEEDS_CONFIRMATION)
        );
        let reads =
            |production, sql: &str| check_reading(&rules(Access::ReadWrite, production), sql);
        assert_eq!(reads(true, "select 1"), Ok(true));
        assert_eq!(reads(false, "select f()"), Ok(false));
        assert!(reads(true, "select f()").is_err());
        assert!(reads(false, "delete from t").is_err());
    }

    /// Before version 23, nothing in Oracle keeps a function from writing.
    #[tokio::test]
    async fn an_old_oracle_runs_only_what_certainly_reads() {
        struct Old(Arc<AtomicBool>);

        #[async_trait]
        impl Database for Old {
            async fn run(
                &mut self,
                text: &str,
                _: Limits,
                _: mpsc::Sender<Output>,
            ) -> Result<Summary, Error> {
                if text.starts_with("alter session") {
                    let message = "no such option";
                    return Err(Error::new(ErrorKind::Statement, message).code("ORA-02248"));
                }
                self.0.store(true, Ordering::Relaxed);
                Ok(Summary::default())
            }

            fn canceler(&self) -> Arc<dyn Cancel> {
                Arc::new(Nothing)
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

        for is_certain in [true, false] {
            let has_run = Arc::<AtomicBool>::default();
            let (output, _rows) = mpsc::channel(1);
            let (result, after) = run_reading(
                &mut Old(Arc::clone(&has_run)),
                DatabaseKind::Oracle,
                ("select f() from dual", is_certain),
                &CancellationToken::new(),
                output,
            )
            .await;
            assert_eq!(result.is_ok(), is_certain);
            assert_eq!(after, After::Ends);
            assert_eq!(has_run.load(Ordering::Relaxed), is_certain);
        }
    }
}
