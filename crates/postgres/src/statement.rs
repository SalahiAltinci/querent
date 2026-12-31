//! Runs one statement of the caller and streams its result.
//!
//! First the server parses the text without running it. It refuses a text with several
//! statements there, whatever it looks like, and tells the columns. Then the text is parsed
//! again and runs, in one go with nothing in between. A text that is sent as a simple query
//! could hold more than one statement, so that never happens here.

use std::{future::pending, time::Duration};

use fallible_iterator::FallibleIterator;
use postgres_protocol::message::{
    backend::{DataRowBody, Message},
    frontend,
};
use querent_core::{
    Cancel, Cell, Column, Error, ErrorKind, Limits, Notice, Output, Row, Summary, TransactionState,
};
use tokio::{sync::mpsc, time::sleep};

use crate::{
    connect::Canceler,
    error::{CANCELLED, Report, not_run},
    names::{self, Field},
    wire::{Wire, decode, notice, unreadable, unsendable},
    words::first_word,
};

/// Rows and bytes of one batch.
const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 256 * 1024;
/// How long the first rows wait for more, when the server is slow.
const BATCH_TIME: Duration = Duration::from_millis(30);
/// Rows to ask for at a time in `Ending::Suspend`.
const PORTION: usize = 5_000;

/// How to end a statement that only reads, once there are enough rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// Cancel it. The rest of the transaction would fail with it, so this is only for
    /// statements outside of the user's transactions.
    Cancel,
    /// Ask for the rows in portions, and at some point for no more. The server then ends the
    /// statement without an error, but can't use parallel workers for it.
    Suspend,
}

impl Ending {
    pub fn outside(transaction: TransactionState) -> Self {
        match transaction {
            TransactionState::Idle => Self::Cancel,
            TransactionState::Open | TransactionState::Failed => Self::Suspend,
        }
    }
}

pub async fn run(
    wire: &mut Wire,
    canceler: &Canceler,
    text: &str,
    limits: Limits,
    ending: Ending,
    output: &mpsc::Sender<Output>,
) -> Result<Summary, Error> {
    let fields = describe(wire, text).await.map_err(not_run)?;
    let columns = match &fields {
        Some(fields) => Some(names::columns(wire, fields).await.map_err(not_run)?),
        None => None,
    };
    let running = Running {
        wire,
        canceler,
        text,
        limits,
        // A write must finish, so nothing ends it early.
        ending: (!limits.may_write).then_some(ending),
        output,
        batch: Vec::new(),
        batch_bytes: 0,
        sent: 0,
        enough: false,
        truncated: false,
        stopped: false,
        synced: false,
    };
    running
        .run(fields, columns)
        .await
        .map_err(|error| match error.kind {
            ErrorKind::Lost => Error {
                message: format!(
                    "{}. Whether the statement took effect is unknown",
                    error.message
                ),
                ..error
            },
            _ => error,
        })
}

/// Lets the server parse the text. Returns the columns, if there will be a result.
async fn describe(wire: &mut Wire, text: &str) -> Result<Option<Vec<Field>>, Error> {
    let written = frontend::parse("", text, [], &mut wire.output)
        .and_then(|()| frontend::describe(b'S', "", &mut wire.output));
    if let Err(error) = written {
        wire.output.clear();
        return Err(unsendable(&error));
    }
    frontend::sync(&mut wire.output);
    wire.send().await?;
    let mut fields = None;
    let mut failure = None;
    loop {
        match wire.receive().await? {
            Message::RowDescription(_) if fields.is_some() => return Err(wire.broken(TWICE)),
            Message::RowDescription(body) => {
                fields = Some(names::fields(&body).inspect_err(|_| wire.lost = true)?);
            }
            Message::ParameterDescription(body) => {
                if body.parameters().count().unwrap_or(0) > 0 {
                    failure = Some(Error::new(
                        ErrorKind::Statement,
                        "the statement has parameters such as $1, for which there are no values. \
                         Nothing was run",
                    ));
                }
            }
            Message::ErrorResponse(body) => {
                let error = Report::read(body.fields()).into_error();
                failure = Some(name_parameter(text, error));
            }
            Message::ReadyForQuery(_) => break,
            _ => {}
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(fields),
    }
}

/// Programs write `:id` or `?` for a value that they send along. PostgreSQL knows neither and only
/// complains about a character.
fn name_parameter(text: &str, error: Error) -> Error {
    let Some(position) = error
        .position
        .filter(|_| error.code.as_deref() == Some("42601"))
    else {
        return error;
    };
    let at = text
        .char_indices()
        .nth(position)
        .map_or(text.len(), |(at, _)| at);
    let (before, behind) = text.split_at(at);
    let is_part = |char: char| char.is_alphanumeric() || char == '_';
    let name = behind.strip_prefix(':').map(|rest| {
        let end = rest.find(|char| !is_part(char)).unwrap_or(rest.len());
        &behind[..=end]
    });
    let name = match name {
        Some(name) if name.len() > 1 => name,
        // An operator, so the server misses what would come behind it.
        _ if behind.starts_with('?') || before.trim_end().ends_with('?') => "?",
        _ => return error,
    };
    Error {
        message: format!(
            "the statement has a parameter `{name}`, for which there is no value. Write the value \
             in its place. Nothing was run"
        ),
        ..error
    }
}

struct Running<'a> {
    wire: &'a mut Wire,
    canceler: &'a Canceler,
    text: &'a str,
    limits: Limits,
    /// `None` when the statement has to finish.
    ending: Option<Ending>,
    output: &'a mpsc::Sender<Output>,
    batch: Vec<Row>,
    batch_bytes: usize,
    sent: usize,
    /// No more rows are wanted.
    enough: bool,
    truncated: bool,
    /// The driver itself has cancelled the statement.
    stopped: bool,
    /// The server knows that nothing follows. It answers each `sync`, so there must be one only.
    synced: bool,
}

const TWICE: &str = "the server described the columns of one result twice";

/// `copy` wants to exchange data in a way that `run` has no place for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Copy {
    In,
    Out,
}

impl Running<'_> {
    async fn run(
        mut self,
        fields: Option<Vec<Field>>,
        columns: Option<Vec<Column>>,
    ) -> Result<Summary, Error> {
        self.wire.write_statement(self.text, &[])?;
        frontend::describe(b'P', "", &mut self.wire.output).map_err(|error| unsendable(&error))?;
        self.execute()?;
        self.wire.send().await?;

        let mut tag = None;
        let mut failure: Option<Error> = None;
        let mut copy = None;
        // After a failed `copy`, answers come until this one, see `refuse_copy_in`.
        let mut wait_for_close = false;
        let mut is_described = false;
        loop {
            match self.next().await? {
                // The rows before it would stand under columns that aren't theirs.
                Message::RowDescription(_) if is_described => return Err(self.wire.broken(TWICE)),
                Message::RowDescription(body) => {
                    is_described = true;
                    let now = names::fields(&body).inspect_err(|_| self.wire.lost = true)?;
                    let columns = match &columns {
                        Some(columns) if fields.as_ref() == Some(&now) => columns.clone(),
                        _ => names::columns_without_asking(&now),
                    };
                    // If nobody listens any more, the loop notices it with the first row.
                    let _ = self.output.send(Output::Columns(columns)).await;
                }
                Message::DataRow(row) => self.add(&row).await?,
                Message::PortalSuspended => {
                    self.send_batch().await;
                    if self.enough {
                        self.sync().await?;
                    } else {
                        self.execute()?;
                        self.wire.send().await?;
                    }
                }
                Message::CommandComplete(body) => {
                    tag = Some(body.tag().unwrap_or_default().to_owned());
                    self.sync().await?;
                }
                Message::EmptyQueryResponse => self.sync().await?,
                Message::ErrorResponse(body) => {
                    failure.get_or_insert(Report::read(body.fields()).into_error());
                    self.sync().await?;
                }
                Message::NoticeResponse(body) => {
                    self.notice(Report::read(body.fields()).into_notice()).await;
                }
                Message::CopyInResponse(_) => {
                    copy = Some(Copy::In);
                    wait_for_close = true;
                    self.refuse_copy_in().await?;
                }
                Message::CopyOutResponse(_) => {
                    copy = Some(Copy::Out);
                    // It may already be over, or fail to stop. Then the data is dropped.
                    let _ = self.canceler.cancel().await;
                }
                Message::CloseComplete => wait_for_close = false,
                Message::ReadyForQuery(_) if !wait_for_close => break,
                _ => {}
            }
        }
        self.send_batch().await;

        if let Some(copy) = copy {
            self.check_copy(copy, failure.as_ref())?;
        }
        match failure {
            Some(error) if self.stopped && error.code.as_deref() == Some(CANCELLED) => {}
            Some(error) => return Err(error),
            None => {}
        }
        let tag = tag.unwrap_or_default();
        self.check_commit(&tag)?;
        if tag.starts_with("COPY ") {
            // The same for both directions, so it doesn't tell whether rows were changed.
            self.notice(notice("INFO", tag.clone())).await;
        }
        Ok(Summary {
            affected: affected(&tag, columns.is_some()),
            truncated: self.truncated,
        })
    }

    /// Asks for the rows, all at once or the next portion.
    fn execute(&mut self) -> Result<(), Error> {
        let suspend = self.ending == Some(Ending::Suspend);
        let rows = if suspend {
            // One more than wanted shows whether there are more.
            let left = self.limits.rows.saturating_add(1).saturating_sub(self.sent);
            i32::try_from(left.clamp(1, PORTION)).unwrap_or(i32::MAX)
        } else {
            0
        };
        frontend::execute("", rows, &mut self.wire.output).map_err(|error| unsendable(&error))?;
        if suspend {
            frontend::flush(&mut self.wire.output);
        } else {
            frontend::sync(&mut self.wire.output);
            self.synced = true;
        }
        Ok(())
    }

    /// Ends the statement, unless that was sent together with it.
    async fn sync(&mut self) -> Result<(), Error> {
        if self.synced {
            return Ok(());
        }
        self.synced = true;
        frontend::sync(&mut self.wire.output);
        self.wire.send().await
    }

    /// The next message. While it waits, it sends the rows that are already there.
    async fn next(&mut self) -> Result<Message, Error> {
        loop {
            if let Some(message) = self.wire.received()? {
                return Ok(message);
            }
            let can_cancel = self.ending == Some(Ending::Cancel) && !self.enough;
            let output = self.output;
            let nobody_listens = async move {
                if can_cancel {
                    output.closed().await;
                } else {
                    pending::<()>().await;
                }
            };
            tokio::select! {
                message = self.wire.receive() => return message,
                () = sleep(BATCH_TIME), if !self.batch.is_empty() => {}
                () = nobody_listens => {
                    self.truncated = true;
                    self.stop().await;
                    continue;
                }
            }
            self.send_batch().await;
        }
    }

    async fn add(&mut self, row: &DataRowBody) -> Result<(), Error> {
        if self.enough {
            return Ok(());
        }
        if self.sent + self.batch.len() >= self.limits.rows {
            self.truncated = true;
            self.send_batch().await;
            self.stop().await;
            return Ok(());
        }
        let cells = row
            .ranges()
            .map(|range| {
                Ok(range.map_or(Cell::Null, |range| {
                    let text = decode(&row.buffer()[range], &mut self.wire.garbled);
                    Cell::text(&text, self.limits.cell)
                }))
            })
            .collect::<Row>()
            .map_err(|error| {
                self.wire.lost = true;
                unreadable(&error)
            })?;
        self.batch_bytes += cells
            .iter()
            .map(|cell| cell.as_str().map_or(0, str::len))
            .sum::<usize>();
        self.batch.push(cells);
        if self.batch.len() >= BATCH_ROWS || self.batch_bytes >= BATCH_BYTES {
            self.send_batch().await;
        }
        Ok(())
    }

    async fn send_batch(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.batch);
        self.batch_bytes = 0;
        let rows = batch.len();
        if self.output.send(Output::Rows(batch)).await.is_ok() {
            self.sent += rows;
        } else {
            self.truncated = true;
            self.stop().await;
        }
    }

    /// There are enough rows.
    async fn stop(&mut self) {
        if self.enough {
            return;
        }
        self.enough = true;
        if self.ending == Some(Ending::Cancel) {
            self.stopped = true;
            // If it fails, the statement just takes longer.
            let _ = self.canceler.cancel().await;
        }
    }

    async fn notice(&self, notice: Notice) {
        // Nobody may be listening any more.
        let _ = self.output.send(Output::Notice(notice)).await;
    }

    /// Ends `copy ... from stdin`. During the copy the server skips the `sync` that was sent
    /// with the statement, but only if it had begun to read. So it is unclear how often it will
    /// say that it is ready. The answer to `close` marks the place from which on it is clear.
    async fn refuse_copy_in(&mut self) -> Result<(), Error> {
        self.synced = true;
        let buffer = &mut self.wire.output;
        frontend::copy_fail("there is no data", buffer).map_err(|error| unsendable(&error))?;
        frontend::sync(buffer);
        frontend::close(b'S', "", buffer).map_err(|error| unsendable(&error))?;
        frontend::sync(buffer);
        self.wire.send().await
    }

    fn check_copy(&self, copy: Copy, failure: Option<&Error>) -> Result<(), Error> {
        let cancelled = failure.is_some_and(|error| error.code.as_deref() == Some(CANCELLED));
        let unsupported = |message: &str| Err(Error::new(ErrorKind::Unsupported, message));
        match copy {
            Copy::In if cancelled => unsupported(
                "`copy ... from stdin` needs a stream of data, which Querent doesn't have. \
                 Nothing was copied. `insert` works, or `\\copy` in psql",
            ),
            Copy::Out if cancelled => unsupported(
                "`copy ... to stdout` sends a stream of data, which Querent can't show. It was \
                 cancelled. Use `select` instead",
            ),
            // Too fast to cancel. With a query that writes, that matters.
            Copy::Out if failure.is_none() => unsupported(
                "`copy ... to stdout` sends a stream of data, which Querent can't show. The \
                 statement has run to its end all the same. Use `select` instead",
            ),
            _ => Ok(()),
        }
    }

    /// `commit` in a failed transaction rolls back and reports no error, only another tag. Taken
    /// for a success, the user would believe that the changes are saved.
    fn check_commit(&self, tag: &str) -> Result<(), Error> {
        if tag != "ROLLBACK" || matches!(first_word(self.text).as_str(), "rollback" | "abort") {
            return Ok(());
        }
        Err(Error::new(
            ErrorKind::Statement,
            "nothing was saved: a statement in this transaction had failed, so the database has \
             rolled it back",
        ))
    }
}

/// Reads the number of changed rows from what the server says about a finished statement, such
/// as `INSERT 0 5`.
fn affected(tag: &str, has_result: bool) -> Option<u64> {
    let mut words = tag.split(' ');
    let counts = match words.next()? {
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" => true,
        // Without a result, the rows went into a new table.
        "SELECT" => !has_result,
        _ => false,
    };
    words
        .next_back()
        .filter(|_| counts)
        .and_then(|count| count.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changed_rows_count_as_affected() {
        assert_eq!(affected("INSERT 0 5", false), Some(5));
        assert_eq!(affected("UPDATE 0", true), Some(0));
        assert_eq!(affected("MERGE 3", false), Some(3));
        assert_eq!(affected("SELECT 7", true), None);
        assert_eq!(affected("SELECT 7", false), Some(7));
        assert_eq!(affected("COPY 7", false), None);
        assert_eq!(affected("CREATE TABLE", false), None);
        assert_eq!(affected("", false), None);
    }
}
