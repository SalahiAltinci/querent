//! Reaches databases behind an SSH server. One `ssh` for each server passes on everything for it:
//! it listens at a Unix socket for each database, in a folder that only the user can enter, and
//! the driver connects there. See "SSH tunnels" in `docs/design.md`.

mod mux;
mod session;
mod ssh;

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::Duration,
};

use querent_core::{Error, ErrorKind, SshTunnel};
use tokio::{
    io::AsyncReadExt,
    net::UnixStream,
    sync::{Mutex as AsyncMutex, mpsc, oneshot, watch},
    time::{Instant, sleep, timeout},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{info, warn};

use self::{
    mux::Mux,
    ssh::{Asking, Folder, Running, Watcher},
};

pub use session::Tunneled;
pub use ssh::{Files, askpass, end_login};

/// In the state folder.
const FOLDER: &str = "ssh";
/// For everything until the server has let the user in.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Agents and completion open and close sessions all the time.
const KEEP: Duration = Duration::from_secs(60);
/// The same when somebody has typed a password or a code for it.
const KEEP_LOGIN: Duration = Duration::from_secs(30 * 60);
/// How long a refusal answers those who don't ask for it: completion and agents. Some servers
/// block an address after a few failed attempts.
const KEEP_REFUSAL: Duration = Duration::from_secs(10 * 60);
/// `ssh` gets this long to say goodbye.
const END_TIMEOUT: Duration = Duration::from_secs(2);
/// And this long to add a socket. It starts `ASKPASS` for that, and macOS looks at every new script
/// before it runs for the first time. On a busy computer that alone can take 3 seconds.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(10);
/// Before a tunnel is used again, the server has to answer within this time. A computer that has
/// slept has lost its connections, and `ssh` takes a while to notice.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
/// The same when a new tunnel would need somebody to type a password again.
const ANSWER_TIMEOUT_LOGIN: Duration = Duration::from_secs(10);
/// No file can be there. The server says so at once, which shows that it is alive, and nothing else
/// happens there.
const NOWHERE: &str = "/dev/null/querent";
/// How often to try again, once a second, when a tunnel is dead and there is no network. It takes a
/// moment to come back when a computer wakes up.
const TRIES_WITHOUT_NETWORK: usize = 8;
const POLL: Duration = Duration::from_millis(20);
/// More than any computer has in use. The newest are the most likely to work.
const MOST_AGENTS: usize = 8;

pub struct Tunnels {
    folder: PathBuf,
    files: Files,
    /// How long a tunnel stays that nobody uses.
    keep: Duration,
    /// The same after a sign-in at a terminal.
    keep_login: Duration,
    /// Sockets of the user's ssh-agents, as their programs have named them, the newest last.
    agents: Mutex<Vec<PathBuf>>,
    servers: Mutex<HashMap<SshTunnel, Arc<AsyncMutex<Server>>>>,
    /// Those who look after the tunnels.
    keepers: TaskTracker,
    /// Ends all tunnels, also those in use.
    end: CancellationToken,
}

/// Whoever holds the lock around it is connecting.
#[derive(Default)]
struct Server {
    tunnel: Option<Arc<Tunnel>>,
    failed: Option<Failed>,
}

struct Failed {
    at: Instant,
    /// The server didn't let the user in.
    is_refusal: bool,
    is_offline: bool,
    error: Error,
}

impl From<Error> for Box<Failed> {
    fn from(error: Error) -> Self {
        Self::new(Failed {
            at: Instant::now(),
            is_refusal: false,
            is_offline: false,
            error,
        })
    }
}

/// How much somebody wants a new attempt after one that has failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eager {
    /// The user has just asked for it, and may have changed something.
    Yes,
    No,
}

/// An `ssh` that is connected.
struct Tunnel {
    server: SshTunnel,
    folder: Folder,
    forwards: mpsc::Sender<Forward>,
    usage: watch::Sender<Usage>,
    /// Fires when `ssh` is gone.
    ended: CancellationToken,
    /// How long the server may take to show that it is there.
    patience: Duration,
    /// What `ssh` has said in the end.
    last_words: OnceLock<String>,
    /// Where its log was when the connection was there. What it has said before that, such as that
    /// a password was wrong, explains nothing later.
    log_start: u64,
}

#[derive(Default)]
struct Usage {
    users: usize,
    /// Nobody can use it any more.
    is_closed: bool,
}

struct Forward {
    host: String,
    /// Without one, `host` is a Unix socket there.
    port: Option<u16>,
    answer: oneshot::Sender<io::Result<PathBuf>>,
}

/// Keeps a tunnel open.
pub struct Lease(Arc<Tunnel>);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.usage.send_modify(|usage| usage.users -= 1);
    }
}

/// A database behind a tunnel.
pub struct Reached {
    pub lease: Lease,
    pub socket: PathBuf,
    /// `ssh` was already there, so it can have lost its connection without knowing.
    is_reused: bool,
    log_size: u64,
}

impl Tunnels {
    /// `state_dir` belongs to this engine alone by now.
    pub fn new(state_dir: &Path, files: Files) -> Self {
        let folder = state_dir.join(FOLDER);
        if let Err(error) = ssh::clean_up(&folder) {
            warn!(%error, "cannot prepare the folder for tunnels");
        }
        Self {
            folder,
            files,
            keep: KEEP,
            keep_login: KEEP_LOGIN,
            agents: Mutex::default(),
            servers: Mutex::default(),
            keepers: TaskTracker::new(),
            end: CancellationToken::new(),
        }
    }

    /// For an engine that never makes one.
    pub fn none() -> Self {
        Self {
            folder: PathBuf::new(),
            files: Files::None,
            keep: KEEP,
            keep_login: KEEP_LOGIN,
            agents: Mutex::default(),
            servers: Mutex::default(),
            keepers: TaskTracker::new(),
            end: CancellationToken::new(),
        }
    }

    /// A program of the user says where their ssh-agent is.
    pub fn learn_agent(&self, socket: PathBuf) {
        let mut agents = lock(&self.agents);
        agents.retain(|known| *known != socket);
        if agents.len() >= MOST_AGENTS {
            agents.remove(0);
        }
        agents.push(socket);
    }

    /// The newest that still answers.
    fn agent(&self) -> Option<PathBuf> {
        let agents = lock(&self.agents).clone();
        let mut newest = agents.into_iter().rev();
        newest.find(|socket| self.files.may_use_agent(socket))
    }

    fn server(&self, server: &SshTunnel) -> Arc<AsyncMutex<Server>> {
        Arc::clone(lock(&self.servers).entry(server.clone()).or_default())
    }

    /// Makes the way to a database, over a tunnel that is already there if possible.
    pub async fn reach(
        &self,
        ssh: &SshTunnel,
        host: &str,
        port: u16,
        eager: Eager,
    ) -> Result<Reached, Error> {
        // It would name a socket on the other machine, and only some drivers know which.
        if host.starts_with('/') || host.contains(char::is_control) || host.is_empty() {
            return Err(Error::new(
                ErrorKind::Profile,
                "a database behind an SSH server needs a host name or an address, as that server \
                 sees it",
            )
            .hint("For a database on the SSH server itself, that is `localhost`."));
        }
        let asked = Instant::now();
        let server = self.server(ssh);
        // Whoever waits here gets the result of the one who is connecting.
        let mut server = server.lock().await;
        let mut is_reused = true;
        // Only after a tunnel was lost. Otherwise a missing network is an answer.
        let mut tries = 0;
        loop {
            let mut used = server.tunnel.as_ref().and_then(Tunnel::take);
            if let Some(lease) = &used
                && !lease.0.is_alive().await
            {
                info!("an SSH tunnel doesn't answer any more");
                lease.0.abandon();
                used = None;
            }
            if used.is_none() && server.tunnel.take().is_some() {
                tries = TRIES_WITHOUT_NETWORK;
            }
            let lease = match used {
                Some(lease) => lease,
                None => {
                    if let Some(error) = server.known_failure(asked, eager) {
                        return Err(error);
                    }
                    is_reused = false;
                    *server = Server::default();
                    let tunnel = match self.connect(ssh).await {
                        Ok(tunnel) => tunnel,
                        Err(failed) if failed.is_offline && tries > 0 => {
                            tries -= 1;
                            sleep(Duration::from_secs(1)).await;
                            continue;
                        }
                        Err(failed) => {
                            let error = failed.error.clone();
                            server.failed = Some(*failed);
                            return Err(error);
                        }
                    };
                    let lease = Tunnel::take(&tunnel).ok_or_else(|| tunnel.broken())?;
                    server.tunnel = Some(tunnel);
                    lease
                }
            };
            let log_size = lease.0.folder.log_size();
            match lease.0.forward(host, Some(port)).await {
                Ok(socket) => {
                    return Ok(Reached {
                        lease,
                        socket,
                        is_reused,
                        log_size,
                    });
                }
                // It broke at this moment.
                Err(_) if is_reused => server.tunnel = None,
                Err(error) => {
                    let detail = lease.0.folder.log_since(log_size);
                    return Err(lease.0.broken().detail(format!("{error}\n{detail}")));
                }
            }
        }
    }

    async fn connect(&self, server: &SshTunnel) -> Result<Arc<Tunnel>, Box<Failed>> {
        let call = ssh::prepare(&self.folder, &self.files, server, Asking::No).await?;
        let agent = self.agent();
        let started = Instant::now();
        let started_ssh = call.start(agent.as_deref()).await;
        let mut running = started_ssh.map_err(|error| ssh::no_start(&call.program, &error))?;
        let ready = async {
            loop {
                match Mux::connect(&call.folder.control()).await {
                    Ok(mux) => return Some(mux),
                    Err(_) if running.has_ended() => return None,
                    Err(_) => sleep(POLL).await,
                }
            }
        };
        let ready = timeout(CONNECT_TIMEOUT, ready).await;
        let mux = match ready {
            Ok(Some(mux)) => mux,
            ready => {
                running.end().await;
                let printed = call.folder.log_since(0);
                let mut error = ssh::explain(server, &printed);
                if ready.is_err() && printed.trim().is_empty() {
                    error = error.detail(format!(
                        "It accepted the connection, but said nothing useful for {} seconds.",
                        CONNECT_TIMEOUT.as_secs()
                    ));
                }
                let is_refusal = ssh::is_refusal(&printed);
                info!(is_refusal, "no SSH tunnel");
                return Err(Box::new(Failed {
                    at: Instant::now(),
                    is_refusal,
                    is_offline: ssh::is_offline(&printed),
                    error,
                }));
            }
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;
        info!(process = mux.process, elapsed_ms, "SSH tunnel opened");
        Ok(self.keep(server, call.folder, mux, running, false))
    }

    fn keep(
        &self,
        server: &SshTunnel,
        folder: Folder,
        mux: Mux,
        running: Running,
        is_login: bool,
    ) -> Arc<Tunnel> {
        // Every program of the user could otherwise use the server through it.
        let _ = std::fs::remove_file(folder.control());
        let (forwards, asked) = mpsc::channel(8);
        let log_start = folder.log_size();
        let tunnel = Arc::new(Tunnel {
            server: server.clone(),
            folder,
            forwards,
            usage: watch::Sender::default(),
            ended: CancellationToken::new(),
            patience: if is_login {
                ANSWER_TIMEOUT_LOGIN
            } else {
                ANSWER_TIMEOUT
            },
            last_words: OnceLock::new(),
            log_start,
        });
        let keeper = Keeper {
            tunnel: Arc::clone(&tunnel),
            mux,
            running,
            asked,
            known: HashMap::new(),
        };
        let keep = if is_login { self.keep_login } else { self.keep };
        self.keepers.spawn(keeper.work(keep, self.end.clone()));
        tunnel
    }

    /// How to sign in at a terminal, where `ssh` can ask for something. `None` when there is a
    /// tunnel already.
    pub async fn begin_login(&self, server: &SshTunnel) -> Result<Option<Login>, Error> {
        let known = self.server(server);
        if known
            .lock()
            .await
            .tunnel
            .as_ref()
            .is_some_and(|t| t.is_open())
        {
            return Ok(None);
        }
        let call = ssh::prepare(&self.folder, &self.files, server, Asking::Yes).await?;
        let ssh::Call {
            program,
            arguments,
            folder,
        } = call;
        Ok(Some(Login {
            program,
            arguments: arguments
                .into_iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect(),
            server: server.clone(),
            folder: Some(folder),
        }))
    }

    /// Takes over an `ssh` that has signed in at a terminal.
    pub async fn finish_login(&self, mut login: Login) -> Result<(), Error> {
        let Some(folder) = &login.folder else {
            return Ok(());
        };
        let connected = timeout(END_TIMEOUT, Mux::connect(&folder.control())).await;
        let mux = connected
            .map_err(io::Error::from)
            .flatten()
            .map_err(|error| {
                Error::new(ErrorKind::Tunnel, format!("ssh has already ended: {error}"))
            })?;
        let watcher = Watcher::start(mux.process, folder).map_err(|error| {
            Error::new(
                ErrorKind::Tunnel,
                format!("cannot start `/bin/sh`: {error}"),
            )
        })?;
        let Some(folder) = login.folder.take() else {
            return Ok(());
        };
        info!(process = mux.process, "SSH tunnel opened at a terminal");
        let tunnel = self.keep(&login.server, folder, mux, Running::watched(watcher), true);
        *self.server(&login.server).lock().await = Server {
            tunnel: Some(tunnel),
            failed: None,
        };
        Ok(())
    }

    /// Ends all tunnels. The sessions should be closed by now.
    pub async fn close(&self) {
        self.end.cancel();
        self.keepers.close();
        if timeout(END_TIMEOUT * 4, self.keepers.wait()).await.is_err() {
            warn!("some SSH tunnels did not end in time");
        }
    }
}

/// A sign-in at a terminal that isn't finished.
pub struct Login {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub server: SshTunnel,
    /// Empty once the tunnel is in use.
    folder: Option<Folder>,
}

impl Login {
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_ref().map(Folder::path)
    }
}

/// The terminal can go away after `ssh` has moved to the background, and nobody else knows of it.
impl Drop for Login {
    fn drop(&mut self) {
        let Some(folder) = self.folder.take() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let connected = timeout(END_TIMEOUT, Mux::connect(&folder.control())).await;
                if let Ok(Ok(mut mux)) = connected {
                    mux.end().await;
                }
                drop(folder);
            });
        }
    }
}

impl Server {
    fn known_failure(&self, asked: Instant, eager: Eager) -> Option<Error> {
        let failed = self.failed.as_ref()?;
        let is_new = failed.at >= asked;
        let holds = failed.is_refusal && failed.at.elapsed() < KEEP_REFUSAL && eager == Eager::No;
        (is_new || holds).then(|| failed.error.clone())
    }
}

impl Tunnel {
    fn take(tunnel: &Arc<Self>) -> Option<Lease> {
        let is_taken = tunnel.usage.send_if_modified(|usage| {
            usage.users += usize::from(!usage.is_closed);
            !usage.is_closed
        });
        is_taken.then(|| Lease(Arc::clone(tunnel)))
    }

    fn is_open(&self) -> bool {
        !self.usage.borrow().is_closed
    }

    async fn forward(&self, host: &str, port: Option<u16>) -> io::Result<PathBuf> {
        let (answer, receiver) = oneshot::channel();
        let forward = Forward {
            host: host.to_owned(),
            port,
            answer,
        };
        let gone = || io::Error::other("ssh is gone");
        self.forwards.send(forward).await.map_err(|_| gone())?;
        receiver.await.map_err(|_| gone())?
    }

    /// Whether the server answers right now. It is asked for a socket that it doesn't have.
    async fn is_alive(&self) -> bool {
        let asked = async {
            let socket = self.forward(NOWHERE, None).await?;
            // Closes when the answer is there.
            let mut stream = UnixStream::connect(socket).await?;
            let _ = stream.read(&mut [0]).await;
            Ok::<_, io::Error>(())
        };
        matches!(timeout(self.patience, asked).await, Ok(Ok(()))) && !self.ended.is_cancelled()
    }

    /// Nobody gets it any more. It ends once those who have it are gone, or when `ssh` notices.
    fn abandon(&self) {
        self.usage.send_modify(|usage| usage.is_closed = true);
    }

    fn silent(&self) -> Error {
        let message = format!(
            "the SSH server `{}` doesn't answer any more",
            self.server.host
        );
        Error::new(ErrorKind::Tunnel, message)
    }

    fn broken(&self) -> Error {
        let message = format!(
            "the connection to the SSH server `{}` has ended",
            self.server.host
        );
        let error = Error::new(ErrorKind::Tunnel, message);
        match self.last_words.get() {
            Some(words) => error.detail(words),
            None => error,
        }
    }
}

impl Reached {
    /// Tells apart what the SSH server and the database have to do with a failure.
    pub async fn explain(&self, error: Error) -> Explained {
        // Only these say that nothing answered as a database. With a code, one has.
        if !matches!(error.kind, ErrorKind::Unreachable | ErrorKind::Timeout)
            || error.code.is_some()
        {
            return Explained::Database(error);
        }
        let tunnel = &self.lease.0;
        // `ssh` closes the socket a moment before it is gone itself.
        let ended = timeout(Duration::from_millis(200), tunnel.ended.cancelled());
        if ended.await.is_ok() {
            return Explained::Broken {
                error: tunnel.broken(),
                is_reused: self.is_reused,
            };
        }
        let server = &tunnel.server.host;
        let printed = tunnel.folder.log_since(self.log_size);
        let Some(reason) = ssh::refused_forwarding(&printed) else {
            if !tunnel.is_alive().await {
                tunnel.abandon();
                return Explained::Broken {
                    error: tunnel.silent(),
                    is_reused: self.is_reused,
                };
            }
            let message = format!(
                "the SSH server `{server}` works, but not the database behind it: {}",
                error.message
            );
            return Explained::Database(Error { message, ..error });
        };
        let hint = if reason.contains("prohibited") {
            "The SSH server doesn't allow this. Its settings `AllowTcpForwarding` and `PermitOpen` \
             decide about that."
        } else {
            "`host` and `port` are meant as the SSH server sees them."
        };
        let message =
            format!("the SSH server `{server}` works, but it can't reach the database behind it");
        let error = Error::new(ErrorKind::Unreachable, message);
        Explained::Database(error.detail(reason).hint(hint))
    }
}

pub enum Explained {
    /// The tunnel works.
    Database(Error),
    Broken {
        error: Error,
        /// A new tunnel may work.
        is_reused: bool,
    },
}

/// Looks after one `ssh`, until nobody needs it or it is gone.
struct Keeper {
    tunnel: Arc<Tunnel>,
    mux: Mux,
    running: Running,
    asked: mpsc::Receiver<Forward>,
    known: HashMap<(String, Option<u16>), PathBuf>,
}

impl Keeper {
    async fn work(mut self, keep: Duration, end: CancellationToken) {
        let mut usage = self.tunnel.usage.subscribe();
        let reason = loop {
            let (is_used, is_closed) = {
                let usage = usage.borrow_and_update();
                (usage.users > 0, usage.is_closed)
            };
            let keep = if is_closed { Duration::ZERO } else { keep };
            tokio::select! {
                () = self.mux.ended() => break "ssh has ended",
                () = end.cancelled() => break "the engine ends",
                Some(forward) = self.asked.recv() => {
                    let mut others = usage.clone();
                    let socket = self.forward(&forward.host, forward.port);
                    // Without its answer, the next one can't be told from this one.
                    let socket = tokio::select! {
                        socket = timeout(FORWARD_TIMEOUT, socket) => socket,
                        () = end.cancelled() => break "the engine ends",
                        _ = others.wait_for(|usage| usage.is_closed && usage.users == 0) => {
                            break "nobody waits for it";
                        }
                    };
                    let Ok(socket) = socket else {
                        let words = format!(
                            "ssh hasn't reacted for {} seconds",
                            FORWARD_TIMEOUT.as_secs()
                        );
                        let _ = self.tunnel.last_words.set(words);
                        break "ssh hangs";
                    };
                    let _ = forward.answer.send(socket);
                }
                // Never an error, because the sender is part of the tunnel.
                _ = usage.changed() => {}
                () = sleep(keep), if !is_used => {
                    let is_closed = self.tunnel.usage.send_if_modified(|usage| {
                        usage.is_closed = usage.users == 0;
                        usage.is_closed
                    });
                    if is_closed {
                        break "unused";
                    }
                }
            }
        };
        self.tunnel
            .usage
            .send_modify(|usage| usage.is_closed = true);
        let printed = self.tunnel.folder.log_since(self.tunnel.log_start);
        if let Some(words) = ssh::last_words(&printed) {
            let _ = self.tunnel.last_words.set(words.to_owned());
        }
        self.tunnel.ended.cancel();
        info!(process = self.mux.process, reason, "SSH tunnel closed");
        self.mux.end().await;
        self.running.end().await;
        // Sessions can still hold the tunnel for its last words, but nothing uses the folder.
        let _ = std::fs::remove_dir_all(self.tunnel.folder.path());
    }

    async fn forward(&mut self, host: &str, port: Option<u16>) -> io::Result<PathBuf> {
        let key = (host.to_owned(), port);
        if let Some(socket) = self.known.get(&key) {
            return Ok(socket.clone());
        }
        let name = format!("f{}", self.known.len());
        let socket = self.tunnel.folder.path().join(name);
        self.mux.forward(&socket, host, port).await?;
        self.known.insert(key, socket.clone());
        Ok(socket)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use querent_core::{
        DatabaseKind, Driver, Profile, ProfileStore, Purpose, Secret, Session, StoreError,
        demo::{self, DemoDriver},
    };
    use tokio::net::TcpListener;

    use super::*;
    use crate::Engine;

    async fn soon(what: &str, condition: impl Fn() -> bool) {
        let wait = async {
            while !condition() {
                sleep(POLL).await;
            }
        };
        let waited = timeout(Duration::from_secs(30), wait).await;
        assert!(waited.is_ok(), "waited too long: {what}");
    }

    fn process_in(folder: &Path) -> i32 {
        let text = std::fs::read_to_string(folder.join("pid")).unwrap();
        text.parse().unwrap()
    }

    fn is_alive(process: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(process, 0) == 0 }
    }

    /// Signs in as the command line does. The key is enough, so nobody has to type anything.
    async fn sign_in(login: &Login) {
        let folder = login.folder().unwrap();
        let signed_in = tokio::process::Command::new(&login.program)
            .args(&login.arguments)
            .envs(askpass(folder))
            .env_remove("SSH_AUTH_SOCK")
            .current_dir(folder)
            .status();
        assert!(signed_in.await.unwrap().success());
    }

    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn a_busy_computer_does_not_break_a_tunnel() {
        let (home, server) = ssh::way_to_test_server().await;
        let state = home.path().join("s");
        let tunnels = Tunnels::new(&state, Files::Only(home.path().to_owned()));
        let first = tunnels.reach(&server, "localhost", 5432, Eager::Yes);
        let first = first.await.unwrap();
        let tunnel = &first.lease.0;
        // As when macOS takes its time to look at the script.
        let script = tunnel.folder.path().join("ask");
        let text = std::fs::read_to_string(&script).unwrap();
        let takes = |seconds: u32| {
            let slow = format!("\nsleep {seconds}\n");
            std::fs::write(&script, text.replacen('\n', &slow, 1)).unwrap();
        };
        takes(3);
        let socket = tunnel.forward("localhost", Some(5433)).await.unwrap();
        assert!(socket.exists());

        // The end of the engine doesn't wait for it.
        takes(20);
        let asked = tunnel.forward("localhost", Some(5434));
        let started = Instant::now();
        let stopped = async {
            sleep(Duration::from_millis(300)).await;
            tunnels.close().await;
        };
        let (refused, ()) = tokio::join!(asked, stopped);
        assert!(refused.is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn a_tunnel_ends_a_while_after_its_last_user() {
        let (home, server) = ssh::way_to_test_server().await;
        let state = home.path().join("s");
        let mut tunnels = Tunnels::new(&state, Files::Only(home.path().to_owned()));
        assert_eq!((tunnels.keep, tunnels.keep_login), (KEEP, KEEP_LOGIN));
        tunnels.keep = Duration::from_millis(300);
        let reach = || tunnels.reach(&server, "localhost", 5432, Eager::Yes);
        let first = reach().await.unwrap();
        let folder = first.lease.0.folder.path().to_owned();
        // Otherwise every program of the user could go on using it.
        assert!(!first.lease.0.folder.control().exists());
        sleep(Duration::from_millis(600)).await;
        assert!(first.socket.exists(), "it is in use");
        let second = reach().await.unwrap();
        assert_eq!(second.socket, first.socket);
        drop(first);
        sleep(Duration::from_millis(600)).await;
        assert!(second.socket.exists(), "somebody else uses it");
        drop(second);
        sleep(Duration::from_millis(100)).await;
        assert!(folder.exists(), "it stays a while");
        soon("it ends", || !folder.exists()).await;
        // The next one is new.
        assert_ne!(reach().await.unwrap().lease.0.folder.path(), folder);
        tunnels.close().await;
        assert_eq!(std::fs::read_dir(state.join(FOLDER)).unwrap().count(), 0);
    }

    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn a_tunnel_of_a_login_stays_longer_and_an_unfinished_one_ends() {
        let (home, server) = ssh::way_to_test_server().await;
        let files = Files::Only(home.path().to_owned());
        let mut tunnels = Tunnels::new(&home.path().join("s"), files);
        tunnels.keep = Duration::from_millis(100);
        tunnels.keep_login = Duration::from_millis(1500);

        let login = tunnels.begin_login(&server).await.unwrap().unwrap();
        sign_in(&login).await;
        let folder = login.folder().unwrap().to_owned();
        let process = Mux::connect(&folder.join("c")).await.unwrap().process;
        // The terminal was closed, or the command was killed.
        drop(login);
        soon("ssh ends", || !is_alive(process) && !folder.exists()).await;

        let login = tunnels.begin_login(&server).await.unwrap().unwrap();
        sign_in(&login).await;
        let folder = login.folder().unwrap().to_owned();
        tunnels.finish_login(login).await.unwrap();
        assert!(!folder.join("c").exists());
        drop(tunnels.reach(&server, "localhost", 5432, Eager::No).await);
        sleep(Duration::from_millis(700)).await;
        assert!(folder.exists(), "it stays longer than others");
        soon("it ends", || !folder.exists()).await;
    }

    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn the_next_engine_ends_what_a_killed_one_has_left() {
        let (home, server) = ssh::way_to_test_server().await;
        let state = home.path().join("s");
        let files = Files::Only(home.path().to_owned());
        drop(Tunnels::new(&state, files.clone()));
        let folder = state.join(FOLDER);
        let call = ssh::prepare(&folder, &files, &server, Asking::No)
            .await
            .unwrap();
        let mut running = call.start(None).await.unwrap();
        soon("ssh connects", || call.folder.control().exists()).await;
        running.lose_watcher().await;
        assert!(!running.has_ended());
        let _next = Tunnels::new(&state, files);
        assert!(!call.folder.path().exists());
        let ended = async {
            while !running.has_ended() {
                sleep(POLL).await;
            }
        };
        timeout(Duration::from_secs(30), ended).await.unwrap();
    }

    /// Some servers block an address after a few attempts.
    #[tokio::test]
    async fn one_failed_attempt_answers_everybody_who_waits_for_it() {
        let home = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        std::fs::write(home.path().join("config"), "").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = SshTunnel {
            host: "127.0.0.1".to_owned(),
            port: Some(listener.local_addr().unwrap().port()),
            user: None,
        };
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&attempts);
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                sleep(Duration::from_millis(300)).await;
                drop(stream);
            }
        });
        let files = Files::Only(home.path().to_owned());
        let tunnels = Tunnels::new(&home.path().join("s"), files);
        let reach = || tunnels.reach(&server, "localhost", 5432, Eager::Yes);
        let (one, two, three) = tokio::join!(reach(), reach(), reach());
        assert!(one.is_err() && two.is_err() && three.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        accept.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_answers_those_who_do_not_ask_for_a_new_attempt() {
        let failed = |is_refusal| Server {
            tunnel: None,
            failed: Some(Failed {
                at: Instant::now(),
                is_refusal,
                is_offline: false,
                error: Error::new(ErrorKind::Tunnel, "x"),
            }),
        };
        let (refused, other) = (failed(true), failed(false));
        tokio::time::advance(Duration::from_secs(1)).await;
        let asks = |server: &Server, eager| server.known_failure(Instant::now(), eager).is_none();
        assert!(!asks(&refused, Eager::No));
        assert!(asks(&refused, Eager::Yes));
        assert!(asks(&other, Eager::No));
        tokio::time::advance(KEEP_REFUSAL).await;
        assert!(asks(&refused, Eager::No));
    }

    struct NoStore;

    impl ProfileStore for NoStore {
        fn names(&self) -> Result<Vec<String>, StoreError> {
            Ok(Vec::new())
        }

        fn load(&self, name: &str) -> Result<Profile, StoreError> {
            Err(StoreError::NotFound(name.to_owned()))
        }

        fn is_locked(&self) -> bool {
            false
        }

        fn unlock(&self, _: &Secret) -> Result<(), StoreError> {
            Ok(())
        }
    }

    /// Its second connection finds that the tunnel has just died.
    struct Unlucky(AtomicUsize);

    #[async_trait]
    impl Driver for Unlucky {
        fn kind(&self) -> DatabaseKind {
            DatabaseKind::Demo
        }

        fn knows_tunnels(&self) -> bool {
            true
        }

        async fn connect(
            &self,
            profile: &Profile,
            purpose: Purpose,
        ) -> Result<Box<dyn Session>, Error> {
            if self.0.fetch_add(1, Ordering::SeqCst) != 1 {
                return DemoDriver.connect(profile, purpose).await;
            }
            let folder = profile.tunnel_socket.as_ref().unwrap().parent().unwrap();
            let process = process_in(folder);
            ssh::end_group(process, libc::SIGKILL);
            soon("ssh ends", || !is_alive(process)).await;
            Err(Error::new(ErrorKind::Unreachable, "nobody answers"))
        }
    }

    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn a_session_gets_a_new_tunnel_when_the_old_one_breaks_under_it() {
        let (home, server) = ssh::way_to_test_server().await;
        let driver = Arc::new(Unlucky(AtomicUsize::new(0)));
        let mut engine = Engine::new(Arc::new(NoStore), vec![driver.clone()], |_| None);
        let files = Files::Only(home.path().to_owned());
        engine.tunnels = Tunnels::new(&home.path().join("s"), files);
        let profile = Profile {
            host: Some("localhost".to_owned()),
            port: Some(5432),
            ssh: Some(server),
            ..demo::profile()
        };
        for _ in 0..2 {
            let session = engine.connect(&profile, Purpose::User, Eager::No).await;
            session.unwrap().close().await;
        }
        assert_eq!(driver.0.load(Ordering::SeqCst), 3);
        engine.tunnels.close().await;
    }
}
