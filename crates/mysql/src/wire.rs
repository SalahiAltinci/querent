//! The packets of the protocol: framing, the answers that end a command, and the queries of the
//! driver itself.

use querent_core::{Error, ErrorKind};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufStream};

use crate::error::server_error;

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// A packet of this length is continued in the next one.
const FULL: usize = 0xff_ffff;
/// More than a server sends by default in one value (`max_allowed_packet`), and little enough
/// that nobody can use up the memory with a single one.
const LARGEST: usize = 256 * 1024 * 1024;

pub const QUIT: u8 = 0x01;
pub const INIT_DB: u8 = 0x02;
pub const QUERY: u8 = 0x03;
pub const PING: u8 = 0x0e;
pub const RESET_CONNECTION: u8 = 0x1f;

pub const IN_TRANSACTION: u16 = 0x0001;
pub const MORE_RESULTS: u16 = 0x0008;
const STATE_CHANGED: u16 = 0x4000;
pub const IN_READ_ONLY_TRANSACTION: u16 = 0x2000;

pub struct Wire {
    stream: BufStream<Box<dyn Io>>,
    sequence: u8,
    /// From the last answer that had them. An error has none.
    pub status: u16,
    /// An answer has said that the session has changed, such as a variable. Stays until it is
    /// taken back.
    pub changed: bool,
    /// The connection is unusable.
    pub lost: bool,
    pub mariadb: bool,
    /// As in `8.4.1`, without what MariaDB puts around it.
    pub version: String,
    pub connection_id: u32,
}

/// The answer to a command that has no rows.
#[derive(Debug, Default, Clone, Copy)]
pub struct Done {
    pub affected: u64,
    pub status: u16,
    pub warnings: u16,
}

pub type TextRow = Vec<Option<String>>;

impl Wire {
    pub fn new(stream: Box<dyn Io>) -> Self {
        Self {
            stream: BufStream::new(stream),
            sequence: 0,
            status: 0,
            changed: false,
            lost: false,
            mariadb: false,
            version: String::new(),
            connection_id: 0,
        }
    }

    pub fn into_stream(self) -> Box<dyn Io> {
        self.stream.into_inner()
    }

    /// Keeps the numbering of packets when the stream changes to TLS.
    pub fn sequence(&self) -> u8 {
        self.sequence
    }

    pub fn set_sequence(&mut self, sequence: u8) {
        self.sequence = sequence;
    }

    fn broken(&mut self, error: &std::io::Error) -> Error {
        self.lost = true;
        Error::new(
            ErrorKind::Lost,
            format!("the connection to the database broke: {error}"),
        )
    }

    pub fn garbage(&mut self) -> Error {
        self.lost = true;
        Error::new(
            ErrorKind::Lost,
            "the server has sent something that isn't part of the protocol",
        )
    }

    pub async fn read(&mut self) -> Result<Vec<u8>, Error> {
        let mut packet = Vec::new();
        loop {
            let mut header = [0; 4];
            if let Err(error) = self.stream.read_exact(&mut header).await {
                return Err(self.broken(&error));
            }
            let length = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
            self.sequence = header[3].wrapping_add(1);
            if packet.len() + length > LARGEST {
                self.lost = true;
                return Err(Error::new(
                    ErrorKind::Lost,
                    "the server has sent a row of more than 256 MB, so its connection was given up",
                ));
            }
            // Grows with what arrives, not with what the header promises.
            let read = (&mut self.stream)
                .take(length as u64)
                .read_to_end(&mut packet)
                .await;
            match read {
                Ok(read) if read == length => {}
                Ok(_) => {
                    let end = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
                    return Err(self.broken(&end));
                }
                Err(error) => return Err(self.broken(&error)),
            }
            if length < FULL {
                return Ok(packet);
            }
        }
    }

    pub async fn write(&mut self, payload: &[u8]) -> Result<(), Error> {
        let mut rest = payload;
        loop {
            let (part, after) = rest.split_at(rest.len().min(FULL));
            let length = (part.len() as u32).to_le_bytes();
            let header = [length[0], length[1], length[2], self.sequence];
            self.sequence = self.sequence.wrapping_add(1);
            let sent = async {
                self.stream.write_all(&header).await?;
                self.stream.write_all(part).await
            };
            if let Err(error) = sent.await {
                return Err(self.broken(&error));
            }
            rest = after;
            // A full part is followed by another one, which can be empty.
            if part.len() < FULL {
                break;
            }
        }
        match self.stream.flush().await {
            Ok(()) => Ok(()),
            Err(error) => Err(self.broken(&error)),
        }
    }

    pub async fn command(&mut self, command: u8, argument: &[u8]) -> Result<(), Error> {
        if self.lost {
            return Err(Error::new(ErrorKind::Lost, "the connection is closed"));
        }
        self.sequence = 0;
        let mut packet = Vec::with_capacity(argument.len() + 1);
        packet.push(command);
        packet.extend_from_slice(argument);
        self.write(&packet).await
    }

    /// The answer that has no rows: OK, or an error.
    pub async fn done(&mut self) -> Result<Done, Error> {
        let packet = self.read().await?;
        match packet.first() {
            Some(0x00 | 0xfe) => self.ok(&packet),
            Some(0xff) => Err(server_error(&packet)),
            _ => Err(self.garbage()),
        }
    }

    pub fn ok(&mut self, packet: &[u8]) -> Result<Done, Error> {
        let mut reader = Reader::new(packet.get(1..).unwrap_or_default());
        let parsed = (|| {
            let affected = reader.number()?;
            reader.number()?;
            let status = reader.u16()?;
            let warnings = reader.u16()?;
            Some(Done {
                affected,
                status,
                warnings,
            })
        })();
        match parsed {
            Some(done) => {
                self.status = done.status;
                self.changed |= done.status & STATE_CHANGED != 0;
                Ok(done)
            }
            None => Err(self.garbage()),
        }
    }

    /// A command of the driver that has no rows.
    pub async fn simple(&mut self, command: u8, argument: &[u8]) -> Result<Done, Error> {
        self.command(command, argument).await?;
        self.done().await
    }

    pub async fn execute(&mut self, sql: &str) -> Result<Done, Error> {
        self.simple(QUERY, sql.as_bytes()).await
    }

    /// A query of the driver itself, whose result is small enough to keep.
    pub async fn query(&mut self, sql: &str) -> Result<Vec<TextRow>, Error> {
        self.command(QUERY, sql.as_bytes()).await?;
        let first = self.read().await?;
        match first.first() {
            Some(0x00) => {
                self.ok(&first)?;
                return Ok(Vec::new());
            }
            Some(0xff) => return Err(server_error(&first)),
            // Nothing that the driver asks can make the server ask for a file.
            Some(0xfb) | None => return Err(self.garbage()),
            _ => {}
        }
        let Some(columns) = Reader::new(&first).number().filter(|&n| n <= 4_096) else {
            return Err(self.garbage());
        };
        for _ in 0..columns {
            self.read().await?;
        }
        let mut rows = Vec::new();
        loop {
            let packet = self.read().await?;
            match packet.first() {
                Some(0xff) => return Err(server_error(&packet)),
                Some(0xfe) if packet.len() < FULL => {
                    self.ok(&packet)?;
                    return Ok(rows);
                }
                _ => {}
            }
            let mut reader = Reader::new(&packet);
            let mut row = Vec::with_capacity(columns as usize);
            for _ in 0..columns {
                match reader.value() {
                    Some(value) => {
                        row.push(value.map(|v| String::from_utf8_lossy(v).into_owned()));
                    }
                    None => return Err(self.garbage()),
                }
            }
            rows.push(row);
        }
    }

    pub async fn close(&mut self) {
        let _ = self.command(QUIT, &[]).await;
        let _ = self.stream.shutdown().await;
    }
}

/// Reads the fields of a packet. `None` means that it is too short.
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(packet: &'a [u8]) -> Self {
        Self { rest: packet }
    }

    pub fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let (first, rest) = self.rest.split_at_checked(length)?;
        self.rest = rest;
        Some(first)
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Option<u32> {
        let b = self.bytes(4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Up to the next zero byte, which is skipped.
    pub fn text(&mut self) -> Option<&'a [u8]> {
        let end = self.rest.iter().position(|&b| b == 0)?;
        let text = self.bytes(end)?;
        self.bytes(1)?;
        Some(text)
    }

    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.rest)
    }

    /// A length-encoded integer. NULL, which only rows have, is not one.
    pub fn number(&mut self) -> Option<u64> {
        let first = self.u8()?;
        let length = match first {
            0..=0xfa => return Some(u64::from(first)),
            0xfc => 2,
            0xfd => 3,
            0xfe => 8,
            _ => return None,
        };
        let mut value = [0; 8];
        value[..length].copy_from_slice(self.bytes(length)?);
        Some(u64::from_le_bytes(value))
    }

    /// A length-encoded string.
    pub fn string(&mut self) -> Option<&'a [u8]> {
        let length = usize::try_from(self.number()?).ok()?;
        self.bytes(length)
    }

    /// A value in a row, which can be NULL.
    pub fn value(&mut self) -> Option<Option<&'a [u8]>> {
        if self.rest.first() == Some(&0xfb) {
            self.bytes(1)?;
            return Some(None);
        }
        self.string().map(Some)
    }
}
