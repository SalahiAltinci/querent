//! Reading and replacing files so that nothing is lost or left half-written, whatever happens
//! in between.

use std::{
    fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::group;

/// Who may be able to change a file that is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    OnlyTheUser,
    Anybody,
}

/// Reads a regular file. Somebody could have put something else at the path, or a link to it: a
/// pipe would make the reader wait forever, and a device could be endless.
pub fn read_limited(path: &Path, limit: u64, trust: Trust) -> io::Result<Vec<u8>> {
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
    if trust == Trust::OnlyTheUser {
        check_owner(&found, path)?;
    }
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

    pub fn folder(&self) -> Option<&Path> {
        self.path.parent()
    }

    /// The version that writing this content over it gives.
    pub fn with_content(&self, content: &[u8]) -> Self {
        Self::new(self.path.clone(), content)
    }
}

/// Creates a file that must not exist yet. A link counts as existing, even one to nowhere:
/// following it would create a file wherever it points.
pub fn create(path: &Path, content: &[u8]) -> io::Result<()> {
    let folder = Folder::lock(folder_of(path)?)?;
    let new = folder.write_temporary(content)?;
    new.persist_noclobber(path).map_err(|error| error.error)?;
    folder.sync();
    Ok(())
}

/// Whether a file could be written into this folder.
pub fn check_writable(folder: &Path) -> io::Result<()> {
    Folder::lock(folder)?.write_temporary(&[]).map(drop)
}

/// Deletes a file or a link.
pub fn remove(path: &Path) -> io::Result<()> {
    let folder = Folder::lock(folder_of(path)?)?;
    fs::remove_file(path)?;
    folder.sync();
    Ok(())
}

/// Replaces a file, unless `current` says that it isn't the expected version any more. Then it
/// returns false. The file can be somewhere else, behind a link in the folder `links`.
pub fn replace(
    links: &Path,
    expected: &Version,
    content: &[u8],
    current: impl FnOnce() -> Option<Version>,
) -> io::Result<bool> {
    // Renaming and removing lock the folder with the link, so this has to do the same.
    let links = Folder::lock(links)?;
    let target = folder_of(&expected.path)?;
    let elsewhere = if links.is_same(target)? {
        None
    } else {
        Some(Folder::lock(target)?)
    };
    let folder = elsewhere.as_ref().unwrap_or(&links);
    let new = folder.write_temporary(content)?;
    // As late as possible. A program that writes in the very moment between this line and the
    // next can't be noticed.
    if current().as_ref() != Some(expected) {
        return Ok(false);
    }
    new.persist(&expected.path).map_err(|error| error.error)?;
    folder.sync();
    Ok(true)
}

/// Creates a file and deletes another one in the same folder. Returns false, and changes
/// nothing, when `is_current` says that the old one has changed. A crash in between leaves both.
/// With `same_entry` the names differ only in case, on a disk that doesn't tell them apart. A
/// crash then leaves the new name with the old content.
pub fn rename(
    old: &Path,
    new: &Path,
    content: &[u8],
    same_entry: bool,
    is_current: impl FnOnce() -> bool,
) -> io::Result<bool> {
    let folder = Folder::lock(folder_of(new)?)?;
    let file = folder.write_temporary(content)?;
    if !is_current() {
        return Ok(false);
    }
    if same_entry {
        // First the name: replacing the file would keep the old one.
        fs::rename(old, new)?;
        if let Err(error) = file.persist(new) {
            return Err(match fs::rename(new, old) {
                Ok(()) => unchanged(&error.error),
                Err(_) => error.error,
            });
        }
    } else {
        file.persist_noclobber(new).map_err(|error| error.error)?;
        if let Err(error) = fs::remove_file(old) {
            return Err(match fs::remove_file(new) {
                Ok(()) => unchanged(&error),
                Err(_) => io::Error::other(format!(
                    "{error}. It is there under both names now, and `querent connection remove` \
                     deletes one of them"
                )),
            });
        }
    }
    folder.sync();
    Ok(true)
}

fn unchanged(error: &io::Error) -> io::Error {
    io::Error::other(format!("{error}. Nothing was changed"))
}

/// How the names of temporary files begin. The dot keeps them from being taken for connections.
const TEMPORARY: &str = ".querent-";
const RANDOM_PART: usize = 6;

/// A folder in which no other command of Querent writes at the same time. Two changes could
/// otherwise undo each other.
struct Folder<'a> {
    path: &'a Path,
    file: File,
    /// Some network file systems have no locks. Then this is only best effort.
    is_locked: bool,
}

impl<'a> Folder<'a> {
    fn lock(path: &'a Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let is_locked = file.lock().is_ok();
        Ok(Self {
            path,
            file,
            is_locked,
        })
    }

    fn is_same(&self, other: &Path) -> io::Result<bool> {
        let (own, other) = (self.file.metadata()?, fs::metadata(other)?);
        Ok((own.dev(), own.ino()) == (other.dev(), other.ino()))
    }

    /// In the same folder, because only then renaming it is a single step. It has mode 0600, and
    /// disappears when it isn't renamed.
    fn write_temporary(&self, content: &[u8]) -> io::Result<NamedTempFile> {
        self.remove_leftovers();
        let mut file = tempfile::Builder::new()
            .prefix(TEMPORARY)
            .rand_bytes(RANDOM_PART)
            .permissions(Permissions::from_mode(0o600))
            .tempfile_in(self.path)?;
        file.write_all(content)?;
        file.as_file().sync_all()?;
        Ok(file)
    }

    /// Deletes what commands have left behind that were killed. Temporary files exist only while
    /// somebody holds the lock, so with the lock all of them are old. An error can wait for the
    /// next time.
    fn remove_leftovers(&self) {
        if !self.is_locked {
            return;
        }
        for entry in fs::read_dir(self.path).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let random = name.to_str().and_then(|name| name.strip_prefix(TEMPORARY));
            if random.is_some_and(|random| random.len() == RANDOM_PART) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Makes the new name survive a power failure. The file is in place already, so an error
    /// here isn't worth a report.
    fn sync(&self) {
        let _ = self.file.sync_all();
    }
}

fn folder_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "it is not in a folder"))
}

/// Creates the folder, or closes an existing one to other users.
pub fn private_folder(folder: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    check_folder(folder)?;
    let mode = fs::metadata(folder)?.mode();
    // Takes rights away but gives none: a folder can be read-only on purpose.
    if mode & 0o077 != 0 {
        fs::set_permissions(folder, Permissions::from_mode(mode & 0o700))?;
    }
    Ok(())
}

/// Refuses a folder in which others can put files. It isn't closed quietly, because the damage
/// may be done already.
pub fn check_folder(folder: &Path) -> io::Result<()> {
    check_owner(&fs::metadata(folder)?, folder)
}

/// Refuses a folder in which others can replace this file. In a folder with the sticky bit they
/// can't, although they can add files.
pub fn check_folder_of(path: &Path) -> io::Result<()> {
    let folder = folder_of(path)?;
    let found = fs::metadata(folder)?;
    if found.is_dir() && found.mode() & 0o1000 != 0 {
        return Ok(());
    }
    check_owner(&found, folder)
}

fn check_owner(found: &Metadata, path: &Path) -> io::Result<()> {
    let shown = path.display();
    // SAFETY: `geteuid` has no preconditions.
    let own = unsafe { libc::geteuid() };
    // The administrator can change everything anyway, and some package managers own the files.
    if found.uid() != own && found.uid() != 0 {
        return Err(io::Error::other(format!(
            "`{shown}` belongs to another user"
        )));
    }
    let is_open_to_group = found.mode() & 0o020 != 0 && !group::is_private(found.gid(), own);
    if found.mode() & 0o002 != 0 || is_open_to_group {
        let what = if found.is_dir() {
            "who could have put files there. Look whether all of them are yours"
        } else {
            "who could have changed it. Look whether it is still what you wrote"
        };
        return Err(io::Error::other(format!(
            "other users can write to `{shown}`, {what}, then close it with `chmod go-w`"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_rename_that_fails_halfway_is_undone() {
        let folder = tempfile::tempdir().unwrap();
        let [old, new] = ["old", "new"].map(|name| folder.path().join(name));
        // Deleting a folder as if it were a file fails, whoever runs this.
        fs::create_dir(&old).unwrap();
        let error = rename(&old, &new, b"x", false, || true).unwrap_err();
        assert!(error.to_string().contains("Nothing was changed"), "{error}");
        assert!(old.exists() && !new.exists());
    }
}
