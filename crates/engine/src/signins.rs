//! Limits how often and how many agents sign in. A program that tries again and again must not
//! lock the user's account, whichever way it takes: `querent/open`, a fresh catalog, many
//! requests at once, or requests that it cancels.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use querent_core::{Error, ErrorKind, Profile, Purpose, Session};
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

use crate::{
    Engine,
    catalogs::{KEEP_REFUSAL, Version},
    policy,
};

/// Sessions of all agents together. Each of their tools opens one for a moment.
pub const MAX_SESSIONS: usize = 10;

pub struct SignIns {
    connections: Mutex<HashMap<String, Arc<Entry>>>,
    sessions: Arc<Semaphore>,
}

#[derive(Default)]
struct Entry {
    /// Whoever holds this lock is signing in.
    turn: Arc<AsyncMutex<()>>,
    refused: Mutex<Option<Refused>>,
}

struct Refused {
    profile: Version,
    at: Instant,
    error: Error,
}

impl Default for SignIns {
    fn default() -> Self {
        Self {
            connections: Mutex::default(),
            sessions: Arc::new(Semaphore::new(MAX_SESSIONS)),
        }
    }
}

impl SignIns {
    /// `None` when agents have too many sessions already.
    pub fn session(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.sessions).try_acquire_owned().ok()
    }

    /// The user has just signed in with the login that agents use too, so it works.
    pub fn forget(&self, connection: &str) {
        self.entry(connection).set_refused(None);
    }

    fn entry(&self, connection: &str) -> Arc<Entry> {
        let connections = self.connections.lock();
        let mut connections = connections.unwrap_or_else(PoisonError::into_inner);
        Arc::clone(connections.entry(connection.to_owned()).or_default())
    }
}

impl Entry {
    fn set_refused(&self, refused: Option<Refused>) {
        *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = refused;
    }

    fn refused(&self, profile: Version) -> Option<Error> {
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        let refused = refused.as_ref()?;
        (refused.profile == profile && refused.at.elapsed() < KEEP_REFUSAL)
            .then(|| refused.error.clone())
    }
}

impl Engine {
    /// Every connection for a client is made here.
    pub async fn sign_in(
        self: &Arc<Self>,
        connection: &str,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        if purpose == Purpose::User {
            return self.connect(profile, purpose).await;
        }
        let entry = self.sign_ins.entry(connection);
        let version = self.catalogs.version(profile);
        let turn = Arc::clone(&entry.turn).lock_owned().await;
        if let Some(error) = entry.refused(version) {
            return Err(error);
        }
        let engine = Arc::clone(self);
        let profile = profile.clone();
        let connection = connection.to_owned();
        // On its own, so that the outcome is remembered when the client doesn't wait for it.
        let attempt = tokio::spawn(async move {
            let connected = engine.connect(&profile, purpose).await;
            let connected =
                connected.map_err(|error| policy::connecting_failed(&connection, &profile, &error));
            let refused = connected.as_ref().err();
            let refused = refused.filter(|error| error.kind == ErrorKind::Authentication);
            entry.set_refused(refused.map(|error| Refused {
                profile: version,
                at: Instant::now(),
                error: error.clone(),
            }));
            drop(turn);
            connected
        });
        attempt.await.unwrap_or_else(|_| {
            Err(Error::new(
                ErrorKind::Internal,
                "connecting made a part of the engine crash. The log says where",
            ))
        })
    }
}
