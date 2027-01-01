//! `querent approve`: shows the user what AI agents want to change, and takes a key for each
//! request. The engine asks for the proof that a person is there, because an agent can press keys
//! in many terminals, but can't answer the window of the system.
//!
//! Every program of the user can read what is typed into this terminal and write into it. So
//! nothing here is safe, and only the window counts. This module makes sure that nothing of the
//! password that is typed there ends up here.

use std::{
    io::{self, Read},
    time::Duration,
};

use querent_core::{ChangedRows, DatabaseKind, StatementClass, text::reveal};
use querent_protocol::{
    Client, ClientError, REQUESTS, RpcError, code,
    methods::{
        ApproveChange, ApproveChangeParams, ChangeOutcome, ChangeRequest, ChangeRequests,
        ChangeRequestsParams, ChangeRequestsResult, ChangeResult, ChangeState, ENGINE_ENDS, Empty,
        RanBefore, RefuseChange, RefuseChangeParams, RequestedStatement, SilenceChanges,
        SilenceChangesParams, TryApproval, Undo,
    },
};
use querent_sql::Statement;
use tokio::{
    sync::broadcast::{Receiver, error::RecvError},
    time::{Instant, sleep, timeout},
};

use crate::{
    Failure, caller,
    client::{self, block_on},
    connection::console::{Console, Reply},
    explain,
    hidden::Hidden,
    run::{describe, error_text, print_notices},
    terminal::{self, columns, note, note_wrapped, printable, rows, set_apart, wrap, write_as_is},
};

/// Waits for requests, shows each one completely, and asks. Leave it open in a terminal of its own
/// while an agent works.
///
/// Approve only what you would run yourself after reading the whole statement in the terminal: the
/// window names what Querent recognizes, but triggers and functions can do more, and your proof runs
/// it with your full login. MAYBE MORE in it means that Querent can't tell everything, and the
/// terminal says why. What your login has no right to see, or what somebody else changes in the
/// database in the very last moment, isn't named.
#[derive(clap::Args)]
pub struct Args {
    /// Show once what the question for Touch ID or your password looks like. Nothing runs
    #[arg(long = "try")]
    try_out: bool,
}

/// A key counts only when it comes alone and this long after the last one, so that nobody agrees
/// by typing on, or by pasting a text.
const QUIET: Duration = Duration::from_millis(300);
/// Nor in the first moment, when it was meant for what stood there before.
const FIRST_LOOK: Duration = Duration::from_millis(700);
/// After the window of the system was open, everything that is typed is thrown away until there was
/// a pause of this length. It can be the rest of a password.
const AFTER_WINDOW: Duration = Duration::from_secs(2);
const GLANCE: Duration = Duration::from_millis(30);
/// It has the list in its memory.
const GIVE_LIST_IN: Duration = Duration::from_secs(2);

pub fn run(args: Args) -> Result<(), Failure> {
    caller::refuse_agents("approve")?;
    if !terminal::can_ask() {
        return Err("run `querent approve` in a terminal, where you can press keys".into());
    }
    block_on(async {
        let client = client::connect().await?;
        if client.requests() < REQUESTS {
            return Err(client::OLD_ENGINE.into());
        }
        if args.try_out {
            return try_out(&client).await;
        }
        watch(&client).await
    })?
}

async fn try_out(client: &Client) -> Result<(), Failure> {
    let mut keys = Keys::new()?;
    note_wrapped(
        "In a moment this computer asks for Touch ID or your password, in a window of its own. It \
         has to say that querent is trying to show you this window once. The text counts at its \
         end, so please look which number is the last one that you can read. Then close it, or \
         type your password.",
    );
    let mut answer = client.request::<TryApproval>(Empty {})?;
    let answer = loop {
        tokio::select! {
            answer = &mut answer => break answer,
            _ = keys.next() => {}
        }
    };
    keys.drain().await;
    let tried = answer?;
    if !tried.proven {
        return Err(tried.message.into());
    }
    note!("{}", printable(&tried.message));
    Ok(())
}

/// How a look at a request has ended.
enum Next {
    /// It is decided, or gone.
    Another,
    Leave,
}

async fn watch(client: &Client) -> Result<(), Failure> {
    let mut keys = Keys::new()?;
    let mut news = client.notifications();
    let mut is_waiting = false;
    let mut is_resting = false;
    loop {
        let found = list(client).await?;
        if found.silenced {
            match silenced(client, &mut keys).await? {
                Next::Another => continue,
                Next::Leave => return Ok(()),
            }
        }
        let Some(request) = found.requests.iter().find(|one| waits(one)) else {
            if !is_waiting {
                note!("Waiting for requests of AI agents. q or Ctrl-C leaves.");
                is_waiting = true;
            }
            let rests = found.resting_seconds > 0;
            if rests && !is_resting {
                note!(
                    "What you have refused can't be asked for again for up to {}. o allows it now.",
                    time(found.resting_seconds)
                );
            }
            is_resting = rests;
            tokio::select! {
                news = next(&mut news) => {
                    news?;
                }
                key = keys.next() => match key? {
                    b'q' | CTRL_C | CTRL_D => return Ok(()),
                    b'o' if rests => {
                        silence(client, false).await?;
                        note!("Agents can ask again for what you have refused.");
                    }
                    _ => {}
                },
            }
            continue;
        };
        if is_waiting {
            // For somebody who is looking at another window.
            write_as_is("\x07");
        }
        is_waiting = false;
        is_resting = false;
        let shown_at = Instant::now();
        if let Next::Leave = decide(client, &mut keys, &mut news, &found, request).await? {
            let left = request
                .left_seconds
                .saturating_sub(shown_at.elapsed().as_secs());
            note!("The request stays open for {}.", time(left));
            return Ok(());
        }
    }
}

fn waits(request: &ChangeRequest) -> bool {
    request.state == ChangeState::Waiting
}

async fn silenced(client: &Client, keys: &mut Keys) -> Result<Next, Failure> {
    note!(
        "Requests of AI agents are silenced, and each one is refused. o opens them again, q leaves."
    );
    keys.start_over();
    loop {
        match keys.next().await? {
            b'o' => {
                silence(client, false).await?;
                return Ok(Next::Another);
            }
            b'q' | CTRL_C | CTRL_D => return Ok(Next::Leave),
            _ => {}
        }
    }
}

async fn silence(client: &Client, silent: bool) -> Result<(), Failure> {
    let params = SilenceChangesParams { silent };
    client.request::<SilenceChanges>(params)?.await?;
    Ok(())
}

async fn list(client: &Client) -> Result<ChangeRequestsResult, Failure> {
    let params = ChangeRequestsParams { watch: Some(true) };
    let found = client.request::<ChangeRequests>(params)?.await?;
    match &found.problem {
        Some(problem) => Err(format!("nothing can be approved with this engine: {problem}").into()),
        None => Ok(found),
    }
}

enum News {
    Changed,
    /// It answers nothing any more, apart from what it has begun.
    EngineEnds,
}

/// Returns when the engine says that something has changed.
async fn next(news: &mut Receiver<String>) -> Result<News, Failure> {
    match news.recv().await {
        Ok(method) if method == ENGINE_ENDS => Ok(News::EngineEnds),
        // Any other is a reason to look.
        Ok(_) | Err(RecvError::Lagged(_)) => Ok(News::Changed),
        Err(RecvError::Closed) => {
            Err("the engine has ended, and with it all requests that were open".into())
        }
    }
}

/// How many wait besides this one.
fn others(found: &ChangeRequestsResult, request: &ChangeRequest) -> usize {
    let others = found.requests.iter().filter(|one| waits(one));
    others.filter(|one| one.request != request.request).count()
}

fn say_others(count: usize) {
    match count {
        0 => {}
        1 => note!("1 more request waits."),
        count => note!("{count} more requests wait."),
    }
}

async fn decide(
    client: &Client,
    keys: &mut Keys,
    news: &mut Receiver<String>,
    found: &ChangeRequestsResult,
    request: &ChangeRequest,
) -> Result<Next, Failure> {
    let text = wrap(&show(request), columns());
    let lines: Vec<&str> = text.split('\n').collect();
    // Some rows for the question, and for what stands above it.
    let page = rows().map_or(usize::MAX, |rows| rows.saturating_sub(4).max(5));
    let has_plan = !matches!(request.rules.kind, DatabaseKind::Redis | DatabaseKind::Demo);
    let mut shown = 0;
    let mut waiting = others(found, request);
    let mut is_new = true;
    loop {
        // Nobody can agree to something that hasn't been on the screen.
        if shown < lines.len() {
            let end = lines.len().min(shown.saturating_add(page));
            for line in &lines[shown..end] {
                note!("{}", colored(line));
            }
            shown = end;
            is_new = true;
        }
        let is_complete = shown == lines.len();
        if is_complete && is_new {
            // What the first page said may be far above by now.
            if request.rules.production {
                note!("{}", colored(PRODUCTION));
            }
            note!("This is a change of `{}`.", printable(&request.connection));
            say_others(waiting);
        }
        is_new = false;
        let plan = if has_plan { "p show the plan, " } else { "" };
        let question = match is_complete {
            true => format!(
                "a approve, n refuse, w refuse with a word, {plan}s silence all agents, q leave"
            ),
            false => format!(
                "Line {shown} of {}. Space for the rest, n refuse, s silence all agents, q leave",
                lines.len()
            ),
        };
        let question = Question::ask(&question);
        keys.start_over();
        let key = loop {
            tokio::select! {
                key = keys.next() => break Some(key?),
                changed = next(news) => {
                    changed?;
                    let found = list(client).await?;
                    if !found.requests.iter().any(|one| one.request == request.request && waits(one)) {
                        break None;
                    }
                    let now = others(&found, request);
                    let is_more = now > waiting;
                    waiting = now;
                    if is_more {
                        question.clear();
                        say_others(waiting);
                        write_as_is("\x07");
                        question.again();
                    }
                }
            }
        };
        question.clear();
        match key {
            None => {
                note!("This request isn't open any more. Nothing of it was run from here.\n");
                return Ok(Next::Another);
            }
            Some(b' ') if !is_complete => {}
            Some(b'a') if is_complete => {
                if approve(client, keys, news, request).await? {
                    return Ok(Next::Another);
                }
                is_new = true;
            }
            Some(b'p') if is_complete && has_plan => {
                // The plan can ask a question of its own.
                keys.pause();
                plans(request).await;
                *keys = Keys::new()?;
                is_new = true;
            }
            Some(b'n') => return refuse(client, request, None).await,
            Some(b'w') if is_complete => {
                keys.pause();
                let word = ask_for_word();
                *keys = Keys::new()?;
                if let Some(word) = word? {
                    return refuse(client, request, Some(word)).await;
                }
                is_new = true;
            }
            Some(b's') => {
                silence(client, true).await?;
                note!("");
                return Ok(Next::Another);
            }
            Some(b'q' | CTRL_C | CTRL_D) => return Ok(Next::Leave),
            Some(_) => {}
        }
    }
}

/// `None` when the person has thought better of it.
fn ask_for_word() -> io::Result<Option<String>> {
    let judge = |text: &str| match text.trim() {
        "" => Err("write something, or leave with Esc".to_owned()),
        text if text.chars().count() > 500 => Err("up to 500 characters".to_owned()),
        text => Ok(text.to_owned()),
    };
    match Console::new()?.ask("What the agent shall know", |_| None, judge)? {
        Reply::Answer(text) => Ok(Some(text)),
        Reply::Back | Reply::Leave => Ok(None),
    }
}

async fn refuse(
    client: &Client,
    request: &ChangeRequest,
    message: Option<String>,
) -> Result<Next, Failure> {
    let request = request.request;
    let params = RefuseChangeParams { request, message };
    match client.request::<RefuseChange>(params)?.await {
        Ok(_) => note!("Refused. Nothing was run, and the agent knows it.\n"),
        Err(ClientError::Rpc(error)) => say_error(&error),
        Err(error) => return Err(error.into()),
    }
    Ok(Next::Another)
}

/// A line that goes away again, also when the terminal needs several rows for it.
struct Question {
    text: String,
    rows: usize,
}

impl Question {
    fn ask(text: &str) -> Self {
        let text = wrap(text, columns().saturating_sub(1));
        write_as_is(&text);
        Self {
            rows: text.split('\n').count(),
            text,
        }
    }

    fn clear(&self) {
        let up = match self.rows {
            1 => String::new(),
            rows => format!("\x1b[{}A", rows - 1),
        };
        write_as_is(&format!("\r{up}\x1b[J"));
    }

    fn again(&self) {
        write_as_is(&self.text);
    }
}

/// What the window of the system has to say, made from what was on the screen. If the engine would ask
/// something else, it means something else, or isn't the engine.
fn question(request: &ChangeRequest) -> Result<String, String> {
    let shown = request.statements.iter().map(|one| Statement {
        text: &one.text,
        effects: &one.does,
    });
    let shown: Vec<_> = shown.collect();
    let rules = request.rules;
    let question = querent_sql::question(&request.connection, rules.production, rules.kind, &shown);
    if question == request.question {
        return Ok(question);
    }
    Err(
        "the engine would ask you something else than what these statements say, so nothing was \
         approved. It can be of another version than this program: `querent stop` ends it. If this \
         comes again, don't approve anything"
            .to_owned(),
    )
}

/// False when the request still waits.
async fn approve(
    client: &Client,
    keys: &mut Keys,
    news: &mut Receiver<String>,
    request: &ChangeRequest,
) -> Result<bool, Failure> {
    let question = question(request)?;
    note_wrapped(
        "This computer asks for Touch ID or your password now, in a window of its own. Only that \
         window counts, because other programs can write into this terminal. It has to say this, or \
         cancel it:",
    );
    note_wrapped(&set_apart(&format!("querent is trying to {question}")));
    // What was on the screen, not what the engine has now.
    let params = ApproveChangeParams {
        request: request.request,
        connection: request.connection.clone(),
        version: request.version,
        statements: request
            .statements
            .iter()
            .map(RequestedStatement::seen)
            .collect(),
    };
    let mut answer = client.request::<ApproveChange>(params)?;
    let mut state = ChangeState::Connecting;
    let mut since = Instant::now();
    let mut is_stopping = false;
    let mut engine_ends = false;
    let mut line: Option<Question> = None;
    let answer = loop {
        let tick = sleep(Duration::from_secs(1));
        tokio::select! {
            answer = &mut answer => break answer,
            key = keys.next() => {
                // The terminal is gone, or the person wants to stop.
                let is_end = !matches!(key, Ok(key) if key != CTRL_C);
                if is_end && !is_stopping {
                    is_stopping = true;
                    answer.cancel();
                    clear(&mut line);
                    note!("{}", match state {
                        ChangeState::Window => {
                            "Stopping it. The window stays open until you close it there, and its \
                             answer doesn't count any more."
                        }
                        _ => "Stopping it.",
                    });
                }
                if key.is_err() {
                    // Without a terminal there is nothing more to read.
                    break answer.await;
                }
            }
            // An engine that has ended gives no answer either.
            Ok(found) = next(news) => if let News::EngineEnds = found {
                engine_ends = true;
                if !is_stopping {
                    is_stopping = true;
                    clear(&mut line);
                    note_wrapped(match state {
                        ChangeState::Window => {
                            "The engine was stopped. Nothing was run, and the answer of the window \
                             doesn't count any more. You can close it."
                        }
                        _ => "The engine was stopped, and stops this too.",
                    });
                }
            } else if !engine_ends {
                // One that was stopped meanwhile answers nothing.
                let found = timeout(GIVE_LIST_IN, list(client)).await;
                let found = found.ok().and_then(Result::ok).and_then(|found| {
                    found.requests.into_iter().find(|one| one.request == request.request)
                });
                if let Some(found) = found.filter(|found| found.state != state) {
                    state = found.state;
                    since = Instant::now();
                }
            },
            () = tick, if state != ChangeState::Window && !is_stopping => {}
        }
        let seconds = since.elapsed().as_secs();
        let doing = match state {
            ChangeState::Running => Some("It runs"),
            // Usually the window is there before anybody wonders.
            ChangeState::Connecting if seconds >= 2 => Some("Querent looks at the database first"),
            _ => None,
        };
        if is_stopping {
            continue;
        }
        clear(&mut line);
        line = doing.map(|doing| {
            let time = time(seconds);
            Question::ask(&format!("{doing}, for {time} so far. Ctrl-C stops it."))
        });
    };
    clear(&mut line);
    let outcome = match answer {
        Ok(result) => {
            tell(&result, request);
            Ok(true)
        }
        Err(ClientError::Rpc(error)) => {
            say_error(&error);
            // Refused for now, for example because another window was cancelled just before.
            Ok(error.code != code::REFUSED)
        }
        Err(ClientError::Closed) => Err("the engine has ended before it could answer. If you \
             hadn't typed your password yet, nothing was run. Otherwise nobody knows whether the \
             change is saved. Look at the data"
            .into()),
        Err(error) => Err(error.into()),
    };
    // Before anything else reads keys, also the shell. Until here, only Ctrl-C has done anything.
    keys.drain().await;
    outcome
}

fn clear(line: &mut Option<Question>) {
    if let Some(line) = line.take() {
        line.clear();
    }
}

fn say_error(error: &RpcError) {
    note_wrapped(&printable(&format!("{error}.")));
}

fn tell(result: &ChangeResult, request: &ChangeRequest) {
    print_notices(&result.notices);
    if let Some(error) = &result.error {
        let sql = result.failed.and_then(|at| request.statements.get(at));
        note_wrapped(&error_text(error, sql.map_or("", |one| &one.text)));
    }
    let changed = querent_mcp::change::changed(result);
    let words = [Some(result.message.clone()), changed];
    let words: Vec<String> = words.into_iter().flatten().collect();
    note_wrapped(&printable(&words.join(" ")));
    if result.outcome == ChangeOutcome::Unknown {
        note!("The agent was told the same.");
    }
    note!("");
}

/// The plan of each statement that has one, as `querent explain` shows it to a person.
async fn plans(request: &ChangeRequest) {
    for (number, statement) in request.statements.iter().enumerate() {
        note!("Plan of statement {}:", number + 1);
        if statement.class != StatementClass::Write || statement.alone {
            note!("     | none, only changes of rows have one");
            continue;
        }
        let plan = explain::plan_of(&request.connection, &statement.text).await;
        if let Err(error) = plan {
            let error = match error.downcast::<ClientError>() {
                Ok(error) => describe(*error, ""),
                Err(other) => other,
            };
            note_wrapped(&terminal::printable_lines(&error.to_string()));
        }
    }
    note_wrapped("The numbers of rows in a plan are guesses of the database, and can be far off.");
}

const PRODUCTION: &str = "PRODUCTION DATABASE";

/// The one line that nobody may overlook.
fn colored(line: &str) -> String {
    if line == PRODUCTION && std::env::var_os("NO_COLOR").is_none() {
        return format!("\x1b[1;97;41m {line} \x1b[0m");
    }
    line.to_owned()
}

/// Everything about a request. What the agent has written has a margin.
fn show(request: &ChangeRequest) -> String {
    let mut lines = Vec::new();
    if request.rules.production {
        lines.push(PRODUCTION.to_owned());
    }
    let count = request.statements.len();
    lines.push(format!(
        "An AI agent asks for a change of `{}` ({}), with {}.",
        printable(&request.connection),
        request.rules.kind,
        match count {
            1 => "1 statement".to_owned(),
            count => format!("{count} statements"),
        }
    ));
    lines.push(String::new());
    lines.push(format!("  Runs as  {}", printable(&request.login)));
    lines.push(format!("  Agent    {}", printable(&request.agent)));
    if let Some(folder) = &request.folder {
        lines.push(format!("  Works in {}", printable(folder)));
    }
    if request.asked > 1 {
        lines.push(format!(
            "  Asked    {} times so far, {} refused",
            request.asked, request.refused
        ));
    }
    lines.push(format!("  Open for {}", time(request.left_seconds)));
    if let Some(before) = &request.ran_before {
        lines.push(String::new());
        lines.push(ran_before(before, &request.connection));
    }
    lines.push(String::new());
    lines.push("The reason, in the words of the agent:".to_owned());
    lines.push(set_apart(&exact(&request.reason)));
    let mut has_hidden = false;
    for (number, statement) in request.statements.iter().enumerate() {
        let what = match count {
            1 => "The statement".to_owned(),
            _ => format!("Statement {} of {count}", number + 1),
        };
        lines.push(String::new());
        let does: Vec<String> = statement.does.iter().map(ToString::to_string).collect();
        lines.push(format!("{what}: {}", printable(&does.join(" and "))));
        let why: Vec<&str> = statement
            .does
            .iter()
            .flat_map(|effect| effect.why.iter().map(String::as_str))
            .collect();
        if !why.is_empty() {
            lines.push(format!(
                "MAYBE MORE, because {}.",
                printable(&why.join(", and "))
            ));
        }
        for (number, line) in statement.text.split('\n').enumerate() {
            let line = with_visible_ends(line);
            let shown = exact(&line);
            has_hidden |= shown != line;
            lines.push(format!("{:>4} | {shown}", number + 1));
        }
    }
    lines.push(String::new());
    if has_hidden {
        lines.push(
            "Some characters can't be seen, or look like others. They are written like \\u{200b} \
             here, and run as they are."
                .to_owned(),
        );
    }
    let effects = || request.statements.iter().flat_map(|one| &one.does);
    if effects().any(|effect| effect.maybe_more) {
        lines.push(
            "MAYBE MORE means that this can change more than Querent can tell. Read the statement \
             as if nobody had explained it."
                .to_owned(),
        );
    }
    if effects().any(|effect| effect.rows == Some(ChangedRows::MaybeAll)) {
        lines.push(
            "MAYBE ALL means that the rows were not counted, so it can be every row of the table."
                .to_owned(),
        );
    }
    if effects().any(|effect| matches!(effect.rows, Some(ChangedRows::Some(_)))) {
        lines.push(
            "The rows were counted when the agent asked. If the statement changes more than that, \
             everything is undone."
                .to_owned(),
        );
    }
    lines.push(undo(request, count).to_owned());
    lines.push(
        "Triggers and functions that are named here can do anything. What this login has no right \
         to see in the database, such as an audit or a key in a table of somebody else, isn't named."
            .to_owned(),
    );
    lines.push(String::new());
    lines.join("\n")
}

/// A text of the agent, in which every character is what it looks like.
fn exact(text: &str) -> String {
    terminal::printable_lines(&reveal(text, |c| c.escape_default().to_string()))
}

fn ran_before(before: &RanBefore, connection: &str) -> String {
    let what = match before.outcome {
        ChangeOutcome::Done => {
            "Doing it again can be a mistake: the agent may have missed the answer"
        }
        _ => "It ended badly, and a part of it may be saved",
    };
    format!(
        "THE SAME HAS RUN on `{}` {} ago. {what}.",
        printable(connection),
        time(before.seconds)
    )
}

/// Tabs in front of a line and the line ends of Windows are no secret, and would only be noise.
fn with_visible_ends(line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let rest = line.trim_start_matches('\t');
    "    ".repeat(line.len() - rest.len()) + rest
}

fn undo(request: &ChangeRequest, count: usize) -> &'static str {
    match (request.undo, request.rules.kind) {
        (Undo::Nothing, DatabaseKind::Redis) if count == 1 => "Redis can't undo a command.",
        (Undo::Nothing, DatabaseKind::Redis) => {
            "Redis undoes nothing: when one command fails, what the others did stays."
        }
        (Undo::Nothing, _) => {
            "CAN'T BE UNDONE: the database refuses this statement in a transaction, so it runs \
             without one. When it fails or is stopped, a part of it can stay."
        }
        (Undo::Partly, _) => {
            "CAN'T BE UNDONE COMPLETELY: a statement here saves by itself, together with \
             everything before it, or changes a table without transactions. That stays when \
             something fails."
        }
        (Undo::All, DatabaseKind::Mysql) => {
            "It runs in one transaction. When something fails, all of it is undone, except what \
             a trigger or function does to tables without transactions, such as those of MyISAM."
        }
        (Undo::All, _) => "It runs in one transaction. When something fails, all of it is undone.",
    }
}

fn time(seconds: u64) -> String {
    match seconds {
        0..90 => format!("{seconds} s"),
        _ => format!("{} min", seconds.div_ceil(60)),
    }
}

const CTRL_C: u8 = 3;
const CTRL_D: u8 = 4;

/// Decides which keys somebody has pressed on purpose.
struct Patience {
    /// A key counts after this.
    quiet_until: Instant,
    /// Each key that doesn't count moves that by this much.
    pause: Duration,
}

impl Patience {
    fn new() -> Self {
        Self {
            quiet_until: Instant::now(),
            pause: QUIET,
        }
    }

    /// Nothing counts for this long, and until nothing was typed for `pause`.
    fn wait(&mut self, time: Duration, pause: Duration) {
        self.quiet_until = self.quiet_until.max(Instant::now() + time);
        self.pause = self.pause.max(pause);
    }

    /// What was typed at once: an arrow key and a pasted text are several bytes.
    fn judge(&mut self, typed: &[u8]) -> Option<u8> {
        let now = Instant::now();
        let is_quiet = now >= self.quiet_until;
        if is_quiet {
            self.pause = QUIET;
        }
        self.quiet_until = self.quiet_until.max(now + self.pause);
        match typed {
            // No password has it, and whoever presses it means it.
            [CTRL_C] => Some(CTRL_C),
            [key] if is_quiet => Some(*key),
            _ => None,
        }
    }
}

/// Single keys, while the terminal doesn't show what is typed.
struct Keys {
    /// `None` while something else reads from the terminal.
    terminal: Option<Hidden>,
    patience: Patience,
    /// Somebody has pressed Ctrl-C while everything else was thrown away.
    wants_to_leave: bool,
}

impl Keys {
    fn new() -> io::Result<Self> {
        Ok(Self {
            terminal: Some(Hidden::for_editing()?),
            patience: Patience::new(),
            wants_to_leave: false,
        })
    }

    fn pause(&mut self) {
        self.terminal = None;
    }

    /// Something new is on the screen.
    fn start_over(&mut self) {
        self.patience.wait(FIRST_LOOK, QUIET);
    }

    /// The window of the system has just closed, or may have.
    fn after_window(&mut self) {
        self.patience.wait(AFTER_WINDOW, AFTER_WINDOW);
    }

    /// Throws everything away until nobody types any more.
    async fn drain(&mut self) {
        self.after_window();
        let mut leaves = false;
        while Instant::now() < self.patience.quiet_until {
            tokio::select! {
                key = self.next() => match key {
                    Ok(CTRL_C) => leaves = true,
                    Ok(_) => {}
                    Err(_) => return,
                },
                () = sleep(GLANCE) => {}
            }
        }
        self.patience.pause = QUIET;
        self.wants_to_leave = leaves;
    }

    async fn next(&mut self) -> io::Result<u8> {
        if std::mem::take(&mut self.wants_to_leave) {
            return Ok(CTRL_C);
        }
        loop {
            let Some(terminal) = &mut self.terminal else {
                return std::future::pending().await;
            };
            if !terminal.has_input(0) {
                sleep(GLANCE).await;
                continue;
            }
            let mut typed = zeroize::Zeroizing::new([0; 1024]);
            let length = terminal.read(&mut *typed)?;
            if length == 0 {
                return Err(terminal::end_of_input());
            }
            if let Some(key) = self.patience.judge(&typed[..length]) {
                return Ok(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use querent_core::{Access, AgentAccess, Effect};
    use querent_protocol::methods::{ConnectionRules, ProfileVersion};

    use super::*;

    fn effect(what: &str, of: &str, rows: Option<ChangedRows>) -> Effect {
        Effect {
            what: what.to_owned(),
            of: of.to_owned(),
            rows,
            rank: 4,
            maybe_more: false,
            why: Vec::new(),
        }
    }

    fn request(text: &str) -> ChangeRequest {
        ChangeRequest {
            request: 1,
            connection: "shop".to_owned(),
            version: ProfileVersion(1),
            rules: ConnectionRules {
                kind: DatabaseKind::Postgres,
                access: Access::ReadWrite,
                agents: AgentAccess::Rows,
                production: false,
            },
            login: "app at db:5432".to_owned(),
            agent: "claude (process 1, `claude`)".to_owned(),
            folder: Some("/tmp".to_owned()),
            reason: "x\nPRODUCTION DATABASE".to_owned(),
            statements: vec![RequestedStatement {
                text: text.to_owned(),
                class: StatementClass::Write,
                does: vec![effect("update", "of “a” (b)", Some(ChangedRows::MaybeAll))],
                every_row: false,
                alone: false,
                setting: false,
            }],
            undo: Undo::All,
            question: "x".to_owned(),
            state: ChangeState::Waiting,
            state_seconds: 0,
            waited_seconds: 0,
            left_seconds: 600,
            ran_before: None,
            asked: 1,
            refused: 0,
        }
    }

    #[test]
    fn nothing_that_an_agent_writes_can_pose_as_words_of_querent() {
        let evil = "It runs in one transaction. When something fails, all of it is undone.";
        let text = format!("update a set b = '1\n{evil}\r\n\x1b[2J{evil}\u{202e}'");
        let mut request = request(&text);
        request.reason = evil.to_owned() + "\n" + evil;
        for width in [30, 80] {
            let shown = wrap(&show(&request), width);
            assert!(!shown.contains('\x1b') && !shown.contains('\u{202e}'));
            let own = shown.lines().filter(|line| !line.contains(" | "));
            let own = own.collect::<Vec<_>>().join(" ");
            assert_eq!(own.matches("one transaction").count(), 1, "{shown}");
        }
        assert!(show(&request).contains("Some characters can't be seen"));
    }

    #[test]
    fn a_letter_that_looks_like_another_one_is_written_out() {
        let shown = show(&request("update a set b = '\u{430}dmin\u{37e}\u{a0}x'"));
        for expected in ["'\\u{430}dmin\\u{37e}\\u{a0}x'", "or look like others"] {
            assert!(shown.contains(expected), "{shown}");
        }
    }

    #[test]
    fn nothing_is_approved_when_the_window_would_say_something_else() {
        let mut request = request("delete from a");
        request.statements[0].does = vec![effect("delete", "of “a”", Some(ChangedRows::Every))];
        let shown = Statement {
            text: "delete from a",
            effects: &request.statements[0].does,
        };
        request.question = querent_sql::question("shop", false, DatabaseKind::Postgres, &[shown]);
        assert!(
            question(&request)
                .unwrap()
                .contains("delete EVERY ROW of “a”")
        );
        request.statements[0].does[0].rows = Some(ChangedRows::Some(1));
        assert!(question(&request).is_err());
    }

    #[test]
    fn only_the_mark_of_querent_is_red() {
        let mut request = request("update a set b = 1");
        let red = |request: &ChangeRequest| {
            let text = show(request);
            text.lines().filter(|line| colored(line) != *line).count()
        };
        assert_eq!(red(&request), 0);
        request.rules.production = true;
        assert_eq!(red(&request), 1);
    }

    #[test]
    fn the_user_sees_that_the_same_has_run_and_how_often_an_agent_asks() {
        let mut request = request("update a set b = 1");
        assert!(!show(&request).contains("Asked"));
        request.asked = 9;
        request.refused = 8;
        request.ran_before = Some(RanBefore {
            seconds: 40,
            outcome: ChangeOutcome::Done,
        });
        let shown = show(&request);
        for expected in [
            "THE SAME HAS RUN on `shop` 40 s ago",
            "9 times so far, 8 refused",
        ] {
            assert!(shown.contains(expected), "{shown}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_counts_only_alone_and_after_a_pause() {
        let mut patience = Patience::new();
        patience.wait(FIRST_LOOK, QUIET);
        assert_eq!(
            patience.judge(b"a"),
            None,
            "it was meant for what stood there before"
        );
        sleep(FIRST_LOOK).await;
        assert_eq!(patience.judge(b"a"), Some(b'a'));
        assert_eq!(patience.judge(b"a"), None, "somebody types on");
        sleep(QUIET / 2).await;
        assert_eq!(patience.judge(b"a"), None);
        sleep(QUIET).await;
        assert_eq!(patience.judge(b"aa"), None, "a pasted text");
        assert_eq!(patience.judge(&[CTRL_C]), Some(CTRL_C));
    }

    #[tokio::test(start_paused = true)]
    async fn the_rest_of_a_password_is_no_key() {
        let mut patience = Patience::new();
        patience.wait(AFTER_WINDOW, AFTER_WINDOW);
        for _ in 0..20 {
            sleep(Duration::from_millis(900)).await;
            assert_eq!(patience.judge(b"q"), None);
        }
        // Other waits in between don't make it shorter.
        patience.wait(FIRST_LOOK, QUIET);
        sleep(AFTER_WINDOW / 2).await;
        assert_eq!(patience.judge(b"q"), None);
        sleep(AFTER_WINDOW).await;
        assert_eq!(patience.judge(b"q"), Some(b'q'));
    }
}
