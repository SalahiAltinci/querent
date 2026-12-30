//! Remembers the catalogs, and loads them and definitions over sessions of its own, so that
//! both work while the user's session is busy.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use querent_core::{
    Error, ErrorKind, Profile, Purpose, Session,
    catalog::{Catalog, ObjectPath},
};
use querent_protocol::RpcError;
use tokio::{
    sync::{Mutex as AsyncMutex, broadcast},
    time::{Instant, sleep, timeout},
};
use tracing::info;

use crate::{Engine, internal};

/// An idle session is only useful for the next few requests, but costs the server something.
const KEEP_SESSION: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const LOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Something that makes a client's idea of the databases outdated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The objects of this connection.
    Catalog(String),
    /// The SSH key is open now, so connections that couldn't be read may work.
    Unlocked,
}

pub struct Catalogs {
    /// What agents see can differ, because they may sign in as another user.
    entries: Mutex<HashMap<(String, Purpose), Arc<Entry>>>,
    changes: broadcast::Sender<Change>,
}

impl Default for Catalogs {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            // Whoever is this far behind only learns that something was missed.
            changes: broadcast::channel(64).0,
        }
    }
}

#[derive(Default)]
struct Entry {
    cached: Mutex<Cached>,
    /// Whoever holds this lock talks to the database.
    session: AsyncMutex<Option<Open>>,
}

#[derive(Default)]
struct Cached {
    /// The profile, printed without its passwords: an edited one can mean another database.
    profile: String,
    catalog: Option<Arc<Catalog>>,
    loaded: Option<Instant>,
    changed: Option<Instant>,
}

struct Open {
    session: Box<dyn Session>,
    profile: String,
    used: Instant,
    /// It has answered before.
    reused: bool,
}

impl Entry {
    /// The catalog, if it was asked for after `since` and nothing has changed after that.
    fn cached(&self, profile: &str, since: Option<Instant>) -> Option<Arc<Catalog>> {
        let cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        let fresh =
            cached.profile == profile && cached.loaded >= since && cached.loaded > cached.changed;
        cached.catalog.clone().filter(|_| fresh)
    }
}

impl Catalogs {
    pub fn changes(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    pub fn announce(&self, change: Change) {
        // It is fine when nobody listens.
        let _ = self.changes.send(change);
    }

    /// Something in this database was created, altered or dropped. The next request for its
    /// catalog loads it again.
    pub fn mark_changed(&self, connection: &str) {
        for purpose in [Purpose::User, Purpose::Agent] {
            let entry = self.entry(connection, purpose);
            let mut cached = entry.cached.lock().unwrap_or_else(PoisonError::into_inner);
            cached.changed = Some(Instant::now());
        }
        self.announce(Change::Catalog(connection.to_owned()));
    }

    fn entry(&self, connection: &str, purpose: Purpose) -> Arc<Entry> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (connection.to_owned(), purpose);
        Arc::clone(entries.entry(key).or_default())
    }
}

impl Engine {
    /// The catalog of a connection that the caller may see.
    pub async fn catalog(
        self: &Arc<Self>,
        connection: &str,
        profile: Profile,
        purpose: Purpose,
        refresh: bool,
    ) -> Result<Arc<Catalog>, RpcError> {
        let entry = self.catalogs.entry(connection, purpose);
        let printed = format!("{profile:?}");
        let since = refresh.then(Instant::now);
        if let Some(catalog) = entry.cached(&printed, since) {
            return Ok(catalog);
        }
        let engine = Arc::clone(self);
        let connection = connection.to_owned();
        // On its own, so that a client that loses patience doesn't throw away the work.
        let load = tokio::spawn(async move {
            let mut open = entry.session.lock().await;
            // Somebody else may have loaded it while this request waited.
            if let Some(catalog) = entry.cached(&printed, since) {
                return Ok(catalog);
            }
            let started = Instant::now();
            let loaded = loop {
                let mut database = engine.take_open(&mut open, &profile, purpose).await?;
                let answer = in_time(database.session.catalog()).await?;
                if !put_back(&mut open, database, answer.is_err()) {
                    break answer;
                }
            };
            drop(open);
            engine.close_later(&entry);
            let loaded = loaded?;
            info!(
                connection,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "catalog loaded"
            );
            let catalog = Arc::new(loaded);
            let differs = {
                let mut cached = entry.cached.lock().unwrap_or_else(PoisonError::into_inner);
                let old = cached.catalog.replace(Arc::clone(&catalog));
                cached.profile = printed;
                cached.loaded = Some(started);
                old.is_some_and(|old| old != catalog)
            };
            if differs {
                engine.catalogs.announce(Change::Catalog(connection));
            }
            Ok(catalog)
        });
        load.await
            .map_err(|_| internal("loading the catalog failed"))?
            .map_err(|error: Error| error.into())
    }

    pub async fn definition(
        self: &Arc<Self>,
        connection: &str,
        profile: Profile,
        purpose: Purpose,
        object: ObjectPath,
    ) -> Result<String, RpcError> {
        let entry = self.catalogs.entry(connection, purpose);
        let engine = Arc::clone(self);
        let load = tokio::spawn(async move {
            let mut open = entry.session.lock().await;
            let sql = loop {
                let mut database = engine.take_open(&mut open, &profile, purpose).await?;
                let answer = in_time(database.session.definition(&object)).await?;
                if !put_back(&mut open, database, answer.is_err()) {
                    break answer;
                }
            };
            drop(open);
            engine.close_later(&entry);
            sql
        });
        load.await
            .map_err(|_| internal("loading the definition failed"))?
            .map_err(|error: Error| error.into())
    }

    /// The session that is still open, or a new one. It leaves its place while it is used, so
    /// that a panic or a timeout drops it.
    async fn take_open(
        &self,
        open: &mut Option<Open>,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Open, Error> {
        let printed = format!("{profile:?}");
        if let Some(open) = open.take().filter(|open| open.profile == printed) {
            return Ok(Open {
                reused: true,
                ..open
            });
        }
        Ok(Open {
            session: self.connect(profile, purpose).await?,
            profile: printed,
            used: Instant::now(),
            reused: false,
        })
    }

    /// Closes the session unless it is used again soon.
    fn close_later(self: &Arc<Self>, entry: &Arc<Entry>) {
        let entry = Arc::clone(entry);
        let stop = self.stop.clone();
        self.workers.spawn(async move {
            tokio::select! {
                () = sleep(KEEP_SESSION) => {}
                () = stop.cancelled() => {}
            }
            let unused = {
                let mut open = entry.session.lock().await;
                open.take_if(|open| stop.is_cancelled() || open.used.elapsed() >= KEEP_SESSION)
            };
            if let Some(open) = unused {
                // Dropping it ends it too, only less politely.
                let _ = timeout(CLOSE_TIMEOUT, open.session.close()).await;
            }
        });
    }
}

async fn in_time<T>(
    question: impl Future<Output = Result<T, Error>>,
) -> Result<Result<T, Error>, Error> {
    timeout(LOAD_TIMEOUT, question).await.map_err(|_| {
        Error::new(
            ErrorKind::Timeout,
            "the database took too long to describe its objects",
        )
    })
}

/// Keeps the session for the next question if it still works. True when the question is worth
/// another try: a firewall or the server has ended the idle connection, but a new one may work.
fn put_back(open: &mut Option<Open>, database: Open, failed: bool) -> bool {
    if database.session.is_lost() {
        return failed && database.reused;
    }
    *open = Some(Open {
        used: Instant::now(),
        ..database
    });
    false
}
