//! `querent mcp`: tools for AI agents, on stdin and stdout.

use querent_protocol::Connector;

use crate::{Failure, client::block_on};

/// The agent starts this program itself. For Claude Code: `claude mcp add querent -- querent mcp`
#[derive(clap::Args)]
pub struct Args {}

pub fn run(_args: Args) -> Result<(), Failure> {
    let connector = Connector::from_environment()?;
    Ok(block_on(querent_mcp::serve(connector))??)
}
