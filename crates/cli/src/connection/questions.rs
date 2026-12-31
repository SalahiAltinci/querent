//! Asks for the values of a connection, one after the other.

use querent_core::{Access, AgentAccess, DatabaseKind, Login, Profile, Secret, SshTunnel, TlsMode};

use querent_vault::check_host;

use super::{
    absolute,
    shown::{has_server, in_brackets},
};
use crate::{
    Failure,
    terminal::{self, note, printable},
};

const KINDS: [(&str, DatabaseKind); 6] = [
    ("postgres", DatabaseKind::Postgres),
    ("oracle", DatabaseKind::Oracle),
    ("mysql", DatabaseKind::Mysql),
    ("sqlite", DatabaseKind::Sqlite),
    ("redis", DatabaseKind::Redis),
    ("demo", DatabaseKind::Demo),
];
pub const TLS: [(&str, TlsMode); 5] = [
    ("disable", TlsMode::Disable),
    ("prefer", TlsMode::Prefer),
    ("require", TlsMode::Require),
    ("verify-ca", TlsMode::VerifyCa),
    ("verify-full", TlsMode::VerifyFull),
];
pub const ACCESS: [(&str, Access); 2] = [
    ("read-write", Access::ReadWrite),
    ("read-only", Access::ReadOnly),
];
pub const AGENTS: [(&str, AgentAccess); 3] = [
    ("none", AgentAccess::None),
    ("schema", AgentAccess::Schema),
    ("rows", AgentAccess::Rows),
];
const YES_NO: [(&str, bool); 2] = [("no", false), ("yes", true)];

pub fn name_of<T: PartialEq>(names: &[(&'static str, T)], value: T) -> &'static str {
    names
        .iter()
        .find(|(_, other)| *other == value)
        .map_or("?", |(name, _)| name)
}

/// Asks for a new connection, or for what to change in an old one. Values that have no
/// question, such as most `options`, stay as they are.
pub fn ask(old: Option<&Profile>) -> Result<Profile, Failure> {
    note!("Enter takes the value in brackets, `-` stands for no value, Ctrl-C ends this.");
    let mut new = old.cloned().unwrap_or_else(|| Profile {
        host: Some("localhost".to_owned()),
        ..Profile::new(DatabaseKind::Postgres)
    });
    let old_kind = new.kind;
    new.kind = choose("Database", &KINDS, new.kind)?;
    if new.kind != old_kind {
        // They mean something else there, or nothing.
        new.port = None;
        new.options.clear();
        let numbered = [old_kind, new.kind].contains(&DatabaseKind::Redis);
        if !has_server(old_kind) || !has_server(new.kind) || numbered {
            new.database = None;
        }
    }
    if has_server(new.kind) {
        ask_server(&mut new)?;
    } else {
        // Left over from another kind.
        new.host = None;
        new.port = None;
        new.user = None;
        new.password = None;
        new.agent_login = None;
        new.tls = TlsMode::default();
        new.ca_file = None;
        new.ssh = None;
        if new.kind == DatabaseKind::Sqlite {
            new.database = ask_path("File", new.database.as_deref(), Needed::Yes)?;
            // Only its name is looked at: opening the file is for SQLite alone.
            if let Some(file) = &new.database
                && !std::path::Path::new(file).exists()
            {
                note!(
                    "  There is no file {} yet. Connecting fails until there is one.",
                    printable(file)
                );
            }
        }
    }
    new.access = choose("Your own access", &ACCESS, new.access)?;
    if new.kind == DatabaseKind::Redis {
        note!(
            "An AI agent with `schema` gets no values, but it sees how the names of keys begin, \
             which can name customers, and about how many keys there are."
        );
    } else {
        note!(
            "An AI agent with `schema` gets no rows, but some data is part of a schema: default \
             values, enum values, conditions, names of partitions, and about how many rows there \
             are."
        );
    }
    new.agents = choose("AI agents see", &AGENTS, new.agents)?;
    if has_server(new.kind) && new.agents != AgentAccess::None {
        ask_agent_login(&mut new)?;
    }
    new.production = choose(
        "Production, so ask before each change",
        &YES_NO,
        new.production,
    )?;
    Ok(new)
}

fn ask_database(new: &mut Profile) -> Result<(), Failure> {
    let old = new.database.as_deref();
    match new.kind {
        DatabaseKind::Redis => new.database = ask_database_number(old)?,
        DatabaseKind::Oracle => {
            let label = "Service name of the database, or `-` for one that has a SID";
            new.database = ask_text(label, old, Needed::No, anything)?;
            // Only one of the two can name the database.
            let sid = new.options.remove("sid");
            if new.database.is_none()
                && let Some(sid) = ask_text("SID", sid.as_deref(), Needed::Yes, anything)?
            {
                new.options.insert("sid".to_owned(), sid);
            }
        }
        _ => new.database = ask_text("Name of the database", old, Needed::No, anything)?,
    }
    Ok(())
}

fn ask_server(new: &mut Profile) -> Result<(), Failure> {
    let old = new.clone();
    ask_ssh(new)?;
    if new.goes_another_way_than(&old) {
        // The passwords belong to the machine at the end of the old way.
        let agents = new.agent_login.as_mut();
        let has_agents = agents.is_some_and(|login| login.password.take().is_some());
        if new.password.take().is_some() || has_agents {
            note!(
                "Behind another SSH server is another machine, so please type the password again."
            );
        }
    }
    let label = if new.ssh.is_some() {
        "Host, as the SSH server sees it"
    } else {
        "Host"
    };
    new.host = ask_text(label, new.host.as_deref(), Needed::Yes, check_host)?;
    new.port = ask_port(new.port, new.kind.default_port())?;
    ask_database(new)?;
    new.user = ask_text("User", new.user.as_deref(), Needed::No, anything)?;
    let place = place(new);
    new.password = ask_password(new.user.as_deref(), &place, new.password.take())?;
    new.tls = choose("TLS", &TLS, new.tls)?;
    // One that is set already may be used in the other modes too.
    if new.ca_file.is_some() || matches!(new.tls, TlsMode::VerifyCa | TlsMode::VerifyFull) {
        let old = new.ca_file.as_ref().map(|path| path.display().to_string());
        let label = "File with certificates to trust, instead of those of the system";
        new.ca_file = ask_path(label, old.as_deref(), Needed::No)?.map(Into::into);
    }
    Ok(())
}

fn ask_ssh(new: &mut Profile) -> Result<(), Failure> {
    let old = new.ssh.take();
    let label = "SSH server to go through, if any";
    let server = |host: &str| SshTunnel {
        host: host.to_owned(),
        port: None,
        user: None,
    };
    let is_server = |answer: &str| server(answer).take_apart().map(drop);
    let old_host = old.as_ref().map(|ssh| &*ssh.host);
    let Some(answer) = ask_text(label, old_host, Needed::No, is_server)? else {
        return Ok(());
    };
    // `me@server:2222`. The next questions show what was understood.
    let mut ssh = server(&answer).take_apart()?;
    // The old values belong to the old server.
    let old = old.filter(|old| old.host == ssh.host);
    let port = ssh.port.or(old.as_ref().and_then(|old| old.port));
    let shown = port.map(|port| port.to_string());
    let label = "SSH port, if not the usual one";
    let port = ask_text(label, shown.as_deref(), Needed::No, is_port)?;
    ssh.port = port.and_then(|port| port.parse().ok());
    let user = ssh.user.take().or(old.and_then(|old| old.user));
    let is_user = |user: &str| {
        SshTunnel {
            user: Some(user.to_owned()),
            ..ssh.clone()
        }
        .check()
    };
    let label = "SSH user, if not the usual one";
    let user = ask_text(label, user.as_deref(), Needed::No, is_user)?;
    ssh.user = user;
    new.ssh = Some(ssh);
    Ok(())
}

fn ask_agent_login(new: &mut Profile) -> Result<(), Failure> {
    let old = new.agent_login.take();
    let label = "Another user for AI agents, so that the database limits them too";
    let old_user = old.as_ref().map(|old| &*old.user);
    let user = ask_text(label, old_user, Needed::No, anything)?;
    if let Some(user) = user {
        // The password of one user is no use to another.
        let password = old
            .filter(|old| old.user == user)
            .and_then(|old| old.password);
        let password = ask_password(Some(&user), &place(new), password)?;
        new.agent_login = Some(Login { user, password });
    }
    Ok(())
}

/// Redis numbers its databases, from 0.
fn ask_database_number(old: Option<&str>) -> Result<Option<String>, Failure> {
    let is_number = |answer: &str| match answer.parse::<u32>() {
        Ok(_) => Ok(()),
        Err(_) => Err("a Redis database is a number, such as 0".to_owned()),
    };
    let shown = old.unwrap_or("0");
    let answer = ask_text("Number of the database", Some(shown), Needed::No, is_number)?;
    // Not in the file unless it was before or is different.
    Ok(answer.filter(|number| old.is_some() || number != "0"))
}

/// Where a password goes.
fn place(profile: &Profile) -> String {
    let host = profile.host.as_deref().unwrap_or("this server");
    match &profile.ssh {
        Some(ssh) => format!("{host} behind {}", ssh.host),
        None => host.to_owned(),
    }
}

/// Names the user and host, because an old password that is kept goes to the new ones.
fn ask_password(
    user: Option<&str>,
    host: &str,
    old: Option<Secret>,
) -> Result<Option<Secret>, Failure> {
    let user = user.map(|user| format!("{} at ", in_brackets(user)));
    let hint = if old.is_some() {
        " (Enter keeps the old one, `-` removes it)"
    } else {
        " (Enter or `-` for none)"
    };
    let user = user.unwrap_or_default();
    let password =
        terminal::ask_secret(&format!("Password for {user}{}{hint}: ", printable(host)))?;
    Ok(match password.expose() {
        "" => old,
        "-" => None,
        _ => Some(password),
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Needed {
    Yes,
    No,
}

fn ask_text(
    label: &str,
    old: Option<&str>,
    needed: Needed,
    check: impl Fn(&str) -> Result<(), String>,
) -> Result<Option<String>, Failure> {
    loop {
        let shown = old.map(|old| format!(" [{}]", in_brackets(old)));
        let answer = terminal::ask(&format!("{label}{}: ", shown.unwrap_or_default()))?;
        let value = match &*answer {
            "" => old,
            "-" => None,
            answer => Some(answer),
        };
        // An old value can be wrong too, in a file that was made by hand.
        let problem = match value {
            None if needed == Needed::Yes => Err("this needs an answer".to_owned()),
            Some(value) if value.contains(char::is_control) => Err(
                "this contains a control character, as from an arrow key. Please type it again"
                    .to_owned(),
            ),
            value => value.map_or(Ok(()), &check),
        };
        match problem {
            Ok(()) => return Ok(value.map(ToOwned::to_owned)),
            Err(problem) => note!("  {problem}"),
        }
    }
}

fn ask_path(label: &str, old: Option<&str>, needed: Needed) -> Result<Option<String>, Failure> {
    let path = ask_text(label, old, needed, anything)?;
    let path = path.map(|path| absolute(&path)).transpose()?;
    path.map(|path| path.into_os_string().into_string())
        .transpose()
        .map_err(|_| "this path is not UTF-8 text, so it can't be stored".into())
}

fn ask_port(old: Option<u16>, usual: Option<u16>) -> Result<Option<u16>, Failure> {
    let shown = old.or(usual).map(|port| port.to_string());
    let answer = ask_text("Port", shown.as_deref(), Needed::No, is_port)?;
    let port = answer.and_then(|answer| answer.parse().ok());
    // Not in the file unless it was before or is different.
    Ok(port.filter(|_| old.is_some() || port != usual))
}

fn is_port(answer: &str) -> Result<(), String> {
    match answer.parse::<u16>() {
        Ok(1..) => Ok(()),
        _ => Err("a port is a number from 1 to 65535".to_owned()),
    }
}

fn choose<T: Copy + PartialEq>(
    label: &str,
    choices: &[(&'static str, T)],
    old: T,
) -> Result<T, Failure> {
    let names: Vec<&str> = choices.iter().map(|(name, _)| *name).collect();
    let names = names.join(", ");
    loop {
        let old_name = name_of(choices, old);
        let answer = terminal::ask(&format!("{label} ({names}) [{old_name}]: "))?;
        if answer.is_empty() {
            return Ok(old);
        }
        // `y` and `pos` are enough when only one choice starts like that.
        let mut found = choices
            .iter()
            .filter(|(name, _)| name.starts_with(&*answer));
        match (found.next(), found.next()) {
            (Some((_, value)), None) => return Ok(*value),
            _ => note!("  please answer with one of: {names}"),
        }
    }
}

fn anything(_: &str) -> Result<(), String> {
    Ok(())
}

/// Finds mistakes that the types allow but that would only confuse later.
pub fn check(profile: &Profile) -> Result<(), String> {
    let ca_file = profile.ca_file.as_ref().map(|path| path.to_string_lossy());
    let login = profile.agent_login.as_ref();
    for (key, value) in [
        ("host", profile.host.as_deref()),
        ("database", profile.database.as_deref()),
        ("user", profile.user.as_deref()),
        ("ca-file", ca_file.as_deref()),
        ("agent-login.user", login.map(|login| &*login.user)),
    ] {
        check_characters(key, value)?;
    }
    check_unasked(profile)?;
    if let Some(host) = &profile.host {
        check_host(host)?;
        if profile.ssh.is_some() && host.starts_with('/') {
            return Err(
                "a Unix socket can't be reached through SSH. For a database on the SSH server \
                 itself, `host` is `localhost`"
                    .to_owned(),
            );
        }
    }
    if let Some(ssh) = &profile.ssh {
        ssh.check()?;
    }
    if profile
        .ca_file
        .as_ref()
        .is_some_and(|path| !path.is_absolute())
    {
        return Err("`ca-file` must be an absolute path".to_owned());
    }
    let file = profile.database.as_deref().unwrap_or_default();
    if profile.kind == DatabaseKind::Sqlite && !file.starts_with('/') {
        return Err("`database` must be the absolute path of the SQLite file".to_owned());
    }
    Ok(())
}

/// The same for the values that have no question.
pub fn check_unasked(profile: &Profile) -> Result<(), String> {
    if let Some(ssh) = &profile.ssh {
        check_characters("ssh.host", Some(&ssh.host))?;
        check_characters("ssh.user", ssh.user.as_deref())?;
        check_host(&ssh.host).map_err(|error| format!("`ssh.host`: {error}"))?;
    }
    if profile
        .options
        .keys()
        .any(|name| name.contains(char::is_control))
    {
        return Err("the name of an option contains a control character".to_owned());
    }
    Ok(())
}

fn check_characters(key: &str, value: Option<&str>) -> Result<(), String> {
    if value.is_some_and(|value| value.contains(char::is_control)) {
        return Err(format!(
            "`{key}` contains a control character, such as a line break or an arrow key"
        ));
    }
    Ok(())
}
