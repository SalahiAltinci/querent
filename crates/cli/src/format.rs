//! `querent format`: formats a file of SQL, without the engine or a database.

use std::{
    fs,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    process,
};

use querent_sql::{
    Dialect, Document, Encoding, Formatted, KeywordCase, Style, Why, apply, format, piece_at, split,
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
    /// Change and print nothing. Fail when the text isn't formatted, or a statement of it has a
    /// mistake or isn't understood
    #[arg(long, conflicts_with_all = ["write", "json"])]
    check: bool,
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
        _ if args.check => {}
        Some(file) if args.write => {
            if new != text {
                replace(file, &text, &new)
                    .map_err(|error| format!("can't write {name}: {error}"))?;
            }
        }
        _ => write_out(new.as_bytes())?,
    }
    let hint = match args.dialect {
        Some(_) => "",
        None => " (`--dialect` may help)",
    };
    // A short `grant` has nothing to lay out. It is named when nothing at all has changed.
    let shown = done
        .left
        .iter()
        .filter(|left| !matches!(left.why, Why::NoLayout(_)) || left.long || done.edits.is_empty());
    let places = Document::new(sql.to_owned(), None);
    for (number, left) in shown.clone().take(MOST_NAMED).enumerate() {
        let line = places.position(left.at, Encoding::Utf8).0 + 1;
        let why = match &left.why {
            Why::Mistake(what) => format!("has a mistake: {what}{hint}"),
            Why::Unsure | Why::Setting => format!("{}{hint}", left.why),
            _ => left.why.to_string(),
        };
        note!("{name}, line {line}: {why}");
        if number + 1 == MOST_NAMED && shown.clone().count() > MOST_NAMED {
            note!("and {} statements more", shown.clone().count() - MOST_NAMED);
        }
    }
    if args.check {
        if new != text {
            return Err(format!("{name} isn't formatted").into());
        }
        if done.unclear() > 0 {
            return Err(format!("not all of {name} can be formatted").into());
        }
    }
    Ok(())
}

/// More statements that stay than this are only counted.
const MOST_NAMED: usize = 10;

fn write_out(bytes: &[u8]) -> Result<(), Failure> {
    let mut out = io::stdout().lock();
    match out.write_all(bytes).and_then(|()| out.flush()) {
        // Whoever has read, such as `head`, has had enough.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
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
            Why::Mistake(_) => "mistake",
            Why::Unsure | Why::Setting | Why::Continued | Why::Backslash | Why::OpenUse => "unsure",
            Why::TooLong => "long",
            Why::NoLayout(_) => "layout",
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

/// Puts a new text in place of a file that still has the old one, or leaves it as it is: never a
/// half. A link stays a link, and the file keeps its mode and its extended attributes.
fn replace(file: &Path, before: &str, text: &str) -> io::Result<()> {
    let file = fs::canonicalize(file)?;
    // A new file would take the place of one that nobody may write to.
    let old = fs::OpenOptions::new().write(true).open(&file)?;
    let metadata = old.metadata()?;
    if metadata.nlink() > 1 {
        return Err(io::Error::other(
            "it has another name too (a hard link), which would keep the old text. Without \
             `--write` the result goes to stdout",
        ));
    }
    let mut temporary = file.clone().into_os_string();
    temporary.push(format!(".querent-{}", process::id()));
    let temporary = PathBuf::from(temporary);
    let written = (|| {
        let mut new = fs::File::create_new(&temporary)?;
        new.write_all(text.as_bytes())?;
        // The old one is open for writing only, and attributes are read from it.
        copy_attributes(&fs::File::open(&file)?, &new);
        new.set_permissions(metadata.permissions())?;
        new.sync_all()?;
        // Formatting takes a while, and an editor may have saved the file meanwhile. What it
        // has written is worth more than the new layout.
        if fs::read(&file)? != before.as_bytes() {
            return Err(io::Error::other(
                "somebody has written to it while it was formatted. It stays as it is now; run \
                 the command again",
            ));
        }
        fs::rename(&temporary, &file)
    })();
    if written.is_err() {
        // It may not be there.
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// What an editor or the system has noted at a file, such as a label. As far as the file system
/// lets it: a text without its label is better than no text.
#[cfg(target_os = "macos")]
fn copy_attributes(from: &fs::File, to: &fs::File) {
    let what = libc::COPYFILE_XATTR | libc::COPYFILE_ACL;
    // SAFETY: both descriptors are open for as long as the call takes, and without a state and a
    // callback `fcopyfile` touches no memory of this program.
    unsafe {
        libc::fcopyfile(from.as_raw_fd(), to.as_raw_fd(), std::ptr::null_mut(), what);
    }
}

/// What an editor or the system has noted at a file, such as a label. As far as the file system
/// lets it: a text without its label is better than no text.
#[cfg(target_os = "linux")]
fn copy_attributes(from: &fs::File, to: &fs::File) {
    let (from, to) = (from.as_raw_fd(), to.as_raw_fd());
    let mut names = vec![0_u8; 1 << 16];
    // SAFETY: the list is as long as the call is told.
    let length = unsafe { libc::flistxattr(from, names.as_mut_ptr().cast(), names.len()) };
    let Ok(length) = usize::try_from(length) else {
        return;
    };
    let mut value = vec![0_u8; 1 << 16];
    for name in names[..length].split_inclusive(|&byte| byte == 0) {
        let name = name.as_ptr().cast();
        // SAFETY: the name ends with a zero, as the list gives it, and the value is as long as
        // the call is told.
        let size = unsafe { libc::fgetxattr(from, name, value.as_mut_ptr().cast(), value.len()) };
        if let Ok(size) = usize::try_from(size) {
            // SAFETY: the name ends with a zero, and `size` bytes of the value have been filled.
            unsafe { libc::fsetxattr(to, name, value.as_ptr().cast(), size, 0) };
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn copy_attributes(_: &fs::File, _: &fs::File) {}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn what_was_saved_while_formatting_is_not_overwritten() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.sql");
        fs::write(&file, "select  1;\nselect 2;\n").unwrap();
        let problem = replace(&file, "select  1;\n", "select 1;\n").unwrap_err();
        assert!(
            problem.to_string().contains("somebody has written"),
            "{problem}"
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "select  1;\nselect 2;\n"
        );
        assert_eq!(
            fs::read_dir(folder.path()).unwrap().count(),
            1,
            "nothing is left behind"
        );
    }
}
