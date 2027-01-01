//! The first reading of the file: every value is compared with its column, and nothing is written.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{self, IsTerminal},
    time::{Duration, Instant},
};

use querent_sql::fit::{Fitted, Given, Like, Note, Numbers, Reading, Reason};

use super::{
    Failure,
    open::Open,
    plan::{Plan, Target},
    rows::{Record, Rows, Value},
};
use crate::export::{progress_line, rows as count_rows};

/// Of each kind of problem in a column.
const EXAMPLES: usize = 3;

/// What is wrong with a value. All of a kind in a column are shown together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Fit(Reason),
    /// Null in a column that can't have it.
    Missing,
    /// The database doesn't take it.
    Refused,
    /// The database would make another value of it.
    Changed,
    /// Values without a name above them, so that nobody has said where they go.
    Nameless,
}

/// The column of the file, and what is wrong there.
pub type Key = (usize, Kind);

#[derive(Debug, Default)]
pub struct Group {
    pub count: u64,
    /// The first ones with their lines.
    pub examples: Vec<(u64, String)>,
}

/// The numbers of a column that have a point, which stands between thousands in some countries.
#[derive(Debug, Default, Clone)]
pub struct Points {
    /// The first one that can be meant so, such as `1.234`.
    pub double: Option<String>,
    /// The first one that can't, such as `1.5`.
    pub clear: Option<String>,
}

impl Points {
    fn add(&mut self, value: &str) {
        if self.clear.is_some() || !value.contains('.') {
            return;
        }
        let first = if Numbers::DecimalComma.read(value).is_some() {
            &mut self.double
        } else if Numbers::Point.read(value).is_some() {
            &mut self.clear
        } else {
            return;
        };
        first.get_or_insert_with(|| value.trim().to_owned());
    }
}

/// What the first look at all rows has found.
#[derive(Default)]
pub struct Look {
    pub rows: u64,
    /// The first value of each column that says something, with the number of its row from 0. An
    /// empty text only if there is nothing else.
    pub first: Vec<Option<(u64, String)>>,
    pub groups: BTreeMap<Key, Group>,
    /// Rows in which something doesn't fit, as far as nobody had to ask the database.
    pub bad_rows: u64,
    /// Nobody has looked at the rest.
    pub has_more_problems: bool,
    pub notes: BTreeMap<(usize, Note), u64>,
    /// For each column. Empty if somebody has said how the numbers are written.
    pub points: Vec<Points>,
    /// Rows without any value.
    pub blank: u64,
    pub mark: (u64, u64),
}

impl Look {
    pub fn problem(&mut self, from: usize, kind: Kind, line: u64, text: String) {
        let group = self.groups.entry((from, kind)).or_default();
        group.count += 1;
        if group.examples.len() < EXAMPLES {
            group.examples.push((line, text));
        }
    }

    fn remember(&mut self, at: usize, row: u64, value: &str) {
        match &mut self.first[at] {
            Some((_, known)) if !known.is_empty() || value.is_empty() => {}
            first => {
                // Enough for any terminal.
                *first = Some((row, value.chars().take(200).collect()));
            }
        }
    }
}

/// Makes a row for the table, or says what is wrong with it.
pub fn fit_row(
    record: &Record,
    plan: &Plan,
    reading: &Reading,
    mut note: impl FnMut(usize, Note),
    mut open: impl FnMut(usize, &str),
    mut problem: impl FnMut(&Target, Kind, String),
) -> Vec<Option<String>> {
    let mut row = Vec::with_capacity(plan.targets.len());
    for (at, target) in plan.targets.iter().enumerate() {
        let value = &record.values[target.from];
        let fitted = match value {
            Value::Null => Ok(Fitted {
                is_open: false,
                text: None,
                note: None,
            }),
            Value::Text(text) if record.is_json => target.field.fit_json_text(text, reading),
            Value::Text(text) => target.field.fit(Given::Text(text), reading),
            Value::Json(text) => target.field.fit(Given::Json(text), reading),
        };
        row.push(match fitted {
            Ok(fitted) => {
                if let Some(found) = fitted.note {
                    note(at, found);
                }
                if let Some(text) = fitted.text.as_deref().filter(|_| fitted.is_open) {
                    open(at, text);
                }
                if fitted.text.is_none() && !target.column.nullable {
                    let text = "there is no value, and the column can't be null";
                    problem(target, Kind::Missing, text.to_owned());
                }
                fitted.text.map(Cow::into_owned)
            }
            Err(misfit) => {
                problem(target, Kind::Fit(misfit.reason), misfit.text);
                // Only to be looked at. With a problem, nothing goes to the database.
                value.given().map(|given| format!("✗ {}", given.text()))
            }
        });
    }
    row
}

/// Reads all rows and compares them with the table. The database only tells what it makes of single
/// values, and nothing of that stays.
pub async fn look(
    rows: &mut Rows,
    plan: &Plan,
    reading: &Reading,
    open: &mut Open<'_>,
) -> Result<Look, Failure> {
    let mut look = Look {
        first: vec![None; plan.targets.len()],
        points: vec![Points::default(); plan.targets.len()],
        ..Look::default()
    };
    let of_numbers: Vec<(usize, usize)> = plan
        .targets
        .iter()
        .enumerate()
        .filter(|(_, target)| target.field.like() == Some(Like::Numbers))
        .filter(|_| reading.numbers == Numbers::Point)
        .map(|(at, target)| (at, target.from))
        .collect();
    let is_shown = io::stderr().is_terminal();
    let mut shown = Instant::now();
    rows.again()?;
    let result = loop {
        let record = match rows.next() {
            Ok(Some(record)) => record,
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        };
        look.rows += 1;
        if record.values.iter().all(|value| *value == Value::Null) {
            look.blank += 1;
        }
        // In JSON, a program has written the numbers.
        for (at, from) in of_numbers.iter().filter(|_| !record.is_json) {
            if let Value::Text(value) = &record.values[*from] {
                look.points[*at].add(value);
            }
        }
        let mut problems = Vec::new();
        let mut open_values: Vec<Option<String>> = Vec::new();
        let notes = &mut look.notes;
        let row = fit_row(
            &record,
            plan,
            reading,
            |at, note| *notes.entry((at, note)).or_default() += 1,
            |at, text| {
                open_values.resize(plan.targets.len(), None);
                open_values[at] = Some(text.to_owned());
            },
            |target, kind, text| problems.push((target.from, kind, text)),
        );
        for from in &plan.nameless {
            if let Some(given) = record.values[*from].given() {
                let short: String = given.text().chars().take(60).collect();
                let text = format!("`{short}` stands below no name");
                problems.push((*from, Kind::Nameless, text));
            }
        }
        look.bad_rows += u64::from(!problems.is_empty());
        for (from, kind, text) in problems {
            look.problem(from, kind, record.line, text);
        }
        for (at, value) in row.iter().enumerate() {
            if let Some(value) = value {
                look.remember(at, look.rows - 1, value);
            }
        }
        if !open_values.is_empty() {
            open.add(record.line, open_values, &mut look).await?;
        }
        if is_shown
            && look.rows.is_multiple_of(1000)
            && shown.elapsed() > Duration::from_millis(100)
        {
            shown = Instant::now();
            let (done, all) = rows.progress();
            progress_line(&format!(
                "Checking the file: {}, {}%",
                count_rows(look.rows),
                percent(done, all)
            ));
        }
    };
    if is_shown {
        progress_line("");
    }
    result?;
    look.mark = rows.mark();
    open.ask(&mut look).await?;
    Ok(look)
}

pub fn percent(done: u64, all: u64) -> u64 {
    (done * 100).checked_div(all).unwrap_or(100).min(100)
}
