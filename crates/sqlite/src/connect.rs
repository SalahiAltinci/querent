//! Opens a file, with what protects against a damaged or hostile one.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use querent_core::{Access, Error, ErrorKind, Profile, Purpose};
use rusqlite::{
    Connection, OpenFlags,
    config::DbConfig,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
};

use crate::{
    error::from_sqlite,
    session::{Control, Guard},
};

/// How long a statement waits for another program that is writing.
const BUSY: Duration = Duration::from_secs(5);
/// Instructions of the virtual machine between two looks at the time and the request to cancel.
const PROGRESS: i32 = 1_000;
/// The memory that all sessions of SQLite together may use, so that a statement can't eat up
/// the engine.
const HEAP: i64 = 1 << 30;
/// Longest text or blob that an agent's statement can read or build.
const AGENT_LENGTH: i32 = 64 << 20;

/// Pragmas that only read, whatever their argument is, which names a table or index or limits
/// the output.
const PRAGMAS_WITH_ARGUMENT: [&str; 11] = [
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
    "foreign_key_check",
    "integrity_check",
    "quick_check",
    "compile_options",
];
/// Pragmas that only read when they have no argument.
const PRAGMAS_WITHOUT_ARGUMENT: [&str; 14] = [
    "application_id",
    "collation_list",
    "data_version",
    "database_list",
    "encoding",
    "foreign_keys",
    "freelist_count",
    "function_list",
    "journal_mode",
    "module_list",
    "page_count",
    "page_size",
    "schema_version",
    "user_version",
];

/// What the profile says about the files.
pub struct Files {
    main: PathBuf,
    /// Names and paths, from the options `attach.<name>`.
    attach: Vec<(String, PathBuf)>,
    create: bool,
    foreign_keys: bool,
}

impl Files {
    pub fn attached_names(&self) -> Vec<String> {
        self.attach.iter().map(|(name, _)| name.clone()).collect()
    }
}

pub fn files(profile: &Profile) -> Result<Files, Error> {
    let bad = |message: String| Error::new(ErrorKind::Profile, message);
    // The profile means a file behind the tunnel, not one of this computer.
    if profile.ssh.is_some() {
        return Err(bad(
            "SQLite reads a file of this computer, so it can't go through `ssh`".into(),
        ));
    }
    let main = profile
        .database
        .as_deref()
        .ok_or_else(|| bad("this connection has no `database`, the path of the file".into()))?;
    let mut files = Files {
        main: path(main)?,
        attach: Vec::new(),
        create: false,
        foreign_keys: false,
    };
    for (key, value) in &profile.options {
        let yes = || match value.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(bad(format!("the option `{key}` is `true` or `false`"))),
        };
        if key == "create" {
            files.create = yes()?;
        } else if key == "foreign-keys" {
            files.foreign_keys = yes()?;
        } else if let Some(name) = key.strip_prefix("attach.") {
            if name.is_empty() || ["main", "temp"].contains(&name.to_lowercase().as_str()) {
                return Err(bad(format!("`{key}` needs another name after the dot")));
            }
            files.attach.push((name.to_owned(), path(value)?));
        } else {
            return Err(bad(format!(
                "SQLite has no option `{key}`. It knows `create`, `foreign-keys` and \
                 `attach.<name>`"
            )));
        }
    }
    Ok(files)
}

fn path(text: &str) -> Result<PathBuf, Error> {
    let path = match text.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME") {
            Some(home) => Path::new(&home).join(rest),
            None => {
                let message = "the path begins with `~`, but HOME isn't set";
                return Err(Error::new(ErrorKind::Profile, message));
            }
        },
        None => PathBuf::from(text),
    };
    if !path.is_absolute() {
        let message = format!("`{text}` must be an absolute path, or begin with `~/`");
        return Err(Error::new(ErrorKind::Profile, message));
    }
    Ok(path)
}

/// Whether the file is there as a file. Opening a pipe would wait forever.
fn check_file(path: &Path, create: bool) -> Result<(), Error> {
    let name = path.display();
    match path.metadata() {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(Error::new(
            ErrorKind::NoDatabase,
            format!("{name} is not a file"),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(Error::new(
            ErrorKind::NoDatabase,
            format!("there is no file {name}"),
        )
        .hint("Set the option `create` to `true` to have it made")),
        Err(error) => Err(Error::new(
            ErrorKind::NoDatabase,
            format!("can't open {name}: {error}"),
        )),
    }
}

pub fn open(
    profile: &Profile,
    purpose: Purpose,
    files: &Files,
    control: &Arc<Control>,
    guard: &Arc<Guard>,
) -> Result<Connection, Error> {
    let agent = purpose == Purpose::Agent;
    let read_only = agent || profile.access == Access::ReadOnly;
    let create = files.create && !read_only;
    check_file(&files.main, create)?;
    let mut flags = OpenFlags::SQLITE_OPEN_NO_MUTEX;
    flags |= match (read_only, create) {
        (true, _) => OpenFlags::SQLITE_OPEN_READ_ONLY,
        (false, true) => OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        (false, false) => OpenFlags::SQLITE_OPEN_READ_WRITE,
    };
    let mut connection =
        Connection::open_with_flags(&files.main, flags).map_err(|error| from_sqlite(error, ""))?;
    harden(&connection, agent).map_err(|error| from_sqlite(error, ""))?;
    // The built-in library enforces them unless told otherwise, and then `drop table` deletes
    // the rows first, which also deletes or changes rows of other tables. SQLite's own default,
    // which `sqlite3` keeps, is not to enforce them.
    connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, files.foreign_keys)
        .map_err(|error| from_sqlite(error, ""))?;
    watch(&mut connection, control, guard).map_err(|error| from_sqlite(error, ""))?;
    for (name, path) in &files.attach {
        check_file(path, create)?;
        let Some(path) = path.to_str() else {
            return Err(Error::new(ErrorKind::Profile, "a path isn't UTF-8"));
        };
        connection
            .execute("attach database ?1 as ?2", [path, name])
            .map_err(|error| from_sqlite(error, ""))?;
    }
    if agent {
        // Also stops `vacuum into`, which attaches the file that it writes.
        let attached = i32::try_from(files.attach.len()).unwrap_or(i32::MAX);
        connection
            .set_limit(Limit::SQLITE_LIMIT_ATTACHED, attached)
            .map_err(|error| from_sqlite(error, ""))?;
    }
    // Reads the header and the schema, so that a file that isn't a database shows now.
    let schemas = std::iter::once(("main", files.main.as_path()));
    let attached = files.attach.iter();
    for (name, path) in schemas.chain(attached.map(|(name, path)| (&**name, path.as_path()))) {
        let name = name.replace('"', "\"\"");
        let probe = format!("select count(*) from \"{name}\".sqlite_schema");
        connection
            .query_row(&probe, [], |_| Ok(()))
            .map_err(|error| cant_read(from_sqlite(error, ""), path))?;
    }
    if agent {
        let shadows = shadow_tables(&connection).map_err(|error| from_sqlite(error, ""))?;
        let _ = guard.shadows.set(shadows);
    }
    Ok(connection)
}

/// The tables in which virtual tables keep their data.
fn shadow_tables(connection: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut list = connection.prepare("pragma table_list")?;
    let rows = list.query_map([], |row| {
        let kind: String = row.get(2)?;
        Ok((kind == "shadow").then(|| row.get::<_, String>(1)))
    })?;
    rows.filter_map(|name| name.transpose())
        .map(|name| name?)
        .collect()
}

/// The longest definition of a table with generated columns, and the longest statement that
/// creates or changes a table, in bytes.
pub const LONGEST_TABLE: i64 = 100_000;

/// SQLite limits how deep one expression is, and how many generated columns use each other, but
/// not the two together: 1,000 columns of 1,000 levels each would overflow any stack. Only the
/// length of the definition bounds that. Looked at before every statement, because the schema
/// can change at any time.
pub fn check_depth(connection: &Connection) -> Result<(), Error> {
    let sql_error = |error| from_sqlite(error, "");
    let mut schemas = connection
        .prepare_cached("pragma database_list")
        .map_err(sql_error)?;
    let schemas = schemas
        .query_map([], |row| row.get::<_, String>(1))
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(sql_error)?;
    for schema in schemas {
        let long = format!(
            "select name from \"{}\".sqlite_schema where type = 'table' \
             and length(cast(sql as blob)) > ?1",
            schema.replace('"', "\"\"")
        );
        let mut long = connection.prepare_cached(&long).map_err(sql_error)?;
        let tables = long
            .query_map([LONGEST_TABLE], |row| row.get::<_, String>(0))
            .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
            .map_err(sql_error)?;
        for table in tables {
            let generated: i64 = connection
                .query_row(
                    "select count(*) from pragma_table_xinfo(?1, ?2) where hidden in (2, 3)",
                    [&table, &schema],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            if generated > 0 {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!(
                        "nothing runs on this database: the table `{table}` has generated \
                         columns and a definition of more than {LONGEST_TABLE} bytes, which \
                         could crash Querent"
                    ),
                )
                .hint("Shorten the definition with the program `sqlite3`"));
            }
        }
    }
    Ok(())
}

/// Says why a database that is there can't be read.
///
/// Nothing here or anywhere else in the engine may open the file itself, only SQLite: on POSIX,
/// closing any descriptor of a file drops all locks that the process holds on it, also those of
/// the other sessions. Another program could then write in the middle of their transactions and
/// destroy the database.
fn cant_read(mut error: Error, path: &Path) -> Error {
    let name = path.display();
    if matches!(
        error.code.as_deref(),
        Some("SQLITE_CANTOPEN" | "SQLITE_READONLY")
    ) {
        error.kind = ErrorKind::NoDatabase;
        return error.hint(format!(
            "If {name} is in WAL mode, it needs two more files next to it, `-wal` and `-shm`, \
             also to read. Its folder then has to be writable, or another program has to have \
             the database open"
        ));
    }
    if error.kind == ErrorKind::Statement && error.code.as_deref() != Some("SQLITE_BUSY") {
        error.kind = ErrorKind::NoDatabase;
    }
    error.message = format!("can't read {name}: {}", error.message);
    error
}

/// What the documentation of SQLite advises for files of unknown origin, under "Defense Against
/// The Dark Arts".
fn harden(connection: &Connection, agent: bool) -> rusqlite::Result<()> {
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, false)?;
    connection.pragma_update(None, "cell_size_check", true)?;
    connection.pragma_update(None, "mmap_size", 0)?;
    // Only goes down, and holds for all connections of the process.
    connection.query_row(&format!("pragma hard_heap_limit = {HEAP}"), [], |_| Ok(()))?;
    if agent {
        connection.pragma_update(None, "query_only", true)?;
        // Sorting and the like would else write files without a limit until the time is up.
        // In memory, the limit for the heap holds.
        connection.pragma_update(None, "temp_store", "memory")?;
        connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, AGENT_LENGTH)?;
        connection.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 1 << 20)?;
        connection.set_limit(Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 10_000)?;
        connection.set_limit(Limit::SQLITE_LIMIT_VDBE_OP, 25_000_000)?;
    }
    Ok(())
}

/// The handlers that SQLite asks while it works.
fn watch(
    connection: &mut Connection,
    control: &Arc<Control>,
    guard: &Arc<Guard>,
) -> rusqlite::Result<()> {
    let busy = Arc::clone(control);
    let mut waited = Duration::ZERO;
    connection.busy_handler(Some(move |tries: i32| {
        if tries == 0 {
            waited = Duration::ZERO;
        }
        if busy.should_stop() || waited >= BUSY {
            return false;
        }
        let pause = Duration::from_millis(u64::from(tries.unsigned_abs().min(19)) + 1);
        waited += pause;
        std::thread::sleep(pause);
        true
    }))?;
    let progress = Arc::clone(control);
    connection.progress_handler(PROGRESS, Some(move || progress.should_stop()))?;
    let guard = Arc::clone(guard);
    connection.authorizer(Some(move |context: AuthContext<'_>| {
        guard.note(&context.action);
        let internal = || guard.is_for_shadow_table(&context.action);
        if !guard.agent.load(Ordering::Relaxed) || allowed(&context.action) || internal() {
            Authorization::Allow
        } else {
            guard.denied.store(true, Ordering::Relaxed);
            Authorization::Deny
        }
    }))
}

/// Everything that only reads. What isn't named here is refused, also what SQLite adds later.
fn allowed(action: &AuthAction<'_>) -> bool {
    match action {
        AuthAction::Select | AuthAction::Read { .. } | AuthAction::Recursive => true,
        AuthAction::Function { function_name } => !["load_extension", "fts3_tokenizer"]
            .iter()
            .any(|bad| function_name.eq_ignore_ascii_case(bad)),
        AuthAction::Pragma {
            pragma_name,
            pragma_value,
        } => {
            let name = pragma_name.to_ascii_lowercase();
            PRAGMAS_WITH_ARGUMENT.contains(&name.as_str())
                || pragma_value.is_none() && PRAGMAS_WITHOUT_ARGUMENT.contains(&name.as_str())
        }
        _ => false,
    }
}
