//! A file that is there completely or not at all. It is written under another name in the same
//! folder and gets its own at the end.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use crate::{
    Failure,
    question::{self, Answer},
    terminal::{self, quoted},
};

/// Deletes what is written so far when it is dropped before the end.
pub struct NewFile {
    file: File,
    written: PathBuf,
    target: PathBuf,
    /// The user has agreed that an old file goes.
    replaces: bool,
    is_done: bool,
}

fn shown(path: &Path) -> String {
    quoted(&path.display().to_string())
}

impl NewFile {
    /// Asks before it takes the place of another file, unless `force` says that it may.
    pub fn create(path: &Path, force: bool) -> Result<Self, Failure> {
        let mut replaces = force;
        // The file behind a link is meant, and the link stays.
        let target = match fs::canonicalize(path) {
            Ok(target) => {
                if !fs::metadata(&target)?.is_file() {
                    return Err(format!("{} is no file", shown(path)).into());
                }
                if !force {
                    let question = format!("{} exists already", shown(path));
                    if !terminal::can_ask() {
                        return Err(format!("{question}. Say --force to replace it").into());
                    }
                    let question = format!("{question}. Replace it?");
                    if question::confirm(&question, false)? != Answer::Yes {
                        return Err("nothing was exported, and the file is as it was".into());
                    }
                    replaces = true;
                }
                target
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if fs::symlink_metadata(path).is_ok() {
                    return Err(format!("{} is a link to nowhere", shown(path)).into());
                }
                path.to_owned()
            }
            Err(error) => return Err(format!("{}: {error}", shown(path)).into()),
        };
        let name = target
            .file_name()
            .ok_or_else(|| format!("{} is no name for a file", shown(path)))?
            .to_string_lossy()
            .into_owned();
        let folder = match target.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder,
            _ => Path::new("."),
        };
        let mut number = std::process::id();
        let (file, written) = loop {
            // The name of the file can be as long as the system allows.
            let start: String = name.chars().take(40).collect();
            let written = folder.join(format!(".{start}.{number}.part"));
            let opened = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&written);
            match opened {
                Ok(file) => break (file, written),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    number = number.wrapping_add(1);
                }
                Err(error) => {
                    return Err(format!("no file can be made in {}: {error}", shown(folder)).into());
                }
            }
        };
        Ok(Self {
            file,
            written,
            target,
            replaces,
            is_done: false,
        })
    }

    /// Gives the file its name, after everything in it is on the disk.
    pub fn finish(mut self) -> Result<(), Failure> {
        self.file.sync_all()?;
        if self.replaces {
            fs::rename(&self.written, &self.target)?;
            self.is_done = true;
            return Ok(());
        }
        // Unlike a new name, a link doesn't take the place of a file that has appeared meanwhile.
        match fs::hard_link(&self.written, &self.target) {
            // Dropping this deletes the other name.
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(format!(
                "{} was made by somebody else in the meantime, and is still there. Nothing was \
                     exported",
                shown(&self.target)
            )
            .into()),
            // Not every disk has links.
            Err(_) if fs::symlink_metadata(&self.target).is_err() => {
                fs::rename(&self.written, &self.target)?;
                self.is_done = true;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Write for NewFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if !self.is_done {
            let _ = fs::remove_file(&self.written);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn names(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        names.collect()
    }

    #[test]
    fn a_file_appears_only_when_it_is_complete() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        let mut file = NewFile::create(&path, false).unwrap();
        file.write_all(b"x").unwrap();
        assert!(!path.exists());
        drop(file);
        assert!(names(folder.path()).is_empty());

        let mut file = NewFile::create(&path, false).unwrap();
        file.write_all(b"x").unwrap();
        file.finish().unwrap();
        assert_eq!(names(folder.path()), ["a.csv"]);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_file_that_is_there_stays_unless_somebody_agrees() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.csv");
        // It appears while the other one is written.
        let file = NewFile::create(&path, false).unwrap();
        fs::write(&path, "old").unwrap();
        assert!(file.finish().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(names(folder.path()), ["a.csv"]);

        let link = folder.path().join("link.csv");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let mut file = NewFile::create(&link, true).unwrap();
        file.write_all(b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"old");
        file.finish().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(NewFile::create(folder.path(), true).is_err());
    }
}
