//! `querent approve`: shows the user what AI agents want to change, and takes a key for each
//! request. The engine asks for the proof that a person is there, because an agent can press keys
//! in many terminals, but can't answer the window of the system.

use std::{
    io::{self, Read},
    time::Duration,
};

use querent_core::{DatabaseKind, StatementClass};
use querent_protocol::{
    Client, ClientError, RpcError, code,
    methods::{
        ApproveChange, ApproveChangeParams, ChangeOutcome, ChangeRequest, ChangeRequests,
        ChangeRequestsParams, ChangeResult, ChangeStatement, Empty, RefuseChange,
        RefuseChangeParams, TryApproval, Undo,
    },
};
use tokio::{
    sync::broadcast::{Receiver, error::RecvError},
    time::{Instant, sleep},
};

use crate::{
    Failure, caller,
    client::{self, block_on},
    explain,
    hidden::Hidden,
    run::{describe, error_text, print_notices},
    terminal::{self, columns, note, note_wrapped, printable, rows, set_apart, wrap, write_as_is},
};

/// Waits for requests, shows each one completely, and asks. Leave it open in a terminal of its own
/// while an agent works.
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
const GLANCE: Duration = Duration::from_millis(30);

pub fn run(args: Args) -> Result<(), Failure> {
    caller::refuse_agents("approve")?;
    if !terminal::can_ask() {
        return Err("run `querent approve` in a terminal, where you can press keys".into());
    }
    block_on(async {
        let client = client::connect().await?;
        if args.try_out {
            return try_out(&client).await;
        }
        watch(&client).await
    })?
}

async fn try_out(client: &Client) -> Result<(), Failure> {
    note_wrapped(
        "In a moment this computer asks for Touch ID or your password, in a window of its own. It \
         has to say that querent is trying to show you this window once. If it says anything \
         else, cancel it.",
    );
    let tried = client.request::<TryApproval>(Empty {})?.await?;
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
    loop {
        let found = list(client).await?;
        let Some(request) = found.first() else {
            if !is_waiting {
                note!("Waiting for requests of AI agents. q or Ctrl-C leaves.");
                is_waiting = true;
            }
            tokio::select! {
                news = next(&mut news) => news?,
                key = keys.next() => if matches!(key?, b'q' | CTRL_C | CTRL_D) {
                    return Ok(());
                },
            }
            continue;
        };
        if is_waiting {
            // For somebody who is looking at another window.
            write_as_is("\x07");
        }
        is_waiting = false;
        if let Next::Leave = decide(client, &mut keys, &mut news, request).await? {
            note!("The request stays open for {}.", time(request.left_seconds));
            return Ok(());
        }
    }
}

async fn list(client: &Client) -> Result<Vec<ChangeRequest>, Failure> {
    let params = ChangeRequestsParams { watch: true };
    let found = client.request::<ChangeRequests>(params)?.await?;
    match found.problem {
        Some(problem) => Err(format!("nothing can be approved with this engine: {problem}").into()),
        None => Ok(found.requests),
    }
}

/// Returns when the engine says that something has changed.
async fn next(news: &mut Receiver<String>) -> Result<(), Failure> {
    match news.recv().await {
        // Any of them is a reason to look.
        Ok(_) | Err(RecvError::Lagged(_)) => Ok(()),
        Err(RecvError::Closed) => {
            Err("the engine has ended, and with it all requests that were open".into())
        }
    }
}

async fn decide(
    client: &Client,
    keys: &mut Keys,
    news: &mut Receiver<String>,
    request: &ChangeRequest,
) -> Result<Next, Failure> {
    let text = wrap(&show(request), columns());
    let lines: Vec<&str> = text.split('\n').collect();
    // One row for the question.
    let page = rows().map_or(usize::MAX, |rows| rows.saturating_sub(2).max(5));
    let mut shown = 0;
    let has_plan = !matches!(request.rules.kind, DatabaseKind::Redis | DatabaseKind::Demo);
    loop {
        // Nobody can agree to something that hasn't been on the screen.
        if shown < lines.len() {
            let end = lines.len().min(shown.saturating_add(page));
            for line in &lines[shown..end] {
                note!("{}", colored(line));
            }
            shown = end;
        }
        let is_complete = shown == lines.len();
        let question = match (is_complete, has_plan) {
            (true, true) => "a approve   n refuse   p show the plan   q leave".to_owned(),
            (true, false) => "a approve   n refuse   q leave".to_owned(),
            (false, _) => format!(
                "Line {shown} of {}. Space for the rest   n refuse   q leave",
                lines.len()
            ),
        };
        write_as_is(&question);
        keys.start_over();
        let key = loop {
            tokio::select! {
                key = keys.next() => break Some(key?),
                changed = next(news) => {
                    changed?;
                    let found = list(client).await?;
                    if !found.iter().any(|one| one.request == request.request) {
                        break None;
                    }
                }
            }
        };
        write_as_is("\r\x1b[K");
        match key {
            None => {
                note!("This request isn't open any more. Nothing of it was run from here.\n");
                return Ok(Next::Another);
            }
            Some(b' ') if !is_complete => {}
            Some(b'a') if is_complete => {
                if approve(client, keys, request).await? {
                    return Ok(Next::Another);
                }
            }
            Some(b'p') if is_complete && has_plan => {
                // The plan can ask a question of its own.
                keys.pause();
                plans(request).await;
                *keys = Keys::new()?;
            }
            Some(b'n') => {
                let params = RefuseChangeParams {
                    request: request.request,
                };
                match client.request::<RefuseChange>(params)?.await {
                    Ok(_) => note!("Refused. Nothing was run, and the agent knows it.\n"),
                    Err(ClientError::Rpc(error)) => say_error(&error),
                    Err(error) => return Err(error.into()),
                }
                return Ok(Next::Another);
            }
            Some(b'q' | CTRL_C | CTRL_D) => return Ok(Next::Leave),
            Some(_) => {}
        }
    }
}

/// False when the request still waits.
async fn approve(
    client: &Client,
    keys: &mut Keys,
    request: &ChangeRequest,
) -> Result<bool, Failure> {
    note_wrapped(
        "Now this computer asks for Touch ID or your password, in a window of its own. Querent \
         never sees the password. The window has to say this, or cancel it:",
    );
    note_wrapped(&set_apart(&format!(
        "querent is trying to {}",
        request.question
    )));
    // What was on the screen, not what the engine has now.
    let params = ApproveChangeParams {
        request: request.request,
        connection: request.connection.clone(),
        version: request.version,
        statements: request.statements.iter().map(|s| s.text.clone()).collect(),
    };
    let mut answer = client.request::<ApproveChange>(params)?;
    let answer = loop {
        tokio::select! {
            answer = &mut answer => break answer,
            key = keys.next() => if key? == CTRL_C {
                note!("Stopping it.");
                answer.cancel();
                break answer.await;
            },
        }
    };
    match answer {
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
        if statement.class != StatementClass::Write {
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
    lines.push(format!("  Open for {}", time(request.left_seconds)));
    lines.push(String::new());
    lines.push("The reason, in the words of the agent:".to_owned());
    lines.push(set_apart(&request.reason));
    let mut has_hidden = false;
    for (number, statement) in request.statements.iter().enumerate() {
        lines.push(String::new());
        lines.push(heading(statement, number + 1, count));
        let text = with_visible_ends(&statement.text);
        has_hidden |= terminal::printable_lines(&text) != text;
        for (number, line) in text.split('\n').enumerate() {
            lines.push(format!("{:>4} | {}", number + 1, printable(line)));
        }
    }
    lines.push(String::new());
    if has_hidden {
        lines.push(
            "Some characters can't be seen. They are written like \\u{200b} or \\t here, and run as \
             they are."
                .to_owned(),
        );
    }
    lines.push(undo(request.undo, request.rules.kind, count).to_owned());
    lines.push("Triggers and functions can do more than the text of a statement says.".to_owned());
    lines.push(String::new());
    lines.join("\n")
}

/// Tabs in front of a line and the line ends of Windows are no secret, and would only be noise.
fn with_visible_ends(text: &str) -> String {
    let lines = text.split('\n').map(|line| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let rest = line.trim_start_matches('\t');
        "    ".repeat(line.len() - rest.len()) + rest
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn heading(statement: &ChangeStatement, number: usize, count: usize) -> String {
    let mut facts = vec![
        match statement.class {
            StatementClass::Schema => "changes the schema",
            StatementClass::Write => "changes rows",
            _ => "Querent can't tell what it does",
        }
        .to_owned(),
    ];
    if statement.every_row {
        facts.push("EVERY ROW of a table".to_owned());
    }
    if let Some(rows) = statement.estimate {
        let rows = match rows {
            1 => "1 row".to_owned(),
            rows => format!("{rows} rows"),
        };
        facts.push(format!("the plan expects about {rows}"));
    }
    let what = match count {
        1 => "The statement".to_owned(),
        _ => format!("Statement {number} of {count}"),
    };
    format!("{what}: {}", facts.join(", "))
}

fn undo(undo: Undo, kind: DatabaseKind, count: usize) -> &'static str {
    match (undo, kind) {
        (Undo::Nothing, _) if count == 1 => "Redis can't undo a command.",
        (Undo::Nothing, _) => {
            "Redis undoes nothing: when one command fails, what the others did stays."
        }
        (Undo::Partly, _) => {
            "CAN'T BE UNDONE COMPLETELY: a statement of this kind saves by itself, together with \
             everything before it, also when a later one fails."
        }
        (Undo::All, DatabaseKind::Mysql) => {
            "It runs in one transaction. When something fails, all of it is undone, except in \
             tables without transactions, such as those of MyISAM."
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

/// Single keys, while the terminal doesn't show what is typed.
struct Keys {
    /// `None` while something else reads from the terminal.
    terminal: Option<Hidden>,
    /// A key counts after this.
    quiet_until: Instant,
}

impl Keys {
    fn new() -> io::Result<Self> {
        Ok(Self {
            terminal: Some(Hidden::for_editing()?),
            quiet_until: Instant::now(),
        })
    }

    fn pause(&mut self) {
        self.terminal = None;
    }

    /// Something new is on the screen.
    fn start_over(&mut self) {
        self.quiet_until = self.quiet_until.max(Instant::now() + FIRST_LOOK);
    }

    /// Waits for a key that somebody has pressed on purpose. Ctrl-C always is.
    async fn next(&mut self) -> io::Result<u8> {
        loop {
            let Some(terminal) = &mut self.terminal else {
                return std::future::pending().await;
            };
            if !terminal.has_input(0) {
                sleep(GLANCE).await;
                continue;
            }
            // An arrow key and a pasted text come as several bytes at once.
            let mut typed = [0; 1024];
            let length = terminal.read(&mut typed)?;
            let is_quiet = Instant::now() >= self.quiet_until;
            self.quiet_until = self.quiet_until.max(Instant::now() + QUIET);
            match typed[..length] {
                [] => return Err(terminal::end_of_input()),
                [CTRL_C] => return Ok(CTRL_C),
                [key] if is_quiet => return Ok(key),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use querent_core::{Access, AgentAccess};
    use querent_protocol::methods::{ConnectionRules, ProfileVersion};

    use super::*;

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
            statements: vec![ChangeStatement {
                text: text.to_owned(),
                class: StatementClass::Write,
                every_row: false,
                estimate: Some(1),
            }],
            undo: Undo::All,
            question: "x".to_owned(),
            waited_seconds: 0,
            left_seconds: 600,
        }
    }

    #[test]
    fn nothing_that_an_agent_writes_can_pose_as_words_of_querent() {
        let evil = "It runs in one transaction. When something fails, all of it is undone.";
        let text = format!("update a set b = 1\n{evil}\r\n\x1b[2J{evil}\u{202e}");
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
}
