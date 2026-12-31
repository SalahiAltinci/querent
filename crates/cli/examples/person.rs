//! `querent` for the tests, which play a person although an agent may have started them. This one
//! believes its callers, so it only works with folders and a key inside of the folder for
//! temporary files, where nothing of the user is.

use std::{
    env, fs,
    path::{Component, Path, PathBuf},
    process::ExitCode,
};

fn main() -> ExitCode {
    let needed = ["QUERENT_CONFIG_DIR", "QUERENT_STATE_DIR", "QUERENT_SSH_KEY"];
    for name in needed {
        if !env::var_os(name).is_some_and(|path| is_temporary(Path::new(&path))) {
            eprintln!("{name} has to be a path in the folder for temporary files");
            return ExitCode::FAILURE;
        }
    }
    let socket = env::var_os("QUERENT_SOCKET");
    if socket.is_some_and(|path| !is_temporary(Path::new(&path))) {
        eprintln!("QUERENT_SOCKET has to be in the folder for temporary files");
        return ExitCode::FAILURE;
    }
    querent_cli::main(true)
}

/// Follows links. The last parts of the path don't have to exist.
fn is_temporary(path: &Path) -> bool {
    let has_dots = path.components().any(|part| part == Component::ParentDir);
    let real: Option<PathBuf> = path
        .ancestors()
        .filter(|path| path.symlink_metadata().is_ok())
        .find_map(|path| fs::canonicalize(path).ok());
    let temporary = fs::canonicalize(env::temp_dir());
    match (real, temporary) {
        (Some(real), Ok(temporary)) => !has_dots && real.starts_with(temporary),
        _ => false,
    }
}
