//! `querent import`: the rows of a file into a table, all or none.
//!
//! The file is read twice. The first time every value is compared with the type of its column, and
//! the user sees what would happen. The second time the rows go into the database, in one
//! transaction, and only if the file is still the same at the end, they are kept.

mod advice;
mod columns;
mod load;
mod look;
mod open;
mod plan;
mod rows;
mod show;
mod text;

use std::{
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    time::Instant,
};

use encoding_rs::Encoding;
use querent_core::Access;
use querent_protocol::methods::{
    Close, CloseParams, ConnectionRules, ImportColumn, ImportParams, TableName,
};
use querent_sql::{
    Dialect,
    fit::{DayOrder, Numbers, Reading},
};
use tokio::time::timeout;

pub(crate) use self::advice::in_shell;
use self::{
    advice::{CENTURY, Change},
    columns::Map,
    load::{Load, REACTS},
    open::Open as OpenValues,
    plan::{Plan, plan_known, plan_new},
    rows::{Form, Rows},
};
use crate::{
    Failure, caller,
    client::{self, block_on},
    export::{
        Format, Stop, is_spreadsheet, progress_line, rows as count_rows, rules, seconds, separator,
    },
    question::{self, Answer},
    terminal::{self, note, note_wrapped, printable, quoted},
};

/// What a file can be. An export has one more, `insert`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Source {
    /// Comma separated values
    Csv,
    /// Values with tabs between them, as `querent export` writes them
    Tsv,
    /// One array with an object for each row
    Json,
    /// An object on each line
    Jsonl,
}

impl From<Source> for Format {
    fn from(source: Source) -> Self {
        match source {
            Source::Csv => Self::Csv,
            Source::Tsv => Self::Tsv,
            Source::Json => Self::Json,
            Source::Jsonl => Self::Jsonl,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Dates {
    /// 31/12/2024, 31.12.2024
    DayFirst,
    /// 12/31/2024
    MonthFirst,
}

/// Each paragraph is one line, because clap breaks them for the width of the terminal.
const ABOUT: &str = "\
Writes the rows of a file into a table, all of them or none.

Examples:

  querent import shop orders orders.csv
  querent import shop new_table orders.csv --create
  querent import shop orders german.csv --decimal-comma --dates day-first
  querent import shop orders old.csv --encoding windows-1254 --map 'Order no=id'

First the whole file is checked, and nothing is written yet: which of its columns goes into \
which of the table, how many rows there are, and which values don't fit. Then you are asked.

Columns are matched by their names. A value that the database would change is an error: a text \
that is too long, a number with too many digits, a date that can mean two days. In CSV, nothing \
between two separators is null, and \"\" is an empty text. TSV has `\\N` for null, as `querent \
export` writes it; a file with tabs from a spreadsheet is --format csv --separator tab.

The file can be UTF-8, or UTF-16 with a byte order mark. For others say --encoding, for example \
windows-1252 (Western Europe), windows-1254 (Turkish), windows-1250 (Central Europe), \
windows-1251 (Cyrillic), macintosh or utf-16le.

A minus in front of a year means the years before Christ as people count them, as Oracle writes \
them: -0044 is 44 BC. In ISO 8601 that would be 45 BC.";

/// Writes the rows of a file into a table, all of them or none.
#[derive(clap::Args)]
#[command(long_about = ABOUT)]
pub struct Args {
    /// Name of the connection
    connection: String,
    /// The table, such as `orders` or `shop.orders`
    table: String,
    /// The file to read
    file: PathBuf,
    /// By default, what the name of the file ends with
    #[arg(long, value_enum)]
    format: Option<Source>,
    /// Put a column of the file into a column of the table. Without a column, it is left out
    #[arg(long, value_name = "NAME=COLUMN", value_parser = columns::map)]
    map: Vec<Map>,
    /// Make the table first, with types that fit all values of the file
    #[arg(long)]
    create: bool,
    /// Between the values of CSV: one character, or `tab`. By default the one in the first line
    #[arg(long, value_name = "CHARACTER", value_parser = separator)]
    separator: Option<char>,
    /// Leave out this many lines at the beginning, such as a title above the names
    #[arg(
        long,
        value_name = "LINES",
        default_value_t = 0,
        hide_default_value = true
    )]
    skip: u64,
    /// The first line is a row already. The columns are then called 1, 2 and so on
    #[arg(long)]
    no_header: bool,
    /// The encoding of the file, if it isn't UTF-8
    #[arg(long, value_name = "NAME", value_parser = encoding)]
    encoding: Option<&'static Encoding>,
    /// Read 1.234,50 as 1234.50
    #[arg(long, conflicts_with = "thousands_comma")]
    decimal_comma: bool,
    /// Read 1,234.50 as 1234.50
    #[arg(long)]
    thousands_comma: bool,
    /// How dates such as 03/02/2024 are meant
    #[arg(long, value_enum, value_name = "ORDER")]
    dates: Option<Dates>,
    /// A year with two digits is one of the hundred from this one on. With 1950, 49 is 2049 and 50 is
    /// 1950
    #[arg(long, value_name = "YEAR", value_parser = clap::value_parser!(i64).range(1..=9900))]
    century_from: Option<i64>,
    /// The time zone of times that don't say it, such as +01:00 or UTC
    #[arg(long, value_name = "ZONE", value_parser = zone, allow_hyphen_values = true)]
    time_zone: Option<i32>,
    /// Round numbers and times that have more digits than their column, and leave out the time in a
    /// column for dates
    #[arg(long)]
    round: bool,
    /// A word that means true, such as ja. Can be given several times
    #[arg(long = "true", value_name = "WORD")]
    yes_words: Vec<String>,
    /// A word that means false, such as nein. Can be given several times
    #[arg(long = "false", value_name = "WORD")]
    no_words: Vec<String>,
    /// A text that stands for null, such as NULL or 0000-00-00. Can be given several times
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    null: Vec<String>,
    /// Nothing between two separators is an empty text, not null
    #[arg(long)]
    empty_text: bool,
    /// Import without asking
    #[arg(long)]
    yes: bool,
}

impl Args {
    fn form(&self) -> Form {
        Form {
            separator: self.separator,
            has_header: !self.no_header,
            nulls: self.null.clone(),
            empty_is_text: self.empty_text,
            skip: self.skip,
            has_maps: !self.map.is_empty(),
        }
    }

    fn reading(&self) -> Reading {
        let folded = |words: &[String]| -> Vec<String> {
            words
                .iter()
                .map(|word| word.trim().to_lowercase())
                .collect()
        };
        Reading {
            numbers: match (self.decimal_comma, self.thousands_comma) {
                (true, _) => Numbers::DecimalComma,
                (_, true) => Numbers::ThousandsComma,
                _ => Numbers::Point,
            },
            dates: self.dates.map(|dates| match dates {
                Dates::DayFirst => DayOrder::DayFirst,
                Dates::MonthFirst => DayOrder::MonthFirst,
            }),
            century_from: self.century_from,
            zone: self.time_zone,
            round: self.round,
            yes: folded(&self.yes_words),
            no: folded(&self.no_words),
        }
    }

    /// As if it had been typed.
    fn apply(&mut self, change: &Change) {
        match change {
            Change::Numbers(numbers) => {
                self.decimal_comma = *numbers == Numbers::DecimalComma;
                self.thousands_comma = *numbers == Numbers::ThousandsComma;
            }
            Change::Dates(DayOrder::DayFirst) => self.dates = Some(Dates::DayFirst),
            Change::Dates(DayOrder::MonthFirst) => self.dates = Some(Dates::MonthFirst),
            Change::Round => self.round = true,
            Change::Null(text) => self.null.push(text.clone()),
            Change::True(word) => self.yes_words.push(word.clone()),
            Change::False(word) => self.no_words.push(word.clone()),
            Change::NoHeader => self.no_header = true,
            Change::Map(map) => self.map.push(map.clone()),
            Change::Century => self.century_from = Some(CENTURY),
            // Nobody has said the value.
            Change::Zone => {}
        }
    }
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

/// What can be said about the file by its name alone.
fn check_name(args: &Args) -> Result<(), Failure> {
    let shown = quoted(&args.file.display().to_string());
    if args.file.as_os_str() == "-" {
        return Err(
            "an import reads its file twice, so it can't come from a pipe. Write it into a file \
             first"
                .into(),
        );
    }
    if let Err(error) = std::fs::metadata(&args.file) {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(format!("{shown} can't be read: {error}").into());
        }
        let hint = if Path::new(&args.table).is_file() {
            let words =
                [&args.connection, &*args.file.to_string_lossy(), &args.table].map(in_shell);
            format!(
                ". The table comes first. Did you mean `querent import {}`?",
                words.join(" ")
            )
        } else {
            String::new()
        };
        return Err(format!("there is no file {shown}{hint}").into());
    }
    if is_spreadsheet(&args.file) {
        return Err(format!(
            "{shown} is a spreadsheet, not text. Save the sheet as \"CSV UTF-8\" and import that"
        )
        .into());
    }
    Ok(())
}

pub fn run(args: Args) -> Result<(), Failure> {
    caller::refuse_agents("import")?;
    check_name(&args)?;
    let name = args.file.file_name().and_then(|name| name.to_str());
    let format = args
        .format
        .map(Format::from)
        .or_else(|| Format::of_file(name?));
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
        (args.skip > 0, "--skip", is_text, "CSV and TSV"),
    ] {
        if is_given && !fits {
            return Err(format!("{option} is only for {formats}").into());
        }
    }
    let reading = args.reading();
    if let Some(word) = reading.yes.iter().find(|word| reading.no.contains(word)) {
        return Err(format!(
            "`{}` can't mean both true and false. Say it with --true or with --false",
            printable(word)
        )
        .into());
    }
    // Before anything is connected: most mistakes are in the file.
    let rows = Rows::open(&args.file, format, args.encoding, args.form())?;
    block_on(import(args, format, rows))?
}

async fn import(mut args: Args, format: Format, mut rows: Rows) -> Result<(), Failure> {
    let client = client::connect().await?;
    let opened = client::open(&client, &args.connection).await?;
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
    if rules.production {
        show::production(&args.connection);
    }
    let known = match args.create {
        true => plan::Known {
            catalog: plan::catalog(&client, &args.connection, true).await?,
            structure: None,
            rows: None,
        },
        false => plan::known(&client, &args, opened.session, dialect).await?,
    };
    // As it was typed, for the command that somebody can copy.
    let typed: Vec<String> = std::env::args().skip(1).collect();
    let can_ask = !args.yes && terminal::can_ask();
    let mut said: Vec<Change> = Vec::new();
    let mut answers: Vec<Map> = Vec::new();
    let (plan, reading, look) = loop {
        let reading = args.reading();
        let plan = if args.create {
            plan_new(&args, &known.catalog, dialect, &mut rows, &reading)?
        } else {
            let plan = plan_known(&args, &known.catalog, dialect, &mut rows, &mut answers)?;
            let Some(plan) = plan else {
                args.apply(&Change::NoHeader);
                said.push(Change::NoHeader);
                rows = Rows::open(&args.file, format, args.encoding, args.form())?;
                continue;
            };
            plan
        };
        let mut open = OpenValues::new(&client, opened.session, &plan, args.round);
        let look = look::look(&mut rows, &plan, &reading, &mut open).await?;
        let there = known.rows.as_deref();
        show::plan(&args, format, &rows, &plan, &look, there, &open.notes());
        if look.groups.is_empty() {
            break (plan, reading, look);
        }
        // Reading it again for the advice counts from the beginning.
        let advice = advice::advise(&mut rows, &plan, &look, &reading)?;
        show::problems(&rows, &look, &advice);
        if can_ask && advice.solves_all {
            let question = show::question(&advice.changes, &reading);
            if question::confirm(&question, true)? == Answer::Yes {
                note!("");
                for change in advice.changes {
                    if let Change::Null(text) = &change {
                        rows.add_null(text);
                    }
                    args.apply(&change);
                    // The newer one counts, as in `--dates`.
                    said.retain(|before| !before.is_replaced_by(&change));
                    said.push(change);
                }
                continue;
            }
        }
        said.extend(answers.into_iter().map(Change::Map));
        show::commands(&typed, &said, &advice);
        return Err("nothing was imported, because not all values fit".into());
    };
    if look.rows == 0 {
        return Err("the file has no rows, so nothing was imported".into());
    }
    match agree(&args, &rules, &plan, look.rows)? {
        Answer::Yes => {}
        Answer::No => return Err("nothing was imported".into()),
        Answer::Left => return Err("cancelled. Nothing was imported".into()),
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
        structure: known.structure,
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
        unit: rows.unit,
    };
    let begun = load.begin(params, &mut stop).await;
    let has_begun = begun.is_ok();
    let done = match begun {
        Ok(import) => load.run(import, &mut rows, &mut stop).await,
        Err(failure) => Err(failure),
    };
    if done.is_err() {
        let session = opened.session;
        if let Ok(closed) = client.request::<Close>(CloseParams { session }) {
            if has_begun {
                // The answer comes when everything is taken back.
                let _ = closed.await;
            } else {
                // There is nothing to take back, and the database may still not react.
                let _ = timeout(REACTS, closed).await;
            }
        }
    }
    if load.is_shown {
        progress_line("");
    }
    done?;
    note_wrapped(&format!(
        "{} imported into {} on `{}` ({})",
        count_rows(look.rows),
        printable(&plan.written()),
        args.connection,
        seconds(started.elapsed())
    ));
    Ok(())
}

fn agree(args: &Args, rules: &ConnectionRules, plan: &Plan, rows: u64) -> Result<Answer, Failure> {
    if args.yes {
        return Ok(Answer::Yes);
    }
    if !terminal::can_ask() {
        return Err("nobody is there to agree, so nothing was imported. Say --yes to do it".into());
    }
    let production = if rules.production {
        ", a PRODUCTION database"
    } else {
        ""
    };
    let question = format!(
        "Import {} into {} on `{}`{production}?",
        count_rows(rows),
        plan.written(),
        args.connection
    );
    Ok(question::confirm(&question, false)?)
}
