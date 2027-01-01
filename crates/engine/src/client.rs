//! Serves one client: reads its messages, starts the work and sends the answers.

use std::{
    borrow::Cow,
    collections::HashMap,
    ops::ControlFlow,
    panic::AssertUnwindSafe,
    path::Path,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_util::FutureExt;
use querent_core::{
    Access, AgentAccess, Cell, ChangeProblem, DatabaseKind, Error, ErrorKind, Limits, Origin,
    OriginColumn, Profile, Purpose, RowChange, RowOrder,
    catalog::{Catalog, ObjectKind, ObjectPath, Relation, Schema},
    resolved,
};
use querent_protocol::{
    ClientKind, Frame, FrameError, FrameReader, Incoming, MAX_MESSAGE, Method, PROTOCOL, REQUESTS,
    RequestId, Response, RpcError, VERSION, code, encode,
    methods::{
        ApproveChange, Arrange, ArrangeParams, CHANGE_REQUESTS_CHANGED, CHANGE_RUNS, CellResult,
        ChangeRequests, ChangeStatement, Changes, ChangesResult, CheckChanges, CheckChangesResult,
        Close, CompleteCondition, ConditionResult, ConnectionInfo, Connections, ConnectionsResult,
        Convert, Definition, DefinitionResult, ENGINE_ENDS, Empty, EndTransaction, ExactResult,
        ExactValue, Explain, Export, Fill, FillResult, Follow, FollowParams, FollowResult,
        GetCatalog, GetCell, GetCondition, GetExact, GetOrigin, GetRelation, GetStructure, Import,
        ImportEnd, ImportParams, ImportResult, ImportRows, InitializationOptions, MissingRight,
        More, Open, OpenResult, Outline, PlanKind, ProfileVersion, Read, ReadKey, ReadKeyResult,
        RefuseChange, RelatedRows, RelationResult, Release, RequestChange, Rows, Run, RunParams,
        Save, SaveParams, Shutdown, ShutdownResult, SilenceChanges, Sort, SortResult, SshCommand,
        SshLogin, SshLoginDone, SshLoginResult, Statements, StatementsResult, Status, StatusResult,
        StructureResult, TableName, TestAgentLogin, TestAgentLoginResult, TryApproval, Unlock,
    },
};
use querent_sql::{
    Dialect, Index, OwnOrder, Plan, ending, follow, origin, redis::read_key, rounded, select_all,
};
use serde::{Deserialize, Serialize};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};
use tokio::{
    io::AsyncWriteExt,
    net::UnixStream,
    sync::{
        Mutex as AsyncMutex,
        mpsc::{self, error::TrySendError},
        oneshot,
    },
    time::{Instant, timeout},
};
use tokio_util::{
    sync::{CancellationToken, DropGuard},
    task::TaskTracker,
};
use tracing::{info, warn};

use crate::{
    Engine, Look,
    arrange::{self, Arranged},
    caller::{Asker, Sign},
    catalogs::Change,
    explain::explain,
    export::export,
    host::{Host, rules},
    internal,
    language::{Answer, Language, filled, statements},
    policy::{self, Need, Role},
    results::{FIRST_ROWS, Results, StoredResult},
    room::{Room, Taken},
    save::Order,
    session::{MAY_HIDE, Session, limits},
    transfer::{self, Transfers},
    tunnel::{self, Login},
};

/// Messages that wait for a client that is slow to read. Large answers also need [`Room`],
/// so work for it stops when either is full.
const QUEUE: usize = 64;
/// Requests of one client whose answers it hasn't got yet. A client that asks for more gets an
/// error, and loses its connection if it doesn't even read that.
const MAX_REQUESTS: usize = 1000;
/// The same for the text of these requests. One message of any size always fits.
const MAX_REQUESTS_SIZE: usize = 2 * MAX_MESSAGE;
/// Smaller answers need no room: there can't be enough of them to matter.
const SMALL: usize = 64 * 1024;
/// Definitions are rarely larger. How large one is shows only when it is there.
const DEFINITION: usize = 1024 * 1024;
/// Leaves space for the rest of the message.
const MAX_ANSWER: usize = MAX_MESSAGE - 4096;
/// Each takes a few round trips to the database, and nobody reads a longer list of statements.
const MOST_CHANGES: usize = 1_000;
/// How long somebody who sorts waits for the catalog, which is nearly always there already.
const CATALOG: Duration = Duration::from_secs(2);
/// How long a client gets to read the last messages.
const FLUSH: Duration = Duration::from_secs(1);

type Work = Pin<Box<dyn Future<Output = Reply> + Send>>;

/// An answer, and the room that it takes.
struct Reply {
    answer: Answer,
    room: Option<Taken>,
}

impl From<Answer> for Reply {
    fn from(answer: Answer) -> Self {
        Self { answer, room: None }
    }
}

/// A message for the client.
pub struct Outgoing {
    frame: Frame,
    /// The request that it answers.
    answers: Option<RequestId>,
    _room: Option<Taken>,
}

impl Outgoing {
    pub fn notification(frame: Frame) -> Self {
        Self {
            frame,
            answers: None,
            _room: None,
        }
    }
}

/// Requests whose answers the client hasn't got yet.
#[derive(Default)]
struct Running {
    requests: HashMap<RequestId, (CancellationToken, usize)>,
    /// Of all their messages.
    size: usize,
}

impl Running {
    /// `Err` tells the client why it can't have this one.
    fn add(
        &mut self,
        id: &RequestId,
        cancel: &CancellationToken,
        size: usize,
    ) -> Result<(), &'static str> {
        if self.requests.contains_key(id) {
            return Err("another request with this id is still running");
        }
        if self.requests.len() >= MAX_REQUESTS || self.size + size > MAX_REQUESTS_SIZE {
            return Err("too many requests are waiting for an answer. Read the answers first");
        }
        self.size += size;
        self.requests.insert(id.clone(), (cancel.clone(), size));
        Ok(())
    }

    fn remove(&mut self, id: &RequestId) {
        if let Some((_, size)) = self.requests.remove(id) {
            self.size -= size;
        }
    }
}

/// Too many messages wait for the client.
struct NotReading;

struct Client {
    engine: Arc<Engine>,
    process: Option<i32>,
    /// Why it counts as an agent, whatever it says. Empty while nobody knows, and then the
    /// client can't even introduce itself.
    sign: OnceLock<Option<Sign>>,
    output: mpsc::Sender<Outgoing>,
    room: Room,
    /// Held while an answer is written whose size nobody knows before, so that there is only
    /// one at a time that has no room yet.
    writing: AsyncMutex<()>,
    tasks: TaskTracker,
    gone: CancellationToken,
    /// Set by `initialize`.
    hello: OnceLock<Hello>,
    running: Arc<Mutex<Running>>,
    /// It has asked for the end of the engine.
    ends_engine: AtomicBool,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
    /// Where somebody is typing a password or a code for an SSH server.
    logins: Mutex<HashMap<u64, Login>>,
    /// It wants to hear about the changes that agents ask for.
    watches: Mutex<Option<DropGuard>>,
    transfers: Transfers,
}

struct Hello {
    host: Host,
    language: Language,
    claimed: ClientKind,
}

/// How long a look at the program behind a client may take. Longer than that, and somebody who
/// starts Neovim would notice.
const PATIENCE: Duration = Duration::from_secs(3);

/// The same for a hint that nobody has asked for.
const CHECK_TIME: Duration = Duration::from_secs(10);

/// `None` when it took too long, so that nobody knows yet.
async fn recognize(look: Look, process: Option<i32>) -> Option<Option<Sign>> {
    let (sender, sign) = oneshot::channel();
    // Not one of tokio's threads for slow work. Decrypting can keep all of them busy, and then
    // the user would count as an agent.
    std::thread::Builder::new()
        .name("look".to_owned())
        .spawn(move || sender.send(look(process)))
        .ok()?;
    timeout(PATIENCE, sign).await.ok()?.ok()
}

/// Returns when the client has gone and everything it had is cleaned up or about to be.
pub async fn serve(engine: Arc<Engine>, stream: UnixStream, process: Option<i32>) {
    engine.clients.fetch_add(1, Ordering::Relaxed);
    let number = engine.next_id();
    // Before anything is read, because a program can become another one while it waits.
    let sign = OnceLock::new();
    if let Some(found) = recognize(engine.look, process).await {
        let _ = sign.set(found);
    }
    info!(client = number, process, sign = ?sign.get(), "client connected");
    let (input, mut socket) = stream.into_split();
    let (output, mut queue) = mpsc::channel::<Outgoing>(QUEUE);
    let running = Arc::<Mutex<Running>>::default();
    let mut writer = tokio::spawn({
        let running = Arc::clone(&running);
        async move {
            while let Some(message) = queue.recv().await {
                // Before the client sees the answer, because it may then use the id again.
                if let Some(id) = &message.answers {
                    lock(&running).remove(id);
                }
                if socket.write_all(&message.frame).await.is_err() {
                    break;
                }
            }
            socket
        }
    });
    let gone = engine.stop.child_token();
    let client = Arc::new(Client {
        room: Room::new(gone.clone()),
        writing: AsyncMutex::default(),
        gone,
        engine: Arc::clone(&engine),
        process,
        sign,
        output,
        tasks: TaskTracker::new(),
        hello: OnceLock::new(),
        running,
        ends_engine: AtomicBool::new(false),
        sessions: Mutex::default(),
        logins: Mutex::default(),
        watches: Mutex::default(),
        transfers: Transfers::default(),
    });

    let mut messages = FrameReader::new(input);
    loop {
        let message = tokio::select! {
            message = messages.next() => message,
            () = client.gone.cancelled() => break,
        };
        match message {
            Ok(Some(frame)) => {
                if client.sign.get().is_none() {
                    client.look_again(number).await;
                }
                if client.receive(number, &frame).is_break() {
                    break;
                }
            }
            Ok(None) => break,
            Err(FrameError::Io(_) | FrameError::Incomplete) => break,
            Err(error) => {
                // What follows can't be read either.
                warn!(client = number, %error, "client sends garbage");
                let error = RpcError::new(code::PARSE_ERROR, error.to_string());
                // It is about to lose its connection anyway.
                let _ = client.refuse(None, error);
                break;
            }
        }
    }

    client.gone.cancel();
    client.tasks.close();
    client.tasks.wait().await;
    // The sessions, whose statements have ended by now, roll back on their own.
    let ends_engine = client.ends_engine.load(Ordering::Relaxed);
    drop(client);
    match timeout(FLUSH, &mut writer).await {
        // The end of the connection tells the client that the engine has ended.
        Ok(Ok(socket)) if ends_engine => lock(&engine.farewell).push(socket),
        Ok(_) => {}
        Err(_) => writer.abort(),
    }
    engine.clients.fetch_sub(1, Ordering::Relaxed);
    info!(client = number, "client left");
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Client {
    fn sign(&self) -> Option<&Sign> {
        self.sign.get()?.as_ref()
    }

    /// The role of a client that claims to be this.
    fn role(&self, claimed: Option<ClientKind>) -> Result<Role, RpcError> {
        match self.sign.get() {
            Some(sign) => Ok(policy::role(claimed, sign.as_ref())),
            None => Err(internal(
                "this computer is so busy that the engine can't find out whether an AI agent has \
                 started this program. Try again",
            )),
        }
    }

    async fn look_again(&self, number: u64) {
        let look = recognize(self.engine.look, self.process);
        if let Some(Some(sign)) = self.gone.run_until_cancelled(look).await {
            info!(client = number, ?sign, "client recognized");
            let _ = self.sign.set(sign);
        }
    }

    /// Handles one message. It never waits, because the next message may be the one that
    /// cancels the slow work.
    fn receive(self: &Arc<Self>, number: u64, frame: &[u8]) -> ControlFlow<()> {
        self.handle(frame).unwrap_or_else(|NotReading| {
            warn!(client = number, "client does not read its answers");
            ControlFlow::Break(())
        })
    }

    fn handle(self: &Arc<Self>, frame: &[u8]) -> Result<ControlFlow<()>, NotReading> {
        let message: Incoming = match serde_json::from_slice(frame) {
            Ok(message) => message,
            Err(error) => {
                // Only the kind of mistake: the text could quote the message.
                let error = format!("this is not a JSON-RPC message ({:?})", error.classify());
                self.refuse(None, RpcError::new(code::PARSE_ERROR, error))?;
                return Ok(ControlFlow::Continue(()));
            }
        };
        match (message.method, message.id) {
            (Some(method), Some(id)) => {
                self.request(id, &method, message.params, frame.len())?;
            }
            (Some(method), None) => return Ok(self.notification(&method, message.params)),
            (None, None) if message.error.is_none() => {
                // Also a batch of requests, which the Language Server Protocol doesn't have.
                let error = "this is neither a request nor an answer";
                self.refuse(None, RpcError::new(code::INVALID_REQUEST, error))?;
            }
            // An answer. The engine doesn't ask its clients anything so far.
            (None, _) => {}
        }
        Ok(ControlFlow::Continue(()))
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
                    && let Some((cancel, _)) = lock(&self.running).requests.get(&id)
                {
                    cancel.cancel();
                }
            }
            _ => {
                if let Some(hello) = self.hello.get()
                    && policy::check_method(hello.host.role, method).is_ok()
                {
                    // A mistake in there should cost an answer, not the user's transactions.
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        hello.language.notification(method, params);
                    }));
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn request(
        self: &Arc<Self>,
        id: RequestId,
        method: &str,
        params: Option<&RawValue>,
        size: usize,
    ) -> Result<(), NotReading> {
        // Not a child of `gone`, which fires first: a running statement has to be cancelled in
        // the database, while other work can just be dropped.
        let cancel = self.gone.child_token();
        let added = lock(&self.running).add(&id, &cancel, size);
        if let Err(error) = added {
            return self.refuse(Some(id), RpcError::new(code::INVALID_REQUEST, error));
        }
        let started =
            std::panic::catch_unwind(AssertUnwindSafe(|| self.start(method, params, &cancel)));
        let work = match started {
            Ok(Ok(work)) => work,
            Ok(Err(error)) => Box::pin(std::future::ready(Err(error).into())),
            Err(_) => Box::pin(std::future::ready(Err(crashed()).into())),
        };
        // These have to say what became of a statement also when they are cancelled.
        let waits_for_database = [
            Run::NAME,
            EndTransaction::NAME,
            Save::NAME,
            RequestChange::NAME,
            ApproveChange::NAME,
            // Its window stays open whatever happens here.
            TryApproval::NAME,
            Arrange::NAME,
            Read::NAME,
            More::NAME,
            GetStructure::NAME,
            Convert::NAME,
            Import::NAME,
            ImportRows::NAME,
            ImportEnd::NAME,
        ]
        .contains(&method);
        let ends_engine = method == Shutdown::NAME;
        let client = Arc::clone(self);
        self.tasks.spawn(async move {
            let work = AssertUnwindSafe(work).catch_unwind();
            let reply = if waits_for_database {
                work.await
            } else {
                match cancel.run_until_cancelled(work).await {
                    Some(reply) => reply,
                    // The engine is being stopped, or nobody listens. A client that is only just
                    // connecting sees the end of the connection and tries again.
                    None if client.gone.is_cancelled() => return,
                    None => Ok(Err(RpcError::new(code::CANCELLED, "cancelled")).into()),
                }
            };
            let mut reply = reply.unwrap_or_else(|_| Err(crashed()).into());
            if let Ok(json) = &reply.answer
                && reply.room.is_none()
                && json.get().len() > SMALL
            {
                reply.room = client.room.take(json.get().len()).await;
            }
            let done = ends_engine && reply.answer.is_ok();
            let message = client.message(Some(id), reply);
            // An error means that the client is gone. The queue empties itself or breaks, so
            // this can't wait forever once the client goes away.
            tokio::select! {
                // An engine that is being stopped still says what became of a statement.
                biased;
                _ = client.output.send(message) => {}
                () = client.gone.cancelled() => {}
            }
            if done {
                client.ends_engine.store(true, Ordering::Relaxed);
                client.engine.stop.cancel();
            }
        });
        Ok(())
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
            None if method == Shutdown::NAME => self.role(None)?,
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
            Shutdown::NAME => ready(&ShutdownResult {
                window_open: self.engine.approvals.has_window(),
            }),
            Status::NAME => work(async move { client.status(role).await }),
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
            TestAgentLogin::NAME => {
                let params = read::<TestAgentLogin>(params)?;
                work(async move { client.test_agent_login(params.connection).await })
            }
            CheckChanges::NAME => {
                let params = read::<CheckChanges>(params)?;
                work(async move { client.check_changes(params.connection).await })
            }
            SshLogin::NAME => {
                let params = read::<SshLogin>(params)?;
                work(async move { client.ssh_login(params.connection).await })
            }
            SshLoginDone::NAME => {
                let params = read::<SshLoginDone>(params)?;
                let login = lock(&self.logins).remove(&params.login).ok_or_else(|| {
                    RpcError::new(code::NOT_FOUND, "there is no such login at an SSH server")
                })?;
                work(async move {
                    client.engine.tunnels.finish_login(login).await?;
                    client.engine.catalogs.forget_failures();
                    Ok(Empty {})
                })
            }
            Close::NAME => {
                let params = read::<Close>(params)?;
                let session = lock(&self.sessions)
                    .remove(&params.session)
                    .ok_or_else(|| no_session(params.session))?;
                self.transfers.forget(params.session);
                let closed = session.close();
                work(async move {
                    closed.await;
                    Ok(Empty {})
                })
            }
            Statements::NAME => {
                let params = read::<Statements>(params)?;
                let encoding = self.hello.get().ok_or_else(crashed)?.language.encoding();
                work(async move {
                    let engine = &client.engine;
                    let profile = engine.profile(role, &params.connection, Need::Rows).await?;
                    let version = engine.catalogs.version(&profile);
                    let split = move || statements(params, encoding, profile.kind);
                    let rules = rules(&profile);
                    let statements = tokio::task::spawn_blocking(split)
                        .await
                        .map_err(|_| crashed())?;
                    Ok(StatementsResult {
                        statements,
                        rules,
                        version,
                    })
                })
            }
            Explain::NAME => {
                let params = read::<Explain>(params)?;
                let host = self.host()?;
                work(async move {
                    let name = &params.connection;
                    let profile = client.engine.profile(role, name, Need::Rows).await?;
                    // MariaDB spells it another way, and MySQL can't measure everything.
                    let catalog = match (params.how, profile.kind) {
                        (PlanKind::Measured, DatabaseKind::Mysql) => {
                            Some(host.catalog(name, false).await?)
                        }
                        _ => None,
                    };
                    explain(profile.kind, catalog.as_deref(), &params.sql, params.how)
                })
            }
            Fill::NAME => {
                let params = read::<Fill>(params)?;
                let encoding = self.hello.get().ok_or_else(crashed)?.language.encoding();
                work(async move {
                    let engine = &client.engine;
                    let profile = engine.profile(role, &params.connection, Need::Rows).await?;
                    let version = engine.catalogs.version(&profile);
                    let fill = move || filled(params.statements, encoding, profile.kind);
                    let rules = rules(&profile);
                    let statements = tokio::task::spawn_blocking(fill)
                        .await
                        .map_err(|_| crashed())?;
                    Ok(FillResult {
                        statements,
                        rules,
                        version,
                    })
                })
            }
            Run::NAME => {
                let mut params = read::<Run>(params)?;
                if role == Role::Agent {
                    // Whatever an agent runs can't write and is undone anyway.
                    params.plan = None;
                }
                client.run(role, params, None, cancel)?
            }
            EndTransaction::NAME => {
                let params = read::<EndTransaction>(params)?;
                let kind = lock(&self.sessions)
                    .get(&params.session)
                    .map(|session| session.rules.kind)
                    .ok_or_else(|| no_session(params.session))?;
                let run = RunParams {
                    confirmed: true,
                    ..RunParams::new(params.session, ending(kind, params.how))
                };
                client.run(role, run, None, cancel)?
            }
            RequestChange::NAME => {
                if role == Role::User {
                    return Err(RpcError::new(
                        code::REFUSED,
                        "only agents have to ask for a change. `querent run` runs it right away",
                    ));
                }
                let params = read::<RequestChange>(params)?;
                let cancel = cancel.clone();
                work(async move {
                    let asker = Asker::of(client.sign(), client.process);
                    let begun = CancellationToken::new();
                    let work = client.engine.request_change(asker, params, &begun, &cancel);
                    client.and_tell(work, &begun, CHANGE_RUNS).await
                })
            }
            ChangeRequests::NAME => {
                let params = read::<ChangeRequests>(params)?;
                match params.watch {
                    Some(true) => self.watch_requests()?,
                    Some(false) => drop(lock(&self.watches).take()),
                    None => {}
                }
                ready(&self.engine.approvals.list())
            }
            ApproveChange::NAME => {
                let params = read::<ApproveChange>(params)?;
                let cancel = cancel.clone();
                work(async move {
                    let work = client.engine.approve_change(params, &cancel);
                    client
                        .and_tell(work, &client.engine.stop, ENGINE_ENDS)
                        .await
                })
            }
            RefuseChange::NAME => {
                let params = read::<RefuseChange>(params)?;
                self.engine.approvals.refuse(params)?;
                ready(&Empty {})
            }
            SilenceChanges::NAME => {
                let params = read::<SilenceChanges>(params)?;
                self.engine.approvals.silence(params.silent);
                ready(&Empty {})
            }
            TryApproval::NAME => work(async move { client.engine.try_approval().await }),
            ReadKey::NAME => {
                let params = read::<ReadKey>(params)?;
                let text = read_key(&params.key, &params.type_name).ok_or_else(|| {
                    let message = format!("nobody knows how to read a `{}`", params.type_name);
                    RpcError::new(code::INVALID_PARAMS, message)
                })?;
                ready(&ReadKeyResult { text })
            }
            Rows::NAME => {
                let params = read::<Rows>(params)?;
                let (id, session, result) = self.result(params.result)?;
                Box::pin(async move {
                    if let Err(error) = client.check_again(role, id, &session, false).await {
                        return Err(error).into();
                    }
                    let page = result.page(params.offset, params.limit);
                    let room = client.room.take(page.size).await;
                    let answer = raw(&page).and_then(|json| {
                        if json.get().len() <= MAX_ANSWER {
                            return Ok(json);
                        }
                        // A page has more than one row only when it is far smaller.
                        Err(internal(
                            "this row is over the limit of 64 MB for one message. Select less of \
                             it, or run the statement with a smaller `maxCell`",
                        ))
                    });
                    Reply { answer, room }
                })
            }
            GetCell::NAME => {
                let params = read::<GetCell>(params)?;
                let (_, _, result) = self.result(params.result)?;
                Box::pin(async move {
                    let row = result.rows(params.row, 1).first();
                    let Some(cell) = row.and_then(|row| row.get(params.column)) else {
                        let error = "this result has no such row or column";
                        return Err(RpcError::new(code::INVALID_PARAMS, error)).into();
                    };
                    let size = cell.as_str().map_or(0, str::len);
                    let room = client.room.take(size).await;
                    let value = cell.clone();
                    let answer = raw(&CellResult { value });
                    Reply { answer, room }
                })
            }
            GetOrigin::NAME => {
                let params = read::<GetOrigin>(params)?;
                let (_, session, result) = self.result(params.result)?;
                if params.hold {
                    session.results().hold(params.result);
                }
                let host = self.host()?;
                work(async move { Ok(changeable(&host, &session, &result).await?.1) })
            }
            GetExact::NAME => {
                let params = read::<GetExact>(params)?;
                let (_, session, result) = self.result(params.result)?;
                let host = self.host()?;
                work(async move {
                    let values = exact(&host, &session, &result, params.row).await?;
                    Ok(ExactResult { values })
                })
            }
            Follow::NAME => {
                let params = read::<Follow>(params)?;
                let (_, session, result) = self.result(params.result)?;
                let host = self.host()?;
                work(async move { related(&host, &session, &result, params).await })
            }
            Changes::NAME => {
                let params = read::<Changes>(params)?;
                let (_, session, result) = self.result(params.result)?;
                let host = self.host()?;
                work(async move {
                    let engine = &client.engine;
                    let name = &session.connection;
                    let profile = engine.profile(role, name, Need::Rows).await?;
                    let version = engine.catalogs.version(&profile);
                    if version != session.version {
                        return Err(outdated(name));
                    }
                    let checks_keys = checks_keys(&session, &profile).await;
                    let planned =
                        plan(&host, &session, &result, params.changes, checks_keys).await?;
                    let (statements, notes, problems) = match planned {
                        Ok(plan) => {
                            let steps = plan.steps.into_iter().map(|step| ChangeStatement {
                                text: step.text,
                                change: step.change,
                                spans: step.spans,
                            });
                            (steps.collect(), plan.notes, Vec::new())
                        }
                        Err(problems) => (Vec::new(), Vec::new(), problems),
                    };
                    Ok(ChangesResult {
                        statements,
                        problems,
                        notes,
                        rules: rules(&profile),
                        version,
                    })
                })
            }
            Save::NAME => {
                let params = read::<Save>(params)?;
                self.save(role, params, cancel)?
            }
            Export::NAME => {
                let params = read::<Export>(params)?;
                let (_, session, result) = self.result(params.result)?;
                let kind = session.rules.kind;
                Box::pin(async move {
                    // One at a time, because nobody knows the size before.
                    let _alone = client.writing.lock().await;
                    let exported = tokio::task::spawn_blocking(move || {
                        export(&result, &params, kind).and_then(|exported| raw(&exported))
                    });
                    let answer = exported.await.unwrap_or_else(|_| Err(crashed()));
                    let size = answer.as_ref().map_or(0, |json| json.get().len());
                    let room = client.room.take(size).await;
                    Reply { answer, room }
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
            Sort::NAME => {
                let params = read::<Sort>(params)?;
                let (_, session, result) = self.result(params.result)?;
                let kind = session.rules.kind;
                let host = self.host()?;
                Box::pin(async move {
                    let own = order_of_values(&host, &session, &result, params.order).await;
                    let sort = move || arrange::sort(&result, params.order, &own, kind);
                    let sorted = tokio::task::spawn_blocking(sort).await;
                    let sorted = match sorted.unwrap_or_else(|_| Err(crashed())) {
                        Ok(sorted) => Arc::new(sorted),
                        Err(error) => return Err(error).into(),
                    };
                    let id = client.engine.next_id();
                    session.results().add(id, Arc::clone(&sorted));
                    let page = sorted.page(0, FIRST_ROWS);
                    let room = client.room.take(page.size).await;
                    let mut sorted = SortResult {
                        result: id,
                        rows: page.rows.into_iter().map(Cow::into_owned).collect(),
                        row_count: sorted.len(),
                    };
                    let answer = raw(&sorted).and_then(|json| {
                        if json.get().len() <= MAX_ANSWER {
                            return Ok(json);
                        }
                        // It can still ask for the rows on their own.
                        sorted.rows.clear();
                        raw(&sorted)
                    });
                    Reply { answer, room }
                })
            }
            Arrange::NAME => client.arrange(role, read::<Arrange>(params)?, cancel)?,
            GetCondition::NAME => {
                let params = read::<GetCondition>(params)?;
                let (_, session, result) = self.bare_result(params.result)?;
                let kind = session.rules.kind;
                let text = arrange::condition(&result, params.row, params.column, kind)?;
                ready(&ConditionResult { text })
            }
            CompleteCondition::NAME => {
                let params = read::<CompleteCondition>(params)?;
                let (_, session, result) = self.bare_result(params.result)?;
                let kind = session.rules.kind;
                ready(&arrange::complete(
                    &result,
                    &params.text,
                    params.position,
                    kind,
                )?)
            }
            GetCatalog::NAME => {
                let params = read::<GetCatalog>(params)?;
                let host = self.host()?;
                Box::pin(async move {
                    let catalog = match host.catalog(&params.connection, params.refresh).await {
                        Ok(catalog) => catalog,
                        Err(error) => return Err(error).into(),
                    };
                    let _alone = client.writing.lock().await;
                    let answer = raw(&*catalog);
                    let size = answer.as_ref().map_or(0, |json| json.get().len());
                    let room = client.room.take(size).await;
                    Reply { answer, room }
                })
            }
            Outline::NAME => {
                let params = read::<Outline>(params)?;
                let host = self.host()?;
                work(async move {
                    let catalog = host.catalog(&params.connection, params.refresh).await?;
                    Ok(outline(&catalog, params.schema.as_deref()))
                })
            }
            GetRelation::NAME => {
                let params = read::<GetRelation>(params)?;
                let host = self.host()?;
                work(async move {
                    let kind = host.rules(&params.connection).await?.kind;
                    let catalog = host.catalog(&params.connection, false).await?;
                    let schema = catalog.schemas.iter().find(|s| s.name == params.schema);
                    let mut relations = schema.iter().flat_map(|schema| &schema.relations);
                    let relation = relations.find(|relation| relation.name == params.name);
                    let relation = relation.ok_or_else(|| {
                        let message = format!(
                            "there is no table or view `{}` in `{}` any more. Refresh the list",
                            params.name, params.schema
                        );
                        RpcError::from(Error::new(ErrorKind::NotFound, message))
                    })?;
                    let select = match Dialect::of(kind) {
                        Some(dialect) => select_all(&params.schema, &params.name, dialect),
                        // For Redis, that is the command which lists a group of keys.
                        None => {
                            let object = ObjectPath {
                                kind: ObjectKind::Relation,
                                schema: params.schema,
                                name: params.name,
                                relation: None,
                                signature: None,
                            };
                            host.definition(&params.connection, object).await?
                        }
                    };
                    Ok(RelationResult {
                        relation: relation.clone(),
                        select,
                    })
                })
            }
            Definition::NAME => {
                let params = read::<Definition>(params)?;
                let host = self.host()?;
                Box::pin(async move {
                    let room = client.room.take(DEFINITION).await;
                    let sql = host.definition(&params.connection, params.object).await;
                    let answer = sql.and_then(|sql| raw(&DefinitionResult { sql }));
                    Reply { answer, room }
                })
            }
            Read::NAME => {
                let params = read::<Read>(params)?;
                let session = self.session(params.session)?;
                let cancel = cancel.clone();
                work(async move {
                    let session = (params.session, session);
                    let stops = (&cancel, &client.gone);
                    let transfers = &client.transfers;
                    transfer::read(&client.engine, transfers, session, params.sql, stops).await
                })
            }
            More::NAME => {
                let params = read::<More>(params)?;
                let reading = self.transfers.reading(params.reading)?;
                let cancel = cancel.clone();
                Box::pin(async move {
                    let (number, transfers) = (params.reading, &client.transfers);
                    let more = match reading.more(number, transfers, &cancel).await {
                        Ok(more) => more,
                        Err(error) => return Err(error).into(),
                    };
                    let answer = raw(&more).and_then(|json| {
                        if json.get().len() <= MAX_ANSWER {
                            return Ok(json);
                        }
                        // There is more than one row only when they are far smaller.
                        reading.stop(number, transfers);
                        Err(internal(
                            "a row is over the limit of 64 MB for one message. Leave out the \
                             column with the large values, or that row",
                        ))
                    });
                    answer.into()
                })
            }
            GetStructure::NAME => {
                let params = read::<GetStructure>(params)?;
                let session = self.session(params.session)?;
                let cancel = cancel.clone();
                work(async move {
                    let structure = transfer::structure(&session, params.table, &cancel).await?;
                    Ok(StructureResult { structure })
                })
            }
            Convert::NAME => {
                let params = read::<Convert>(params)?;
                let session = self.session(params.session)?;
                let cancel = cancel.clone();
                work(async move {
                    let converted = transfer::convert(&session, params, &cancel).await?;
                    if raw(&converted)?.get().len() > MAX_ANSWER {
                        return Ok(transfer::too_long_to_compare());
                    }
                    Ok(converted)
                })
            }
            Import::NAME => self.import(read::<Import>(params)?, cancel)?,
            ImportRows::NAME => {
                let params = read::<ImportRows>(params)?;
                let (import, rows) = (params.import, params.rows);
                work(self.transfers.import_rows(import, rows, cancel.clone())?)
            }
            ImportEnd::NAME => {
                let params = read::<ImportEnd>(params)?;
                work(self.transfers.import_end(params.import, params.rows)?)
            }
            _ => {
                let answer = self
                    .hello
                    .get()
                    .and_then(|hello| hello.language.request(method, params));
                match answer {
                    Some(answer) => Box::pin(async move { answer.await.into() }),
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

    /// Does the work, and sends the client a notification when something happens before its end.
    async fn and_tell<T>(
        &self,
        work: impl Future<Output = T>,
        event: &CancellationToken,
        method: &str,
    ) -> T {
        let mut work = std::pin::pin!(work);
        tokio::select! {
            biased;
            done = &mut work => return done,
            () = event.cancelled() => {}
        }
        let tell = async {
            if let Ok(host) = self.host() {
                host.notify(method, Empty {}).await;
            }
        };
        // Nobody waits for a client that is slow to read.
        tokio::select! {
            done = &mut work => return done,
            () = tell => {}
        }
        work.await
    }

    /// Tells the client from now on when there are other requests of agents.
    fn watch_requests(&self) -> Result<(), RpcError> {
        let host = self.host()?;
        let mut watches = lock(&self.watches);
        if watches.is_some() {
            return Ok(());
        }
        let (watching, mut changes) = self.engine.approvals.watch();
        let end = CancellationToken::new();
        let teller = host.clone();
        host.spawn(
            end.clone()
                .run_until_cancelled_owned(async move {
                    while changes.changed().await.is_ok() {
                        teller.notify(CHANGE_REQUESTS_CHANGED, Empty {}).await;
                    }
                })
                .map(|_| drop(watching)),
        );
        *watches = Some(end.drop_guard());
        Ok(())
    }

    fn session(&self, number: u64) -> Result<Arc<Session>, RpcError> {
        let session = lock(&self.sessions).get(&number).cloned();
        session.ok_or_else(|| no_session(number))
    }

    fn import(
        self: &Arc<Self>,
        params: ImportParams,
        cancel: &CancellationToken,
    ) -> Result<Work, RpcError> {
        let session = self.session(params.session)?;
        let order = RunParams {
            connection: Some(params.connection.clone()),
            version: Some(params.version),
            ..RunParams::new(params.session, String::new())
        };
        check_order(&session, &order)?;
        transfer::check_import(&session.rules, &params)?;
        let (client, cancel) = (Arc::clone(self), cancel.clone());
        let check = client
            .check_again(Role::User, params.session, &session, true)
            .boxed();
        Ok(work(async move {
            let session = (params.session, session);
            let (engine, transfers) = (&client.engine, &client.transfers);
            let import =
                transfer::begin_import(engine, transfers, session, params, cancel, check).await?;
            Ok(ImportResult { import })
        }))
    }

    /// Puts a statement in the queue of its session, before the next message is read.
    fn run(
        self: &Arc<Self>,
        role: Role,
        params: RunParams,
        arranged: Option<Arranged>,
        cancel: &CancellationToken,
    ) -> Result<Work, RpcError> {
        let client = Arc::clone(self);
        let session = lock(&self.sessions)
            .get(&params.session)
            .cloned()
            .ok_or_else(|| no_session(params.session))?;
        check_order(&session, &params)?;
        policy::check_run(
            role,
            &session.connection,
            &session.rules,
            &params.sql,
            params.confirmed,
        )?;
        let limits = limits(role, &session.rules, &params);
        // It has to be in the queue before the next message is read, so the last check
        // happens there.
        let room = self.room.clone();
        let cancel = cancel.clone();
        let check = {
            let user_too = params.version.is_some();
            client
                .check_again(role, params.session, &session, user_too)
                .boxed()
        };
        let answer = session.run(params, arranged, limits, cancel, room, check);
        Ok(Box::pin(async move {
            let (result, room) = answer.await;
            let answer = result.and_then(|mut result| {
                let json = raw(&result)?;
                if json.get().len() <= MAX_ANSWER {
                    return Ok(json);
                }
                // The statement has run, and the client has to know. It can still ask
                // for the rows on their own.
                result.rows.clear();
                raw(&result)
            });
            Reply { answer, room }
        }))
    }

    /// Runs the statement of a result once more, with a condition and an order around it.
    fn arrange(
        self: &Arc<Self>,
        role: Role,
        params: ArrangeParams,
        cancel: &CancellationToken,
    ) -> Result<Work, RpcError> {
        let client = Arc::clone(self);
        let session = lock(&self.sessions)
            .get(&params.session)
            .cloned()
            .ok_or_else(|| no_session(params.session))?;
        // Not `NOT_FOUND`, which would mean that the session has lost its connection.
        let (_, owner, result) = self.bare_result(params.result).map_err(|_| {
            RpcError::new(
                code::OUTDATED,
                "the engine doesn't have these rows any more, so nothing was run. Run the statement \
                 again first",
            )
        })?;
        for session in [&session, &owner] {
            check_session(session, (params.connection.as_ref(), params.version))?;
        }
        let kind = session.rules.kind;
        let (filter, order) = (params.filter, params.order);
        let depends = arrange::depends_on_server(&result, filter.as_deref(), order, kind);
        let own = arrange::order_of_values(&result, order, None, kind);
        let needs_catalog = own == OwnOrder::Unknown;
        let host = self.host()?;
        let original = Arc::clone(&result);
        let cancel = cancel.clone();
        let stop = cancel.clone();
        let start = move |is_mariadb: bool, own: OwnOrder| {
            let rows = params.max_rows.unwrap_or(Limits::default().rows);
            let needs_escapes = result.needs_escapes;
            let filter = filter.as_deref();
            let there = owner.names();
            let arranged =
                Arranged::new(result, filter, (order, own), rows, kind, is_mariadb, there)?;
            let run = RunParams {
                max_rows: Some(rows),
                max_cell: params.max_cell,
                show_cell: params.show_cell,
                connection: params.connection,
                version: params.version,
                needs_escapes,
                ..RunParams::new(params.session, arranged.text())
            };
            client.run(role, run, Some(arranged), &cancel)
        };
        if !depends && !needs_catalog {
            return start(false, own);
        }
        // Once it is cancelled, `start` says so.
        Ok(Box::pin(async move {
            let mut own = own;
            if needs_catalog {
                let order = order_of_values(&host, &session, &original, order);
                own = stop.run_until_cancelled(order).await.unwrap_or(own);
            }
            let mut is_mariadb = false;
            if depends {
                let version = session.ask("select version()".to_owned());
                let version = stop.run_until_cancelled(version).await.flatten();
                let version = version.as_ref().and_then(|row| row.first()?.as_str());
                is_mariadb = version.is_some_and(|version| version.contains("MariaDB"));
            }
            match start(is_mariadb, own) {
                Ok(work) => work.await,
                Err(error) => Err(error).into(),
            }
        }))
    }

    /// Checks changes of rows once more, and runs them if they still mean the same.
    fn save(
        self: &Arc<Self>,
        role: Role,
        params: SaveParams,
        cancel: &CancellationToken,
    ) -> Result<Work, RpcError> {
        let client = Arc::clone(self);
        let session = lock(&self.sessions)
            .get(&params.session)
            .cloned()
            .ok_or_else(|| no_session(params.session))?;
        // Not `NOT_FOUND`, which would mean that the session has lost its connection.
        let (_, owner, result) = self.result(params.result).map_err(|_| {
            RpcError::new(
                code::OUTDATED,
                "the engine doesn't have these rows any more, so nothing was run",
            )
        })?;
        for session in [&session, &owner] {
            let named = (Some(&params.connection), Some(params.version));
            check_session(session, named)?;
        }
        if session.rules.production && !params.confirmed {
            return Err(RpcError::new(
                code::NEEDS_CONFIRMATION,
                format!("`{}` is a production database", session.connection),
            ));
        }
        let host = self.host()?;
        let room = self.room.clone();
        let cancel = cancel.clone();
        Ok(Box::pin(async move {
            // What the notes say doesn't matter any more.
            let planned = plan(&host, &owner, &result, params.changes, true);
            let plan = match cancel.run_until_cancelled(planned).await {
                Some(Ok(Ok(plan))) => plan,
                Some(Err(error)) => return Err(error).into(),
                None => {
                    let error = Error::new(ErrorKind::Cancelled, "cancelled before it started");
                    return Err(error.into()).into();
                }
                Some(Ok(Err(_))) => return Err(means_something_else()).into(),
            };
            let texts = plan.steps.iter().map(|step| &step.text);
            if plan.steps.is_empty() || !texts.eq(&params.statements) {
                return Err(means_something_else()).into();
            }
            let order = Order {
                plan,
                kind: session.rules.kind,
                result,
                any_settings: params.any_settings,
            };
            let check = client
                .check_again(role, params.session, &session, true)
                .boxed();
            let replaces = (params.result, owner);
            let (saved, room) = session.save(order, replaces, cancel, room, check).await;
            let answer = saved.and_then(|mut saved| {
                let json = raw(&saved)?;
                if json.get().len() <= MAX_ANSWER {
                    return Ok(json);
                }
                saved.rows.clear();
                raw(&saved)
            });
            Reply { answer, room }
        }))
    }

    /// A result that the engine still has, with its session.
    fn result(&self, wanted: u64) -> Result<(u64, Arc<Session>, Arc<StoredResult>), RpcError> {
        self.find_result(wanted, Results::get)
    }

    /// As `result`, but maybe without its rows.
    fn bare_result(&self, wanted: u64) -> Result<(u64, Arc<Session>, Arc<StoredResult>), RpcError> {
        self.find_result(wanted, Results::get_bare)
    }

    fn find_result(
        &self,
        wanted: u64,
        get: fn(&Results, u64) -> Option<Arc<StoredResult>>,
    ) -> Result<(u64, Arc<Session>, Arc<StoredResult>), RpcError> {
        let sessions = lock(&self.sessions);
        let mut found = sessions.iter().filter_map(|(id, session)| {
            let result = get(&session.results(), wanted)?;
            Some((*id, Arc::clone(session), result))
        });
        found.next().ok_or_else(|| no_result(wanted))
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
        let role = self.role(Some(options.client))?;
        self.check_files(&options)?;
        // An agent can't choose who signs in for the user.
        if let Some(socket) = options.ssh_auth_sock.clone().filter(|_| role == Role::User) {
            self.engine.tunnels.learn_agent(socket);
        }
        let host = Host {
            engine: Arc::clone(&self.engine),
            role,
            output: self.output.clone(),
            tasks: self.tasks.clone(),
            gone: self.gone.clone(),
        };
        let shared = Arc::clone(&self.engine.language);
        let (language, capabilities) = Language::new(host.clone(), shared, params);
        if self
            .hello
            .set(Hello {
                host,
                language,
                claimed: options.client,
            })
            .is_err()
        {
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
            "experimental": {"querent": {"protocol": PROTOCOL, "version": VERSION, "requests": REQUESTS}},
        }))
    }

    /// The engine keeps the settings of whoever has started it. A client with others would see
    /// connections that it doesn't expect, or none.
    fn check_files(&self, options: &InitializationOptions) -> Result<(), RpcError> {
        let Some(files) = &self.engine.files else {
            return Ok(());
        };
        // The engine has resolved its paths when it started, and only that counts: one that has
        // become a link since doesn't lead it anywhere else.
        let is_same =
            |client: &Path, engine: &Path| client == engine || resolved(client) == *engine;
        let folder = (&options.config_dir, &files.config_dir);
        let key = (&options.ssh_key, &files.ssh_key);
        for ((client, engine), what, settings) in [
            (
                folder,
                "the connection files in",
                "QUERENT_CONFIG_DIR, XDG_CONFIG_HOME or HOME",
            ),
            (key, "the SSH key", "QUERENT_SSH_KEY or HOME"),
        ] {
            let Some(client) = client.as_ref().filter(|client| !is_same(client, engine)) else {
                continue;
            };
            return Err(RpcError::new(
                code::INVALID_REQUEST,
                format!(
                    "the running engine uses {what} `{}`, but this program is set to `{}`. That \
                     comes from {settings}. Either change it here, or let the user run `querent \
                     stop`: the next command starts an engine with its own settings",
                    engine.display(),
                    client.display()
                ),
            ));
        }
        Ok(())
    }

    async fn status(&self, role: Role) -> Result<StatusResult, RpcError> {
        let engine = &self.engine;
        Ok(StatusResult {
            version: VERSION.to_owned(),
            requests: REQUESTS,
            pid: match role {
                Role::User => std::process::id(),
                Role::Agent => 0,
            },
            uptime_seconds: engine.started.elapsed().as_secs(),
            clients: engine.clients.load(Ordering::Relaxed),
            sessions: engine.sessions.load(Ordering::Relaxed),
            locked: engine.with_store(|store| store.is_locked()).await?,
            agent: match (self.sign(), self.hello.get().map(|hello| hello.claimed)) {
                (Some(sign), _) => Some(sign.to_string()),
                (None, Some(ClientKind::Agent)) => Some("it says so itself.".to_owned()),
                (None, _) => None,
            },
            notes: engine.origin.note().into_iter().collect(),
            window_open: role == Role::User && engine.approvals.has_window(),
        })
    }

    /// An agent keeps a session only as long as nobody has changed the connection, so that the
    /// user can take away a permission at once. For a user who has named a version, only the
    /// statement doesn't run, because the session can have a transaction open.
    fn check_again(
        self: &Arc<Self>,
        role: Role,
        id: u64,
        session: &Session,
        user_too: bool,
    ) -> impl Future<Output = Result<(), RpcError>> + Send + use<> {
        let client = Arc::clone(self);
        let (name, version) = (session.connection.clone(), session.version);
        async move {
            if role == Role::User && !user_too {
                return Ok(());
            }
            let engine = &client.engine;
            let profile = engine.profile(role, &name, Need::Rows).await;
            let checked = profile.and_then(|profile| {
                if engine.catalogs.version(&profile) == version {
                    return Ok(());
                }
                if role == Role::User {
                    return Err(outdated(&name));
                }
                Err(RpcError::new(
                    code::NOT_FOUND,
                    format!(
                        "the user has changed `{name}`, so this session has ended. Open a new one"
                    ),
                ))
            });
            if checked.is_err() && role == Role::Agent {
                lock(&client.sessions).remove(&id);
            }
            checked
        }
    }

    async fn connections(&self, role: Role) -> Result<ConnectionsResult, RpcError> {
        let _place = self.engine.place_to_load(role).await;
        let started = Instant::now();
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
                        agent_login: profile.agent_login.is_some(),
                        takes_requests: profile.takes_requests(),
                        via: match role {
                            Role::User => profile.ssh.as_ref().map(|ssh| ssh.host.clone()),
                            Role::Agent => None,
                        },
                        problem: None,
                    })
                }
                // An agent may not even know the name before the rules are known.
                (Role::Agent, Err(_)) => None,
                (Role::User, Err(error)) => Some(ConnectionInfo {
                    name,
                    rules: None,
                    agent_login: false,
                    takes_requests: false,
                    via: None,
                    problem: (error != querent_core::StoreError::Locked).then(|| error.to_string()),
                }),
            })
            .collect();
        // How long it takes would tell how many there are that an agent may not see.
        policy::hide_time(role, started).await;
        Ok(ConnectionsResult {
            locked,
            connections,
        })
    }

    async fn open(&self, role: Role, connection: String) -> Result<OpenResult, RpcError> {
        let profile = self.engine.profile(role, &connection, Need::Rows).await?;
        let engine = &self.engine;
        let (database, place) = match role {
            Role::User => (engine.try_login(&profile, Purpose::User).await?, None),
            Role::Agent => {
                let (database, place) = engine.sign_in_with_place(&connection, &profile).await?;
                (database, Some(place))
            }
        };
        engine.catalogs.mark_reachable(&connection, role.purpose());
        if role == Role::User && profile.agent_login.is_none() {
            engine.catalogs.mark_reachable(&connection, Purpose::Agent);
        }
        let session = engine.next_id();
        let version = engine.catalogs.version(&profile);
        let known = (rules(&profile), version);
        let started = Session::start(engine, session, connection, known, database, place);
        lock(&self.sessions).insert(session, Arc::new(started));
        Ok(OpenResult { session, version })
    }

    /// Only for the user, who sees the real error.
    async fn test_agent_login(&self, connection: String) -> Result<TestAgentLoginResult, RpcError> {
        let engine = &self.engine;
        let profile = engine.profile(Role::User, &connection, Need::Rows).await?;
        // Without access for agents nobody uses their login, so its password goes nowhere either.
        if profile.agent_login.is_none() || profile.agents == AgentAccess::None {
            return Ok(TestAgentLoginResult { exists: false });
        }
        let mut database = engine.try_login(&profile, Purpose::Agent).await?;
        engine.catalogs.mark_reachable(&connection, Purpose::Agent);
        // A driver refuses a login that is too powerful only when it is about to run something.
        if !matches!(profile.kind, DatabaseKind::Redis | DatabaseKind::Oracle) {
            let limits = Limits {
                rows: 1,
                time: policy::time_limit(Role::Agent),
                may_write: false,
                ..Limits::default()
            };
            let (output, rows) = mpsc::channel(1);
            drop(rows);
            database.run("select 1", limits, output).await?;
        }
        database.close().await;
        Ok(TestAgentLoginResult { exists: true })
    }

    async fn check_changes(&self, connection: String) -> Result<CheckChangesResult, RpcError> {
        let engine = &self.engine;
        let profile = engine.profile(Role::User, &connection, Need::Rows).await?;
        // Nobody else hides something without a word.
        if !profile.takes_requests() || profile.kind != DatabaseKind::Mysql {
            return Ok(CheckChangesResult { missing: None });
        }
        let mut database = engine.try_login(&profile, Purpose::User).await?;
        let missing = timeout(CHECK_TIME, database.missing_right()).await;
        let missing = match missing {
            Ok(missing) => missing?,
            Err(_) => None,
        };
        database.close().await;
        Ok(CheckChangesResult {
            missing: missing.map(|missing| MissingRight {
                right: missing.name,
                grant: missing.grant,
            }),
        })
    }

    async fn ssh_login(&self, connection: String) -> Result<SshLoginResult, RpcError> {
        let engine = &self.engine;
        let profile = engine.profile(Role::User, &connection, Need::Rows).await?;
        let Some(ssh) = profile.ssh else {
            return Err(RpcError::new(
                code::REFUSED,
                format!(
                    "`{connection}` doesn't go through an SSH server, so there is nowhere to sign \
                     in. `querent connection edit {connection}` can add one"
                ),
            ));
        };
        let server = ssh.host.clone();
        let Some(login) = engine.tunnels.begin_login(&ssh).await? else {
            let command = None;
            return Ok(SshLoginResult { server, command });
        };
        let id = engine.next_id();
        let environment = |folder: &Path| {
            let variables = tunnel::askpass(folder).into_iter();
            variables
                .map(|(name, value)| (name.to_owned(), value))
                .collect()
        };
        let command = SshCommand {
            login: id,
            program: login.program.clone(),
            arguments: login.arguments.clone(),
            environment: login.folder().map(environment).unwrap_or_default(),
            folder: login.folder().map(Path::to_owned).unwrap_or_default(),
        };
        lock(&self.logins).insert(id, login);
        Ok(SshLoginResult {
            server,
            command: Some(command),
        })
    }

    fn message(&self, id: Option<RequestId>, reply: Reply) -> Outgoing {
        let believed = self.hello.get().map(|hello| hello.claimed) == Some(ClientKind::Agent);
        let answer = reply.answer.map_err(|error| match self.sign() {
            // Somebody who says so knows it already.
            Some(sign) if !believed => policy::explain(error, sign),
            _ => error,
        });
        let frame = encode(&Response::new(id.clone(), answer)).unwrap_or_else(|_| {
            let error = internal("the answer is over the limit of 64 MB. Ask for less at once");
            // A short text always fits.
            encode(&Response::<()>::new(id.clone(), Err(error))).unwrap_or_default()
        });
        Outgoing {
            frame,
            answers: id,
            _room: reply.room,
        }
    }

    /// Refuses a message, from a place that must not wait. Refusals don't count as requests,
    /// so a client that lets them pile up has to go.
    fn refuse(&self, id: Option<RequestId>, error: RpcError) -> Result<(), NotReading> {
        let message = Outgoing {
            // The request that really has this id may still be running.
            answers: None,
            ..self.message(id, Err(error).into())
        };
        match self.output.try_send(message) {
            Err(TrySendError::Full(_)) => Err(NotReading),
            // Closed means that the connection has just ended, which the reader notices too.
            Ok(()) | Err(TrySendError::Closed(_)) => Ok(()),
        }
    }
}

/// Whether the session is the one that the client means.
fn check_order(session: &Session, params: &RunParams) -> Result<(), RpcError> {
    check_session(session, (params.connection.as_ref(), params.version))
}

fn check_session(
    session: &Session,
    (connection, version): (Option<&String>, Option<ProfileVersion>),
) -> Result<(), RpcError> {
    if let Some(wanted) = connection
        && *wanted != session.connection
    {
        return Err(RpcError::new(
            code::OUTDATED,
            format!(
                "this session belongs to `{}` and not to `{wanted}`, so nothing was run",
                session.connection
            ),
        ));
    }
    match version {
        Some(version) if version != session.version => Err(outdated(&session.connection)),
        _ => Ok(()),
    }
}

/// How the database puts the values in order that `order` is about. For some types only the catalog
/// knows that.
async fn order_of_values(
    host: &Host,
    session: &Session,
    result: &StoredResult,
    order: Option<RowOrder>,
) -> OwnOrder {
    let kind = session.rules.kind;
    let known = arrange::order_of_values(result, order, None, kind);
    if known != OwnOrder::Unknown {
        return known;
    }
    // The database can sort as well, so this is nothing to wait for.
    let catalog = host.catalog_for(&session.connection, session.version);
    match timeout(CATALOG, catalog).await {
        Ok(Some(catalog)) => arrange::order_of_values(result, order, Some(&catalog), kind),
        _ => OwnOrder::Unknown,
    }
}

fn outdated(connection: &str) -> RpcError {
    RpcError::new(
        code::OUTDATED,
        format!(
            "`{connection}` has been changed since this session was opened, so nothing was run"
        ),
    )
}

fn means_something_else() -> RpcError {
    RpcError::new(
        code::OUTDATED,
        "the table has changed since you saw these statements, so nothing was run. Save again to \
         see what the changes mean now",
    )
}

/// Which table a result is from and what can be changed, with the catalog that says so.
async fn changeable(
    host: &Host,
    session: &Session,
    result: &Arc<StoredResult>,
) -> Result<(Option<Arc<Index>>, Origin), RpcError> {
    let (index, mut origin) = origin_of(host, session, result).await?;
    let name = &session.connection;
    let problem = if index.is_none() {
        None
    } else if session.rules.access == Access::ReadOnly {
        Some(format!(
            "`{name}` is set to read-only. `:Querent edit {name}` changes that"
        ))
    } else {
        result.may_hide.then(|| MAY_HIDE.to_owned())
    };
    if problem.is_some() {
        origin.table = None;
        origin.adds_to = None;
        origin.key.clear();
        origin.problem = problem;
    }
    Ok((index, origin))
}

/// Which table a result is from, whoever may change it. Without a catalog there are no tables.
async fn origin_of(
    host: &Host,
    session: &Session,
    result: &Arc<StoredResult>,
) -> Result<(Option<Arc<Index>>, Origin), RpcError> {
    let nothing = |problem: &str| Origin {
        problem: Some(problem.to_owned()),
        columns: vec![OriginColumn::default(); result.columns.len()],
        ..Origin::default()
    };
    let name = &session.connection;
    let kind = session.rules.kind;
    match kind {
        DatabaseKind::Redis => {
            let problem = "Redis has no tables. A command such as `set` or `hset` changes a value";
            return Ok((None, nothing(problem)));
        }
        DatabaseKind::Demo => {
            return Ok((
                None,
                nothing("the demo database only pretends to change something"),
            ));
        }
        _ => {}
    }
    let catalog = host.catalog(name, false).await?;
    let result = Arc::clone(result);
    let found = tokio::task::spawn_blocking(move || {
        let mut index = Index::new(catalog, kind)?;
        if let Some(schema) = &result.schema {
            index = index.looking_in(schema);
        }
        let unique = |columns: &[usize]| result.is_unique(columns);
        let knows_schema = result.schema.is_some();
        let origin = origin(
            &result.columns,
            &result.statement,
            &index,
            knows_schema,
            unique,
        );
        Some((Arc::new(index), origin))
    });
    let found = found.await.map_err(|_| crashed())?;
    let (index, origin) = found.ok_or_else(crashed)?;
    Ok((Some(index), origin))
}

/// The statements that read the rows that belong to a value by a foreign key.
async fn related(
    host: &Host,
    session: &Session,
    result: &Arc<StoredResult>,
    params: FollowParams,
) -> Result<FollowResult, RpcError> {
    let nothing = |problem: String| FollowResult {
        source: None,
        related: Vec::new(),
        problem: Some(problem),
    };
    match session.rules.kind {
        DatabaseKind::Redis => {
            let problem = "Redis has no foreign keys. Enter on the name of a key shows its value";
            return Ok(nothing(problem.to_owned()));
        }
        DatabaseKind::Demo => {
            return Ok(nothing("the demo database has no foreign keys".to_owned()));
        }
        _ => {}
    }
    let (Some(index), origin) = origin_of(host, session, result).await? else {
        return Ok(nothing("nobody knows where this value is from".to_owned()));
    };
    let column = origin.columns.get(params.column);
    let source = column.and_then(|column| column.source.clone());
    let result = Arc::clone(result);
    let found = tokio::task::spawn_blocking(move || {
        let stored = params.row.and_then(|row| result.rows(row, 1).first());
        let changed: Vec<(usize, Cell)> = params
            .values
            .into_iter()
            .map(|new| (new.column, new.value.map_or(Cell::Null, Cell::Text)))
            .collect();
        follow(&index, &origin, &result.statement, params.column, |at| {
            let new = changed.iter().find(|(column, _)| *column == at);
            new.map(|(_, cell)| cell)
                .or_else(|| stored.and_then(|row| row.get(at)))
        })
    });
    Ok(match found.await.map_err(|_| crashed())? {
        Err(problem) => nothing(problem),
        Ok(found) => FollowResult {
            source,
            related: found
                .into_iter()
                .map(|it| RelatedRows {
                    table: TableName {
                        schema: it.schema,
                        name: it.relation,
                    },
                    columns: it.columns,
                    points_here: it.points_here,
                    condition: it.condition,
                    text: it.sql,
                    needs_escapes: it.needs_escapes,
                })
                .collect(),
            problem: None,
        },
    })
}

/// The values of a row that its result shows only rounded, in full.
async fn exact(
    host: &Host,
    session: &Session,
    result: &Arc<StoredResult>,
    row: usize,
) -> Result<Vec<ExactValue>, RpcError> {
    let (Some(index), origin) = changeable(host, session, result).await? else {
        return Ok(Vec::new());
    };
    let Some(row) = result.rows(row, 1).first() else {
        return Ok(Vec::new());
    };
    let Some(found) = rounded(&index, &origin, row) else {
        return Ok(Vec::new());
    };
    let read = match found.sql {
        Some(sql) => session.ask(sql).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let values = found.columns.into_iter().enumerate().map(|(at, column)| {
        let is_same = read.get(2 * at) == row.get(column);
        let value = read.get(2 * at + 1).filter(|_| is_same);
        ExactValue {
            column,
            value: value.and_then(Cell::as_str).map(str::to_owned),
        }
    });
    Ok(values.collect())
}

/// Whether the database looks after foreign keys. SQLite does only when the connection or the user
/// has told it to.
async fn checks_keys(session: &Session, profile: &Profile) -> bool {
    if session.rules.kind != DatabaseKind::Sqlite {
        return true;
    }
    match session.ask("pragma foreign_keys".to_owned()).await {
        Some(row) => row.first().and_then(Cell::as_str) == Some("1"),
        // The next session will do as the connection says.
        None => profile
            .options
            .get("foreign-keys")
            .is_some_and(|value| value == "true"),
    }
}

async fn plan(
    host: &Host,
    session: &Session,
    result: &Arc<StoredResult>,
    changes: Vec<RowChange>,
    checks_keys: bool,
) -> Result<Result<Plan, Vec<ChangeProblem>>, RpcError> {
    if changes.len() > MOST_CHANGES {
        return Err(RpcError::new(
            code::INVALID_PARAMS,
            format!(
                "{} rows are too many to save at once. The most is {MOST_CHANGES}. A statement \
                 can change more",
                changes.len()
            ),
        ));
    }
    let (index, origin) = changeable(host, session, result).await?;
    let Some(index) = index else {
        return Err(RpcError::new(
            code::REFUSED,
            origin.problem.unwrap_or_default(),
        ));
    };
    let result = Arc::clone(result);
    let planned = tokio::task::spawn_blocking(move || {
        querent_sql::plan(&index, &origin, &changes, checks_keys, |at| {
            result.rows(at, 1).first()
        })
    });
    planned.await.map_err(|_| crashed())
}

/// The names in a catalog, or in one of its schemas.
fn outline(catalog: &Catalog, wanted: Option<&str>) -> Catalog {
    let schemas = catalog
        .schemas
        .iter()
        .filter(|schema| wanted.is_none_or(|wanted| wanted == schema.name))
        .map(|schema| {
            let mut short = Schema {
                name: schema.name.clone(),
                system: schema.system,
                comment: schema.comment.clone(),
                ..Schema::default()
            };
            if wanted.is_none() && schema.system {
                return short;
            }
            let relation = |relation: &Relation| Relation {
                name: relation.name.clone(),
                kind: relation.kind,
                row_estimate: relation.row_estimate,
                partition_of: relation.partition_of.clone(),
                ..Relation::default()
            };
            short.relations = schema.relations.iter().map(relation).collect();
            short.routines = schema.routines.clone();
            short.sequences = schema.sequences.clone();
            short.types = schema.types.clone();
            short
        })
        .collect();
    Catalog {
        exact_names: catalog.exact_names,
        server: catalog.server.clone(),
        default_schemas: catalog.default_schemas.clone(),
        missing: catalog.missing.clone(),
        schemas,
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
    Box::pin(std::future::ready(raw(result).into()))
}

fn work<R: Serialize>(work: impl Future<Output = Result<R, RpcError>> + Send + 'static) -> Work {
    Box::pin(async move { work.await.and_then(|result| raw(&result)).into() })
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
        format!(
            "the engine doesn't have result {result} any more. It keeps the last 20 of a session, \
             as long as it runs. Run the statement again"
        ),
    )
}

#[cfg(test)]
mod tests {
    use querent_core::{Secret, StoreError};
    use querent_protocol::{Client as Other, ClientError};

    use super::*;

    struct Nothing;

    impl querent_core::ProfileStore for Nothing {
        fn names(&self) -> Result<Vec<String>, StoreError> {
            Ok(Vec::new())
        }

        fn load(&self, name: &str) -> Result<querent_core::Profile, StoreError> {
            Err(StoreError::NotFound(name.to_owned()))
        }

        fn is_locked(&self) -> bool {
            false
        }

        fn unlock(&self, _: &Secret) -> Result<(), StoreError> {
            Ok(())
        }
    }

    /// A client of an engine that looks at processes in this way.
    fn client_of(look: Look) -> UnixStream {
        let engine = Engine::new(Arc::new(Nothing), Vec::new(), look);
        let (ours, theirs) = UnixStream::pair().unwrap();
        tokio::spawn(serve(Arc::new(engine), theirs, Some(1)));
        ours
    }

    #[test]
    fn work_that_blocks_all_threads_makes_nobody_an_agent() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::task::spawn_blocking(|| std::thread::sleep(PATIENCE + PATIENCE / 2));
            assert_eq!(recognize(|_| None, None).await, Some(None));
        });
        runtime.shutdown_background();
    }

    #[tokio::test]
    async fn an_engine_without_time_to_look_looks_again_at_the_next_request() {
        static LOOKS: AtomicBool = AtomicBool::new(false);
        let stream = client_of(|_| {
            if !LOOKS.swap(true, Ordering::SeqCst) {
                std::thread::sleep(PATIENCE * 2);
            }
            None
        });
        let client = Other::initialize(stream, ClientKind::Cli).await.unwrap();
        let status = client.request::<Status>(Empty {}).unwrap().await.unwrap();
        assert_eq!(status.agent, None);
    }

    #[tokio::test]
    async fn nobody_gets_in_before_the_engine_knows_who_it_is() {
        let stream = client_of(|_| panic!("on purpose"));
        let error = Other::initialize(stream, ClientKind::Cli).await.err();
        let Some(ClientError::Rpc(error)) = error else {
            panic!("{error:?}");
        };
        assert!(error.message.contains("Try again"), "{error}");
        let stream = client_of(|_| panic!("on purpose"));
        let stop = Other::raw(stream).request::<Shutdown>(Empty {}).unwrap();
        assert!(stop.await.is_err());
    }

    #[test]
    fn requests_are_limited_by_number_and_by_size() {
        let cancel = CancellationToken::new();
        let id = |number: usize| serde_json::from_value::<RequestId>(json!(number)).unwrap();
        for (size, fits) in [(1, MAX_REQUESTS), (MAX_MESSAGE, 2), (MAX_MESSAGE / 2, 4)] {
            let mut running = Running::default();
            for number in 0..fits {
                running.add(&id(number), &cancel, size).unwrap();
            }
            assert!(running.add(&id(fits), &cancel, size).is_err());
            running.remove(&id(0));
            running.remove(&id(0));
            assert!(running.add(&id(1), &cancel, size).is_err(), "still in use");
            running.add(&id(fits), &cancel, size).unwrap();
        }
    }
}
