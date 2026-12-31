//! The `querent` program. Everything is in the library, so that the tests can build a variant.

use std::process::ExitCode;

fn main() -> ExitCode {
    querent_cli::main(false)
}
