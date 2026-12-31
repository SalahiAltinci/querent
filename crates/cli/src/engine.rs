//! `querent engine`: becomes the engine.

use std::{sync::Arc, time::Duration};

use querent_core::{demo::WithDemo, paths, resolved};
use querent_engine::{Files, IDLE_EXIT, Options, Origin, Outcome};
use querent_vault::Vault;

use crate::{Failure, client::block_on, drivers, memory, terminal::note};

#[derive(clap::Args)]
pub struct Args {
    /// Exit after this many seconds without clients
    #[arg(long, value_name = "SECONDS", default_value_t = IDLE_EXIT.as_secs())]
    idle_exit: u64,
}

pub fn run(args: Args, trust_clients: bool) -> Result<(), Failure> {
    memory::protect()?;
    // Once and for all. A link that somebody changes later leads this engine nowhere else.
    let state_dir = resolved(&paths::state_dir()?);
    let config_dir = resolved(&paths::config_dir()?);
    let ssh_key = resolved(&paths::ssh_key()?);
    let vault = Vault::new(config_dir.clone(), ssh_key.clone());
    let demo = std::env::var("QUERENT_DEMO").ok();
    let options = Options {
        state_dir,
        store: Arc::new(WithDemo::new(vault, demo.as_deref())),
        files: Some(Files {
            config_dir,
            ssh_key,
        }),
        drivers: drivers::all(),
        idle_exit: Duration::from_secs(args.idle_exit),
        log: true,
        trust_clients,
    };
    // The log has it too, but nobody looks there without a reason.
    if !trust_clients && let Some(problem) = Origin::find().note() {
        note!(
            "Note: {}.",
            crate::terminal::printable(&problem.to_string())
        );
    }
    if block_on(querent_engine::run(options))?? == Outcome::AlreadyRunning {
        // Not an error: whoever starts an engine wants one to run.
        note!("An engine is already running.");
    }
    Ok(())
}
