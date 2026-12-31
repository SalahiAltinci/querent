//! The requests that the driver sends to a signed-in server, and the messages of its answers.
//!
//! An answer is a list of messages: columns, rows, the end with the error or the number of rows,
//! and things that only matter to other programs. The order of the fields was learnt from
//! `oracledb`, see `THIRD_PARTY.md`.

use querent_core::Error;

use crate::{
    buffer::{Bad, Read, Reader, Writer},
    capabilities::{
        FIELDS_12_2, FIELDS_12_2_1, FIELDS_20, FIELDS_23, FIELDS_23_1, FIELDS_23_3, FIELDS_23_4,
        UTF8,
    },
    column::{Column, Travel},
    login,
    value::{self, Value},
    wire::{MESSAGE_END, Wire},
};

const FUNCTION: u8 = 3;
const PIGGYBACK: u8 = 17;

const FETCH: u8 = 5;
const LOGOFF: u8 = 9;
const COMMIT: u8 = 14;
const ROLLBACK: u8 = 15;
const EXECUTE: u8 = 94;
const LOB: u8 = 96;
const CLOSE_CURSORS: u8 = 105;
const SET_SCHEMA: u8 = 152;
const PING: u8 = 147;

const OPTION_PARSE: u64 = 0x01;
const OPTION_BIND: u64 = 0x08;
const OPTION_DEFINE: u64 = 0x10;
const OPTION_EXECUTE: u64 = 0x20;
const OPTION_FETCH: u64 = 0x40;
const OPTION_PLSQL_BIND: u64 = 0x400;
const OPTION_NOT_PLSQL: u64 = 0x8000;
const OPTION_DESCRIBE: u64 = 0x2_0000;

/// The beginning of a large value comes along with the row.
const PREFETCH: u64 = 0x200_0000;

const LOB_LENGTH: u64 = 0x01;
const LOB_READ: u64 = 0x02;
const LOB_FREE: u64 = 0x111;
/// The operation is for a list of large values.
const LOB_LIST: u64 = 0x8_0000;

/// The largest text that PL/SQL can hand over in a variable.
const BIND_SIZE: u32 = 32_767;

/// Starts a request.
pub fn function(fields: u8, number: u8) -> Writer {
    let mut request = Writer::default();
    begin(&mut request, fields, FUNCTION, number);
    request
}

fn begin(request: &mut Writer, fields: u8, message: u8, number: u8) {
    request.raw(&[message, number, 0]);
    if fields >= FIELDS_23_1 {
        request.number(0);
    }
}

pub fn commit(fields: u8) -> Writer {
    function(fields, COMMIT)
}

pub fn rollback(fields: u8) -> Writer {
    function(fields, ROLLBACK)
}

pub fn ping(fields: u8) -> Writer {
    function(fields, PING)
}

pub fn logoff(fields: u8) -> Writer {
    function(fields, LOGOFF)
}

/// Goes in front of any other request.
pub fn close_cursors(fields: u8, cursors: &[u16]) -> Vec<u8> {
    let mut request = Writer::default();
    begin(&mut request, fields, PIGGYBACK, CLOSE_CURSORS);
    request.u8(1).length(cursors.len());
    for cursor in cursors {
        request.number(u64::from(*cursor));
    }
    request.bytes
}

/// How the server has to be asked, which depends on the kind of the statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Query,
    Block,
    Other,
}

pub struct Execute<'a> {
    pub text: &'a str,
    pub form: Form,
    /// Rows to bring along at once.
    pub rows: u32,
    /// Look for errors and columns, but don't run it. Only for queries: the server runs others
    /// all the same.
    pub only_describe: bool,
    pub binds: &'a [Bind<'a>],
}

#[derive(Debug, Clone, Copy)]
pub enum Bind<'a> {
    /// In a block, the value can also come out again.
    Text(&'a str),
    /// A time with its time zone.
    Time([u8; 13]),
}

/// Lets the server parse a statement and run it.
pub fn execute(fields: u8, call: &Execute<'_>) -> Writer {
    let query = call.form == Form::Query;
    let mut options = OPTION_PARSE;
    if call.only_describe {
        options |= OPTION_DESCRIBE;
    } else {
        options |= OPTION_EXECUTE;
        if query && call.rows > 0 {
            options |= OPTION_FETCH;
        }
    }
    if call.form != Form::Block {
        options |= OPTION_NOT_PLSQL;
    }
    if !call.binds.is_empty() {
        options |= OPTION_BIND;
        if call.form == Form::Block {
            options |= OPTION_PLSQL_BIND;
        }
    }
    let rows = if query { call.rows } else { 0 };
    let mut request = function(fields, EXECUTE);
    request
        .number(options)
        .number(0)
        .u8(1)
        .length(call.text.len());
    execute_head(&mut request, fields, rows, call.binds.len(), 0);
    request.bytes(call.text.as_bytes()).number(1);
    execute_tail(&mut request, query, u32::from(!query));
    for bind in call.binds {
        let (travel, form, size) = match bind {
            Bind::Text(text) if call.form == Form::Query => {
                (Travel::VARCHAR, 1, text.len().max(1) as u64)
            }
            Bind::Text(_) => (Travel::VARCHAR, 1, u64::from(BIND_SIZE)),
            Bind::Time(bytes) => (Travel::TIMESTAMP_TZ, 0, bytes.len() as u64),
        };
        write_format(&mut request, fields, travel, form, size, None);
    }
    if !call.binds.is_empty() {
        request.u8(MESSAGE_ROW);
        for bind in call.binds {
            match bind {
                Bind::Text(text) => request.bytes(text.as_bytes()),
                Bind::Time(bytes) => request.bytes(bytes),
            };
        }
    }
    request
}

/// A statement that runs once for each row of values.
pub struct Many<'a> {
    pub text: &'a str,
    pub columns: &'a [BoundColumn],
    /// `None` is NULL.
    pub rows: &'a [Vec<Option<Vec<u8>>>],
}

#[derive(Debug, Clone, Copy)]
pub struct BoundColumn {
    pub travel: Travel,
    /// Of the longest value, in bytes.
    pub size: u64,
}

pub fn execute_many(fields: u8, call: &Many<'_>) -> Writer {
    let options = OPTION_PARSE | OPTION_EXECUTE | OPTION_NOT_PLSQL | OPTION_BIND;
    let mut request = function(fields, EXECUTE);
    request
        .number(options)
        .number(0)
        .u8(1)
        .length(call.text.len());
    execute_head(&mut request, fields, 0, call.columns.len(), 0);
    request.bytes(call.text.as_bytes()).number(1);
    execute_tail(
        &mut request,
        false,
        u32::try_from(call.rows.len()).unwrap_or(u32::MAX),
    );
    for column in call.columns {
        let form = u8::from(matches!(column.travel, Travel::VARCHAR | Travel::LONG));
        write_format(&mut request, fields, column.travel, form, column.size, None);
    }
    for row in call.rows {
        request.u8(MESSAGE_ROW);
        for value in row {
            request.bytes(value.as_deref().unwrap_or_default());
        }
    }
    request
}

/// Tells the server in which form the values of a query should travel, and gets the first rows.
/// Only then does it send large values, and at most `longest` characters of each.
pub fn define(fields: u8, cursor: u16, columns: &[Column], rows: u32, longest: u32) -> Writer {
    let options = OPTION_DEFINE | OPTION_FETCH | OPTION_NOT_PLSQL;
    let mut request = function(fields, EXECUTE);
    request
        .number(options)
        .number(u64::from(cursor))
        .u8(0)
        .number(0);
    execute_head(&mut request, fields, rows, 0, columns.len());
    request.number(0);
    execute_tail(&mut request, true, rows);
    for column in columns {
        let travel = column.travel;
        let prefetch = travel.is_lob().then_some(longest);
        let size = match travel {
            // Longer ones are cut by the server, which spares sending them.
            Travel::LONG | Travel::LONG_RAW => u64::from(longest.saturating_mul(4)),
            _ => u64::from(travel.size()),
        };
        write_format(&mut request, fields, travel, column.form, size, prefetch);
    }
    request
}

fn execute_head(request: &mut Writer, fields: u8, rows: u32, binds: usize, defines: usize) {
    request
        // The list of numbers in `execute_tail`.
        .u8(1)
        .number(13)
        .raw(&[0, 0])
        .number(0)
        .number(u64::from(rows))
        // The longest value of the old types `long` and `long raw`.
        .number(0x7fff_ffff)
        .u8(u8::from(binds > 0))
        .length(binds)
        .zeros(5)
        .u8(u8::from(defines > 0))
        .length(defines)
        .number(0)
        .raw(&[0, 1, 0])
        .number(0)
        .u8(0)
        .number(0)
        .number(0)
        .raw(&[0, 0, 0]);
    if fields >= FIELDS_12_2 {
        request.raw(&[0, 0, 0, 0, 0]);
    }
    if fields >= FIELDS_12_2_1 {
        request.raw(&[0, 0]);
    }
}

/// All but the first of a list of 13 numbers.
fn execute_tail(request: &mut Writer, query: bool, times: u32) {
    request
        .number(u64::from(times))
        .zeros(5)
        .number(u64::from(query))
        .number(0)
        // Here a client says that it understands `dbms_sql.return_result`, which this one doesn't.
        .number(0)
        .zeros(3);
}

fn write_format(
    request: &mut Writer,
    fields: u8,
    travel: Travel,
    form: u8,
    size: u64,
    prefetch: Option<u32>,
) {
    request
        .u8(travel.0)
        // With a sign for null.
        .raw(&[1, 0, 0])
        .number(size)
        .number(0)
        .number(if prefetch.is_some() { PREFETCH } else { 0 })
        // The type of an object, and its version.
        .number(0)
        .number(0)
        .number(if form == 0 { 0 } else { u64::from(UTF8) })
        .u8(form)
        .number(u64::from(prefetch.unwrap_or(0)));
    if fields >= FIELDS_12_2 {
        request.number(0);
    }
}

pub fn fetch(fields: u8, cursor: u16, rows: u32) -> Writer {
    let mut request = function(fields, FETCH);
    request.number(u64::from(cursor)).number(u64::from(rows));
    request
}

/// Asks for the length of a large value, in units of UTF-16 or in bytes.
pub fn lob_length(fields: u8, locator: &[u8]) -> Writer {
    lob(fields, locator, LOB_LENGTH, 0, 0)
}

/// Reads part of a large value. The offset counts from 1, in units of UTF-16 or in bytes.
pub fn read_lob(fields: u8, locator: &[u8], offset: u64, count: u64) -> Writer {
    lob(fields, locator, LOB_READ, offset, count)
}

fn lob(fields: u8, locator: &[u8], operation: u64, offset: u64, count: u64) -> Writer {
    let mut request = function(fields, LOB);
    request
        .u8(1)
        .length(locator.len())
        .u8(0)
        .zeros(3)
        .raw(&[0, 0, 0])
        .number(operation)
        .raw(&[0, 0])
        .number(offset)
        .number(0)
        // The number at the end.
        .u8(1)
        .zeros(6)
        .raw(locator)
        .number(count);
    request
}

/// Goes in front of any other request.
pub fn free_lobs(fields: u8, locators: &[Vec<u8>]) -> Vec<u8> {
    let mut request = Writer::default();
    begin(&mut request, fields, PIGGYBACK, LOB);
    request
        .u8(1)
        .length(locators.iter().map(Vec::len).sum())
        .zeros(7)
        .number(LOB_FREE | LOB_LIST)
        .zeros(11);
    for locator in locators {
        request.raw(locator);
    }
    request.bytes
}

/// Goes in front of any other request. Names without a schema then belong to this one.
pub fn set_schema(fields: u8, name: &str) -> Vec<u8> {
    let mut request = Writer::default();
    begin(&mut request, fields, PIGGYBACK, SET_SCHEMA);
    request.u8(1).length(name.len()).bytes(name.as_bytes());
    request.bytes
}

/// An error as the server sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    pub number: u32,
    /// Where in the statement, in bytes from its beginning.
    pub offset: usize,
    pub text: String,
}

/// The end of an answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Done {
    pub error: Option<ServerError>,
    pub cursor: u16,
    pub rows: u64,
    pub in_transaction: bool,
    /// A function or the like was created, but it can't run.
    pub with_errors: bool,
    /// Where the row is that was written last.
    pub row_id: Option<String>,
}

pub enum Message {
    Columns(Vec<Column>),
    Row(Vec<Value>),
    /// The contents of a large value.
    Piece(Vec<u8>),
    /// Something that the user should know, such as that the password is about to expire.
    Warning(String),
    /// The length of a large value, or what was read of it.
    Length(u64),
    /// Names without a schema belong to this one from now on.
    Schema(String),
    /// Only while signing in.
    Login(login::Answer),
    Done(Done),
}

const MESSAGE_ERROR: u8 = 4;
const MESSAGE_ROW_HEADER: u8 = 6;
const MESSAGE_ROW: u8 = 7;
const MESSAGE_PARAMETERS: u8 = 8;
const MESSAGE_STATUS: u8 = 9;
const MESSAGE_BINDS: u8 = 11;
const MESSAGE_LOB: u8 = 14;
const MESSAGE_WARNING: u8 = 15;
const MESSAGE_COLUMNS: u8 = 16;
const MESSAGE_FLUSH: u8 = 19;
const MESSAGE_SAME: u8 = 21;
const MESSAGE_PIGGYBACK: u8 = 23;

/// What is needed to read the answer to one request.
#[derive(Default)]
pub struct Answer {
    pub columns: Vec<Column>,
    /// The longest value to keep, in characters.
    pub longest: usize,
    /// The number of variables of a block, of which the ones that go out come back as a row.
    pub binds: usize,
    /// For the answer to `read_lob`.
    pub locator: usize,
    pub signing_in: bool,
    /// One bit for each column. It is 0 when the value is the same as in the row before.
    pub changed: Option<Vec<u8>>,
    pub outgoing: usize,
    pub done: Option<Done>,
}

/// What one message changes in the reader's state, or tells the caller.
enum Step {
    Tell(Message),
    Changed(Option<Vec<u8>>),
    Outgoing(usize, Option<Vec<u8>>),
    Flush,
    End,
    Nothing,
}

impl Answer {
    /// The next message. The last one is always `Done`.
    pub async fn next(&mut self, wire: &mut Wire) -> Result<Message, Error> {
        loop {
            let (fields, marks_end) = (wire.fields, wire.marks_end);
            let step = wire.message(|reader| self.read(reader, fields)).await?;
            match step {
                Step::Tell(Message::Done(done)) => {
                    if !marks_end {
                        return Ok(Message::Done(done));
                    }
                    self.done = Some(done);
                }
                Step::Tell(message) => return Ok(message),
                Step::Changed(changed) => self.changed = changed,
                Step::Outgoing(count, changed) => {
                    self.outgoing = count;
                    self.changed = changed;
                }
                Step::Flush => {
                    wire.go_on(&[MESSAGE_FLUSH]).await?;
                }
                Step::End => {
                    return Ok(Message::Done(self.done.take().unwrap_or_default()));
                }
                Step::Nothing => {}
            }
        }
    }

    fn read(&self, reader: &mut Reader<'_>, fields: u8) -> Read<Step> {
        Ok(match reader.u8()? {
            MESSAGE_ERROR => Step::Tell(Message::Done(read_done(reader, fields)?)),
            MESSAGE_STATUS => {
                let status = reader.number()?;
                reader.skip_number()?;
                Step::Tell(Message::Done(Done {
                    in_transaction: is_in_transaction(status),
                    ..Done::default()
                }))
            }
            MESSAGE_COLUMNS => {
                reader.bytes()?;
                Step::Tell(Message::Columns(read_columns(reader, fields)?))
            }
            MESSAGE_ROW_HEADER => {
                reader.u8()?;
                reader.skip_numbers(4)?;
                let changed = read_changed(reader)?;
                reader.counted_bytes()?;
                Step::Changed(changed)
            }
            MESSAGE_SAME => {
                reader.number()?;
                let bytes = self.columns.len().div_ceil(8);
                Step::Changed(Some(reader.take(bytes)?.to_vec()))
            }
            MESSAGE_ROW if self.columns.is_empty() => {
                let row = (0..self.outgoing).map(|_| {
                    let value = Value::characters(&reader.bytes()?, self.longest);
                    // The length that didn't fit.
                    reader.skip_number()?;
                    Ok(value)
                });
                Step::Tell(Message::Row(row.collect::<Read<_>>()?))
            }
            MESSAGE_ROW => {
                let row = self.columns.iter().enumerate().map(|(index, column)| {
                    let same = self.changed.as_ref().is_some_and(|changed| {
                        let byte = changed.get(index / 8).copied().unwrap_or(0xff);
                        byte & 1 << (index % 8) == 0
                    });
                    if same {
                        Ok(Value::Same)
                    } else {
                        value::read(reader, column, fields, self.longest)
                    }
                });
                Step::Tell(Message::Row(row.collect::<Read<_>>()?))
            }
            MESSAGE_BINDS => {
                reader.u8()?;
                reader.skip_numbers(4)?;
                let changed = read_changed(reader)?;
                if reader.number()? > 0 {
                    read_row_id(reader)?;
                }
                /// The variable only goes in.
                const IN: u8 = 32;
                let directions = reader.take(self.binds)?;
                Step::Outgoing(directions.iter().filter(|&&way| way != IN).count(), changed)
            }
            MESSAGE_LOB => Step::Tell(Message::Piece(reader.bytes()?.into_owned())),
            MESSAGE_PARAMETERS if self.signing_in => {
                Step::Tell(Message::Login(login::Answer::read(reader)?))
            }
            MESSAGE_PARAMETERS if self.locator > 0 => {
                reader.skip(self.locator)?;
                Step::Tell(Message::Length(reader.number()?))
            }
            MESSAGE_PARAMETERS => match read_parameters(reader)? {
                Some(schema) => Step::Tell(Message::Schema(schema)),
                None => Step::Nothing,
            },
            MESSAGE_WARNING => {
                let number = reader.number()?;
                let length = reader.number()?;
                reader.skip_number()?;
                if number == 0 || length == 0 {
                    return Ok(Step::Nothing);
                }
                let text = String::from_utf8_lossy(&reader.bytes()?)
                    .trim_end()
                    .to_owned();
                Step::Tell(Message::Warning(text))
            }
            MESSAGE_PIGGYBACK => match read_piggyback(reader)? {
                Some(schema) => Step::Tell(Message::Schema(schema)),
                None => Step::Nothing,
            },
            MESSAGE_FLUSH => Step::Flush,
            MESSAGE_END => Step::End,
            _ => return Err(Bad::Unknown("a message that Querent doesn't know")),
        })
    }
}

fn is_in_transaction(status: u64) -> bool {
    status & 2 != 0
}

fn read_changed(reader: &mut Reader<'_>) -> Read<Option<Vec<u8>>> {
    let bytes = reader.counted_bytes()?;
    Ok(Some(bytes.into_owned()).filter(|bytes| !bytes.is_empty()))
}

/// Zeros mean that there is no row.
fn read_row_id(reader: &mut Reader<'_>) -> Read<Option<String>> {
    let object = reader.number()?;
    let file = reader.number()?;
    reader.u8()?;
    let (block, row) = (reader.number()?, reader.number()?);
    let known = u32::try_from(object).ok().filter(|object| *object > 0);
    Ok(known.and_then(|object| {
        Some(value::row_id(
            object,
            u16::try_from(file).ok()?,
            u32::try_from(block).ok()?,
            u16::try_from(row).ok()?,
        ))
    }))
}

fn read_done(reader: &mut Reader<'_>, fields: u8) -> Read<Done> {
    let status = reader.number()?;
    reader.skip_numbers(5)?;
    let cursor = reader.number16()?;
    let offset = usize::from(reader.number16()?);
    reader.skip(5)?;
    let flags = reader.u8()?;
    let row_id = read_row_id(reader)?;
    reader.skip_number()?;
    reader.skip(2)?;
    reader.skip_numbers(2)?;
    reader.counted_bytes()?;
    // Only for statements that run many times at once.
    if reader.number()? > 0 || reader.number()? > 0 || reader.number()? > 0 {
        return Err(Bad::Unknown("a list of errors"));
    }
    let number = reader.number32()?;
    let rows = reader.number()?;
    if fields >= FIELDS_20 {
        reader.skip_numbers(2)?;
    }
    let error = match number {
        0 => None,
        number => Some(ServerError {
            number,
            offset,
            text: String::from_utf8_lossy(&reader.bytes()?)
                .trim_end()
                .to_owned(),
        }),
    };
    Ok(Done {
        error,
        cursor,
        rows,
        in_transaction: is_in_transaction(status),
        with_errors: flags & 0x20 != 0,
        row_id,
    })
}

/// Also describes the columns of a cursor inside of a row.
pub fn read_columns(reader: &mut Reader<'_>, fields: u8) -> Read<Vec<Column>> {
    reader.skip_number()?;
    let count = reader.number32()?;
    if count > 0 {
        reader.u8()?;
    }
    let mut columns = Vec::new();
    for _ in 0..count {
        columns.push(read_column(reader, fields)?);
    }
    reader.counted_bytes()?;
    reader.skip_numbers(4)?;
    reader.counted_bytes()?;
    Ok(columns)
}

fn read_column(reader: &mut Reader<'_>, fields: u8) -> Read<Column> {
    let kind = reader.u8()?;
    reader.u8()?;
    let precision = reader.u8()?;
    let scale = reader.u8()? as i8;
    let buffer = reader.number32()?;
    reader.skip_numbers(2)?;
    reader.counted_bytes()?;
    reader.skip_numbers(2)?;
    let form = reader.u8()?;
    let characters = reader.number32()?;
    if fields >= FIELDS_12_2 {
        reader.skip_number()?;
    }
    // Whether it can be null, and the length of the name.
    reader.skip(2)?;
    let name = reader.counted_text()?;
    let type_schema = reader.counted_text()?;
    let type_name = reader.counted_text()?;
    reader.skip_numbers(2)?;
    if fields >= FIELDS_23 {
        // The domain, with its schema.
        reader.counted_bytes()?;
        reader.counted_bytes()?;
    }
    if fields >= FIELDS_23_3 && reader.number()? > 0 {
        reader.u8()?;
        let annotations = reader.number32()?;
        reader.u8()?;
        for _ in 0..annotations {
            reader.counted_bytes()?;
            reader.counted_bytes()?;
            reader.skip_number()?;
        }
        reader.skip_number()?;
    }
    let mut vector = (0, 0, 0);
    if fields >= FIELDS_23_4 {
        vector = (reader.number32()?, reader.u8()?, reader.u8()?);
    }
    Ok(Column {
        name,
        travel: Travel(kind),
        described: Travel(kind),
        form,
        precision,
        scale,
        buffer,
        characters,
        type_schema,
        type_name,
        vector,
    })
}

/// Returns the current schema, if it has changed.
fn read_parameters(reader: &mut Reader<'_>) -> Read<Option<String>> {
    let count = usize::from(reader.number16()?);
    reader.skip_numbers(count)?;
    let count = usize::from(reader.number16()?);
    reader.skip(count)?;
    let count = reader.number16()?;
    let schema = read_settings(reader, count)?;
    let count = usize::from(reader.number16()?);
    reader.skip(count)?;
    Ok(schema)
}

/// Settings of the session that have changed.
fn read_settings(reader: &mut Reader<'_>, count: u16) -> Read<Option<String>> {
    const CURRENT_SCHEMA: u16 = 168;
    let mut schema = None;
    for _ in 0..count {
        let text = reader.counted_text()?;
        reader.counted_bytes()?;
        if reader.number16()? == CURRENT_SCHEMA {
            schema = Some(text);
        }
    }
    Ok(schema)
}

/// News that the server adds to an answer, mostly for programs that move sessions between
/// servers. Returns the current schema, if it has changed.
fn read_piggyback(reader: &mut Reader<'_>) -> Read<Option<String>> {
    match reader.u8()? {
        1 | 3 => Ok(()),
        2 => {
            reader.skip_number()?;
            reader.bytes().map(|_| ())
        }
        4 => {
            reader.skip_number()?;
            reader.u8()?;
            let count = reader.number16()?;
            if count > 0 {
                reader.u8()?;
                for _ in 0..count {
                    for _ in 0..2 {
                        if reader.number()? > 0 {
                            reader.bytes()?;
                        }
                    }
                    reader.skip_number()?;
                }
            }
            reader.skip_numbers(3)
        }
        5 => {
            reader.skip_number()?;
            reader.u8()?;
            let count = reader.number16()?;
            reader.u8()?;
            let schema = read_settings(reader, count)?;
            reader.skip_number()?;
            return Ok(schema);
        }
        7 => reader.counted_bytes().map(|_| ()),
        8 => {
            reader.skip_number()?;
            reader.u8()?;
            reader.skip_numbers(2)?;
            reader.u8()?;
            reader.counted_bytes().map(|_| ())
        }
        9 => {
            reader.skip_number()?;
            reader.skip(1)
        }
        10 => {
            reader.skip_number()?;
            reader.u8()?;
            reader.skip_numbers(3)
        }
        _ => Err(Bad::Unknown("news that Querent doesn't know")),
    }
    .map(|()| None)
}
