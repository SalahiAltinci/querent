//! The `querent` program. Each subcommand has a module of its own.

mod caller;
mod client;
mod connection;
mod control;
mod drivers;
mod engine;
mod hidden;
mod interrupt;
mod lsp;
mod mcp;
mod memory;
mod run;
mod terminal;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Safe access to databases for Neovim, AI agents and the shell.
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run one statement and print its result
    Run(run::Args),
    /// Manage the connections
    Connection(connection::Args),
    /// Open the SSH key, so that the engine can read the connection files
    Unlock,
    /// Show what the engine is doing
    Status,
    /// Stop the engine, which closes all sessions
    Stop,
    /// Connect an editor: the Language Server Protocol on stdin and stdout
    Lsp,
    /// Connect an AI agent: the Model Context Protocol on stdin and stdout
    Mcp(mcp::Args),
    /// Run the engine in the foreground. Other commands start it when they need it
    Engine(engine::Args),
}

/// Any error is a text for the user by the time it gets here.
type Failure = Box<dyn std::error::Error>;

/// `trust_clients` turns off the rules for agents, which only the tests may do.
pub fn main(trust_clients: bool) -> ExitCode {
    caller::look(trust_clients);
    let command = Arguments::parse().command;
    let result = prepare(&command).and_then(|()| run_command(command, trust_clients));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // The text can quote a database, which may contain anything.
            terminal::note!("querent: {}", terminal::printable_lines(&error.to_string()));
            ExitCode::FAILURE
        }
    }
}

/// Before a password or a passphrase is in memory.
fn prepare(command: &Command) -> Result<(), Failure> {
    match command {
        Command::Run(_) | Command::Connection(_) | Command::Unlock | Command::Engine(_) => {
            memory::forbid_core_dumps()
                .map_err(|error| format!("cannot turn off core dumps: {error}").into())
        }
        // They only pass messages on, and those have no secrets of Querent in them.
        Command::Status | Command::Stop | Command::Lsp | Command::Mcp(_) => Ok(()),
    }
}

fn run_command(command: Command, trust_clients: bool) -> Result<(), Failure> {
    match command {
        Command::Run(args) => run::run(args),
        Command::Connection(args) => connection::run(args),
        Command::Unlock => control::unlock(),
        Command::Status => control::status(),
        Command::Stop => control::stop(),
        Command::Lsp => lsp::run(),
        Command::Mcp(args) => mcp::run(args),
        Command::Engine(args) => engine::run(args, trust_clients),
    }
}
