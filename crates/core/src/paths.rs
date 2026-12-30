//! Where Querent keeps its files. The variables are described under "Engine lifecycle" and
//! "Connection files" in `docs/design.md`.

use std::path::PathBuf;

/// The folder of the socket, the lock file and the log.
pub fn state_dir() -> Result<PathBuf, String> {
    folder("QUERENT_STATE_DIR", "XDG_STATE_HOME", ".local/state")
}

/// The folder that holds `connections`.
pub fn config_dir() -> Result<PathBuf, String> {
    folder("QUERENT_CONFIG_DIR", "XDG_CONFIG_HOME", ".config")
}

/// The private key that opens the connection files.
pub fn ssh_key() -> Result<PathBuf, String> {
    match variable("QUERENT_SSH_KEY") {
        Some(path) => absolute("QUERENT_SSH_KEY", path),
        None => Ok(home()?.join(".ssh/id_ed25519")),
    }
}

/// The socket of an engine that somebody else runs, for example on another machine.
pub fn foreign_socket() -> Result<Option<PathBuf>, String> {
    variable("QUERENT_SOCKET")
        .map(|path| absolute("QUERENT_SOCKET", path))
        .transpose()
}

fn folder(own: &str, xdg: &str, fallback: &str) -> Result<PathBuf, String> {
    if let Some(path) = variable(own) {
        return absolute(own, path);
    }
    // The XDG specification says to ignore relative paths.
    match variable(xdg).filter(|path| path.is_absolute()) {
        Some(path) => Ok(path.join("querent")),
        None => Ok(home()?.join(fallback).join("querent")),
    }
}

/// An empty variable counts as not set, as usual in a shell.
fn variable(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The engine runs in another folder than its clients, so a relative path would mean something
/// else to each of them.
fn absolute(name: &str, path: PathBuf) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!(
            "{name} must be an absolute path, but is `{}`",
            path.display()
        ))
    }
}

fn home() -> Result<PathBuf, String> {
    match variable("HOME") {
        Some(path) => absolute("HOME", path),
        None => Err("HOME is not set, so Querent doesn't know where its files are".to_owned()),
    }
}
