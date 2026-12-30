//! `querent connection`: adds, shows and shares connection files. Task 2 fills this in.

use crate::Failure;

#[derive(clap::Args)]
pub struct Args {
    #[arg(trailing_var_arg = true, hide = true)]
    _rest: Vec<String>,
}

pub fn run(_args: Args) -> Result<(), Failure> {
    Err(
        "connection files are not built yet. Set QUERENT_DEMO=1 to try the connection `demo`"
            .into(),
    )
}
