//! The `querent` program. Each subcommand has a module of its own.

mod approve;
mod caller;
mod client;
mod connection;
mod control;
mod drivers;
mod engine;
mod explain;
mod export;
mod format;
mod hidden;
mod import;
mod interrupt;
mod lsp;
mod mcp;
mod memory;
mod question;
mod request;
mod run;
mod terminal;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use querent_protocol::ClientError;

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
    /// Show how the database would run a statement
    Explain(explain::Args),
    /// Decide about the changes that AI agents ask for
    Approve(approve::Args),
    /// Ask the user for a change, for AI agents and through a forwarded engine
    Request(request::Args),
    /// Format a file of SQL
    Format(format::Args),
    // The first lines of its documentation, which clap takes for the list of commands too.
    Export(export::Args),
    Import(import::Args),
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
    let result = run_command(command, trust_clients);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Wherever it comes from, what a database says must not look like Querent's words.
            let error = match client::cause(error).downcast::<ClientError>() {
                Ok(error) => run::describe(*error, ""),
                Err(other) => other,
            };
            // The text can quote a database, which may contain anything. First what can't be
            // seen is made visible, then the lines are broken: the other way round they would
            // grow again, and the terminal would break them without their margin.
            let text = terminal::printable_lines(&format!("querent: {error}"));
            terminal::note_wrapped(&text);
            ExitCode::FAILURE
        }
    }
}

fn run_command(command: Command, trust_clients: bool) -> Result<(), Failure> {
    match command {
        Command::Run(args) => run::run(args),
        Command::Explain(args) => explain::run(args),
        Command::Approve(args) => approve::run(args),
        Command::Request(args) => request::run(args),
        Command::Format(args) => format::run(args),
        Command::Export(args) => export::run(args),
        Command::Import(args) => import::run(args),
        Command::Connection(args) => connection::run(args),
        Command::Unlock => control::unlock(),
        Command::Status => control::status(),
        Command::Stop => control::stop(),
        Command::Lsp => lsp::run(),
        Command::Mcp(args) => mcp::run(args),
        Command::Engine(args) => engine::run(args, trust_clients),
    }
}
