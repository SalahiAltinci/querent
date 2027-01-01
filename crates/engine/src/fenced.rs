//! Keeps an engine that believes everybody away from the files of the user. It starts only in a
//! folder for temporary files, but a folder can become a link afterwards. So it looks again
//! before each use of the key and of a file, and once more before it gives anything out.

use std::{path::PathBuf, sync::Arc};

use querent_core::{Profile, ProfileStore, Secret, StoreError, is_temporary};

use crate::Files;

pub struct Fenced {
    store: Arc<dyn ProfileStore>,
    connections: PathBuf,
    key: PathBuf,
}

impl Fenced {
    pub fn around(store: Arc<dyn ProfileStore>, files: &Files) -> Arc<dyn ProfileStore> {
        Arc::new(Self {
            store,
            connections: files.config_dir.join("connections"),
            key: files.ssh_key.clone(),
        })
    }

    fn check(&self, file: Option<&str>) -> Result<(), StoreError> {
        let file = file.map(|name| self.connections.join(format!("{name}.age")));
        let paths = [Some(&self.connections), Some(&self.key), file.as_ref()];
        match paths.into_iter().flatten().find(|path| !is_temporary(path)) {
            None => Ok(()),
            Some(path) => Err(StoreError::Other(format!(
                "this engine is one for tests, and `{}` leads out of the folder for temporary \
                 files",
                path.display()
            ))),
        }
    }
}

impl ProfileStore for Fenced {
    fn names(&self) -> Result<Vec<String>, StoreError> {
        self.check(None)?;
        self.store.names()
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        self.check(Some(name))?;
        let profile = self.store.load(name)?;
        self.check(Some(name))?;
        Ok(profile)
    }

    fn is_locked(&self) -> bool {
        self.store.is_locked()
    }

    fn unlock(&self, passphrase: &Secret) -> Result<(), StoreError> {
        self.check(None)?;
        self.store.unlock(passphrase)
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use querent_core::demo;

    use super::*;

    struct Open;

    impl ProfileStore for Open {
        fn names(&self) -> Result<Vec<String>, StoreError> {
            Ok(vec!["shop".to_owned()])
        }

        fn load(&self, _: &str) -> Result<Profile, StoreError> {
            Ok(demo::profile())
        }

        fn is_locked(&self) -> bool {
            false
        }

        fn unlock(&self, _: &Secret) -> Result<(), StoreError> {
            Ok(())
        }
    }

    /// Its file becomes a link while it is being read.
    struct Swapped(PathBuf);

    impl ProfileStore for Swapped {
        fn names(&self) -> Result<Vec<String>, StoreError> {
            Ok(Vec::new())
        }

        fn load(&self, _: &str) -> Result<Profile, StoreError> {
            let outside = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
            symlink(outside, &self.0).unwrap();
            Ok(demo::profile())
        }

        fn is_locked(&self) -> bool {
            false
        }

        fn unlock(&self, _: &Secret) -> Result<(), StoreError> {
            Ok(())
        }
    }

    #[test]
    fn a_file_that_turns_into_a_link_while_it_is_read_is_not_given_out() {
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        let files = Files {
            config_dir: folder.path().join("config"),
            ssh_key: folder.path().join("key"),
        };
        let connections = files.config_dir.join("connections");
        fs::create_dir_all(&connections).unwrap();
        fs::write(&files.ssh_key, "").unwrap();
        let store = Swapped(connections.join("shop.age"));
        assert!(
            Fenced::around(Arc::new(store), &files)
                .load("shop")
                .is_err()
        );
    }

    #[test]
    fn an_engine_for_tests_follows_no_link_to_other_files() {
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        let files = Files {
            config_dir: folder.path().join("config"),
            ssh_key: folder.path().join("key"),
        };
        let connections = files.config_dir.join("connections");
        fs::create_dir_all(&connections).unwrap();
        fs::write(&files.ssh_key, "").unwrap();
        let store = Fenced::around(Arc::new(Open), &files);
        let phrase = Secret::new("x".to_owned());
        store.load("shop").unwrap();
        store.unlock(&phrase).unwrap();
        // Not in a folder for temporary files, and nobody's secret.
        let outside = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        symlink(outside, connections.join("shop.age")).unwrap();
        assert!(store.load("shop").is_err());
        store.load("other").unwrap();
        fs::remove_file(&files.ssh_key).unwrap();
        symlink(outside, &files.ssh_key).unwrap();
        assert!(store.load("other").is_err() && store.unlock(&phrase).is_err());
        fs::remove_file(&files.ssh_key).unwrap();
        fs::write(&files.ssh_key, "").unwrap();
        store.unlock(&phrase).unwrap();
        fs::remove_dir_all(&files.config_dir).unwrap();
        symlink(env!("CARGO_MANIFEST_DIR"), &files.config_dir).unwrap();
        assert!(store.names().is_err() && store.unlock(&phrase).is_err());
    }
}
