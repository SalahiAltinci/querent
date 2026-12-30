//! The log file. It holds no SQL, no rows and no texts of database errors, because all of them
//! can contain secrets.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use tracing::{Level, Metadata, error};
use tracing_subscriber::{
    Layer, filter::filter_fn, fmt::layer, layer::SubscriberExt, util::SubscriberInitExt,
};

use crate::startup::StartError;

const NAME: &str = "engine.log";
const OLD_NAME: &str = "engine.log.old";
/// A log that is larger when the engine starts makes room for a new one.
const MAX_SIZE: u64 = 1024 * 1024;

/// Sends what this process logs to a file in the state folder. Only for the holder of the
/// lock, because it can rename the file.
pub fn start(folder: &Path) -> Result<(), StartError> {
    open(folder).map_err(|error| StartError::File {
        path: folder.join(NAME),
        error,
    })
}

fn open(folder: &Path) -> io::Result<()> {
    let path = folder.join(NAME);
    if fs::metadata(&path).is_ok_and(|found| found.len() > MAX_SIZE) {
        fs::rename(&path, folder.join(OLD_NAME))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    let layer = layer()
        .with_ansi(false)
        .with_writer(file)
        .with_filter(filter_fn(is_wanted));
    // Fails only when there is a log already.
    let _ = tracing_subscriber::registry().with(layer).try_init();
    // The message of a panic can quote data, such as the text that was sliced wrongly.
    std::panic::set_hook(Box::new(|panic| {
        let place = panic.location().map(ToString::to_string);
        error!(place, "a part of the engine crashed");
        // For whoever runs the engine in a terminal. It may be closed by now.
        let place = place.unwrap_or_default();
        let _ = writeln!(io::stderr(), "a part of the engine crashed at {place}");
    }));
    Ok(())
}

/// Only what Querent itself says. Database libraries log statements.
fn is_wanted(metadata: &Metadata<'_>) -> bool {
    metadata.target().starts_with("querent") && *metadata.level() <= Level::INFO
}
