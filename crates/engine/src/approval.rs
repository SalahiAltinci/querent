//! Changes that agents ask for. A request waits here until the user has seen it, agrees, and the
//! system has proven that a person is there. Then its statements run once, with the user's login.
//! See "Approving changes" in `docs/design.md`.
//!
//! A request belongs to the map of open ones or to the one task that decides about it, never to
//! both, so it can't be decided twice.

mod execute;
mod question;

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use querent_core::{
    AgentAccess, DatabaseKind, Error, ErrorKind, Limits, Profile, Purpose, StatementClass,
};
use querent_protocol::{
    RpcError, code,
    methods::{
        ApproveChangeParams, ChangeOutcome, ChangeRequest, ChangeRequestsResult, ChangeResult,
        ChangeStatement, RequestChangeParams, TryApprovalResult,
    },
};
use querent_sql::{Dialect, changes_every_row, classify, split};
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, oneshot, watch},
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::{
    Engine,
    host::rules,
    internal,
    policy::{self, Need, Role},
    presence::{Presence, Proof},
    results::Collector,
    session::{self, Counted, Ended},
};

use ErrorKind::Cancelled;
use execute::result;

/// How long a request waits for the user.
const WAIT: Duration = Duration::from_secs(10 * 60);
/// How often it is made sure that the connection is still the same.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// After a window of the system without a proof there is none for this long. Whoever controls the
/// user's editor could otherwise open one after the other until somebody gives in.
const PAUSE: Duration = Duration::from_secs(30);
/// How long the plans may take that tell how many rows a statement will change.
const PLANS: Duration = Duration::from_secs(3);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Of all agents together. A person has to read them.
const MAX_OPEN: usize = 5;
const MAX_STATEMENTS: usize = 50;
/// In characters, of all statements of a request.
const MAX_TEXT: usize = 20_000;
const MAX_REASON: usize = 500;

pub struct Approvals {
    presence: Presence,
    open: Mutex<BTreeMap<u64, Entry>>,
    places: Arc<Semaphore>,
    /// Whoever holds this may open the window of the system. It knows when the last one was
    /// without a proof.
    window: Arc<AsyncMutex<Option<Instant>>>,
    /// Counts the changes of the list.
    changes: watch::Sender<u64>,
    watchers: Arc<AtomicUsize>,
}

struct Entry {
    shown: ChangeRequest,
    since: Instant,
    /// To the agent.
    answer: oneshot::Sender<ChangeResult>,
    stop: Arc<Stop>,
    _place: OwnedSemaphorePermit,
}

/// Ends a request that somebody has decided about already, or its statement.
#[derive(Default)]
struct Stop {
    token: CancellationToken,
    /// Whose wish that was, as a sentence.
    why: OnceLock<&'static str>,
}

impl Stop {
    fn stop(&self, why: &'static str) {
        // Only the first reason counts.
        let _ = self.why.set(why);
        self.token.cancel();
    }
}

/// Somebody who shows the requests to the user, for as long as this lives.
pub struct Watching(Arc<AtomicUsize>);

impl Drop for Watching {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Approvals {
    pub fn new(presence: Presence) -> Self {
        Self {
            presence,
            open: Mutex::default(),
            places: Arc::new(Semaphore::new(MAX_OPEN)),
            window: Arc::default(),
            changes: watch::Sender::new(0),
            watchers: Arc::default(),
        }
    }

    fn open(&self) -> MutexGuard<'_, BTreeMap<u64, Entry>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The caller tells the user whenever the receiver has something new.
    pub fn watch(&self) -> (Watching, watch::Receiver<u64>) {
        self.watchers.fetch_add(1, Ordering::SeqCst);
        (
            Watching(Arc::clone(&self.watchers)),
            self.changes.subscribe(),
        )
    }

    fn announce(&self) {
        self.changes.send_modify(|count| *count += 1);
    }

    /// Whoever gets the entry decides about it. For everybody else it is gone.
    fn take(&self, request: u64) -> Option<Entry> {
        let taken = self.open().remove(&request);
        if taken.is_some() {
            self.announce();
        }
        taken
    }

    pub fn list(&self) -> ChangeRequestsResult {
        let open = self.open();
        // The task of an agent can only be gone without a word after a crash.
        let waiting = open.values().filter(|entry| !entry.answer.is_closed());
        let requests = waiting.map(|entry| {
            let waited = entry.since.elapsed();
            ChangeRequest {
                waited_seconds: waited.as_secs(),
                left_seconds: WAIT.saturating_sub(waited).as_secs(),
                ..entry.shown.clone()
            }
        });
        ChangeRequestsResult {
            requests: requests.collect(),
            problem: self.presence.problem(),
        }
    }

    pub fn refuse(&self, request: u64) -> Result<(), RpcError> {
        let entry = self.take(request).ok_or_else(gone)?;
        info!(request, "change refused");
        // The agent may be gone.
        let _ = entry.answer.send(refused());
        Ok(())
    }

    /// The right to open the window of the system, if nobody else has it.
    fn window(&self) -> Result<OwnedMutexGuard<Option<Instant>>, RpcError> {
        let window = Arc::clone(&self.window).try_lock_owned().map_err(|_| {
            refusal(
                "this computer is already asking for a proof for something else. Answer that first",
            )
        })?;
        let left = window.map_or(Duration::ZERO, |last| PAUSE.saturating_sub(last.elapsed()));
        if left.is_zero() {
            return Ok(window);
        }
        Err(refusal(format!(
            "the last question for Touch ID or the password had no good end, so the next one can \
             come in {} seconds. Nothing was run, and the request still waits",
            left.as_secs() + 1
        )))
    }

    /// Opens the window once, with nothing behind it.
    pub async fn try_out(&self, stop: &CancellationToken) -> Result<TryApprovalResult, RpcError> {
        let mut window = self.window()?;
        let proof = self.presence.ask(question::HARMLESS, stop).await;
        *window = (proof != Proof::Given).then(Instant::now);
        Ok(TryApprovalResult {
            proven: proof == Proof::Given,
            message: match proof {
                Proof::Given => "The system says that you are there. Nothing was run.".to_owned(),
                Proof::Cancelled => "The window was cancelled. Nothing was run.".to_owned(),
                Proof::Missing(why) => format!("There is no proof: {why}. Nothing was run."),
            },
        })
    }
}

fn refusal(message: impl Into<String>) -> RpcError {
    RpcError::new(code::REFUSED, message)
}

fn gone() -> RpcError {
    RpcError::new(
        code::NOT_FOUND,
        "this request isn't open any more. Somebody has decided about it, its time was over, or \
         the agent has taken it back",
    )
}

fn refused() -> ChangeResult {
    result(
        ChangeOutcome::Refused,
        "The user has refused. Nothing was run.",
    )
}

fn has_changed(connection: &str) -> ChangeResult {
    result(
        ChangeOutcome::Ended,
        format!(
            "The connection `{connection}` has been changed or removed since the request was \
             made, or its file can't be read any more. Nothing was run."
        ),
    )
}

/// The statements of a text, or why they can't be asked for.
fn statements(sql: &str, kind: DatabaseKind) -> Result<Vec<ChangeStatement>, RpcError> {
    let length = sql.chars().count();
    if length > MAX_TEXT {
        return Err(refusal(format!(
            "this text has {length} characters, and a person has to read it before it runs. A \
             request can have up to {MAX_TEXT}"
        )));
    }
    if sql.contains('\0') {
        return Err(refusal(
            "there is a character with the number 0 in the text",
        ));
    }
    let pieces = split(sql, Dialect::of(kind));
    let texts = pieces.iter().filter(|piece| !piece.is_empty());
    let statements: Vec<ChangeStatement> = texts
        .map(|piece| {
            let text = &sql[piece.body.clone()];
            ChangeStatement {
                text: text.to_owned(),
                class: classify(text, kind),
                every_row: changes_every_row(text, kind),
                estimate: None,
            }
        })
        .collect();
    if statements.is_empty() {
        return Err(refusal("there is no statement in the text"));
    }
    if statements.len() > MAX_STATEMENTS {
        return Err(refusal(format!(
            "these are {} statements, and a request can have up to {MAX_STATEMENTS}",
            statements.len()
        )));
    }
    for (number, statement) in statements.iter().enumerate() {
        let number = number + 1;
        match statement.class {
            StatementClass::Transaction => {
                return Err(refusal(format!(
                    "statement {number} is about the transaction. Leave it out: Querent begins \
                     one for all statements of a request, and ends it"
                )));
            }
            // They would only stand in front of what matters.
            StatementClass::Read => {
                return Err(refusal(format!(
                    "statement {number} only reads. A request is for changes, and never returns \
                     rows. Run it by itself, without a request"
                )));
            }
            StatementClass::Write | StatementClass::Schema | StatementClass::Unknown => {}
        }
    }
    Ok(statements)
}

/// What an agent may know of the outcome. The text of an error can quote a row.
fn for_agent(result: &ChangeResult, agents: AgentAccess) -> ChangeResult {
    let mut result = result.clone();
    result.notices.clear();
    if result.outcome == ChangeOutcome::Ended {
        // Of the way to the database, with the names of hosts and users.
        result.error = None;
    }
    if let Some(error) = &mut result.error
        && agents != AgentAccess::Rows
    {
        *error = Error {
            code: error.code.take(),
            position: error.position,
            ..Error::new(
                error.kind,
                "the text of the error isn't shown, because it can quote rows, which agents don't \
                 see on this connection. The user has seen it",
            )
        };
    }
    result
}

impl Engine {
    /// Waits until the request of an agent is decided. `cancel` takes it back, or stops it when it
    /// runs already.
    pub async fn request_change(
        self: &Arc<Self>,
        agent: String,
        folder: Option<String>,
        params: RequestChangeParams,
        cancel: &CancellationToken,
    ) -> Result<ChangeResult, RpcError> {
        let taken_back = || RpcError::new(code::CANCELLED, "taken back. Nothing was run");
        let prepared = self.prepare(agent, folder, params);
        let prepared = cancel.run_until_cancelled(prepared).await;
        let (shown, place) = prepared.ok_or_else(taken_back)??;
        let approvals = &self.approvals;
        let (request, connection, version) =
            (shown.request, shown.connection.clone(), shown.version);
        let (sender, mut answer) = oneshot::channel();
        let stop = Arc::<Stop>::default();
        let since = Instant::now();
        info!(
            request,
            connection,
            statements = shown.statements.len(),
            "change asked for"
        );
        approvals.open().insert(
            request,
            Entry {
                shown,
                since,
                answer: sender,
                stop: Arc::clone(&stop),
                _place: place,
            },
        );
        approvals.announce();
        let mut look_again = interval(LOOK_AGAIN);
        look_again.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // False once somebody decides about it.
        let mut is_waiting = true;
        let mut is_wanted = true;
        loop {
            tokio::select! {
                biased;
                result = &mut answer => {
                    return result.map_err(|_| internal(
                        "a part of the engine crashed while it ran this change. Nobody knows what \
                         is saved. The log says where",
                    ));
                }
                () = cancel.cancelled(), if is_wanted => {
                    if approvals.take(request).is_some() {
                        info!(request, "change taken back");
                        return Err(taken_back());
                    }
                    is_wanted = false;
                    stop.stop("The agent has taken the request back.");
                }
                () = sleep_until(since + WAIT), if is_waiting => {
                    if approvals.take(request).is_some() {
                        info!(request, "change expired");
                        return Ok(result(
                            ChangeOutcome::Expired,
                            format!(
                                "The user hasn't decided within {} minutes. Nothing was run.",
                                WAIT.as_secs() / 60
                            ),
                        ));
                    }
                    is_waiting = false;
                }
                _ = look_again.tick(), if is_waiting => {
                    if self.unchanged(&connection, version).await.is_none()
                        && approvals.take(request).is_some()
                    {
                        info!(request, "change ended with its connection");
                        return Ok(has_changed(&connection));
                    }
                }
            }
        }
    }

    /// Everything that has to be true before the user is asked, and what they will see.
    async fn prepare(
        self: &Arc<Self>,
        agent: String,
        folder: Option<String>,
        params: RequestChangeParams,
    ) -> Result<(ChangeRequest, OwnedSemaphorePermit), RpcError> {
        let RequestChangeParams {
            connection,
            sql,
            reason,
        } = params;
        let profile = self.profile(Role::Agent, &connection, Need::Name).await?;
        policy::check_request(&connection, &profile)?;
        let approvals = &self.approvals;
        if let Some(problem) = approvals.presence.problem() {
            return Err(refusal(format!(
                "a change needs the proof that a person is there, and this engine can't get it: \
                 {problem}"
            )));
        }
        let reason = reason.trim().to_owned();
        if reason.is_empty() || reason.chars().count() > MAX_REASON {
            return Err(refusal(format!(
                "the user needs a reason for the change, with up to {MAX_REASON} characters"
            )));
        }
        let kind = profile.kind;
        let statements = tokio::task::spawn_blocking(move || statements(&sql, kind))
            .await
            .map_err(|_| internal("reading the statements failed"))??;
        if approvals.watchers.load(Ordering::SeqCst) == 0 {
            return Err(refusal(
                "nobody is looking at requests right now, so nothing was asked. Tell the user what \
                 you want to change, and ask them to run `querent approve` in a terminal of their \
                 own. Then ask again",
            ));
        }
        let place = Arc::clone(&approvals.places).try_acquire_owned();
        let place = place.map_err(|_| {
            refusal(format!(
                "{MAX_OPEN} requests are waiting for the user already, which is the limit for all \
                 agents together. Try again when they have decided about one"
            ))
        })?;
        // On its own, because a statement must not be left halfway when the agent goes away.
        let estimate = Arc::clone(self).estimate(connection.clone(), profile.clone(), statements);
        let statements = tokio::spawn(estimate)
            .await
            .map_err(|_| internal("asking for the plans of the statements failed"))?;
        let shown = ChangeRequest {
            request: self.next_id(),
            version: self.catalogs.version(&profile),
            rules: rules(&profile),
            login: question::login(&profile),
            agent,
            folder,
            reason,
            undo: execute::undo(&statements, kind),
            question: question::question(&connection, &profile, &statements),
            statements,
            connection,
            waited_seconds: 0,
            left_seconds: WAIT.as_secs(),
        };
        Ok((shown, place))
    }

    /// Asks the database how many rows it expects, over a session of an agent and by the rules
    /// for agents: nobody has agreed yet that anything runs with the user's login, and planning a
    /// statement can run functions. So there is often no answer: only PostgreSQL has these
    /// numbers, and it plans a change only for a login that may do it.
    async fn estimate(
        self: Arc<Self>,
        connection: String,
        profile: Profile,
        mut statements: Vec<ChangeStatement>,
    ) -> Vec<ChangeStatement> {
        if profile.kind != DatabaseKind::Postgres
            || profile.agents != AgentAccess::Rows
            || profile.production
        {
            return statements;
        }
        let end = Instant::now() + PLANS;
        let signed_in = timeout(PLANS, self.sign_in_with_place(&connection, &profile)).await;
        // Without the numbers the user sees everything else.
        let Ok(Ok((mut database, _place))) = signed_in else {
            return statements;
        };
        let changes = |one: &&mut ChangeStatement| one.class == StatementClass::Write;
        for statement in statements.iter_mut().filter(changes) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || database.is_lost() {
                break;
            }
            let sql = format!("explain (format json) {}", statement.text);
            let limits = Limits {
                rows: 1,
                cell: 1_000_000,
                time: Some(left),
                may_write: false,
            };
            let mut collector = Collector::default();
            let never = CancellationToken::new();
            let ended = session::run(&mut *database, &sql, limits, &never, &mut collector).await;
            if matches!(ended, Ended::Normally(Ok(_))) {
                let plan = collector.rows.first().and_then(|row| row.first());
                let plan = plan.and_then(|cell| cell.as_str());
                statement.estimate = plan.and_then(question::rows_of_plan);
            }
        }
        let _ = timeout(CLOSE_TIMEOUT, database.close()).await;
        statements
    }

    /// The profile, if it is still the one that the request was made for.
    async fn unchanged(
        &self,
        connection: &str,
        version: crate::catalogs::Version,
    ) -> Option<Profile> {
        let profile = self.profile(Role::Agent, connection, Need::Name).await;
        profile
            .ok()
            .filter(|profile| self.catalogs.version(profile) == version)
    }

    /// The user agrees to what they have seen. Returns when it has run, or won't. `cancel` stops it.
    pub async fn approve_change(
        self: &Arc<Self>,
        params: ApproveChangeParams,
        cancel: &CancellationToken,
    ) -> Result<ChangeResult, RpcError> {
        let approvals = &self.approvals;
        {
            let open = approvals.open();
            let entry = open.get(&params.request).ok_or_else(gone)?;
            let shown = &entry.shown;
            let texts = shown.statements.iter().map(|one| &one.text);
            if shown.connection != params.connection
                || shown.version != params.version
                || !texts.eq(&params.statements)
            {
                return Err(RpcError::new(
                    code::OUTDATED,
                    "what was shown isn't what the engine would run, so nothing was run. Look at \
                     the request again",
                ));
            }
        }
        // Without it, the request goes on waiting.
        let window = approvals.window()?;
        // Nothing changes an entry, so this is the one from above, or none.
        let entry = approvals.take(params.request).ok_or_else(gone)?;
        let stop = Arc::clone(&entry.stop);
        // On its own, so that the end of a client never leaves it halfway, and among the workers,
        // so that an engine that ends waits for the rollback.
        let mut work = self.workers.spawn(Arc::clone(self).decide(entry, window));
        let mut is_wanted = true;
        let done = loop {
            tokio::select! {
                done = &mut work => break done,
                () = cancel.cancelled(), if is_wanted => {
                    is_wanted = false;
                    stop.stop("The user has stopped it.");
                }
            }
        };
        done.map_err(|_| {
            internal(
                "a part of the engine crashed while it ran this change. Nobody knows what is \
                 saved. The log says where",
            )
        })
    }

    /// Gets the proof, runs the statements, and tells the agent. The user learns more than that.
    async fn decide(
        self: Arc<Self>,
        entry: Entry,
        window: OwnedMutexGuard<Option<Instant>>,
    ) -> ChangeResult {
        let Entry {
            shown,
            answer,
            stop,
            _place,
            ..
        } = entry;
        let mut result = self.prove_and_run(&shown, window, &stop.token).await;
        let is_stopped = result.error.as_ref().map(|error| error.kind) == Some(Cancelled);
        if let Some(why) = stop.why.get().filter(|_| is_stopped) {
            result.message = format!("{why} {}", result.message);
        }
        info!(request = shown.request, outcome = ?result.outcome, "change decided");
        // The agent may be gone.
        let _ = answer.send(for_agent(&result, shown.rules.agents));
        result
    }

    async fn prove_and_run(
        self: &Arc<Self>,
        shown: &ChangeRequest,
        mut window: OwnedMutexGuard<Option<Instant>>,
        stop: &CancellationToken,
    ) -> ChangeResult {
        let connection = &shown.connection;
        let stopped = || ChangeResult {
            error: Some(Error::new(Cancelled, "stopped before it began")),
            ..result(ChangeOutcome::Ended, "Nothing was run.")
        };
        let Some(profile) = self.unchanged(connection, shown.version).await else {
            return has_changed(connection);
        };
        // Before the question, so that nobody types a password for a server that is down. The user
        // has pressed a key for this connection, and nothing of the agent goes there yet.
        let signed_in = self.try_login(&profile, Purpose::User);
        let mut database = match stop.run_until_cancelled(signed_in).await {
            None => return stopped(),
            Some(Err(error)) => {
                return ChangeResult {
                    error: Some(error),
                    ..result(
                        ChangeOutcome::Ended,
                        "There is no connection to the database with the user's login, so nothing \
                         was run.",
                    )
                };
            }
            Some(Ok(database)) => database,
        };
        let _counted = Counted::new(&self.sessions);
        let proof = self.approvals.presence.ask(&shown.question, stop).await;
        *window = (proof != Proof::Given).then(Instant::now);
        drop(window);
        let ended = match proof {
            _ if stop.is_cancelled() => Some(stopped()),
            Proof::Cancelled => Some(refused()),
            Proof::Missing(why) => Some(result(
                ChangeOutcome::Unproven,
                format!("There was no proof that a person is there: {why}. Nothing was run."),
            )),
            // It can have been edited while the window was open.
            Proof::Given => match self.unchanged(connection, shown.version).await {
                Some(_) => None,
                None => Some(has_changed(connection)),
            },
        };
        let result = match ended {
            Some(ended) => ended,
            None => {
                info!(request = shown.request, connection, "change runs");
                let kind = profile.kind;
                execute::execute(&mut *database, kind, &shown.statements, stop).await
            }
        };
        if !database.is_lost() && timeout(CLOSE_TIMEOUT, database.close()).await.is_err() {
            info!(
                request = shown.request,
                "session of a change did not close in time"
            );
        }
        let has_schema = |one: &ChangeStatement| {
            matches!(one.class, StatementClass::Schema | StatementClass::Unknown)
        };
        if result.outcome.may_have_changed() && shown.statements.iter().any(has_schema) {
            self.catalogs.mark_changed(connection);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use querent_core::{AgentChanges, ProfileStore, Secret, StoreError, demo};

    use super::*;

    struct Shop;

    impl ProfileStore for Shop {
        fn names(&self) -> Result<Vec<String>, StoreError> {
            Ok(vec!["shop".to_owned()])
        }

        fn load(&self, _: &str) -> Result<Profile, StoreError> {
            Ok(Profile {
                agent_changes: AgentChanges::Ask,
                ..demo::profile()
            })
        }

        fn is_locked(&self) -> bool {
            false
        }

        fn unlock(&self, _: &Secret) -> Result<(), StoreError> {
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_nobody_decides_about_ends_by_itself() {
        let folder = tempfile::tempdir().unwrap();
        let mut engine = Engine::new(Arc::new(Shop), vec![Arc::new(demo::DemoDriver)], |_| None);
        engine.approvals = Approvals::new(Presence::new(true, folder.path()));
        let engine = Arc::new(engine);
        let _watching = engine.approvals.watch();
        let params = RequestChangeParams {
            connection: "shop".to_owned(),
            sql: "delete from orders".to_owned(),
            reason: "x".to_owned(),
        };
        let never = CancellationToken::new();
        let started = Instant::now();
        let answer = engine.request_change("a".to_owned(), None, params, &never);
        let answer = answer.await.unwrap();
        assert_eq!(answer.outcome, ChangeOutcome::Expired);
        assert!(answer.message.contains("within 10 minutes"), "{answer:?}");
        let waited = started.elapsed();
        assert!(waited >= WAIT && waited < WAIT + LOOK_AGAIN);
        assert_eq!(engine.approvals.list().requests, []);
        // Its place is free again.
        assert_eq!(engine.approvals.places.available_permits(), MAX_OPEN);
    }
}
