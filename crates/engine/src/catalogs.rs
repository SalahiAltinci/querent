//! Remembers the catalogs, and loads them and definitions over sessions of its own, so that
//! both work while the user's session is busy.

use std::{
    collections::{HashMap, VecDeque},
    hash::{BuildHasher, RandomState},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures_util::FutureExt;
use querent_core::{
    Error, ErrorKind, Profile, Purpose, Secret, Session,
    catalog::{Catalog, ObjectPath},
};
use querent_protocol::{RpcError, methods::ProfileVersion};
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
/// How long a failure answers further requests. Completion asks with every key that is typed.
pub const KEEP_FAILURE: Duration = Duration::from_secs(10);
/// The same after a wrong password. Many servers lock an account after a few of them.
pub const KEEP_REFUSAL: Duration = Duration::from_secs(10 * 60);

/// Changes that somebody makes without Querent show only in a new catalog. An agent believes what
/// it reads, and doesn't know the database as the user does.
const OLDEST_FOR_AGENTS: Duration = Duration::from_secs(5 * 60);

/// How many definitions are kept for each connection, and how many bytes they may have together.
const KEPT_DEFINITIONS: usize = 50;
const KEPT_BYTES: usize = 4 << 20;

/// Something that makes a client's idea of the databases outdated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The objects of this connection.
    Catalog(String),
    /// The SSH key is open now, so connections that couldn't be read may work.
    Unlocked,
}

/// Tells whether a profile has been edited, because then it can mean another database or have
/// the right password at last. A hash with a random key, so that no password is kept.
pub type Version = ProfileVersion;

pub struct Catalogs {
    /// What agents see can differ, because they may sign in as another user.
    entries: Mutex<HashMap<(String, Purpose), Arc<Entry>>>,
    changes: broadcast::Sender<Change>,
    key: RandomState,
}

impl Default for Catalogs {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            // Whoever is this far behind only learns that something was missed.
            changes: broadcast::channel(64).0,
            key: RandomState::new(),
        }
    }
}

#[derive(Default)]
struct Entry {
    cached: Mutex<Cached>,
    /// Whoever holds this lock talks to the database.
    session: Arc<AsyncMutex<Option<Open>>>,
}

#[derive(Default)]
struct Cached {
    profile: Option<Version>,
    catalog: Option<Arc<Catalog>>,
    loaded: Option<Instant>,
    changed: Option<Instant>,
    /// The last attempt, if it failed.
    failure: Option<Failure>,
    /// The last ones, the newest at the end. For hover, which doesn't wait for a slow database.
    definitions: VecDeque<Definition>,
}

struct Definition {
    profile: Version,
    asked: Instant,
    object: ObjectPath,
    sql: String,
}

impl Cached {
    fn keep(&mut self, new: Definition) {
        self.definitions.retain(|old| old.object != new.object);
        self.definitions.push_back(new);
        let bytes = |all: &VecDeque<Definition>| all.iter().map(|one| one.sql.len()).sum::<usize>();
        while self.definitions.len() > KEPT_DEFINITIONS || bytes(&self.definitions) > KEPT_BYTES {
            self.definitions.pop_front();
        }
    }

    /// One that was asked for after the last change and the last look at the catalog: whoever reads
    /// that again wants to see what others have changed.
    fn definition(&self, profile: Version, object: &ObjectPath) -> Option<&str> {
        let found = self.definitions.iter().find(|one| one.object == *object)?;
        let is_current = found.profile == profile
            && Some(found.asked) > self.changed
            && Some(found.asked) >= self.loaded;
        is_current.then_some(found.sql.as_str())
    }
}

struct Failure {
    profile: Version,
    started: Instant,
    ended: Instant,
    /// There was not even a connection, so it also answers requests for a definition.
    connecting: bool,
    error: Error,
}

struct Open {
    session: Box<dyn Session>,
    profile: Version,
    used: Instant,
    /// It has answered before.
    reused: bool,
}

impl Entry {
    fn cached(&self) -> MutexGuard<'_, Cached> {
        self.cached.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What a new load would bring anyway: the catalog, if nothing has changed since it was
    /// loaded, or a failure that is still young. With `since` only what was asked for later.
    fn known(
        &self,
        profile: Version,
        purpose: Purpose,
        since: Option<Instant>,
    ) -> Option<Result<Arc<Catalog>, Error>> {
        let cached = self.cached();
        let fresh = cached.profile == Some(profile)
            && cached.loaded >= since
            && (purpose == Purpose::User
                || cached
                    .loaded
                    .is_some_and(|loaded| loaded.elapsed() < OLDEST_FOR_AGENTS))
            && cached.loaded > cached.changed;
        if let Some(catalog) = cached.catalog.as_ref().filter(|_| fresh) {
            return Some(Ok(Arc::clone(catalog)));
        }
        let failure = cached.failure.as_ref()?;
        failure
            .holds(profile, since)
            .then(|| Err(failure.error.clone()))
    }

    /// Why there was no connection a moment ago.
    fn no_connection(&self, profile: Version) -> Option<Error> {
        let cached = self.cached();
        let failure = cached.failure.as_ref()?;
        (failure.connecting && failure.holds(profile, None)).then(|| failure.error.clone())
    }
}

impl Failure {
    fn new(profile: Version, started: Instant, connecting: bool, error: &Error) -> Self {
        Self {
            profile,
            started,
            ended: Instant::now(),
            connecting,
            error: error.clone(),
        }
    }

    fn holds(&self, profile: Version, since: Option<Instant>) -> bool {
        let keep = match self.error.kind {
            ErrorKind::Authentication => KEEP_REFUSAL,
            _ => KEEP_FAILURE,
        };
        self.profile == profile
            && match since {
                Some(since) => self.started >= since,
                None => self.ended.elapsed() < keep,
            }
    }
}

/// The refusal of a login for agents is remembered with the login, see `signins.rs`. Another
/// connection may have the same one, and then it ends for both at the same time.
fn is_kept_here(error: &Error, purpose: Purpose) -> bool {
    purpose == Purpose::User || error.kind != ErrorKind::Authentication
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
            self.entry(connection, purpose).cached().changed = Some(Instant::now());
        }
        self.announce(Change::Catalog(connection.to_owned()));
    }

    /// Somebody has just signed in, so an older failure means nothing any more.
    pub fn mark_reachable(&self, connection: &str, purpose: Purpose) {
        self.entry(connection, purpose).cached().failure = None;
    }

    /// Somebody has just signed in at an SSH server. Any connection may lead through it, and one
    /// more attempt for the others does no harm.
    pub fn forget_failures(&self) {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        for entry in entries.values() {
            entry.cached().failure = None;
        }
    }

    pub fn version(&self, profile: &Profile) -> Version {
        let login = profile.agent_login.as_ref();
        let agent = login.and_then(|login| login.password.as_ref());
        let passwords = [profile.password.as_ref(), agent].map(|secret| secret.map(Secret::expose));
        // The passwords and the values of the options are missing in what is printed.
        let printed = format!("{profile:?}");
        ProfileVersion(self.key.hash_one((printed, passwords, &profile.options)))
    }

    /// What [`Engine::definition`] has found before, unless it can have changed since.
    pub fn kept_definition(
        &self,
        connection: &str,
        profile: &Profile,
        purpose: Purpose,
        object: &ObjectPath,
    ) -> Option<String> {
        let version = self.version(profile);
        let entry = self.entry(connection, purpose);
        let cached = entry.cached();
        cached.definition(version, object).map(str::to_owned)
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
        let version = self.catalogs.version(&profile);
        let since = refresh.then(Instant::now);
        if let Some(known) = entry.known(version, purpose, since) {
            return Ok(known?);
        }
        // Waiting is up to the client: once it has lost patience, nobody needs its turn.
        let mut open = Arc::clone(&entry.session).lock_owned().await;
        // Somebody else may have loaded it while this request waited.
        if let Some(known) = entry.known(version, purpose, since) {
            return Ok(known?);
        }
        let engine = Arc::clone(self);
        let connection = connection.to_owned();
        // On its own, so that a client that loses patience doesn't throw away work that has
        // begun, which the next request would start again.
        let load = tokio::spawn(async move {
            let started = Instant::now();
            let load = engine.load(&connection, &entry, &mut open, &profile, purpose);
            let loaded = AssertUnwindSafe(load).catch_unwind().await;
            let loaded = loaded.unwrap_or_else(|_| {
                Err(Error::new(
                    ErrorKind::Internal,
                    "loading the catalog made a part of the engine crash. The log says where",
                ))
            });
            let mut differs = false;
            let loaded = match loaded {
                Ok(catalog) => {
                    info!(
                        connection,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "catalog loaded"
                    );
                    let catalog = Arc::new(catalog);
                    let mut cached = entry.cached();
                    let old = cached.catalog.replace(Arc::clone(&catalog));
                    cached.profile = Some(version);
                    cached.loaded = Some(started);
                    cached.failure = None;
                    differs = old.is_some_and(|old| old != catalog);
                    Ok(catalog)
                }
                Err(error) => {
                    // Unless it is known already, because there was not even a connection.
                    let mut cached = entry.cached();
                    if is_kept_here(&error, purpose)
                        && cached
                            .failure
                            .as_ref()
                            .is_none_or(|old| old.started < started)
                    {
                        cached.failure = Some(Failure::new(version, started, false, &error));
                    }
                    Err(error)
                }
            };
            let kept = open.is_some();
            // Not earlier: whoever is next must find the outcome.
            drop(open);
            if kept {
                engine.close_later(&entry);
            }
            if differs {
                engine.catalogs.announce(Change::Catalog(connection));
            }
            loaded
        });
        Ok(load
            .await
            .map_err(|_| internal("loading the catalog failed"))??)
    }

    async fn load(
        self: &Arc<Self>,
        connection: &str,
        entry: &Entry,
        open: &mut Option<Open>,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Catalog, Error> {
        loop {
            let mut database = self
                .take_open(connection, entry, open, profile, purpose)
                .await?;
            let answer = in_time(database.session.catalog()).await?;
            let answer = answer.map_err(Error::while_connected);
            if !put_back(open, database, answer.is_err()) {
                return answer;
            }
        }
    }

    pub async fn definition(
        self: &Arc<Self>,
        connection: &str,
        profile: Profile,
        purpose: Purpose,
        object: ObjectPath,
    ) -> Result<String, RpcError> {
        let entry = self.catalogs.entry(connection, purpose);
        let version = self.catalogs.version(&profile);
        if let Some(error) = entry.no_connection(version) {
            return Err(error.into());
        }
        let mut open = Arc::clone(&entry.session).lock_owned().await;
        if let Some(error) = entry.no_connection(version) {
            return Err(error.into());
        }
        let engine = Arc::clone(self);
        let connection = connection.to_owned();
        // On its own, so that the session survives when the client loses patience.
        let load = tokio::spawn(async move {
            let asked = Instant::now();
            let sql = loop {
                let mut database = engine
                    .take_open(&connection, &entry, &mut open, &profile, purpose)
                    .await?;
                let answer = in_time(database.session.definition(&object)).await?;
                let answer = answer.map_err(Error::while_connected);
                if !put_back(&mut open, database, answer.is_err()) {
                    break answer;
                }
            };
            drop(open);
            if let Ok(sql) = &sql {
                entry.cached().keep(Definition {
                    profile: version,
                    asked,
                    object,
                    sql: sql.clone(),
                });
            }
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
        self: &Arc<Self>,
        connection: &str,
        entry: &Entry,
        open: &mut Option<Open>,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Open, Error> {
        let version = self.catalogs.version(profile);
        if let Some(open) = open.take().filter(|open| open.profile == version) {
            return Ok(Open {
                reused: true,
                ..open
            });
        }
        let started = Instant::now();
        let connected = self.sign_in(connection, profile, purpose).await;
        entry.cached().failure = connected
            .as_ref()
            .err()
            .filter(|error| is_kept_here(error, purpose))
            .map(|error| Failure::new(version, started, true, error));
        Ok(Open {
            session: connected?,
            profile: version,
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

#[cfg(test)]
mod tests {
    use querent_core::{DatabaseKind, Login, catalog::ObjectKind};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_agent_gets_no_old_catalog() {
        let version = Catalogs::default().version(&Profile::new(DatabaseKind::Demo));
        let entry = Entry::default();
        *entry.cached() = Cached {
            profile: Some(version),
            catalog: Some(Arc::default()),
            loaded: Some(Instant::now()),
            ..Cached::default()
        };
        let known = |purpose| entry.known(version, purpose, None).is_some();
        tokio::time::advance(OLDEST_FOR_AGENTS - Duration::from_secs(1)).await;
        assert!(known(Purpose::Agent) && known(Purpose::User));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!known(Purpose::Agent) && known(Purpose::User));
    }

    #[tokio::test(start_paused = true)]
    async fn a_definition_is_kept_until_the_catalog_changes() {
        let catalogs = Catalogs::default();
        let profile = Profile::new(DatabaseKind::Demo);
        let object = |name: &str| ObjectPath {
            kind: ObjectKind::Relation,
            schema: "shop".to_owned(),
            name: name.to_owned(),
            relation: None,
            signature: None,
        };
        let keep = |name: &str, sql: String| {
            let entry = catalogs.entry("demo", Purpose::User);
            entry.cached().keep(Definition {
                profile: catalogs.version(&profile),
                asked: Instant::now(),
                object: object(name),
                sql,
            });
        };
        let kept = |name: &str, profile: &Profile, purpose| {
            catalogs.kept_definition("demo", profile, purpose, &object(name))
        };
        keep("a", "old".to_owned());
        keep("a", "new".to_owned());
        assert_eq!(kept("a", &profile, Purpose::User).as_deref(), Some("new"));
        // An agent can see less, and another database has another table.
        assert_eq!(kept("a", &profile, Purpose::Agent), None);
        let mut other = profile.clone();
        other.database = Some("other".to_owned());
        assert_eq!(kept("a", &other, Purpose::User), None);

        tokio::time::advance(Duration::from_secs(1)).await;
        catalogs.mark_changed("demo");
        assert_eq!(kept("a", &profile, Purpose::User), None);
        tokio::time::advance(Duration::from_secs(1)).await;
        keep("a", "changed".to_owned());
        assert!(kept("a", &profile, Purpose::User).is_some());
        tokio::time::advance(Duration::from_secs(1)).await;
        let entry = catalogs.entry("demo", Purpose::User);
        entry.cached().loaded = Some(Instant::now());
        assert_eq!(kept("a", &profile, Purpose::User), None);

        for number in 0..=KEPT_DEFINITIONS {
            keep(&number.to_string(), "x".to_owned());
        }
        assert_eq!(kept("0", &profile, Purpose::User), None);
        assert!(kept("1", &profile, Purpose::User).is_some());
        keep("large", "x".repeat(KEPT_BYTES));
        assert!(kept("large", &profile, Purpose::User).is_some());
        assert_eq!(kept("1", &profile, Purpose::User), None);
        keep("too large", "x".repeat(KEPT_BYTES + 1));
        assert_eq!(kept("too large", &profile, Purpose::User), None);
    }

    #[test]
    fn a_new_password_or_option_makes_another_version_of_a_profile() {
        let catalogs = Catalogs::default();
        let with = |password: &str, agent: &str| {
            let secret = |text: &str| Some(Secret::new(text.to_owned()));
            catalogs.version(&Profile {
                password: secret(password),
                agent_login: Some(Login {
                    user: "agent".to_owned(),
                    password: secret(agent),
                }),
                ..Profile::new(DatabaseKind::Demo)
            })
        };
        assert!(with("a", "b") == with("a", "b"));
        assert!(with("a", "b") != with("c", "b"));
        assert!(with("a", "b") != with("a", "c"));

        let with_option = |value: &str| {
            let mut profile = Profile::new(DatabaseKind::Demo);
            profile.options.insert("x".to_owned(), value.to_owned());
            catalogs.version(&profile)
        };
        assert!(with_option("a") == with_option("a"));
        assert!(with_option("a") != with_option("b"));
    }
}
