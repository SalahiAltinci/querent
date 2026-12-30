//! Memory for answers that a client hasn't read yet. A client that sends but doesn't read
//! could otherwise fill the engine with them.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// For all answers of one client together. Enough for one answer of any size.
const ALL: usize = 64 * 1024 * 1024;
const UNIT: usize = 1024;

#[derive(Clone)]
pub struct Room {
    free: Arc<Semaphore>,
    /// Fires when the client goes away.
    gone: CancellationToken,
}

/// Belongs to one answer, until it is written to the socket.
pub type Taken = OwnedSemaphorePermit;

impl Room {
    pub fn new(gone: CancellationToken) -> Self {
        Self {
            free: Arc::new(Semaphore::new(ALL / UNIT)),
            gone,
        }
    }

    /// Waits until the client has read enough of the earlier answers. `None` when it has gone.
    pub async fn take(&self, bytes: usize) -> Option<Taken> {
        let units = bytes.min(ALL).div_ceil(UNIT) as u32;
        let free = Arc::clone(&self.free).acquire_many_owned(units);
        self.gone.run_until_cancelled(free).await?.ok()
    }
}
