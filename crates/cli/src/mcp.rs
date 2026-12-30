//! `querent mcp`: tools for AI agents. Task 5 fills this in.

use querent_mcp as _;

use crate::Failure;

#[derive(clap::Args)]
pub struct Args {}

pub fn run(_args: Args) -> Result<(), Failure> {
    Err("the tools for agents are not built yet".into())
}
