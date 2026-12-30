//! Connection files, encrypted with SSH keys. Task 2 fills this in.

use std::path::PathBuf;

// In Cargo.toml from the start, so that Cargo.lock doesn't change in several tasks at once.
// Remove a line as soon as the crate is really used.
use age as _;
use serde as _;
use tempfile as _;
use thiserror as _;
use toml as _;
use zeroize as _;

use querent_core::{Profile, ProfileStore, Secret, StoreError};

/// The connection files of one user.
pub struct Vault {
    _config_dir: PathBuf,
    _ssh_key: PathBuf,
}

impl Vault {
    /// `config_dir` contains the folder `connections`. `ssh_key` is the private key that opens
    /// the files. Neither has to exist yet.
    pub fn new(config_dir: PathBuf, ssh_key: PathBuf) -> Self {
        Self {
            _config_dir: config_dir,
            _ssh_key: ssh_key,
        }
    }
}

impl ProfileStore for Vault {
    fn names(&self) -> Result<Vec<String>, StoreError> {
        Ok(Vec::new())
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        Err(StoreError::NotFound(name.to_owned()))
    }

    fn is_locked(&self) -> bool {
        false
    }

    fn unlock(&self, _passphrase: &Secret) -> Result<(), StoreError> {
        Ok(())
    }
}
