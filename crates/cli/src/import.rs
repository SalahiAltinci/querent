//! `querent import`: the rows of a file into a table, all or none.
//!
//! The file is read twice. The first time every value is compared with the type of its column, and
//! the user sees what would happen. The second time the rows go into the database, in one
//! transaction, and only if the file is still the same at the end, they are kept.

mod columns;
mod open;
mod rows;
mod text;

use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, IsTerminal},
    path::PathBuf,
    time::{Duration, Instant},
};

use encoding_rs::Encoding;
use futures_util::FutureExt;
use querent_core::{
    Access, Column, Error, ErrorKind, Row, ValueKind,
    catalog::{Catalog, Identity, Relation, RelationColumn, RelationKind},
};
use querent_protocol::{
    Client, ClientError, Pending,
    methods::{
        CatalogParams, Close, CloseParams, ConnectionRules, GetCatalog, GetStructure, Import,
        ImportColumn, ImportEnd, ImportEndParams, ImportFailure, ImportLeft, ImportParams,
        ImportRows, ImportRowsParams, ImportRowsResult, Open, OpenParams, StructureParams,
        TableName,
    },
};
use querent_sql::{
    Dialect, create_table, find_table,
    fit::{DayOrder, Field, Fitted, Guess, Note, Reading},
    new_column, new_table, written_table,
};
use tokio::time::{MissedTickBehavior, interval};

use self::{
    columns::{Map, Pair, mapped, pairs},
    open::Open as OpenValues,
    rows::{Form, Record, Rows, Value},
};
use crate::{
    Failure, caller,
    client::{self, block_on},
    export::{
        Format, Stop, number, progress_line, rows as count_rows, rules, seconds, separator, size,
    },
    run::{describe, print_notices, write_table},
    terminal::{self, note, note_wrapped, printable, quoted},
};

/// Of one request.
const MOST_ROWS: usize = 5_000;
const ENOUGH: usize = 1024 * 1024;
/// Requests on their way, so that the database doesn't wait for the file.
const AHEAD: usize = 2;
/// Values that don't fit are shown up to this number.
const MOST_SHOWN: usize = 10;
const CANCELLED: &str = "cancelled. Nothing was imported.";
/// Rows that are shown before the question.
const FIRST_ROWS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Dates {
    /// 31/12/2024, 31.12.2024
    DayFirst,
    /// 12/31/2024
    MonthFirst,
}

/// Writes the rows of a file into a table, all of them or none.
///
/// First the whole file is checked, and nothing is written yet: which of its columns goes into
/// which of the table, how many rows there are, and which values don't fit. Then you are asked.
///
/// Columns are matched by their names. A value that the database would change is an error: a text
/// that is too long, a number with too many digits, a date that can mean two days. In CSV, nothing
/// between two separators is null, and "" is an empty text. TSV has `\N` for null, as `querent
/// export` writes it; a file with tabs from a spreadsheet is --format csv --separator tab.
///
/// A minus in front of a year means the years before Christ as people count them, as Oracle writes
/// them: -0044 is 44 BC. In ISO 8601 that would be 45 BC.
///
/// The file can be UTF-8, or UTF-16 with a byte order mark. For others say --encoding, for example
/// windows-1252 (Western Europe), windows-1250 (Central Europe), windows-1254 (Turkish),
/// windows-1251 (Cyrillic) or utf-16le.
#[derive(clap::Args)]
pub struct Args {
    /// Name of the connection
    connection: String,
    /// The table, such as `orders` or `shop.orders`
    table: String,
    /// The file to read
    file: PathBuf,
    /// By default, what the name of the file ends with
    #[arg(long, value_enum)]
    format: Option<Format>,
    /// Put a column of the file into a column of the table. Without a column, it is left out
    #[arg(long, value_name = "NAME=COLUMN", value_parser = columns::map)]
    map: Vec<Map>,
    /// Make the table first, with types that fit all values of the file
    #[arg(long)]
    create: bool,
    /// Between the values of CSV: one character, or `tab`. By default the one in the first line
    #[arg(long, value_name = "CHARACTER", value_parser = separator)]
    separator: Option<char>,
    /// The first line is a row already. The columns are then called 1, 2 and so on
    #[arg(long)]
    no_header: bool,
    /// The encoding of the file, if it isn't UTF-8
    #[arg(long, value_name = "NAME", value_parser = encoding)]
    encoding: Option<&'static Encoding>,
    /// Read 1.234,50 as 1234.50
    #[arg(long)]
    decimal_comma: bool,
    /// How dates such as 03/02/2024 are meant
    #[arg(long, value_enum, value_name = "ORDER")]
    dates: Option<Dates>,
    /// The time zone of times that don't say it, such as +01:00 or UTC
    #[arg(long, value_name = "ZONE", value_parser = zone, allow_hyphen_values = true)]
    time_zone: Option<i32>,
    /// Round numbers and times that have more digits than their column
    #[arg(long)]
    round: bool,
    /// A text that stands for null, such as NULL or 0000-00-00. Can be given several times
    #[arg(long, value_name = "TEXT")]
    null: Vec<String>,
    /// Nothing between two separators is an empty text, not null
    #[arg(long)]
    empty_text: bool,
    /// Import without asking
    #[arg(long)]
    yes: bool,
}

fn encoding(name: &str) -> Result<&'static Encoding, String> {
    Encoding::for_label(name.trim().as_bytes())
        .ok_or_else(|| "nobody knows this encoding. Try windows-1252 or utf-16le".to_owned())
}

fn zone(text: &str) -> Result<i32, String> {
    Reading::zone_of(text).ok_or_else(|| {
        "write it as +01:00 or UTC. A zone with summer time would have two of them".to_owned()
    })
}

pub fn run(args: Args) -> Result<(), Failure> {
    caller::refuse_agents("import")?;
    let name = args.file.file_name().and_then(|name| name.to_str());
    let format = args.format.or_else(|| Format::of_file(name?));
    let format = format.ok_or(
        "the name of the file doesn't say what it is. Add --format csv, tsv, json or jsonl",
    )?;
    if format == Format::Insert {
        return Err(
            "an import doesn't read SQL. Run it with the program of the database, or \
                    `querent run` for a single statement"
                .into(),
        );
    }
    let is_text = matches!(format, Format::Csv | Format::Tsv);
    for (is_given, option, fits, formats) in [
        (
            args.separator.is_some(),
            "--separator",
            format == Format::Csv,
            "CSV",
        ),
        (
            args.empty_text,
            "--empty-text",
            format == Format::Csv,
            "CSV",
        ),
        (args.no_header, "--no-header", is_text, "CSV and TSV"),
        (!args.null.is_empty(), "--null", is_text, "CSV and TSV"),
    ] {
        if is_given && !fits {
            return Err(format!("{option} is only for {formats}").into());
        }
    }
    // Before anything is connected: most mistakes are in the file.
    let form = Form {
        separator: args.separator,
        has_header: !args.no_header,
        nulls: args.null.clone(),
        empty_is_text: args.empty_text,
    };
    let rows = Rows::open(&args.file, format, args.encoding, form)?;
    block_on(import(args, format, rows))?
}

/// Everything that is known before the question.
struct Plan {
    schema: String,
    table: String,
    dialect: Dialect,
    /// The columns of the table that get values, with their names in the file.
    targets: Vec<Target>,
    /// Columns of the file that are left out, and why, if it isn't the wish of the user.
    left_out: Vec<(String, Option<&'static str>)>,
    create: Option<String>,
    notes: Vec<String>,
}

struct Target {
    from: usize,
    /// In the file.
    given_name: String,
    column: RelationColumn,
    field: Field,
}

/// What the first look at all rows has found.
#[derive(Default)]
struct Look {
    rows: u64,
    first: Vec<(u64, Vec<Option<String>>)>,
    /// With their lines.
    problems: Vec<(u64, String)>,
    /// Also those that aren't shown.
    problem_count: u64,
    /// Nobody has looked at the rest.
    has_more_problems: bool,
    notes: BTreeMap<(usize, Note), u64>,
    /// Rows without any value.
    blank: u64,
    mark: (u64, u64),
}

impl Look {
    fn problem(&mut self, line: u64, text: String) {
        self.problem_count += 1;
        if self.problems.len() < MOST_SHOWN {
            self.problems.push((line, text));
        }
    }
}

async fn import(args: Args, format: Format, mut rows: Rows) -> Result<(), Failure> {
    let reading = Reading {
        decimal_comma: args.decimal_comma,
        dates: args.dates.map(|dates| match dates {
            Dates::DayFirst => DayOrder::DayFirst,
            Dates::MonthFirst => DayOrder::MonthFirst,
        }),
        zone: args.time_zone,
        round: args.round,
    };
    let client = client::connect().await?;
    let connection = args.connection.clone();
    let opened = client::request::<Open>(&client, OpenParams { connection }).await?;
    let rules = rules(&client, &args.connection).await?;
    let dialect =
        Dialect::of(rules.kind).ok_or("Redis has no tables, so nothing can be imported there")?;
    if rules.access == Access::ReadOnly {
        return Err(format!(
            "`{0}` is only for reading. `querent connection edit {0}` can change that",
            args.connection
        )
        .into());
    }
    let (plan, structure) = if args.create {
        let catalog = catalog(&client, &args.connection, true).await?;
        let plan = plan_new(&args, &catalog, dialect, &mut rows, &reading)?;
        (plan, None)
    } else {
        let (catalog, structure) = known(&client, &args, opened.session, dialect).await?;
        (plan_known(&args, &catalog, dialect, &rows)?, structure)
    };
    let mut open = OpenValues::new(&client, opened.session, &plan, args.round);
    let mut look = look(&mut rows, &plan, &reading, &mut open).await?;
    look.problems.sort_by_key(|(line, _)| *line);
    show(&args, format, &rows, &plan, &look, &open.notes());
    if look.problem_count > 0 {
        return Err("nothing was imported, because not all values fit".into());
    } else if look.rows == 0 {
        return Err("the file has no rows, so nothing was imported".into());
    }
    if !agree(&args, &rules, &plan, look.rows)? {
        return Err("nothing was imported".into());
    }
    let params = ImportParams {
        session: opened.session,
        connection: args.connection.clone(),
        version: opened.version,
        table: TableName {
            schema: plan.schema.clone(),
            name: plan.table.clone(),
        },
        columns: plan
            .targets
            .iter()
            .map(|target| ImportColumn {
                name: target.column.name.clone(),
                type_name: target.column.type_name.clone(),
            })
            .collect(),
        structure,
        create: plan.create.clone(),
        confirmed: true,
    };
    let started = Instant::now();
    let mut stop = Stop::new()?;
    let load = Load {
        client: &client,
        plan: &plan,
        reading: &reading,
        look: &look,
        started,
        is_shown: io::stderr().is_terminal(),
    };
    let done = load.run(params, &mut rows, &mut stop).await;
    if done.is_err() {
        // Its answer comes when everything is taken back.
        let session = opened.session;
        if let Ok(closed) = client.request::<Close>(CloseParams { session }) {
            let _ = closed.await;
        }
    }
    if load.is_shown {
        progress_line("");
    }
    done?;
    note!(
        "{} imported into {} ({})",
        count_rows(look.rows),
        printable(&plan.written()),
        seconds(started.elapsed())
    );
    Ok(())
}

async fn catalog(client: &Client, connection: &str, refresh: bool) -> Result<Catalog, Failure> {
    let params = CatalogParams {
        connection: connection.to_owned(),
        refresh,
    };
    Ok(client.request::<GetCatalog>(params)?.await?)
}

/// The catalog as it is now, and the structure of the table from just before. If the import finds
/// the same structure later, what the catalog says about the table is still true.
async fn known(
    client: &Client,
    args: &Args,
    session: u64,
    dialect: Dialect,
) -> Result<(Catalog, Option<String>), Failure> {
    let mut found = catalog(client, &args.connection, false).await?;
    if find_table(&found, &args.table, dialect).is_err() {
        found = catalog(client, &args.connection, true).await?;
    }
    let Ok((schema, relation)) = find_table(&found, &args.table, dialect) else {
        return Ok((found, None));
    };
    let table = TableName {
        schema: schema.to_owned(),
        name: relation.name.clone(),
    };
    let params = StructureParams { session, table };
    let structure = client.request::<GetStructure>(params)?.await;
    let structure = structure.map_err(|error| describe(error, ""))?.structure;
    if structure.is_empty() {
        return Err(format!(
            "the database doesn't tell the columns of {}, so nobody could notice when they change",
            quoted(&args.table)
        )
        .into());
    }
    let found = catalog(client, &args.connection, true).await?;
    Ok((found, Some(structure)))
}

impl Plan {
    fn written(&self) -> String {
        written_table(&self.schema, &self.table, self.dialect)
    }
}

fn plan_known(
    args: &Args,
    catalog: &Catalog,
    dialect: Dialect,
    rows: &Rows,
) -> Result<Plan, Failure> {
    let (schema, relation) = find_table(catalog, &args.table, dialect)
        .map_err(|error| format!("{error}. --create makes a new table from the file"))?;
    if matches!(
        relation.kind,
        RelationKind::View | RelationKind::MaterializedView
    ) {
        return Err(format!(
            "`{}` is a view. Import into the table behind it",
            written_table(schema, &relation.name, dialect)
        )
        .into());
    }
    let can_ask = !args.yes && terminal::can_ask();
    let found = pairs(&rows.names, &args.map, relation, can_ask)?;
    let mut left_out = Vec::new();
    let mut targets = Vec::new();
    for (from, name) in rows.names.iter().enumerate() {
        let Some(Pair { to, .. }) = found.iter().find(|pair| pair.from == from) else {
            left_out.push((name.clone(), None));
            continue;
        };
        let column = &relation.columns[*to];
        let why = if column.generated.is_some() {
            Some("the database computes it")
        } else if column.identity == Some(Identity::Always) && dialect == Dialect::Oracle {
            Some("the database numbers it itself")
        } else {
            None
        };
        if why.is_some() {
            left_out.push((name.clone(), why));
            continue;
        }
        targets.push(Target {
            from,
            given_name: name.clone(),
            field: Field::new(catalog, dialect, &column.type_name).map_err(|error| {
                format!("`{}`: {error}. --map '{name}=' leaves it out", column.name)
            })?,
            column: column.clone(),
        });
    }
    if targets.is_empty() {
        return Err("no column of the file goes into the table".into());
    }
    let notes = check_missing(relation, &targets)?;
    Ok(Plan {
        schema: schema.to_owned(),
        table: relation.name.clone(),
        dialect,
        notes: notes
            .into_iter()
            .chain(note_numbers(&targets, dialect))
            .chain(note_parents(relation, &targets, dialect))
            .collect(),
        targets,
        left_out,
        create: None,
    })
}

/// Columns that the file doesn't have, and whether the table can do without them.
fn check_missing(relation: &Relation, targets: &[Target]) -> Result<Vec<String>, Failure> {
    let missing = relation.columns.iter().filter(|column| {
        let is_there = targets
            .iter()
            .any(|target| target.column.name == column.name);
        !is_there && column.generated.is_none()
    });
    let (mut needed, mut others) = (Vec::new(), Vec::new());
    for column in missing {
        let name = printable(&column.name);
        if let Some(default) = &column.default {
            others.push(format!("`{name}` ({})", printable(default)));
        } else if column.identity.is_some() {
            others.push(format!("`{name}` (numbered by the database)"));
        } else if column.nullable {
            others.push(format!("`{name}` (null)"));
        } else {
            needed.push(format!("`{name}`"));
        }
    }
    // A trigger can give them a value.
    if !needed.is_empty() && relation.triggers.is_empty() {
        return Err(format!(
            "the table needs values that the file doesn't have: {}",
            needed.join(", ")
        )
        .into());
    }
    let mut notes = Vec::new();
    if !needed.is_empty() {
        notes.push(format!(
            "The table needs {}, which the file doesn't have. Only a trigger can help.",
            needed.join(", ")
        ));
    }
    if !others.is_empty() {
        notes.push(format!("Not in the file: {}.", others.join(", ")));
    }
    if !relation.triggers.is_empty() {
        let names = relation
            .triggers
            .iter()
            .map(|trigger| format!("`{}`", printable(&trigger.name)));
        let names: Vec<String> = names.collect();
        notes.push(format!(
            "The table has triggers, which run for each row: {}.",
            names.join(", ")
        ));
    }
    Ok(notes)
}

/// SQLite has foreign keys, and looks after them only when it is told to.
fn note_parents(relation: &Relation, targets: &[Target], dialect: Dialect) -> Option<String> {
    let mut columns = relation.foreign_keys.iter().flat_map(|key| &key.columns);
    let column = columns.find(|name| targets.iter().any(|target| target.column.name == **name));
    let column = column.filter(|_| dialect == Dialect::Sqlite)?;
    Some(format!(
        "SQLite doesn't look whether the rows exist that `{}` points to, unless the connection has \
         `foreign-keys = \"true\"`.",
        printable(column)
    ))
}

/// Two of these databases go on counting where they were.
fn note_numbers(targets: &[Target], dialect: Dialect) -> Option<String> {
    if !matches!(dialect, Dialect::Postgres | Dialect::Oracle) {
        return None;
    }
    let is_numbered = |column: &RelationColumn| {
        let default = column.default.as_deref().unwrap_or_default();
        column.identity.is_some() || default.to_ascii_lowercase().contains("nextval")
    };
    let target = targets.iter().find(|target| is_numbered(&target.column))?;
    Some(format!(
        "`{}` gets its numbers from the file. The database goes on counting where it was, so a \
         later row without a number can get one that is taken.",
        printable(&target.column.name)
    ))
}

fn plan_new(
    args: &Args,
    catalog: &Catalog,
    dialect: Dialect,
    rows: &mut Rows,
    reading: &Reading,
) -> Result<Plan, Failure> {
    if let Ok((schema, relation)) = find_table(catalog, &args.table, dialect) {
        return Err(format!(
            "`{}` exists already. Leave out --create to import into it",
            written_table(schema, &relation.name, dialect)
        )
        .into());
    }
    let (schema, table) = new_table(&args.table, dialect)
        .ok_or_else(|| format!("{} is no name for a table", quoted(&args.table)))?;
    let mut guesses = vec![Guess::default(); rows.names.len()];
    while let Some(record) = rows.next()? {
        for (value, guess) in record.values.iter().zip(&mut guesses) {
            if let Some(given) = value.given() {
                let is_text = record.is_json && matches!(value, Value::Text(_));
                guess.add(given, is_text, reading);
            }
        }
    }
    rows.again()?;
    let version: String = catalog
        .server
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    let version = version.parse().unwrap_or(0);
    let maps = mapped(&rows.names, &args.map)?;
    let (mut targets, mut left_out, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    let mut lines: Vec<(String, String)> = Vec::new();
    for (from, ((name, map), guess)) in rows.names.iter().zip(maps).zip(&guesses).enumerate() {
        let column = match map {
            Some(Map { column: None, .. }) => {
                left_out.push((name.clone(), None));
                continue;
            }
            Some(Map {
                column: Some(column),
                ..
            }) => column,
            None => new_column(name.trim(), dialect),
        };
        check_name(&column, name, from, dialect)?;
        let taken = |(other, _): &(String, String)| other.to_lowercase() == column.to_lowercase();
        if lines.iter().any(taken) {
            return Err(format!(
                "two columns would have the name {}. --map gives one of them another",
                quoted(&column)
            )
            .into());
        }
        let type_name = guess.type_name(dialect, version);
        if guess.kept_zeros {
            notes.push(format!(
                "`{}` is a text, because some of its numbers have zeros in front.",
                printable(&column)
            ));
        }
        targets.push(Target {
            from,
            given_name: name.clone(),
            field: Field::new(catalog, dialect, &type_name)?,
            column: RelationColumn {
                name: column.clone(),
                type_name: type_name.clone(),
                nullable: true,
                ..RelationColumn::default()
            },
        });
        lines.push((column, type_name));
    }
    if targets.is_empty() {
        return Err("the file has no columns".into());
    }
    Ok(Plan {
        create: Some(create_table(&schema, &table, &lines, dialect)),
        schema,
        table,
        dialect,
        targets,
        left_out,
        notes,
    })
}

/// A database cuts a name that is too long without a word, and two of them can become the same.
fn check_name(column: &str, name: &str, from: usize, dialect: Dialect) -> Result<(), Failure> {
    let most = match dialect {
        Dialect::Postgres => 63,
        Dialect::Mysql => 64,
        Dialect::Oracle => 128,
        Dialect::Sqlite => usize::MAX,
    };
    if column.is_empty() {
        return Err(format!(
            "column {} of the file has no name. --map '{name}=column' gives it one",
            from + 1
        )
        .into());
    } else if column.len() > most || column.contains(char::is_control) {
        return Err(format!(
            "{} can't be the name of a column here. --map gives it another",
            quoted(column)
        )
        .into());
    }
    Ok(())
}

/// Makes a row for the table, or says what is wrong with it.
fn fit_row(
    record: &Record,
    plan: &Plan,
    reading: &Reading,
    mut note: impl FnMut(usize, Note),
    mut open: impl FnMut(usize, &str),
    mut problem: impl FnMut(&Target, String),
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
            Value::Text(text) => target
                .field
                .fit(querent_sql::fit::Given::Text(text), reading),
            Value::Json(text) => target
                .field
                .fit(querent_sql::fit::Given::Json(text), reading),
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
                    problem(
                        target,
                        "there is no value, and the column can't be null".to_owned(),
                    );
                }
                fitted.text.map(std::borrow::Cow::into_owned)
            }
            Err(misfit) => {
                problem(target, misfit);
                // Only to be looked at. With a problem, nothing goes to the database.
                value.given().map(|given| format!("✗ {}", given.text()))
            }
        });
    }
    row
}

/// Reads all rows and compares them with the table. The database only tells what it makes of single
/// values, and nothing of that stays.
async fn look(
    rows: &mut Rows,
    plan: &Plan,
    reading: &Reading,
    open: &mut OpenValues<'_>,
) -> Result<Look, Failure> {
    let mut look = Look::default();
    let is_shown = io::stderr().is_terminal();
    let mut shown = Instant::now();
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
            |target, text| problems.push(format!("{}: {text}", quoted(&target.given_name))),
        );
        for problem in problems {
            look.problem(record.line, problem);
        }
        if look.first.len() < FIRST_ROWS {
            look.first.push((record.line, row));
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

fn percent(done: u64, all: u64) -> u64 {
    (done * 100).checked_div(all).unwrap_or(100).min(100)
}

/// Shows on stderr what would happen.
fn show(args: &Args, format: Format, rows: &Rows, plan: &Plan, look: &Look, open: &[String]) {
    let kind = match format {
        Format::Csv => match rows.separator {
            '\t' => "CSV with tabs".to_owned(),
            separator => format!("CSV with `{separator}`"),
        },
        Format::Tsv => "TSV".to_owned(),
        Format::Json => "JSON".to_owned(),
        // `run` has refused the last one.
        Format::Jsonl | Format::Insert => "JSONL".to_owned(),
    };
    note_wrapped(&format!(
        "{} on `{}`, from {} ({kind}, {}, {})\n",
        printable(&plan.written()),
        args.connection,
        quoted(&args.file.display().to_string()),
        rows.encoding(),
        size(rows.size()),
    ));
    if let Some(create) = &plan.create {
        note!("{}\n", terminal::printable_lines(create));
    }
    note!("{}", table(plan, look));
    let mut notes = Vec::new();
    for (name, why) in &plan.left_out {
        if let Some(why) = why {
            notes.push(format!("{} of the file is left out: {why}.", quoted(name)));
        }
    }
    notes.extend(plan.notes.iter().cloned());
    for (at, missing) in rows.missing.iter().enumerate() {
        if *missing > 0 && plan.targets.iter().any(|target| target.from == at) {
            notes.push(format!(
                "{} is missing in {}, and null there.",
                quoted(&rows.names[at]),
                count_rows(*missing)
            ));
        }
    }
    if look.blank > 0 {
        notes.push(format!("{} without any value.", count_rows(look.blank)));
    }
    if rows.quoted > 0 {
        notes.push(format!(
            "{} in quotes, which become a part of it. If the file is from a spreadsheet, use \
             --format csv --separator tab.",
            count_values(rows.quoted)
        ));
    }
    for ((at, note), count) in &look.notes {
        notes.push(format!(
            "{}: {} {}.",
            quoted(&plan.targets[*at].given_name),
            count_values(*count),
            note.words()
        ));
    }
    notes.extend(open.iter().cloned());
    for text in notes {
        note_wrapped(&format!("- {text}"));
    }
    if look.problem_count > 0 {
        note_wrapped(&format!(
            "\nWhat doesn't fit: {}{} in {}",
            if look.has_more_problems {
                "at least "
            } else {
                ""
            },
            count_values(look.problem_count),
            count_rows(look.rows)
        ));
        for (line, problem) in &look.problems {
            note_wrapped(&format!("  line {line}, {}", printable(problem)));
        }
        let more = look.problem_count - look.problems.len() as u64;
        if more > 0 {
            note!("  and {} more", number(more));
        }
    }
    note!("");
}

fn count_values(count: u64) -> String {
    match count {
        1 => "1 value".to_owned(),
        count => format!("{} values", number(count)),
    }
}

/// The columns with their first values, one below the other: a file can have more of them than
/// a terminal is wide.
fn table(plan: &Plan, look: &Look) -> String {
    let column = |name: &str| Column {
        name: name.to_owned(),
        type_name: String::new(),
        kind: ValueKind::Text,
        source: None,
    };
    let mut names = vec![column("File"), column("Table"), column("Type")];
    names.extend(
        look.first
            .iter()
            .map(|(line, _)| column(&format!("Line {line}"))),
    );
    let shortened = |text: &str, most: usize| -> String {
        // A table shows line breaks and the like as signs.
        let text = printable(text);
        let mut short: String = text.chars().take(most).collect();
        if text.chars().count() > most {
            short.pop();
            short.push('…');
        }
        short
    };
    let cell = |text: String| querent_core::Cell::Text(text);
    let fixed: usize = {
        let longest = |text: &dyn Fn(&Target) -> usize| {
            let lengths = plan.targets.iter().map(text);
            lengths.max().unwrap_or(0).min(30)
        };
        longest(&|target| target.given_name.chars().count())
            + longest(&|target| target.column.name.chars().count())
            + longest(&|target| target.column.type_name.chars().count())
    };
    let gaps = 3 * (2 + look.first.len());
    let left = terminal::columns().saturating_sub(fixed + gaps);
    let most = (left / look.first.len().max(1)).clamp(8, 30);
    let mut lines: Vec<Row> = plan
        .targets
        .iter()
        .enumerate()
        .map(|(at, target)| {
            let mut line = vec![
                cell(shortened(&target.given_name, 30)),
                cell(shortened(&target.column.name, 30)),
                cell(shortened(&target.column.type_name, 30)),
            ];
            line.extend(look.first.iter().map(|(_, row)| match &row[at] {
                None => querent_core::Cell::Null,
                Some(text) if text.is_empty() => cell("''".to_owned()),
                Some(text) => cell(shortened(text, most)),
            }));
            line
        })
        .collect();
    for (name, _) in &plan.left_out {
        let mut line = vec![cell(shortened(name, 30)), cell("left out".to_owned())];
        line.resize_with(names.len(), || cell(String::new()));
        lines.push(line);
    }
    let mut output = Vec::new();
    // Writing into memory doesn't fail.
    let _ = write_table(&mut output, &names, &lines);
    String::from_utf8_lossy(&output).into_owned()
}

fn agree(args: &Args, rules: &ConnectionRules, plan: &Plan, rows: u64) -> Result<bool, Failure> {
    if args.yes {
        return Ok(true);
    }
    let what = format!(
        "Import {} into {} on `{}`?",
        count_rows(rows),
        plan.written(),
        args.connection
    );
    let question = if rules.production {
        format!(
            "`{}` is a production database, and this changes it. {what}",
            args.connection
        )
    } else {
        what
    };
    if !terminal::can_ask() {
        return Err("nobody is there to agree, so nothing was imported. Say --yes to do it".into());
    }
    Ok(terminal::confirm(&question)?)
}

/// The rows on their way into the database.
struct Load<'a> {
    client: &'a Client,
    plan: &'a Plan,
    reading: &'a Reading,
    look: &'a Look,
    started: Instant,
    is_shown: bool,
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
    async fn run(
        &self,
        params: ImportParams,
        rows: &mut Rows,
        stop: &mut Stop,
    ) -> Result<(), Failure> {
        let begun = self.client.request::<Import>(params);
        let mut begun = begun.map_err(|error| not_kept(error, self.plan))?;
        let begun = tokio::select! {
            begun = &mut begun => begun,
            () = stop.wait() => {
                begun.cancel();
                // It can have been faster, and must not go on all the same.
                begun.await?;
                return Err(CANCELLED.into());
            }
        };
        let import = begun
            .map_err(|error| match error {
                // Nobody has sent a row yet.
                ClientError::Closed => "the engine has ended. Nothing was imported".into(),
                error => self.not_begun(error),
            })?
            .import;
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
                |target, text| {
                    problem.get_or_insert(format!(
                        "line {}, {}: {text}",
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
                    return Ok((answer.await?, true));
                }
                _ = ticks.tick(), if self.is_shown => self.show(taken),
            }
        }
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
                    "line {line}, {}: {}",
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
                format!("line {line} ({})", values.join(", "))
            }
        };
        format!("the database refuses {place}\n{said}\n{left}").into()
    }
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
