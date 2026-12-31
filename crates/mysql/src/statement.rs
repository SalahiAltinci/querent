//! Runs one statement and passes on its rows as they arrive.

use std::{pin::pin, sync::atomic::Ordering, time::Duration};

use querent_core::{Cell, Column, Error, ErrorKind, Limits, Output, Row, Summary};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until},
};

use crate::{
    connect::Canceler,
    error::{INTERRUPTED, TOO_LONG, locate, server_error},
    value::{Field, field},
    wire::{LONG_ROW, LongValue, MORE_RESULTS, QUERY, Reader, RowPacket, Wire},
    words::first_word,
};

const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 512 * 1024;
/// How much is read and thrown away before the statement is stopped: stopping takes a second
/// connection, and a result that is just over the limit ends by itself.
const EXTRA_ROWS: usize = 2_000;
const EXTRA_BYTES: usize = 1024 * 1024;
/// Further rows can take any time to come, so they don't get more than this.
const EXTRA_TIME: Duration = Duration::from_millis(100);
/// Rows that have arrived don't wait longer than this for more of them.
const BATCH_TIME: Duration = Duration::from_millis(30);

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
    first_word(statement)
        .is_some_and(|word| matches!(&*word, "insert" | "update" | "delete" | "replace" | "load"))
}

async fn columns(wire: &mut Wire, first: &[u8]) -> Result<Vec<Field>, Error> {
    let Some(count) = Reader::new(first).number().filter(|&n| n <= 4_096) else {
        return Err(wire.garbage());
    };
    let mut fields = Vec::new();
    for _ in 0..count {
        let packet = wire.read_small().await?;
        fields.push(field(&packet, wire.extended).ok_or_else(|| wire.garbage())?);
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
    // A statement that may write has to finish, because stopping it would undo the write.
    let may_stop = !limits.may_write;
    let mut asked = false;
    let mut extra = (0, 0);
    // When the first row past the limit has come, and the first row of the batch.
    let mut over_since: Option<Instant> = None;
    let mut batch_since = Instant::now();
    loop {
        let mut incoming = {
            // Kept while other things happen, because half of a packet can't be read again.
            let mut read = pin!(wire.read_row());
            loop {
                let stop_at = over_since
                    .filter(|_| may_stop && !asked)
                    .map(|since| since + EXTRA_TIME);
                tokio::select! {
                    packet = &mut read => break packet?,
                    () = sleep_until(batch_since + BATCH_TIME), if !batch.is_empty() => {
                        closed |= output
                            .send(Output::Rows(std::mem::take(&mut batch)))
                            .await
                            .is_err();
                        bytes = 0;
                    }
                    () = sleep_until(stop_at.unwrap_or(batch_since)), if stop_at.is_some() => {
                        asked = true;
                        // If it can't be stopped, the rest is read to its end.
                        let _ = canceler.kill_query().await;
                    }
                    // Nobody wants the rows that may still come.
                    () = output.closed(), if may_stop && !asked => {
                        ran.summary.truncated = true;
                        asked = true;
                        let _ = canceler.kill_query().await;
                    }
                }
            }
        };
        let packet = &incoming.data;
        if packet.first() == Some(&0xff) {
            let error = server_error(packet);
            let ours = error
                .code
                .as_deref()
                .is_some_and(|code| code == INTERRUPTED || TOO_LONG.contains(&code));
            // The server holds rows back until it has some kilobytes of them, so the ones that
            // show that there are enough may only arrive when the time limit stops the statement.
            let enough = may_stop && ran.summary.truncated && canceler.asked.load(Ordering::SeqCst);
            if (asked || enough) && ours {
                ran.stopped = true;
                break;
            }
            // What has arrived before the error belongs to the result.
            if !batch.is_empty() && !closed {
                let _ = output.send(Output::Rows(batch)).await;
            }
            return Err(error);
        }
        if is_end(packet) {
            let done = wire.ok(packet)?;
            ran.warnings = ran.warnings.max(done.warnings);
            break;
        }
        if count < limits.rows && !closed {
            let row = if incoming.more {
                long_row(wire, &mut incoming, fields, limits, &mut ran.garbled).await?
            } else {
                let mut reader = Reader::new(packet);
                let mut row = Vec::with_capacity(fields.len());
                for field in fields {
                    let value = reader.value().ok_or_else(|| wire.garbage())?;
                    row.push(field.cell(value, limits.cell, &mut ran.garbled));
                }
                row
            };
            bytes += row
                .iter()
                .map(|cell| cell.as_str().map_or(1, str::len))
                .sum::<usize>();
            if batch.is_empty() {
                batch_since = Instant::now();
            }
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
        let length = packet.len();
        wire.skip_row(&mut incoming).await?;
        if may_stop && !asked {
            let since = *over_since.get_or_insert_with(Instant::now);
            extra = (extra.0 + 1, extra.1 + length);
            // The timer above doesn't get its turn while rows keep coming.
            if extra.0 > EXTRA_ROWS || extra.1 > EXTRA_BYTES || since.elapsed() >= EXTRA_TIME {
                asked = true;
                let _ = canceler.kill_query().await;
            }
        }
    }
    if !batch.is_empty() && !closed {
        let _ = output.send(Output::Rows(batch)).await;
    }
    Ok(())
}

/// A row of more than `LONG_ROW`, of which only the beginnings of the values are kept.
async fn long_row(
    wire: &mut Wire,
    incoming: &mut RowPacket,
    fields: &[Field],
    limits: Limits,
    garbled: &mut bool,
) -> Result<Row, Error> {
    // Enough for the characters that are shown, and all values together not too much.
    let keep = limits
        .cell
        .saturating_mul(4)
        .saturating_add(4)
        .min(LONG_ROW / fields.len().max(1));
    let mut row = Vec::with_capacity(fields.len());
    for field in fields {
        let value = wire.value_of(incoming, keep).await?;
        row.push(match value {
            Some(value) => cut(field, value, limits.cell, garbled),
            None => Cell::Null,
        });
    }
    wire.skip_row(incoming).await?;
    Ok(row)
}

fn cut(field: &Field, value: LongValue, limit: usize, garbled: &mut bool) -> Cell {
    let LongValue {
        mut start,
        length,
        characters,
    } = value;
    let whole = start.len() as u64 == length;
    if !whole && !field.hex {
        // The end of what was kept can be a part of a character.
        if let Err(error) = std::str::from_utf8(&start)
            && error.error_len().is_none()
        {
            start.truncate(error.valid_up_to());
        }
    }
    let cell = field.cell(Some(&start), limit, garbled);
    if whole {
        return cell;
    }
    let shown = cell.as_str().unwrap_or_default().to_owned();
    let length = if field.hex {
        2 + 2 * length
    } else {
        characters
    };
    Cell::Cut {
        start: shown,
        length: usize::try_from(length).unwrap_or(usize::MAX),
    }
}

/// Only the first result is shown.
async fn skip_rows(wire: &mut Wire, ran: &mut Ran) -> Result<(), Error> {
    loop {
        let mut incoming = wire.read_row().await?;
        let packet = &incoming.data;
        if packet.first() == Some(&0xff) {
            return Err(server_error(packet));
        }
        if !is_end(packet) {
            wire.skip_row(&mut incoming).await?;
        } else {
            let done = wire.ok(packet)?;
            ran.warnings = ran.warnings.max(done.warnings);
            return Ok(());
        }
    }
}
