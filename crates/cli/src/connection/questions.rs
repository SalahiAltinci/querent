//! Asks for the values of a connection, one after the other.

use querent_core::{Access, AgentAccess, DatabaseKind, Login, Profile, Secret, TlsMode};

use super::absolute;
use crate::{
    Failure,
    terminal::{self, printable},
};

const KINDS: [(&str, DatabaseKind); 6] = [
    ("postgres", DatabaseKind::Postgres),
    ("oracle", DatabaseKind::Oracle),
    ("mysql", DatabaseKind::Mysql),
    ("sqlite", DatabaseKind::Sqlite),
    ("redis", DatabaseKind::Redis),
    ("demo", DatabaseKind::Demo),
];
const TLS: [(&str, TlsMode); 5] = [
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
/// question, such as `options`, stay as they are.
pub fn ask(old: Option<&Profile>) -> Result<Profile, Failure> {
    eprintln!("Enter takes the value in brackets, `-` leaves it empty, Ctrl-C ends this.");
    let mut new = old.cloned().unwrap_or_else(|| Profile {
        host: Some("localhost".to_owned()),
        ..Profile::new(DatabaseKind::Postgres)
    });
    new.kind = choose("Database", &KINDS, new.kind)?;
    let has_server = !matches!(new.kind, DatabaseKind::Demo | DatabaseKind::Sqlite);
    if has_server {
        ask_server(&mut new)?;
    } else {
        // Left over from another kind.
        new.host = None;
        new.port = None;
        new.user = None;
        new.password = None;
        new.agent_login = None;
        if new.kind == DatabaseKind::Sqlite {
            new.database = ask_path("File", new.database.as_deref())?;
        }
    }
    new.access = choose("Your own access", &ACCESS, new.access)?;
    new.agents = choose("AI agents see", &AGENTS, new.agents)?;
    if has_server && new.agents != AgentAccess::None {
        ask_agent_login(&mut new)?;
    }
    new.production = choose(
        "Production, so ask before each change",
        &YES_NO,
        new.production,
    )?;
    Ok(new)
}

fn ask_server(new: &mut Profile) -> Result<(), Failure> {
    new.host = ask_text("Host", new.host.as_deref(), check_host)?;
    new.port = ask_port(new.port, new.kind.default_port())?;
    new.database = ask_text("Name of the database", new.database.as_deref(), anything)?;
    new.user = ask_text("User", new.user.as_deref(), anything)?;
    let host = new.host.as_deref().unwrap_or("this server");
    new.password = ask_password(new.user.as_deref(), host, new.password.take())?;
    new.tls = choose("TLS", &TLS, new.tls)?;
    if matches!(new.tls, TlsMode::VerifyCa | TlsMode::VerifyFull) {
        let old = new.ca_file.as_ref().map(|path| path.display().to_string());
        let label = "File with certificates to trust, instead of those of the system";
        new.ca_file = ask_path(label, old.as_deref())?.map(Into::into);
    }
    Ok(())
}

fn ask_agent_login(new: &mut Profile) -> Result<(), Failure> {
    let old = new.agent_login.take();
    let label = "Another user for AI agents, so that the database limits them too";
    let user = ask_text(label, old.as_ref().map(|old| &*old.user), anything)?;
    if let Some(user) = user {
        // The password of one user is no use to another.
        let password = old
            .filter(|old| old.user == user)
            .and_then(|old| old.password);
        let host = new.host.as_deref().unwrap_or("this server");
        let password = ask_password(Some(&user), host, password)?;
        new.agent_login = Some(Login { user, password });
    }
    Ok(())
}

/// Names the user and host, because an old password that is kept goes to the new ones.
fn ask_password(
    user: Option<&str>,
    host: &str,
    old: Option<Secret>,
) -> Result<Option<Secret>, Failure> {
    let user = user.map(|user| format!("{} at ", printable(user)));
    let hint = if old.is_some() {
        " (empty keeps the old one)"
    } else {
        " (can be empty)"
    };
    let user = user.unwrap_or_default();
    let password =
        terminal::ask_secret(&format!("Password for {user}{}{hint}: ", printable(host)))?;
    Ok(if password.expose().is_empty() {
        old
    } else {
        Some(password)
    })
}

fn ask_text(
    label: &str,
    old: Option<&str>,
    check: impl Fn(&str) -> Result<(), String>,
) -> Result<Option<String>, Failure> {
    loop {
        let shown = old.map(|old| format!(" [{}]", printable(old)));
        let answer = terminal::ask(&format!("{label}{}: ", shown.unwrap_or_default()))?;
        match &*answer {
            "" => return Ok(old.map(ToOwned::to_owned)),
            "-" => return Ok(None),
            answer => match check(answer) {
                Ok(()) => return Ok(Some(answer.to_owned())),
                Err(problem) => eprintln!("  {problem}"),
            },
        }
    }
}

fn ask_path(label: &str, old: Option<&str>) -> Result<Option<String>, Failure> {
    let path = ask_text(label, old, anything)?;
    let path = path.map(|path| absolute(&path)).transpose()?;
    path.map(|path| path.into_os_string().into_string())
        .transpose()
        .map_err(|_| "this path is not UTF-8 text, so it can't be stored".into())
}

fn ask_port(old: Option<u16>, usual: Option<u16>) -> Result<Option<u16>, Failure> {
    let shown = old.or(usual).map(|port| port.to_string());
    let is_port = |answer: &str| match answer.parse::<u16>() {
        Ok(1..) => Ok(()),
        _ => Err("a port is a number from 1 to 65535".to_owned()),
    };
    let answer = ask_text("Port", shown.as_deref(), is_port)?;
    let port = answer.and_then(|answer| answer.parse().ok());
    // Not in the file unless it was before or is different.
    Ok(port.filter(|_| old.is_some() || port != usual))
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
            _ => eprintln!("  please answer with one of: {names}"),
        }
    }
}

fn anything(_: &str) -> Result<(), String> {
    Ok(())
}

/// Finds mistakes that the types allow but that would only confuse later.
pub fn check(profile: &Profile) -> Result<(), String> {
    if let Some(host) = &profile.host {
        check_host(host)?;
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

/// Doesn't quote the host: a URL can contain a password, and the host is shown in many places.
fn check_host(host: &str) -> Result<(), String> {
    let is_socket = host.starts_with('/');
    if host.is_empty()
        || host.contains(|c: char| c.is_whitespace() || c.is_control() || c == '@')
        || (!is_socket && host.contains('/'))
    {
        return Err(
            "the host is only a name or an address, not a URL. The user, the password and the \
             name of the database have their own places"
                .to_owned(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_is_not_a_host_and_is_not_quoted() {
        for host in ["db.example.com", "::1", "127.0.0.1", "/tmp"] {
            check_host(host).unwrap();
        }
        for host in [
            "postgres://app:hunter2@db/shop",
            "app:hunter2@db",
            "db/shop",
            "a b",
            "",
        ] {
            assert!(!check_host(host).unwrap_err().contains("hunter2"));
        }
    }
}
