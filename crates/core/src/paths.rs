//! Where Querent keeps its files. The variables are described under "Engine lifecycle" and
//! "Connection files" in `docs/design.md`.

use std::path::{Path, PathBuf};

use crate::is_temporary;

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
        None => Ok(usual_key(&home()?, &config_dir()?)),
    }
}

/// Whoever keeps the connection files among temporary ones is trying something out, such as a test,
/// and can forget to name a key for it. That must not open the key of the user.
fn usual_key(home: &Path, config_dir: &Path) -> PathBuf {
    if is_temporary(config_dir) && !is_temporary(home) {
        config_dir.join("ssh-key")
    } else {
        home.join(".ssh/id_ed25519")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_files_among_temporary_ones_never_lead_to_the_key_of_the_user() {
        let key = |home: &str, config: &str| usual_key(Path::new(home), Path::new(config));
        let own = "/usr/me/.ssh/id_ed25519";
        assert_eq!(key("/usr/me", "/usr/me/.config/querent"), Path::new(own));
        assert_eq!(
            key("/usr/me", "/tmp/q/config"),
            Path::new("/tmp/q/config/ssh-key")
        );
        // Everything is temporary, as in a container for tests.
        let all = key("/tmp/q", "/tmp/q/.config/querent");
        assert_eq!(all, Path::new("/tmp/q/.ssh/id_ed25519"));
    }
}
