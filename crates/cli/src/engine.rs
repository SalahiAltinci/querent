//! `querent engine`: becomes the engine.

use std::{sync::Arc, time::Duration};

use querent_core::{demo::WithDemo, paths};
use querent_engine::{IDLE_EXIT, Options, Outcome};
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
    let state_dir = paths::state_dir()?;
    let vault = Vault::new(paths::config_dir()?, paths::ssh_key()?);
    let demo = std::env::var("QUERENT_DEMO").ok();
    let options = Options {
        state_dir,
        store: Arc::new(WithDemo::new(vault, demo.as_deref())),
        drivers: drivers::all(),
        idle_exit: Duration::from_secs(args.idle_exit),
        log: true,
        trust_clients,
    };
    if block_on(querent_engine::run(options))?? == Outcome::AlreadyRunning {
        // Not an error: whoever starts an engine wants one to run.
        note!("An engine is already running.");
    }
    Ok(())
}
