//! One connection, packet by packet, and the way to interrupt what it is doing.
//!
//! The driver sends a request and reads the answer, message by message. To cancel, another task
//! puts a small packet with a marker between the two, on the same connection. The server looks
//! for it while it works, ends the statement, and asks for a reset: both sides then drop what
//! was under way, and the server sends the error that it would have sent otherwise.
//!
//! The way packets and requests look was learnt from `oracledb`, see `THIRD_PARTY.md`.

use std::{
    io,
    os::fd::{AsRawFd, OwnedFd},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use bytes::{Buf, BytesMut};
use querent_core::{Cancel, Error, ErrorKind};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf, split},
    sync::Mutex as AsyncMutex,
    time::timeout,
};

use crate::buffer::{Bad, Read, Reader};

/// How long a request to cancel may wait until it is on its way.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest packet that both sides could agree on.
const MOST_PACKET: usize = 2 * 1024 * 1024 + 1024;
/// One message, such as a row. Its values can't be cut before they are here.
const MOST_MESSAGE: usize = 256 * 1024 * 1024;
/// Before anybody has signed in, a stranger could be at the other end.
const MOST_FROM_STRANGERS: usize = 64 * 1024;

pub const CONNECT: u8 = 1;
pub const ACCEPT: u8 = 2;
pub const REFUSE: u8 = 4;
pub const REDIRECT: u8 = 5;
pub const DATA: u8 = 6;
pub const RESEND: u8 = 11;
const MARKER: u8 = 12;
const CONTROL: u8 = 14;

const NO_URGENT: [u8; 2] = [0, 9];

const RESET: u8 = 2;
const INTERRUPT: u8 = 3;

/// The connection ends here.
const FLAG_EOF: u16 = 0x0040;
/// The answer ends here.
const FLAG_END: u16 = 0x2000;

const MESSAGE_RENEGOTIATE: u8 = 28;
pub const MESSAGE_END: u8 = 29;

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

#[derive(Debug)]
pub struct Packet {
    pub kind: u8,
    pub flags: u8,
    data_flags: u16,
    pub body: BytesMut,
}

impl Packet {
    fn marker(&self) -> Option<u8> {
        (self.kind == MARKER).then(|| self.body.get(2).copied().unwrap_or(INTERRUPT))
    }

    /// `begins_message`: nothing of a message is still waiting for its rest. Otherwise the first
    /// byte is any byte of a value, and says nothing.
    fn ends_answer(&self, begins_message: bool) -> bool {
        self.data_flags & (FLAG_END | FLAG_EOF) != 0
            || begins_message
                && (self.body[..] == [MESSAGE_END]
                    || (self.body.len() > 1 && self.body[0] == MESSAGE_RENEGOTIATE))
    }
}

/// How packets are cut. The first ones, up to the consent of the server, have short lengths.
#[derive(Debug, Clone, Copy)]
pub struct Framing {
    pub wide: bool,
    pub largest: usize,
}

/// Cuts `body` into packets.
pub fn write_packets(output: &mut Vec<u8>, framing: Framing, kind: u8, flags: u8, body: &[u8]) {
    let header = if kind == DATA { 10 } else { 8 };
    let mut rest = body;
    loop {
        let (now, later) = rest.split_at(rest.len().min(framing.largest - header));
        let length = now.len() + header;
        if framing.wide {
            output.extend((length as u32).to_be_bytes());
        } else {
            output.extend((length as u16).to_be_bytes());
            output.extend([0, 0]);
        }
        output.extend([kind, flags, 0, 0]);
        if kind == DATA {
            output.extend([0, 0]);
        }
        output.extend(now);
        rest = later;
        if rest.is_empty() {
            return;
        }
    }
}

/// The next packet, once all of it is in `input`.
fn cut_packet(input: &mut BytesMut, framing: Framing) -> Result<Option<Packet>, &'static str> {
    let Some(header) = input.get(..8) else {
        return Ok(None);
    };
    let length = if framing.wide {
        u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize
    } else {
        usize::from(u16::from_be_bytes([header[0], header[1]]))
    };
    let (kind, flags) = (header[4], header[5]);
    // Somebody else's greeting could look like a long packet, and nobody would send the rest.
    let is_known = matches!(kind, ACCEPT | REFUSE | REDIRECT | DATA | RESEND);
    if !framing.wide && (header[2..4] != [0, 0] || !is_known) {
        return Err("this is not the protocol of Oracle");
    }
    let start = if kind == DATA { 10 } else { 8 };
    if length < start || length > MOST_PACKET {
        return Err("a packet has an impossible length");
    }
    if input.len() < length {
        input.reserve(length - input.len());
        return Ok(None);
    }
    let mut body = input.split_to(length);
    let data_flags = if kind == DATA {
        u16::from_be_bytes([body[8], body[9]])
    } else {
        0
    };
    body.advance(start);
    Ok(Some(Packet {
        kind,
        flags,
        data_flags,
        body,
    }))
}

/// Reads one packet. Nothing is lost when the future is dropped.
pub async fn read_packet(
    stream: &mut (impl AsyncRead + Unpin),
    input: &mut BytesMut,
    framing: Framing,
) -> Result<Packet, String> {
    loop {
        if let Some(packet) = cut_packet(input, framing)? {
            return Ok(packet);
        }
        match stream.read_buf(input).await {
            Ok(0) => return Err("the server has closed it".to_owned()),
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
}

#[derive(Default)]
struct Call {
    /// The driver is running something that may be cancelled. This spans several requests.
    cancellable: bool,
    /// Somebody wants it to end.
    wanted: bool,
    /// The server is working on a request.
    waiting: bool,
    /// The server has been told, or has itself begun a reset.
    interrupted: bool,
    /// Which statement is running, so that a late request to cancel one doesn't hit the next.
    number: u64,
    /// A request to cancel is being written. If this stays, somebody gave up halfway, and the
    /// server would take the next request for the rest of it.
    writing: bool,
}

/// A way past everything that is under way on the same connection: TCP can mark a byte as urgent,
/// and the server gets a signal for it. This also ends a statement that only waits, such as for
/// a lock, while the server looks for ordinary markers only between two steps of its work.
pub struct Urgent(pub OwnedFd);

impl Urgent {
    fn send(&self) -> io::Result<()> {
        let byte = *b"!";
        // SAFETY: the descriptor is open as long as `self` lives, and the pointer and length
        // are those of `byte`.
        let sent = unsafe {
            libc::send(
                self.0.as_raw_fd(),
                byte.as_ptr().cast(),
                byte.len(),
                libc::MSG_OOB,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// What the session and requests to cancel it share.
struct Line {
    urgent: Mutex<Option<Urgent>>,
    writer: AsyncMutex<WriteHalf<Box<dyn Stream>>>,
    call: Mutex<Call>,
    framing: Framing,
}

impl Line {
    fn call<T>(&self, work: impl FnOnce(&mut Call) -> T) -> T {
        work(&mut self.call.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// False when there is no such way.
    fn send_urgent(&self) -> io::Result<bool> {
        let urgent = self.urgent.lock().unwrap_or_else(PoisonError::into_inner);
        match &*urgent {
            Some(urgent) => urgent.send().map(|()| true),
            None => Ok(false),
        }
    }

    /// Writes packets of the session. `then` happens before anybody else can write.
    async fn write(&self, packets: &[u8], then: impl FnOnce(&mut Call)) -> io::Result<()> {
        let mut writer = self.writer.lock().await;
        if self.call(|call| call.writing) {
            return Err(io::Error::other("a request to cancel was cut off"));
        }
        let written = match writer.write_all(packets).await {
            Ok(()) => writer.flush().await,
            error => error,
        };
        self.call(then);
        written
    }

    fn marker(&self, kind: u8) -> Vec<u8> {
        let mut packet = Vec::new();
        write_packets(&mut packet, self.framing, MARKER, 0, &[1, 0, kind]);
        packet
    }
}

pub struct Canceler(Arc<Line>);

impl Canceler {
    /// From here until `end`, a request to cancel counts.
    pub fn begin(&self) {
        self.0.call(|call| {
            call.cancellable = true;
            call.wanted = false;
            call.number += 1;
        });
    }

    /// The statement begins again after all.
    pub fn go_on(&self) {
        self.0.call(|call| call.cancellable = true);
    }

    /// The driver's own work after a statement must not be cancelled.
    pub fn end(&self) {
        self.0.call(|call| call.cancellable = false);
    }
}

#[async_trait]
impl Cancel for Canceler {
    async fn cancel(&self) -> Result<(), Error> {
        let number = self.0.call(|call| call.number);
        let interrupt = async {
            // Holding this keeps the marker out of the middle of a request, and also keeps the
            // next request from starting before the marker is gone.
            let mut writer = self.0.writer.lock().await;
            let tell = self.0.call(|call| {
                if !call.cancellable || call.number != number {
                    return false;
                }
                call.wanted = true;
                call.waiting && !std::mem::replace(&mut call.interrupted, true)
            });
            if tell && !self.0.send_urgent()? {
                self.0.call(|call| call.writing = true);
                writer.write_all(&self.0.marker(INTERRUPT)).await?;
                self.0.call(|call| call.writing = false);
                writer.flush().await?;
            }
            Ok::<_, io::Error>(())
        };
        let problem = |reason: String| {
            Error::new(
                ErrorKind::Unreachable,
                format!("the request to cancel could not be sent: {reason}"),
            )
        };
        match timeout(CANCEL_TIMEOUT, interrupt).await {
            Ok(result) => result.map_err(|error| problem(error.to_string())),
            Err(_) => Err(problem("the connection is stuck".to_owned())),
        }
    }
}

pub struct Wire {
    reader: ReadHalf<Box<dyn Stream>>,
    input: BytesMut,
    line: Arc<Line>,
    /// What has arrived of the answer and wasn't read yet.
    answer: BytesMut,
    /// All of the answer is here. Only newer servers say so.
    answer_ended: bool,
    /// The server has reset the connection in this answer.
    was_reset: bool,
    pub lost: bool,
    /// The server marks the end of its answers. Before version 23 the last message tells it.
    pub marks_end: bool,
    /// Which fields the messages have. Each version of the server has added some.
    pub fields: u8,
    /// In which the database stores its texts.
    pub charset: u16,
    most: usize,
}

impl Wire {
    pub fn new(stream: Box<dyn Stream>, input: BytesMut, framing: Framing) -> Self {
        let (reader, writer) = split(stream);
        Self {
            reader,
            input,
            line: Arc::new(Line {
                urgent: Mutex::default(),
                writer: AsyncMutex::new(writer),
                call: Mutex::default(),
                framing,
            }),
            answer: BytesMut::new(),
            answer_ended: false,
            was_reset: false,
            lost: false,
            marks_end: false,
            fields: 0,
            charset: 0,
            most: MOST_FROM_STRANGERS,
        }
    }

    /// Lets requests to cancel overtake everything else. The server wants to see first that such
    /// a byte arrives, and tells when it doesn't.
    pub async fn use_urgent(&mut self, urgent: Urgent) -> Result<(), Error> {
        let sent = match urgent.send() {
            Ok(()) => self.line.write(&self.line.marker(RESET), |_| {}).await,
            error => error,
        };
        sent.map_err(|error| self.broken(&error.to_string()))?;
        *self.urgent() = Some(urgent);
        Ok(())
    }

    fn urgent(&self) -> std::sync::MutexGuard<'_, Option<Urgent>> {
        self.line
            .urgent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on, messages may be long.
    pub fn trust(&mut self) {
        self.most = MOST_MESSAGE;
    }

    pub fn canceler(&self) -> Canceler {
        Canceler(Arc::clone(&self.line))
    }

    /// Somebody has asked for the end of what is running, maybe between two requests.
    pub fn is_cancel_wanted(&self) -> bool {
        self.line.call(|call| call.cancellable && call.wanted)
    }

    /// Sends a request. The answer must be read to its end before the next one.
    pub async fn send(&mut self, body: &[u8]) -> Result<(), Error> {
        let mut packets = Vec::with_capacity(body.len() + 64);
        write_packets(&mut packets, self.line.framing, DATA, 0, body);
        self.answer.clear();
        self.answer_ended = false;
        self.was_reset = false;
        let sent = self.line.write(&packets, |call| {
            call.waiting = true;
            call.interrupted = false;
        });
        let sent = sent.await;
        sent.map_err(|error| self.broken(&error.to_string()))
    }

    /// Sends something in the middle of an answer.
    pub async fn go_on(&mut self, body: &[u8]) -> Result<(), Error> {
        let mut packets = Vec::new();
        write_packets(&mut packets, self.line.framing, DATA, 0, body);
        self.answer.clear();
        self.answer_ended = false;
        let sent = self.line.write(&packets, |_| {}).await;
        sent.map_err(|error| self.broken(&error.to_string()))
    }

    /// Reads one message of the answer. `parse` may be called several times for it, each time
    /// from the beginning.
    pub async fn message<T>(
        &mut self,
        mut parse: impl FnMut(&mut Reader<'_>) -> Read<T>,
    ) -> Result<T, Error> {
        loop {
            let mut reader = Reader::new(&self.answer);
            let parsed = if reader.is_empty() {
                Err(Bad::Short)
            } else {
                parse(&mut reader)
            };
            match parsed {
                Ok(value) => {
                    let used = reader.position().min(self.answer.len());
                    self.answer.advance(used);
                    return Ok(value);
                }
                Err(Bad::Unknown(what)) => {
                    return Err(self.broken(&format!("the server sent {what}")));
                }
                Err(Bad::Short) if self.answer_ended => {
                    return Err(self.broken("an answer of the server ends too early"));
                }
                Err(Bad::Short) if self.answer.len() > self.most => {
                    return Err(self.broken("a message from the server is too long"));
                }
                Err(Bad::Short) => self.more().await?,
            }
        }
    }

    /// Waits for the next part of the answer.
    async fn more(&mut self) -> Result<(), Error> {
        loop {
            let packet = self.packet().await?;
            if let Some(marker) = packet.marker() {
                return self.reset(marker == RESET).await;
            }
            if packet.kind == DATA {
                self.add(packet);
                return Ok(());
            }
        }
    }

    fn add(&mut self, packet: Packet) {
        self.answer_ended = self.marks_end && packet.ends_answer(self.answer.is_empty());
        if self.answer.is_empty() {
            self.answer = packet.body;
        } else {
            self.answer.extend_from_slice(&packet.body);
        }
    }

    async fn packet(&mut self) -> Result<Packet, Error> {
        loop {
            let framing = self.line.framing;
            let packet = read_packet(&mut self.reader, &mut self.input, framing).await;
            match packet {
                // News about the server, such as that it is going to stop.
                Ok(packet) if packet.kind == CONTROL => {
                    // Something on the way, such as a firewall, has swallowed the urgent byte.
                    if packet.body.get(..2) == Some(&NO_URGENT) {
                        *self.urgent() = None;
                    }
                }
                Ok(packet) if matches!(packet.kind, DATA | MARKER) => return Ok(packet),
                Ok(packet) => {
                    let reason = format!("the server sent a packet of type {}", packet.kind);
                    return Err(self.broken(&reason));
                }
                Err(reason) => return Err(self.broken(&reason)),
            }
        }
    }

    /// The server has dropped the rest of its answer and wants to agree on a new beginning.
    async fn reset(&mut self, mut agreed: bool) -> Result<(), Error> {
        self.was_reset = true;
        // Whoever wants to cancel now doesn't need to tell the server any more.
        self.line.call(|call| call.interrupted = true);
        let sent = self.line.write(&self.line.marker(RESET), |_| {}).await;
        sent.map_err(|error| self.broken(&error.to_string()))?;
        self.answer.clear();
        loop {
            let packet = self.packet().await?;
            match packet.marker() {
                Some(RESET) => agreed = true,
                Some(_) => {}
                None if agreed => {
                    self.add(packet);
                    return Ok(());
                }
                None => {}
            }
        }
    }

    /// Call this after the last message of an answer. True means that a request to cancel has
    /// come too late for this answer, and the server is still going to react to it.
    pub fn end_answer(&mut self) -> bool {
        let interrupted = self.line.call(|call| {
            call.waiting = false;
            std::mem::take(&mut call.interrupted)
        });
        interrupted && !self.was_reset
    }

    /// Says goodbye without waiting for an answer.
    pub async fn hang_up(&mut self) {
        let mut writer = self.line.writer.lock().await;
        let mut packet = Vec::new();
        write_packets(&mut packet, self.line.framing, DATA, 0, &[]);
        // The flags of the only packet there.
        let at = packet.len() - 2;
        packet[at..].copy_from_slice(&FLAG_EOF.to_be_bytes());
        let _ = writer.write_all(&packet).await;
        let _ = writer.shutdown().await;
    }

    pub fn broken(&mut self, reason: &str) -> Error {
        self.lost = true;
        Error::new(
            ErrorKind::Lost,
            format!("the connection to the database broke: {reason}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAMING: Framing = Framing {
        wide: true,
        largest: 30,
    };

    #[test]
    fn a_long_request_is_cut_into_packets() {
        let body: Vec<u8> = (0..45).collect();
        let mut sent = Vec::new();
        write_packets(&mut sent, FRAMING, DATA, 0, &body);
        let mut input = BytesMut::from(&sent[..]);
        let mut received = Vec::new();
        while let Some(packet) = cut_packet(&mut input, FRAMING).unwrap() {
            assert_eq!(packet.kind, DATA);
            assert!(packet.body.len() <= 20);
            received.extend(packet.body);
        }
        assert_eq!(received, body);
        assert!(input.is_empty());
    }

    /// A stream that takes only a few bytes until somebody reads them.
    fn narrow(room: usize) -> (Wire, tokio::io::DuplexStream) {
        let (near, far) = tokio::io::duplex(room);
        let framing = Framing {
            wide: true,
            largest: 8192,
        };
        (Wire::new(Box::new(near), BytesMut::new(), framing), far)
    }

    #[tokio::test]
    async fn a_request_to_cancel_that_waited_too_long_does_not_hit_the_next_statement() {
        let (mut wire, _far) = narrow(1000);
        let canceler = wire.canceler();
        canceler.begin();
        let writer = wire.line.writer.lock().await;
        let mut late = std::pin::pin!(canceler.cancel());
        assert!(timeout(Duration::ZERO, &mut late).await.is_err());
        canceler.end();
        canceler.begin();
        drop(writer);
        late.await.unwrap();
        assert!(!wire.is_cancel_wanted());
        wire.send(b"x").await.unwrap();
        canceler.cancel().await.unwrap();
        assert!(wire.is_cancel_wanted());
    }

    #[tokio::test]
    async fn after_a_request_to_cancel_that_was_cut_off_the_connection_is_lost() {
        let (mut wire, _far) = narrow(20);
        let canceler = wire.canceler();
        canceler.begin();
        // 12 bytes, which leave room for a part of the marker.
        wire.send(b"xy").await.unwrap();
        {
            let mut cut_off = std::pin::pin!(canceler.cancel());
            assert!(timeout(Duration::ZERO, &mut cut_off).await.is_err());
        }
        let error = wire.send(b"z").await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Lost);
    }

    #[tokio::test]
    async fn a_stranger_can_not_fill_the_memory_with_a_message() {
        let (mut wire, mut far) = narrow(1024 * 1024);
        let mut packets = Vec::new();
        write_packets(&mut packets, wire.line.framing, DATA, 0, &[0; 100_000]);
        far.write_all(&packets).await.unwrap();
        // It only gets longer.
        let endless = |_: &mut Reader<'_>| Err::<(), _>(Bad::Short);
        let error = wire.message(endless).await.unwrap_err();
        assert!(error.message.contains("too long"), "{error}");
    }

    #[tokio::test]
    async fn a_value_in_two_packets_can_have_any_byte_at_the_cut() {
        for byte in [MESSAGE_END, MESSAGE_RENEGOTIATE] {
            for rest in [&[byte][..], &[byte, 7]] {
                let (mut wire, mut far) = narrow(1024);
                wire.marks_end = true;
                let mut packets = Vec::new();
                for part in [&[1, 2][..], rest, &[3, 4]] {
                    write_packets(&mut packets, wire.line.framing, DATA, 0, part);
                }
                far.write_all(&packets).await.unwrap();
                let length = 4 + rest.len();
                let whole = wire.message(|reader| reader.take(length).map(<[u8]>::to_vec));
                assert_eq!(whole.await.unwrap(), [&[1, 2], rest, &[3, 4]].concat());
            }
        }
    }

    #[test]
    fn a_packet_with_an_impossible_length_is_refused() {
        for header in [[0, 0, 0, 9, DATA, 0, 0, 0], [255; 8], [0; 8]] {
            let mut input = BytesMut::from(&header[..]);
            assert!(cut_packet(&mut input, FRAMING).is_err());
        }
        let mut input = BytesMut::from(&[0, 0, 0, 12, DATA, 0, 0, 0, 0][..]);
        assert!(matches!(cut_packet(&mut input, FRAMING), Ok(None)));
    }
}
