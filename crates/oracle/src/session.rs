//! A session: what surrounds a statement so that it obeys the time limit, saves its changes and
//! can't write where it must not.
//!
//! Oracle begins a transaction with the first change, and nothing ends it by itself. Here, a
//! statement outside of a transaction is committed right after it, as in the other
//! databases. A transaction that lasts begins with `set transaction`, `savepoint` or `lock
//! table`, and ends with `commit`, `rollback`, or a statement such as `create`, which commits.

use std::{
    pin::pin,
    sync::Arc,
    time::{Duration, Instant as Clock},
};

use async_trait::async_trait;
use querent_core::{
    Access, Cancel, Cell, Converted, Error, ErrorKind, Limits, LoadError, LoadRow, LoadTarget,
    Output, Purpose, Session, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    facts::{Facts, Question},
};
use tokio::{
    runtime::Handle,
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

use crate::{
    call::{Bind, Form},
    catalog,
    connect::Connected,
    definition,
    error::{CANCELLED, CHANGED_JUST_NOW, line_start, not_run, notice},
    facts, load, rights,
    server::{Server, Whose},
    statement::{self, Ran},
    wire::Canceler,
    words::{Kind, Statement, char_position},
};

/// Time between two requests to cancel a statement that has taken too long.
const CANCEL_AGAIN: Duration = Duration::from_millis(500);
/// After this long without an effect the connection is given up.
const CANCEL_PATIENCE: Duration = Duration::from_secs(30);
/// The server compares times in whole seconds there, and a few later it works.
const CHANGED_ATTEMPTS: u32 = 6;
const CHANGED_WAIT: Duration = Duration::from_secs(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the rights of an agent's login count as known. The agent itself can't change them.
const RIGHTS_TIME: Duration = Duration::from_secs(60);

/// Between two lines that were printed.
const BETWEEN_LINES: char = '\0';

/// Hands over what `dbms_output` has collected: a line that didn't fit, whether there is one,
/// because it can be empty, and the lines before it. The current schema changes in between
/// for the reason that `server.rs` tells, and `sys_context` can't be replaced, because the names
/// of PL/SQL itself come first.
const READ_OUTPUT: &str = "\
declare
  own varchar2(128) := sys_context('userenv', 'current_schema');
begin
  execute immediate 'alter session set current_schema = SYS';
  begin
    execute immediate '
      declare
        lines varchar2(32767);
        line varchar2(32767);
        state integer;
      begin
        loop
          sys.dbms_output.get_line(line, state);
          exit when state <> 0;
          if nvl(lengthb(lines), 0) + nvl(lengthb(line), 0) >= 32767 then
            :rest := line;
            :more := ''Y'';
            exit;
          end if;
          lines := lines || line || chr(0);
        end loop;
        sys.dbms_output.enable(null);
        :lines := lines;
      end;' using out :1, out :2, out :3;
  exception
    when others then null;
  end;
  execute immediate 'alter session set current_schema = \"' || own || '\"';
  :4 := own;
end;";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    ReadWrite,
    /// The user's own session with a profile that only allows reading.
    ReadOnly,
    Agent,
}

pub struct OracleSession {
    server: Server,
    canceler: Arc<Canceler>,
    mode: Mode,
    /// The user has begun a transaction, so nothing is committed by itself.
    explicit: bool,
    /// Stays true when a call is dropped before it has ended.
    busy: bool,
    /// Whether a session can be made read-only here, once it is known.
    has_read_only: Option<bool>,
    rights_checked: Option<Clock>,
    /// Where the row is that the last statement has written.
    last_row: Option<String>,
}

impl OracleSession {
    pub async fn new(
        connected: Connected,
        purpose: Purpose,
        access: Access,
    ) -> Result<Self, Error> {
        let canceler = Arc::new(connected.wire.canceler());
        let mut server = Server::new(connected);
        if purpose == Purpose::Agent {
            // It could do nothing about a connection without encryption.
            server.notices.clear();
        }
        server.reads_only = purpose == Purpose::Agent || access == Access::ReadOnly;
        let mut session = Self {
            server,
            canceler,
            mode: match (purpose, access) {
                (Purpose::Agent, _) => Mode::Agent,
                (Purpose::User, Access::ReadOnly) => Mode::ReadOnly,
                (Purpose::User, Access::ReadWrite) => Mode::ReadWrite,
            },
            explicit: false,
            busy: false,
            has_read_only: None,
            rights_checked: None,
            last_row: None,
        };
        // Turns `dbms_output` on, and tells the current schema.
        session.read_output(None).await?;
        Ok(session)
    }

    async fn guarded(
        &mut self,
        text: &str,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        self.last_row = None;
        let Some(statement) = Statement::read(text)? else {
            return Ok(Summary::default());
        };
        match self.mode {
            Mode::ReadWrite => {}
            Mode::Agent => {
                rights::only_reads(&statement, "agents")?;
                if self
                    .rights_checked
                    .is_none_or(|at| at.elapsed() > RIGHTS_TIME)
                {
                    rights::check(&mut self.server).await.map_err(not_run)?;
                    self.rights_checked = Some(Clock::now());
                }
            }
            Mode::ReadOnly => self.check_read_only(&statement)?,
        }
        if self.mode != Mode::ReadWrite {
            rights::check_characters(&mut self.server, statement.text)
                .await
                .map_err(not_run)?;
        }
        let reads = self.mode != Mode::ReadWrite;
        if !reads || self.explicit {
            return self.statement(&statement, limits, output).await;
        }
        self.make_read_only().await?;
        let mut attempts = 1;
        self.server.has_answered = false;
        loop {
            let result = self.read(&statement, limits, output).await;
            // Once the caller has rows, they would come twice.
            let again = attempts < CHANGED_ATTEMPTS && !self.server.has_answered;
            let changed = matches!(&result, Err(error)
                if error.code.as_deref() == Some(CHANGED_JUST_NOW));
            if !changed || !again {
                return result;
            }
            attempts += 1;
            self.canceler.go_on();
            sleep(CHANGED_WAIT).await;
        }
    }

    /// Runs a statement that only reads in a transaction that can't write.
    async fn read(
        &mut self,
        statement: &Statement<'_>,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        // To explain means to write to a temporary table, but nothing of the statement runs.
        if statement.kind == Kind::Query {
            let command = "set transaction read only";
            if let Err(error) = self.server.command(Whose::Caller, command).await {
                self.canceler.end();
                self.leave_nothing_open().await;
                return Err(not_run(error));
            }
        }
        let result = if self.server.wire.is_cancel_wanted() {
            Err(cancelled())
        } else {
            self.statement(statement, limits, output).await
        };
        if self.explicit && result.is_ok() {
            return result;
        }
        self.canceler.end();
        if statement.kind == Kind::Query || statement.words(1) == ["explain"] {
            self.server.rollback().await;
        } else {
            self.leave_nothing_open().await;
        }
        result
    }

    /// The server can cancel a request after it has done all of it. Then `set transaction` fails
    /// and the transaction has begun all the same, and each later one would fail because of it.
    async fn leave_nothing_open(&mut self) {
        if self.server.in_transaction {
            self.server.rollback().await;
        }
    }

    /// The user's own transactions are fine, as long as they are read-only from the beginning.
    fn check_read_only(&self, statement: &Statement<'_>) -> Result<(), Error> {
        let words = statement.words(4);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        match (statement.kind, &words[..]) {
            (Kind::End, _)
            | (Kind::Begin, ["set", "transaction", "read", "only"])
            | (Kind::Other, ["alter", "session", ..]) => Ok(()),
            (Kind::Begin, _) => Err(Error::new(
                ErrorKind::ReadOnly,
                "this connection is read-only, so a transaction has to begin with `set \
                 transaction read only`",
            )),
            _ => rights::only_reads(statement, "read-only connections"),
        }
    }

    /// Also stops what a read-only transaction doesn't, such as transactions next to it. Before
    /// 23ai there is no such thing.
    async fn make_read_only(&mut self) -> Result<(), Error> {
        if self.has_read_only == Some(false) {
            return Ok(());
        }
        let command = "alter session set read_only = true";
        match self.server.command(Whose::Caller, command).await {
            Ok(()) => self.has_read_only = Some(true),
            Err(error)
                if self.has_read_only.is_none()
                    && matches!(error.code.as_deref(), Some("ORA-02248" | "ORA-02096")) =>
            {
                self.has_read_only = Some(false);
            }
            Err(error) => return Err(not_run(error)),
        }
        Ok(())
    }

    async fn statement(
        &mut self,
        statement: &Statement<'_>,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        // A read-only session refuses these as statements, but not as requests.
        if let Some(commit) = statement.ends_plainly() {
            self.canceler.end();
            let result = if commit {
                self.server.commit().await.map_err(unknown_outcome)
            } else {
                self.server.rollback().await;
                Ok(())
            };
            // A commit that fails can end the transaction too: the server undoes it when a
            // deferred constraint doesn't hold.
            self.explicit &= self.server.in_transaction;
            return result.map(|()| Summary::default());
        }
        let form = match statement.kind {
            Kind::Query => Form::Query,
            Kind::Block | Kind::Call => Form::Block,
            _ => Form::Other,
        };
        // Such as `commit write nowait`. Nobody could tell whether it was still in time.
        if statement.kind == Kind::End {
            self.canceler.end();
        }
        let ran = statement::run(&mut self.server, statement.text, form, limits, output).await;
        // From here on nothing can be cancelled. So what is cancelled was never committed.
        self.canceler.end();
        if self.server.wire.lost {
            return ran.map(|_| Summary::default()).map_err(unknown_outcome);
        }
        let ended = self.end_transaction(statement.kind, ran.is_ok()).await;
        if self.server.wire.lost {
            return ended.map(|()| Summary::default());
        }
        self.read_output(Some(output)).await?;
        ended?;
        let Ran {
            rows,
            mut truncated,
            with_errors,
            row_id,
        } = ran.map_err(|error| what_stays(error, statement.kind))?;
        self.last_row = row_id.filter(|_| statement.kind == Kind::Change);
        if with_errors {
            return Err(self.compile_error(statement).await?);
        }
        if statement.words(1) == ["explain"] && !statement.explains_into() {
            truncated = self.show_plan(limits, output).await?;
        }
        Ok(Summary {
            affected: (statement.kind == Kind::Change).then_some(rows),
            truncated,
        })
    }

    /// Saves what the statement has changed, unless it is part of a transaction of the user. This
    /// is a request of its own: if it went along with the statement, a request to cancel could
    /// arrive after the commit but before the answer.
    async fn end_transaction(&mut self, kind: Kind, succeeded: bool) -> Result<(), Error> {
        let begins = kind == Kind::Begin && succeeded;
        // What ends a transaction can't be told from the words. `create table` does, also when
        // it fails, `create private temporary table` doesn't, and a block can.
        self.explicit = begins || (self.explicit && self.server.in_transaction);
        if self.explicit || !self.server.in_transaction || self.mode != Mode::ReadWrite {
            return Ok(());
        }
        if !succeeded {
            self.server.rollback().await;
            return Ok(());
        }
        let result = self.server.commit().await;
        if result.is_err() && !self.server.wire.lost && self.server.in_transaction {
            self.server.rollback().await;
        }
        result.map_err(unknown_outcome)
    }

    /// Passes on what the statement has printed, and learns the current schema.
    async fn read_output(&mut self, output: Option<&mpsc::Sender<Output>>) -> Result<(), Error> {
        let mut empty = [Bind::Text(""); 4];
        loop {
            let values = match self.server.block(Whose::Caller, READ_OUTPUT, &empty).await {
                Ok(values) => values,
                Err(error) if error.kind == ErrorKind::Lost => return Err(error),
                // Not worth to fail for, because the statement has already run.
                Err(error) if output.is_some() => {
                    // The block may have ended before it went back.
                    self.server.forget_schema();
                    self.server.warn(format!(
                        "what the statement has printed can't be read: {}",
                        error.message
                    ));
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            empty = [Bind::Text(""); 4];
            let text = |index: usize| values.get(index).and_then(Cell::as_str).unwrap_or_default();
            let schema = text(3);
            if !schema.is_empty() {
                self.server.is_in(schema);
            }
            let Some(output) = output else {
                return Ok(());
            };
            let (rest, lines) = (text(0), text(2));
            let lines = lines
                .strip_suffix(BETWEEN_LINES)
                .map(|lines| lines.split(BETWEEN_LINES));
            let more = !text(1).is_empty();
            let rest_line = more.then_some(rest);
            for line in lines.into_iter().flatten().chain(rest_line) {
                // Nobody may be listening any more.
                let _ = output.send(Output::Notice(notice("OUTPUT", line))).await;
            }
            if !more {
                return Ok(());
            }
        }
    }

    /// The server creates something with a mistake in it all the same, and only says that there
    /// is one.
    async fn compile_error(&mut self, statement: &Statement<'_>) -> Result<Error, Error> {
        let unknown = Error::new(
            ErrorKind::Statement,
            "it was created, but has errors and can't run. `select * from user_errors` shows them",
        );
        let Some(unit) = statement.unit() else {
            return Ok(unknown);
        };
        let schema = unit
            .schema
            .clone()
            .unwrap_or_else(|| self.server.schema.clone());
        let rows = self
            .server
            .ask(
                "select line, position, text from sys.all_errors \
                 where owner = :1 and name = :2 and type = :3 and attribute = 'ERROR' \
                 order by sequence",
                &[
                    Bind::Text(&schema),
                    Bind::Text(&unit.name),
                    Bind::Text(&unit.kind),
                ],
            )
            .await?;
        let read = |row: Vec<Option<String>>| {
            let [line, column, text] = <[_; 3]>::try_from(row).ok()?;
            Some((line?.parse().ok()?, column?.parse().ok()?, text?))
        };
        let errors: Vec<(usize, usize, String)> = rows.into_iter().filter_map(read).collect();
        let Some((line, column, first)) = errors.first() else {
            return Ok(unknown);
        };
        let first = first.trim_end();
        let (code, message) = match first.split_once(": ") {
            Some((code, message)) if code.starts_with("PL") && !code.contains(' ') => {
                (Some(code), message)
            }
            _ => (None, first),
        };
        let mut error = Error::new(ErrorKind::Statement, message);
        error.code = code.map(str::to_owned);
        let mut detail = format!(
            "The {} {} was saved, but can't run.",
            unit.kind.to_lowercase(),
            unit.name
        );
        for (line, column, text) in &errors[1..] {
            detail.push_str(&format!(
                "\nLine {line}, column {column}: {}",
                text.trim_end()
            ));
        }
        error.detail = Some(detail);
        if statement.words(1) == ["create"] {
            // The server counts from the word `function` or the like.
            let source = &statement.text[unit.start..];
            error.position = line_start(source, *line).map(|start| {
                let before = char_position(statement.text, unit.start + start);
                before + column.saturating_sub(1)
            });
        }
        Ok(error)
    }

    async fn show_plan(
        &mut self,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<bool, Error> {
        let schema = self.server.schema.clone();
        let own = self
            .server
            .ask(
                "select 1 from sys.all_tables where owner = :1 and table_name = 'PLAN_TABLE'",
                &[Bind::Text(&schema)],
            )
            .await?;
        let table = if own.is_empty() {
            "SYS.PLAN_TABLE$".to_owned()
        } else {
            format!("\"{schema}\".PLAN_TABLE")
        };
        statement::show_lines(
            &mut self.server,
            "select plan_table_output from table(sys.dbms_xplan.display(:1))",
            &[Bind::Text(&table)],
            "PLAN",
            limits,
            output,
        )
        .await
    }

    /// Tells the caller what came in since the last statement, or has no other place.
    async fn send_notices(&mut self, output: &mpsc::Sender<Output>) {
        for notice in std::mem::take(&mut self.server.notices) {
            // Nobody may be listening any more.
            let _ = output.send(Output::Notice(notice)).await;
        }
    }
}

fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, "the statement was cancelled").code(CANCELLED)
}

/// The server undoes what a cancelled statement has changed, but not what code or a definition
/// had committed until then.
fn what_stays(error: Error, kind: Kind) -> Error {
    let commits = matches!(
        kind,
        Kind::Block | Kind::Call | Kind::Unit | Kind::Definition | Kind::Other
    );
    if error.kind != ErrorKind::Cancelled || !commits {
        return error;
    }
    error.hint("What the statement had committed until then stays, which can be all of it.")
}

fn unknown_outcome(error: Error) -> Error {
    match error.kind {
        ErrorKind::Lost => Error {
            message: format!(
                "{}. Whether the statement took effect is unknown",
                error.message
            ),
            ..error
        },
        _ => error,
    }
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
impl Session for OracleSession {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        self.busy = true;
        let canceler = Arc::clone(&self.canceler);
        canceler.begin();
        let work = async {
            self.send_notices(&output).await;
            let result = self.guarded(statement, limits, &output).await;
            self.server.forget_types();
            self.send_notices(&output).await;
            result
        };
        let result = in_time(work, limits.time, &canceler).await;
        let Some(result) = result else {
            // Still busy, so dropping the session asks once more.
            self.server.wire.lost = true;
            return Err(Error::new(
                ErrorKind::Lost,
                "the statement took too long and did not react to cancelling, so its connection \
                 was given up. Whether it took effect is unknown",
            ));
        };
        canceler.end();
        self.busy = false;
        result
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        Arc::clone(&self.canceler) as Arc<dyn Cancel>
    }

    fn transaction(&self) -> TransactionState {
        // The server rolls back what was open when the connection ends.
        if !self.server.wire.lost && (self.explicit || self.server.in_transaction) {
            TransactionState::Open
        } else {
            TransactionState::Idle
        }
    }

    fn is_lost(&self) -> bool {
        self.server.wire.lost
    }

    fn current_schema(&self) -> Option<String> {
        Some(self.server.schema.clone()).filter(|schema| !schema.is_empty())
    }

    fn last_row(&self) -> Option<String> {
        let row = self.last_row.as_ref()?;
        Some(format!("rowid = '{row}'"))
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        self.busy = true;
        let result = catalog::load(&mut self.server).await;
        self.busy = false;
        result
    }

    /// Once the facts were asked for, it is known whether the server can do that. A transaction that
    /// only reads isn't enough: a function can begin one of its own.
    fn refuses_writes(&self) -> bool {
        self.mode != Mode::ReadWrite && self.has_read_only == Some(true)
    }

    async fn facts(&mut self, question: &Question) -> Result<Facts, Error> {
        self.busy = true;
        let mut result = facts::load(&mut self.server, question).await;
        if result.is_ok() && self.mode != Mode::ReadWrite {
            result = self.make_read_only().await.and(result);
        }
        self.busy = false;
        result
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        self.busy = true;
        // `dbms_metadata` can't work otherwise. The next statement makes it read-only again.
        if self.has_read_only == Some(true) && !self.server.in_transaction {
            let command = "alter session set read_only = false";
            self.server.command(Whose::Driver, command).await?;
        }
        let was_open = self.server.in_transaction;
        let result = definition::load(&mut self.server, object).await;
        if !was_open && self.server.in_transaction {
            self.server.rollback().await;
        }
        self.busy = false;
        result
    }

    async fn for_files(&mut self) -> Result<(), Error> {
        self.busy = true;
        let result = self.server.command(Whose::Caller, load::FOR_FILES).await;
        self.busy = false;
        result
    }

    async fn load(&mut self, target: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError> {
        self.busy = true;
        self.canceler.begin();
        let result = load::load(&mut self.server, target, rows).await;
        self.canceler.end();
        self.busy = false;
        result
    }

    async fn structure(&mut self, target: &LoadTarget, lock: bool) -> Result<String, Error> {
        self.busy = true;
        self.canceler.begin();
        let result = load::structure(&mut self.server, target, lock).await;
        self.canceler.end();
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
        self.canceler.begin();
        let result = load::convert(&mut self.server, target, rows).await;
        self.canceler.end();
        self.busy = false;
        result
    }

    async fn close(mut self: Box<Self>) {
        let _ = timeout(CLOSE_TIMEOUT, self.server.close()).await;
    }
}

impl Drop for OracleSession {
    /// The server notices the end of the connection only between two steps of its work, and not
    /// while it waits for a lock.
    fn drop(&mut self) {
        if !self.busy {
            return;
        }
        if let Ok(runtime) = Handle::try_current() {
            let canceler = Arc::clone(&self.canceler);
            runtime.spawn(async move {
                let _ = canceler.cancel().await;
                sleep(CANCEL_AGAIN).await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::BytesMut;
    use tokio::io::AsyncWriteExt;

    use super::*;
    use crate::buffer::Writer;
    use crate::wire::{DATA, Framing, Wire, read_packet, write_packets};

    const FRAMING: Framing = Framing {
        wide: true,
        largest: 8192,
    };
    const IN_TRANSACTION: u64 = 2;

    #[tokio::test(start_paused = true)]
    async fn the_driver_gives_up_on_a_statement_that_ignores_requests_to_cancel() {
        let (near, _far) = tokio::io::duplex(64 * 1024);
        let wire = Wire::new(Box::new(near), BytesMut::new(), FRAMING);
        let canceler = wire.canceler();
        canceler.begin();
        let limit = Duration::from_secs(10);
        let started = tokio::time::Instant::now();
        let given_up = in_time(std::future::pending(), Some(limit), &canceler).await;
        assert_eq!(given_up, None);
        assert!(wire.is_cancel_wanted());
        let waited = started.elapsed();
        assert!(waited >= limit + CANCEL_PATIENCE && waited < limit + CANCEL_PATIENCE * 2);
    }

    /// The last message of an answer.
    fn answer(status: u64, error: u32) -> Vec<u8> {
        let mut body = Writer::default();
        body.u8(4).number(status).zeros(27).number(error.into());
        body.number(0);
        if error > 0 {
            body.bytes(format!("ORA-{error:05}: as the test wants it").as_bytes());
        }
        body.bytes
    }

    /// With a server that gives these answers, whatever it is asked.
    async fn run_against(mode: Mode, sql: &str, answers: Vec<Vec<u8>>) -> OracleSession {
        let (near, mut far) = tokio::io::duplex(64 * 1024);
        let server = async move {
            let mut input = BytesMut::new();
            let count = answers.len();
            for answer in answers {
                let request = read_packet(&mut far, &mut input, FRAMING);
                let request = timeout(Duration::from_secs(1), request).await;
                request.expect("fewer requests than answers").unwrap();
                let mut packets = Vec::new();
                write_packets(&mut packets, FRAMING, DATA, 0, &answer);
                far.write_all(&packets).await.unwrap();
            }
            // Keeps the connection, and sees whether there is a request too many.
            let more = read_packet(&mut far, &mut input, FRAMING);
            assert!(
                timeout(Duration::from_secs(1), more).await.is_err(),
                "more than {count} requests"
            );
        };
        let connected = Connected {
            wire: Wire::new(Box::new(near), BytesMut::new(), FRAMING),
            notices: Vec::new(),
            version: [19, 0, 0, 0, 0],
            database_zone: 0,
        };
        let mut session = OracleSession {
            canceler: Arc::new(connected.wire.canceler()),
            server: Server::new(connected),
            mode,
            explicit: false,
            busy: false,
            has_read_only: Some(false),
            rights_checked: Some(Clock::now()),
            last_row: None,
        };
        session.canceler.begin();
        session.canceler.cancel().await.unwrap();
        let statement = Statement::read(sql).unwrap().unwrap();
        let (output, _rows) = mpsc::channel(4);
        let run = async {
            let result = session.read(&statement, Limits::default(), &output).await;
            assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled, "{sql}");
        };
        tokio::join!(run, server);
        session
    }

    #[tokio::test(start_paused = true)]
    async fn a_transaction_that_begins_although_it_was_cancelled_is_rolled_back() {
        let begun = || vec![answer(IN_TRANSACTION, 1013), answer(0, 0)];
        let session = run_against(Mode::Agent, "select 1 from dual", begun()).await;
        assert_eq!(session.transaction(), TransactionState::Idle);
        // In time, so that there is nothing to roll back.
        let not_begun = vec![answer(0, 1013)];
        let session = run_against(Mode::Agent, "select 1 from dual", not_begun).await;
        assert_eq!(session.transaction(), TransactionState::Idle);
    }
}
