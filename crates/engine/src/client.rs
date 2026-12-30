//! Serves one client: reads its messages, starts the work and sends the answers.

use std::{
    collections::HashMap,
    ops::ControlFlow,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, atomic::Ordering},
    time::Duration,
};

use futures_util::FutureExt;
use querent_protocol::{
    ClientKind, Frame, FrameError, FrameReader, Incoming, Method, PROTOCOL, RequestId, Response,
    RpcError, VERSION, code, encode,
    methods::{
        Close, ConnectionInfo, Connections, ConnectionsResult, Definition, DefinitionResult, Empty,
        GetCatalog, InitializationOptions, Open, OpenResult, Release, Rows, RowsResult, Run,
        Shutdown, Status, StatusResult, Unlock,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};
use tokio::{io::AsyncWriteExt, net::UnixStream, sync::mpsc, time::timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{info, warn};

use crate::{
    Engine,
    catalogs::Change,
    host::{Host, rules},
    internal,
    language::{Answer, Language},
    policy::{self, Need, Role},
    session::{Session, limits},
};

/// Messages that wait for a client that is slow to read. Work for it stops when they are full.
const QUEUE: usize = 64;
/// How long a client gets to read the last messages.
const FLUSH: Duration = Duration::from_secs(1);

type Work = Pin<Box<dyn Future<Output = Answer> + Send>>;

struct Client {
    engine: Arc<Engine>,
    process: Option<i32>,
    output: mpsc::Sender<Frame>,
    tasks: TaskTracker,
    gone: CancellationToken,
    /// Set by `initialize`.
    hello: OnceLock<Hello>,
    /// Requests without an answer so far.
    running: Mutex<HashMap<RequestId, CancellationToken>>,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
}

struct Hello {
    host: Host,
    language: Language,
}

/// Returns when the client has gone and everything it had is cleaned up or about to be.
pub async fn serve(engine: Arc<Engine>, stream: UnixStream, process: Option<i32>) {
    engine.clients.fetch_add(1, Ordering::Relaxed);
    let number = engine.next_id();
    info!(client = number, process, "client connected");
    let (input, mut socket) = stream.into_split();
    let (output, mut frames) = mpsc::channel::<Frame>(QUEUE);
    let mut writer = tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            if socket.write_all(&frame).await.is_err() {
                break;
            }
        }
    });
    let client = Arc::new(Client {
        gone: engine.stop.child_token(),
        engine: Arc::clone(&engine),
        process,
        output,
        tasks: TaskTracker::new(),
        hello: OnceLock::new(),
        running: Mutex::default(),
        sessions: Mutex::default(),
    });

    let mut messages = FrameReader::new(input);
    loop {
        let message = tokio::select! {
            message = messages.next() => message,
            () = client.gone.cancelled() => break,
        };
        match message {
            Ok(Some(frame)) => {
                if client.receive(&frame).is_break() {
                    break;
                }
            }
            Ok(None) => break,
            Err(FrameError::Io(_) | FrameError::Incomplete) => break,
            Err(error) => {
                // What follows can't be read either.
                warn!(client = number, %error, "client sends garbage");
                client.send_soon(
                    None,
                    Err(RpcError::new(code::PARSE_ERROR, error.to_string())),
                );
                break;
            }
        }
    }

    client.gone.cancel();
    client.tasks.close();
    client.tasks.wait().await;
    // The sessions, whose statements have ended by now, roll back on their own.
    drop(client);
    if timeout(FLUSH, &mut writer).await.is_err() {
        writer.abort();
    }
    engine.clients.fetch_sub(1, Ordering::Relaxed);
    info!(client = number, "client left");
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Client {
    /// Handles one message. It never waits, because the next message may be the one that
    /// cancels the slow work.
    fn receive(self: &Arc<Self>, frame: &[u8]) -> ControlFlow<()> {
        let message: Incoming = match serde_json::from_slice(frame) {
            Ok(message) => message,
            Err(error) => {
                // Only the kind of mistake: the text could quote the message.
                let error = format!("this is not a JSON-RPC message ({:?})", error.classify());
                self.send_soon(None, Err(RpcError::new(code::PARSE_ERROR, error)));
                return ControlFlow::Continue(());
            }
        };
        match (message.method, message.id) {
            (Some(method), Some(id)) => self.request(id, &method, message.params),
            (Some(method), None) => return self.notification(&method, message.params),
            (None, None) if message.error.is_none() => {
                // Also a batch of requests, which the Language Server Protocol doesn't have.
                let error = "this is neither a request nor an answer";
                self.send_soon(None, Err(RpcError::new(code::INVALID_REQUEST, error)));
            }
            // An answer. The engine doesn't ask its clients anything so far.
            (None, _) => {}
        }
        ControlFlow::Continue(())
    }

    fn notification(&self, method: &str, params: Option<&RawValue>) -> ControlFlow<()> {
        match method {
            "exit" => return ControlFlow::Break(()),
            "initialized" => {}
            "$/cancelRequest" => {
                #[derive(Deserialize)]
                struct Params {
                    id: RequestId,
                }
                let params = params.and_then(|params| serde_json::from_str(params.get()).ok());
                if let Some(Params { id }) = params
                    && let Some(cancel) = lock(&self.running).get(&id)
                {
                    cancel.cancel();
                }
            }
            _ => {
                if let Some(hello) = self.hello.get() {
                    // A mistake in there should cost an answer, not the user's transactions.
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        hello.language.notification(method, params);
                    }));
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn request(self: &Arc<Self>, id: RequestId, method: &str, params: Option<&RawValue>) {
        // Not a child of `gone`, which fires first: a running statement has to be cancelled in
        // the database, while other work can just be dropped.
        let cancel = self.gone.child_token();
        {
            let mut running = lock(&self.running);
            if running.contains_key(&id) {
                drop(running);
                let error = "another request with this id is still running";
                self.send_soon(Some(id), Err(RpcError::new(code::INVALID_REQUEST, error)));
                return;
            }
            running.insert(id.clone(), cancel.clone());
        }
        let started =
            std::panic::catch_unwind(AssertUnwindSafe(|| self.start(method, params, &cancel)));
        let work = match started {
            Ok(Ok(work)) => work,
            Ok(Err(error)) => Box::pin(std::future::ready(Err(error))),
            Err(_) => Box::pin(std::future::ready(Err(crashed()))),
        };
        let waits_for_database = method == Run::NAME;
        let ends_engine = method == Shutdown::NAME;
        let client = Arc::clone(self);
        self.tasks.spawn(async move {
            let work = AssertUnwindSafe(work).catch_unwind();
            let answer = if waits_for_database {
                work.await
            } else {
                match cancel.run_until_cancelled(work).await {
                    Some(answer) => answer,
                    // The engine is being stopped, or nobody listens. A client that is only just
                    // connecting sees the end of the connection and tries again.
                    None if client.gone.is_cancelled() => return,
                    None => Ok(Err(RpcError::new(code::CANCELLED, "cancelled"))),
                }
            };
            let answer = answer.unwrap_or_else(|_| Err(crashed()));
            let done = ends_engine && answer.is_ok();
            lock(&client.running).remove(&id);
            let frame = client.encode(Some(id), answer);
            // An error means that the client is gone. The queue empties itself or breaks, so
            // this can't wait forever once the client goes away.
            tokio::select! {
                _ = client.output.send(frame) => {}
                () = client.gone.cancelled() => {}
            }
            if done {
                client.engine.stop.cancel();
            }
        });
    }

    /// Checks a request and starts it. Whatever has to happen in the order of the messages
    /// happens before this returns, the rest in the future.
    fn start(
        self: &Arc<Self>,
        method: &str,
        params: Option<&RawValue>,
        cancel: &CancellationToken,
    ) -> Result<Work, RpcError> {
        if method == "initialize" {
            return self.initialize(params).map(|result| ready(&result));
        }
        let role = match self.hello.get() {
            Some(hello) => hello.host.role,
            None if method == Shutdown::NAME => policy::role(None, self.process),
            None => {
                return Err(RpcError::new(
                    code::INVALID_REQUEST,
                    "the first request must be `initialize`",
                ));
            }
        };
        policy::check_method(role, method)?;
        let client = Arc::clone(self);
        Ok(match method {
            // Of the Language Server Protocol. The client says `exit` next.
            "shutdown" => ready(&Value::Null),
            Shutdown::NAME => ready(&Empty {}),
            Status::NAME => work(async move { client.status().await }),
            Unlock::NAME => {
                let params = read::<Unlock>(params)?;
                work(async move {
                    let passphrase = params.passphrase;
                    let unlocked = client
                        .engine
                        .with_store(move |store| store.unlock(&passphrase))
                        .await?;
                    unlocked.map_err(|error| crate::store_error(error, ""))?;
                    client.engine.catalogs.announce(Change::Unlocked);
                    Ok(Empty {})
                })
            }
            Connections::NAME => work(async move { client.connections(role).await }),
            Open::NAME => {
                let params = read::<Open>(params)?;
                work(async move { client.open(role, params.connection).await })
            }
            Close::NAME => {
                let params = read::<Close>(params)?;
                let session = lock(&self.sessions)
                    .remove(&params.session)
                    .ok_or_else(|| no_session(params.session))?;
                let closed = session.close();
                work(async move {
                    closed.await;
                    Ok(Empty {})
                })
            }
            Run::NAME => {
                let params = read::<Run>(params)?;
                let session = lock(&self.sessions)
                    .get(&params.session)
                    .cloned()
                    .ok_or_else(|| no_session(params.session))?;
                policy::check_run(
                    role,
                    &session.connection,
                    &session.rules,
                    &params.sql,
                    params.confirmed,
                )?;
                let limits = limits(role, &session.rules, &params);
                work(session.run(params, limits, cancel.clone()))
            }
            Rows::NAME => {
                let params = read::<Rows>(params)?;
                let result = lock(&self.sessions)
                    .values()
                    .find_map(|session| session.results().get(params.result))
                    .ok_or_else(|| no_result(params.result))?;
                work(async move {
                    Ok(RowsResult {
                        rows: result.page(params.offset, params.limit),
                    })
                })
            }
            Release::NAME => {
                let params = read::<Release>(params)?;
                lock(&self.sessions)
                    .values()
                    .any(|session| session.results().remove(params.result))
                    .then(|| ready(&Empty {}))
                    .ok_or_else(|| no_result(params.result))?
            }
            GetCatalog::NAME => {
                let params = read::<GetCatalog>(params)?;
                let host = self.host()?;
                Box::pin(async move {
                    let catalog = host.catalog(&params.connection, params.refresh).await?;
                    raw(&*catalog)
                })
            }
            Definition::NAME => {
                let params = read::<Definition>(params)?;
                let host = self.host()?;
                work(async move {
                    let sql = host.definition(&params.connection, params.object).await?;
                    Ok(DefinitionResult { sql })
                })
            }
            _ => {
                let answer = self
                    .hello
                    .get()
                    .and_then(|hello| hello.language.request(method, params));
                match answer {
                    Some(answer) => Box::pin(answer),
                    None => {
                        return Err(RpcError::new(
                            code::METHOD_NOT_FOUND,
                            format!("the engine doesn't know `{method}`"),
                        ));
                    }
                }
            }
        })
    }

    fn host(&self) -> Result<Host, RpcError> {
        let hello = self.hello.get().ok_or_else(crashed)?;
        Ok(hello.host.clone())
    }

    fn initialize(&self, params: Option<&RawValue>) -> Result<Value, RpcError> {
        #[derive(Default, Deserialize)]
        #[serde(rename_all = "camelCase", default)]
        struct Params {
            initialization_options: Option<InitializationOptions>,
        }
        let invalid = |message: String| RpcError::new(code::INVALID_PARAMS, message);
        let options = match params {
            Some(params) => serde_json::from_str::<Params>(params.get())
                .map_err(|error| invalid(format!("wrong initializationOptions: {error}")))?,
            None => Params::default(),
        }
        .initialization_options
        .unwrap_or_default();
        if let Some(protocol) = options.protocol.filter(|protocol| *protocol != PROTOCOL) {
            return Err(RpcError::new(
                code::INVALID_REQUEST,
                format!(
                    "the running engine is Querent {VERSION} and speaks protocol {PROTOCOL}, but \
                     the client speaks protocol {protocol}. Run `querent stop`, then try again"
                ),
            ));
        }
        let role = policy::role(Some(options.client), self.process);
        let host = Host {
            engine: Arc::clone(&self.engine),
            role,
            output: self.output.clone(),
            tasks: self.tasks.clone(),
            gone: self.gone.clone(),
        };
        let shared = Arc::clone(&self.engine.language);
        let (language, capabilities) = Language::new(host.clone(), shared, params);
        if self.hello.set(Hello { host, language }).is_err() {
            return Err(RpcError::new(
                code::INVALID_REQUEST,
                "`initialize` was already sent",
            ));
        }
        let client: ClientKind = options.client;
        info!(process = self.process, ?client, ?role, "client initialized");
        Ok(json!({
            "capabilities": capabilities,
            "serverInfo": {"name": "querent", "version": VERSION},
            "experimental": {"querent": {"protocol": PROTOCOL, "version": VERSION}},
        }))
    }

    async fn status(&self) -> Result<StatusResult, RpcError> {
        let engine = &self.engine;
        Ok(StatusResult {
            version: VERSION.to_owned(),
            pid: std::process::id(),
            uptime_seconds: engine.started.elapsed().as_secs(),
            clients: engine.clients.load(Ordering::Relaxed),
            sessions: engine.sessions.load(Ordering::Relaxed),
            locked: engine.with_store(|store| store.is_locked()).await?,
        })
    }

    async fn connections(&self, role: Role) -> Result<ConnectionsResult, RpcError> {
        let (locked, profiles) = self
            .engine
            .with_store(|store| {
                let names = store.names()?;
                let load = |name: String| {
                    let profile = store.load(&name);
                    (name, profile)
                };
                Ok((store.is_locked(), names.into_iter().map(load).collect()))
            })
            .await?
            .map_err(|error| match role {
                Role::User => crate::store_error(error, ""),
                // The text can name folders and files.
                Role::Agent => {
                    internal("the connection files can't be read. `querent run` tells the user why")
                }
            })
            .map(|found: (bool, Vec<_>)| found)?;
        let connections = profiles
            .into_iter()
            .filter_map(|(name, profile)| match (role, profile) {
                (_, Ok(profile)) => {
                    policy::check_connection(role, &name, &profile, Need::Name).ok()?;
                    Some(ConnectionInfo {
                        name,
                        rules: Some(rules(&profile)),
                        problem: None,
                    })
                }
                // An agent may not even know the name before the rules are known.
                (Role::Agent, Err(_)) => None,
                (Role::User, Err(error)) => Some(ConnectionInfo {
                    name,
                    rules: None,
                    problem: (error != querent_core::StoreError::Locked).then(|| error.to_string()),
                }),
            })
            .collect();
        Ok(ConnectionsResult {
            locked,
            connections,
        })
    }

    async fn open(&self, role: Role, connection: String) -> Result<OpenResult, RpcError> {
        let profile = self.engine.profile(role, &connection, Need::Rows).await?;
        let database = self.engine.connect(&profile, role.purpose()).await?;
        let catalogs = &self.engine.catalogs;
        catalogs.mark_reachable(&connection, role.purpose());
        let session = self.engine.next_id();
        let rules = rules(&profile);
        let started = Session::start(&self.engine, session, connection, rules, database);
        lock(&self.sessions).insert(session, Arc::new(started));
        Ok(OpenResult { session })
    }

    fn encode(&self, id: Option<RequestId>, answer: Answer) -> Frame {
        let answer = answer.map_err(|error| match self.hello.get() {
            Some(hello) => policy::censor(hello.host.role, error),
            None => error,
        });
        encode(&Response::new(id.clone(), answer)).unwrap_or_else(|_| {
            let error = internal("the answer is over the limit of 64 MB. Ask for less at once");
            // A short text always fits.
            encode(&Response::<()>::new(id, Err(error))).unwrap_or_default()
        })
    }

    /// Sends an answer from a place that must not wait.
    fn send_soon(&self, id: Option<RequestId>, answer: Answer) {
        let frame = self.encode(id, answer);
        if let Err(mpsc::error::TrySendError::Full(frame)) = self.output.try_send(frame) {
            let output = self.output.clone();
            let gone = self.gone.clone();
            self.tasks.spawn(async move {
                gone.run_until_cancelled(output.send(frame)).await;
            });
        }
    }
}

fn read<M: Method>(params: Option<&RawValue>) -> Result<M::Params, RpcError> {
    serde_json::from_str(params.map_or("{}", RawValue::get)).map_err(|error| {
        // The text of the error can quote the value that was wrong.
        let reason = if M::NAME == Unlock::NAME {
            "expected a text named `passphrase`".to_owned()
        } else {
            error.to_string()
        };
        let message = format!("wrong parameters for `{}`: {reason}", M::NAME);
        RpcError::new(code::INVALID_PARAMS, message)
    })
}

fn raw(result: &impl Serialize) -> Answer {
    to_raw_value(result).map_err(|_| internal("the answer can't be written as JSON"))
}

fn ready(result: &impl Serialize) -> Work {
    Box::pin(std::future::ready(raw(result)))
}

fn work<R: Serialize>(work: impl Future<Output = Result<R, RpcError>> + Send + 'static) -> Work {
    Box::pin(async move { raw(&work.await?) })
}

fn crashed() -> RpcError {
    internal("this request made a part of the engine crash. The log says where")
}

fn no_session(session: u64) -> RpcError {
    RpcError::new(code::NOT_FOUND, format!("there is no session {session}"))
}

fn no_result(result: u64) -> RpcError {
    RpcError::new(
        code::NOT_FOUND,
        format!("result {result} is gone. The engine keeps the last 20 of a session"),
    )
}
