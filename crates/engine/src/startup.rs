//! Makes sure that there is one engine per state folder, and gives it its socket.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError},
    io::{self, ErrorKind},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use querent_protocol::{SOCKET_NAME, check_socket_path};
use tokio::net::{UnixListener, UnixStream};

use crate::process;

const LOCK_NAME: &str = "engine.lock";

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("{0}")]
    Socket(String),
    #[error("cannot use `{}`: {error}", .path.display())]
    File { path: PathBuf, error: io::Error },
    #[error("`{}` belongs to another user, so passwords would not be safe there", .0.display())]
    ForeignFolder(PathBuf),
    #[error(
        "an engine that believes its clients is only for tests, and `{}` is not in a folder for \
         temporary files",
        .0.display()
    )]
    Trusting(PathBuf),
    #[error("cannot listen for signals: {0}")]
    Signal(io::Error),
}

pub struct Listening {
    listener: UnixListener,
    socket: PathBuf,
    /// Locked for as long as the process lives. The file stays when the engine ends: a new
    /// engine could otherwise lock a file that has just been deleted.
    _lock: File,
}

impl Listening {
    /// `None` when another engine is already there.
    pub fn start(folder: &Path) -> Result<Option<Self>, StartError> {
        let socket = folder.join(SOCKET_NAME);
        check_socket_path(&socket).map_err(StartError::Socket)?;
        private_folder(folder)?;
        let lock_path = folder.join(LOCK_NAME);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|error| file_error(&lock_path, error))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(file_error(&lock_path, error)),
        }
        let listener = listen(&socket).map_err(|error| file_error(&socket, error))?;
        Ok(Some(Self {
            listener,
            socket,
            _lock: lock,
        }))
    }

    pub async fn accept(&self) -> io::Result<UnixStream> {
        Ok(self.listener.accept().await?.0)
    }

    /// Takes the socket away, unless a client has connected in the last moment. Such clients
    /// are returned, and the engine keeps listening.
    pub fn stop_if_unused(&mut self) -> io::Result<Vec<UnixStream>> {
        self.stop();
        let mut late = Vec::new();
        // Without its file nobody can connect any more, so what is in the queue is all there is.
        loop {
            match accept_now(&self.listener) {
                Ok(stream) => late.push(stream),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if !late.is_empty() {
            self.listener = listen(&self.socket)?;
        }
        Ok(late)
    }

    pub fn stop(&self) {
        // If this fails, the next engine removes the file.
        let _ = fs::remove_file(&self.socket);
    }
}

/// Asks the kernel directly. tokio only knows of clients that its event loop has seen.
fn accept_now(listener: &UnixListener) -> io::Result<UnixStream> {
    use std::os::fd::{AsFd, OwnedFd};
    let listener: OwnedFd = listener.as_fd().try_clone_to_owned()?;
    let (stream, _) = std::os::unix::net::UnixListener::from(listener).accept()?;
    stream.set_nonblocking(true)?;
    UnixStream::from_std(stream)
}

/// Only for the holder of the lock: whatever is at the path was left behind by a crash.
fn listen(socket: &Path) -> io::Result<UnixListener> {
    match fs::remove_file(socket) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Whether this process is the engine of a state folder, for somebody who is about to end it and
/// knows it from the other end of the socket. A mistake would hit a program of the user.
pub fn is_engine_of(folder: &Path, process: i32) -> bool {
    let lock = File::open(folder.join(LOCK_NAME));
    let is_locked = lock.is_ok_and(|lock| {
        // An engine that is just starting then thinks that there is one, and tries again.
        matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock))
    });
    let is_engine = process::read(process, &[]).is_some_and(|process| {
        let own = std::env::current_exe().ok();
        let own = own.as_deref().and_then(Path::file_name);
        let called = process.arguments.first().map(Path::new);
        let called = called.and_then(Path::file_name);
        // After an update the file isn't the same any more.
        let is_querent = called.is_some() && (called == own || called == Some("querent".as_ref()));
        is_querent
            && process
                .arguments
                .get(1)
                .is_some_and(|name| name == "engine")
    });
    is_locked && is_engine
}

/// Creates the folder, or closes an existing one to other users.
fn private_folder(folder: &Path) -> Result<(), StartError> {
    let error = |error| file_error(folder, error);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .map_err(error)?;
    let found = fs::metadata(folder).map_err(error)?;
    // SAFETY: `geteuid` has no preconditions.
    if found.uid() != unsafe { libc::geteuid() } {
        return Err(StartError::ForeignFolder(folder.to_owned()));
    }
    if found.mode() & 0o777 != 0o700 {
        fs::set_permissions(folder, Permissions::from_mode(0o700)).map_err(error)?;
    }
    Ok(())
}

fn file_error(path: &Path, error: io::Error) -> StartError {
    StartError::File {
        path: path.to_owned(),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_one_engine_per_folder_and_a_stale_socket_is_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let state = folder.path().join("state");
        let first = Listening::start(&state).unwrap().unwrap();
        assert!(Listening::start(&state).unwrap().is_none());
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(&state), 0o700);
        assert_eq!(mode(&state.join(SOCKET_NAME)), 0o600);

        // As after a crash: the socket is still there, but nobody listens.
        drop(first);
        assert!(state.join(SOCKET_NAME).exists());
        // Another test may start a program right now, which has the lock too until it runs.
        let mut attempts = 0;
        let _second = loop {
            if let Some(second) = Listening::start(&state).unwrap() {
                break second;
            }
            attempts += 1;
            assert!(attempts < 200, "the lock is still taken");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        UnixStream::connect(state.join(SOCKET_NAME)).await.unwrap();
    }

    #[tokio::test]
    async fn a_client_in_the_last_moment_keeps_the_socket_alive() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join(SOCKET_NAME);
        let mut listening = Listening::start(folder.path()).unwrap().unwrap();
        let _late = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        assert_eq!(listening.stop_if_unused().unwrap().len(), 1);
        let _next = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        listening.accept().await.unwrap();
        assert!(listening.stop_if_unused().unwrap().is_empty());
        assert!(!socket.exists());
    }

    #[tokio::test]
    async fn no_other_program_is_taken_for_an_engine() {
        let folder = tempfile::tempdir().unwrap();
        let own = std::process::id() as i32;
        assert!(!is_engine_of(folder.path(), own));
        let _listening = Listening::start(folder.path()).unwrap().unwrap();
        // It has the lock and the socket, but isn't called as one.
        assert!(!is_engine_of(folder.path(), own));
        assert!(!is_engine_of(folder.path(), 1));
    }

    #[test]
    fn an_open_folder_is_closed_to_others() {
        let folder = tempfile::tempdir().unwrap();
        fs::set_permissions(folder.path(), Permissions::from_mode(0o755)).unwrap();
        private_folder(folder.path()).unwrap();
        assert_eq!(fs::metadata(folder.path()).unwrap().mode() & 0o777, 0o700);
    }
}
