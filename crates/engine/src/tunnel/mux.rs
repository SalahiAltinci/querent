//! Talks to a running `ssh` over its control socket: adds forwardings, and notices when
//! it is gone. This is what `ssh -O forward` does, described in `PROTOCOL.mux` of OpenSSH. Doing
//! it here means that paths and host names never pass through a command line, and that the socket
//! can be deleted as soon as the engine is connected.

use std::{
    io::{self, ErrorKind},
    path::Path,
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::timeout,
};

use super::{END_TIMEOUT, ssh::end_group};

const HELLO: u32 = 0x0000_0001;
const VERSION: u32 = 4;
const ALIVE_CHECK: u32 = 0x1000_0004;
const OPEN_FORWARD: u32 = 0x1000_0006;
const OK: u32 = 0x8000_0001;
const IS_ALIVE: u32 = 0x8000_0005;

const LOCAL: u32 = 1;
/// Stands in the place of a port and says that the host is the path of a Unix socket.
const UNIX_SOCKET: u32 = -2_i32 as u32;

/// Longer than any answer to these requests.
const MAX_MESSAGE: u32 = 64 * 1024;

pub struct Mux {
    stream: UnixStream,
    /// The process of `ssh`.
    pub process: i32,
    requests: u32,
}

impl Mux {
    pub async fn connect(socket: &Path) -> io::Result<Self> {
        let mut mux = Self {
            stream: UnixStream::connect(socket).await?,
            process: 0,
            requests: 0,
        };
        let hello = mux.receive().await?;
        if numbers(&hello) != Some([HELLO, VERSION]) {
            return Err(unexpected());
        }
        mux.send(&[HELLO, VERSION].map(u32::to_be_bytes).concat())
            .await?;
        let answer = mux.request(ALIVE_CHECK, &[]).await?;
        let process = answer
            .get(8..12)
            .and_then(|bytes| bytes.try_into().ok())
            .and_then(|bytes| i32::try_from(u32::from_be_bytes(bytes)).ok())
            // The numbers up to 1 would mean whole groups of processes for `kill`.
            .filter(|process| *process > 1);
        match (kind(&answer), process) {
            (Some(IS_ALIVE), Some(process)) => mux.process = process,
            _ => return Err(unexpected()),
        }
        Ok(mux)
    }

    /// Lets `ssh` listen at a path and pass every connection on to a port that the machine at the
    /// other end can reach. That machine looks up the host. Without a port, the host is the path of
    /// a Unix socket there.
    pub async fn forward(
        &mut self,
        socket: &Path,
        host: &str,
        port: Option<u16>,
    ) -> io::Result<()> {
        let path = socket.to_str().ok_or_else(unexpected)?;
        let mut body = LOCAL.to_be_bytes().to_vec();
        for (host, port) in [
            (path, UNIX_SOCKET),
            (host, port.map_or(UNIX_SOCKET, u32::from)),
        ] {
            let length = u32::try_from(host.len()).map_err(|_| unexpected())?;
            body.extend(length.to_be_bytes());
            body.extend(host.as_bytes());
            body.extend(port.to_be_bytes());
        }
        match kind(&self.request(OPEN_FORWARD, &body).await?) {
            Some(OK) => Ok(()),
            _ => Err(io::Error::other("ssh refused to forward a port")),
        }
    }

    /// Ends `ssh`. With a signal, because it refuses the request for that, see `ASKPASS`.
    pub async fn end(&mut self) {
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            // While it hasn't hung up, the number is still its own.
            if timeout(Duration::ZERO, self.ended()).await.is_ok() {
                return;
            }
            end_group(self.process, signal);
            if timeout(END_TIMEOUT, self.ended()).await.is_ok() {
                return;
            }
        }
    }

    /// Returns when `ssh` is gone. It says nothing without being asked, so the future can be
    /// dropped at any time.
    pub async fn ended(&mut self) {
        let _ = self.stream.read(&mut [0]).await;
    }

    async fn request(&mut self, kind: u32, body: &[u8]) -> io::Result<Vec<u8>> {
        self.requests += 1;
        let id = self.requests;
        let mut message = [kind, id].map(u32::to_be_bytes).concat();
        message.extend(body);
        self.send(&message).await?;
        let answer = self.receive().await?;
        match numbers(&answer) {
            Some([_, answers]) if answers == id => Ok(answer),
            _ => Err(unexpected()),
        }
    }

    async fn send(&mut self, message: &[u8]) -> io::Result<()> {
        let length = u32::try_from(message.len()).map_err(|_| unexpected())?;
        let length = length.to_be_bytes();
        self.stream.write_all(&[&length, message].concat()).await
    }

    async fn receive(&mut self) -> io::Result<Vec<u8>> {
        let length = self.stream.read_u32().await?;
        if length > MAX_MESSAGE {
            return Err(unexpected());
        }
        let mut message = vec![0; length as usize];
        self.stream.read_exact(&mut message).await?;
        Ok(message)
    }
}

fn kind(message: &[u8]) -> Option<u32> {
    let bytes = message.first_chunk()?;
    Some(u32::from_be_bytes(*bytes))
}

/// The first two numbers of a message.
fn numbers(message: &[u8]) -> Option<[u32; 2]> {
    Some([kind(message)?, kind(message.get(4..)?)?])
}

fn unexpected() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "ssh answers in an unexpected way")
}
