//! Limits how often and how many agents sign in. A program that tries again and again must not
//! lock the user's account, whichever way it takes: `querent/open`, a fresh catalog, many
//! requests at once, requests that it cancels, or several connections with the same login.

use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use querent_core::{Error, ErrorKind, Profile, Purpose, Secret, Session};
use querent_protocol::RpcError;
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

use crate::{
    Engine,
    catalogs::{KEEP_FAILURE, KEEP_REFUSAL},
    policy,
    tunnel::Eager,
};

/// Sessions of all agents together. Each of their tools opens one for a moment.
pub const MAX_SESSIONS: usize = 10;

pub struct SignIns {
    logins: Mutex<HashMap<Login, Arc<Entry>>>,
    sessions: Arc<Semaphore>,
    key: RandomState,
}

/// What a server counts failed attempts for: a user there, and the password. A hash with a random
/// key, so that no password is kept.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Login(u64);

#[derive(Default)]
struct Entry {
    /// Whoever holds this lock is signing in.
    turn: Arc<AsyncMutex<()>>,
    failed: Mutex<Option<Failed>>,
}

struct Failed {
    at: Instant,
    /// As the driver has written it. It can name the host, so it isn't for agents.
    error: Error,
}

/// The right to sign in now.
struct Turn {
    entry: Arc<Entry>,
    _lock: OwnedMutexGuard<()>,
}

impl Default for SignIns {
    fn default() -> Self {
        Self {
            logins: Mutex::default(),
            sessions: Arc::new(Semaphore::new(MAX_SESSIONS)),
            key: RandomState::new(),
        }
    }
}

impl SignIns {
    fn login(&self, profile: &Profile, purpose: Purpose) -> Login {
        let own = (profile.user.as_deref(), profile.password.as_ref());
        let (user, password) = match (purpose, &profile.agent_login) {
            (Purpose::Agent, Some(login)) => (Some(&*login.user), login.password.as_ref()),
            _ => own,
        };
        // Without a server, the database is a file.
        let place = match &profile.host {
            Some(host) => host.to_lowercase(),
            None => format!("{:?}", profile.database),
        };
        Login(self.key.hash_one((
            profile.kind,
            place,
            profile.port.or(profile.kind.default_port()),
            // `localhost` is another server behind each of them.
            &profile.ssh,
            user,
            password.map(Secret::expose),
        )))
    }

    fn entry(&self, login: Login) -> Arc<Entry> {
        let logins = self.logins.lock();
        let mut logins = logins.unwrap_or_else(PoisonError::into_inner);
        Arc::clone(logins.entry(login).or_default())
    }
}

impl Entry {
    fn remember(&self, error: Option<&Error>) {
        let failed = error.map(|error| Failed {
            at: Instant::now(),
            error: error.clone(),
        });
        *self.failed.lock().unwrap_or_else(PoisonError::into_inner) = failed;
    }

    fn failure(&self) -> Option<Error> {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        let failed = failed.as_ref()?;
        let keep = match failed.error.kind {
            ErrorKind::Authentication => KEEP_REFUSAL,
            // Everybody who waits for a turn would wait that long again.
            ErrorKind::Unreachable | ErrorKind::Timeout | ErrorKind::Tunnel => KEEP_FAILURE,
            // The next connection with this login can be to another database.
            _ => Duration::ZERO,
        };
        (failed.at.elapsed() < keep).then(|| failed.error.clone())
    }
}

impl Engine {
    /// Every connection to a database is made here or in the two functions below.
    pub async fn sign_in(
        self: &Arc<Self>,
        connection: &str,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        match purpose {
            Purpose::User => self.log_in(profile, purpose, Eager::No).await,
            Purpose::Agent => {
                let turn = self.turn(connection, profile).await?;
                self.sign_in_agent(turn, connection, profile).await
            }
        }
    }

    /// For a session that an agent keeps. It has a place among the few of them, which it doesn't
    /// take from the others while it waits for a server that doesn't answer.
    pub async fn sign_in_with_place(
        self: &Arc<Self>,
        connection: &str,
        profile: &Profile,
    ) -> Result<(Box<dyn Session>, OwnedSemaphorePermit), RpcError> {
        let turn = self.turn(connection, profile).await?;
        let place = Arc::clone(&self.sign_ins.sessions).try_acquire_owned();
        let place = place.map_err(|_| policy::too_many())?;
        let session = self.sign_in_agent(turn, connection, profile).await?;
        Ok((session, place))
    }

    /// For the user, who may try a login as often as they like. If it works, agents may use it
    /// again at once.
    pub async fn try_login(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        self.log_in(profile, purpose, Eager::Yes).await
    }

    async fn log_in(
        &self,
        profile: &Profile,
        purpose: Purpose,
        eager: Eager,
    ) -> Result<Box<dyn Session>, Error> {
        let session = self.connect(profile, purpose, eager).await;
        let session = session.map_err(|error| self.origin.explain(error))?;
        let login = self.sign_ins.login(profile, purpose);
        self.sign_ins.entry(login).remember(None);
        Ok(session)
    }

    async fn turn(&self, connection: &str, profile: &Profile) -> Result<Turn, Error> {
        let login = self.sign_ins.login(profile, Purpose::Agent);
        let entry = self.sign_ins.entry(login);
        let lock = Arc::clone(&entry.turn).lock_owned().await;
        match entry.failure() {
            Some(error) => Err(policy::connecting_failed(connection, profile, &error)),
            None => Ok(Turn { entry, _lock: lock }),
        }
    }

    async fn sign_in_agent(
        self: &Arc<Self>,
        turn: Turn,
        connection: &str,
        profile: &Profile,
    ) -> Result<Box<dyn Session>, Error> {
        let engine = Arc::clone(self);
        let owned = profile.clone();
        // On its own, so that the outcome is remembered when the client doesn't wait for it.
        let attempt = tokio::spawn(async move {
            let connected = engine.connect(&owned, Purpose::Agent, Eager::No).await;
            turn.entry.remember(connected.as_ref().err());
            drop(turn);
            connected
        });
        let connected = attempt.await.unwrap_or_else(|_| {
            Err(Error::new(
                ErrorKind::Internal,
                "connecting made a part of the engine crash. The log says where",
            ))
        });
        connected.map_err(|error| policy::connecting_failed(connection, profile, &error))
    }
}

#[cfg(test)]
mod tests {
    use querent_core::{DatabaseKind, Login as Names, SshTunnel};

    use super::*;

    #[test]
    fn a_login_is_the_same_whatever_else_a_connection_says() {
        let sign_ins = SignIns::default();
        let secret = |text: &str| Some(Secret::new(text.to_owned()));
        let profile = Profile {
            host: Some("db.example.com".to_owned()),
            user: Some("ada".to_owned()),
            password: secret("a"),
            ..Profile::new(DatabaseKind::Postgres)
        };
        let login = |profile: &Profile| sign_ins.login(profile, Purpose::Agent);
        let same = [
            Profile {
                database: Some("other".to_owned()),
                production: true,
                port: Some(5432),
                host: Some("DB.example.com".to_owned()),
                ..profile.clone()
            },
            Profile {
                user: Some("somebody".to_owned()),
                password: None,
                agent_login: Some(Names {
                    user: "ada".to_owned(),
                    password: secret("a"),
                }),
                ..profile.clone()
            },
        ];
        for other in same {
            assert!(login(&other) == login(&profile), "{other:?}");
        }
        let others = [
            Profile {
                password: secret("b"),
                ..profile.clone()
            },
            Profile {
                port: Some(5433),
                ..profile.clone()
            },
            Profile {
                ssh: Some(SshTunnel {
                    host: "jump".to_owned(),
                    port: None,
                    user: None,
                }),
                ..profile.clone()
            },
            Profile {
                user: Some("bob".to_owned()),
                ..profile.clone()
            },
        ];
        for other in others {
            assert!(login(&other) != login(&profile), "{other:?}");
        }
    }
}
