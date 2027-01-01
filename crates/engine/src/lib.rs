//! The engine: the one process that holds connections and passwords. Editors, agents and the
//! shell are clients of its socket. See "Engine lifecycle" and "Protocol" in `docs/design.md`.

mod approval;
mod arrange;
pub mod caller;
mod catalogs;
mod client;
mod explain;
pub mod export;
mod fenced;
mod host;
mod language;
mod log;
mod order;
mod origin;
mod policy;
mod presence;
mod process;
mod results;
mod room;
mod same;
mod save;
mod session;
mod signins;
mod startup;
mod transfer;
mod tunnel;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use querent_core::{
    Driver, Error, ErrorKind, Profile, ProfileStore, Purpose, Session, StoreError, is_valid_name,
};
use querent_protocol::{RpcError, START_TIMEOUT, code};
use tokio::{
    net::{UnixStream, unix::OwnedWriteHalf},
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, SemaphorePermit},
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{info, warn};

use self::{
    approval::Approvals,
    caller::Sign,
    catalogs::Catalogs,
    fenced::Fenced,
    policy::{Need, Role},
    presence::Presence,
    signins::SignIns,
    startup::Listening,
    tunnel::{Eager, Explained, Tunneled, Tunnels},
};

pub use origin::Origin;
pub use querent_core::is_temporary;
pub use startup::{StartError, is_engine_of};
pub use tunnel::end_login;

pub const IDLE_EXIT: Duration = Duration::from_secs(30 * 60);

/// The clock can't count further than some centuries.
const LONGEST_IDLE: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// How long sessions get to roll back when the engine ends.
const GOODBYE: Duration = Duration::from_secs(10);
// A client that starts the next engine waits until this one has ended.
const _: () = assert!(GOODBYE.as_secs() * 2 <= START_TIMEOUT.as_secs());

pub struct Files {
    pub config_dir: PathBuf,
    pub ssh_key: PathBuf,
}

/// How many connection files agents read at the same time.
const LOADS_OF_AGENTS: usize = 4;

pub struct Options {
    /// Holds the socket, the lock file and the log.
    pub state_dir: PathBuf,
    pub store: Arc<dyn ProfileStore>,
    /// What `store` reads. Clients that would use other files are told. `None` to accept all.
    pub files: Option<Files>,
    pub drivers: Vec<Arc<dyn Driver>>,
    /// Exit after this long without clients.
    pub idle_exit: Duration,
    /// Send what this process logs to a file in the state folder, and nothing about a crash to
    /// the terminal but its place. This is for the whole process.
    pub log: bool,
    /// Believe clients who say that they aren't an agent, without looking at their process. Only
    /// for tests, which an agent may run. No setting of the `querent` program leads here, and
    /// such an engine only starts in a folder for temporary files.
    pub trust_clients: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It ran and was stopped, or nobody needed it any more.
    Finished,
    /// Another engine is running in the same state folder.
    AlreadyRunning,
}

/// Finds out why the program behind a client counts as an agent, if it does.
type Look = fn(Option<i32>) -> Option<Sign>;

/// What all clients share.
struct Engine {
    store: Arc<dyn ProfileStore>,
    drivers: Vec<Arc<dyn Driver>>,
    approvals: Approvals,
    catalogs: Catalogs,
    sign_ins: SignIns,
    tunnels: Tunnels,
    files: Option<Files>,
    look: Look,
    /// Who has started this engine, if that limits it.
    origin: Origin,
    loads_of_agents: Semaphore,
    language: Arc<language::Shared>,
    started: Instant,
    clients: AtomicUsize,
    sessions: AtomicUsize,
    next_id: AtomicU64,
    /// Tasks that must finish before the process ends, because they roll back transactions.
    workers: TaskTracker,
    stop: CancellationToken,
    /// The connections of clients that have asked for the end. They end last of all.
    farewell: Mutex<Vec<OwnedWriteHalf>>,
}

/// Whose configuration, keys and ssh-agent the tunnels use. Whoever keeps the connection files among
/// temporary ones is trying something out, and what belongs to the user has no part in that.
fn ssh_files(files: Option<&Files>, trust_clients: bool) -> tunnel::Files {
    match files {
        Some(files) if trust_clients || is_temporary(&files.config_dir) => {
            tunnel::Files::Only(files.config_dir.join("ssh"))
        }
        None if trust_clients => tunnel::Files::None,
        _ => tunnel::Files::OfUser,
    }
}

/// Runs until somebody stops the engine or nobody has used it for a while.
pub async fn run(options: Options) -> Result<Outcome, StartError> {
    if options.trust_clients && !is_temporary(&options.state_dir) {
        return Err(StartError::Trusting(options.state_dir));
    }
    let Some(mut listening) = Listening::start(&options.state_dir)? else {
        return Ok(Outcome::AlreadyRunning);
    };
    // Only now, because the log could belong to an engine that is running.
    if options.log {
        log::start(&options.state_dir)?;
    }
    let idle_exit = options.idle_exit.min(LONGEST_IDLE);
    let mut terminate = signal(SignalKind::terminate()).map_err(StartError::Signal)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(StartError::Signal)?;
    let store = match &options.files {
        // The folders were temporary when it started. They have to stay it.
        Some(files) if options.trust_clients => Fenced::around(options.store, files),
        _ => options.store,
    };
    let mut engine = Engine::new(store, options.drivers, |_| None);
    let ssh_files = ssh_files(options.files.as_ref(), options.trust_clients);
    engine.tunnels = Tunnels::new(&options.state_dir, ssh_files);
    engine.files = options.files;
    engine.approvals = Approvals::new(Presence::new(options.trust_clients, &options.state_dir));
    if !options.trust_clients {
        engine.look = caller::sign_of;
        engine.origin = Origin::find();
    }
    info!(pid = std::process::id(), "engine started");
    if let Some(note) = engine.origin.note() {
        warn!("{note}");
    }
    let engine = Arc::new(engine);

    let mut clients = JoinSet::new();
    let mut unused_since = Instant::now();
    let reason = loop {
        tokio::select! {
            accepted = listening.accept() => match accepted {
                Ok(stream) => admit(&engine, &mut clients, stream),
                Err(error) => {
                    // Usually too many open files. Trying again at once would only burn time.
                    warn!(%error, "cannot accept a client");
                    sleep(Duration::from_millis(100)).await;
                }
            },
            Some(_) = clients.join_next() => {
                if clients.is_empty() {
                    unused_since = Instant::now();
                }
            }
            () = sleep_until(unused_since + idle_exit), if clients.is_empty() => {
                match listening.stop_if_unused() {
                    Ok(late) if late.is_empty() => break "unused",
                    Ok(late) => {
                        for stream in late {
                            admit(&engine, &mut clients, stream);
                        }
                    }
                    Err(error) => {
                        warn!(%error, "cannot listen again");
                        break "broken socket";
                    }
                }
            }
            () = engine.stop.cancelled() => break "stopped by a client",
            _ = terminate.recv() => break "SIGTERM",
            _ = interrupt.recv() => break "SIGINT",
        }
    };
    info!(reason, "engine ends");
    listening.stop();
    engine.stop.cancel();
    // The end of this process would close it, and the user would type the rest of their password
    // into whatever is behind it.
    engine.approvals.window_closed().await;
    let goodbye = async {
        while clients.join_next().await.is_some() {}
        engine.workers.close();
        engine.workers.wait().await;
    };
    if timeout(GOODBYE, goodbye).await.is_err() {
        warn!("some sessions did not end in time");
    }
    engine.tunnels.close().await;
    // Gives back the lock first: whoever learns about the end may start the next engine.
    drop(listening);
    let mut farewell = engine
        .farewell
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    farewell.clear();
    Ok(Outcome::Finished)
}

fn admit(engine: &Arc<Engine>, clients: &mut JoinSet<()>, stream: UnixStream) {
    let peer = match stream.peer_cred() {
        Ok(peer) => peer,
        Err(error) => {
            warn!(%error, "cannot tell who connects");
            return;
        }
    };
    // SAFETY: `geteuid` has no preconditions.
    if peer.uid() != unsafe { libc::geteuid() } {
        warn!(uid = peer.uid(), "refused a client of another user");
        return;
    }
    clients.spawn(client::serve(Arc::clone(engine), stream, peer.pid()));
}

impl Engine {
    fn new(store: Arc<dyn ProfileStore>, drivers: Vec<Arc<dyn Driver>>, look: Look) -> Self {
        Self {
            store,
            drivers,
            // `run` decides it for a real engine.
            approvals: Approvals::new(Presence::nowhere()),
            catalogs: Catalogs::default(),
            sign_ins: SignIns::default(),
            tunnels: Tunnels::none(),
            files: None,
            look,
            origin: Origin::Fine,
            loads_of_agents: Semaphore::new(LOADS_OF_AGENTS),
            language: Arc::default(),
            started: Instant::now(),
            clients: AtomicUsize::new(0),
            sessions: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
            workers: TaskTracker::new(),
            stop: CancellationToken::new(),
            farewell: Mutex::default(),
        }
    }

    /// Waits until few enough agents read connection files. The caller keeps the place until its
    /// answer may go out. Otherwise many requests at once would take longer for names that exist,
    /// because decrypting keeps the computer busy, and tell them from missing ones.
    async fn place_to_load(&self, role: Role) -> Option<SemaphorePermit<'_>> {
        match role {
            Role::User => None,
            // It is never closed, so this can't fail.
            Role::Agent => self.loads_of_agents.acquire().await.ok(),
        }
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Reads a profile for a client that needs it for this.
    async fn profile(&self, role: Role, name: &str, need: Need) -> Result<Profile, RpcError> {
        let _place = self.place_to_load(role).await;
        // Not before, because the place could be free after a time that isn't a whole step.
        let started = Instant::now();
        let owned = name.to_owned();
        let (loaded, locked) = self
            .with_store(move |store| {
                let loaded = if is_valid_name(&owned) {
                    store.load(&owned)
                } else {
                    Err(StoreError::NotFound(owned))
                };
                (loaded, store.is_locked())
            })
            .await?;
        let profile = loaded
            .map_err(|error| store_error(error, name))
            .and_then(|profile| {
                policy::check_connection(role, name, &profile, need)?;
                Ok(profile)
            })
            .map_err(|error| policy::hide_name(role, name, locked, error));
        if profile.is_err() {
            policy::hide_time(role, started).await;
        }
        profile
    }

    /// Runs something slow with the store, without holding up anybody else.
    async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn ProfileStore) -> T + Send + 'static,
    ) -> Result<T, RpcError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || work(&*store))
            .await
            .map_err(|_| internal("reading the connection files failed"))
    }

    /// Only for `signins.rs`.
    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
        eager: Eager,
    ) -> Result<Box<dyn Session>, Error> {
        let kind = profile.kind;
        let driver = self.drivers.iter().find(|driver| driver.kind() == kind);
        let Some(driver) = driver else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("this version of Querent can't connect to {kind} databases yet"),
            ));
        };
        let Some(ssh) = &profile.ssh else {
            return driver.connect(profile, purpose).await;
        };
        // From here on, connecting without the tunnel would send the password somewhere else.
        if !driver.knows_tunnels() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("this version of Querent can't reach {kind} databases through SSH yet"),
            ));
        }
        let port = profile.port.or(kind.default_port());
        let (Some(host), Some(port)) = (&profile.host, port) else {
            return Err(Error::new(
                ErrorKind::Profile,
                "a connection through SSH needs the `host` of the database, as the SSH server \
                 sees it",
            ));
        };
        let mut attempts = 3;
        loop {
            attempts -= 1;
            let reached = self.tunnels.reach(ssh, host, port, eager).await?;
            let through = Profile {
                tunnel_socket: Some(reached.socket.clone()),
                ..profile.clone()
            };
            let error = match driver.connect(&through, purpose).await {
                Ok(session) => return Ok(Box::new(Tunneled::new(session, reached.lease))),
                Err(error) => error,
            };
            match reached.explain(error).await {
                Explained::Database(error) => return Err(error),
                // Its network was gone, and nobody had noticed.
                Explained::Broken {
                    is_reused: true, ..
                } if attempts > 0 => {}
                Explained::Broken { error, .. } => return Err(error),
            }
        }
    }
}

fn store_error(error: StoreError, name: &str) -> RpcError {
    match error {
        StoreError::Locked => policy::locked(),
        StoreError::NotFound(_) => policy::no_such_connection(name),
        StoreError::WrongPassphrase => RpcError::new(code::REFUSED, error.to_string()),
        StoreError::Other(message) => RpcError::new(code::INTERNAL_ERROR, message),
    }
}

fn internal(message: &str) -> RpcError {
    RpcError::new(code::INTERNAL_ERROR, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnels_of_an_engine_with_temporary_files_leave_the_ssh_folder_of_the_user_alone() {
        let files = |folder: &str| Files {
            config_dir: folder.into(),
            ssh_key: "/usr/me/.ssh/id_ed25519".into(),
        };
        let usual = files("/usr/me/.config/querent");
        assert_eq!(ssh_files(Some(&usual), false), tunnel::Files::OfUser);
        assert_eq!(ssh_files(None, false), tunnel::Files::OfUser);
        let own = tunnel::Files::Only("/tmp/q/ssh".into());
        for trust_clients in [false, true] {
            assert_eq!(ssh_files(Some(&files("/tmp/q")), trust_clients), own);
        }
        assert_eq!(ssh_files(None, true), tunnel::Files::None);
    }
}
