//! An engine inside the test, with connections that the test controls.
#![allow(
    dead_code,
    clippy::unwrap_used,
    reason = "each test file uses a part of this"
)]

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use querent_core::{
    Cancel, DatabaseKind, Driver, Error, ErrorKind, Limits, Notice, Output, Profile, ProfileStore,
    Purpose, Secret, Session, StoreError, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
    demo::{self, DemoDriver},
    facts::{Facts, Question},
};
use querent_engine::{Options, Outcome, StartError};
use querent_protocol::{
    Client, ClientError, ClientKind, Connector, RpcError, SOCKET_NAME,
    methods::{Open, OpenParams, Run, RunParams, RunResult},
};
use tempfile::TempDir;
use tokio::{net::UnixStream, sync::Semaphore, task::JoinHandle};

pub const PASSWORD: &str = "pw-hunter2";
pub const PASSPHRASE: &str = "phrase-hunter3";

/// Fixed profiles behind a passphrase.
pub struct TestStore {
    pub profiles: BTreeMap<String, Profile>,
    /// What the user has changed since the engine started. `None` for a removed connection.
    pub changes: Mutex<BTreeMap<String, Option<Profile>>>,
    pub locked: AtomicBool,
    /// Like a file with a mistake. Fails to load once the key is open.
    pub damaged: Option<&'static str>,
    /// How long it takes to load one that exists. Only one at a time.
    pub slow: Option<Mutex<Duration>>,
}

/// The text of the error for the damaged file.
pub const DAMAGE: &str = "line 3 of damaged.age is wrong";

impl TestStore {
    pub fn new(profiles: impl IntoIterator<Item = (&'static str, Profile)>) -> Self {
        let profiles = profiles.into_iter();
        Self {
            profiles: profiles.map(|(name, p)| (name.to_owned(), p)).collect(),
            changes: Mutex::default(),
            locked: AtomicBool::new(false),
            damaged: None,
            slow: None,
        }
    }

    pub fn change(&self, name: &str, profile: Option<Profile>) {
        let mut changes = self.changes.lock().unwrap();
        changes.insert(name.to_owned(), profile);
    }
}

impl ProfileStore for TestStore {
    fn names(&self) -> Result<Vec<String>, StoreError> {
        let names = self.profiles.keys().cloned();
        Ok(names.chain(self.damaged.map(str::to_owned)).collect())
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        let changes = self.changes.lock().unwrap();
        let profile = match changes.get(name) {
            Some(changed) => changed.as_ref(),
            None => self.profiles.get(name),
        };
        match profile {
            _ if self.damaged == Some(name) && !self.is_locked() => {
                Err(StoreError::Other(DAMAGE.to_owned()))
            }
            _ if self.damaged == Some(name) => Err(StoreError::Locked),
            None => Err(StoreError::NotFound(name.to_owned())),
            Some(_) if self.is_locked() => Err(StoreError::Locked),
            Some(profile) => {
                if let Some(slow) = &self.slow {
                    // Decrypting needs a processor. A sleep can also take far longer than it should.
                    let slow = slow.lock().unwrap();
                    let started = Instant::now();
                    while started.elapsed() < *slow {
                        std::hint::spin_loop();
                    }
                }
                Ok(profile.clone())
            }
        }
    }

    fn is_locked(&self) -> bool {
        self.locked.load(Ordering::SeqCst)
    }

    fn unlock(&self, passphrase: &Secret) -> Result<(), StoreError> {
        if passphrase.expose() != PASSPHRASE {
            return Err(StoreError::WrongPassphrase);
        }
        self.locked.store(false, Ordering::SeqCst);
        Ok(())
    }
}

/// Passes everything on to the demo driver and writes down what happens. It calls itself the
/// driver for SQLite, so that both can be used side by side.
#[derive(Default)]
pub struct Recorder {
    pub events: Arc<Mutex<Vec<String>>>,
    /// Without permits, `catalog` waits.
    pub catalogs: Option<Arc<Semaphore>>,
    /// The same for `definition`.
    pub definitions: Option<Arc<Semaphore>>,
    /// The server takes its time to say that the password is wrong.
    pub refuses: AtomicBool,
    /// Somebody has given every table a rule.
    pub has_rules: Arc<AtomicBool>,
    /// How long it takes to notice that the database `unreachable` is that.
    pub silence: Duration,
    /// How long the statement `stubborn` ignores that it is cancelled.
    pub stubborn: Duration,
}

impl Recorder {
    pub fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    pub async fn wait_for(&self, event: &str) {
        let wait = async {
            while !self.events().iter().any(|found| found == event) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .is_err()
        {
            panic!("no `{event}` in {:?}", self.events());
        }
    }
}

struct Recorded {
    stubborn: Duration,
    inner: Box<dyn Session>,
    events: Arc<Mutex<Vec<String>>>,
    catalogs: Option<Arc<Semaphore>>,
    has_rules: Arc<AtomicBool>,
    definitions: Option<Arc<Semaphore>>,
}

struct RecordedCancel(Arc<dyn Cancel>, Arc<Mutex<Vec<String>>>);

#[async_trait]
impl Driver for Recorder {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Sqlite
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        if profile.database.as_deref() == Some("unreachable") {
            self.events.lock().unwrap().push("no answer".to_owned());
            tokio::time::sleep(self.silence).await;
            // As a driver should do it: with the host, without the password.
            let host = profile.host.clone().unwrap_or_default();
            return Err(Error::new(
                ErrorKind::Unreachable,
                format!("no answer from {host}"),
            ));
        }
        if self.refuses.load(Ordering::SeqCst) {
            self.events.lock().unwrap().push("refuse".to_owned());
            tokio::time::sleep(Duration::from_millis(300)).await;
            return Err(Error::new(ErrorKind::Authentication, "wrong password"));
        }
        self.events
            .lock()
            .unwrap()
            .push(format!("connect {purpose:?}"));
        Ok(Box::new(Recorded {
            stubborn: self.stubborn,
            inner: DemoDriver.connect(profile, purpose).await?,
            events: Arc::clone(&self.events),
            catalogs: self.catalogs.clone(),
            has_rules: Arc::clone(&self.has_rules),
            definitions: self.definitions.clone(),
        }))
    }
}

#[async_trait]
impl Cancel for RecordedCancel {
    async fn cancel(&self) -> Result<(), Error> {
        self.1.lock().unwrap().push("cancel".to_owned());
        self.0.cancel().await
    }
}

#[async_trait]
impl Session for Recorded {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: tokio::sync::mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        self.events.lock().unwrap().push(format!("run {statement}"));
        let result = if statement == "panic" {
            panic!("{PASSWORD} in a panic")
        } else if statement == "stubborn" {
            // Cancelling has no effect for a while.
            tokio::time::sleep(self.stubborn).await;
            self.inner.run("rollback", limits, output).await
        } else if statement == "talk" {
            // A write that has a lot to say.
            for _ in 0..100 {
                let notice = Notice {
                    severity: "NOTICE".to_owned(),
                    code: None,
                    message: "x".repeat(1 << 20),
                    detail: None,
                    hint: None,
                };
                let _ = output.send(Output::Notice(notice)).await;
            }
            self.inner.run("delete from orders", limits, output).await
        } else {
            self.inner.run(statement, limits, output).await
        };
        self.events.lock().unwrap().push(format!("end {statement}"));
        result
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        let events = Arc::clone(&self.events);
        Arc::new(RecordedCancel(self.inner.canceler(), events))
    }

    fn transaction(&self) -> TransactionState {
        self.inner.transaction()
    }

    fn is_lost(&self) -> bool {
        self.inner.is_lost()
    }

    fn keeps_failed_schema_changes(&self) -> bool {
        self.inner.keeps_failed_schema_changes()
    }

    fn refuses_writes(&self) -> bool {
        self.inner.refuses_writes()
    }

    async fn facts(&mut self, question: &Question) -> Result<Facts, Error> {
        self.events.lock().unwrap().push("facts".to_owned());
        let mut facts = self.inner.facts(question).await?;
        if self.has_rules.load(Ordering::SeqCst) {
            for table in facts.tables.iter_mut().flatten() {
                table.doubt = Some("has rules");
            }
        }
        Ok(facts)
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        self.events.lock().unwrap().push("catalog".to_owned());
        if let Some(catalogs) = &self.catalogs {
            catalogs.acquire().await.unwrap().forget();
        }
        self.inner.catalog().await
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        if let Some(definitions) = &self.definitions {
            definitions.acquire().await.unwrap().forget();
        }
        let found = self.inner.definition(object).await;
        self.events.lock().unwrap().push("definition".to_owned());
        found
    }

    async fn close(self: Box<Self>) {
        let state = self.transaction();
        self.inner.close().await;
        self.events.lock().unwrap().push(format!("close {state:?}"));
    }
}

pub struct TestEngine {
    pub folder: TempDir,
    pub recorder: Arc<Recorder>,
    pub store: Arc<TestStore>,
    pub task: JoinHandle<Result<Outcome, StartError>>,
}

/// The connections `demo` and `other`, which the recorder watches.
pub fn usual_store() -> TestStore {
    let other = Profile {
        host: Some("db.example.com".to_owned()),
        password: Some(Secret::new(PASSWORD.to_owned())),
        ..Profile::new(DatabaseKind::Sqlite)
    };
    TestStore::new([("demo", demo::profile()), ("other", other)])
}

impl TestEngine {
    pub fn start() -> Self {
        Self::with(usual_store(), Recorder::default(), Duration::from_secs(60))
    }

    pub fn with(store: TestStore, recorder: Recorder, idle_exit: Duration) -> Self {
        Self::with_log(store, recorder, idle_exit, false)
    }

    /// The log belongs to the whole process, so only a test with a file of its own can have it.
    pub fn with_log(store: TestStore, recorder: Recorder, idle_exit: Duration, log: bool) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let recorder = Arc::new(recorder);
        let store = Arc::new(store);
        let options = Options {
            state_dir: folder.path().to_owned(),
            store: Arc::clone(&store) as Arc<dyn ProfileStore>,
            files: None,
            drivers: vec![
                Arc::new(DemoDriver),
                Arc::clone(&recorder) as Arc<dyn Driver>,
            ],
            idle_exit,
            log,
            trust_clients: true,
        };
        Self {
            folder,
            recorder,
            store,
            task: tokio::spawn(querent_engine::run(options)),
        }
    }

    /// Whether a new engine could take over the folder.
    pub fn has_let_go(&self) -> bool {
        let lock = std::fs::File::open(self.folder.path().join("engine.lock")).unwrap();
        lock.try_lock().is_ok()
    }

    pub fn socket(&self) -> PathBuf {
        self.folder.path().join(SOCKET_NAME)
    }

    pub async fn stream(&self) -> UnixStream {
        for _ in 0..1000 {
            if let Ok(stream) = UnixStream::connect(self.socket()).await {
                return stream;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the engine did not start");
    }

    pub async fn client(&self, kind: ClientKind) -> Client {
        self.stream().await;
        let connector = Connector {
            socket: self.socket(),
            program: None,
            foreign: false,
        };
        connector.connect(kind).await.unwrap()
    }
}

pub async fn open(client: &Client, connection: &str) -> Result<u64, ClientError> {
    let connection = connection.to_owned();
    let opened = client.request::<Open>(OpenParams { connection })?.await?;
    Ok(opened.session)
}

pub async fn run(client: &Client, session: u64, sql: &str) -> Result<RunResult, ClientError> {
    client.request::<Run>(RunParams::new(session, sql))?.await
}

/// The error that the engine answered with.
pub fn rpc<T>(result: Result<T, ClientError>) -> RpcError {
    match result {
        Err(ClientError::Rpc(error)) => error,
        Err(error) => panic!("expected an error from the engine, got {error:?}"),
        Ok(_) => panic!("expected an error from the engine, but it worked"),
    }
}
