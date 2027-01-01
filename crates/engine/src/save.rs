//! Saves changes of rows: all of them or none.
//!
//! What a result shows is only a text, and it can be old. So before anything is written, each row
//! is read again by its key and locked, and has to look exactly as it did on the screen. Then each
//! statement has to change one row and no other. Otherwise everything is undone. At the end the
//! rows are read once more, because defaults, triggers and the type of a column have a say in what
//! is stored.
//!
//! "Not saved" is only said when it is certain: no `commit` was sent, or the database has refused
//! it.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use querent_core::{
    Cell, ChangeProblem, DatabaseKind, Error, ErrorKind, Limits, Notice, Row, Session as Database,
    Theirs, TransactionState,
};
use querent_protocol::methods::SaveOutcome;
use querent_sql::{After, Plan, Step};
use tokio_util::sync::CancellationToken;

use crate::{
    results::{Collector, StoredResult},
    same::is_same_value,
    session::{Ended, run},
};

/// Rows that are read with one statement.
const AT_ONCE: usize = 50;
/// More than the statement can find, unless something is wrong.
const MOST_ROWS: usize = 1_000;
const MOST_NOTES: usize = 5;
const LONGEST_THEIRS: usize = 1_000;
const SAVEPOINT: &str = "savepoint querent_rows";
/// A table that can't undo changes was changed, by a trigger for example.
const NOT_UNDONE: &str = "1196";
/// Without the strict mode, MySQL stores something else than it was given, and only warns.
const LOSSES: [&str; 8] = [
    "1048", "1264", "1265", "1292", "1364", "1366", "1406", "1411",
];

pub struct Order {
    pub plan: Plan,
    pub kind: DatabaseKind,
    pub result: Arc<StoredResult>,
    /// The user has agreed to whatever the settings of this session make of the values.
    pub any_settings: bool,
}

pub struct Saved {
    pub outcome: SaveOutcome,
    pub problems: Vec<ChangeProblem>,
    pub error: Option<Error>,
    /// The result as it is now, if anything in it is different.
    pub result: Option<StoredResult>,
    pub incomplete: bool,
    pub notes: Vec<String>,
    pub notices: Vec<Notice>,
    pub transaction: TransactionState,
    pub usable: bool,
}

/// Why nothing is saved.
enum Failure {
    Problems(Vec<ChangeProblem>),
    Error(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

/// Where a row is after its statement.
enum Found {
    Nowhere,
    /// This condition finds it.
    Where(String),
    /// The statement has returned it, with the columns of the table.
    Here(Row),
}

struct Answer {
    rows: Vec<Row>,
    affected: Option<u64>,
    notices: Vec<Notice>,
}

struct Saving<'a> {
    database: &'a mut dyn Database,
    order: &'a Order,
    cancel: &'a CancellationToken,
    /// It has ignored a request to cancel, so the connection has to go.
    given_up: bool,
    notices: Vec<Notice>,
    /// There is something to take back.
    has_begun: bool,
    /// Rows of the result as they were in the database before, and as they are after the changes.
    fresh: HashMap<usize, Row>,
    changed: HashMap<usize, Row>,
    new: Vec<Row>,
    /// A row wasn't there any more after it was written.
    vanished: HashSet<usize>,
    incomplete: bool,
    notes: Vec<String>,
}

pub async fn save(database: &mut dyn Database, order: &Order, cancel: &CancellationToken) -> Saved {
    let before = database.transaction();
    let mut saving = Saving {
        database,
        order,
        cancel,
        given_up: false,
        notices: Vec::new(),
        has_begun: false,
        fresh: HashMap::new(),
        changed: HashMap::new(),
        new: Vec::new(),
        vanished: HashSet::new(),
        incomplete: false,
        notes: Vec::new(),
    };
    let (outcome, failure) = match before {
        TransactionState::Failed => {
            let message = "the transaction has failed, and the database accepts nothing before it \
                           is rolled back";
            let error = Error::new(ErrorKind::Statement, message);
            (SaveOutcome::NotSaved, Some(Failure::Error(error)))
        }
        TransactionState::Idle => saving.in_own_transaction().await,
        TransactionState::Open => saving.in_open_transaction().await,
    };
    let (problems, error) = match failure {
        None => (Vec::new(), None),
        Some(Failure::Problems(problems)) => (problems, None),
        // What a driver says about its last statement isn't true for the whole.
        Some(Failure::Error(error))
            if outcome == SaveOutcome::NotSaved && error.kind == ErrorKind::Lost =>
        {
            let message = "the connection to the database broke before anything was kept";
            (Vec::new(), Some(Error::new(ErrorKind::Lost, message)))
        }
        Some(Failure::Error(error)) => (Vec::new(), Some(error)),
    };
    let is_done = matches!(outcome, SaveOutcome::Saved | SaveOutcome::Open);
    let usable = saving.is_usable();
    Saved {
        outcome,
        problems,
        error,
        result: saving.result(outcome),
        incomplete: is_done && saving.is_incomplete(),
        transaction: if usable {
            saving.database.transaction()
        } else {
            TransactionState::Idle
        },
        notes: saving.notes,
        notices: saving.notices,
        usable,
    }
}

impl Saving<'_> {
    fn is_usable(&self) -> bool {
        !self.given_up && !self.database.is_lost()
    }

    async fn run(&mut self, text: &str, cancel: &CancellationToken) -> Result<Answer, Error> {
        let limits = Limits {
            rows: MOST_ROWS,
            // Longer values have to be cut at the same place, or they would look different.
            cell: self.order.result.cell,
            time: None,
            may_write: true,
        };
        let mut collector = Collector::default();
        match run(self.database, text, limits, cancel, &mut collector).await {
            Ended::Normally(result) => {
                let notices = collector.take_notices();
                let summary = result?;
                Ok(Answer {
                    rows: collector.rows,
                    affected: summary.affected,
                    notices,
                })
            }
            Ended::GivenUp | Ended::NotUndone => {
                self.given_up = true;
                Err(Error::new(
                    ErrorKind::Lost,
                    "the database did not react to cancelling, so its connection was dropped",
                ))
            }
        }
    }

    async fn ask(&mut self, text: &str) -> Result<Answer, Error> {
        self.run(text, &self.cancel.clone()).await
    }

    /// For what has to happen whatever the user has cancelled.
    async fn insist(&mut self, text: &str) -> Result<Answer, Error> {
        self.run(text, &CancellationToken::new()).await
    }

    async fn in_own_transaction(&mut self) -> (SaveOutcome, Option<Failure>) {
        let begin = match self.order.kind {
            DatabaseKind::Mysql => "start transaction",
            // The usual one takes no lock before the first change.
            DatabaseKind::Sqlite => "begin immediate",
            DatabaseKind::Oracle => "set transaction read write",
            _ => "begin",
        };
        if let Err(failure) = self.work(begin).await {
            return (self.undo().await, Some(failure));
        }
        // A request to cancel comes too late from here on. Nobody could tell what it has done.
        match self.insist("commit").await {
            Ok(answer) => {
                self.notices.extend(answer.notices);
                (SaveOutcome::Saved, None)
            }
            Err(error) if !self.is_usable() => (SaveOutcome::Unknown, Some(error.into())),
            Err(error) => (self.undo().await, Some(error.into())),
        }
    }

    async fn in_open_transaction(&mut self) -> (SaveOutcome, Option<Failure>) {
        if let Err(failure) = self.work(SAVEPOINT).await {
            let outcome = if self.has_begun {
                self.undo_part().await
            } else {
                SaveOutcome::NotSaved
            };
            return (outcome, Some(failure));
        }
        let Some(error) = self.release().await else {
            return (SaveOutcome::Open, None);
        };
        // The savepoint alone would do no harm, but its transaction can be gone with it.
        if self.is_usable() && self.database.transaction() == TransactionState::Open {
            return (SaveOutcome::Open, None);
        }
        (self.undo_part().await, Some(error.into()))
    }

    async fn release(&mut self) -> Option<Error> {
        if self.order.kind == DatabaseKind::Oracle {
            return None;
        }
        self.insist("release savepoint querent_rows").await.err()
    }

    /// Everything up to the `commit`.
    async fn work(&mut self, begin: &str) -> Result<(), Failure> {
        self.look_first().await?;
        // It takes no time, and cancelling it would make the transaction of the user fail.
        self.insist(begin).await?;
        self.has_begun = true;
        if self.database.transaction() != TransactionState::Open {
            // Each change would be kept at once.
            let message = "the database has begun no transaction, so nothing was changed";
            return Err(Error::new(ErrorKind::Internal, message).into());
        }
        self.compare().await?;
        let after = self.write().await?;
        self.read_again(after).await?;
        if self.cancel.is_cancelled() {
            return Err(Error::new(ErrorKind::Cancelled, "cancelled").into());
        }
        Ok(())
    }

    async fn look_first(&mut self) -> Result<(), Error> {
        let Some(question) = &self.order.plan.look_first else {
            return Ok(());
        };
        let answer = self.ask(question).await?;
        let row = answer.rows.first();
        let value = |at: usize| row.and_then(|row| row.get(at)).and_then(Cell::as_str);
        let refuse = |message: &str| Err(Error::new(ErrorKind::Unsupported, message));
        if value(1) != Some("YES") {
            return refuse(
                "this table can't undo changes (its engine, such as MyISAM, has no transactions), \
                 so Querent couldn't take back a change that goes wrong. Use an `update`",
            );
        }
        let has_backslash = self
            .order
            .plan
            .steps
            .iter()
            .any(|step| step.text.contains('\\'));
        if has_backslash && value(0).is_none_or(|mode| mode.contains("NO_BACKSLASH_ESCAPES")) {
            return refuse(
                "this session has `NO_BACKSLASH_ESCAPES` in its `sql_mode`, with which a text that \
                 contains a backslash can't be saved here",
            );
        }
        Ok(())
    }

    /// Reads and locks each row that will change, and makes sure that it is as the user has seen
    /// it.
    async fn compare(&mut self) -> Result<(), Failure> {
        let order = self.order;
        let plan = &order.plan;
        let steps: Vec<(&Step, &str, usize)> = plan
            .steps
            .iter()
            .filter_map(|step| Some((step, step.before.as_deref()?, step.row?)))
            .collect();
        let mut problems = Vec::new();
        for steps in steps.chunks(AT_ONCE) {
            let conditions: Vec<&str> = steps.iter().map(|(_, before, _)| *before).collect();
            let found = self.ask(&plan.reading(&conditions, true)).await?.rows;
            for (step, _, at) in steps {
                let problem = |column, message: &str| ChangeProblem {
                    change: step.change,
                    column,
                    message: message.to_owned(),
                    ..ChangeProblem::default()
                };
                let Some(old) = order.result.rows(*at, 1).first() else {
                    problems.push(problem(None, "the engine doesn't have this row any more"));
                    continue;
                };
                let mut same = found.iter().filter(|new| self.is_same_key(old, new));
                let Some(new) = same.next() else {
                    problems.push(ChangeProblem {
                        gone: true,
                        ..problem(None, "this row isn't in the table any more")
                    });
                    continue;
                };
                if same.next().is_some() {
                    problems.push(problem(
                        None,
                        "the table has more than one row with this key",
                    ));
                    continue;
                }
                let new = self.whole_row(Some(old), new);
                let changed: Vec<usize> = step
                    .compared
                    .iter()
                    .copied()
                    .filter(|column| old.get(*column) != new.get(*column))
                    .collect();
                if let Some(first) = changed.first() {
                    let texts: Vec<String> = changed
                        .iter()
                        .map(|column| self.difference(*column, old, &new))
                        .collect();
                    let theirs = changed.iter().map(|column| Theirs {
                        column: *column,
                        value: new.get(*column).map_or(Cell::Null, beginning),
                    });
                    problems.push(ChangeProblem {
                        theirs: theirs.collect(),
                        ..problem(Some(*first), &texts.join(", and "))
                    });
                }
                self.fresh.insert(*at, new);
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(Failure::Problems(problems))
        }
    }

    fn difference(&self, column: usize, old: &Row, new: &Row) -> String {
        let name = &self.order.result.columns[column].name;
        let show = |row: &Row| row.get(column).map_or_else(String::new, shown);
        format!(
            "`{name}` is {} in the database now, not {}",
            show(new),
            show(old)
        )
    }

    /// `new` has only the columns of the table.
    fn is_same_key(&self, old: &Row, new: &Row) -> bool {
        let plan = &self.order.plan;
        plan.key().all(|key| {
            let at = plan.own.iter().position(|own| *own == key);
            at.is_some_and(|at| old.get(key) == new.get(at))
        })
    }

    /// Puts what was read into its place among the columns of the result.
    fn whole_row(&self, old: Option<&Row>, read: &Row) -> Row {
        let empty = || vec![Cell::Null; self.order.result.columns.len()];
        let mut row = old.cloned().unwrap_or_else(empty);
        for (at, cell) in self.order.plan.own.iter().zip(read) {
            if let Some(place) = row.get_mut(*at) {
                place.clone_from(cell);
            }
        }
        row
    }

    /// Runs the statements. Returns for each how to find its row afterwards.
    async fn write(&mut self) -> Result<Vec<Found>, Failure> {
        let order = self.order;
        let mut after = Vec::new();
        for step in &order.plan.steps {
            let refused = |message: String, error| {
                Failure::Problems(vec![ChangeProblem {
                    change: step.change,
                    column: None,
                    message,
                    error,
                    ..ChangeProblem::default()
                }])
            };
            let answer = match self.ask(&step.text).await {
                Ok(answer) => answer,
                Err(error)
                    if matches!(
                        error.kind,
                        ErrorKind::Lost | ErrorKind::Cancelled | ErrorKind::Timeout
                    ) =>
                {
                    return Err(error.into());
                }
                Err(error) => {
                    return Err(refused("the database refuses this".to_owned(), Some(error)));
                }
            };
            if order.kind == DatabaseKind::Mysql {
                let is_loss = |notice: &&Notice| {
                    let code = notice.code.as_deref().unwrap_or_default();
                    notice.severity.eq_ignore_ascii_case("warning") && LOSSES.contains(&code)
                };
                if let Some(loss) = answer.notices.iter().find(is_loss) {
                    let mut error = Error::new(ErrorKind::Statement, loss.message.clone());
                    error.code.clone_from(&loss.code);
                    let message = "the database would store something else than this".to_owned();
                    return Err(refused(message, Some(error)));
                }
            }
            match answer.affected {
                Some(1) => {}
                Some(0) => {
                    let message = "the database has changed nothing. To it, the new value may be \
                                   the same as the old one, or a trigger has kept it from changing";
                    return Err(refused(message.to_owned(), None));
                }
                Some(more) => {
                    let message = format!("this would have changed {more} rows instead of one");
                    return Err(refused(message, None));
                }
                None => {
                    let message = "the database doesn't say how many rows this has changed";
                    return Err(refused(message.to_owned(), None));
                }
            }
            self.notices.extend(answer.notices);
            let condition = match &step.after {
                After::Gone => None,
                After::ReturnedRow => {
                    let row = answer.rows.into_iter().next();
                    after.push(row.map_or(Found::Nowhere, Found::Here));
                    continue;
                }
                After::Where(condition) => Some(condition.clone()),
                After::Returned => answer.rows.first().and_then(|key| {
                    let key: Vec<Option<&str>> = key.iter().map(Cell::as_str).collect();
                    order.plan.with_key(&key)
                }),
                After::Numbered(at, others) => {
                    let number = self.ask("select last_insert_id()").await?;
                    let number = number.rows.first().and_then(|row| row.first()?.as_str());
                    let mut key: Vec<Option<&str>> = others.iter().map(Option::as_deref).collect();
                    key[*at] = number;
                    order.plan.with_key(&key)
                }
                After::Unknown => self.database.last_row(),
            };
            after.push(condition.map_or(Found::Nowhere, Found::Where));
        }
        Ok(after)
    }

    /// Reads what the database has made of each row.
    async fn read_again(&mut self, after: Vec<Found>) -> Result<(), Failure> {
        let order = self.order;
        let plan = &order.plan;
        for (step, place) in plan.steps.iter().zip(after) {
            if step.after == After::Gone {
                continue;
            }
            let found = match place {
                Found::Where(condition) => {
                    self.ask(&plan.reading(&[&condition], false)).await?.rows
                }
                Found::Here(row) => vec![row],
                Found::Nowhere => Vec::new(),
            };
            if let [row] = found.as_slice() {
                self.note_differences(step, row);
            }
            match (found.as_slice(), step.row) {
                ([row], Some(at)) => {
                    let old = order.result.rows(at, 1).first();
                    self.changed.insert(at, self.whole_row(old, row));
                }
                ([row], None) => self.new.push(self.whole_row(None, row)),
                // A trigger can have given it another key, or it isn't visible to this user.
                (_, at) => {
                    self.vanished.extend(at);
                    self.incomplete = true;
                }
            }
        }
        Ok(())
    }

    /// A type can round a number, and a trigger can do anything.
    fn note_differences(&mut self, step: &Step, row: &Row) {
        for given in &step.given {
            let place = self
                .order
                .plan
                .own
                .iter()
                .position(|own| *own == given.column);
            let Some(stored) = place.and_then(|at| row.get(at)) else {
                continue;
            };
            let is_cut = matches!(stored, Cell::Cut { .. });
            if is_cut
                || stored
                    .as_str()
                    .is_some_and(|text| is_same_value(given, text))
            {
                continue;
            }
            let name = &self.order.result.columns[given.column].name;
            let stored = stored
                .as_str()
                .map_or("null".to_owned(), |text| beginning_of(text, 80));
            let typed = beginning_of(&given.text, 80);
            let note = format!("`{name}` is {stored} now, typed was {typed}");
            if self.notes.len() < MOST_NOTES {
                self.notes.push(note);
            }
        }
    }

    /// After the changes were undone, this says so, if it is certain.
    async fn undo(&mut self) -> SaveOutcome {
        for _ in 0..3 {
            if !self.is_usable() || self.database.transaction() == TransactionState::Idle {
                return SaveOutcome::NotSaved;
            }
            if let Ok(answer) = self.insist("rollback").await
                && is_not_undone(&answer)
            {
                return SaveOutcome::Unknown;
            }
        }
        // The server rolls back when the connection ends.
        self.given_up = true;
        SaveOutcome::NotSaved
    }

    /// The same in the transaction of the user. What was done in it before stays.
    async fn undo_part(&mut self) -> SaveOutcome {
        if !self.is_usable() || self.database.transaction() == TransactionState::Idle {
            // Some errors end the whole transaction.
            return SaveOutcome::NotSaved;
        }
        match self.insist("rollback to savepoint querent_rows").await {
            Ok(answer) if is_not_undone(&answer) => return SaveOutcome::Unknown,
            Ok(_) if self.database.transaction() == TransactionState::Open => {
                self.release().await;
                return SaveOutcome::NotSaved;
            }
            _ => {}
        }
        // A half change is worse than none.
        self.undo().await
    }

    fn is_incomplete(&self) -> bool {
        let result = &self.order.result;
        let plan = &self.order.plan;
        let key: Vec<usize> = plan.key().collect();
        let rows: Vec<usize> = plan.steps.iter().filter_map(|step| step.row).collect();
        let has_changed = plan.steps.iter().any(|step| step.after != After::Gone);
        self.incomplete
            || (has_changed && plan.own.len() < result.columns.len())
            // The same row can be on the screen again.
            || result.has_twins(&rows, &key)
    }

    /// The rows as they are now.
    fn result(&mut self, outcome: SaveOutcome) -> Option<StoredResult> {
        let result = &self.order.result;
        match outcome {
            SaveOutcome::Saved | SaveOutcome::Open => {}
            SaveOutcome::NotSaved => {
                // What others have changed is new for the user, and the next attempt compares
                // with it.
                let fresh = std::mem::take(&mut self.fresh);
                let seen = |(at, row): (&usize, &Row)| result.rows(*at, 1).first() == Some(row);
                let is_new = !fresh.iter().all(seen);
                return is_new.then(|| result.with(fresh, &HashSet::new(), Vec::new()));
            }
            SaveOutcome::Unknown => return None,
        }
        let mut deleted = std::mem::take(&mut self.vanished);
        let steps = self.order.plan.steps.iter();
        deleted.extend(steps.filter_map(|step| step.row.filter(|_| step.after == After::Gone)));
        let changed = std::mem::take(&mut self.changed);
        Some(result.with(changed, &deleted, std::mem::take(&mut self.new)))
    }
}

fn beginning(cell: &Cell) -> Cell {
    match cell {
        Cell::Null => Cell::Null,
        Cell::Text(text) => Cell::text(text, LONGEST_THEIRS),
        Cell::Cut { start, length } => Cell::Cut {
            start: start.chars().take(LONGEST_THEIRS).collect(),
            length: *length,
        },
    }
}

fn shown(cell: &Cell) -> String {
    cell.as_str().map_or_else(|| "null".to_owned(), quoted)
}

/// The beginning of a value, on one line.
fn quoted(text: &str) -> String {
    beginning_of(text, 40)
}

fn beginning_of(text: &str, length: usize) -> String {
    let line: String = text.chars().take(length).collect();
    let dots = if line.len() < text.len() { "…" } else { "" };
    format!("'{}{dots}'", line.replace(['\r', '\n', '\t'], " "))
}

fn is_not_undone(answer: &Answer) -> bool {
    let mut notices = answer.notices.iter();
    notices.any(|notice| notice.code.as_deref() == Some(NOT_UNDONE))
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use querent_core::{
        Cancel, Column, ColumnSource, Output, RowChange, Summary, ValueKind,
        catalog::{self, Catalog, Key, ObjectPath, Relation, Schema},
    };
    use tokio::sync::mpsc;

    use super::*;

    /// What it does differently from a database in which everything works.
    #[derive(Default, Clone)]
    struct Oddities {
        affected: Option<u64>,
        begins_nothing: bool,
        has_twins: bool,
        warns_after_rollback: bool,
        /// The request to cancel comes with this statement.
        cancelled_with: Option<&'static str>,
        /// The connection ends with this statement.
        ends_with: Option<&'static str>,
    }

    struct Fake {
        oddities: Oddities,
        cancel: CancellationToken,
        state: TransactionState,
        is_lost: bool,
        ran: Vec<String>,
    }

    struct Nothing;

    #[async_trait]
    impl Cancel for Nothing {
        async fn cancel(&self) -> Result<(), Error> {
            Ok(())
        }
    }

    #[async_trait]
    impl Database for Fake {
        async fn run(
            &mut self,
            sql: &str,
            _: Limits,
            output: mpsc::Sender<Output>,
        ) -> Result<Summary, Error> {
            self.ran.push(sql.to_owned());
            let is = |wanted: Option<&str>| wanted.is_some_and(|wanted| sql.starts_with(wanted));
            if is(self.oddities.cancelled_with) {
                self.cancel.cancel();
            }
            if is(self.oddities.ends_with) {
                self.is_lost = true;
                return Err(Error::new(ErrorKind::Lost, "gone"));
            }
            let mut affected = None;
            let row = || vec![Cell::text("1", 10), Cell::text("Ada", 10)];
            if sql.starts_with("begin") || sql.starts_with("start transaction") {
                if !self.oddities.begins_nothing {
                    self.state = TransactionState::Open;
                }
            } else if sql == "commit" || sql == "rollback" {
                self.state = TransactionState::Idle;
                if self.oddities.warns_after_rollback {
                    let notice = Notice {
                        severity: "Warning".to_owned(),
                        code: Some("1196".to_owned()),
                        message: "some tables couldn't be rolled back".to_owned(),
                        detail: None,
                        hint: None,
                    };
                    let _ = output.send(Output::Notice(notice)).await;
                }
            } else if sql.contains("sql_mode") {
                let row = vec![Cell::text("", 10), Cell::text("YES", 10)];
                let _ = output.send(Output::Rows(vec![row])).await;
            } else if sql.starts_with("select") {
                let twins = self.oddities.has_twins && sql.ends_with("for update");
                let rows = (0..=usize::from(twins)).map(|_| row()).collect();
                let _ = output.send(Output::Rows(rows)).await;
            } else if sql.starts_with("update") {
                affected = Some(self.oddities.affected.unwrap_or(1));
            }
            Ok(Summary {
                affected,
                truncated: false,
            })
        }

        fn canceler(&self) -> Arc<dyn Cancel> {
            Arc::new(Nothing)
        }

        fn transaction(&self) -> TransactionState {
            self.state
        }

        fn is_lost(&self) -> bool {
            self.is_lost
        }

        async fn catalog(&mut self) -> Result<Catalog, Error> {
            Ok(Catalog::default())
        }

        async fn definition(&mut self, _: &ObjectPath) -> Result<String, Error> {
            Ok(String::new())
        }

        async fn close(self: Box<Self>) {}
    }

    /// Changes the name of one row, whose name the database keeps as it was.
    async fn save_with(
        kind: DatabaseKind,
        state: TransactionState,
        oddities: Oddities,
    ) -> (Saved, Vec<String>) {
        let columns = || {
            [("id", "integer"), ("name", "text")].map(|(name, type_name)| catalog::RelationColumn {
                name: name.to_owned(),
                type_name: type_name.to_owned(),
                nullable: name != "id",
                ..catalog::RelationColumn::default()
            })
        };
        let catalog = Catalog {
            default_schemas: vec!["shop".to_owned()],
            schemas: vec![Schema {
                name: "shop".to_owned(),
                relations: vec![Relation {
                    name: "people".to_owned(),
                    columns: columns().into(),
                    primary_key: Some(Key {
                        columns: vec!["id".to_owned()],
                        ..Key::default()
                    }),
                    ..Relation::default()
                }],
                ..Schema::default()
            }],
            ..Catalog::default()
        };
        let index = querent_sql::Index::new(Arc::new(catalog), kind).unwrap();
        let shown = columns().map(|column| Column {
            name: column.name.clone(),
            type_name: column.type_name,
            kind: ValueKind::Text,
            source: Some(ColumnSource {
                schema: "shop".to_owned(),
                relation: "people".to_owned(),
                column: column.name,
            }),
        });
        let statement = "select id, name from people";
        let origin = querent_sql::origin(&shown, statement, &index, true, |_| true);
        let mut collector = Collector::default();
        collector.add(Output::Columns(shown.into()));
        let row = vec![Cell::text("1", 10), Cell::text("Ada", 10)];
        collector.add(Output::Rows(vec![row]));
        let result = collector.into_result(statement, None, 10, None);
        let changes = [RowChange::Update {
            row: 0,
            values: vec![querent_core::NewValue {
                column: 1,
                value: Some("Eva".to_owned()),
            }],
        }];
        let plan = querent_sql::plan(&index, &origin, &changes, true, |at| {
            result.rows(at, 1).first()
        });
        let order = Order {
            plan: plan.unwrap(),
            kind,
            result: Arc::new(result),
            any_settings: false,
        };
        let cancel = CancellationToken::new();
        let mut database = Fake {
            oddities,
            cancel: cancel.clone(),
            state,
            is_lost: false,
            ran: Vec::new(),
        };
        let saved = save(&mut database, &order, &cancel).await;
        (saved, database.ran)
    }

    use DatabaseKind::{Mysql, Postgres, Sqlite};
    use TransactionState::{Idle, Open};

    #[tokio::test]
    async fn a_statement_has_to_change_exactly_one_row() {
        for (affected, outcome) in [
            (1, SaveOutcome::Saved),
            (0, SaveOutcome::NotSaved),
            (2, SaveOutcome::NotSaved),
        ] {
            for kind in [Postgres, Mysql, Sqlite] {
                let oddities = Oddities {
                    affected: Some(affected),
                    ..Oddities::default()
                };
                let (saved, ran) = save_with(kind, Idle, oddities).await;
                assert_eq!(saved.outcome, outcome, "{kind} {affected}");
                let end = if affected == 1 { "commit" } else { "rollback" };
                assert_eq!(ran.last().unwrap(), end);
                assert_eq!(saved.problems.len(), usize::from(affected != 1));
            }
        }
    }

    #[tokio::test]
    async fn two_rows_with_the_same_key_stay_as_they_are() {
        let oddities = Oddities {
            has_twins: true,
            ..Oddities::default()
        };
        let (saved, ran) = save_with(Postgres, Idle, oddities).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved);
        assert!(saved.problems[0].message.contains("more than one row"));
        assert!(!ran.iter().any(|sql| sql.starts_with("update")));
    }

    #[tokio::test]
    async fn nothing_is_written_without_a_transaction() {
        let oddities = Oddities {
            begins_nothing: true,
            ..Oddities::default()
        };
        let (saved, ran) = save_with(Postgres, Idle, oddities).await;
        assert_eq!(saved.outcome, SaveOutcome::NotSaved);
        assert_eq!(ran, ["begin"]);
    }

    /// Two programs that both read first would wait for each other.
    #[tokio::test]
    async fn sqlite_locks_the_file_before_it_compares() {
        let (saved, ran) = save_with(Sqlite, Idle, Oddities::default()).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved);
        assert_eq!(ran[0], "begin immediate");
    }

    #[tokio::test]
    async fn what_mysql_could_not_undo_is_not_called_undone() {
        let oddities = Oddities {
            affected: Some(2),
            warns_after_rollback: true,
            ..Oddities::default()
        };
        let (saved, _) = save_with(Mysql, Idle, oddities).await;
        assert_eq!(saved.outcome, SaveOutcome::Unknown);
    }

    #[tokio::test]
    async fn a_request_to_cancel_counts_until_the_commit() {
        let oddities = |with| Oddities {
            cancelled_with: Some(with),
            ..Oddities::default()
        };
        for with in ["begin", "update", "select"] {
            let (saved, ran) = save_with(Postgres, Idle, oddities(with)).await;
            assert_eq!(saved.outcome, SaveOutcome::NotSaved, "{with}");
            assert_eq!(ran.last().unwrap(), "rollback");
        }
        let (saved, _) = save_with(Postgres, Idle, oddities("commit")).await;
        assert_eq!(saved.outcome, SaveOutcome::Saved);
    }

    #[tokio::test]
    async fn a_connection_that_ends_leaves_nothing_in_an_open_transaction() {
        for with in ["savepoint", "update", "select", "release"] {
            let oddities = Oddities {
                ends_with: Some(with),
                ..Oddities::default()
            };
            let (saved, _) = save_with(Postgres, Open, oddities).await;
            let state = (saved.outcome, saved.transaction, saved.usable);
            assert_eq!(state, (SaveOutcome::NotSaved, Idle, false), "{with}");
        }
    }
}
