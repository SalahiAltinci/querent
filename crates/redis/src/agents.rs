//! Which commands run. Redis has no read-only transactions, so for agents, and for users with
//! `access = "read-only"`, the driver asks the server what it knows about a command and lets
//! only those through that it flags as `readonly`.

use std::collections::{HashMap, HashSet};

use querent_core::{Error, ErrorKind};

use crate::{connect::Connection, resp::Value};

/// Commands that never end, or that change how the server answers, which the driver can't
/// follow. Nobody may run them.
const NOBODY: [(&str, &str); 13] = [
    ("SUBSCRIBE", "it waits for messages without an end"),
    ("PSUBSCRIBE", "it waits for messages without an end"),
    ("SSUBSCRIBE", "it waits for messages without an end"),
    ("UNSUBSCRIBE", "there is no subscription to end"),
    ("PUNSUBSCRIBE", "there is no subscription to end"),
    ("SUNSUBSCRIBE", "there is no subscription to end"),
    (
        "MONITOR",
        "it reports every command of the server without an end",
    ),
    ("SYNC", "it is for replicas and never ends"),
    ("PSYNC", "it is for replicas and never ends"),
    ("HELLO", "it would change the protocol of this connection"),
    ("AUTH", "the login is in the connection"),
    ("RESET", "it would sign out this connection"),
    ("QUIT", "it would close this connection"),
];

/// Flagged `readonly` by the server, and still not for agents.
const NOT_READING: [(&str, &str); 8] = [
    ("PFCOUNT", "it writes its result into the key"),
    ("TOUCH", "it changes when keys were last used"),
    ("LCS", "it can take very much memory and time of the server"),
    ("EVAL_RO", "it runs a script"),
    ("EVALSHA_RO", "it runs a script"),
    ("FCALL_RO", "it runs a function"),
    ("SORT", "it can write its result"),
    ("MIGRATE", "it reaches another server"),
];

/// What a user with a read-only connection may run besides `readonly` commands, because it
/// changes no data.
const HARMLESS: [&str; 17] = [
    "PING",
    "ECHO",
    "SELECT",
    "INFO",
    "MULTI",
    "EXEC",
    "DISCARD",
    "WATCH",
    "UNWATCH",
    "TIME",
    "DBSIZE",
    "COMMAND",
    "CLIENT|GETNAME",
    "CLIENT|ID",
    "CONFIG|GET",
    "MEMORY|USAGE",
    "SLOWLOG|GET",
];

/// `keys` blocks the server while it looks at every key.
const MOST_KEYS: i64 = 10_000;
/// A negative count of `srandmember` and the like makes the answer as long as it says, however
/// few members there are.
const MOST_REPEATS: i64 = 10_000;

struct Info {
    flags: Vec<String>,
}

/// What the server says about its commands, by name in capitals, and `NAME|SUB` for those
/// with subcommands.
#[derive(Default)]
pub struct Commands {
    known: HashMap<String, Info>,
    /// Commands that have subcommands.
    containers: HashSet<String>,
    /// Why the server didn't tell.
    refusal: Option<Error>,
}

impl Commands {
    pub async fn load(connection: &mut Connection) -> Result<Self, Error> {
        let mut commands = Self::default();
        let answer = match connection.table(&["COMMAND", "INFO"]).await {
            // Before version 7 the list without names is only at `command`.
            Ok(Value::Array(list)) if list.is_empty() => connection.table(&["COMMAND"]).await,
            other => other,
        };
        match answer {
            Ok(answer) => commands.add(answer.as_array().unwrap_or_default()),
            Err(error) if error.kind == ErrorKind::Lost => return Err(error),
            Err(error) => {
                commands.refusal = Some(error.hint(
                    "Querent asks the server what its commands do. Grant the login this: \
                     ACL SETUSER <name> +command|info",
                ));
            }
        }
        Ok(commands)
    }

    fn add(&mut self, entries: &[Value]) {
        for entry in entries {
            let Some(fields) = entry.as_array() else {
                continue;
            };
            let Some(name) = fields.first().and_then(Value::as_str) else {
                continue;
            };
            let name = name.to_ascii_uppercase();
            let flags = fields.get(2).and_then(Value::as_array).unwrap_or_default();
            let flags = flags
                .iter()
                .filter_map(|flag| flag.as_str().map(str::to_owned));
            let flags = flags.collect();
            let subcommands = fields.get(9).and_then(Value::as_array).unwrap_or_default();
            if !subcommands.is_empty() {
                self.containers.insert(name.clone());
                self.add(subcommands);
            }
            self.known.insert(name, Info { flags });
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Who {
    User,
    ReadOnlyUser,
    Agent,
}

fn refused(kind: ErrorKind, message: String) -> Error {
    Error::new(kind, message)
}

pub fn upper(argument: &[u8]) -> String {
    String::from_utf8_lossy(argument).to_ascii_uppercase()
}

/// An option of a command, anywhere after its name.
fn has(arguments: &[Vec<u8>], option: &str) -> bool {
    arguments[1..]
        .iter()
        .any(|argument| argument.eq_ignore_ascii_case(option.as_bytes()))
}

fn number(argument: Option<&Vec<u8>>) -> Option<i64> {
    std::str::from_utf8(argument?).ok()?.parse().ok()
}

pub async fn check(
    connection: &mut Connection,
    commands: &Commands,
    who: Who,
    arguments: &[Vec<u8>],
) -> Result<(), Error> {
    let Some(first) = arguments.first() else {
        return Ok(());
    };
    let name = upper(first);
    if let Some((_, why)) = NOBODY.iter().find(|(command, _)| *command == name) {
        let message = format!("`{name}` can't run here: {why}");
        return Err(refused(ErrorKind::Unsupported, message));
    }
    let second = arguments.get(1).map(|a| upper(a)).unwrap_or_default();
    if name == "CLIENT" && ["REPLY", "TRACKING"].contains(&second.as_str()) {
        let message = format!("`CLIENT {second}` would change how the server answers");
        return Err(refused(ErrorKind::Unsupported, message));
    }
    if who == Who::User {
        return Ok(());
    }
    let reading = |full: &str| {
        let whom = if who == Who::Agent {
            "agents may only read"
        } else {
            "this connection is read-only"
        };
        refused(
            ErrorKind::ReadOnly,
            format!("{whom}, and `{full}` can't run"),
        )
    };
    // As it is typed, `a|b` isn't the subcommand that `command info` takes it for.
    if first.contains(&b'|') {
        return Err(reading(&name));
    }
    if let Some(refusal) = &commands.refusal {
        return Err(refusal.clone());
    }
    let full = if commands.containers.contains(&name) {
        format!("{name}|{second}")
    } else {
        name.clone()
    };
    let Some(found) = commands.known.get(&full) else {
        return Err(reading(&full));
    };
    let flag = |wanted: &str| found.flags.iter().any(|flag| flag == wanted);
    if who == Who::ReadOnlyUser && HARMLESS.contains(&full.as_str()) {
        return Ok(());
    }
    if !flag("readonly") || flag("write") || flag("admin") {
        return Err(reading(&full));
    }
    if who == Who::ReadOnlyUser {
        return Ok(());
    }
    if flag("blocking") || flag("pubsub") || (name == "XREAD" && has(arguments, "BLOCK")) {
        let message = format!("`{full}` waits for data, which agents may not");
        return Err(refused(ErrorKind::ReadOnly, message));
    }
    if let Some((_, why)) = NOT_READING.iter().find(|(command, _)| *command == name) {
        let message = format!("agents may not run `{name}`: {why}");
        return Err(refused(ErrorKind::ReadOnly, message));
    }
    if ["SRANDMEMBER", "HRANDFIELD", "ZRANDMEMBER"].contains(&name.as_str())
        && number(arguments.get(2)).is_some_and(|count| count < -MOST_REPEATS)
    {
        let message = format!("agents may ask `{name}` for at most {MOST_REPEATS} repeats");
        return Err(refused(ErrorKind::ReadOnly, message));
    }
    if name == "KEYS" {
        let size = connection.ask(&["DBSIZE"]).await?;
        if !matches!(size, Value::Integer(count) if count <= MOST_KEYS) {
            let message = format!(
                "`KEYS` stops the server while it looks at every key, and this database has \
                 more than {MOST_KEYS}. Use `SCAN 0 MATCH <pattern> COUNT 1000`"
            );
            return Err(refused(ErrorKind::ReadOnly, message));
        }
    }
    Ok(())
}
