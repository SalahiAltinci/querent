//! Asks for the values of a connection, one after the other. Up goes back a question, Esc and
//! Ctrl-C leave. A whole address at the question for the database or the host answers several at
//! once, and then only the rest is asked.

use std::{collections::BTreeSet, io, path::Path};

use querent_core::{
    Access, AgentAccess, AgentChanges, DatabaseKind, Login, Profile, Secret, SshTunnel, TlsMode,
};

use querent_vault::check_host;

use super::{
    absolute,
    address::{self, Address},
    console::{Console, Reply, say},
    shown::{has_server, in_brackets},
};
use crate::{Failure, terminal::printable};

const KINDS: [(&str, DatabaseKind); 5] = [
    ("postgres", DatabaseKind::Postgres),
    ("oracle", DatabaseKind::Oracle),
    ("mysql", DatabaseKind::Mysql),
    ("sqlite", DatabaseKind::Sqlite),
    ("redis", DatabaseKind::Redis),
];
/// Also understood: the other name of a server, and the database of the tests.
const MORE_KINDS: [(&str, DatabaseKind); 2] = [
    ("mariadb", DatabaseKind::Mysql),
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
const AGENT_CHANGES: [(&str, AgentChanges); 2] =
    [("never", AgentChanges::Never), ("ask", AgentChanges::Ask)];
pub const YES_NO: [(&str, bool); 2] = [("no", false), ("yes", true)];

pub fn name_of<T: PartialEq>(names: &[(&'static str, T)], value: T) -> &'static str {
    names
        .iter()
        .find(|(_, other)| *other == value)
        .map_or("?", |(name, _)| name)
}

/// The name of a kind as it is written in a sentence.
pub fn title(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::Postgres => "PostgreSQL",
        DatabaseKind::Oracle => "Oracle",
        DatabaseKind::Mysql => "MySQL or MariaDB",
        DatabaseKind::Sqlite => "SQLite",
        DatabaseKind::Redis => "Redis",
        DatabaseKind::Demo => "demo",
    }
}

/// Why a question has no answer.
pub enum Stop {
    Back,
    Leave,
    Failed(Failure),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.into())
    }
}

pub type Asked<T> = Result<T, Stop>;

fn asked<T>(reply: Reply<T>) -> Asked<T> {
    match reply {
        Reply::Answer(answer) => Ok(answer),
        Reply::Back => Err(Stop::Back),
        Reply::Leave => Err(Stop::Leave),
    }
}

/// Asks one question until `judge` takes the line, which it gets without the blanks around it.
pub fn answer<T>(
    console: &mut Console,
    label: &str,
    mut judge: impl FnMut(&str) -> Result<T, String>,
) -> Asked<T> {
    asked(console.ask(label, address::mask, |line| judge(line.trim()))?)
}

/// Asks for something that is not shown.
pub fn secret(console: &mut Console, label: &str) -> Asked<Secret> {
    let line = asked(console.ask_secret(label)?)?;
    Ok(Secret::new(line.to_string()))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Needed {
    Yes,
    No,
}

const SECRET_HERE: &str = "this looks like it holds a password, which has no place here. \
     Leave it out, it has a question of its own";
const ADDRESS_HERE: &str = "this looks like a whole address, which the question for the \
     database or the host takes. Only one value goes here";

/// Enter takes the old value, `-` none.
pub fn text(
    console: &mut Console,
    label: &str,
    old: Option<&str>,
    needed: Needed,
    check: impl Fn(&str) -> Result<(), String>,
) -> Asked<Option<String>> {
    line_of_text(console, label, old, needed, check, true)
}

/// With `holds_no_path`, what looks like a password is refused. A path can look like one.
fn line_of_text(
    console: &mut Console,
    label: &str,
    old: Option<&str>,
    needed: Needed,
    check: impl Fn(&str) -> Result<(), String>,
    holds_no_path: bool,
) -> Asked<Option<String>> {
    let shown = old.map(|old| format!(" [{}]", in_brackets(old)));
    let label = format!("{label}{}", shown.unwrap_or_default());
    answer(console, &label, |answer| {
        let value = match answer {
            "" => old,
            "-" => None,
            answer => Some(answer),
        };
        // A value that Enter keeps is not one that somebody has just typed.
        let typed = Some(answer).filter(|answer| !matches!(*answer, "" | "-"));
        if typed.is_some_and(|typed| typed.contains("://")) {
            return Err(ADDRESS_HERE.to_owned());
        }
        problem_of(value, needed, &check)?;
        // It would be on the screen, and in the file, where nothing hides it.
        if holds_no_path && typed.and_then(address::mask).is_some() {
            return Err(SECRET_HERE.to_owned());
        }
        Ok(value.map(ToOwned::to_owned))
    })
}

/// An old value can be wrong too, in a file that was made by hand.
fn problem_of(
    value: Option<&str>,
    needed: Needed,
    check: impl Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    match value {
        None if needed == Needed::Yes => Err("this needs an answer".to_owned()),
        Some(value) if value.contains(char::is_control) => {
            Err("this contains a control character. Please type it again".to_owned())
        }
        value => value.map_or(Ok(()), check),
    }
}

/// The choices, for the text of a question.
fn choices<T>(names: &[(&str, T)]) -> String {
    let names: Vec<&str> = names.iter().map(|(name, _)| *name).collect();
    names.join(", ")
}

/// `y` and `pos` are enough when only one choice starts like that. Two names of one choice,
/// as `mysql` and `mariadb`, don't make `m` unclear.
fn matching<T: Copy + PartialEq>(names: &[(&str, T)], answer: &str) -> Option<T> {
    let answer = answer.to_ascii_lowercase();
    let mut found = names.iter().filter(|(name, _)| name.starts_with(&answer));
    let (_, value) = found.next()?;
    found.all(|(_, other)| other == value).then_some(*value)
}

pub fn choose<T: Copy + PartialEq>(
    console: &mut Console,
    label: &str,
    names: &[(&'static str, T)],
    old: T,
) -> Asked<T> {
    let all = choices(names);
    let old_name = name_of(names, old);
    asked(console.ask_short(
        &format!("{label} ({all}) [{old_name}]"),
        |answer| match answer.trim() {
            "" => Ok(old),
            answer => {
                matching(names, answer).ok_or_else(|| format!("please answer with one of: {all}"))
            }
        },
    )?)
}

fn anything(_: &str) -> Result<(), String> {
    Ok(())
}

/// The questions, in their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Kind,
    Ssh,
    SshPort,
    SshUser,
    Host,
    Port,
    Database,
    Sid,
    User,
    Password,
    Tls,
    CaFile,
    File,
    Access,
    Agents,
    AgentUser,
    AgentPassword,
    AgentChanges,
    Production,
}

const STEPS: [Step; 19] = [
    Step::Kind,
    Step::Ssh,
    Step::SshPort,
    Step::SshUser,
    Step::Host,
    Step::Port,
    Step::Database,
    Step::Sid,
    Step::User,
    Step::Password,
    Step::Tls,
    Step::CaFile,
    Step::File,
    Step::Access,
    Step::Agents,
    Step::AgentUser,
    Step::AgentPassword,
    Step::AgentChanges,
    Step::Production,
];

/// The machine that a password was given for, seen from here.
fn way_of(profile: &Profile) -> Option<(String, u16)> {
    let ssh = profile.ssh.as_ref()?;
    Some((ssh.host.clone(), ssh.port.unwrap_or(22)))
}

struct Wizard<'a> {
    console: &'a mut Console,
    new: Profile,
    /// Questions that an address has answered. They are only asked when somebody goes back.
    given: BTreeSet<Step>,
    /// The way to the database in the file that is edited.
    old_way: Option<(String, u16)>,
    /// Whether the passwords still are the ones from the file. Those don't move to another
    /// machine behind another SSH server, which nobody has typed them for.
    is_old_password: bool,
    is_old_agent_password: bool,
}

/// Asks for a new connection, or for what to change in an old one. Values that have no
/// question, such as most `options`, stay as they are.
pub fn ask(console: &mut Console, old: Option<&Profile>) -> Result<Profile, Failure> {
    let (nothing, leaves) = match old {
        Some(_) => ("nothing was changed", "without changing anything"),
        None => ("nothing was added", "without adding anything"),
    };
    say(&format!(
        "Enter takes the value in [brackets], `-` means none. Up goes back a question, Esc or \
         Ctrl-C leaves {leaves}."
    ));
    let new = old.cloned().unwrap_or_else(|| Profile {
        host: Some("localhost".to_owned()),
        ..Profile::new(DatabaseKind::Postgres)
    });
    let mut wizard = Wizard {
        console,
        old_way: old.and_then(way_of),
        is_old_password: old.is_some(),
        is_old_agent_password: old.is_some(),
        new,
        given: BTreeSet::new(),
    };
    let mut at = 0;
    let mut is_back = false;
    while at < STEPS.len() {
        let step = STEPS[at];
        if !wizard.applies(step) || (!is_back && wizard.given.contains(&step)) {
            at += 1;
            continue;
        }
        is_back = false;
        wizard.given.remove(&step);
        match wizard.question(step) {
            Ok(()) => {
                wizard.check_way();
                at += 1;
            }
            Err(Stop::Back) => match STEPS[..at].iter().rposition(|step| wizard.applies(*step)) {
                Some(before) => {
                    at = before;
                    is_back = true;
                }
                None => say("  this is the first question"),
            },
            Err(Stop::Leave) => return Err(nothing.into()),
            Err(Stop::Failed(error)) => return Err(error),
        }
    }
    wizard.drop_blind_agent_login(old);
    // Without the question, nobody has agreed to it. It mustn't come back when agents may see the
    // connection again.
    if !wizard.applies(Step::AgentChanges) {
        wizard.new.agent_changes = AgentChanges::Never;
    }
    Ok(wizard.new)
}

/// The machine and port that a password is sent to.
fn server_of(profile: &Profile) -> (Option<String>, Option<u16>, Option<(String, u16)>) {
    let host = profile.host.as_ref().map(|host| host.to_ascii_lowercase());
    let port = profile.port.or(profile.kind.default_port());
    (host, port, way_of(profile))
}

/// With `agents = none` there is no question about the login for agents. So nothing says where
/// its password would go after a change of the server, and it isn't kept.
pub fn drops_agent_login(new: &Profile, old: Option<&Profile>) -> bool {
    new.agents == AgentAccess::None
        && new.agent_login.is_some()
        && old.is_none_or(|old| server_of(old) != server_of(new))
}

pub const BLIND_AGENT_LOGIN: &str = "AI agents don't see this connection, so their login isn't \
     kept for another server. `querent connection edit` asks for one when they may see it.";

impl Wizard<'_> {
    fn drop_blind_agent_login(&mut self, old: Option<&Profile>) {
        if drops_agent_login(&self.new, old) {
            self.new.agent_login = None;
            say(BLIND_AGENT_LOGIN);
        }
    }

    fn applies(&self, step: Step) -> bool {
        let new = &self.new;
        let server = has_server(new.kind);
        match step {
            Step::Kind | Step::Access | Step::Agents | Step::Production => true,
            Step::File => new.kind == DatabaseKind::Sqlite,
            Step::Ssh | Step::Host | Step::Port | Step::Database | Step::User | Step::Password => {
                server
            }
            Step::Tls => server,
            Step::SshPort | Step::SshUser => server && new.ssh.is_some(),
            Step::Sid => new.kind == DatabaseKind::Oracle && new.database.is_none(),
            // One that is set already may be used in the other modes too.
            Step::CaFile => {
                server
                    && (new.ca_file.is_some()
                        || matches!(new.tls, TlsMode::VerifyCa | TlsMode::VerifyFull))
            }
            Step::AgentChanges => {
                new.agents != AgentAccess::None && new.access == Access::ReadWrite
            }
            Step::AgentUser => server && new.agents != AgentAccess::None,
            Step::AgentPassword => self.applies(Step::AgentUser) && new.agent_login.is_some(),
        }
    }

    fn question(&mut self, step: Step) -> Asked<()> {
        match step {
            Step::Kind => self.kind(),
            Step::Ssh => self.ssh(),
            Step::SshPort => self.ssh_port(),
            Step::SshUser => self.ssh_user(),
            Step::Host => self.host(),
            Step::Port => self.port(),
            Step::Database => self.database(),
            Step::Sid => self.sid(),
            Step::User => self.user(),
            Step::Password => self.password(),
            Step::Tls => {
                self.new.tls = choose(self.console, "TLS", &TLS, self.new.tls)?;
                Ok(())
            }
            Step::CaFile => {
                let old = self.new.ca_file.as_ref();
                let old = old.map(|path| path.display().to_string());
                let label = "File with certificates to trust, instead of those of the system";
                let path = self.path(label, old.as_deref(), Needed::No)?;
                self.new.ca_file = path.map(Into::into);
                Ok(())
            }
            Step::File => self.file(),
            Step::Access => {
                self.new.access =
                    choose(self.console, "Your own access", &ACCESS, self.new.access)?;
                Ok(())
            }
            Step::Agents => self.agents(),
            Step::AgentChanges => self.agent_changes(),
            Step::AgentUser => self.agent_user(),
            Step::AgentPassword => self.agent_password(),
            Step::Production => {
                let label = "Production, so ask before each change";
                self.new.production = choose(self.console, label, &YES_NO, self.new.production)?;
                Ok(())
            }
        }
    }

    /// Another SSH server leads to another machine, which gets no password that was not typed
    /// for it.
    fn check_way(&mut self) {
        if way_of(&self.new) == self.old_way {
            return;
        }
        let password = self.is_old_password && self.new.password.take().is_some();
        let agents = self.new.agent_login.as_mut();
        let agents = self.is_old_agent_password
            && agents.is_some_and(|login| login.password.take().is_some());
        if password || agents {
            say("Behind another SSH server is another machine, so please type the password again.");
        }
    }

    fn set_kind(&mut self, kind: DatabaseKind) {
        let old = std::mem::replace(&mut self.new.kind, kind);
        if old != kind {
            // They mean something else there, or nothing.
            self.new.port = None;
            self.new.options.clear();
            let numbered = [old, kind].contains(&DatabaseKind::Redis);
            if !has_server(old) || !has_server(kind) || numbered {
                self.new.database = None;
            }
        }
        if !has_server(kind) {
            if self.new.ssh.is_some() && kind == DatabaseKind::Sqlite {
                say("SQLite opens a file of this computer, so there is no SSH server.");
            }
            self.new.host = None;
            self.new.port = None;
            self.new.user = None;
            self.new.password = None;
            self.new.agent_login = None;
            self.new.tls = TlsMode::default();
            self.new.ca_file = None;
            self.new.ssh = None;
        } else if !has_server(old) {
            self.new.host = Some("localhost".to_owned());
        }
    }

    fn kind(&mut self) -> Asked<()> {
        let old = self.new.kind;
        let label = format!(
            "Database ({}) or a whole address [{}]",
            choices(&KINDS),
            name_of(&KINDS, old)
        );
        let all: Vec<(&str, DatabaseKind)> = KINDS.iter().chain(&MORE_KINDS).copied().collect();
        let taken = answer(self.console, &label, |answer| {
            if answer.is_empty() {
                return Ok(Named::Nothing);
            }
            if address::is_address(answer) {
                return read_address(answer, old).map(Named::Address);
            }
            matching(&all, answer).map(Named::Kind).ok_or_else(|| {
                format!(
                    "please answer with one of: {}, or an address such as \
                     postgres://user@host/database",
                    choices(&KINDS)
                )
            })
        })?;
        match taken {
            Named::Nothing | Named::Value(_) => {}
            Named::Address(found) => self.address(found),
            Named::Kind(kind) => {
                // What an address has answered for another kind may not hold here.
                if kind != old {
                    self.given.clear();
                }
                self.set_kind(kind);
            }
        }
        Ok(())
    }

    /// Takes what an address says, and tells what was understood.
    fn address(&mut self, (found, kind): (Address, DatabaseKind)) {
        self.set_kind(kind);
        // Only what this address says counts as answered.
        self.given = BTreeSet::from([Step::Kind]);
        understood(&found, kind);
        self.take(found, kind);
    }

    fn take(&mut self, found: Address, kind: DatabaseKind) {
        if kind == DatabaseKind::Sqlite {
            self.new.database = found.database;
            self.given.insert(Step::File);
            self.note_missing_file();
            return;
        }
        if let Some(host) = found.host {
            self.new.host = Some(host);
            // Without a port in the address it is the usual one.
            self.new.port = found.port.filter(|port| Some(*port) != kind.default_port());
            self.given.extend([Step::Host, Step::Port]);
            if self.new.ssh.is_some() {
                say("The host is meant as the SSH server sees it.");
            }
        }
        if let Some(database) = found.database {
            self.new.database = Some(database);
            self.new.options.remove("sid");
            self.given.extend([Step::Database, Step::Sid]);
        }
        if let Some(sid) = found.sid {
            self.new.database = None;
            self.new.options.insert("sid".to_owned(), sid);
            self.given.extend([Step::Database, Step::Sid]);
        }
        if let Some(tls) = found.tls {
            self.new.tls = tls;
            self.given.insert(Step::Tls);
        }
        // Redis signs in with a password alone, so an address with one says that there is no
        // user. The others need one, which is asked.
        let is_password_alone = kind == DatabaseKind::Redis && found.password.is_some();
        if found.user.is_some() || is_password_alone {
            self.new.user = found.user;
            self.given.insert(Step::User);
        }
        if found.password.is_some() {
            self.new.password = found.password;
            self.is_old_password = false;
            self.given.insert(Step::Password);
        }
    }

    fn ssh(&mut self) -> Asked<()> {
        let old = self.new.ssh.clone();
        let is_server = |answer: &str| server(answer).take_apart().map(drop);
        let old_host = old.as_ref().map(|ssh| &*ssh.host);
        let label = "SSH server to go through, if any";
        let answer = text(self.console, label, old_host, Needed::No, is_server)?;
        self.new.ssh = match answer {
            None => None,
            // `me@server:2222`. The next questions show what was understood.
            Some(answer) => {
                let mut ssh = server(&answer)
                    .take_apart()
                    .map_err(|error| Stop::Failed(error.into()))?;
                // The old values belong to the old server.
                if let Some(old) = old.filter(|old| old.host == ssh.host) {
                    ssh.port = ssh.port.or(old.port);
                    ssh.user = ssh.user.or(old.user);
                }
                Some(ssh)
            }
        };
        Ok(())
    }

    fn ssh_port(&mut self) -> Asked<()> {
        let Some(ssh) = &self.new.ssh else {
            return Ok(());
        };
        let shown = ssh.port.map(|port| port.to_string());
        let label = "SSH port, if not the usual one";
        let port = text(self.console, label, shown.as_deref(), Needed::No, is_port)?;
        if let Some(ssh) = &mut self.new.ssh {
            ssh.port = port.and_then(|port| port.parse().ok());
        }
        Ok(())
    }

    fn ssh_user(&mut self) -> Asked<()> {
        let Some(ssh) = self.new.ssh.clone() else {
            return Ok(());
        };
        let is_user = |user: &str| {
            SshTunnel {
                user: Some(user.to_owned()),
                ..ssh.clone()
            }
            .check()
        };
        let label = "SSH user, if not the usual one";
        let user = text(
            self.console,
            label,
            ssh.user.as_deref(),
            Needed::No,
            is_user,
        )?;
        if let Some(ssh) = &mut self.new.ssh {
            ssh.user = user;
        }
        Ok(())
    }

    fn host(&mut self) -> Asked<()> {
        let label = if self.new.ssh.is_some() {
            "Host as the SSH server sees it, or a whole address"
        } else {
            "Host or a whole address"
        };
        let old = self.new.host.clone();
        let kind = self.new.kind;
        let shown = old.as_deref().map(|old| format!(" [{}]", in_brackets(old)));
        let label = format!("{label}{}", shown.unwrap_or_default());
        let taken = answer(self.console, &label, |answer| {
            // Only what somebody types now is an address, never what a file says.
            if address::is_address(answer) {
                return read_address(answer, kind).map(Named::Address);
            }
            let value = match answer {
                "" => old.as_deref(),
                "-" => None,
                answer => Some(answer),
            };
            // `app:secret` has one `:`, and an address of IPv6 has more.
            let check = |host: &str| {
                check_host(host)?;
                match !answer.is_empty() && host.matches(':').count() == 1 {
                    true => Err("a host has no `:`. A port can be typed behind it, as in \
                                 db:5432, or at its question"
                        .to_owned()),
                    false => Ok(()),
                }
            };
            problem_of(value, Needed::Yes, check)?;
            Ok(Named::Value(value.map(ToOwned::to_owned)))
        })?;
        match taken {
            Named::Address(found) => self.address(found),
            Named::Value(host) => self.new.host = host,
            Named::Nothing | Named::Kind(_) => {}
        }
        Ok(())
    }

    fn port(&mut self) -> Asked<()> {
        let (old, usual) = (self.new.port, self.new.kind.default_port());
        let shown = old.or(usual).map(|port| port.to_string());
        let answer = text(self.console, "Port", shown.as_deref(), Needed::No, is_port)?;
        let port = answer.and_then(|answer| answer.parse().ok());
        // Not in the file unless it was before or is different.
        self.new.port = port.filter(|_| old.is_some() || port != usual);
        Ok(())
    }

    fn database(&mut self) -> Asked<()> {
        let old = self.new.database.clone();
        let old = old.as_deref();
        match self.new.kind {
            DatabaseKind::Redis => {
                let is_number = |answer: &str| match answer.parse::<u32>() {
                    Ok(_) => Ok(()),
                    Err(_) => Err("a Redis database is a number, such as 0".to_owned()),
                };
                let shown = Some(old.unwrap_or("0"));
                let label = "Number of the database";
                let answer = text(self.console, label, shown, Needed::No, is_number)?;
                // Not in the file unless it was before or is different.
                self.new.database = answer.filter(|number| old.is_some() || number != "0");
            }
            DatabaseKind::Oracle => {
                let label = "Service name of the database, or `-` for one that has a SID";
                self.new.database = text(self.console, label, old, Needed::No, anything)?;
                if self.new.database.is_some() {
                    // Only one of the two can name the database.
                    self.new.options.remove("sid");
                }
            }
            _ => {
                let label = "Name of the database";
                self.new.database = text(self.console, label, old, Needed::No, anything)?;
            }
        }
        Ok(())
    }

    fn sid(&mut self) -> Asked<()> {
        let old = self.new.options.get("sid").cloned();
        let sid = text(self.console, "SID", old.as_deref(), Needed::Yes, anything)?;
        if let Some(sid) = sid {
            self.new.options.insert("sid".to_owned(), sid);
        }
        Ok(())
    }

    fn user(&mut self) -> Asked<()> {
        // Redis can work without one, the others can't.
        let (label, needed) = match self.new.kind {
            DatabaseKind::Redis => ("User, if any", Needed::No),
            DatabaseKind::Demo => ("User", Needed::No),
            _ => ("User", Needed::Yes),
        };
        let old = self.new.user.clone();
        self.new.user = text(self.console, label, old.as_deref(), needed, anything)?;
        Ok(())
    }

    fn password(&mut self) -> Asked<()> {
        let old = self.new.password.take();
        let kept = match (&old, self.is_old_password) {
            (None, _) => "Enter or `-` for none",
            (Some(_), true) => "Enter keeps the old one, `-` removes it",
            (Some(_), false) => "Enter keeps it, `-` removes it",
        };
        let label = password_label(self.new.user.as_deref(), &place(&self.new), kept);
        let password = match secret(self.console, &label) {
            Ok(password) => password,
            Err(stop) => {
                self.new.password = old;
                return Err(stop);
            }
        };
        match password.expose() {
            "" => self.new.password = old,
            "-" => self.new.password = None,
            _ => {
                self.new.password = Some(password);
                self.is_old_password = false;
            }
        }
        Ok(())
    }

    fn file(&mut self) -> Asked<()> {
        let old = self.new.database.clone();
        let kind = self.new.kind;
        let shown = old.as_deref().map(|old| format!(" [{}]", in_brackets(old)));
        let label = format!("File{}", shown.unwrap_or_default());
        let taken = answer(self.console, &label, |answer| {
            if address::is_address(answer) {
                return read_address(answer, kind).map(Named::Address);
            }
            let value = match answer {
                "" => old.as_deref(),
                "-" => None,
                answer => Some(answer),
            };
            problem_of(value, Needed::Yes, anything)?;
            value.map(absolute_text).transpose().map(Named::Value)
        })?;
        match taken {
            Named::Address(found) => self.address(found),
            Named::Value(path) => {
                self.new.database = path;
                self.note_missing_file();
            }
            Named::Nothing | Named::Kind(_) => {}
        }
        Ok(())
    }

    /// Only its name is looked at: opening the file is for SQLite alone.
    fn note_missing_file(&self) {
        if let Some(file) = &self.new.database
            && !Path::new(file).exists()
        {
            say(&format!(
                "  There is no file {} yet. Connecting fails until there is one.",
                printable(file)
            ));
        }
    }

    fn path(&mut self, label: &str, old: Option<&str>, needed: Needed) -> Asked<Option<String>> {
        let usable = |path: &str| absolute_text(path).map(drop);
        let path = line_of_text(self.console, label, old, needed, usable, false)?;
        let path = path.as_deref().map(absolute_text).transpose();
        path.map_err(|error| Stop::Failed(error.into()))
    }

    fn agents(&mut self) -> Asked<()> {
        if self.new.kind == DatabaseKind::Redis {
            say(
                "An AI agent with `schema` gets no values, but it sees how the names of keys \
                 begin, which can name customers, and about how many keys there are.",
            );
        } else {
            say(
                "An AI agent with `schema` gets no rows, but some data is part of a schema: \
                 default values, enum values, conditions, names of partitions, and about how \
                 many rows there are.",
            );
        }
        self.new.agents = choose(self.console, "AI agents see", &AGENTS, self.new.agents)?;
        Ok(())
    }

    fn agent_changes(&mut self) -> Asked<()> {
        say(
            "With `ask`, an AI agent can ask you for a change. You see what would run, and it runs \
             with your own user only after you have used Touch ID or the password of this computer.",
        );
        if self.new.kind == DatabaseKind::Mysql {
            say(
                "MySQL and MariaDB show triggers only to a user with the right `TRIGGER`. Without \
                 it each question says MAYBE MORE. The test at the end says whether yours has it.",
            );
        }
        let label = "Agents may ask you for changes";
        let old = self.new.agent_changes;
        self.new.agent_changes = choose(self.console, label, &AGENT_CHANGES, old)?;
        Ok(())
    }

    fn agent_user(&mut self) -> Asked<()> {
        let old = self.new.agent_login.clone();
        let label = "Another user for AI agents, so that the database limits them too";
        let old_user = old.as_ref().map(|old| &*old.user);
        let user = text(self.console, label, old_user, Needed::No, anything)?;
        self.new.agent_login = user.map(|user| {
            // The password of one user is no use to another.
            let password = old
                .filter(|old| old.user == user)
                .and_then(|old| old.password);
            Login { user, password }
        });
        Ok(())
    }

    fn agent_password(&mut self) -> Asked<()> {
        let Some(login) = self.new.agent_login.clone() else {
            return Ok(());
        };
        let kept = match (&login.password, self.is_old_agent_password) {
            (None, _) => "Enter or `-` for none",
            (Some(_), true) => "Enter keeps the old one, `-` removes it",
            (Some(_), false) => "Enter keeps it, `-` removes it",
        };
        let label = password_label(Some(&login.user), &place(&self.new), kept);
        let password = secret(self.console, &label)?;
        let Some(login) = &mut self.new.agent_login else {
            return Ok(());
        };
        match password.expose() {
            "" => {}
            "-" => login.password = None,
            _ => {
                login.password = Some(password);
                self.is_old_agent_password = false;
            }
        }
        Ok(())
    }
}

/// What a line at a question that also takes an address is.
enum Named {
    Nothing,
    Kind(DatabaseKind),
    Value(Option<String>),
    Address((Address, DatabaseKind)),
}

/// What an address says, or why it can't be taken. `kind` is the one of the connection, for an
/// address that names none.
fn read_address(text: &str, kind: DatabaseKind) -> Result<(Address, DatabaseKind), String> {
    let mut found = address::parse(text)?;
    if let Some(host) = &found.host {
        check_host(host)?;
        if host.starts_with('/') {
            return Err("the host in an address is no path".to_owned());
        }
    }
    let kind = found.kind.unwrap_or(kind);
    if kind == DatabaseKind::Sqlite && found.host.is_some() {
        return Err("a SQLite database is a file, so it has a path and no host".to_owned());
    }
    if let Some(path) = found.database.take_if(|_| kind == DatabaseKind::Sqlite) {
        found.database = Some(absolute_text(&path)?);
    }
    Ok((found, kind))
}

/// Says what an address says, without the password.
fn understood(found: &Address, kind: DatabaseKind) {
    let mut lines = vec!["Understood:".to_owned()];
    if kind == DatabaseKind::Sqlite {
        let file = found.database.as_deref().unwrap_or_default();
        lines.push(format!("  SQLite, the file {}", printable(file)));
    } else {
        lines.push(format!("  {}", title(kind)));
        if let Some(host) = &found.host {
            lines.push(format!("  host {}", printable(host)));
            let port = found.port.or(kind.default_port());
            if let Some(port) = port {
                lines.push(format!("  port {port}"));
            }
        }
        if let Some(database) = &found.database {
            lines.push(format!("  database {}", printable(database)));
        }
        if let Some(sid) = &found.sid {
            lines.push(format!("  SID {}", printable(sid)));
        }
        if let Some(user) = &found.user {
            lines.push(format!("  user {}", in_brackets(user)));
        }
        if found.password.is_some() {
            lines.push("  a password".to_owned());
        }
        if let Some(tls) = found.tls {
            lines.push(format!("  TLS {}", name_of(&TLS, tls)));
        }
    }
    say(&lines.join("\n"));
    if !found.ignored.is_empty() {
        say(&format!(
            "Left out, because Querent has no place for it: {}.",
            found.ignored.join(", ")
        ));
    }
    if found.password.is_some() {
        say("The password was on the screen while you typed it.");
    }
    if found.is_decoded {
        say("The `%` codes in the password were read as in a URL.");
    }
}

fn server(host: &str) -> SshTunnel {
    SshTunnel {
        host: host.to_owned(),
        port: None,
        user: None,
    }
}

/// The path that the user means, as it is stored.
fn absolute_text(path: &str) -> Result<String, String> {
    absolute(path)
        .map_err(|error| format!("this path can't be used: {error}"))?
        .into_os_string()
        .into_string()
        .map_err(|_| "this path is not UTF-8 text, so it can't be stored".to_owned())
}

/// Where a password goes.
pub fn place(profile: &Profile) -> String {
    let host = profile.host.as_deref().unwrap_or("this server");
    match &profile.ssh {
        Some(ssh) => format!("{host} behind {}", ssh.host),
        None => host.to_owned(),
    }
}

/// Names the user and host, because an old password that is kept goes to the new ones.
pub fn password_label(user: Option<&str>, place: &str, hint: &str) -> String {
    let user = user.map(|user| format!("{} at ", in_brackets(user)));
    let user = user.unwrap_or_default();
    format!("Password for {user}{} ({hint})", printable(place))
}

fn is_port(answer: &str) -> Result<(), String> {
    match answer.parse::<u16>() {
        Ok(1..) => Ok(()),
        _ => Err("a port is a number from 1 to 65535".to_owned()),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_can_be_cut_short_while_it_stays_clear() {
        let all: Vec<(&str, DatabaseKind)> = KINDS.iter().chain(&MORE_KINDS).copied().collect();
        assert_eq!(matching(&all, "m"), Some(DatabaseKind::Mysql));
        assert_eq!(matching(&all, "Po"), Some(DatabaseKind::Postgres));
        assert_eq!(matching(&all, "x"), None);
        assert_eq!(matching(&AGENTS, ""), None);
        assert_eq!(matching(&AGENTS, "s"), Some(AgentAccess::Schema));
    }
}
