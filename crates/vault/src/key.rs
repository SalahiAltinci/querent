//! SSH keys: the private key that opens the connection files, and the public keys they are
//! encrypted for. The only module that touches what the `age` crate has deprecated; the design
//! says why it is used anyway.
#![allow(deprecated)]

use std::{fmt, io::Read, path::Path};

use age::{
    DecryptError, Decryptor, Encryptor,
    armor::{ArmoredReader, ArmoredWriter, Format},
    secrecy::SecretString,
    ssh::{EncryptedKey, Identity, ParseRecipientKeyError, Recipient, UnsupportedKey},
};
use base64::{Engine, prelude::BASE64_STANDARD_NO_PAD};
use querent_core::{Secret, StoreError};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::file::{self, Trust};

const MAX_KEY_FILE: u64 = 64 * 1024;

/// A public key that a file is encrypted for.
#[derive(Clone)]
pub struct PublicKey {
    recipient: Recipient,
    comment: String,
}

impl PublicKey {
    /// Reads one line as in `id_ed25519.pub`. The error never quotes the line, because it could
    /// be a private key that was given by mistake.
    pub fn parse(line: &str) -> Result<Self, String> {
        let line = line.trim();
        if line.contains("PRIVATE KEY") {
            return Err(
                "this is a private key, which nobody else should have. Use the public key, \
                 from the file that ends in `.pub`"
                    .to_owned(),
            );
        }
        let recipient = line.parse::<Recipient>().map_err(|error| match error {
            ParseRecipientKeyError::Unsupported(kind) => unsupported(&kind),
            ParseRecipientKeyError::RsaModulusTooSmall => TOO_SMALL.to_owned(),
            ParseRecipientKeyError::RsaModulusTooLarge => TOO_LARGE.to_owned(),
            _ => "this is not an SSH public key. It has to look like `ssh-ed25519 AAAA... name`"
                .to_owned(),
        })?;
        let comment: Vec<&str> = line.split_whitespace().skip(2).collect();
        Ok(Self {
            recipient,
            comment: comment.join(" "),
        })
    }

    /// The text at the end of the line, usually a user and a machine. Whoever made the key has
    /// chosen it, so it proves nothing.
    pub fn comment(&self) -> &str {
        &self.comment
    }

    /// The same as `ssh-keygen -l` prints.
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(self.bytes());
        format!("SHA256:{}", BASE64_STANDARD_NO_PAD.encode(digest))
    }

    /// The line for a connection file or a `.pub` file.
    pub fn line(&self) -> String {
        format!("{} {}", self.recipient, self.comment)
            .trim_end()
            .to_owned()
    }

    fn bytes(&self) -> &[u8] {
        match &self.recipient {
            Recipient::SshRsa(bytes, _) | Recipient::SshEd25519(bytes, _) => bytes,
        }
    }
}

/// Two keys are the same whatever their comments say.
impl PartialEq for PublicKey {
    fn eq(&self, other: &Self) -> bool {
        self.bytes() == other.bytes()
    }
}

impl Eq for PublicKey {}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.line())
    }
}

const TOO_SMALL: &str = "this RSA key has less than 2048 bits, which is not safe. Create a new \
                         key with `ssh-keygen -t ed25519`";
const TOO_LARGE: &str = "this RSA key is larger than 8192 bits, which doesn't work. Create a new \
                         key with `ssh-keygen -t ed25519`";

fn unsupported(kind: &str) -> String {
    let what = match kind {
        kind if kind.starts_with("sk-") => {
            "this key lives on a hardware device, which can sign but not decrypt"
        }
        kind if kind.starts_with("ecdsa-") => "ECDSA keys can't encrypt files",
        _ => "this type of SSH key can't encrypt files",
    };
    format!(
        "{what}. Only Ed25519 and RSA keys work. `ssh-keygen -t ed25519` creates one, and \
         QUERENT_SSH_KEY says where it is"
    )
}

/// The user's private key as it is in its file.
pub struct PrivateKey {
    pub public: PublicKey,
    state: State,
}

enum State {
    /// Always `Identity::Unencrypted`, whose content has no name outside the `age` crate.
    Open(Identity),
    Locked(EncryptedKey),
}

impl PrivateKey {
    pub fn read(path: &Path) -> Result<Self, StoreError> {
        let shown = path.display();
        let content = file::read_limited(path, MAX_KEY_FILE, Trust::Anybody)
            .map(Zeroizing::new)
            .map_err(|error| {
                StoreError::Other(if error.kind() == std::io::ErrorKind::NotFound {
                    format!(
                        "there is no SSH key at `{shown}`. Create one with `ssh-keygen -t \
                         ed25519`, or let QUERENT_SSH_KEY name another one"
                    )
                } else {
                    format!("cannot read the SSH key `{shown}`: {error}")
                })
            })?;
        let mut key = Self::parse(&content).map_err(|error| {
            StoreError::Other(format!("cannot use the SSH key `{shown}`: {error}"))
        })?;
        key.public.comment = comment(path, &key.public).unwrap_or_default();
        Ok(key)
    }

    fn parse(content: &[u8]) -> Result<Self, String> {
        let identity = Identity::from_buffer(content, None).map_err(|_| explain(content))?;
        if let Identity::Unsupported(key) = &identity {
            return Err(match key {
                UnsupportedKey::EncryptedPem => format!("{OLD_FORMAT} {CONVERT}"),
                UnsupportedKey::EncryptedSsh(_) => {
                    format!("it is encrypted in an unusual way. {CONVERT}")
                }
                UnsupportedKey::Hardware(kind) | UnsupportedKey::Type(kind) => unsupported(kind),
            });
        }
        // Reads only the public part, so this also finds a type that doesn't work before
        // anybody has typed a passphrase.
        let recipient = Recipient::try_from(identity.clone()).map_err(|error| match error {
            ParseRecipientKeyError::Unsupported(kind) => unsupported(&kind),
            ParseRecipientKeyError::RsaModulusTooSmall => TOO_SMALL.to_owned(),
            ParseRecipientKeyError::RsaModulusTooLarge => TOO_LARGE.to_owned(),
            _ => "it is damaged".to_owned(),
        })?;
        let state = match identity {
            open @ Identity::Unencrypted(_) => State::Open(open),
            Identity::Encrypted(key) => State::Locked(key),
            Identity::Unsupported(_) => return Err("it is damaged".to_owned()),
        };
        Ok(Self {
            public: PublicKey {
                recipient,
                comment: String::new(),
            },
            state,
        })
    }

    pub fn has_passphrase(&self) -> bool {
        matches!(self.state, State::Locked(_))
    }

    /// Slow on purpose: the key is made to resist guessing.
    pub fn unlock(self, passphrase: &Secret) -> Result<OpenKey, StoreError> {
        let identity = match self.state {
            State::Open(key) => key,
            State::Locked(key) => key
                .decrypt(SecretString::from(passphrase.expose().to_owned()))
                .map_err(|_| StoreError::WrongPassphrase)?
                .into(),
        };
        Ok(OpenKey {
            public: self.public,
            identity,
        })
    }

    /// `None` when it needs a passphrase.
    pub fn open(self) -> Option<OpenKey> {
        match self.state {
            State::Open(identity) => Some(OpenKey {
                public: self.public,
                identity,
            }),
            State::Locked(_) => None,
        }
    }
}

/// The name of a key, for the others who can open a file. It is only in the public file, which
/// is used for nothing else: it could belong to another key.
fn comment(private: &Path, public: &PublicKey) -> Option<String> {
    let mut path = private.as_os_str().to_owned();
    path.push(".pub");
    let content = file::read_limited(Path::new(&path), MAX_KEY_FILE, Trust::Anybody).ok()?;
    let found = PublicKey::parse(std::str::from_utf8(&content).ok()?).ok()?;
    (found == *public).then_some(found.comment)
}

const OLD_FORMAT: &str = "it is encrypted in an old format, which is easy to break.";
const CONVERT: &str = "`ssh-keygen -p -f` and the path of the key writes it anew";

/// Why the `age` crate can't read a private key, which it doesn't say itself.
fn explain(content: &[u8]) -> String {
    let text = Zeroizing::new(String::from_utf8_lossy(content).into_owned());
    if text.contains("BEGIN EC PRIVATE KEY") {
        unsupported("ecdsa-")
    } else if text.contains("BEGIN PRIVATE KEY") || text.contains("BEGIN ENCRYPTED PRIVATE KEY") {
        format!("it is not in the format of OpenSSH. {CONVERT}")
    } else if text.starts_with("ssh-") || text.starts_with("ecdsa-") || text.starts_with("sk-") {
        "it is a public key. The private key is in the file without `.pub`".to_owned()
    } else {
        "it is not an SSH private key, or it is damaged".to_owned()
    }
}

/// A private key that is ready for use. The `age` crate wipes it when it is dropped, but not all
/// copies that it makes on the way; the allocator of the `querent` program wipes those.
pub struct OpenKey {
    pub public: PublicKey,
    identity: Identity,
}

pub enum OpenError {
    /// The content isn't encrypted for this key.
    OtherKey,
    Damaged,
}

impl OpenKey {
    pub fn decrypt(&self, content: &[u8]) -> Result<Zeroizing<Vec<u8>>, OpenError> {
        let decryptor = Decryptor::new_buffered(ArmoredReader::new(content)).map_err(reason)?;
        let identity: &dyn age::Identity = &self.identity;
        let mut reader = decryptor
            .decrypt(std::iter::once(identity))
            .map_err(reason)?;
        let mut plain = Zeroizing::new(Vec::with_capacity(content.len()));
        // Whether the end is missing shows only when all of it has been read.
        reader
            .read_to_end(&mut plain)
            .map_err(|_| OpenError::Damaged)?;
        Ok(plain)
    }
}

fn reason(error: DecryptError) -> OpenError {
    match error {
        DecryptError::NoMatchingKeys => OpenError::OtherKey,
        _ => OpenError::Damaged,
    }
}

pub fn encrypt(content: &[u8], readers: &[PublicKey]) -> Result<Vec<u8>, String> {
    let failed = |error: &dyn fmt::Display| format!("cannot encrypt the file: {error}");
    let recipients = readers
        .iter()
        .map(|reader| &reader.recipient as &dyn age::Recipient);
    let encryptor = Encryptor::with_recipients(recipients).map_err(|error| failed(&error))?;
    let write = || {
        let armor = ArmoredWriter::wrap_output(Vec::new(), Format::AsciiArmor)?;
        let mut writer = encryptor.wrap_output(armor)?;
        std::io::Write::write_all(&mut writer, content)?;
        writer.finish()?.finish()
    };
    write().map_err(|error: std::io::Error| failed(&error))
}
