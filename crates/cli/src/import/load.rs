//! The second reading of the file: its rows go into the database, all or none.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use futures_util::FutureExt;
use querent_core::{Error, ErrorKind};
use querent_protocol::{
    Client, ClientError, Pending,
    methods::{
        Import, ImportEnd, ImportEndParams, ImportFailure, ImportLeft, ImportParams, ImportRows,
        ImportRowsParams, ImportRowsResult,
    },
};
use querent_sql::{Dialect, fit::Reading};
use tokio::time::{Instant as Moment, MissedTickBehavior, interval, interval_at, timeout};

use super::{
    Failure,
    look::{Look, fit_row, percent},
    plan::Plan,
    rows::Rows,
};
use crate::{
    export::{Stop, number, progress_line, rows as count_rows, seconds},
    run::{describe, print_notices},
    terminal::{self, printable, quoted},
};

/// Of one request.
const MOST_ROWS: usize = 5_000;
const ENOUGH: usize = 1024 * 1024;
/// Requests on their way, so that the database doesn't wait for the file.
const AHEAD: usize = 2;
/// A table that is free is locked long before.
const QUIET: Duration = Duration::from_secs(1);
/// A database that listens ends a statement long before. Oracle often doesn't while it waits.
pub const REACTS: Duration = Duration::from_secs(1);
const CANCELLED: &str = "cancelled. Nothing was imported.";

/// The rows on their way into the database.
pub struct Load<'a> {
    pub client: &'a Client,
    pub plan: &'a Plan,
    pub reading: &'a Reading,
    pub look: &'a Look,
    pub started: Instant,
    pub is_shown: bool,
    /// `line` or `row`.
    pub unit: &'static str,
}

/// Some rows that were sent, for as long as nobody knows whether the database has taken them.
struct Sent {
    /// The number of the first one.
    first: u64,
    /// Of each row, in the file.
    lines: Vec<u64>,
    rows: Vec<Vec<Option<String>>>,
    answer: Pending<ImportRows>,
}

impl Load<'_> {
    /// Waits until the table is free, and leads to the number of the import.
    pub async fn begin(&self, params: ImportParams, stop: &mut Stop) -> Result<u64, Failure> {
        let begun = self.client.request::<Import>(params);
        let mut begun = begun.map_err(|error| not_kept(error, self.plan))?;
        let mut ticks = interval_at(Moment::now() + QUIET, Duration::from_millis(100));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let begun = loop {
            tokio::select! {
                begun = &mut begun => break begun,
                () = stop.wait() => {
                    return Err(self.leave(&mut begun).await);
                }
                _ = ticks.tick(), if self.is_shown => self.show_waiting(),
            }
        };
        match begun {
            Ok(begun) => Ok(begun.import),
            // Nobody has sent a row yet.
            Err(ClientError::Closed) => Err("the engine has ended. Nothing was imported".into()),
            Err(error) => Err(self.not_begun(error)),
        }
    }

    pub async fn run(&self, import: u64, rows: &mut Rows, stop: &mut Stop) -> Result<(), Failure> {
        rows.again()?;
        let mut sent: VecDeque<Sent> = VecDeque::new();
        let mut count = 0;
        let mut taken = 0;
        let mut is_over = false;
        let mut shown = Instant::now();
        while !is_over || !sent.is_empty() {
            while !is_over && sent.len() < AHEAD {
                match self.next(import, rows, count)? {
                    Some(batch) => {
                        count += batch.lines.len() as u64;
                        sent.push_back(batch);
                    }
                    None => is_over = true,
                }
            }
            let Some(mut batch) = sent.pop_front() else {
                break;
            };
            let answer = self.wait(&mut batch.answer, taken, stop).await;
            let (answer, is_cancelled) = answer.map_err(|error| not_kept(error, self.plan))?;
            if let Some(failure) = answer.failure {
                return Err(self.failed(&failure, Some(&batch)));
            }
            if is_cancelled {
                return Err(CANCELLED.into());
            }
            taken = answer.rows;
            if self.is_shown && shown.elapsed() > Duration::from_millis(100) {
                shown = Instant::now();
                self.show(taken);
            }
        }
        // Whoever pressed Ctrl-C a moment ago doesn't want them.
        if stop.wait().now_or_never().is_some() {
            return Err(CANCELLED.into());
        }
        // Somebody can have saved the file again while the question was open.
        if count != self.look.rows || rows.mark() != self.look.mark {
            return Err(
                "the file has changed since it was checked, so nothing was imported. Try again"
                    .into(),
            );
        }
        if self.is_shown {
            progress_line("Keeping the rows…");
        }
        // From here on nothing can be stopped: nobody would know what became of it.
        let end = ImportEndParams {
            import,
            rows: count,
        };
        let sent = self.client.request::<ImportEnd>(end);
        let done = sent
            .map_err(|error| not_kept(error, self.plan))?
            .await
            .map_err(|error| {
                let reason = match error {
                    ClientError::Closed => "the engine ended while it kept the rows".to_owned(),
                    error => error.to_string(),
                };
                format!("{reason}. {}", self.unknown())
            })?;
        if self.is_shown {
            progress_line("");
        }
        print_notices(&done.notices);
        match done.failure {
            Some(failure) => Err(self.failed(&failure, None)),
            None => Ok(()),
        }
    }

    async fn leave(&self, begun: &mut Pending<Import>) -> Failure {
        begun.cancel();
        let answer = match timeout(REACTS, &mut *begun).await {
            Ok(answer) => answer,
            // There is nothing yet that could stay, and the engine takes care of the connection.
            Err(_) if self.plan.create.is_none() => return CANCELLED.into(),
            Err(_) => {
                self.show_cancelling();
                begun.await
            }
        };
        match answer {
            Err(error) if !is_cancelled(&error) => self.not_begun(error),
            // It can have been faster, and must not go on all the same.
            _ => CANCELLED.into(),
        }
    }

    fn show_cancelling(&self) {
        if self.is_shown {
            progress_line(
                "Cancelling. The database has 30 s to react, then its connection is given up.",
            );
        }
    }

    /// What has no code comes from Querent itself.
    fn not_begun(&self, error: ClientError) -> Failure {
        let own = match &error {
            ClientError::Rpc(error) => error.database_error().filter(|error| error.code.is_none()),
            _ => None,
        };
        let Some(own) = own.filter(|error| error.kind != ErrorKind::Lost) else {
            return describe(error, self.plan.create.as_deref().unwrap_or_default());
        };
        let hint = own.hint.map_or(String::new(), |hint| format!(". {hint}"));
        format!("{}{hint}", own.message).into()
    }

    fn unknown(&self) -> String {
        format!(
            "Nobody knows whether they are in the table: all {} are, or none. Look there before you \
             import them again",
            count_rows(self.look.rows)
        )
    }

    /// Reads and sends some rows. Nothing at the end of the file.
    fn next(&self, import: u64, rows: &mut Rows, first: u64) -> Result<Option<Sent>, Failure> {
        let (mut lines, mut batch) = (Vec::new(), Vec::new());
        let mut length = 0;
        while batch.len() < MOST_ROWS && length < ENOUGH {
            let Some(record) = rows.next()? else {
                break;
            };
            let mut problem = None;
            let row = fit_row(
                &record,
                self.plan,
                self.reading,
                |_, _| {},
                |_, _| {},
                |target, _, text| {
                    problem.get_or_insert(format!(
                        "{} {}, {}: {text}",
                        self.unit,
                        record.line,
                        quoted(&target.given_name)
                    ));
                },
            );
            if let Some(problem) = problem {
                return Err(format!(
                    "the file has changed since it was checked, so nothing was imported: {problem}"
                )
                .into());
            }
            length += row.iter().flatten().map(String::len).sum::<usize>() + 4 * row.len();
            lines.push(record.line);
            batch.push(row);
        }
        if batch.is_empty() {
            return Ok(None);
        }
        let params = ImportRowsParams {
            import,
            rows: batch.clone(),
        };
        Ok(Some(Sent {
            first,
            lines,
            rows: batch,
            answer: self
                .client
                .request::<ImportRows>(params)
                .map_err(|error| not_kept(error, self.plan))?,
        }))
    }

    /// The answer, and whether somebody has cancelled. The answer can have been faster then.
    async fn wait(
        &self,
        answer: &mut Pending<ImportRows>,
        taken: u64,
        stop: &mut Stop,
    ) -> Result<(ImportRowsResult, bool), ClientError> {
        let mut ticks = interval(Duration::from_millis(100));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                answer = &mut *answer => return Ok((answer?, false)),
                () = stop.wait() => {
                    answer.cancel();
                    if let Ok(answer) = timeout(REACTS, &mut *answer).await {
                        return Ok((answer?, true));
                    }
                    self.show_cancelling();
                    return Ok((answer.await?, true));
                }
                _ = ticks.tick(), if self.is_shown => self.show(taken),
            }
        }
    }

    fn show_waiting(&self) {
        let what = match self.plan.create {
            None => "Waiting for the table, which somebody else is using",
            Some(_) => "Making the table",
        };
        let waited = seconds(self.started.elapsed());
        progress_line(&format!("{what}, {waited}. Ctrl-C leaves."));
    }

    fn show(&self, taken: u64) {
        let all = self.look.rows;
        progress_line(&format!(
            "{} of {}, {}%, {}",
            number(taken),
            count_rows(all),
            percent(taken, all),
            seconds(self.started.elapsed())
        ));
    }

    /// With the place in the file. `sent` are the rows that it is about.
    fn failed(&self, failure: &ImportFailure, sent: Option<&Sent>) -> Failure {
        if self.is_shown {
            progress_line("");
        }
        let left = match failure.left {
            ImportLeft::Nothing => "Nothing was imported.".to_owned(),
            ImportLeft::EmptyTable => {
                "Nothing was imported, but the new table is there, without rows.".to_owned()
            }
            ImportLeft::Something => {
                "The rows were taken back, but the database says that it couldn't undo everything. A \
                 trigger may have written into a table without transactions."
                    .to_owned()
            }
            ImportLeft::Unknown => format!("{}.", self.unknown()),
        };
        if failure.error.kind == ErrorKind::Cancelled {
            return format!("cancelled. {left}").into();
        }
        let place = failure.row.zip(sent).and_then(|(row, sent)| {
            let at = usize::try_from(row.checked_sub(sent.first)?).ok()?;
            Some((*sent.lines.get(at)?, sent.rows.get(at)?))
        });
        let said = terminal::set_apart(&words(&failure.error));
        let left = match taken_already(&failure.error, self.plan) {
            Some(way) => format!("{left}\n{way}"),
            None => left,
        };
        let unit = self.unit;
        // It is Querent that has given up.
        if failure.error.kind == ErrorKind::Timeout && failure.error.code.is_none() {
            return format!("{}. {left}", failure.error.message).into();
        }
        let Some((line, row)) = place else {
            return format!("the database refuses the rows:\n{said}\n{left}").into();
        };
        let known = failure.column.as_ref().and_then(|name| {
            let mut targets = self.plan.targets.iter().enumerate();
            targets.find(|(_, target)| target.column.name == *name)
        });
        let shown = |value: &Option<String>| match value {
            None => "null".to_owned(),
            Some(text) => {
                let short: String = text.chars().take(60).collect();
                quoted(
                    &(if short.len() < text.len() {
                        short + "…"
                    } else {
                        short
                    }),
                )
            }
        };
        let place = match known {
            Some((at, target)) => {
                format!(
                    "{unit} {line}, {}: {}",
                    quoted(&target.given_name),
                    shown(&row[at])
                )
            }
            // The whole row then, as far as it is of use.
            None => {
                let values = self.plan.targets.iter().zip(row).take(6);
                let values: Vec<String> = values
                    .map(|(target, value)| {
                        format!("{} = {}", printable(&target.given_name), shown(value))
                    })
                    .collect();
                format!("{unit} {line} ({})", values.join(", "))
            }
        };
        format!("the database refuses {place}\n{said}\n{left}").into()
    }
}

/// Whether nothing is left of it. Otherwise a hint says what is.
fn is_cancelled(error: &ClientError) -> bool {
    let ClientError::Rpc(error) = error else {
        return false;
    };
    let said = error.database_error();
    said.is_some_and(|error| error.kind == ErrorKind::Cancelled && error.hint.is_none())
}

/// The way on when a row with the same key is there already.
fn taken_already(error: &Error, plan: &Plan) -> Option<String> {
    let code = error.code.as_deref().unwrap_or_default();
    let is_taken = match plan.dialect {
        Dialect::Postgres => code == "23505",
        Dialect::Mysql => code == "1062",
        Dialect::Oracle => code == "ORA-00001",
        Dialect::Sqlite => {
            code == "SQLITE_CONSTRAINT" && error.message.to_lowercase().contains("unique")
        }
    };
    let statement = match plan.dialect {
        Dialect::Postgres | Dialect::Sqlite => "insert into … select … on conflict",
        Dialect::Mysql => "insert into … select … on duplicate key update",
        Dialect::Oracle => "merge into … using …",
    };
    is_taken.then(|| {
        format!(
            "This is the first such row, and there can be more. To leave them out or to change the \
             rows that are there, import the file into a table of its own with --create, and then \
             run `{statement}` from there into {}.",
            printable(&plan.written())
        )
    })
}

fn words(error: &Error) -> String {
    let mut text = error.message.clone();
    if let Some(code) = &error.code {
        text += &format!(" ({code})");
    }
    for (name, more) in [("Detail", &error.detail), ("Hint", &error.hint)] {
        if let Some(more) = more {
            text += &format!("\n{name}: {more}");
        }
    }
    text
}

/// For an end before anybody has asked to keep the rows.
fn not_kept(error: ClientError, plan: &Plan) -> Failure {
    let reason = match error {
        ClientError::Closed => "the engine has ended".to_owned(),
        error => error.to_string(),
    };
    let left = if plan.create.is_some() && matches!(plan.dialect, Dialect::Mysql | Dialect::Oracle)
    {
        "No row was imported, but the new table can be there"
    } else {
        "Nothing was imported"
    };
    format!("{reason}. {left}").into()
}
