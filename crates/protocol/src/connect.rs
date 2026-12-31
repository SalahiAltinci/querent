//! Finds the engine, or starts one.

use std::{
    ffi::OsString,
    io::ErrorKind,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use querent_core::{leads_into_temporary, paths};
use tokio::{
    net::UnixStream,
    process::{Child, Command},
    time::{Instant, sleep},
};

use crate::{Client, ClientError, ClientKind, methods::InitializationOptions};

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
    #[error(
        "others can change the folder of the engine, `{}`, so nobody can tell whose engine this \
         is. `chmod 700` closes it, if it belongs to you",
        .0.display()
    )]
    OpenFolder(PathBuf),
    #[error(
        "`{}` leads into a folder for temporary files, where an engine can run that believes \
         everybody. Somebody has put a link there, so nothing was sent. Remove the link, and look \
         who has made it",
        .0.display()
    )]
    Misled(PathBuf),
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
        let mut options = InitializationOptions {
            client: kind,
            ..InitializationOptions::default()
        };
        // On another machine they are somewhere else.
        if !self.foreign {
            options.config_dir = paths::config_dir().ok();
            options.ssh_key = paths::ssh_key().ok();
            options.ssh_auth_sock = std::env::var_os("SSH_AUTH_SOCK")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute());
        }
        // An engine that is just being stopped may still accept a client and then hang up.
        let mut attempts = 3;
        loop {
            attempts -= 1;
            match Client::introduce(self.open().await?, options.clone()).await {
                Err(ClientError::Closed) if attempts > 0 && self.program.is_some() => {
                    sleep(Duration::from_millis(50)).await;
                }
                result => return Ok(result?),
            }
        }
    }

    /// Only the socket, for a client that speaks the protocol itself.
    pub async fn open(&self) -> Result<UnixStream, ConnectError> {
        // An agent can start an engine for tests. The user's own files must not lead to it, or they
        // would open their key for it.
        if !self.foreign && leads_into_temporary(&self.socket) {
            return Err(ConnectError::Misled(self.socket.clone()));
        }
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
                engine = Some(self.spawn(program).map_err(ConnectError::Spawn)?);
            }
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// Starts the engine so that it outlives this program and the terminal.
    fn spawn(&self, program: &Path) -> std::io::Result<Child> {
        let mut command = Command::new(program);
        command
            .arg(OsString::from("engine"))
            .current_dir("/")
            .env_clear()
            .envs(self.environment())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: `detach` only makes system calls that are allowed between fork and exec, and
        // doesn't allocate.
        unsafe { command.pre_exec(detach) };
        command.spawn()
    }

    /// All that the engine gets to know from whoever happens to start it. Everybody else uses
    /// the same engine later, and their settings must not depend on that.
    fn environment(&self) -> Vec<(&'static str, OsString)> {
        let folders = [
            (
                "QUERENT_STATE_DIR",
                self.socket.parent().map(Path::to_owned),
            ),
            // If there is none, the engine says so when somebody starts it in a terminal.
            ("QUERENT_CONFIG_DIR", paths::config_dir().ok()),
            ("QUERENT_SSH_KEY", paths::ssh_key().ok()),
        ];
        let folders = folders
            .into_iter()
            .filter_map(|(name, path)| Some((name, path?.into_os_string())));
        let same = ["HOME", "QUERENT_DEMO"]
            .into_iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?)));
        folders.chain(same).collect()
    }

    /// The folder of the socket can belong to somebody who created it first. The process at
    /// the other end of a forwarded socket is the user's own ssh.
    fn check_owner(&self, stream: UnixStream) -> Result<UnixStream, ConnectError> {
        let peer = stream.peer_cred().map_err(|error| ConnectError::Io {
            socket: self.socket.clone(),
            error,
        })?;
        // SAFETY: `geteuid` has no preconditions.
        let own = unsafe { libc::geteuid() };
        if peer.uid() != own {
            return Err(ConnectError::OtherUser(self.socket.clone()));
        }
        // Somebody else could have put a link there to a socket of the user that leads to them,
        // such as one that `ssh` forwards. The engine closes its folder when it starts.
        if let Some(folder) = self.socket.parent().filter(|_| !self.foreign)
            && !std::fs::metadata(folder)
                .is_ok_and(|found| found.uid() == own && found.mode() & 0o022 == 0)
        {
            return Err(ConnectError::OpenFolder(folder.to_owned()));
        }
        Ok(stream)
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

    #[tokio::test]
    async fn an_engine_in_a_folder_that_others_can_change_is_refused() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        let folder = tempfile::tempdir().unwrap();
        let connector = Connector {
            socket: folder.path().join(SOCKET_NAME),
            program: None,
            foreign: false,
        };
        let _listener = tokio::net::UnixListener::bind(&connector.socket).unwrap();
        for (mode, is_fine) in [(0o700, true), (0o770, false), (0o707, false)] {
            std::fs::set_permissions(folder.path(), Permissions::from_mode(mode)).unwrap();
            let opened = connector.open().await;
            assert_eq!(opened.is_ok(), is_fine, "{mode:o}");
        }
    }

    #[tokio::test]
    async fn the_engine_does_not_inherit_the_environment_of_whoever_starts_it() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("program");
        fs::write(
            &program,
            "#!/bin/sh\nset > \"$QUERENT_STATE_DIR/seen\"\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let connector = Connector {
            socket: folder.path().join(SOCKET_NAME),
            program: Some(program),
            foreign: false,
        };
        // Cargo sets this one for tests.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let error = connector.open().await.unwrap_err();
        assert!(matches!(error, ConnectError::DidNotStart), "{error:?}");
        let seen = fs::read_to_string(folder.path().join("seen")).unwrap();
        assert!(!seen.contains("CARGO"), "{seen}");
        for name in ["HOME=", "QUERENT_CONFIG_DIR=", "QUERENT_SSH_KEY="] {
            assert!(seen.lines().any(|line| line.starts_with(name)), "{seen}");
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
