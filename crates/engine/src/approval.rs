//! Changes that agents ask for. A request waits here until the user has seen it, agrees, and the
//! system has proven that a person is there. Then its statements run once, with the user's login.
//! See "Approving changes" in `docs/design.md`.

mod execute;
mod requests;
mod words;

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use querent_core::{AgentAccess, Error, ErrorKind, Profile, Purpose, StatementClass};
use querent_protocol::{
    RpcError, code,
    methods::{
        ApproveChangeParams, ChangeOutcome, ChangeRequest, ChangeRequestsResult, ChangeResult,
        ChangeState, RefuseChangeParams, RequestChangeParams, RequestedStatement,
        TryApprovalResult,
    },
};
use querent_sql::{Asked, harmless_question, question, read_request};
use serde_json::json;
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, oneshot, watch},
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::{
    Engine,
    caller::Asker,
    catalogs::Version,
    host::rules,
    internal,
    policy::{self, Need, Role},
    presence::{Presence, Proof},
    session::Counted,
};

use ErrorKind::Cancelled;
use execute::{Stops, result};
use requests::{By, Entry, REFUSALS, REST, Requests, Stop, WAIT};
use words::Words;

/// How often it is made sure that the connection is still the same.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// A proof that comes later than this after the key counts for nothing. The window stays open all
/// the same: if anything but the user closed it, they would go on typing their password into
/// whatever is behind it.
const PROOF_IN: Duration = Duration::from_secs(2 * 60);
/// After the second window in a row without a proof there is none for this long. Whoever controls
/// the user's editor could otherwise open one after the other until somebody gives in.
const PAUSE: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Of all agents together. A person has to read them.
const MAX_OPEN: usize = 5;
const MAX_STATEMENTS: usize = 50;
/// Of all statements of a request.
const MAX_CHARACTERS: usize = 20_000;
const MAX_LINES: usize = 400;
/// Of a reason, and of what the user says along with a refusal.
const MAX_WORDS: usize = 500;
const MAX_REASON_LINES: usize = 10;

pub struct Approvals {
    presence: Presence,
    requests: Mutex<Requests>,
    places: Arc<Semaphore>,
    /// Whoever holds this may open the window of the system.
    window: Arc<AsyncMutex<Window>>,
    /// Counts the changes of the list.
    changes: watch::Sender<u64>,
    watchers: Arc<AtomicUsize>,
    /// Somebody can type a password into it now.
    is_open: AtomicBool,
}

/// What became of the last windows.
#[derive(Default)]
struct Window {
    /// How many in a row had no proof.
    without_proof: u32,
    last: Option<Instant>,
}

impl Window {
    fn closed(&mut self, proof: &Proof) {
        self.last = Some(Instant::now());
        self.without_proof = match proof {
            Proof::Given => 0,
            _ => self.without_proof + 1,
        };
    }

    fn pause(&self) -> Duration {
        match self.last {
            Some(last) if self.without_proof >= 2 => PAUSE.saturating_sub(last.elapsed()),
            _ => Duration::ZERO,
        }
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
            requests: Mutex::default(),
            places: Arc::new(Semaphore::new(MAX_OPEN)),
            window: Arc::default(),
            changes: watch::Sender::new(0),
            watchers: Arc::default(),
            is_open: AtomicBool::new(false),
        }
    }

    fn requests(&self) -> MutexGuard<'_, Requests> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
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
        let taken = self.requests().open.remove(&request);
        if taken.is_some() {
            self.announce();
        }
        taken
    }

    pub fn list(&self) -> ChangeRequestsResult {
        // While a window is open there is no pause.
        let pause = self.window.try_lock().map(|window| window.pause());
        let requests = self.requests();
        ChangeRequestsResult {
            requests: requests.list(),
            problem: self.presence.problem(),
            pause_seconds: pause.map_or(0, |pause| pause.as_secs_f32().ceil() as u64),
            silenced: requests.silenced,
            resting_seconds: requests.longest_rest().as_secs_f32().ceil() as u64,
        }
    }

    pub fn refuse(&self, params: RefuseChangeParams) -> Result<(), RpcError> {
        let said = params.message.map(|text| text.trim().to_owned());
        let said = said.filter(|text| !text.is_empty());
        if said
            .as_ref()
            .is_some_and(|text| text.chars().count() > MAX_WORDS)
        {
            return Err(refusal(format!(
                "a word to the agent can have up to {MAX_WORDS} characters"
            )));
        }
        let entry = self.take(params.request).ok_or_else(gone)?;
        info!(request = params.request, "change refused");
        self.requests()
            .remember_refusal(&entry.shown, &entry.kind, said.is_some());
        // The agent may be gone.
        let _ = entry.answer.send(ChangeResult { said, ..refused() });
        Ok(())
    }

    /// Refuses everything that waits and everything that comes, until the user wants it again.
    pub fn silence(&self, silent: bool) {
        let mut requests = self.requests();
        requests.silenced = silent;
        let waiting = match silent {
            true => std::mem::take(&mut requests.open),
            false => {
                requests.forgive();
                Default::default()
            }
        };
        drop(requests);
        for entry in waiting.into_values() {
            let _ = entry.answer.send(refused());
        }
        info!(silent, "requests of agents");
        self.announce();
    }

    /// The right to open the window of the system, if nobody else has it.
    fn window(&self) -> Result<OwnedMutexGuard<Window>, RpcError> {
        let window = Arc::clone(&self.window).try_lock_owned().map_err(|_| {
            refusal(
                "this computer is already asking for a proof for something else. Answer that first",
            )
        })?;
        let pause = window.pause();
        if pause.is_zero() {
            return Ok(window);
        }
        let seconds = pause.as_secs_f32().ceil() as u64;
        Err(RpcError {
            data: Some(json!({"pauseSeconds": seconds})),
            ..refusal(format!(
                "the last questions for Touch ID or the password had no good end, so the next one \
                 can come in {seconds} seconds. Nothing was run, and the request still waits"
            ))
        })
    }

    /// Returns when no window is open. An engine that ends would close it.
    pub async fn window_closed(&self) {
        drop(self.window.lock().await);
    }

    pub fn has_window(&self) -> bool {
        self.is_open.load(Ordering::SeqCst)
    }

    async fn show_window(&self, question: &str, window: &mut Window) -> Proof {
        let asked = Instant::now();
        self.is_open.store(true, Ordering::SeqCst);
        let proof = self.presence.ask(question).await;
        self.is_open.store(false, Ordering::SeqCst);
        window.closed(&proof);
        match proof {
            Proof::Given if asked.elapsed() > PROOF_IN => Proof::Missing(format!(
                "it came more than {} minutes after the key was pressed",
                PROOF_IN.as_secs() / 60
            )),
            proof => proof,
        }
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

fn crashed() -> RpcError {
    internal(
        "a part of the engine crashed while it ran this change. Nobody knows what is saved. The \
         log says where",
    )
}

/// `10 minutes`, never less than what is left.
fn minutes(time: Duration) -> String {
    match time.as_secs().div_ceil(60) {
        1 => "a minute".to_owned(),
        minutes => format!("{minutes} minutes"),
    }
}

fn check_size(sql: &str, reason: &str) -> Result<(), RpcError> {
    let characters = sql.chars().count();
    let lines = sql.lines().count();
    if characters > MAX_CHARACTERS || lines > MAX_LINES {
        return Err(refusal(format!(
            "these are {characters} characters in {lines} lines, and a person has to read all of \
             them before they run. A request can have up to {MAX_CHARACTERS} characters and \
             {MAX_LINES} lines"
        )));
    }
    let is_long = reason.chars().count() > MAX_WORDS || reason.lines().count() > MAX_REASON_LINES;
    if reason.is_empty() || is_long {
        return Err(refusal(format!(
            "the user needs a reason for the change, with up to {MAX_WORDS} characters and \
             {MAX_REASON_LINES} lines"
        )));
    }
    Ok(())
}

fn statement(asked: &Asked) -> RequestedStatement {
    RequestedStatement {
        text: asked.text.clone(),
        class: asked.class,
        does: asked.effects.clone(),
        every_row: asked.every_row,
        alone: asked.alone,
        setting: asked.setting,
    }
}

/// With which user the statements run, and where.
fn login(profile: &Profile) -> String {
    let database = profile.database.as_deref();
    let Some(host) = &profile.host else {
        return match database {
            Some(file) => format!("the file {file}"),
            None => format!("the {} database", profile.kind),
        };
    };
    let user = profile.user.as_deref().unwrap_or("no user");
    let port = profile.port.or(profile.kind.default_port());
    let port = port.map_or(String::new(), |port| format!(":{port}"));
    let database = database.map_or(String::new(), |name| format!(", database {name}"));
    let via = profile.ssh.as_ref();
    let via = via.map_or(String::new(), |ssh| format!(", through {}", ssh.host));
    format!("{user} at {host}{port}{database}{via}")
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

/// A request that somebody has approved leaves the list with this, also after a crash.
struct Underway<'a>(&'a Approvals, u64);

impl Underway<'_> {
    fn is(&self, state: ChangeState) {
        self.0.requests().set_state(self.1, state);
        self.0.announce();
    }
}

impl Drop for Underway<'_> {
    fn drop(&mut self) {
        self.0.requests().finish(self.1);
        self.0.announce();
    }
}

impl Engine {
    /// Waits until the request of an agent is decided. `begun` tells that its statements run now.
    /// `cancel` takes it back, or stops it when it runs already.
    pub async fn request_change(
        self: &Arc<Self>,
        asker: Asker,
        params: RequestChangeParams,
        begun: &CancellationToken,
        cancel: &CancellationToken,
    ) -> Result<ChangeResult, RpcError> {
        let taken_back = || RpcError::new(code::CANCELLED, "taken back. Nothing was run");
        let kind = asker.kind.clone();
        let prepared = cancel
            .run_until_cancelled(self.prepare(asker, params))
            .await;
        let (shown, asked, place) = prepared.ok_or_else(taken_back)??;
        let approvals = &self.approvals;
        let (request, connection, version) =
            (shown.request, shown.connection.clone(), shown.version);
        let (sender, mut answer) = oneshot::channel();
        let stop = Arc::<Stop>::default();
        let since = Instant::now();
        // Neither the statements nor the reason belong in the log.
        info!(
            request,
            connection,
            statements = shown.statements.len(),
            "change asked for"
        );
        let entry = Entry {
            shown,
            asked,
            kind,
            since,
            answer: sender,
            stop: Arc::clone(&stop),
            begun: begun.clone(),
            place,
        };
        approvals.requests().add(request, entry);
        approvals.announce();
        let mut look_again = interval(LOOK_AGAIN);
        look_again.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // False once somebody decides about it.
        let mut is_waiting = true;
        let mut is_wanted = true;
        loop {
            tokio::select! {
                biased;
                result = &mut answer => return result.map_err(|_| crashed()),
                () = cancel.cancelled(), if is_wanted => {
                    if approvals.take(request).is_some() {
                        info!(request, "change taken back");
                        return Err(taken_back());
                    }
                    is_wanted = false;
                    // An engine that ends lets go of everybody.
                    stop.stop(match self.stop.is_cancelled() {
                        true => By::Engine,
                        false => By::Agent,
                    });
                }
                () = sleep_until(since + WAIT), if is_waiting => {
                    if approvals.take(request).is_some() {
                        info!(request, "change expired");
                        return Ok(result(
                            ChangeOutcome::Expired,
                            format!(
                                "The user hasn't decided within {}. Nothing was run.",
                                minutes(WAIT)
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
        asker: Asker,
        params: RequestChangeParams,
    ) -> Result<(ChangeRequest, Vec<Asked>, OwnedSemaphorePermit), RpcError> {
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
        if approvals.requests().silenced {
            return Err(refusal(
                "the user doesn't want to be asked for changes now, so nothing was asked. Go on \
                 without it, and tell them in your answer what you would have changed",
            ));
        }
        if let Some(rest) = approvals.requests().rest(&asker.kind) {
            return Err(refusal(format!(
                "the user has refused {REFUSALS} requests in a row, so the next one can come in \
                 {}, unless the user allows it with `o` in `querent approve`. Talk to them about \
                 what they want before you ask again",
                minutes(rest)
            )));
        }
        let reason = reason.trim().to_owned();
        check_size(&sql, &reason)?;
        let kind = profile.kind;
        let asked = tokio::task::spawn_blocking(move || {
            // Its own limit, because each is a page to read.
            match read_request(&sql, kind) {
                Ok(asked) if asked.len() > MAX_STATEMENTS => Err(format!(
                    "these are {} statements, and a request can have up to {MAX_STATEMENTS}",
                    asked.len()
                )),
                asked => asked,
            }
        });
        let asked = asked
            .await
            .map_err(|_| internal("reading the statements failed"))?
            .map_err(refusal)?;
        if approvals.watchers.load(Ordering::SeqCst) == 0 {
            return Err(refusal(
                "nobody is looking at requests right now, so nothing was asked. Tell the user what \
                 you want to change, and ask them to run `querent approve` in a terminal of their \
                 own. Then ask again",
            ));
        }
        let texts: Vec<&str> = asked.iter().map(|one| &*one.text).collect();
        if let Some(left) = approvals.requests().refused_before(&connection, &texts) {
            return Err(refusal(format!(
                "the user has refused exactly this, and it can't be asked for again within {}, \
                 unless they allow it with `o` in `querent approve`. This is no reason to write it \
                 in another way. Talk to the user",
                minutes(left.min(REST))
            )));
        }
        // Before the database hears of it, so that nobody can make it count all the time.
        let place = Arc::clone(&approvals.places).try_acquire_owned();
        let place = place.map_err(|_| {
            refusal(format!(
                "{MAX_OPEN} requests are waiting for the user already, which is the limit for all \
                 agents together. Try again when they have decided about one"
            ))
        })?;
        let found = self.find_words(&connection, &profile, asked).await?;
        let asked = found.map_err(refusal)?;
        let may_stay = asked.iter().any(|one| one.may_stay);
        let seen: Vec<_> = asked.iter().map(Asked::shown).collect();
        let statements: Vec<RequestedStatement> = asked.iter().map(statement).collect();
        let shown = ChangeRequest {
            request: self.next_id(),
            version: self.catalogs.version(&profile),
            rules: rules(&profile),
            login: login(&profile),
            agent: asker.who,
            folder: asker.folder,
            reason,
            undo: execute::undo(&statements, kind, may_stay),
            question: question(&connection, profile.production, kind, &seen),
            statements,
            connection,
            state: ChangeState::Waiting,
            state_seconds: 0,
            waited_seconds: 0,
            left_seconds: WAIT.as_secs(),
            ran_before: None,
            asked: 1,
            refused: 0,
        };
        Ok((shown, asked, place))
    }

    /// The profile, if it is still the one that the request was made for.
    async fn unchanged(&self, connection: &str, version: Version) -> Option<Profile> {
        let profile = self.profile(Role::Agent, connection, Need::Name).await;
        profile
            .ok()
            .filter(|profile| self.catalogs.version(profile) == version)
    }

    /// The user agrees to what they have seen. Returns when it has run, or won't. `cancel` stops
    /// it, but not before the user has closed the window of the system.
    pub async fn approve_change(
        self: &Arc<Self>,
        params: ApproveChangeParams,
        cancel: &CancellationToken,
    ) -> Result<ChangeResult, RpcError> {
        let approvals = &self.approvals;
        {
            let requests = approvals.requests();
            let entry = requests.open.get(&params.request).ok_or_else(gone)?;
            let shown = &entry.shown;
            let statements = shown.statements.iter().map(|one| (&one.text, &one.does));
            let seen = params.statements.iter().map(|one| (&one.text, &one.does));
            if shown.connection != params.connection
                || shown.version != params.version
                || !statements.eq(seen)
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
        // It could be about to change what the words of this one say.
        if approvals.requests().is_busy(&params.connection) {
            return Err(refusal(
                "another change is running on this connection. Wait for its end. Nothing was run \
                 for this request, and it still waits",
            ));
        }
        // Nothing changes an entry, so this is the one from above, or none.
        let entry = approvals
            .requests()
            .claim(params.request)
            .ok_or_else(gone)?;
        approvals.announce();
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
                    stop.stop(match self.stop.is_cancelled() {
                        true => By::Engine,
                        false => By::User,
                    });
                }
            }
        };
        done.map_err(|_| crashed())
    }

    /// Opens the window once, with nothing behind it.
    pub async fn try_approval(self: &Arc<Self>) -> Result<TryApprovalResult, RpcError> {
        let mut window = self.approvals.window()?;
        let engine = Arc::clone(self);
        // On its own, because it stays open when the client leaves.
        let asked = self.workers.spawn(async move {
            let question = harmless_question();
            engine.approvals.show_window(&question, &mut window).await
        });
        let proof = asked
            .await
            .map_err(|_| internal("asking the system failed"))?;
        Ok(TryApprovalResult {
            proven: proof == Proof::Given,
            message: match proof {
                Proof::Given => "The system says that you are there. Nothing was run.".to_owned(),
                Proof::Cancelled => "The window was cancelled. Nothing was run.".to_owned(),
                Proof::Missing(why) => format!("There is no proof: {why}. Nothing was run."),
            },
        })
    }

    /// Gets the proof, runs the statements, and tells the agent. The user learns more than that.
    async fn decide(
        self: Arc<Self>,
        entry: Entry,
        window: OwnedMutexGuard<Window>,
    ) -> ChangeResult {
        let Entry {
            shown,
            asked,
            kind,
            answer,
            stop,
            begun,
            place,
            ..
        } = entry;
        let underway = Underway(&self.approvals, shown.request);
        let work = self.prove_and_run(&shown, asked, window, (&stop, &begun), &underway);
        let mut result = work.await;
        let is_stopped = result.error.as_ref().map(|error| error.kind) == Some(Cancelled);
        if let Some(by) = stop.by.get().filter(|_| is_stopped) {
            let why = match by {
                By::Agent => "The agent has taken the request back.",
                By::User => "The user has stopped it.",
                By::Engine => "The engine was stopped.",
            };
            result.message = format!("{why} {}", result.message);
        }
        info!(request = shown.request, outcome = ?result.outcome, "change decided");
        match result.outcome {
            ChangeOutcome::Refused => {
                let mut requests = self.approvals.requests();
                requests.remember_refusal(&shown, &kind, false);
            }
            ChangeOutcome::Done
            | ChangeOutcome::Failed
            | ChangeOutcome::Partly
            | ChangeOutcome::Unknown => {
                let mut requests = self.approvals.requests();
                requests.remember_run(&shown, &kind, result.outcome);
            }
            ChangeOutcome::Expired | ChangeOutcome::Unproven | ChangeOutcome::Ended => {}
        }
        // Whoever hears of the end can ask again at once.
        drop((underway, place));
        // The agent may be gone.
        let _ = answer.send(for_agent(&result, shown.rules.agents));
        result
    }

    async fn prove_and_run(
        self: &Arc<Self>,
        shown: &ChangeRequest,
        asked: Vec<Asked>,
        mut window: OwnedMutexGuard<Window>,
        (stop, begun): (&Stop, &CancellationToken),
        underway: &Underway<'_>,
    ) -> ChangeResult {
        let connection = &shown.connection;
        let stopped = |message: &str| ChangeResult {
            error: Some(Error::new(Cancelled, "stopped before it began")),
            ..result(ChangeOutcome::Ended, message)
        };
        let Some(profile) = self.unchanged(connection, shown.version).await else {
            return has_changed(connection);
        };
        // Before the question, so that nobody types a password for a server that is down. The user
        // has pressed a key for this connection, and nothing of the agent goes there yet.
        let signed_in = self.try_login(&profile, Purpose::User);
        let mut database = match stop.any.run_until_cancelled(signed_in).await {
            None => return stopped("Nothing was run."),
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
        // Somebody can have given the table a trigger since then. Nobody should prove anything for
        // words that are wrong already.
        let mut words = Words::new(asked, &profile);
        let looked = async {
            match &mut words {
                Some(words) => words.look(&mut *database, &shown.statements).await,
                None => Ok(()),
            }
        };
        match stop.any.run_until_cancelled(looked).await {
            None => return stopped("Nothing was run."),
            Some(Err(why)) => return result(ChangeOutcome::Ended, why),
            Some(Ok(())) => {}
        }
        // The last moment before the window at which something can be taken back without a trace.
        let ended = if stop.any.is_cancelled() {
            Some(stopped("Nothing was run."))
        } else {
            underway.is(ChangeState::Window);
            let before = window.without_proof;
            let proof = self
                .approvals
                .show_window(&shown.question, &mut window)
                .await;
            if stop.by.get() == Some(&By::Agent) {
                // The user hasn't done anything wrong.
                window.without_proof = window.without_proof.min(before);
            }
            match proof {
                _ if stop.any.is_cancelled() => Some(stopped(
                    "That was while the window of the system was open, so its answer counts for \
                     nothing. Nothing was run.",
                )),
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
            }
        };
        let (result, is_given_up) = match ended {
            Some(ended) => {
                drop(window);
                (ended, false)
            }
            None => {
                info!(request = shown.request, connection, "change runs");
                underway.is(ChangeState::Running);
                drop(window);
                begun.cancel();
                let stops = Stops {
                    any: &stop.any,
                    impatient: &stop.impatient,
                };
                execute::execute(
                    &mut *database,
                    words.as_ref(),
                    profile.kind,
                    &shown.statements,
                    stops,
                )
                .await
            }
        };
        if is_given_up || database.is_lost() {
            drop(database);
        } else if timeout(CLOSE_TIMEOUT, database.close()).await.is_err() {
            info!(
                request = shown.request,
                "session of a change did not close in time"
            );
        }
        let has_schema = |one: &RequestedStatement| {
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
    use tokio::time::sleep;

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

    fn engine(folder: &std::path::Path) -> Arc<Engine> {
        let mut engine = Engine::new(Arc::new(Shop), vec![Arc::new(demo::DemoDriver)], |_| None);
        engine.approvals = Approvals::new(Presence::new(true, folder));
        Arc::new(engine)
    }

    async fn ask(engine: &Arc<Engine>, sql: &str) -> Result<ChangeResult, RpcError> {
        let params = RequestChangeParams {
            connection: "shop".to_owned(),
            sql: sql.to_owned(),
            reason: "x".to_owned(),
        };
        let asker = Asker::of(None, None);
        let never = CancellationToken::new();
        let begun = CancellationToken::new();
        engine.request_change(asker, params, &begun, &never).await
    }

    async fn shown(engine: &Engine) -> ChangeRequest {
        loop {
            if let Some(one) = engine.approvals.list().requests.pop() {
                return one;
            }
            sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_nobody_decides_about_ends_by_itself() {
        let folder = tempfile::tempdir().unwrap();
        let engine = engine(folder.path());
        let _watching = engine.approvals.watch();
        let started = Instant::now();
        let answer = ask(&engine, "delete from orders").await.unwrap();
        assert_eq!(answer.outcome, ChangeOutcome::Expired);
        assert!(answer.message.contains("within 10 minutes"), "{answer:?}");
        let waited = started.elapsed();
        assert!(waited >= WAIT && waited < WAIT + LOOK_AGAIN);
        assert_eq!(engine.approvals.list().requests, []);
        // Its place is free again.
        assert_eq!(engine.approvals.places.available_permits(), MAX_OPEN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_proof_that_comes_late_counts_for_nothing_but_its_window_stays_open() {
        let folder = tempfile::tempdir().unwrap();
        let engine = engine(folder.path());
        let _watching = engine.approvals.watch();
        let person = async {
            let shown = shown(&engine).await;
            let params = ApproveChangeParams {
                request: shown.request,
                connection: shown.connection,
                version: shown.version,
                statements: shown
                    .statements
                    .iter()
                    .map(RequestedStatement::seen)
                    .collect(),
            };
            let never = CancellationToken::new();
            let approve = engine.approve_change(params, &never);
            let window = async {
                let question = folder.path().join("presence.question");
                while !question.exists() {
                    sleep(Duration::from_millis(1)).await;
                }
                sleep(PROOF_IN + Duration::from_secs(1)).await;
                assert!(question.exists());
                std::fs::write(folder.path().join("presence.answer"), "yes").unwrap();
            };
            tokio::join!(approve, window).0.unwrap()
        };
        let (agent, user) = tokio::join!(ask(&engine, "delete from orders"), person);
        assert_eq!(user.outcome, ChangeOutcome::Unproven, "{user:?}");
        assert!(user.message.contains("more than 2 minutes"), "{user:?}");
        assert_eq!(agent.unwrap().outcome, ChangeOutcome::Unproven);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_wears_off_and_an_approval_ends_the_count() {
        let folder = tempfile::tempdir().unwrap();
        let engine = engine(folder.path());
        let _watching = engine.approvals.watch();
        let refuse = async |sql: &str| {
            let person = async {
                let request = shown(&engine).await.request;
                let params = RefuseChangeParams {
                    request,
                    message: None,
                };
                engine.approvals.refuse(params).unwrap();
            };
            tokio::join!(ask(&engine, sql), person).0.unwrap();
        };
        refuse("drop table a").await;
        refuse("drop table b").await;
        let one = tokio::select! {
            one = shown(&engine) => one,
            answer = ask(&engine, "drop table c") => panic!("{answer:?}"),
        };
        {
            let mut requests = engine.approvals.requests();
            requests.open.clear();
            requests.remember_run(&one, "unnamed", ChangeOutcome::Done);
        }
        refuse("drop table d").await;
        refuse("drop table e").await;
        assert!(ask(&engine, "drop table e").await.is_err());
        refuse("drop table f").await;
        assert!(
            ask(&engine, "drop table g").await.is_err(),
            "three in a row"
        );
        sleep(REST).await;
        // Both have worn off. The next refusal is one more in the same row.
        refuse("drop table e").await;
        assert!(ask(&engine, "drop table g").await.is_err());
    }
}
