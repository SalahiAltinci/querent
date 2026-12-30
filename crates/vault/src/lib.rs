//! Connection files, encrypted with SSH keys. See "Connection files" in `docs/design.md`.
//!
//! Anybody who has a public key can encrypt a file for it. So a file that opens is no proof
//! that its owner wrote it, only that nobody else can read it.

mod document;
mod file;
mod key;

use std::{
    fmt, fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use querent_core::{Profile, ProfileStore, Secret, StoreError, is_valid_name};

pub use key::PublicKey;

use document::Document;
use file::Version;
use key::{OpenError, OpenKey, PrivateKey};

/// Connection files are far smaller. The limit keeps a wrong file from filling the memory.
const MAX_CONTENT: u64 = 1024 * 1024;

const FOLDER: &str = "connections";
const EXTENSION: &str = ".age";

/// The connection files of one user.
pub struct Vault {
    folder: PathBuf,
    ssh_key: PathBuf,
    /// The private key, once it is open. It stays until the vault is dropped.
    open: Mutex<Option<Arc<OpenKey>>>,
}

/// The content of a connection file, for changing it.
#[derive(Debug, Clone)]
pub struct ConnectionFile {
    pub profile: Profile,
    /// The keys that open the file. Writing encrypts for exactly these.
    pub readers: Vec<PublicKey>,
    version: Version,
}

/// The user's own key, without the private part.
#[derive(Debug, Clone)]
pub struct OwnKey {
    pub public: PublicKey,
    pub has_passphrase: bool,
}

/// A connection as TOML, the way it is inside a file. The second value holds the keys that it
/// names. The error contains no value from the text.
pub fn parse(content: &[u8]) -> Result<(Profile, Vec<PublicKey>), String> {
    let document = Document::parse(content)?;
    let readers = public_keys(&document.readers)?;
    Ok((document.profile, readers))
}

fn public_keys(lines: &[String]) -> Result<Vec<PublicKey>, String> {
    let mut readers: Vec<PublicKey> = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let reader = PublicKey::parse(line)
            .map_err(|error| format!("key {} in `readers`: {error}", index + 1))?;
        if !readers.contains(&reader) {
            readers.push(reader);
        }
    }
    Ok(readers)
}

impl Vault {
    /// `config_dir` contains the folder `connections`. `ssh_key` is the private key that opens
    /// the files. Neither has to exist yet.
    pub fn new(config_dir: PathBuf, ssh_key: PathBuf) -> Self {
        Self {
            folder: config_dir.join(FOLDER),
            ssh_key,
            open: Mutex::default(),
        }
    }

    /// Works while the key is locked.
    pub fn own_key(&self) -> Result<OwnKey, StoreError> {
        let key = PrivateKey::read(&self.ssh_key)?;
        Ok(OwnKey {
            has_passphrase: key.has_passphrase(),
            public: key.public,
        })
    }

    pub fn exists(&self, name: &str) -> bool {
        // A link to nowhere is in the way too.
        is_valid_name(name) && fs::symlink_metadata(self.path(name)).is_ok()
    }

    pub fn read(&self, name: &str) -> Result<ConnectionFile, StoreError> {
        let (document, version) = self.read_document(name)?;
        let readers = public_keys(&document.readers).map_err(|error| self.problem(name, &error))?;
        Ok(ConnectionFile {
            profile: document.profile,
            readers,
            version,
        })
    }

    /// Writes a new file. It is always encrypted for the user's own key, and for `readers`.
    /// Works while the key is locked. Returns all keys that open it.
    pub fn create(
        &self,
        name: &str,
        profile: &Profile,
        mut readers: Vec<PublicKey>,
    ) -> Result<Vec<PublicKey>, StoreError> {
        if !is_valid_name(name) {
            return Err(StoreError::Other(
                "a name has only letters without accents, digits, `.`, `_` and `-`, starts with \
                 a letter or digit, and is at most 100 characters long"
                    .to_owned(),
            ));
        }
        let own = self.own_key()?.public;
        if !readers.contains(&own) {
            readers.insert(0, own);
        }
        let content = seal(profile, &readers)?;
        self.close_folders()?;
        file::create(&self.path(name), &content).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                already_exists(name)
            } else {
                self.problem(name, &format!("cannot write it: {error}"))
            }
        })?;
        Ok(readers)
    }

    /// Whether the user could still open the file after a change. If not, `update` refuses.
    pub fn check_readers(&self, name: &str, file: &ConnectionFile) -> Result<(), StoreError> {
        if !file.readers.contains(&self.own_key()?.public) {
            return Err(self.problem(
                name,
                &format!(
                    "your own key is not in its list `readers`, so you could not open it any \
                     more. `querent connection share {name} --key {}.pub` adds it",
                    self.ssh_key.display()
                ),
            ));
        }
        Ok(())
    }

    /// Writes a file back that was read before, for the keys in `readers`. Refuses when somebody
    /// else has changed it since, and when the user couldn't open the result.
    pub fn update(&self, name: &str, changed: &ConnectionFile) -> Result<(), StoreError> {
        self.check_readers(name, changed)?;
        let content = seal(&changed.profile, &changed.readers)?;
        self.close_folders()?;
        let current = || self.read_content(name).ok().map(|(_, version)| version);
        match file::replace(&changed.version, &content, current) {
            Ok(true) => Ok(()),
            Ok(false) => Err(self.problem(
                name,
                "another program has changed it in the meantime. Nothing was written, please \
                 try again",
            )),
            Err(error) => Err(self.problem(name, &format!("cannot write it: {error}"))),
        }
    }

    /// Deletes a file. If it is a link, only the link goes away: what it points to may be
    /// anything. Returns where it pointed.
    pub fn remove(&self, name: &str) -> Result<Option<PathBuf>, StoreError> {
        if !self.exists(name) {
            return Err(StoreError::NotFound(name.to_owned()));
        }
        let path = self.path(name);
        let target = fs::read_link(&path).ok();
        fs::remove_file(&path)
            .map_err(|error| self.problem(name, &format!("cannot delete it: {error}")))?;
        Ok(target)
    }

    /// Creates the folders, or closes them to other users.
    fn close_folders(&self) -> Result<(), StoreError> {
        let config = self.folder.parent().unwrap_or(&self.folder);
        for folder in [config, &self.folder] {
            file::private_folder(folder).map_err(|error| {
                StoreError::Other(format!(
                    "cannot use the folder `{}`: {error}",
                    folder.display()
                ))
            })?;
        }
        Ok(())
    }

    /// Only for names that are valid.
    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}{EXTENSION}"))
    }

    fn read_document(&self, name: &str) -> Result<(Document, Version), StoreError> {
        let (content, version) = self.read_content(name)?;
        let plain = self
            .open_key()?
            .decrypt(&content)
            .map_err(|error| match error {
                OpenError::OtherKey => self.problem(
                    name,
                    &format!(
                        "it is not encrypted for the SSH key `{}`. Somebody who can open it can \
                         add your public key with `querent connection share`",
                        self.ssh_key.display()
                    ),
                ),
                OpenError::Damaged => self.problem(name, "it is damaged, or not an age file"),
            })?;
        let document = Document::parse(&plain).map_err(|error| self.problem(name, &error))?;
        Ok((document, version))
    }

    /// The encrypted content.
    fn read_content(&self, name: &str) -> Result<(Vec<u8>, Version), StoreError> {
        if !self.exists(name) {
            return Err(StoreError::NotFound(name.to_owned()));
        }
        let failed = |error: io::Error| {
            if error.kind() == io::ErrorKind::NotFound {
                self.problem(name, "it is a link to a file that doesn't exist")
            } else {
                self.problem(name, &format!("cannot read it: {error}"))
            }
        };
        let path = fs::canonicalize(self.path(name)).map_err(failed)?;
        let content = file::read_limited(&path, MAX_CONTENT).map_err(failed)?;
        let version = Version::new(path, &content);
        Ok((content, version))
    }

    fn open_key(&self) -> Result<Arc<OpenKey>, StoreError> {
        let mut open = self.lock();
        if let Some(key) = &*open {
            return Ok(Arc::clone(key));
        }
        let key = PrivateKey::read(&self.ssh_key)?;
        let key = Arc::new(key.open().ok_or(StoreError::Locked)?);
        *open = Some(Arc::clone(&key));
        Ok(key)
    }

    fn lock(&self) -> MutexGuard<'_, Option<Arc<OpenKey>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn problem(&self, name: &str, problem: &str) -> StoreError {
        StoreError::Other(format!("`{}`: {problem}", self.path(name).display()))
    }
}

pub fn already_exists(name: &str) -> StoreError {
    StoreError::Other(format!(
        "there is already a connection named `{name}`. `querent connection edit {name}` changes \
         it"
    ))
}

fn seal(profile: &Profile, readers: &[PublicKey]) -> Result<Vec<u8>, StoreError> {
    let lines: Vec<String> = readers.iter().map(PublicKey::line).collect();
    let text = Document::write(profile, &lines).map_err(StoreError::Other)?;
    let content = key::encrypt(text.as_bytes(), readers).map_err(StoreError::Other)?;
    if content.len() as u64 > MAX_CONTENT {
        return Err(StoreError::Other(
            "the connection is too large for a file, which can have 1 MB".to_owned(),
        ));
    }
    Ok(content)
}

impl ProfileStore for Vault {
    fn names(&self) -> Result<Vec<String>, StoreError> {
        let failed = |error: io::Error| {
            let folder = self.folder.display();
            StoreError::Other(format!("cannot read the folder `{folder}`: {error}"))
        };
        let entries = match fs::read_dir(&self.folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries.map_err(failed)?,
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name();
            let name = name.to_str().and_then(|name| name.strip_suffix(EXTENSION));
            if let Some(name) = name.filter(|name| is_valid_name(name)) {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        // The readers matter only for writing.
        Ok(self.read_document(name)?.0.profile)
    }

    /// False for a key that is missing or can't work: no passphrase would help, and loading
    /// tells what is wrong.
    fn is_locked(&self) -> bool {
        matches!(self.open_key(), Err(StoreError::Locked))
    }

    fn unlock(&self, passphrase: &Secret) -> Result<(), StoreError> {
        if self.lock().is_some() {
            return Ok(());
        }
        // Without holding the lock, because this takes a while.
        let key = PrivateKey::read(&self.ssh_key)?.unlock(passphrase)?;
        *self.lock() = Some(Arc::new(key));
        Ok(())
    }
}

/// Without the key, so that a vault can be part of something that is printed.
impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vault")
            .field("folder", &self.folder)
            .field("ssh_key", &self.ssh_key)
            .finish_non_exhaustive()
    }
}
