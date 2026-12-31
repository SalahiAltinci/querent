//! `querent format`: formats a file of SQL, without the engine or a database.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
};

use querent_sql::{
    Dialect, Document, Encoding, Formatted, KeywordCase, Style, apply, format, piece_at, split,
};
use serde_json::{Value, json};

use crate::{Failure, terminal::note};

/// Formats SQL. Only blanks, line breaks and, with `--keywords`, the case of keywords change.
/// Comments stay, and so does a statement with a mistake, a procedure, and whatever else has no
/// layout or isn't understood.
#[derive(clap::Args)]
pub struct Args {
    /// The file. Without it, or with `-`, the text is read from stdin
    file: Option<PathBuf>,
    /// The database that the SQL is for. Without it, a statement changes only if it means the
    /// same to all of them
    #[arg(long, value_enum)]
    dialect: Option<Database>,
    /// The longest line that is wanted
    #[arg(long, value_name = "COLUMNS", default_value_t = Style::default().width)]
    width: usize,
    /// How many blanks a step of indentation has
    #[arg(long, value_name = "COUNT", default_value_t = Style::default().tab_size)]
    indent: usize,
    /// Indent with tabs, which count as wide as `--indent`
    #[arg(long)]
    tabs: bool,
    /// The case of keywords
    #[arg(long, value_enum, default_value_t = Keywords::Keep)]
    keywords: Keywords,
    /// Only the statements with a line in this range, as `10:20`, counted from 1
    #[arg(long, value_name = "FIRST:LAST", value_parser = pair, conflicts_with = "at")]
    lines: Option<(usize, usize)>,
    /// Only the statement at this place: line and byte of the line, both from 0
    #[arg(long, value_name = "LINE:COLUMN", value_parser = pair, hide = true)]
    at: Option<(usize, usize)>,
    /// Print the changes and what stays as it is, for the Neovim plugin
    #[arg(long, hide = true, conflicts_with = "write")]
    json: bool,
    /// Write the result into the file, not to stdout
    #[arg(short, long, requires = "file")]
    write: bool,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Database {
    Postgres,
    Oracle,
    #[value(alias = "mariadb")]
    Mysql,
    Sqlite,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Keywords {
    Keep,
    Upper,
    Lower,
}

fn pair(text: &str) -> Result<(usize, usize), String> {
    let numbers = text
        .split_once(':')
        .and_then(|(one, two)| Some((one.parse().ok()?, two.parse().ok()?)));
    numbers.ok_or_else(|| "two numbers with a colon between them are wanted".to_owned())
}

pub fn run(args: Args) -> Result<(), Failure> {
    let file = args.file.filter(|file| file.as_os_str() != "-");
    if args.write && file.is_none() {
        return Err("`--write` needs a file. What comes from stdin goes to stdout".into());
    }
    let (name, text) = match &file {
        Some(file) => {
            let name = file.display().to_string();
            let text = fs::read(file).map_err(|error| format!("can't read {name}: {error}"))?;
            (name, text)
        }
        None => {
            let mut text = Vec::new();
            io::stdin().read_to_end(&mut text)?;
            ("the input".to_owned(), text)
        }
    };
    let text = String::from_utf8(text)
        .map_err(|_| format!("{name} isn't UTF-8 text. Nothing was changed"))?;
    // Not a part of the first statement.
    let (mark, sql) = match text.strip_prefix('\u{feff}') {
        Some(sql) => ("\u{feff}", sql),
        None => ("", text.as_str()),
    };
    let dialect = match args.dialect {
        Some(Database::Postgres) | None => Dialect::Postgres,
        Some(Database::Oracle) => Dialect::Oracle,
        Some(Database::Mysql) => Dialect::Mysql,
        Some(Database::Sqlite) => Dialect::Sqlite,
    };
    let style = Style {
        width: args.width,
        tab_size: args.indent,
        spaces: !args.tabs,
        keywords: match args.keywords {
            Keywords::Keep => KeywordCase::Keep,
            Keywords::Upper => KeywordCase::Upper,
            Keywords::Lower => KeywordCase::Lower,
        },
    };
    // Only to find places.
    let places = Document::new(sql.to_owned(), None);
    let range = match (args.lines, args.at) {
        (Some((first, last)), _) => {
            if first == 0 || last < first {
                return Err("`--lines` begins at 1, and the first line comes first".into());
            }
            let start = places.offset(first - 1, 0, Encoding::Utf8);
            Some(start..places.offset(last, 0, Encoding::Utf8).max(start))
        }
        (None, Some((line, column))) => {
            let at = places.offset(line, column, Encoding::Utf8);
            let pieces = split(sql, Some(dialect));
            match piece_at(sql, &pieces, at) {
                Some(found) => Some(pieces[found].body.clone()),
                None if args.json => return print(&json!({"edits": [], "nothing": true})),
                None => return Err("there is no statement at this place".into()),
            }
        }
        (None, None) => None,
    };
    let done = format(sql, dialect, args.dialect.is_some(), range, &style);
    if args.json {
        return print(&report(&places, &done));
    }
    let new = format!("{mark}{}", apply(sql, &done.edits));
    match &file {
        Some(file) if args.write => {
            if new != text {
                replace(file, &new).map_err(|error| format!("can't write {name}: {error}"))?;
            }
        }
        _ => write_out(new.as_bytes())?,
    }
    if done.unclear() > 0 {
        let hint = match args.dialect {
            Some(_) => "",
            None => " `--dialect` may help",
        };
        let what = match done.unclear() {
            1 => "1 statement stays as it is, because it has a mistake or isn't".to_owned(),
            left => {
                format!("{left} statements stay as they are, because they have a mistake or aren't")
            }
        };
        note!("{what} understood.{hint}");
    }
    Ok(())
}

fn write_out(bytes: &[u8]) -> Result<(), Failure> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()?;
    Ok(())
}

fn print(answer: &Value) -> Result<(), Failure> {
    write_out(answer.to_string().as_bytes())
}

/// The changes as the Language Server Protocol writes them, with columns in bytes, and the
/// statements that stay, with the line of each reason from 1.
fn report(places: &Document, done: &Formatted) -> Value {
    let place = |at| {
        let (line, character) = places.position(at, Encoding::Utf8);
        json!({"line": line, "character": character})
    };
    let edits = done.edits.iter().map(|edit| {
        let range = json!({"start": place(edit.range.start), "end": place(edit.range.end)});
        json!({"range": range, "newText": edit.text})
    });
    let left = done.left.iter().map(|left| {
        let kind = match left.why {
            querent_sql::Why::Mistake(_) => "mistake",
            querent_sql::Why::Unsure => "unsure",
            querent_sql::Why::TooLong => "long",
            querent_sql::Why::NoLayout(_) => "layout",
        };
        json!({
            "line": places.position(left.at, Encoding::Utf8).0 + 1,
            "kind": kind,
            "long": left.long,
            "why": left.why.to_string(),
        })
    });
    json!({"edits": edits.collect::<Vec<_>>(), "left": left.collect::<Vec<_>>()})
}

/// Puts a new text in place of a file, or leaves the old one: never a half. A link stays a link.
fn replace(file: &Path, text: &str) -> io::Result<()> {
    let file = fs::canonicalize(file)?;
    let mut temporary = file.clone().into_os_string();
    temporary.push(format!(".querent-{}", process::id()));
    let temporary = PathBuf::from(temporary);
    let written = (|| {
        let mut new = fs::File::create_new(&temporary)?;
        new.set_permissions(fs::metadata(&file)?.permissions())?;
        new.write_all(text.as_bytes())?;
        new.sync_all()?;
        fs::rename(&temporary, &file)
    })();
    if written.is_err() {
        // It may not be there.
        let _ = fs::remove_file(&temporary);
    }
    written
}
