//! `querent` for the tests, which play a person although an agent may have started them. This one
//! believes its callers, so it only works with folders and a key inside of a folder for temporary
//! files, where nothing of the user is.

use std::{env, path::Path, process::ExitCode};

use querent_engine::is_temporary;

fn main() -> ExitCode {
    let needed = ["QUERENT_CONFIG_DIR", "QUERENT_STATE_DIR", "QUERENT_SSH_KEY"];
    for name in needed {
        if !env::var_os(name).is_some_and(|path| is_temporary(Path::new(&path))) {
            eprintln!("{name} has to be a path in a folder for temporary files");
            return ExitCode::FAILURE;
        }
    }
    let socket = env::var_os("QUERENT_SOCKET");
    if socket.is_some_and(|path| !is_temporary(Path::new(&path))) {
        eprintln!("QUERENT_SOCKET has to be in a folder for temporary files");
        return ExitCode::FAILURE;
    }
    querent_cli::main(true)
}
