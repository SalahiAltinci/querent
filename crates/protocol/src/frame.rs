//! Cuts a stream of bytes into messages: `Content-Length: 12\r\n\r\n` and then 12 bytes.

use std::{fmt, ops::Deref};

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt};
use zeroize::{Zeroize, Zeroizing};

pub const MAX_MESSAGE: usize = 64 * 1024 * 1024;

const MAX_HEADER: usize = 4096;
const SEPARATOR: &[u8] = b"\r\n\r\n";
const READ: usize = 64 * 1024;

/// One message. It may carry the passphrase, so its memory is wiped and it doesn't print.
#[derive(Default)]
pub struct Frame(Zeroizing<Vec<u8>>);

impl Deref for Frame {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Frame({} bytes)", self.0.len())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("the connection broke: {0}")]
    Io(#[from] std::io::Error),
    #[error("the connection ended in the middle of a message")]
    Incomplete,
    #[error("this is not a message with a Content-Length header")]
    Garbage,
    #[error("a message of {0} bytes is over the limit of {MAX_MESSAGE} bytes")]
    TooLarge(usize),
}

pub struct FrameReader<R> {
    input: R,
    /// Bytes that have arrived and don't belong to a finished message.
    buffer: Zeroizing<Vec<u8>>,
    /// Once known, the length of the header and of the message after it.
    lengths: Option<(usize, usize)>,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub fn new(input: R) -> Self {
        Self {
            input,
            buffer: Zeroizing::default(),
            lengths: None,
        }
    }

    /// The next message, or `None` when the other side has closed the connection between two
    /// messages. After an error there is no way to find the next message. Dropping the future
    /// loses nothing.
    pub async fn next(&mut self) -> Result<Option<Frame>, FrameError> {
        loop {
            if let Some(frame) = self.take()? {
                return Ok(Some(frame));
            }
            // Grows with what really arrives, not with what a header promises.
            self.buffer.reserve(READ);
            if self.input.read_buf(&mut *self.buffer).await? == 0 {
                return if self.buffer.is_empty() {
                    Ok(None)
                } else {
                    Err(FrameError::Incomplete)
                };
            }
        }
    }

    fn take(&mut self) -> Result<Option<Frame>, FrameError> {
        let (header, length) = match self.lengths {
            Some(lengths) => lengths,
            None => {
                let start = &self.buffer[..self.buffer.len().min(MAX_HEADER)];
                let Some(end) = start
                    .windows(SEPARATOR.len())
                    .position(|bytes| bytes == SEPARATOR)
                else {
                    // Without this, a peer that talks something else would wait forever.
                    if start.len() == MAX_HEADER || !could_be_header(start) {
                        return Err(FrameError::Garbage);
                    }
                    return Ok(None);
                };
                let length = content_length(&start[..end]).ok_or(FrameError::Garbage)?;
                if length > MAX_MESSAGE {
                    return Err(FrameError::TooLarge(length));
                }
                *self.lengths.insert((end + SEPARATOR.len(), length))
            }
        };
        let end = header + length;
        if self.buffer.len() < end {
            return Ok(None);
        }
        let frame = Frame(Zeroizing::new(self.buffer[header..end].to_vec()));
        let rest = self.buffer.len() - end;
        self.buffer.copy_within(end.., 0);
        self.buffer[rest..].zeroize();
        self.buffer.truncate(rest);
        self.lengths = None;
        Ok(Some(frame))
    }
}

/// Headers are lines of the form `Name: value`, so the first line must begin with a name.
fn could_be_header(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .take_while(|byte| **byte != b':')
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

fn content_length(header: &[u8]) -> Option<usize> {
    let header = std::str::from_utf8(header).ok()?;
    header.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().ok())?
    })
}

/// A message with its header, ready to be sent.
pub fn encode(message: &impl Serialize) -> Result<Frame, FrameError> {
    // Most messages fit, so that no copy of them stays behind when the buffer grows.
    let mut body = Zeroizing::new(Vec::with_capacity(1024));
    serde_json::to_writer(&mut *body, message).map_err(std::io::Error::from)?;
    if body.len() > MAX_MESSAGE {
        return Err(FrameError::TooLarge(body.len()));
    }
    let mut frame = Zeroizing::new(Vec::with_capacity(body.len() + 32));
    frame.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    frame.extend_from_slice(&body);
    Ok(Frame(frame))
}

#[cfg(test)]
mod tests {
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };

    use tokio::io::ReadBuf;

    use super::*;

    /// Hands out its content in pieces of the given size.
    struct Pieces(Vec<u8>, usize);

    impl AsyncRead for Pieces {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let length = self.1.min(self.0.len()).min(buffer.remaining());
            let rest = self.0.split_off(length);
            buffer.put_slice(&self.0);
            self.0 = rest;
            Poll::Ready(Ok(()))
        }
    }

    async fn read(bytes: &[u8], size: usize) -> (Vec<String>, Option<FrameError>) {
        let mut reader = FrameReader::new(Pieces(bytes.to_vec(), size));
        let mut frames = Vec::new();
        loop {
            match reader.next().await {
                Ok(Some(frame)) => frames.push(String::from_utf8(frame.to_vec()).unwrap()),
                Ok(None) => return (frames, None),
                Err(error) => return (frames, Some(error)),
            }
        }
    }

    #[tokio::test]
    async fn messages_survive_any_split_of_the_stream() {
        let long = "ü".repeat(100_000);
        let mut bytes = Vec::new();
        for text in ["", "first", &long, "last"] {
            bytes.extend_from_slice(&encode(&text).unwrap());
        }
        bytes.extend_from_slice(
            b"content-type: application/json; charset=utf-8\r\nCONTENT-LENGTH:2\r\n\r\n{}",
        );
        for size in [1, 2, 7, 1000, usize::MAX] {
            let (frames, error) = read(&bytes, size).await;
            assert!(error.is_none(), "{error:?}");
            assert_eq!(frames.len(), 5);
            assert_eq!(frames[1], "\"first\"");
            assert_eq!(frames[2], format!("\"{long}\""));
            assert_eq!(frames[4], "{}");
        }
    }

    #[tokio::test]
    async fn a_peer_that_talks_something_else_is_an_error() {
        for bytes in [
            &b"GET / HTTP/1.1\r\n"[..],
            b"\x16\x03\x01",
            b"{\"jsonrpc\"",
            b"Content-Length: many\r\n\r\n",
            b"Content-Length: -1\r\n\r\n",
            b"Content-Type: text\r\n\r\n",
            b"\r\n\r\n",
            &[b'a'; MAX_HEADER + 1],
        ] {
            let (frames, error) = read(bytes, 1).await;
            assert!(frames.is_empty());
            assert!(matches!(error, Some(FrameError::Garbage)), "{error:?}");
        }
    }

    #[tokio::test]
    async fn a_message_over_the_limit_is_refused_before_it_arrives() {
        let header = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE + 1);
        let (_, error) = read(header.as_bytes(), 1).await;
        assert!(matches!(error, Some(FrameError::TooLarge(_))), "{error:?}");
        let error = encode(&"a".repeat(MAX_MESSAGE)).unwrap_err();
        assert!(matches!(error, FrameError::TooLarge(_)), "{error:?}");
    }

    #[test]
    fn a_frame_does_not_print_what_it_carries() {
        let frame = encode(&"hunter2").unwrap();
        assert_eq!(
            format!("{frame:?} {frame:#?}"),
            "Frame(30 bytes) Frame(30 bytes)"
        );
    }

    #[tokio::test]
    async fn a_connection_that_ends_early_is_an_error() {
        for bytes in [&b"Content-Le"[..], b"Content-Length: 5\r\n\r\nab"] {
            let (_, error) = read(bytes, 3).await;
            assert!(matches!(error, Some(FrameError::Incomplete)), "{error:?}");
        }
    }
}
