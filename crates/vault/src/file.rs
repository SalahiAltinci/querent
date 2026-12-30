//! Reading and replacing files so that nothing is lost or left half-written, whatever happens
//! in between.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

/// Reads a regular file. Somebody could have put something else at the path, or a link to it: a
/// pipe would make the reader wait forever, and a device could be endless.
pub fn read_limited(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    let found = file.metadata()?;
    if !found.is_file() {
        return Err(io::Error::other("it is not a file"));
    }
    if found.len() > limit {
        return Err(io::Error::other("it is too large"));
    }
    // With all the room it needs, so that growing leaves no copies of a secret behind.
    let mut content = Vec::with_capacity(found.len() as usize + 1);
    file.take(limit).read_to_end(&mut content)?;
    Ok(content)
}

/// Tells later whether a file is still the one that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The file itself, behind all links.
    path: PathBuf,
    digest: [u8; 32],
}

impl Version {
    pub fn new(path: PathBuf, content: &[u8]) -> Self {
        Self {
            path,
            digest: Sha256::digest(content).into(),
        }
    }
}

/// Creates a file that must not exist yet. A link counts as existing, even one to nowhere:
/// following it would create a file wherever it points.
pub fn create(path: &Path, content: &[u8]) -> io::Result<()> {
    let folder = folder_of(path)?;
    let new = write_temporary(folder, content)?;
    new.persist_noclobber(path).map_err(|error| error.error)?;
    sync_folder(folder);
    Ok(())
}

/// Replaces a file, unless `current` says that it isn't the expected version any more. Then it
/// returns false.
pub fn replace(
    expected: &Version,
    content: &[u8],
    current: impl FnOnce() -> Option<Version>,
) -> io::Result<bool> {
    let folder = folder_of(&expected.path)?;
    // Other commands of Querent wait here, so that two changes at the same time can't undo each
    // other. Best effort: some network file systems have no locks.
    let folder_lock = File::open(folder)?;
    let _ = folder_lock.lock();
    let new = write_temporary(folder, content)?;
    // As late as possible. A program that writes in the very moment between this line and the
    // next can't be noticed.
    if current().as_ref() != Some(expected) {
        return Ok(false);
    }
    new.persist(&expected.path).map_err(|error| error.error)?;
    sync_folder(folder);
    Ok(true)
}

/// In the same folder, because only then renaming it is a single step. It has mode 0600, and
/// disappears when it isn't renamed. Its name starts with a dot, so nobody takes it for a
/// connection.
fn write_temporary(folder: &Path, content: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix(".querent-")
        .permissions(Permissions::from_mode(0o600))
        .tempfile_in(folder)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    Ok(file)
}

/// Makes the new name survive a power failure. The file is in place already, so an error here
/// isn't worth a report.
fn sync_folder(folder: &Path) {
    let _ = File::open(folder).and_then(|folder| folder.sync_all());
}

fn folder_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "it is not in a folder"))
}

/// Creates the folder, or closes an existing one to other users, who could otherwise replace
/// the files in it.
pub fn private_folder(folder: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let found = fs::metadata(folder)?;
    // SAFETY: `geteuid` has no preconditions.
    if found.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("it belongs to another user"));
    }
    // Takes rights away but gives none: a folder can be read-only on purpose.
    if found.mode() & 0o077 != 0 {
        fs::set_permissions(folder, Permissions::from_mode(found.mode() & 0o700))?;
    }
    Ok(())
}
