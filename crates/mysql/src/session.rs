//! A session: what surrounds a statement so that it obeys the time limit and can't write where
//! it must not.
//!
//! In a session for an agent, the login must be able to do nothing but read, see `grants`.
//! Every statement then runs between `start transaction read only` and `rollback`, and the
//! connection is reset afterwards, which releases locks and forgets variables. As a second
//! line, only statements that begin with a usual word run.
//!
//! In a session of the user with `access = "read-only"`, a statement outside of a transaction
//! runs in the same way, but with a commit, and without the reset. Statements that can leave the
//! transaction behind them, such as `call`, are refused there.

use std::{
    pin::pin,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use async_trait::async_trait;
use querent_core::{
    Access, Cancel, Converted, Error, ErrorKind, Limits, LoadError, LoadRow, LoadTarget, Notice,
    Output, Purpose, Session, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    facts::{Facts, MissingRight, ObjectName, Question},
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
    error::{INTERRUPTED, TOO_LONG, cancelled, not_run},
    facts, grants, load,
    statement::{self, Ran},
    wire::{IN_READ_ONLY_TRANSACTION, IN_TRANSACTION, INIT_DB, PING, RESET_CONNECTION, Wire},
    words::{first_word, only_reads},
};

/// Time between two requests to cancel a statement that has taken too long.
const CANCEL_AGAIN: Duration = Duration::from_millis(500);
/// After this long without an effect the connection is given up.
const CANCEL_PATIENCE: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
/// A request to cancel can hit what the driver does after a statement. Then it tries again.
const ATTEMPTS: usize = 5;
const WARNINGS: usize = 1_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    ReadWrite,
    /// The user's own session with a profile that only allows reading.
    ReadOnly,
    Agent,
}

pub struct MysqlSession {
    wire: Wire,
    canceler: Arc<Canceler>,
    mode: Mode,
    /// Stays true when a call is dropped before it has ended.
    busy: bool,
    /// What goes out with the next statement.
    notices: Vec<Notice>,
    /// The server has stopped saying when the character set changes.
    untracked: bool,
    /// See `Session::for_files`.
    for_files: bool,
    /// The server refuses values that it would have to change.
    strict: bool,
}

impl MysqlSession {
    pub async fn new(
        mut wire: Wire,
        canceler: Canceler,
        purpose: Purpose,
        access: Access,
    ) -> Result<Self, Error> {
        let mode = match (purpose, access) {
            (Purpose::Agent, _) => Mode::Agent,
            (Purpose::User, Access::ReadOnly) => Mode::ReadOnly,
            (Purpose::User, Access::ReadWrite) => Mode::ReadWrite,
        };
        if mode != Mode::ReadWrite {
            wire.execute("set session transaction read only").await?;
        }
        let mut notices = Vec::new();
        // An agent could do nothing about it.
        if mode != Mode::Agent
            && let Some(way) = canceler.open_without_tls()
        {
            let message = format!("the server doesn't offer TLS, so {way} is not encrypted");
            notices.push(notice("WARNING", &message));
        }
        Ok(Self {
            wire,
            canceler: Arc::new(canceler),
            mode,
            busy: false,
            notices,
            untracked: false,
            for_files: false,
            strict: false,
        })
    }

    async fn guarded(
        &mut self,
        text: &str,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        let word = first_word(text);
        let word = word.as_deref();
        match self.mode {
            Mode::ReadWrite => {
                let result = self.statement(text, limits, output).await;
                self.restore_encoding(word).await;
                result
            }
            Mode::Agent => {
                refuse_for_agents(text, word)?;
                self.check_powers().await?;
                self.begin_agent(limits.time).await?;
                let result = self.statement(text, limits, output).await;
                self.reset().await;
                if result.is_ok() && matches!(word, Some("set" | "use")) {
                    let _ = output
                        .send(Output::Notice(notice(
                            "WARNING",
                            "in sessions of agents, settings end with the statement that makes them",
                        )))
                        .await;
                }
                result
            }
            Mode::ReadOnly => self.read_only(text, word, limits, output).await,
        }
    }

    async fn read_only(
        &mut self,
        text: &str,
        word: Option<&str>,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        refuse_unless_it_reads(text)?;
        // The statement before may have made the session read-write. A function may have changed
        // how the server reads the next one.
        for set in [
            "set session transaction read only",
            "set character_set_client = utf8mb4",
        ] {
            self.wire.execute(set).await.map_err(not_run)?;
        }
        // `begin` has to stay open.
        let wrap =
            self.wire.status & IN_TRANSACTION == 0 && !matches!(word, Some("begin" | "start"));
        if wrap {
            self.wire
                .execute("start transaction read only")
                .await
                .map_err(not_run)?;
        }
        let mut result = self.statement(text, limits, output).await;
        self.restore_encoding(word).await;
        if self.wire.status & IN_TRANSACTION == 0 {
            return result;
        }
        if self.wire.status & IN_READ_ONLY_TRANSACTION == 0 {
            self.end("rollback").await;
            return result.and(Err(Error::new(
                ErrorKind::ReadOnly,
                "this connection is read-only, so the read-write transaction was rolled back",
            )));
        }
        if wrap {
            if result.is_ok()
                && let Err(error) = self.wire.execute("commit").await
            {
                result = Err(error);
            }
            if result.is_err() {
                self.end("rollback").await;
            }
        }
        result
    }

    /// Before anything is sent: a request to cancel that is still on its way would stop it.
    async fn settle(&mut self) -> Result<(), Error> {
        if self.canceler.settle().await {
            return Ok(());
        }
        self.wire.lost = true;
        Err(Error::new(
            ErrorKind::Lost,
            "a request to cancel got no answer and may still arrive, so this connection was given \
             up. The statement was not run",
        ))
    }

    /// The queries of the driver read what the server writes about tables and rights, which
    /// `sql_mode` changes, and `sql_select_limit` would cut their answers. Returns what was set.
    async fn set_for_own_queries(&mut self) -> Result<String, Error> {
        let ask = "select @@sql_mode, @@sql_quote_show_create + 0, @@sql_select_limit";
        let row = self.wire.query(ask).await?.into_iter().next();
        let [Some(mode), Some(quote), Some(limit)] = row.as_deref().unwrap_or_default() else {
            return Err(self.wire.garbage());
        };
        let back = format!(
            "set session sql_mode = '{}', sql_quote_show_create = {}, sql_select_limit = {}",
            mode.replace('\'', "''"),
            quote.parse::<u8>().unwrap_or(1),
            limit.parse::<u64>().unwrap_or(u64::MAX),
        );
        let plain = format!(
            "set session sql_mode = '', sql_quote_show_create = 1, sql_select_limit = {}",
            u64::MAX
        );
        self.wire.execute(&plain).await?;
        Ok(back)
    }

    /// Puts back what was set. The session is lost if that is impossible.
    async fn set_back(&mut self, back: &str) {
        for _ in 0..ATTEMPTS {
            if self.wire.lost || self.wire.execute(back).await.is_ok() {
                return;
            }
        }
        self.wire.lost = true;
    }

    async fn check_powers(&mut self) -> Result<(), Error> {
        let back = self.set_for_own_queries().await.map_err(not_run)?;
        let lines = grants::load(&mut self.wire, true).await;
        self.set_back(&back).await;
        let lines = lines.map_err(not_run)?;
        match grants::power(&lines) {
            None => Ok(()),
            Some(reason) => Err(grants::too_powerful(
                self.canceler.user(),
                &reason,
                self.canceler.database(),
            )),
        }
    }

    async fn begin_agent(&mut self, time: Option<Duration>) -> Result<(), Error> {
        // The driver watches the time itself. This is for the case that the engine dies, because
        // the server would go on with a query until it has something to send.
        let time = time.map_or(Duration::from_secs(3_600), |time| {
            time.saturating_add(Duration::from_secs(5))
        });
        let backstop = if self.wire.mariadb {
            format!("max_statement_time = {}", time.as_secs().min(31_536_000))
        } else {
            format!(
                "max_execution_time = {}",
                time.as_millis().min(4_294_967_295)
            )
        };
        let begun = async {
            self.wire
                .execute("set session transaction read only")
                .await?;
            self.wire
                .execute(&format!("set session {backstop}"))
                .await?;
            self.wire.execute("start transaction read only").await
        }
        .await;
        match begun {
            Ok(done) if done.status & IN_READ_ONLY_TRANSACTION != 0 => Ok(()),
            Ok(_) => {
                self.reset().await;
                Err(Error::new(
                    ErrorKind::Internal,
                    "the transaction could not be made read-only, so the statement was not run",
                ))
            }
            Err(error) => {
                self.reset().await;
                Err(not_run(error))
            }
        }
    }

    /// Leaves nothing of an agent's statement behind. If that is impossible the session is lost,
    /// because the next statement would run in the wrong state.
    async fn reset(&mut self) {
        for _ in 0..ATTEMPTS {
            if self.wire.lost {
                return;
            }
            let database = self.canceler.database().map(str::to_owned);
            let done = async {
                // Rolls back, and releases locks, variables, temporary tables and statements.
                self.wire.simple(RESET_CONNECTION, &[]).await?;
                self.wire.execute("set names utf8mb4").await?;
                self.wire
                    .execute("set session transaction read only")
                    .await?;
                if let Some(database) = database {
                    self.wire.simple(INIT_DB, database.as_bytes()).await?;
                }
                Ok::<_, Error>(())
            }
            .await;
            if done.is_ok() {
                return;
            }
        }
        self.wire.lost = true;
    }

    async fn end(&mut self, how: &str) {
        for _ in 0..ATTEMPTS {
            if self.wire.lost {
                return;
            }
            let done = self.wire.execute(how).await;
            if done.is_ok_and(|done| done.status & IN_TRANSACTION == 0) {
                return;
            }
        }
        self.wire.lost = true;
    }

    /// An error says nothing about the transaction, which some errors end, such as a deadlock.
    async fn refresh_status(&mut self) {
        if !self.wire.lost && self.wire.simple(PING, &[]).await.is_err() {
            self.wire.lost = true;
        }
    }

    async fn statement(
        &mut self,
        text: &str,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        self.canceler.asked.store(false, Ordering::SeqCst);
        self.wire.changed = false;
        let result = statement::run(&mut self.wire, &self.canceler, text, limits, output).await;
        let ran = match result {
            Ok(ran) => ran,
            Err(error) => {
                self.refresh_status().await;
                return Err(self.by_us(error));
            }
        };
        if ran.stopped {
            self.refresh_status().await;
        }
        self.tell(&ran, output).await?;
        // A statement that is interrupted can end like any other, with a wrong result.
        if self.canceler.asked.load(Ordering::SeqCst) && !ran.stopped {
            if !limits.may_write {
                return Err(
                    Error::new(ErrorKind::Cancelled, "the statement was cancelled")
                        .code(INTERRUPTED),
                );
            }
            // An error would say that nothing was written, which nobody knows.
            let mut warning = notice(
                "WARNING",
                "the statement was asked to stop and ended normally all the same",
            );
            warning.detail = Some(
                "It may have ended early, and what it wrote may have taken effect.".to_owned(),
            );
            self.notices.push(warning);
        }
        Ok(ran.summary)
    }

    /// The server refuses values from here on that it would have to change.
    async fn begin_strict(&mut self) -> Result<(), Error> {
        self.settle().await?;
        self.busy = true;
        self.canceler.asked.store(false, Ordering::SeqCst);
        if !self.strict {
            self.wire.execute(load::STRICT).await?;
            self.strict = true;
        }
        Ok(())
    }

    fn by_us(&self, error: Error) -> Error {
        if self.canceler.asked.load(Ordering::SeqCst) {
            cancelled(error)
        } else {
            error
        }
    }

    async fn tell(&mut self, ran: &Ran, output: &mpsc::Sender<Output>) -> Result<(), Error> {
        if ran.warnings > 0 && !ran.stopped && !self.wire.lost {
            let show = format!("show warnings limit {WARNINGS}");
            for row in self.wire.query(&show).await.unwrap_or_default() {
                let mut values = row.into_iter().map(Option::unwrap_or_default);
                let (Some(severity), Some(code), Some(message)) =
                    (values.next(), values.next(), values.next())
                else {
                    continue;
                };
                let mut warning = notice(&severity, &message);
                warning.code = Some(code);
                let _ = output.send(Output::Notice(warning)).await;
            }
        }
        if ran.garbled && self.for_files {
            return Err(Error::new(
                ErrorKind::Statement,
                "some texts aren't valid UTF-8, so a file can't have them as they are",
            )
            .hint("`hex(column)` gives the bytes"));
        }
        if ran.garbled {
            let garbled = "some characters are not UTF-8 and are shown as \u{fffd}";
            let _ = output
                .send(Output::Notice(notice("WARNING", garbled)))
                .await;
        }
        if ran.more_results > 0 {
            let more = format!(
                "the statement had {} more results, which Querent doesn't show",
                ran.more_results
            );
            let _ = output.send(Output::Notice(notice("WARNING", &more))).await;
        }
        Ok(())
    }

    /// Texts are read and written as UTF-8 here. After `set names latin1` the server would take
    /// them for something else, and nobody would notice that they are wrong.
    ///
    /// Asking changes what `row_count()` returns, so it isn't done after a plain read or write,
    /// unless the server says that something has changed, which a function can do.
    async fn restore_encoding(&mut self, word: Option<&str>) {
        if self.wire.lost || (word.is_some_and(is_plain) && !self.wire.changed && !self.untracked) {
            return;
        }
        let ask = "select @@character_set_client, @@character_set_connection, \
                   @@character_set_results, @@session_track_system_variables";
        let row = self.wire.query(ask).await.ok();
        let row = row.and_then(|rows| rows.into_iter().next());
        if let Some(row) = &row {
            // The user can switch off what `changed` relies on.
            let tracked = row.get(3).and_then(Option::as_deref).unwrap_or_default();
            self.untracked = tracked != "*"
                && !["client", "connection", "results"].iter().all(|part| {
                    let name = format!("character_set_{part}");
                    tracked.split(',').any(|one| one.trim() == name)
                });
            if row.iter().take(3).all(|v| v.as_deref() == Some("utf8mb4")) {
                return;
            }
        }
        let back = "set character_set_client = utf8mb4, character_set_connection = utf8mb4, \
                    character_set_results = utf8mb4";
        let restored = self.wire.execute(back).await.is_ok();
        let mut warning = notice(
            "WARNING",
            "the statement changed the character set, and Querent only works with utf8mb4",
        );
        warning.detail = Some(if restored {
            "It is utf8mb4 again.".to_owned()
        } else {
            self.wire.lost = true;
            "It could not be set back, so this connection was given up.".to_owned()
        });
        self.notices.push(warning);
    }

    async fn send_notices(&mut self, output: &mpsc::Sender<Output>) {
        for notice in std::mem::take(&mut self.notices) {
            // Nobody may be listening any more.
            let _ = output.send(Output::Notice(notice)).await;
        }
    }
}

fn notice(severity: &str, message: &str) -> Notice {
    Notice {
        severity: severity.to_owned(),
        code: None,
        message: message.to_owned(),
        detail: None,
        hint: None,
    }
}

/// Statements that change the character set at most through a function or a trigger.
fn is_plain(word: &str) -> bool {
    const PLAIN: [&str; 22] = [
        "select",
        "insert",
        "update",
        "delete",
        "replace",
        "with",
        "show",
        "table",
        "values",
        "describe",
        "desc",
        "explain",
        "begin",
        "start",
        "commit",
        "rollback",
        "savepoint",
        "release",
        "create",
        "alter",
        "drop",
        "truncate",
    ];
    PLAIN.contains(&word)
}

/// The first statements would only confuse an agent, whose transactions the driver controls.
/// `kill` needs no right for one's own user, who may be the person at the other end. To refuse it
/// prevents accidents and is no protection.
fn refuse_for_agents(text: &str, word: Option<&str>) -> Result<(), Error> {
    let message = match word {
        Some("begin" | "start" | "commit" | "rollback" | "savepoint" | "release" | "xa") => {
            "sessions of agents have no transactions of their own: every statement runs in a \
             read-only transaction that is rolled back"
        }
        Some("kill") => "agents can only read, and `kill` ends what others are doing",
        // The login can't write anyway. This also holds for what `show grants` doesn't list.
        _ => return refuse_unless_it_reads(text),
    };
    Err(Error::new(ErrorKind::ReadOnly, message))
}

fn refuse_unless_it_reads(text: &str) -> Result<(), Error> {
    if only_reads(text) {
        return Ok(());
    }
    // The usual case, for which the hint below makes no sense.
    const CHANGES: [&str; 14] = [
        "insert", "update", "delete", "replace", "load", "create", "alter", "drop", "truncate",
        "rename", "grant", "revoke", "call", "lock",
    ];
    if let Some(word) = first_word(text).filter(|word| CHANGES.contains(&&**word)) {
        let what = match &*word {
            "call" => "a procedure can change something",
            _ => "it changes something",
        };
        let message = format!("only reading is allowed here, and `{word}` can't run: {what}");
        return Err(Error::new(ErrorKind::ReadOnly, message));
    }
    Err(Error::new(
        ErrorKind::ReadOnly,
        "only reading is allowed here, and a statement like this one could write or change the \
         server all the same",
    )
    .hint(
        "Start it with the word that says what it does, such as `select` or `show`, without \
         `/*! */`. `set` may only change the session.",
    ))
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
    let ours = error
        .code
        .as_deref()
        .is_some_and(|code| code == INTERRUPTED || TOO_LONG.contains(&code));
    if !ours {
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
impl Session for MysqlSession {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        self.settle().await?;
        self.busy = true;
        let canceler = Arc::clone(&self.canceler);
        let work = async {
            self.send_notices(&output).await;
            let result = self.guarded(statement, limits, &output).await;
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
        // When the connection is gone, the server rolls back what was open.
        if !self.wire.lost && self.wire.status & IN_TRANSACTION != 0 {
            TransactionState::Open
        } else {
            TransactionState::Idle
        }
    }

    fn is_lost(&self) -> bool {
        self.wire.lost
    }

    fn keeps_failed_schema_changes(&self) -> bool {
        // MySQL has made them all or nothing with version 8, the oldest that is let in. MariaDB
        // hasn't: `drop table a, b` drops `a` and then finds that there is no `b`.
        self.wire.mariadb
    }

    fn refuses_writes(&self) -> bool {
        self.mode != Mode::ReadWrite
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        self.settle().await?;
        self.busy = true;
        self.canceler.asked.store(false, Ordering::SeqCst);
        let result = match self.set_for_own_queries().await {
            Ok(back) => {
                let result = catalog::load(&mut self.wire, self.mode == Mode::Agent).await;
                self.set_back(&back).await;
                result
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.refresh_status().await;
        }
        self.busy = false;
        result.map_err(|error| self.by_us(error))
    }

    async fn facts(&mut self, question: &Question) -> Result<Facts, Error> {
        self.settle().await?;
        self.busy = true;
        self.canceler.asked.store(false, Ordering::SeqCst);
        let result = match self.set_for_own_queries().await {
            Ok(back) => {
                let result = facts::load(&mut self.wire, question).await;
                self.set_back(&back).await;
                result
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.refresh_status().await;
        }
        self.busy = false;
        result.map_err(|error| self.by_us(error))
    }

    async fn missing_right(&mut self) -> Result<Option<MissingRight>, Error> {
        self.settle().await?;
        self.busy = true;
        self.canceler.asked.store(false, Ordering::SeqCst);
        let result = match self.set_for_own_queries().await {
            Ok(back) => {
                let result = facts::missing_right(&mut self.wire).await;
                self.set_back(&back).await;
                result
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.refresh_status().await;
        }
        self.busy = false;
        result.map_err(|error| self.by_us(error))
    }

    async fn hold(&mut self, tables: &[ObjectName]) -> Result<(), Error> {
        self.settle().await?;
        self.busy = true;
        self.canceler.asked.store(false, Ordering::SeqCst);
        let result = facts::hold(&mut self.wire, tables).await;
        self.busy = false;
        result.map_err(|error| self.by_us(error))
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        self.settle().await?;
        self.busy = true;
        self.canceler.asked.store(false, Ordering::SeqCst);
        let result = match self.set_for_own_queries().await {
            Ok(back) => {
                let result = definition::load(&mut self.wire, object).await;
                self.set_back(&back).await;
                result
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.refresh_status().await;
        }
        self.busy = false;
        result.map_err(|error| self.by_us(error))
    }

    async fn for_files(&mut self) -> Result<(), Error> {
        self.settle().await?;
        self.busy = true;
        let result = self.wire.execute(load::FOR_FILES).await;
        self.busy = false;
        self.for_files = true;
        result.map(|_| ())
    }

    async fn load(&mut self, target: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError> {
        self.begin_strict().await?;
        let result = load::load(&mut self.wire, &self.canceler, target, rows).await;
        if result.is_err() {
            self.refresh_status().await;
        }
        self.busy = false;
        result
    }

    async fn structure(&mut self, target: &LoadTarget, lock: bool) -> Result<String, Error> {
        self.begin_strict().await?;
        let result = load::structure(&mut self.wire, target, lock).await;
        self.busy = false;
        result.map_err(|error| self.by_us(error))
    }

    async fn convert(
        &mut self,
        target: &LoadTarget,
        _: bool,
        rows: &[LoadRow],
    ) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
        self.begin_strict().await?;
        let result = load::convert(&mut self.wire, target, rows).await;
        self.busy = false;
        result
    }

    async fn close(mut self: Box<Self>) {
        let _ = timeout(CLOSE_TIMEOUT, self.wire.close()).await;
    }
}

impl Drop for MysqlSession {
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

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// A column of text, `utf8mb4`.
    fn column() -> Vec<u8> {
        let mut packet = Vec::new();
        for text in ["def", "", "", "", "a", ""] {
            packet.push(text.len() as u8);
            packet.extend_from_slice(text.as_bytes());
        }
        packet.extend_from_slice(&[0x0c, 45, 0, 8, 0, 0, 0, 253, 0, 0, 0, 0, 0]);
        packet
    }

    /// Without a server, because a real one only sends text that is UTF-8, and a test can't
    /// reach one over a network.
    #[tokio::test]
    async fn an_unencrypted_network_and_text_that_is_not_utf8_are_reported() {
        let (driver, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let mut command = [0; 1024];
            let _ = server.read(&mut command).await;
            let end = vec![0xfe, 0, 0, 2, 0, 0, 0];
            let packets = [vec![1], column(), vec![2, b'a', 0xff], end];
            for (number, packet) in (1u8..).zip(packets) {
                let header = [packet.len() as u8, 0, 0, number];
                let _ = server.write_all(&header).await;
                let _ = server.write_all(&packet).await;
            }
        });
        let mut wire = Wire::new(Box::new(driver));
        wire.signed_in();
        let canceler = Canceler::unencrypted_at("192.0.2.1:3306");
        let mut session = MysqlSession::new(wire, canceler, Purpose::User, Access::ReadWrite)
            .await
            .unwrap();
        let (sender, mut receiver) = mpsc::channel(16);
        session
            .run("select a", Limits::default(), sender)
            .await
            .unwrap();
        let mut notices = Vec::new();
        while let Some(output) = receiver.recv().await {
            if let Output::Notice(notice) = output {
                notices.push(notice.message);
            }
        }
        assert!(notices[0].contains("not encrypted"), "{notices:?}");
        assert!(notices[1].contains("not UTF-8"), "{notices:?}");
    }
}
