//! `querent export`: a table or the rows of a statement as a file of any size. The rows go
//! through one after the other, so a slow disk slows down the database and fills no memory.

mod file;
mod format;

use std::{
    fs::File,
    io::{self, IsTerminal, Read, Write},
    os::fd::AsFd,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use querent_core::{
    Column, DatabaseKind, Notice, Row,
    catalog::{Catalog, Identity, Relation, RelationColumn, RelationKind},
};
use querent_protocol::{
    Client, ClientError,
    methods::{
        CatalogParams, ConnectionRules, Connections, Empty, GetCatalog, More, MoreParams,
        Read as ReadRows, ReadParams, Run, RunParams,
    },
};
use querent_sql::{
    Dialect, find_table, fit::Field, is_table_name, new_table, written_name, written_table,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    time::{MissedTickBehavior, interval},
};

pub use self::format::Format;
use self::{
    file::NewFile,
    format::{Inserts, Options, Writer},
};
use crate::{
    Failure, caller,
    client::{self, block_on},
    import::in_shell,
    interrupt::Caught,
    run::{describe, print_notices},
    terminal::{self, note, note_wrapped},
};

/// Each paragraph is one line, because clap breaks them for the width of the terminal.
const ABOUT: &str = "\
Writes a table, or the rows of a statement, into a file.

Examples:

  querent export shop orders -o orders.csv
  querent export shop orders -o orders.csv --excel --decimal-comma
  querent export shop 'select * from orders where total > 100' -o large.json
  querent export shop orders -o orders.sql

The rows go straight from the database into the file, so there can be any number of them. The \
file appears only when it is complete, and only you can read it.

Values are written as the database writes them, dates as 2024-01-31 12:30:00. NULL is nothing \
at all in CSV, where an empty text is \"\", `\\N` in TSV, and null in JSON. Bytes are written as \
hexadecimal digits, such as \\x0aff (PostgreSQL), 0x0AFF (MySQL, MariaDB, Oracle) or X'0AFF' \
(SQLite).

For Excel, add --excel, or it shows letters such as é wrong. A German or Turkish Excel, and any \
other that writes 1.234,50, needs --excel --decimal-comma.

A spreadsheet computes a cell that begins with =, +, - or @, also when the text comes from a \
stranger. The file has the values as they are, and a note says how many there are; --no-formulas \
puts a ' in front of them. Excel also drops zeros at the beginning of a number and all digits \
after the 15th, which no file can prevent.";

/// Writes a table, or the rows of a statement, into a file.
#[derive(clap::Args)]
#[command(long_about = ABOUT)]
pub struct Args {
    /// Name of the connection
    connection: String,
    /// A table or view, such as `orders` or `shop.orders`, one statement that only reads, or `-` to
    /// read the statement from stdin
    #[arg(value_name = "TABLE OR STATEMENT", allow_hyphen_values = true)]
    what: String,
    /// What is typed without `-o`, or a statement without quotes. Only for a better error.
    #[arg(hide = true, num_args = 0.., allow_hyphen_values = false)]
    extra: Vec<String>,
    /// By default, what the name of the file ends with, else csv
    #[arg(long, value_enum)]
    format: Option<Format>,
    /// The file to write, instead of stdout. `-` is stdout too
    #[arg(long, short, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Replace a file that is there already without asking
    #[arg(long, requires = "output")]
    force: bool,
    /// Between the values of CSV: one character, or `tab`. By default a comma, and a semicolon with
    /// --decimal-comma
    #[arg(long, value_name = "CHARACTER", value_parser = separator)]
    separator: Option<char>,
    /// Where --format insert puts the rows of a statement. A table is its own target
    #[arg(long, value_name = "TABLE")]
    table: Option<String>,
    /// Leave out the line with the names of the columns
    #[arg(long)]
    no_header: bool,
    /// Begin the file with the mark that Excel needs to read all letters
    #[arg(long)]
    excel: bool,
    /// Write numbers as 1234,50, for a spreadsheet that expects them so
    #[arg(long)]
    decimal_comma: bool,
    /// Put a ' in front of texts that a spreadsheet would compute
    #[arg(long)]
    no_formulas: bool,
}

pub(crate) fn separator(text: &str) -> Result<char, String> {
    let mut chars = text.chars();
    match (text, chars.next(), chars.next()) {
        ("tab" | "\\t", ..) => Ok('\t'),
        (_, Some('"' | '\n' | '\r'), None) => Err("this has another meaning in CSV".to_owned()),
        (_, Some(char), None) => Ok(char),
        _ => Err("it has to be one character, or `tab`".to_owned()),
    }
}

/// Files that hold more than text. Querent writes and reads none of them.
pub(crate) fn is_spreadsheet(path: &Path) -> bool {
    let end = path.extension().unwrap_or_default().to_ascii_lowercase();
    ["xlsx", "xlsm", "xlsb", "xls", "ods", "numbers"]
        .iter()
        .any(|known| end == *known)
}

/// What was typed can't be meant like that.
fn check_words(args: &Args) -> Result<(), Failure> {
    match &args.extra[..] {
        [] => {}
        [file] if args.output.is_none() => {
            return Err(format!("Did you mean `-o {}`?", in_shell(file)).into());
        }
        _ => {
            return Err(
                "there is more than a table. A statement needs quotes around it, such as \
                        'select * from orders'"
                    .into(),
            );
        }
    }
    if let Some(path) = args.output.as_deref().filter(|path| is_spreadsheet(path)) {
        return Err(format!(
            "Querent can't write spreadsheets, but text that they open. Try `-o {} --excel`, and \
             add --decimal-comma for a German or Turkish Excel",
            in_shell(&path.with_extension("csv").to_string_lossy())
        )
        .into());
    }
    Ok(())
}

pub fn run(mut args: Args) -> Result<(), Failure> {
    caller::refuse_agents("export")?;
    check_words(&args)?;
    args.output = args.output.filter(|path| path.as_os_str() != "-");
    let options = options(&args)?;
    let what = if args.what == "-" {
        let mut text = String::new();
        io::stdin().read_to_string(&mut text)?;
        text
    } else {
        args.what.clone()
    };
    // Before anything is connected, so that nobody waits for a question.
    let file = args
        .output
        .as_deref()
        .map(|path| NewFile::create(path, args.force))
        .transpose()?;
    block_on(export(args, what, options, file))?
}

fn options(args: &Args) -> Result<Options, Failure> {
    let by_name = args.output.as_deref().and_then(|path| {
        let name = path.file_name()?.to_str()?;
        Format::of_file(name)
    });
    let format = args.format.or(by_name).unwrap_or(Format::Csv);
    let is_text = matches!(format, Format::Csv | Format::Tsv);
    for (is_given, option, fits, formats) in [
        (
            args.separator.is_some(),
            "--separator",
            format == Format::Csv,
            "CSV",
        ),
        (args.no_header, "--no-header", is_text, "CSV and TSV"),
        (args.no_formulas, "--no-formulas", is_text, "CSV and TSV"),
        (args.excel, "--excel", is_text, "CSV and TSV"),
        (
            args.decimal_comma,
            "--decimal-comma",
            is_text,
            "CSV and TSV",
        ),
        (
            args.table.is_some(),
            "--table",
            format == Format::Insert,
            "--format insert",
        ),
    ] {
        if is_given && !fits {
            return Err(format!("{option} is only for {formats}").into());
        }
    }
    Ok(Options {
        format,
        separator: args
            .separator
            .unwrap_or(if args.decimal_comma { ';' } else { ',' }),
        header: !args.no_header,
        byte_order_mark: args.excel,
        decimal_comma: args.decimal_comma,
        no_formulas: args.no_formulas,
    })
}

/// Which statement reads the rows.
struct Order {
    sql: String,
    /// Columns whose numbers are read as longer ones, because the database rounds them otherwise.
    singles: Vec<usize>,
    /// How many rows the database believes to have.
    estimate: Option<u64>,
    is_table: bool,
    inserts: Option<Inserts>,
    notes: Vec<String>,
}

async fn export(
    args: Args,
    what: String,
    options: Options,
    file: Option<NewFile>,
) -> Result<(), Failure> {
    let client = client::connect().await?;
    let opened = client::open(&client, &args.connection).await?;
    let rules = rules(&client, &args.connection).await?;
    let mut order = order(
        &client,
        &args,
        (opened.session, rules.kind),
        &what,
        options.format,
    )
    .await?;
    let mut stop = Stop::new()?;
    let params = ReadParams {
        session: opened.session,
        sql: order.sql.clone(),
    };
    let mut answer = client.request::<ReadRows>(params)?;
    let read = tokio::select! {
        read = &mut answer => read,
        () = stop.wait() => {
            answer.cancel();
            // It can have been faster, and must not go on all the same.
            answer.await.map_err(|error| failed(error, &order.sql))?;
            return Err("cancelled".into());
        }
    };
    let read = read.map_err(|error| failed(error, &order.sql))?;
    if options.format == Format::Insert && order.inserts.is_none() {
        order.inserts = Some(into_table(&args, rules.kind, &read.columns)?);
    }
    let inserts = order.inserts.take();
    let writer = Writer::new(options, rules.kind, &read.columns, &order.singles, inserts);
    if !order.is_table && rules.kind == DatabaseKind::Mysql {
        note_rounded(&read.columns);
    }
    let started = Instant::now();
    let has_file = file.is_some();
    // Also with `> orders.csv`. A pipe has a reader of its own, who may write to the terminal too.
    let is_file = has_file || is_regular_file(&io::stdout());
    let mut progress = Progress::new(is_file, order.estimate, started);
    let (batches, inbox) = mpsc::channel::<Vec<Row>>(2);
    let (counts, counted) = mpsc::unbounded_channel();
    progress.counted = Some(counted);
    let mut writing = tokio::task::spawn_blocking(move || write(writer, inbox, file, &counts));
    let reading = MoreParams {
        reading: read.reading,
    };
    let passed = pass_on(
        &client,
        reading,
        batches,
        &mut stop,
        &mut progress,
        &order.sql,
    )
    .await;
    let ended = match passed {
        Ok(notices) => tokio::select! {
            written = &mut writing => Ok((written, notices)),
            () = stop.wait() => Err("the statement was cancelled".into()),
        },
        Err(error) => Err(error),
    };
    let (written, notices) = match ended {
        Ok(ended) => ended,
        Err(error) => {
            // The unfinished file goes with the writer. Without a file, somebody may have stopped to
            // read, and then the writer never ends.
            if has_file {
                let _ = writing.await;
            } else if is_file {
                progress.clear();
                note!("The file isn't complete.");
            }
            return Err(error);
        }
    };
    progress.clear();
    let done = match written.map_err(|_| "writing the file crashed")? {
        // As with `querent export ... | head`.
        Err(error) if args.output.is_none() && error.kind() == io::ErrorKind::BrokenPipe => {
            return Ok(());
        }
        done => done.map_err(|error| match &args.output {
            Some(path) => format!(
                "{} can't be written: {error}",
                terminal::quoted(&path.display().to_string())
            ),
            None => format!("the rows can't be written: {error}"),
        })?,
    };
    let Done {
        writer,
        file,
        bytes,
    } = done;
    if let (Some(file), Some(path)) = (file, &args.output) {
        file.finish()?;
        note!(
            "{} in {} ({}, {})",
            rows(writer.rows),
            terminal::quoted(&path.display().to_string()),
            size(bytes),
            seconds(started.elapsed()),
        );
    } else if is_file && io::stderr().is_terminal() {
        note!(
            "{} ({}, {})",
            rows(writer.rows),
            size(bytes),
            seconds(started.elapsed()),
        );
    }
    print_notices(&notices);
    for text in &order.notes {
        note_wrapped(text);
    }
    remarks(&writer, options);
    Ok(())
}

fn is_regular_file(stream: &impl AsFd) -> bool {
    let file = stream.as_fd().try_clone_to_owned().map(File::from);
    file.and_then(|file| file.metadata())
        .is_ok_and(|about| about.is_file())
}

/// Gives the rows of the database to the writer.
async fn pass_on(
    client: &Client,
    reading: MoreParams,
    batches: mpsc::Sender<Vec<Row>>,
    stop: &mut Stop,
    progress: &mut Progress,
    sql: &str,
) -> Result<Vec<Notice>, Failure> {
    let mut ticks = interval(Duration::from_millis(100));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Asked for before the rows from before are written, so that both sides have work.
    let mut next = client.request::<More>(reading)?;
    loop {
        let more = tokio::select! {
            more = &mut next => more,
            () = stop.wait() => {
                next.cancel();
                progress.clear();
                let answer = next.await;
                return Err(match answer {
                    Err(error) => failed(error, sql),
                    Ok(_) => "cancelled".into(),
                });
            }
            _ = ticks.tick() => {
                progress.show();
                continue;
            }
        };
        let more = more.map_err(|error| {
            progress.clear();
            failed(error, sql)
        })?;
        if !more.done {
            next = client.request::<More>(reading)?;
        }
        let mut sent = Box::pin(batches.send(more.rows));
        let written = loop {
            tokio::select! {
                sent = &mut sent => break sent.is_ok(),
                () = stop.wait() => {
                    // Whoever reads from here may have stopped to do so.
                    progress.clear();
                    return Err("the statement was cancelled".into());
                }
                _ = ticks.tick() => progress.show(),
            }
        };
        if more.done || !written {
            return Ok(more.notices);
        }
    }
}

/// What the file can't keep, or what somebody should know before they open it.
fn remarks(writer: &Writer, options: Options) {
    if writer.formulas > 0 {
        let count = writer.formulas;
        let what = if count == 1 {
            "text begins"
        } else {
            "texts begin"
        };
        note_wrapped(&if options.no_formulas {
            format!("{count} {what} with =, +, - or @ and got a ' in front.")
        } else {
            format!(
                "{count} {what} with =, +, - or @, which a spreadsheet may compute. --no-formulas \
                 puts a ' in front."
            )
        });
    }
    if writer.json_nulls > 0 {
        note_wrapped(&format!(
            "JSON values that are `null` ({}) look like NULL in this file. CSV keeps them apart.",
            writer.json_nulls
        ));
    }
}

fn note_rounded(columns: &[Column]) {
    let names: Vec<String> = columns
        .iter()
        .filter(|column| column.type_name.starts_with("float"))
        .map(|column| terminal::quoted(&column.name))
        .collect();
    if !names.is_empty() {
        note_wrapped(&format!(
            "The database shows only six digits of a `float`: {}. `x + 0e0` in the statement gives \
             all of them, and an export of the whole table has them.",
            names.join(", ")
        ));
    }
}

fn failed(error: ClientError, sql: &str) -> Failure {
    if let ClientError::Rpc(error) = &error {
        print_notices(&error.notices());
    }
    describe(error, sql)
}

pub(crate) async fn rules(client: &Client, connection: &str) -> Result<ConnectionRules, Failure> {
    let known = client.request::<Connections>(Empty {})?.await?.connections;
    let found = known.into_iter().find(|info| info.name == connection);
    let rules = found.and_then(|info| info.rules);
    Ok(rules.ok_or("the engine can't tell what kind of database this is")?)
}

/// Turns the name of a table into a statement that reads all of it.
async fn order(
    client: &Client,
    args: &Args,
    (session, kind): (u64, DatabaseKind),
    what: &str,
    format: Format,
) -> Result<Order, Failure> {
    let statement = || Order {
        sql: what.to_owned(),
        singles: Vec::new(),
        estimate: None,
        is_table: false,
        inserts: None,
        notes: Vec::new(),
    };
    let Some(dialect) = Dialect::of(kind).filter(|_| is_table_name(what)) else {
        return Ok(statement());
    };
    // The columns are named in the statement, so they have to be those of now.
    let params = CatalogParams {
        connection: args.connection.clone(),
        refresh: true,
    };
    let catalog = client::request::<GetCatalog>(client, params).await?;
    match find_table(&catalog, what, dialect) {
        Ok((schema, relation)) => {
            let table = written_table(schema, &relation.name, dialect);
            let (mut relation, mut notes) = (relation.clone(), Vec::new());
            let mut inserts = None;
            if format == Format::Insert {
                leave_out_computed(&mut relation, dialect, &mut notes);
                inserts = Some(into_itself(args, &catalog, &relation, &table, dialect)?);
            }
            notes.extend(children(client, session, &relation, &table, kind).await?);
            let (columns, singles) = columns(&relation, dialect, kind);
            Ok(Order {
                inserts,
                notes,
                sql: format!("select {columns} from {table}"),
                singles,
                estimate: relation.row_estimate.filter(|rows| *rows > 0),
                is_table: true,
            })
        }
        // Such as `delete from orders`, which the engine then refuses with a better reason.
        Err(_) if what.trim().contains(char::is_whitespace) => Ok(statement()),
        Err(error) => Err(error.into()),
    }
}

/// In PostgreSQL a table can have the rows of others below it. Partitions are left out: they are
/// what the table consists of, and nobody expects its rows without theirs.
async fn children(
    client: &Client,
    session: u64,
    relation: &Relation,
    table: &str,
    kind: DatabaseKind,
) -> Result<Option<String>, Failure> {
    if kind != DatabaseKind::Postgres || relation.kind != RelationKind::Table {
        return Ok(None);
    }
    let sql = format!(
        "select i.inhrelid::pg_catalog.regclass from pg_catalog.pg_inherits i \
         join pg_catalog.pg_class c on c.oid = i.inhrelid \
         where i.inhparent = '{}'::pg_catalog.regclass and not c.relispartition order by 1",
        table.replace('\'', "''")
    );
    let params = RunParams {
        // It only reads, whatever its text looks like.
        confirmed: true,
        ..RunParams::new(session, sql.clone())
    };
    let found = client.request::<Run>(params)?.await;
    let found = found.map_err(|error| describe(error, &sql))?;
    let names = found.rows.iter().flatten().filter_map(|cell| cell.as_str());
    let names: Vec<String> = names
        .map(|name| format!("`{}`", terminal::printable(name)))
        .collect();
    Ok((!names.is_empty()).then(|| {
        format!(
            "The file also has the rows of the tables below this one: {}. `select * from only \
             {table}` has its own alone.",
            names.join(", ")
        )
    }))
}

/// Nobody can insert these.
fn leave_out_computed(relation: &mut Relation, dialect: Dialect, notes: &mut Vec<String>) {
    relation.columns.retain(|column| {
        let is_numbered = column.identity == Some(Identity::Always) && dialect == Dialect::Oracle;
        let is_left_out = column.generated.is_some() || is_numbered;
        if is_left_out {
            notes.push(format!(
                "{} is left out, because the database fills it itself.",
                terminal::quoted(&column.name)
            ));
        }
        !is_left_out
    });
}

fn into_itself(
    args: &Args,
    catalog: &Catalog,
    relation: &Relation,
    table: &str,
    dialect: Dialect,
) -> Result<Inserts, Failure> {
    let table = match &args.table {
        Some(other) => target(other, dialect)?,
        None => table.to_owned(),
    };
    let columns = relation.columns.iter();
    let mut inserts = inserts(
        catalog,
        &table,
        columns.map(|column| (&*column.name, &*column.type_name)),
        dialect,
    )?;
    let is_numbered = |column: &RelationColumn| column.identity == Some(Identity::Always);
    if dialect == Dialect::Postgres && relation.columns.iter().any(is_numbered) {
        inserts.start += " overriding system value";
    }
    Ok(inserts)
}

/// For the rows of a statement, whose columns have the types that the database tells.
fn into_table(args: &Args, kind: DatabaseKind, columns: &[Column]) -> Result<Inserts, Failure> {
    let table = args.table.as_deref().ok_or(
        "--format insert needs to know where the rows of a statement go. Add --table with a name",
    )?;
    let dialect = Dialect::of(kind).ok_or("this database has no `insert`")?;
    inserts(
        &Catalog::default(),
        &target(table, dialect)?,
        columns
            .iter()
            .map(|column| (&*column.name, &*column.type_name)),
        dialect,
    )
}

fn target(name: &str, dialect: Dialect) -> Result<String, Failure> {
    let (schema, table) = new_table(name, dialect)
        .ok_or_else(|| format!("{} is no name for a table", terminal::quoted(name)))?;
    Ok(written_table(&schema, &table, dialect))
}

fn inserts<'a>(
    catalog: &Catalog,
    table: &str,
    columns: impl Iterator<Item = (&'a str, &'a str)>,
    dialect: Dialect,
) -> Result<Inserts, Failure> {
    let (mut names, mut fields) = (Vec::new(), Vec::new());
    for (name, type_name) in columns {
        let field = Field::new(catalog, dialect, type_name)
            .map_err(|_| format!("a `{type_name}` can't be written as SQL. Leave out `{name}`"))?;
        fields.push(field);
        names.push(written_name(name, dialect));
    }
    Ok(Inserts {
        start: format!("insert into {table} ({})", names.join(", ")),
        fields,
        one_by_one: dialect == Dialect::Oracle,
        is_mysql: dialect == Dialect::Mysql,
    })
}

/// What stands behind `select`. A `*` would leave out invisible columns.
///
/// MySQL shows only six digits of a `float`. As a double number, it has all of them.
fn columns(relation: &Relation, dialect: Dialect, kind: DatabaseKind) -> (String, Vec<usize>) {
    let is_single = |type_name: &str| {
        dialect == Dialect::Mysql && type_name.to_ascii_lowercase().starts_with("float")
    };
    let columns = &relation.columns;
    // The demo database understands nothing else.
    if columns.is_empty() || kind == DatabaseKind::Demo {
        return ("*".to_owned(), Vec::new());
    }
    let mut singles = Vec::new();
    let mut names = Vec::new();
    for (at, column) in columns.iter().enumerate() {
        let name = written_name(&column.name, dialect);
        if is_single(&column.type_name) {
            singles.push(at);
            names.push(format!("{name} + 0e0 as {name}"));
        } else {
            names.push(name);
        }
    }
    (names.join(", "), singles)
}

struct Done {
    writer: Writer,
    file: Option<NewFile>,
    bytes: u64,
}

/// On a thread of its own, because a pipe can make it wait for as long as it likes.
fn write(
    mut writer: Writer,
    mut inbox: mpsc::Receiver<Vec<Row>>,
    mut file: Option<NewFile>,
    counts: &mpsc::UnboundedSender<(u64, u64)>,
) -> io::Result<Done> {
    let mut bytes = 0;
    let is_terminal = file.is_none() && io::stdout().is_terminal();
    let mut put = |writer: &mut Writer, file: &mut Option<NewFile>| -> io::Result<()> {
        bytes += writer.text.len() as u64;
        match file {
            Some(file) => file.write_all(writer.text.as_bytes())?,
            // A value can hold what moves the cursor or worse.
            None if is_terminal => {
                let is_bad = |c: char| c.is_control() && c != '\n' && c != '\t';
                let text = querent_core::text::escape(&writer.text, is_bad, |c| {
                    c.escape_default().to_string()
                });
                io::stdout().write_all(text.as_bytes())?;
            }
            None => io::stdout().write_all(writer.text.as_bytes())?,
        }
        writer.text.clear();
        let _ = counts.send((writer.rows, bytes));
        Ok(())
    };
    while let Some(rows) = inbox.blocking_recv() {
        writer.write(&rows).map_err(io::Error::other)?;
        put(&mut writer, &mut file)?;
    }
    writer.end();
    put(&mut writer, &mut file)?;
    io::stdout().flush()?;
    Ok(Done {
        writer,
        file,
        bytes,
    })
}

/// Ctrl-C, and the signals of whoever closes the window or stops the program. The file has to go in
/// all these cases.
pub(crate) struct Stop {
    caught: Caught,
    ends: [tokio::signal::unix::Signal; 2],
}

impl Stop {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            caught: Caught::new()?,
            ends: [
                signal(SignalKind::terminate())?,
                signal(SignalKind::hangup())?,
            ],
        })
    }

    pub async fn wait(&mut self) {
        let [terminate, hangup] = &mut self.ends;
        tokio::select! {
            () = self.caught.next() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
    }
}

/// A line on the terminal that says how far it is.
struct Progress {
    is_shown: bool,
    has_line: bool,
    estimate: Option<u64>,
    started: Instant,
    /// Rows and bytes that are written.
    counted: Option<mpsc::UnboundedReceiver<(u64, u64)>>,
}

impl Progress {
    fn new(has_file: bool, estimate: Option<u64>, started: Instant) -> Self {
        Self {
            is_shown: has_file && io::stderr().is_terminal(),
            has_line: false,
            estimate,
            started,
            counted: None,
        }
    }

    fn show(&mut self) {
        let mut last = None;
        if let Some(counted) = &mut self.counted {
            while let Ok(count) = counted.try_recv() {
                last = Some(count);
            }
        }
        let Some((done, bytes)) = last.filter(|_| self.is_shown) else {
            return;
        };
        // What the database guesses is often too low, and then it says nothing.
        let of = match self.estimate {
            Some(estimate) if estimate >= done => format!(" of about {}", number(estimate)),
            _ => String::new(),
        };
        self.has_line = true;
        progress_line(&format!(
            "{}{of}, {}, {}",
            rows(done),
            size(bytes),
            seconds(self.started.elapsed())
        ));
    }

    fn clear(&mut self) {
        if std::mem::take(&mut self.has_line) {
            progress_line("");
        }
    }
}

/// In place of the one before.
pub(crate) fn progress_line(text: &str) {
    let width = terminal::columns().saturating_sub(1);
    let text: String = text.chars().take(width).collect();
    terminal::write_as_is(&format!("\r\x1b[K{text}"));
}

pub(crate) fn number(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

pub(crate) fn rows(count: u64) -> String {
    match count {
        1 => "1 row".to_owned(),
        count => format!("{} rows", number(count)),
    }
}

pub(crate) fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

pub(crate) fn seconds(time: Duration) -> String {
    match time.as_secs() {
        0..10 => format!("{:.1} s", time.as_secs_f64()),
        seconds @ 10..60 => format!("{seconds} s"),
        seconds => format!("{}:{:02} minutes", seconds / 60, seconds % 60),
    }
}

/// The text of a file with these rows, for the tests of whoever reads one.
#[cfg(test)]
pub(crate) fn written(format: Format, columns: &[Column], rows: &[Row]) -> String {
    let options = Options {
        format,
        separator: ',',
        header: true,
        byte_order_mark: false,
        decimal_comma: false,
        no_formulas: false,
    };
    let mut writer = Writer::new(options, DatabaseKind::Postgres, columns, &[], None);
    // Only statements have values that they can't hold.
    let _ = writer.write(rows);
    writer.end();
    writer.text
}
