//! Runs one statement and passes on its rows as they arrive.

use querent_core::{Column, Error, ErrorKind, Limits, Output, Row, Summary};
use tokio::sync::mpsc;

use crate::{
    connect::Canceler,
    error::{INTERRUPTED, TOO_LONG, locate, server_error},
    value::{Field, field},
    wire::{MORE_RESULTS, QUERY, Reader, Wire},
    words::first_words,
};

const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 512 * 1024;
/// How much is read and thrown away before the statement is stopped: stopping takes a second
/// connection, and a result that is just over the limit ends by itself.
const EXTRA_ROWS: usize = 2_000;
const EXTRA_BYTES: usize = 1024 * 1024;

#[derive(Debug, Default)]
pub struct Ran {
    pub summary: Summary,
    pub warnings: u16,
    /// Some text was not UTF-8.
    pub garbled: bool,
    /// The driver has stopped the statement, because it had enough rows.
    pub stopped: bool,
    /// Results after the first, which a procedure can have.
    pub more_results: usize,
}

pub async fn run(
    wire: &mut Wire,
    canceler: &Canceler,
    statement: &str,
    limits: Limits,
    output: &mpsc::Sender<Output>,
) -> Result<Ran, Error> {
    wire.command(QUERY, statement.as_bytes()).await?;
    let mut ran = Ran::default();
    let mut results: usize = 0;
    loop {
        let packet = wire.read().await?;
        match packet.first() {
            Some(0xff) => return Err(locate(server_error(&packet), statement)),
            Some(0x00) => {
                let done = wire.ok(&packet)?;
                ran.warnings = ran.warnings.max(done.warnings);
                // After the results of a procedure comes one more of these.
                if results == 0 && (done.affected > 0 || changes_rows(statement)) {
                    ran.summary.affected = Some(done.affected);
                }
            }
            // `load data local infile`, which this connection has said it can't do. A server that
            // asks all the same gets nothing, and no second chance.
            Some(0xfb) => {
                wire.lost = true;
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "the server asked for a file of this computer, which Querent never sends",
                ));
            }
            _ => {
                let fields = columns(wire, &packet).await?;
                if results == 0 {
                    rows(wire, canceler, &fields, limits, output, &mut ran).await?;
                } else {
                    skip_rows(wire, &mut ran).await?;
                }
                results += 1;
            }
        }
        if ran.stopped || wire.status & MORE_RESULTS == 0 {
            break;
        }
    }
    ran.more_results = results.saturating_sub(1);
    Ok(ran)
}

/// Whether the number of rows says something, also when it is zero.
fn changes_rows(statement: &str) -> bool {
    first_words(statement, 1)
        .first()
        .is_some_and(|word| matches!(&**word, "insert" | "update" | "delete" | "replace" | "load"))
}

async fn columns(wire: &mut Wire, first: &[u8]) -> Result<Vec<Field>, Error> {
    let Some(count) = Reader::new(first).number().filter(|&n| n <= 4_096) else {
        return Err(wire.garbage());
    };
    let mut fields = Vec::new();
    for _ in 0..count {
        let packet = wire.read().await?;
        fields.push(field(&packet).ok_or_else(|| wire.garbage())?);
    }
    Ok(fields)
}

/// The end of a result. It has the header of a very long value.
fn is_end(packet: &[u8]) -> bool {
    packet.first() == Some(&0xfe) && packet.len() < 0xff_ffff
}

async fn rows(
    wire: &mut Wire,
    canceler: &Canceler,
    fields: &[Field],
    limits: Limits,
    output: &mpsc::Sender<Output>,
    ran: &mut Ran,
) -> Result<(), Error> {
    let columns: Vec<Column> = fields.iter().map(|field| field.column.clone()).collect();
    let mut closed = output.send(Output::Columns(columns)).await.is_err();
    let mut batch: Vec<Row> = Vec::new();
    let mut bytes = 0;
    let mut count = 0;
    let mut extra = (0, 0);
    let mut asked = false;
    loop {
        let packet = wire.read().await?;
        if packet.first() == Some(&0xff) {
            let error = server_error(&packet);
            let ours = error
                .code
                .as_deref()
                .is_some_and(|code| code == INTERRUPTED || TOO_LONG.contains(&code));
            if asked && ours {
                ran.stopped = true;
                break;
            }
            // What has arrived before the error belongs to the result.
            if !batch.is_empty() && !closed {
                let _ = output.send(Output::Rows(batch)).await;
            }
            return Err(error);
        }
        if is_end(&packet) {
            let done = wire.ok(&packet)?;
            ran.warnings = ran.warnings.max(done.warnings);
            break;
        }
        if count < limits.rows && !closed {
            let mut reader = Reader::new(&packet);
            let mut row = Vec::with_capacity(fields.len());
            for field in fields {
                let value = reader.value().ok_or_else(|| wire.garbage())?;
                row.push(field.cell(value, limits.cell, &mut ran.garbled));
            }
            bytes += row
                .iter()
                .map(|cell| cell.as_str().map_or(1, str::len))
                .sum::<usize>();
            batch.push(row);
            count += 1;
            if batch.len() >= BATCH_ROWS || bytes >= BATCH_BYTES {
                closed = output
                    .send(Output::Rows(std::mem::take(&mut batch)))
                    .await
                    .is_err();
                bytes = 0;
            }
            continue;
        }
        ran.summary.truncated = true;
        // A statement that may write has to finish, because stopping it would undo the write.
        if !limits.may_write && !asked {
            extra = (extra.0 + 1, extra.1 + packet.len());
            if extra.0 > EXTRA_ROWS || extra.1 > EXTRA_BYTES {
                asked = true;
                // If it can't be stopped, the rest is read to its end.
                let _ = canceler.kill_query().await;
            }
        }
    }
    if !batch.is_empty() && !closed {
        let _ = output.send(Output::Rows(batch)).await;
    }
    Ok(())
}

/// Only the first result is shown.
async fn skip_rows(wire: &mut Wire, ran: &mut Ran) -> Result<(), Error> {
    loop {
        let packet = wire.read().await?;
        if packet.first() == Some(&0xff) {
            return Err(server_error(&packet));
        }
        if is_end(&packet) {
            let done = wire.ok(&packet)?;
            ran.warnings = ran.warnings.max(done.warnings);
            return Ok(());
        }
    }
}
