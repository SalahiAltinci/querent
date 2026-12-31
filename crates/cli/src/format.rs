//! `querent format`: formats a file of SQL, without the engine or a database.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
};

use querent_sql::{Dialect, KeywordCase, Style, apply, format};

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
    /// The case of keywords
    #[arg(long, value_enum, default_value_t = Keywords::Keep)]
    keywords: Keywords,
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
        spaces: true,
        keywords: match args.keywords {
            Keywords::Keep => KeywordCase::Keep,
            Keywords::Upper => KeywordCase::Upper,
            Keywords::Lower => KeywordCase::Lower,
        },
    };
    let done = format(sql, dialect, args.dialect.is_some(), None, &style);
    let new = format!("{mark}{}", apply(sql, &done.edits));
    match &file {
        Some(file) if args.write => {
            if new != text {
                replace(file, &new).map_err(|error| format!("can't write {name}: {error}"))?;
            }
        }
        _ => {
            let mut out = io::stdout().lock();
            out.write_all(new.as_bytes())?;
            out.flush()?;
        }
    }
    if done.left > 0 {
        let hint = match args.dialect {
            Some(_) => "",
            None => " `--dialect` may help",
        };
        let what = match done.left {
            1 => "1 statement stays as it is, because it has a mistake or isn't".to_owned(),
            left => {
                format!("{left} statements stay as they are, because they have a mistake or aren't")
            }
        };
        note!("{what} understood.{hint}");
    }
    Ok(())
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
