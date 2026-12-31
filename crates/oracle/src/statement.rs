//! Runs one statement of the caller and streams its result.
//!
//! The server takes only one statement at a time, whatever the text looks like. It hands out the
//! rows of a query in portions, so to stop early the driver just asks for no more. The portions
//! are small at first, so that the first rows show up soon.

use std::{future::pending, pin::pin, time::Duration};

use querent_core::{
    Cancel, Cell, Column as Shown, Error, ErrorKind, Limits, Output, Row, ValueKind,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, sleep_until},
};

use crate::{
    call::{self, Answer, Done, Execute, Form, Message},
    column::{Column, Travel},
    error::{self, NO_MORE_ROWS, notice},
    server::{MOST_IN_MEMORY, Server, Whose, prepare, repeat, weight},
    value::Value,
};

/// Rows and bytes of one batch.
const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 256 * 1024;
/// How long the first rows wait for more, when the server is slow.
const BATCH_TIME: Duration = Duration::from_millis(30);

/// Rows to ask for at first, and at most.
const FIRST_ROWS: u32 = 100;
const MOST_ROWS: u32 = 5_000;
/// With values that need more questions, for which their rows have to wait.
const MOST_SLOW_ROWS: u32 = 100;
/// How much one portion should bring, going by the one before.
const PORTION_BYTES: usize = 8 * 1024 * 1024;
/// How long to look for one more row than wanted, only to tell whether there is one.
const PROBE_TIME: Duration = Duration::from_millis(500);
/// A portion that took longer than this is large enough.
const PORTION_TIME: Duration = Duration::from_millis(100);
/// Longer values are only useful for files, which nobody writes this way.
const LONGEST: usize = 64 * 1024 * 1024;

/// What is left to say about a statement that has run.
pub struct Ran {
    pub rows: u64,
    pub truncated: bool,
    /// Something was created, but it can't run.
    pub with_errors: bool,
    /// Where the row is that was written last.
    pub row_id: Option<String>,
}

pub async fn run(
    server: &mut Server,
    text: &str,
    form: Form,
    limits: Limits,
    output: &mpsc::Sender<Output>,
) -> Result<Ran, Error> {
    let mut running = Running {
        server,
        limits,
        longest: limits.cell.min(LONGEST),
        output,
        batch: Vec::new(),
        batch_bytes: 0,
        waiting: Vec::new(),
        waiting_bytes: 0,
        arrived: (0, 0),
        probe_until: None,
        last: Vec::new(),
        sent: 0,
        enough: false,
        truncated: false,
        stopped: false,
        cursor: 0,
    };
    let result = running.run(text, form).await;
    let cursor = running.cursor;
    if !server.wire.lost {
        // An error here only means that the server keeps something for longer.
        let _ = server.free_lobs().await;
    }
    server.close_later(cursor);
    result
}

const TWICE: &str = "the server described the columns of one result twice";

struct Running<'a> {
    server: &'a mut Server,
    limits: Limits,
    longest: usize,
    output: &'a mpsc::Sender<Output>,
    batch: Vec<Row>,
    batch_bytes: usize,
    /// Rows with values that need more questions, and all after them.
    waiting: Vec<Vec<Value>>,
    waiting_bytes: usize,
    /// Rows and bytes of this portion.
    arrived: (usize, usize),
    /// All rows that were wanted are there, and this one more isn't worth a long wait.
    probe_until: Option<Instant>,
    /// The last row, because the next one leaves out what is the same.
    last: Vec<Value>,
    sent: usize,
    /// No more rows are wanted.
    enough: bool,
    truncated: bool,
    /// The driver itself has cancelled the statement.
    stopped: bool,
    cursor: u16,
}

impl Running<'_> {
    async fn run(&mut self, text: &str, form: Form) -> Result<Ran, Error> {
        let fields = self.server.wire.fields;
        let query = form == Form::Query;
        let longest = u32::try_from(self.longest).unwrap_or(u32::MAX);
        let mut portion = self.wanted(FIRST_ROWS);
        let execute = Execute {
            text,
            form,
            rows: portion,
            only_describe: false,
            binds: &[],
        };
        let mut request = call::execute(fields, &execute);
        let mut answer = Answer {
            longest: self.longest,
            ..Answer::default()
        };
        let mut told = false;
        loop {
            let started = Instant::now();
            self.server.send(Whose::Caller, &request).await?;
            let done = self.answer(&mut answer).await?;
            if done.cursor != 0 {
                self.cursor = done.cursor;
            }
            let more = match &done.error {
                Some(error) if query && error.number == NO_MORE_ROWS => false,
                Some(error) if self.stopped && error::is_cancelled(error) => false,
                Some(error) => {
                    let error = error::of_statement(error, text);
                    return Err(self.server.judge(error).await);
                }
                None => query,
            };
            self.complete(&answer.columns).await?;
            self.send_batch().await;
            // A statement that may write has to run to its end.
            if !more || (self.enough && !self.limits.may_write) {
                return Ok(Ran {
                    rows: done.rows,
                    truncated: self.truncated,
                    with_errors: done.with_errors,
                    row_id: done.row_id,
                });
            }
            if self.server.wire.is_cancel_wanted() && !self.stopped {
                return Err(
                    Error::new(ErrorKind::Cancelled, "the statement was cancelled")
                        .code(error::CANCELLED),
                );
            }
            let slow = answer.columns.iter().any(is_slow);
            let most = if slow { MOST_SLOW_ROWS } else { MOST_ROWS };
            if started.elapsed() < PORTION_TIME {
                portion = portion.saturating_mul(4);
            }
            let (rows, bytes) = std::mem::take(&mut self.arrived);
            if let Some(fitting) = (rows * PORTION_BYTES).checked_div(bytes) {
                portion = portion.min(u32::try_from(fitting).unwrap_or(u32::MAX));
            }
            portion = self.wanted(portion.min(most));
            if !self.limits.may_write && self.sent >= self.limits.rows {
                self.probe_until = Some(Instant::now() + PROBE_TIME);
            }
            request = if prepare(&mut answer.columns) && !told {
                told = true;
                if answer.columns.iter().any(is_large) {
                    // Nobody knows yet how long the values are.
                    let fitting = (PORTION_BYTES / self.longest.max(1)).max(1);
                    portion = portion.min(u32::try_from(fitting).unwrap_or(u32::MAX));
                }
                call::define(fields, self.cursor, &answer.columns, portion, longest)
            } else {
                call::fetch(fields, self.cursor, portion)
            };
        }
    }

    /// The server sends a portion only when all of it is there. So the last row that is wanted
    /// must not wait for one more, which comes separately and shows whether there are more.
    fn wanted(&self, portion: u32) -> u32 {
        if self.limits.may_write {
            return portion;
        }
        let left = self.limits.rows.saturating_sub(self.sent);
        u32::try_from(left).unwrap_or(u32::MAX).clamp(1, portion)
    }

    /// Reads one answer to its end. While it waits, it sends the rows that are already there.
    async fn answer(&mut self, answer: &mut Answer) -> Result<Done, Error> {
        loop {
            let message = self.next(answer).await?;
            match message {
                Message::Columns(columns) => {
                    // The rows before it would stand under columns that aren't theirs.
                    if !answer.columns.is_empty() {
                        return Err(self.server.wire.broken(TWICE));
                    }
                    let shown = columns.iter().map(show).collect();
                    self.server.has_answered = true;
                    // If nobody listens any more, `next` notices it.
                    let _ = self.output.send(Output::Columns(shown)).await;
                    answer.columns = columns;
                    prepare(&mut answer.columns);
                }
                Message::Row(row) if !answer.columns.is_empty() => self.add(row).await?,
                Message::Warning(text) => {
                    let _ = self
                        .output
                        .send(Output::Notice(notice("WARNING", text)))
                        .await;
                }
                Message::Schema(name) => self.server.schema = name,
                Message::Done(done) => {
                    self.server.end(&done).await?;
                    return Ok(done);
                }
                _ => {}
            }
        }
    }

    /// The next message. The wait for it must not be given up halfway, because then part of
    /// what the server says would be missing. So everything else happens while it goes on.
    async fn next(&mut self, answer: &mut Answer) -> Result<Message, Error> {
        let can_stop = !self.limits.may_write && !self.enough;
        let canceler = self.server.wire.canceler();
        let output = self.output;
        let probe_until = self.probe_until;
        let mut left = can_stop;
        let mut batch = std::mem::take(&mut self.batch);
        let mut message = pin!(answer.next(&mut self.server.wire));
        let result = loop {
            let no_more_wanted = async {
                if left {
                    let too_late = async {
                        match probe_until {
                            Some(time) => sleep_until(time).await,
                            None => pending().await,
                        }
                    };
                    tokio::select! { () = output.closed() => {}, () = too_late => {} }
                } else {
                    pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                result = &mut message => break result,
                () = no_more_wanted => {
                    left = false;
                    self.enough = true;
                    self.truncated = true;
                    self.stopped = true;
                    // If it fails, the statement just takes longer.
                    let _ = canceler.cancel().await;
                }
                () = sleep(BATCH_TIME), if !batch.is_empty() => {
                    let rows = std::mem::take(&mut batch);
                    self.batch_bytes = 0;
                    self.sent += rows.len();
                    let _ = output.send(Output::Rows(rows)).await;
                }
            }
        };
        self.batch = batch;
        result
    }

    async fn add(&mut self, row: Vec<Value>) -> Result<(), Error> {
        let row = repeat(row, Some(&self.last));
        let bytes = weight(&row);
        self.arrived.0 += 1;
        self.arrived.1 += bytes;
        if self.enough {
            row.iter().for_each(|value| self.server.drop_value(value));
            return Ok(());
        }
        if self.sent + self.batch.len() + self.waiting.len() >= self.limits.rows {
            row.iter().for_each(|value| self.server.drop_value(value));
            self.truncated = true;
            self.enough = true;
            return Ok(());
        }
        self.last.clone_from(&row);
        let is_ready = |value: &Value| match value {
            Value::Cell(_) => true,
            Value::Large(large) => large.missing(self.longest) == 0,
            _ => false,
        };
        if !self.waiting.is_empty() || !row.iter().all(is_ready) {
            self.waiting_bytes += bytes;
            if self.waiting_bytes > MOST_IN_MEMORY {
                return Err(self
                    .server
                    .wire
                    .broken("an answer of the server is too long"));
            }
            self.waiting.push(row);
            return Ok(());
        }
        let mut cells = Row::with_capacity(row.len());
        for value in row {
            self.server.drop_value(&value);
            cells.push(match value {
                Value::Cell(cell) => cell,
                Value::Large(large) => large.into_cell(self.longest),
                _ => Cell::Null,
            });
        }
        self.push(cells).await;
        Ok(())
    }

    async fn push(&mut self, cells: Row) {
        let size = |cell: &Cell| cell.as_str().map_or(0, str::len);
        self.batch_bytes += cells.iter().map(size).sum::<usize>();
        self.batch.push(cells);
        if self.batch.len() >= BATCH_ROWS || self.batch_bytes >= BATCH_BYTES {
            self.send_batch().await;
        }
    }

    /// Asks for the missing parts of values, which has to wait for the end of an answer.
    async fn complete(&mut self, columns: &[Column]) -> Result<(), Error> {
        self.waiting_bytes = 0;
        for row in std::mem::take(&mut self.waiting) {
            if self.enough {
                row.iter().for_each(|value| self.server.drop_value(value));
                continue;
            }
            let rows = self
                .server
                .complete(vec![row], columns, self.longest)
                .await?;
            for cells in rows {
                self.push(cells).await;
            }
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
            self.enough = true;
        }
    }
}

fn is_slow(column: &Column) -> bool {
    matches!(
        column.described,
        Travel::OBJECT | Travel::CURSOR | Travel::TIMESTAMP_TZ | Travel::TIMESTAMP_LTZ
    )
}

/// Such a value comes with the row as far as it is wanted.
fn is_large(column: &Column) -> bool {
    matches!(
        column.described,
        Travel::CLOB
            | Travel::BLOB
            | Travel::BFILE
            | Travel::JSON
            | Travel::VECTOR
            | Travel::LONG
            | Travel::LONG_RAW
    )
}

/// The name of a type as in `create table`.
fn type_name(column: &Column) -> String {
    let national = column.form == 2;
    let bytes_or_characters = |name: &str| match column.characters {
        0 => name.to_owned(),
        length => format!("{name}({length})"),
    };
    let fraction = |rest: &str| match column.scale {
        6 => format!("TIMESTAMP{rest}"),
        digits => format!("TIMESTAMP({digits}){rest}"),
    };
    match column.described {
        Travel::VARCHAR if national => bytes_or_characters("NVARCHAR2"),
        Travel::VARCHAR => bytes_or_characters("VARCHAR2"),
        Travel::CHAR if national => bytes_or_characters("NCHAR"),
        Travel::CHAR => bytes_or_characters("CHAR"),
        Travel::NUMBER => match (column.precision, column.scale) {
            (0, _) => "NUMBER".to_owned(),
            // Counted in bits.
            (precision, -127) => format!("FLOAT({precision})"),
            (precision, 0) => format!("NUMBER({precision})"),
            (precision, scale) => format!("NUMBER({precision},{scale})"),
        },
        Travel::INTEGER => "BINARY_INTEGER".to_owned(),
        Travel::LONG => "LONG".to_owned(),
        Travel::ROW_ID => "ROWID".to_owned(),
        Travel::DATE => "DATE".to_owned(),
        Travel::RAW => format!("RAW({})", column.buffer),
        Travel::LONG_RAW => "LONG RAW".to_owned(),
        Travel::FLOAT => "BINARY_FLOAT".to_owned(),
        Travel::DOUBLE => "BINARY_DOUBLE".to_owned(),
        Travel::CURSOR => "CURSOR".to_owned(),
        Travel::OBJECT => match column.type_schema.as_str() {
            "SYS" | "PUBLIC" | "" => column.type_name.clone(),
            schema => format!("{schema}.{}", column.type_name),
        },
        Travel::REF => format!("REF {}.{}", column.type_schema, column.type_name),
        Travel::CLOB if national => "NCLOB".to_owned(),
        Travel::CLOB => "CLOB".to_owned(),
        Travel::BLOB => "BLOB".to_owned(),
        Travel::BFILE => "BFILE".to_owned(),
        Travel::JSON => "JSON".to_owned(),
        Travel::VECTOR => "VECTOR".to_owned(),
        Travel::TIMESTAMP => fraction(""),
        Travel::TIMESTAMP_TZ => fraction(" WITH TIME ZONE"),
        Travel::TIMESTAMP_LTZ => fraction(" WITH LOCAL TIME ZONE"),
        Travel::INTERVAL_YM => "INTERVAL YEAR TO MONTH".to_owned(),
        Travel::INTERVAL_DS => "INTERVAL DAY TO SECOND".to_owned(),
        Travel::LOGICAL_ROW_ID => "UROWID".to_owned(),
        Travel::BOOLEAN => "BOOLEAN".to_owned(),
        Travel(number) => format!("type {number}"),
    }
}

/// What the caller learns about a column. The server doesn't tell from which table it comes.
fn show(column: &Column) -> Shown {
    let kind = match column.described {
        Travel::NUMBER | Travel::INTEGER | Travel::FLOAT | Travel::DOUBLE => ValueKind::Number,
        Travel::BOOLEAN => ValueKind::Boolean,
        Travel::DATE | Travel::TIMESTAMP | Travel::TIMESTAMP_TZ | Travel::TIMESTAMP_LTZ => {
            ValueKind::Time
        }
        Travel::JSON => ValueKind::Json,
        Travel::RAW | Travel::LONG_RAW | Travel::BLOB => ValueKind::Binary,
        Travel::VARCHAR | Travel::CHAR | Travel::LONG | Travel::CLOB => ValueKind::Text,
        _ => ValueKind::Other,
    };
    Shown {
        name: column.name.clone(),
        type_name: type_name(column),
        kind,
        source: None,
    }
}

/// Runs a question whose answer is a text for the caller, such as an execution plan.
pub async fn show_lines(
    server: &mut Server,
    text: &str,
    binds: &[call::Bind<'_>],
    title: &str,
    limits: Limits,
    output: &mpsc::Sender<Output>,
) -> Result<bool, Error> {
    let mut rows = server.ask(text, binds).await?;
    let truncated = rows.len() > limits.rows;
    rows.truncate(limits.rows);
    let column = Shown {
        name: title.to_owned(),
        type_name: "VARCHAR2".to_owned(),
        kind: ValueKind::Text,
        source: None,
    };
    let _ = output.send(Output::Columns(vec![column])).await;
    let row = |row: Vec<Option<String>>| -> Row {
        let cell = |cell: Option<String>| Cell::text(&cell.unwrap_or_default(), limits.cell);
        row.into_iter().take(1).map(cell).collect()
    };
    let rows: Vec<Row> = rows.into_iter().map(row).collect();
    for batch in rows.chunks(BATCH_ROWS) {
        let _ = output.send(Output::Rows(batch.to_vec())).await;
    }
    Ok(truncated)
}
