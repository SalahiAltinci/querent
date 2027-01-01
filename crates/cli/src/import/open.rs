//! Values of types that only the database understands completely, such as lists and JSON. It is
//! asked what it makes of them, before the user is asked.

use std::collections::BTreeMap;

use querent_core::{Converted, ErrorKind};
use querent_protocol::{
    Client,
    methods::{Convert, ConvertParams, ImportColumn, TableName},
};
use querent_sql::fit::Kept;

use super::{
    look::{Kind, Look},
    plan::Plan,
    show::count_values,
};
use crate::{
    Failure,
    run::describe,
    terminal::{printable, quoted},
};

/// Values that the database refuses are looked for up to this number.
const MOST_REFUSED: usize = 10;
/// Of one question.
const MOST_ROWS: usize = 2_000;
const ENOUGH: usize = 1024 * 1024;

/// A row with at least one such value. Everything else in it is empty.
struct Row {
    line: u64,
    /// Its place among the rows of the file.
    number: u64,
    values: Vec<Option<String>>,
}

/// How many values something is true of, and the first of them before and after.
#[derive(Default)]
struct Count {
    values: u64,
    example: Option<(String, String)>,
}

impl Count {
    fn add(&mut self, before: &str, after: &str) {
        self.values += 1;
        self.example
            .get_or_insert_with(|| (before.to_owned(), after.to_owned()));
    }
}

pub struct Open<'a> {
    client: &'a Client,
    session: u64,
    plan: &'a Plan,
    /// The database may change values.
    may_change: bool,
    rows: Vec<Row>,
    size: usize,
    respelled: BTreeMap<usize, Count>,
    shortened: BTreeMap<usize, Count>,
    unclear: BTreeMap<usize, Count>,
    changed: BTreeMap<usize, Count>,
    not_compared: BTreeMap<usize, u64>,
    /// Why the database can't tell anything.
    reason: Option<String>,
    /// Values that the database refuses. Finding each one takes a while.
    refused: usize,
}

impl<'a> Open<'a> {
    pub fn new(client: &'a Client, session: u64, plan: &'a Plan, may_change: bool) -> Self {
        Self {
            client,
            session,
            plan,
            may_change,
            rows: Vec::new(),
            size: 0,
            respelled: BTreeMap::new(),
            shortened: BTreeMap::new(),
            unclear: BTreeMap::new(),
            changed: BTreeMap::new(),
            not_compared: BTreeMap::new(),
            reason: None,
            refused: 0,
        }
    }

    pub async fn add(
        &mut self,
        line: u64,
        values: Vec<Option<String>>,
        look: &mut Look,
    ) -> Result<(), Failure> {
        self.size += values.iter().flatten().map(String::len).sum::<usize>();
        self.rows.push(Row {
            line,
            number: look.rows - 1,
            values,
        });
        if self.rows.len() >= MOST_ROWS || self.size >= ENOUGH {
            self.ask(look).await?;
        }
        Ok(())
    }

    /// Asks about all rows that wait.
    pub async fn ask(&mut self, look: &mut Look) -> Result<(), Failure> {
        let mut rows = std::mem::take(&mut self.rows);
        self.size = 0;
        while !rows.is_empty() && self.reason.is_none() && self.refused < MOST_REFUSED {
            let columns: Vec<usize> = (0..self.plan.targets.len())
                .filter(|at| rows.iter().any(|row| row.values[*at].is_some()))
                .collect();
            let targets = columns.iter().map(|at| &self.plan.targets[*at].column);
            let params = ConvertParams {
                session: self.session,
                table: TableName {
                    schema: self.plan.schema.clone(),
                    name: self.plan.table.clone(),
                },
                exists: self.plan.create.is_none(),
                columns: targets
                    .map(|column| ImportColumn {
                        name: column.name.clone(),
                        type_name: column.type_name.clone(),
                    })
                    .collect(),
                rows: rows
                    .iter()
                    .map(|row| columns.iter().map(|at| row.values[*at].clone()).collect())
                    .collect(),
            };
            let answer = self.client.request::<Convert>(params)?.await;
            let answer = answer.map_err(|error| describe(error, ""))?;
            let Some(failure) = answer.failure else {
                for (row, converted) in rows.iter().zip(answer.rows) {
                    for (at, converted) in columns.iter().zip(converted) {
                        if let Some(given) = &row.values[*at] {
                            self.compare(row, *at, given, converted, look);
                        }
                    }
                }
                return Ok(());
            };
            let Some(place) = failure.row.filter(|row| *row < rows.len()) else {
                self.reason = Some(match failure.error.kind {
                    ErrorKind::Unsupported => failure.error.message,
                    _ => format!("it says: {}", failure.error.message),
                });
                break;
            };
            let row = rows.remove(place);
            self.refused += 1;
            let mut of_row = columns.iter().filter(|at| row.values[**at].is_some());
            let named = failure.column.as_ref().and_then(|name| {
                let is_named = |at: &&usize| self.plan.targets[**at].column.name == *name;
                of_row.clone().find(is_named)
            });
            let single = of_row.clone().count() == 1;
            let at = named.or_else(|| of_row.next().filter(|_| single));
            let given = at.and_then(|at| row.values[*at].as_deref());
            let given = given.map_or("a value".to_owned(), |given| {
                format!("`{}`", shortened(given))
            });
            // Without the name of the column, it is at least one of those that were asked about.
            let of = at.unwrap_or(&columns[0]);
            look.problem(
                self.plan.targets[*of].from,
                Kind::Refused,
                row.line,
                format!("the database refuses {given}: {}", failure.error.message),
            );
        }
        if self.refused >= MOST_REFUSED && !rows.is_empty() {
            look.has_more_problems = true;
            return Ok(());
        }
        for (at, _) in self.plan.targets.iter().enumerate() {
            let count = rows.iter().filter(|row| row.values[at].is_some()).count();
            if count > 0 {
                *self.not_compared.entry(at).or_default() += count as u64;
            }
        }
        Ok(())
    }

    fn compare(
        &mut self,
        row: &Row,
        at: usize,
        given: &str,
        converted: Option<Converted>,
        look: &mut Look,
    ) {
        let Some(converted) = converted else {
            *self.not_compared.entry(at).or_default() += 1;
            return;
        };
        let target = &self.plan.targets[at];
        let stored = converted.stored.as_deref().unwrap_or("null");
        let counts = match target.field.compare(given, &converted) {
            Kept::Same => return,
            Kept::Respelled => &mut self.respelled,
            Kept::Digits => &mut self.shortened,
            Kept::Refused => {
                let text = format!(
                    "the database refuses `{}`, because it doesn't fit into `{}`",
                    shortened(given),
                    printable(&target.column.type_name)
                );
                look.problem(target.from, Kind::Refused, row.line, text);
                return;
            }
            Kept::Unclear => &mut self.unclear,
            Kept::Misread => {
                let (given, stored) = (shortened(given), shortened(stored));
                let text = format!("the database reads `{given}` as `{stored}`");
                look.problem(target.from, Kind::Refused, row.line, text);
                return;
            }
            Kept::Lost if self.may_change => &mut self.changed,
            Kept::Lost => {
                let text = format!(
                    "the database would make `{}` of `{}`",
                    shortened(stored),
                    shortened(given)
                );
                look.problem(target.from, Kind::Changed, row.line, text);
                return;
            }
        };
        counts.entry(at).or_default().add(given, stored);
        // The value that the user sees is the one that the table will have.
        if let Some((number, shown)) = &mut look.first[at]
            && *number == row.number
        {
            *shown = stored.to_owned();
        }
    }

    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let name = |at: usize| quoted(&self.plan.targets[at].given_name);
        for (counts, what, behind) in [
            (&self.changed, "will be changed by the database", ""),
            (
                &self.shortened,
                "will lose digits that a floating point number can't hold",
                "",
            ),
            (
                &self.respelled,
                "will be written in another way by the database",
                "",
            ),
            (
                &self.unclear,
                "will look different in the database",
                " Nobody can tell here whether they mean the same.",
            ),
        ] {
            for (at, count) in counts {
                let example = count.example.as_ref().map(|(before, after)| {
                    format!(
                        ", such as `{}` as `{}`",
                        shortened(before),
                        shortened(after)
                    )
                });
                notes.push(format!(
                    "{}: {} {what}{}.{behind}",
                    name(*at),
                    count_values(count.values),
                    example.unwrap_or_default()
                ));
            }
        }
        for (at, count) in &self.not_compared {
            let reason = self.reason.as_ref();
            let reason = reason.map_or(String::new(), |reason| format!(" ({})", printable(reason)));
            notes.push(format!(
                "{}: {} could not be compared with what the database makes of {}{reason}.",
                name(*at),
                count_values(*count),
                if *count == 1 { "it" } else { "them" }
            ));
        }
        notes
    }
}

fn shortened(value: &str) -> String {
    let short: String = value.chars().take(60).collect();
    let dots = if short.len() < value.len() { "…" } else { "" };
    printable(&format!("{short}{dots}"))
}
