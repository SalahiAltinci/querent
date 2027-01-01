//! One connection, message by message. It speaks the protocol of PostgreSQL itself, because
//! `tokio-postgres` hides what the rules for drivers need: text for every value together with
//! its type, the transaction state that the server reports, and the tag of a finished command.
//!
//! Every statement uses the unnamed prepared statement and portal, from parsing to running in one
//! go. So nothing is left behind in the server, and a pooler such as PgBouncer can hand the next
//! statement to another server connection.

use std::borrow::Cow;

use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use postgres_protocol::{
    IsNull,
    message::{
        backend::{DataRowBody, Message},
        frontend,
    },
};
use querent_core::{Error, ErrorKind, Notice, TransactionState};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::Report;

/// Nothing that a server says before it lets somebody in is longer.
const MOST_BYTES_BEFORE: usize = 64 * 1024;
/// The server itself can't build longer ones.
const MOST_BYTES: usize = 1 << 30;

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + Sync {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> Stream for T {}

pub type TextRow = Vec<Option<String>>;

pub struct Wire {
    stream: Box<dyn Stream>,
    input: BytesMut,
    pub output: BytesMut,
    pub state: TransactionState,
    pub lost: bool,
    /// Before that, errors that end the connection explain why nobody was let in.
    pub signed_in: bool,
    /// Messages that belong to no statement, for the next one that can deliver them.
    pub notices: Vec<Notice>,
    /// The number in front of the version of the server, such as 18.
    pub version: u32,
    /// The server uses the encoding in which texts are read and written here.
    pub is_utf8: bool,
    /// It has used another one in between.
    pub was_not_utf8: bool,
    /// Something could not be read, and replacement characters took its place.
    pub garbled: bool,
    /// Only objects of the server itself are found without the name of their schema.
    safe_path: bool,
}

impl Wire {
    pub fn new(stream: Box<dyn Stream>) -> Self {
        Self {
            stream,
            input: BytesMut::with_capacity(16 * 1024),
            output: BytesMut::new(),
            state: TransactionState::Idle,
            lost: false,
            signed_in: false,
            notices: Vec::new(),
            version: 0,
            is_utf8: true,
            was_not_utf8: false,
            garbled: false,
            safe_path: false,
        }
    }

    /// Sends what has been written to `output`.
    pub async fn send(&mut self) -> Result<(), Error> {
        let written = match self.stream.write_all(&self.output).await {
            Ok(()) => self.stream.flush().await,
            error => error,
        };
        self.output.clear();
        let Err(error) = written else {
            return Ok(());
        };
        // The server may have said goodbye before, which explains more than a broken pipe.
        loop {
            match self.receive().await {
                Ok(_) => {}
                Err(goodbye) if goodbye.code.is_some() => return Err(goodbye),
                Err(_) => return Err(self.broken(&error.to_string())),
            }
        }
    }

    /// The next message. An error means that the connection is lost. Nothing is lost when the
    /// future is dropped.
    pub async fn receive(&mut self) -> Result<Message, Error> {
        loop {
            if let Some(message) = self.received()? {
                return Ok(message);
            }
            match self.stream.read_buf(&mut self.input).await {
                Ok(0) => return Err(self.broken("the server has closed it")),
                Ok(_) => {}
                Err(error) => return Err(self.broken(&error.to_string())),
            }
        }
    }

    /// The next message, if all of it has already arrived.
    pub fn received(&mut self) -> Result<Option<Message>, Error> {
        loop {
            // The parser reserves memory for the whole message as soon as it knows the length.
            if let Some(length) = self.input.get(1..5) {
                let length = length
                    .iter()
                    .fold(0, |sum, byte| sum << 8 | usize::from(*byte));
                let most = if self.signed_in {
                    MOST_BYTES
                } else {
                    MOST_BYTES_BEFORE
                };
                if length > most {
                    return Err(self.broken("a message from the server is too long"));
                }
            }
            let message = match Message::parse(&mut self.input) {
                Ok(message) => message,
                Err(error) => return Err(self.broken(&error.to_string())),
            };
            match message {
                Some(Message::ParameterStatus(body)) => match body.name() {
                    Ok("client_encoding") => {
                        let encoding = body.value().unwrap_or_default();
                        self.is_utf8 = matches!(encoding, "UTF8" | "UNICODE");
                        self.was_not_utf8 |= !self.is_utf8;
                    }
                    Ok("server_version") => {
                        let version = body.value().unwrap_or_default();
                        let digits = version.split(|c: char| !c.is_ascii_digit()).next();
                        self.version = digits.unwrap_or_default().parse().unwrap_or(0);
                    }
                    _ => {}
                },
                // They can come at any time, also between two statements.
                Some(Message::NotificationResponse(body)) => {
                    let channel = body.channel().unwrap_or_default();
                    let message = body.message().unwrap_or_default();
                    self.notices.push(notice(
                        "NOTIFY",
                        format!("notification on channel {channel}: {message}"),
                    ));
                }
                Some(Message::ReadyForQuery(body)) => {
                    self.state = match body.status() {
                        b'T' => TransactionState::Open,
                        b'E' => TransactionState::Failed,
                        _ => TransactionState::Idle,
                    };
                    return Ok(Some(Message::ReadyForQuery(body)));
                }
                Some(Message::ErrorResponse(body)) => {
                    let report = Report::read(body.fields());
                    if self.signed_in && report.is_fatal() {
                        self.lost = true;
                        let error = report.into_error();
                        return Err(Error {
                            kind: ErrorKind::Lost,
                            message: format!(
                                "the database ended the connection: {}",
                                error.message
                            ),
                            position: None,
                            ..error
                        });
                    }
                    return Ok(Some(Message::ErrorResponse(body)));
                }
                message => return Ok(message),
            }
        }
    }

    pub fn broken(&mut self, reason: &str) -> Error {
        self.lost = true;
        Error::new(
            ErrorKind::Lost,
            format!("the connection to the database broke: {reason}"),
        )
    }

    /// Runs statements of the driver one after the other, without waiting in between. Each is a
    /// message of its own, so an error in one doesn't keep the next from running. Returns the
    /// rows of all, or the first error.
    pub async fn simple(&mut self, statements: &[&str]) -> Result<Vec<TextRow>, Error> {
        for statement in statements {
            frontend::query(statement, &mut self.output).map_err(|error| unsendable(&error))?;
        }
        self.send().await?;
        self.answers(statements.len()).await
    }

    /// From here to the end of the transaction, names without a schema mean objects of the
    /// server. Otherwise anybody who may create a function or operator could have it run by
    /// whoever loads the catalog: one that fits better, or whose schema comes first in the
    /// search path, is taken instead of the one that was meant.
    pub async fn use_safe_path(&mut self) -> Result<(), Error> {
        self.simple(&["set local search_path = pg_catalog, pg_temp"])
            .await?;
        self.safe_path = true;
        Ok(())
    }

    /// The path of the user counts again.
    pub fn leave_safe_path(&mut self) {
        self.safe_path = false;
    }

    /// Runs one query of the driver with texts for `$1` and so on. Only after `use_safe_path`.
    pub async fn query(&mut self, sql: &str, values: &[&str]) -> Result<Vec<TextRow>, Error> {
        self.check_path()?;
        self.query_on_any_path(sql, values).await
    }

    /// The same, but nothing when this user may not read something that the query needs. The
    /// transaction goes on in any case.
    pub async fn query_if_allowed(
        &mut self,
        sql: &str,
        values: &[&str],
    ) -> Result<Option<Vec<TextRow>>, Error> {
        self.check_path()?;
        self.query_if_allowed_on_any_path(sql, values).await
    }

    fn check_path(&self) -> Result<(), Error> {
        if self.safe_path {
            return Ok(());
        }
        Err(Error::new(
            ErrorKind::Internal,
            "a query of the driver would have run with the search path of the user",
        ))
    }

    /// Every name in the query has to come with its schema: functions, types and also
    /// operators, as `operator(pg_catalog.=)`. `in`, `case x when`, `nullif` and `between` use
    /// operators too, so they must not occur. Such queries belong into `names.rs`, where a test
    /// looks for mistakes.
    pub async fn query_on_any_path(
        &mut self,
        sql: &str,
        values: &[&str],
    ) -> Result<Vec<TextRow>, Error> {
        self.write_query(sql, values)?;
        self.send().await?;
        self.answers(1).await
    }

    /// See `query_if_allowed` and `query_on_any_path`.
    pub async fn query_if_allowed_on_any_path(
        &mut self,
        sql: &str,
        values: &[&str],
    ) -> Result<Option<Vec<TextRow>>, Error> {
        let forbidden = |error: &Error| error.code.as_deref() == Some("42501");
        if self.state != TransactionState::Open {
            return match self.query_on_any_path(sql, values).await {
                Err(error) if forbidden(&error) => Ok(None),
                result => result.map(Some),
            };
        }
        let simple = |sql, output: &mut BytesMut| {
            frontend::query(sql, output).map_err(|error| unsendable(&error))
        };
        simple("savepoint querent_part", &mut self.output)?;
        self.write_query(sql, values)?;
        simple("release savepoint querent_part", &mut self.output)?;
        self.send().await?;
        let begun = self.answers(1).await;
        let rows = self.answers(1).await;
        let released = self.answers(1).await;
        begun?;
        match rows {
            Err(error) if forbidden(&error) => {
                self.simple(&[
                    "rollback to savepoint querent_part",
                    "release savepoint querent_part",
                ])
                .await?;
                Ok(None)
            }
            rows => {
                let rows = rows?;
                released?;
                Ok(Some(rows))
            }
        }
    }

    fn write_query(&mut self, sql: &str, values: &[&str]) -> Result<(), Error> {
        self.write_statement(sql, values)?;
        frontend::execute("", 0, &mut self.output).map_err(|error| unsendable(&error))?;
        frontend::sync(&mut self.output);
        Ok(())
    }

    /// Writes the messages that parse a statement and make it ready to run, with text results.
    pub fn write_statement(&mut self, sql: &str, values: &[&str]) -> Result<(), Error> {
        let written = frontend::parse("", sql, [], &mut self.output).and_then(|()| {
            frontend::bind(
                "",
                "",
                [],
                values,
                |value, buffer| {
                    buffer.extend_from_slice(value.as_bytes());
                    Ok(IsNull::No)
                },
                [],
                &mut self.output,
            )
            .map_err(|_| std::io::Error::other("a value is too long"))
        });
        written.map_err(|error| {
            self.output.clear();
            unsendable(&error)
        })
    }

    async fn answers(&mut self, mut count: usize) -> Result<Vec<TextRow>, Error> {
        let mut rows = Vec::new();
        let mut failure = None;
        while count > 0 {
            match self.receive().await? {
                Message::DataRow(row) => {
                    rows.push(self.text_row(&row)?);
                }
                Message::ErrorResponse(body) if failure.is_none() => {
                    failure = Some(Error {
                        // It would point into a text that nobody else knows.
                        position: None,
                        ..Report::read(body.fields()).into_error()
                    });
                }
                Message::ReadyForQuery(_) => count -= 1,
                _ => {}
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(rows),
        }
    }

    fn text_row(&mut self, row: &DataRowBody) -> Result<TextRow, Error> {
        let mut garbled = false;
        let texts = row
            .ranges()
            .map(|range| {
                Ok(range.map(|range| decode(&row.buffer()[range], &mut garbled).into_owned()))
            })
            .collect()
            .map_err(|error| {
                self.lost = true;
                unreadable(&error)
            });
        self.garbled |= garbled;
        texts
    }

    /// Says goodbye and waits until the server has ended its side, and with it the transaction.
    pub async fn close(&mut self) {
        self.output.clear();
        frontend::terminate(&mut self.output);
        if self.send().await.is_ok() {
            while self.receive().await.is_ok() {}
        }
    }
}

/// Notes when something isn't UTF-8. The server checks what it sends, also from databases that can
/// hold any bytes, so this happens only while a statement has changed the encoding.
pub fn decode<'a>(bytes: &'a [u8], garbled: &mut bool) -> Cow<'a, str> {
    let text = String::from_utf8_lossy(bytes);
    // Valid texts are only borrowed.
    *garbled |= matches!(text, Cow::Owned(_));
    text
}

/// A text that doesn't fit into a message.
pub fn unsendable(error: &std::io::Error) -> Error {
    Error::new(
        ErrorKind::Statement,
        format!("the statement can't be sent, so nothing was run: {error}"),
    )
}

pub fn unreadable(error: &std::io::Error) -> Error {
    Error::new(
        ErrorKind::Internal,
        format!("an answer of the database can't be read: {error}"),
    )
}

pub fn notice(severity: &str, message: impl Into<String>) -> Notice {
    Notice {
        severity: severity.to_owned(),
        code: None,
        message: message.into(),
        detail: None,
        hint: None,
    }
}
