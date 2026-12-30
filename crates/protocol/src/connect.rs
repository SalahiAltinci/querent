//! Finds the engine, or starts one.

use std::{
    ffi::OsString,
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use querent_core::paths;
use tokio::{
    net::UnixStream,
    process::{Child, Command},
    time::{Instant, sleep},
};

use crate::{Client, ClientError, ClientKind};

pub const SOCKET_NAME: &str = "engine.sock";

/// The kernel's field for the path, less the zero byte at its end: 103 on macOS, 107 on Linux.
pub const MAX_SOCKET_PATH: usize = std::mem::size_of::<libc::sockaddr_un>()
    - std::mem::offset_of!(libc::sockaddr_un, sun_path)
    - 1;

/// An engine is up within a fraction of a second. But one that is just ending first gives its
/// sessions time to roll back, and only then makes room for the next.
pub const START_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{0}")]
    Path(String),
    #[error("no engine is running")]
    NotRunning,
    #[error(
        "no engine answers at `{}`, which QUERENT_SOCKET names: {error}",
        .socket.display()
    )]
    Foreign {
        socket: PathBuf,
        error: std::io::Error,
    },
    #[error("cannot connect to the engine at `{}`: {error}", .socket.display())]
    Io {
        socket: PathBuf,
        error: std::io::Error,
    },
    #[error(
        "the engine at `{}` belongs to another user, who would get your passphrase and see your \
         rows. Let QUERENT_STATE_DIR or QUERENT_SOCKET point into a folder of your own",
        .0.display()
    )]
    OtherUser(PathBuf),
    #[error("cannot start the engine: {0}")]
    Spawn(std::io::Error),
    #[error("the engine did not start. Run `querent engine` in a terminal to see why")]
    DidNotStart,
    #[error(transparent)]
    Client(#[from] ClientError),
}

/// Knows where the engine is and how to start it.
#[derive(Debug, Clone)]
pub struct Connector {
    pub socket: PathBuf,
    /// A program that becomes the engine when it is called with the argument `engine`. `None`
    /// to use only an engine that is already running.
    pub program: Option<PathBuf>,
    /// The socket was named by QUERENT_SOCKET.
    pub foreign: bool,
}

impl Connector {
    /// Follows QUERENT_SOCKET and QUERENT_STATE_DIR. Starts this same program as the engine
    /// when there is none.
    pub fn from_environment() -> Result<Self, ConnectError> {
        if let Some(socket) = paths::foreign_socket().map_err(ConnectError::Path)? {
            return Ok(Self {
                socket,
                program: None,
                foreign: true,
            });
        }
        let folder = paths::state_dir().map_err(ConnectError::Path)?;
        Ok(Self {
            socket: folder.join(SOCKET_NAME),
            program: Some(std::env::current_exe().map_err(ConnectError::Spawn)?),
            foreign: false,
        })
    }

    /// The same without starting an engine.
    pub fn only_running(self) -> Self {
        Self {
            program: None,
            ..self
        }
    }

    pub async fn connect(&self, kind: ClientKind) -> Result<Client, ConnectError> {
        // An engine that is just being stopped may still accept a client and then hang up.
        let mut attempts = 3;
        loop {
            attempts -= 1;
            match Client::initialize(self.open().await?, kind).await {
                Err(ClientError::Closed) if attempts > 0 && self.program.is_some() => {
                    sleep(Duration::from_millis(50)).await;
                }
                result => return Ok(result?),
            }
        }
    }

    /// Only the socket, for a client that speaks the protocol itself.
    pub async fn open(&self) -> Result<UnixStream, ConnectError> {
        check_socket_path(&self.socket).map_err(ConnectError::Path)?;
        let deadline = Instant::now() + START_TIMEOUT;
        let mut engine: Option<Child> = None;
        loop {
            let error = match UnixStream::connect(&self.socket).await {
                Ok(stream) => return self.check_owner(stream),
                Err(error) => error,
            };
            let socket = self.socket.clone();
            if self.foreign {
                return Err(ConnectError::Foreign { socket, error });
            }
            // No socket, or one that a crashed engine has left behind.
            if !matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) {
                return Err(ConnectError::Io { socket, error });
            }
            let Some(program) = &self.program else {
                return Err(ConnectError::NotRunning);
            };
            let start = match &mut engine {
                None => true,
                Some(child) => match child.try_wait().map_err(ConnectError::Spawn)? {
                    None => false,
                    // Another engine holds the lock. Usually its socket is about to appear, but
                    // it may also be on its way out, so another start is due.
                    Some(status) if status.success() => {
                        sleep(Duration::from_millis(100)).await;
                        true
                    }
                    Some(_) => return Err(ConnectError::DidNotStart),
                },
            };
            if Instant::now() > deadline {
                return Err(ConnectError::DidNotStart);
            }
            if start {
                engine = Some(spawn(program).map_err(ConnectError::Spawn)?);
            }
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// The folder of the socket can belong to somebody who created it first. The process at
    /// the other end of a forwarded socket is the user's own ssh.
    fn check_owner(&self, stream: UnixStream) -> Result<UnixStream, ConnectError> {
        let peer = stream.peer_cred().map_err(|error| ConnectError::Io {
            socket: self.socket.clone(),
            error,
        })?;
        // SAFETY: `geteuid` has no preconditions.
        if peer.uid() == unsafe { libc::geteuid() } {
            Ok(stream)
        } else {
            Err(ConnectError::OtherUser(self.socket.clone()))
        }
    }
}

/// Explains the short limit for the path of a socket, which the kernel's own error doesn't.
pub fn check_socket_path(path: &Path) -> Result<(), String> {
    let length = path.as_os_str().as_bytes().len();
    if length <= MAX_SOCKET_PATH {
        return Ok(());
    }
    Err(format!(
        "the path of the socket has {length} bytes, but the system allows only \
         {MAX_SOCKET_PATH}. Set QUERENT_STATE_DIR to a folder with a shorter path. \
         The path is `{}`",
        path.display()
    ))
}

/// Starts the engine so that it outlives this program and the terminal.
fn spawn(program: &Path) -> std::io::Result<Child> {
    let mut command = Command::new(program);
    command
        .arg(OsString::from("engine"))
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `detach` only makes system calls that are allowed between fork and exec, and
    // doesn't allocate.
    unsafe { command.pre_exec(detach) };
    command.spawn()
}

/// Leaves the session of the terminal, so that closing it doesn't end the engine, and keeps
/// files that the caller has inherited from its own parent out of the engine. A pipe among
/// them would otherwise stay open for as long as the engine runs, and whoever reads from it
/// would wait that long.
fn detach() -> std::io::Result<()> {
    // SAFETY: these calls take no pointers. `fcntl` fails for numbers that aren't open files,
    // which is fine.
    unsafe {
        if libc::setsid() == -1 {
            return Err(std::io::Error::last_os_error());
        }
        let highest = libc::getdtablesize().clamp(256, 65_536);
        for file in 3..highest {
            libc::fcntl(file, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test can't become another user, but the system has sockets of its own that everybody
    /// may connect to.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn an_engine_of_another_user_is_refused() {
        for foreign in [false, true] {
            let connector = Connector {
                socket: PathBuf::from("/var/run/mDNSResponder"),
                program: None,
                foreign,
            };
            let error = connector.open().await.unwrap_err();
            assert!(matches!(error, ConnectError::OtherUser(_)), "{error:?}");
        }
    }

    #[test]
    fn a_long_socket_path_is_explained() {
        let fits = PathBuf::from(format!("/{}", "a".repeat(MAX_SOCKET_PATH - 1)));
        check_socket_path(&fits).unwrap();
        // The limit is the real one.
        let error = std::os::unix::net::SocketAddr::from_pathname(&fits).err();
        assert!(error.is_none(), "{error:?}");
        let long = PathBuf::from(format!("/{}", "a".repeat(MAX_SOCKET_PATH)));
        assert!(std::os::unix::net::SocketAddr::from_pathname(&long).is_err());
        let error = check_socket_path(&long).unwrap_err();
        assert!(error.contains("QUERENT_STATE_DIR"), "{error}");
    }
}
