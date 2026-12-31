//! Which paths are in a folder for temporary files, where nothing of the user is. Only there an
//! engine or a program may believe its callers, which the tests need.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

/// Follows links. The last parts of the path don't have to exist. The answer never comes from
/// the environment: with `TMPDIR=/` everything would be temporary.
pub fn is_temporary(path: &Path) -> bool {
    let has_dots = path.components().any(|part| part == Component::ParentDir);
    let real = path
        .ancestors()
        .filter(|path| path.symlink_metadata().is_ok())
        .find_map(|path| fs::canonicalize(path).ok());
    let mut places = [Some("/tmp".into()), folder_of_user()]
        .into_iter()
        .flatten()
        .filter_map(|place: PathBuf| fs::canonicalize(place).ok());
    real.is_some_and(|real| !has_dots && places.any(|place| real.starts_with(place)))
}

/// Whether a path that doesn't look temporary leads into a folder for temporary files. Somebody has
/// put a link there, and an engine for tests may answer behind it, which believes everybody.
pub fn leads_into_temporary(path: &Path) -> bool {
    let places = [
        Some("/tmp".into()),
        Some("/var/tmp".into()),
        folder_of_user(),
    ];
    let is_written = places.into_iter().flatten().any(|place: PathBuf| {
        path.starts_with(&place) || fs::canonicalize(place).is_ok_and(|real| path.starts_with(real))
    });
    !is_written && is_temporary(path)
}

/// The path without links, as far as it exists. Whoever keeps this one doesn't follow a link that
/// somebody makes later.
pub fn resolved(path: &Path) -> PathBuf {
    let existing = path.ancestors().find_map(|start| {
        let real = fs::canonicalize(start).ok()?;
        Some(real.join(path.strip_prefix(start).ok()?))
    });
    match existing {
        // `join` with nothing adds a slash.
        Some(real) => real.components().collect(),
        None => path.to_owned(),
    }
}

/// Where `TMPDIR` points on macOS, unless somebody has changed it.
#[cfg(target_os = "macos")]
fn folder_of_user() -> Option<PathBuf> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let mut buffer = vec![0_u8; libc::PATH_MAX as usize];
    // SAFETY: the buffer has the length that is given.
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    // It counts the zero byte at the end, and 0 stands for an error.
    let path = buffer.get(..length.checked_sub(1)?)?;
    let path = PathBuf::from(OsStr::from_bytes(path));
    // A path that is empty or `/` would be a mistake of the system with bad consequences.
    (path.components().count() > 2).then_some(path)
}

#[cfg(not(target_os = "macos"))]
fn folder_of_user() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_folders_for_temporary_files_count_and_links_do_not_help() {
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        let inside = |name: &str| folder.path().join(name);
        assert!(is_temporary(folder.path()));
        assert!(is_temporary(&inside("not/there/yet")));
        std::os::unix::fs::symlink("/usr", inside("link")).unwrap();
        std::os::unix::fs::symlink("/usr/nowhere", inside("broken")).unwrap();
        for path in [
            inside("link/x"),
            inside("../../usr"),
            "/".into(),
            "/usr/x".into(),
            "/tmpx".into(),
            "tmp/x".into(),
            env!("CARGO_MANIFEST_DIR").into(),
        ] {
            assert!(!is_temporary(&path), "{}", path.display());
        }
    }

    #[test]
    fn a_link_into_a_temporary_folder_is_noticed_where_nobody_expects_one() {
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        let own = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let link = own.path().join("state");
        assert!(!leads_into_temporary(&link));
        std::os::unix::fs::symlink(folder.path(), &link).unwrap();
        assert!(leads_into_temporary(&link));
        assert!(leads_into_temporary(&link.join("engine.sock")));
        assert!(!leads_into_temporary(folder.path()));
        assert!(!leads_into_temporary(
            &folder.path().canonicalize().unwrap()
        ));
        assert_eq!(
            resolved(&link.join("a/b")),
            folder.path().canonicalize().unwrap().join("a/b")
        );
        assert_eq!(
            resolved(folder.path()),
            folder.path().canonicalize().unwrap()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_folder_that_macos_gives_each_user_counts() {
        let folder = folder_of_user().unwrap();
        assert!(folder.is_absolute() && is_temporary(&folder.join("x")));
    }
}
