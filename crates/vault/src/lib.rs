//! Connection files, encrypted with SSH keys. See "Connection files" in `docs/design.md`.
//!
//! Anybody who has a public key can encrypt a file for it. So a file that opens is no proof
//! that its owner wrote it, only that nobody else can read it.

mod document;
mod file;
mod group;
mod key;

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use querent_core::{Profile, ProfileStore, Secret, StoreError, is_valid_name};

pub use key::PublicKey;

use document::Document;
use file::{Trust, Version};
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

/// A connection as TOML, the way it is inside a file.
#[derive(Debug)]
pub struct Content {
    pub name: Option<String>,
    pub profile: Profile,
    pub readers: Vec<PublicKey>,
}

/// The error contains no value from the text.
pub fn parse(content: &[u8]) -> Result<Content, String> {
    let document = Document::parse(content)?;
    Ok(Content {
        readers: public_keys(&document.readers)?,
        name: document.name,
        profile: document.profile,
    })
}

/// Finds a URL where only a host belongs. The host is shown in many places, and a URL can
/// contain a password, so the error doesn't quote it.
pub fn check_host(host: &str) -> Result<(), String> {
    let is_socket = host.starts_with('/');
    if host.is_empty()
        || host.contains(|c: char| c.is_whitespace() || c.is_control() || c == '@')
        || (!is_socket && host.contains('/'))
    {
        return Err(
            "the host is only a name or an address, not a URL. The user, the password and the \
             name of the database have their own places"
                .to_owned(),
        );
    }
    Ok(())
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

    /// Whether there is a file with exactly this name. A link to nowhere counts.
    pub fn exists(&self, name: &str) -> bool {
        self.taken(name).as_deref() == Some(name)
    }

    /// The name that is in the way of a new one. Some disks don't tell `shop` from `Shop`, so it
    /// can differ in case.
    fn taken(&self, name: &str) -> Option<String> {
        if !is_valid_name(name) || fs::symlink_metadata(self.path(name)).is_err() {
            return None;
        }
        // In a folder that can't be listed, reading the file still tells what is wrong.
        let names = self.list().unwrap_or_default();
        let is_other = |other: &&String| other.eq_ignore_ascii_case(name);
        if names.iter().any(|other| other == name) {
            return Some(name.to_owned());
        }
        let other = names.iter().find(is_other);
        Some(other.map_or_else(|| name.to_owned(), Clone::clone))
    }

    /// Whether a connection can get this name. `old` is the name that it has now.
    pub fn check_new_name(&self, name: &str, old: Option<&str>) -> Result<(), StoreError> {
        check_name(name)?;
        match self.taken(name) {
            Some(taken) if name == taken || old != Some(&taken) => Err(already_exists(&taken)),
            _ => Ok(()),
        }
    }

    /// Whether a new file could be written, or this one again. Creates the folders.
    pub fn check_writable(&self, file: Option<&ConnectionFile>) -> Result<(), StoreError> {
        self.close_folders()?;
        let folder = file.and_then(|file| file.version.folder());
        let folder = folder.unwrap_or(&self.folder);
        file::check_writable(folder).map_err(|error| {
            let folder = folder.display();
            StoreError::Other(format!("cannot write into the folder `{folder}`: {error}"))
        })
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
        readers: Vec<PublicKey>,
    ) -> Result<Vec<PublicKey>, StoreError> {
        Ok(self.create_file(name, profile, readers)?.readers)
    }

    /// Like `create`, and returns the file, so that it can be changed again with `save` while
    /// the key is still locked.
    pub fn create_file(
        &self,
        name: &str,
        profile: &Profile,
        mut readers: Vec<PublicKey>,
    ) -> Result<ConnectionFile, StoreError> {
        check_name(name)?;
        let own = self.own_key()?.public;
        if !readers.contains(&own) {
            readers.insert(0, own);
        }
        let content = seal(name, profile, &readers)?;
        self.close_folders()?;
        file::create(&self.path(name), &content).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                already_exists(&self.taken(name).unwrap_or_else(|| name.to_owned()))
            } else {
                self.problem(name, &format!("cannot write it: {error}"))
            }
        })?;
        let path = fs::canonicalize(self.path(name))
            .map_err(|error| self.problem(name, &format!("cannot find it again: {error}")))?;
        Ok(ConnectionFile {
            profile: profile.clone(),
            readers,
            version: Version::new(path, &content),
        })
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
        self.write_over(name, changed).map(|_| ())
    }

    /// Like `update`, and `file` can then be changed and saved again.
    pub fn save(&self, name: &str, file: &mut ConnectionFile) -> Result<(), StoreError> {
        file.version = self.write_over(name, file)?;
        Ok(())
    }

    /// The file as it is on the disk, encrypted: what `put_back` writes again.
    pub fn sealed(&self, name: &str) -> Result<Vec<u8>, StoreError> {
        Ok(self.read_content(name)?.0)
    }

    /// Writes back what `sealed` has returned, unless the file has changed since `file` was
    /// read or saved. It needs no key, and no password in the clear.
    pub fn put_back(
        &self,
        name: &str,
        file: &mut ConnectionFile,
        sealed: &[u8],
    ) -> Result<(), StoreError> {
        file.version = self.replace(name, &file.version, sealed)?;
        Ok(())
    }

    fn write_over(&self, name: &str, changed: &ConnectionFile) -> Result<Version, StoreError> {
        self.check_readers(name, changed)?;
        let content = seal(name, &changed.profile, &changed.readers)?;
        self.replace(name, &changed.version, &content)
    }

    /// Writes content over the file of a version, and returns the new one.
    fn replace(&self, name: &str, old: &Version, content: &[u8]) -> Result<Version, StoreError> {
        self.close_folders()?;
        let current = || self.read_content(name).ok().map(|(_, version)| version);
        match file::replace(&self.folder, old, content, current) {
            Ok(true) => Ok(old.with_content(content)),
            Ok(false) => Err(self.has_changed(name)),
            Err(error) => Err(self.problem(name, &format!("cannot write it: {error}"))),
        }
    }

    /// Gives a connection another name, inside and outside. `file` is what was read from the old
    /// one. If that is a link, only the link goes away, and this returns the file behind it.
    pub fn rename(
        &self,
        old: &str,
        file: &ConnectionFile,
        new: &str,
    ) -> Result<Option<PathBuf>, StoreError> {
        self.check_new_name(new, Some(old))?;
        self.check_readers(old, file)?;
        let content = seal(new, &file.profile, &file.readers)?;
        self.close_folders()?;
        let (old_path, new_path) = (self.path(old), self.path(new));
        let target = target_of(&old_path);
        let same_entry = self.taken(new).is_some();
        let is_current = || {
            let current = self.read_content(old);
            current.is_ok_and(|(_, version)| version == file.version)
        };
        match file::rename(&old_path, &new_path, &content, same_entry, is_current) {
            Ok(true) => Ok(target),
            Ok(false) => Err(self.has_changed(old)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(already_exists(new)),
            Err(error) => Err(self.problem(old, &format!("cannot rename it: {error}"))),
        }
    }

    fn has_changed(&self, name: &str) -> StoreError {
        self.problem(
            name,
            "another program has changed it in the meantime. Nothing was written, please try \
             again",
        )
    }

    /// Deletes a file. If it is a link, only the link goes away: what it points to may be
    /// anything. Returns the file that it pointed to, if there is one.
    pub fn remove(&self, name: &str) -> Result<Option<PathBuf>, StoreError> {
        if !self.exists(name) {
            return Err(StoreError::NotFound(name.to_owned()));
        }
        let path = self.path(name);
        let target = target_of(&path);
        file::remove(&path)
            .map_err(|error| self.problem(name, &format!("cannot delete it: {error}")))?;
        Ok(target)
    }

    /// Creates the folders, or closes them to other users.
    fn close_folders(&self) -> Result<(), StoreError> {
        self.for_folders(file::private_folder)
    }

    /// Refuses to read where others can write.
    fn check_folders(&self) -> Result<(), StoreError> {
        self.for_folders(|folder| match file::check_folder(folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        })
    }

    fn for_folders(&self, work: impl Fn(&Path) -> io::Result<()>) -> Result<(), StoreError> {
        let config = self.folder.parent().unwrap_or(&self.folder);
        for folder in [config, &self.folder] {
            work(folder).map_err(|error| {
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
        let key = self.open_key()?;
        let plain = match key.decrypt(&content) {
            // The user can have replaced the key since. An engine runs for a long time.
            Err(OpenError::OtherKey) if self.forget_replaced(&key)? => {
                self.open_key()?.decrypt(&content)
            }
            result => result,
        };
        let plain = plain.map_err(|error| match error {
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
        // Somebody without any key can still copy one file over another. The user would then
        // hand out the wrong password, or change the wrong database.
        if let Some(inside) = document.name.as_deref().filter(|inside| *inside != name) {
            // Anything else could pretend to be a part of this message.
            let inside = if is_valid_name(inside) { inside } else { "?" };
            return Err(self.problem(
                name,
                &format!(
                    "this is the connection `{inside}`, not `{name}`. If you have renamed the \
                     file yourself, give it back its old name and use `querent connection rename`"
                ),
            ));
        }
        Ok((document, version))
    }

    /// The encrypted content.
    fn read_content(&self, name: &str) -> Result<(Vec<u8>, Version), StoreError> {
        if !self.exists(name) {
            return Err(StoreError::NotFound(name.to_owned()));
        }
        self.check_folders()?;
        let failed = |error: io::Error| {
            if error.kind() == io::ErrorKind::NotFound {
                self.problem(name, "it is a link to a file that doesn't exist")
            } else {
                self.problem(name, &format!("cannot read it: {error}"))
            }
        };
        let path = fs::canonicalize(self.path(name)).map_err(failed)?;
        file::check_folder_of(&path).map_err(failed)?;
        let content = file::read_limited(&path, MAX_CONTENT, Trust::OnlyTheUser).map_err(failed)?;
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

    /// Forgets an open key when another one is in its file by now.
    fn forget_replaced(&self, key: &Arc<OpenKey>) -> Result<bool, StoreError> {
        if self.own_key()?.public == key.public {
            return Ok(false);
        }
        let mut open = self.lock();
        // Somebody may have opened the new one already.
        if open.as_ref().is_some_and(|open| Arc::ptr_eq(open, key)) {
            *open = None;
        }
        Ok(true)
    }

    fn lock(&self) -> MutexGuard<'_, Option<Arc<OpenKey>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The valid names in the folder, in no order.
    fn list(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let name = entry?.file_name();
            let name = name.to_str().and_then(|name| name.strip_suffix(EXTENSION));
            if let Some(name) = name.filter(|name| is_valid_name(name)) {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    fn problem(&self, name: &str, problem: &str) -> StoreError {
        StoreError::Other(format!("`{}`: {problem}", self.path(name).display()))
    }
}

fn already_exists(name: &str) -> StoreError {
    StoreError::Other(format!(
        "there is already a connection named `{name}`. `querent connection edit {name}` changes \
         it"
    ))
}

/// What a link leads to. `None` for anything else, and for a link to nowhere.
fn target_of(path: &Path) -> Option<PathBuf> {
    fs::read_link(path).ok()?;
    fs::canonicalize(path).ok()
}

fn check_name(name: &str) -> Result<(), StoreError> {
    if is_valid_name(name) {
        return Ok(());
    }
    Err(StoreError::Other(
        "a name has only letters without accents, digits, `.`, `_` and `-`, starts with a \
         letter or digit, and is at most 100 characters long"
            .to_owned(),
    ))
}

fn seal(name: &str, profile: &Profile, readers: &[PublicKey]) -> Result<Vec<u8>, StoreError> {
    let lines: Vec<String> = readers.iter().map(PublicKey::line).collect();
    let text = Document::write(name, profile, &lines).map_err(StoreError::Other)?;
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
        self.check_folders()?;
        match self.list() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => {
                let folder = self.folder.display();
                Err(StoreError::Other(format!(
                    "cannot read the folder `{folder}`: {error}"
                )))
            }
            Ok(mut names) => {
                names.sort();
                Ok(names)
            }
        }
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        // The readers matter only for writing.
        let profile = self.read_document(name)?.0.profile;
        // Errors of a driver quote the host. `read` lets it pass, so that it can be corrected.
        if let Some(host) = &profile.host {
            check_host(host).map_err(|error| self.problem(name, &error))?;
        }
        Ok(profile)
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
