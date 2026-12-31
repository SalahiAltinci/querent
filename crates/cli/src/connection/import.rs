//! `querent connection import datagrip`: takes over the data sources of DataGrip.
//!
//! The files can come from a repository that somebody else has written. So only the values that
//! have a place in a connection are taken, everything that decides where a password goes is on
//! the screen before the question for it, and whatever else a file says, such as parameters that
//! name files or classes, is left out and named.

use std::{
    collections::HashSet,
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
};

use querent_core::{Access, DatabaseKind, Profile, ProfileStore, Secret, SshTunnel, TlsMode};
use querent_vault::{Vault, check_host};
use unicode_width::UnicodeWidthStr;

use super::{
    address,
    console::{Console, say},
    datagrip::{self, Found, Source, SshConfig, SshUse},
    note_missing_passphrase,
    questions::{self, Asked, Needed, Stop, TLS, YES_NO, choose, name_of, secret, title},
    shown::has_server,
    tell,
};
use crate::{
    Failure, terminal,
    terminal::{printable, quoted, set_apart, width},
};

/// Names, hosts and users beyond this are not real.
const LONGEST: usize = 253;
/// What is shown of a value that only describes the connection, so that it stays on one line.
const SHOWN: usize = 40;

/// What a data source becomes, before the passwords are asked.
struct Draft {
    /// Its name in DataGrip, and the one that it gets here.
    original: String,
    name: String,
    profile: Profile,
    /// What is left out, and what the person has to do. Each is a line of its own, with what
    /// comes from outside behind the margin after a line break.
    notes: Vec<String>,
    /// Why it looks like a production database.
    production: Option<&'static str>,
    /// The TLS mode that the file asks for, where it is a lax one for another computer.
    lax_tls: Option<TlsMode>,
    /// DataGrip signs in without a password.
    no_password: bool,
    /// The connection that there is already to the same database with the same user.
    existing: Option<String>,
}

#[derive(Default, Clone)]
enum Password {
    /// Nothing is saved, and `edit` can ask for it.
    #[default]
    Later,
    /// The database wants none.
    None,
    Typed(Secret),
    /// The same as that of an earlier one to the same server, with its place among the chosen
    /// ones. Copied when it is asked, so that later changes there don't move it.
    Copied(Secret, usize),
}

#[derive(Default, Clone)]
struct Answers {
    skip: bool,
    name: Option<String>,
    user: Option<String>,
    production: Option<bool>,
    tls: Option<TlsMode>,
    password: Password,
}

pub fn datagrip(vault: &Vault, paths: &[PathBuf]) -> Result<(), Failure> {
    if paths.is_empty() {
        say(datagrip::WHERE);
        return Ok(());
    }
    if !terminal::can_ask() {
        return Err("run this in a terminal, it has to ask which ones to take".into());
    }
    // Before anybody types passwords for nothing.
    let own = vault.own_key()?;
    vault.check_writable(None)?;
    let found = datagrip::read(paths)?;
    if found.sources.is_empty() {
        let mut problems = found.problems.clone();
        problems.push("there are no data sources in these files".to_owned());
        return Err(problems.join("\n").into());
    }
    let mut drafts: Vec<Draft> = Vec::new();
    let mut refused = Vec::new();
    for source in &found.sources {
        match draft(source, &found) {
            // The same source in two folders with the same values is one.
            Ok(draft) if drafts.iter().any(|other| draft.is_same_as(other)) => {}
            Ok(draft) => drafts.push(draft),
            Err(reason) => refused.push((label(&source.name), reason)),
        }
    }
    let existing = existing(vault)?;
    let mut names = HashSet::new();
    for draft in &mut drafts {
        draft.name = free_name(vault, &draft.name, &names);
        names.insert(draft.name.to_ascii_lowercase());
        let same = existing
            .iter()
            .find(|(_, profile)| place_of(profile) == place_of(&draft.profile));
        draft.existing = same.map(|(name, _)| name.clone());
    }
    list(&drafts, &refused, &found);
    if drafts.is_empty() {
        return Err("Querent can't take over any of them".into());
    }
    let chosen = ask(vault, &drafts)?;
    let mut added = Vec::new();
    let mut without_password = Vec::new();
    let mut problems = Vec::new();
    for (at, answers) in chosen {
        let draft = &drafts[at];
        let mut profile = draft.profile.clone();
        let name = answers.name.unwrap_or_else(|| draft.name.clone());
        profile.user = answers.user.or(profile.user);
        profile.production = answers.production.unwrap_or(false);
        profile.tls = answers.tls.unwrap_or(profile.tls);
        profile.password = match answers.password {
            Password::Typed(password) | Password::Copied(password, _) => Some(password),
            Password::None => None,
            Password::Later => {
                if has_server(profile.kind) && !draft.no_password {
                    without_password.push(name.clone());
                }
                None
            }
        };
        let written = questions::check(&profile)
            .map_err(Failure::from)
            .and_then(|()| Ok(vault.create(&name, &profile, Vec::new())?));
        match written {
            Ok(_) => added.push((name, profile)),
            Err(error) => problems.push(format!("`{name}` was not added: {error}")),
        }
    }
    report(&added, &without_password)?;
    if !own.has_passphrase && !added.is_empty() {
        note_missing_passphrase()?;
    }
    match problems.is_empty() {
        true => Ok(()),
        false => Err(problems.join("\n").into()),
    }
}

fn report(added: &[(String, Profile)], without_password: &[String]) -> Result<(), Failure> {
    if added.is_empty() {
        tell("Nothing was added.")?;
        return Ok(());
    }
    let names: Vec<&str> = added.iter().map(|(name, _)| name.as_str()).collect();
    tell(&format!("Added {}: {}.", names.len(), names.join(", ")))?;
    if !without_password.is_empty() {
        tell(&format!(
            "No password yet: {}. `querent connection edit <name>` asks for it.",
            without_password.join(", ")
        ))?;
    }
    let through_ssh: Vec<&str> = added
        .iter()
        .filter(|(_, profile)| profile.ssh.is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    if !through_ssh.is_empty() {
        tell(&format!(
            "Through SSH: {}. When a server is new to you, or wants a password or a \
             passphrase, `querent connection login <name>` signs in.",
            through_ssh.join(", ")
        ))?;
    }
    tell(
        "AI agents see the schema of these, not their rows, as for every new connection. \
         `querent connection edit <name>` changes that, also to `none`.",
    )?;
    tell("`querent connection test <name>` tries one.")?;
    Ok(())
}

/// A value from a file, quoted and short enough for one line.
fn value(text: &str) -> String {
    if text.chars().count() <= SHOWN {
        return quoted(text);
    }
    let start: String = text.chars().take(SHOWN - 1).collect();
    quoted(&format!("{start}…"))
}

/// Shows what was found, as a table where it fits.
fn list(drafts: &[Draft], refused: &[(String, String)], found: &Found) {
    say(&format!(
        "Found {} in DataGrip's files. Passwords are not in them, so each one is asked. Querent \
         never opens the Keychain or a KeePass file.",
        match drafts.len() + refused.len() {
            1 => "1 data source".to_owned(),
            count => format!("{count} data sources"),
        }
    ));
    let width = width().unwrap_or(80);
    let rows: Vec<[String; 5]> = drafts
        .iter()
        .enumerate()
        .map(|(at, draft)| {
            let profile = &draft.profile;
            [
                (at + 1).to_string(),
                draft.name.clone(),
                profile.kind.to_string(),
                value(&place(profile)),
                profile.user.as_deref().map_or("-".to_owned(), value),
            ]
        })
        .collect();
    let header = ["#", "NAME", "KIND", "HOST", "USER"].map(ToOwned::to_owned);
    let mut widths = header.clone().map(|cell| cell.width());
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    if !drafts.is_empty() && widths.iter().sum::<usize>() + 2 * 4 < width {
        say("");
        for row in std::iter::once(&header).chain(&rows) {
            let cells: Vec<String> = row
                .iter()
                .zip(widths)
                .enumerate()
                .map(|(column, (cell, width))| {
                    let space = " ".repeat(width - cell.width());
                    match column {
                        0 => space + cell,
                        _ => cell.clone() + &space,
                    }
                })
                .collect();
            say(cells.join("  ").trim_end());
        }
    } else {
        for [number, name, kind, place, user] in &rows {
            say(&format!("\n{number:>2}  {name}"));
            say(&format!("    {kind} {place}"));
            if user != "-" {
                say(&format!("    user {user}"));
            }
        }
    }
    let there: Vec<String> = drafts
        .iter()
        .enumerate()
        .filter_map(|(at, draft)| {
            let name = draft.existing.as_ref()?;
            Some(format!("  {} as `{}`", at + 1, printable(name)))
        })
        .collect();
    if !there.is_empty() {
        say(&format!(
            "\nThere already, so not among the new ones:\n{}",
            there.join("\n")
        ));
    }
    if !refused.is_empty() {
        say("\nQuerent can't take these over:");
        for (name, reason) in refused {
            say(&format!("  {name}: {reason}"));
        }
    }
    if !found.problems.is_empty() {
        say("\nNot read:");
        for problem in &found.problems {
            say(problem);
        }
    }
    if !found.elsewhere.is_empty() {
        say("\nDataGrip's settings also list these projects. Name them to take theirs:");
        say(&set_apart(&found.elsewhere.join("\n")));
    }
    say("");
}

/// The host, port and database, or the file.
fn place(profile: &Profile) -> String {
    match (&profile.host, &profile.database) {
        (Some(host), database) => {
            let port = profile
                .port
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            let database = database
                .as_ref()
                .map(|database| format!("/{database}"))
                .unwrap_or_default();
            format!("{host}{port}{database}")
        }
        (None, database) => database.clone().unwrap_or_default(),
    }
}

/// What makes two connections the same: the database, the way to it, and who signs in there.
fn place_of(profile: &Profile) -> (DatabaseKind, Server, &str, &str) {
    // Oracle names a database by its service or by its SID.
    let database = profile.database.as_ref();
    let database = database.or_else(|| profile.options.get("sid"));
    (
        profile.kind,
        server_of(profile),
        database.map(String::as_str).unwrap_or_default(),
        profile.user.as_deref().unwrap_or_default(),
    )
}

/// The machine and port, and the SSH server in front of them: behind another one the same name
/// is another machine.
type Server = (String, Option<u16>, Option<(String, u16)>);

/// Where a password goes: the machine, seen from here.
fn server_of(profile: &Profile) -> Server {
    let host = profile.host.as_deref().unwrap_or_default();
    let ssh = profile.ssh.as_ref();
    (
        host.to_ascii_lowercase(),
        profile.port.or(profile.kind.default_port()),
        ssh.map(|ssh| (ssh.host.to_ascii_lowercase(), ssh.port.unwrap_or(22))),
    )
}

/// The connections that there are already. Their files have to be opened for that.
fn existing(vault: &Vault) -> Result<Vec<(String, Profile)>, Failure> {
    let names = vault.names()?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    if vault.is_locked() {
        say("To see which of these you have already, Querent opens your connection files.");
        if let Err(error) = super::unlock(vault) {
            say(&format!(
                "  {error}. Those that you have already are not marked."
            ));
            return Ok(Vec::new());
        }
    }
    let read = names.into_iter().filter_map(|name| {
        let file = vault.read(&name).ok()?;
        Some((name, file.profile))
    });
    Ok(read.collect())
}

/// What a connection is, at the beginning of its questions. Values from the files are in quotes
/// and short, so that they can't pose as other lines.
fn describe(draft: &Draft) {
    let profile = &draft.profile;
    let mut lines = Vec::new();
    if draft.original != draft.name {
        lines.push(format!("In DataGrip: {}", label(&draft.original)));
    }
    if profile.kind != DatabaseKind::Sqlite {
        let port = profile.port.or(profile.kind.default_port());
        let port = port
            .map(|port| format!(", port {port}"))
            .unwrap_or_default();
        let host = quoted(profile.host.as_deref().unwrap_or_default());
        lines.push(format!("{} at {host}{port}", title(profile.kind)));
        if let Some(database) = &profile.database {
            lines.push(format!("database {}", value(database)));
        }
        if let Some(sid) = profile.options.get("sid") {
            lines.push(format!("SID {}", value(sid)));
        }
        if let Some(user) = &profile.user {
            lines.push(format!("user {}", value(user)));
        }
    }
    if profile.access == Access::ReadOnly {
        lines.push("your own sessions: read-only".to_owned());
    }
    for line in lines {
        say(&format!("  {line}"));
    }
    for note in &draft.notes {
        let (words, outside) = note.split_once('\n').unwrap_or((note, ""));
        say(&format!("  {words}"));
        if !outside.is_empty() {
            say(outside);
        }
    }
    if profile.kind == DatabaseKind::Sqlite {
        // The whole path, which decides what is opened.
        say("  SQLite, the file");
        let file = profile.database.as_deref().unwrap_or_default();
        say(&set_apart(&printable(file)));
    }
}

/// Where the password goes and how, directly above the question for it, whatever stands before.
fn describe_way(profile: &Profile) {
    let port = profile.port.or(profile.kind.default_port());
    let port = port
        .map(|port| format!(", port {port}"))
        .unwrap_or_default();
    let host = quoted(profile.host.as_deref().unwrap_or_default());
    say(&format!("  goes to {host}{port}"));
    say(&format!("  TLS {}", name_of(&TLS, profile.tls)));
    if let Some(ssh) = &profile.ssh {
        let user = ssh.user.as_ref();
        let user = user.map(|user| format!(", as {}", quoted(user)));
        say(&format!(
            "  through the SSH server {}, port {}{}",
            quoted(&ssh.host),
            ssh.port.unwrap_or(22),
            user.unwrap_or_default()
        ));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Name,
    User,
    Production,
    Tls,
    Password,
}

const STEPS: [Step; 5] = [
    Step::Name,
    Step::User,
    Step::Production,
    Step::Tls,
    Step::Password,
];

/// The numbers that the person wants, from answers such as `1 3 5-7`. `new` are those that
/// there is no connection for yet.
fn numbers(answer: &str, count: usize, new: &[usize]) -> Option<Vec<usize>> {
    match answer {
        "all" => return Some((0..count).collect()),
        "new" => return Some(new.to_vec()),
        "none" | "-" => return Some(Vec::new()),
        _ => {}
    }
    let mut chosen = Vec::new();
    let number = |text: &str| {
        let number = text.trim().parse::<usize>().ok()?;
        (1..=count).contains(&number).then_some(number)
    };
    for part in answer.split([' ', ',']).filter(|part| !part.is_empty()) {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (number(first)?, number(last)?);
        if first > last {
            return None;
        }
        chosen.extend(first - 1..last);
    }
    chosen.sort_unstable();
    chosen.dedup();
    (!chosen.is_empty()).then_some(chosen)
}

/// What a person who leaves in the middle wants.
enum Leave {
    Stay,
    AddDone,
    Nothing,
}

/// Asks before throwing away what has been typed.
fn leave(console: &mut Console, done: usize, has_typed: bool) -> Result<Leave, Failure> {
    if !has_typed {
        return Ok(Leave::Nothing);
    }
    let mut choices = vec![("stay", 0), ("leave", 2)];
    let mut label = "Leave, and lose what you have typed?".to_owned();
    if done > 0 {
        choices.insert(1, ("add", 1));
        let ending = if done == 1 { "" } else { "s" };
        label = format!("Leave? `add` adds the {done} connection{ending} that are done.");
    }
    match choose(console, &label, &choices, 0) {
        Ok(0) | Err(Stop::Back) => Ok(Leave::Stay),
        Ok(1) => Ok(Leave::AddDone),
        Ok(_) | Err(Stop::Leave) => Ok(Leave::Nothing),
        Err(Stop::Failed(error)) => Err(error),
    }
}

/// Whether anything has been typed that would be lost.
fn has_typed(drafts: &[Draft], chosen: &[usize], answers: &[Answers]) -> bool {
    chosen.iter().zip(answers).any(|(at, answers)| {
        let renamed = answers
            .name
            .as_ref()
            .is_some_and(|name| *name != drafts[*at].name);
        let typed = matches!(answers.password, Password::Typed(_) | Password::Copied(..));
        renamed || typed || answers.user.is_some()
    })
}

/// Which ones, and then the questions of each. Up goes back through all of them.
fn ask(vault: &Vault, drafts: &[Draft]) -> Result<Vec<(usize, Answers)>, Failure> {
    let mut console = Console::new()?;
    say("Up goes back a question, Esc or Ctrl-C leaves. Enter takes the value in [brackets].");
    let new: Vec<usize> = (0..drafts.len())
        .filter(|at| drafts[*at].existing.is_none())
        .collect();
    let is_all_new = new.len() == drafts.len();
    let mut selection = match () {
        () if is_all_new => String::from("all"),
        () if new.is_empty() => String::from("none"),
        () => String::from("new"),
    };
    'selection: loop {
        let chosen = loop {
            let also = if is_all_new { "" } else { ", new" };
            let label =
                format!("Which ones? Numbers such as 1 3 5-7, all{also} or none [{selection}]");
            let taken = questions::answer(&mut console, &label, |answer| {
                let answer = if answer.is_empty() {
                    &selection
                } else {
                    answer
                };
                let chosen = numbers(answer, drafts.len(), &new).ok_or_else(|| {
                    format!(
                        "please answer with numbers from 1 to {}, all or none",
                        drafts.len()
                    )
                })?;
                Ok((chosen, answer.to_owned()))
            });
            match taken {
                Ok((chosen, _)) if chosen.is_empty() => return Err("nothing was added".into()),
                Ok((chosen, answer)) => {
                    selection = answer;
                    break chosen;
                }
                Err(Stop::Back) => say("  this is the first question"),
                Err(Stop::Leave) => return Err("nothing was added".into()),
                Err(Stop::Failed(error)) => return Err(error),
            }
        };
        let steps: Vec<(usize, Step)> = (0..chosen.len())
            .flat_map(|index| STEPS.map(|step| (index, step)))
            .collect();
        let mut answers = vec![Answers::default(); chosen.len()];
        for (answers, at) in answers.iter_mut().zip(&chosen) {
            if drafts[*at].no_password {
                answers.password = Password::None;
            }
        }
        let mut at = 0;
        // The connection whose values are on the screen.
        let mut shown = None;
        let before = |answers: &[Answers], at: usize| {
            steps[..at]
                .iter()
                .rposition(|&(index, step)| applies(&drafts[chosen[index]], &answers[index], step))
        };
        loop {
            while let Some(&(index, step)) = steps.get(at) {
                let draft = &drafts[chosen[index]];
                if !applies(draft, &answers[index], step) {
                    at += 1;
                    continue;
                }
                if shown != Some(index) {
                    shown = Some(index);
                    let count = chosen.len();
                    say(&format!("\n{} of {count}: {}", index + 1, draft.name));
                    describe(draft);
                }
                let step = (index, step);
                match question(&mut console, vault, drafts, &chosen, &mut answers, step) {
                    Ok(()) => at += 1,
                    Err(Stop::Back) => match before(&answers, at) {
                        Some(before) => at = before,
                        None => continue 'selection,
                    },
                    Err(Stop::Leave) => {
                        let typed = has_typed(drafts, &chosen, &answers);
                        let done = answers[..index].iter().filter(|answers| !answers.skip);
                        match leave(&mut console, done.count(), typed)? {
                            Leave::Stay => shown = None,
                            Leave::Nothing => return Err("nothing was added".into()),
                            Leave::AddDone => {
                                for answers in &mut answers[index..] {
                                    answers.skip = true;
                                }
                                return Ok(taken(chosen, answers));
                            }
                        }
                    }
                    Err(Stop::Failed(error)) => return Err(error),
                }
            }
            let count = answers.iter().filter(|answers| !answers.skip).count();
            if count == 0 {
                return Err("nothing was added".into());
            }
            let ending = if count == 1 { "" } else { "s" };
            say("");
            match console.confirm(&format!("Add {count} connection{ending}?"), true)? {
                Some(Some(true)) => break,
                Some(Some(false)) => return Err("nothing was added".into()),
                Some(None) => {
                    let typed = has_typed(drafts, &chosen, &answers);
                    match leave(&mut console, count, typed)? {
                        Leave::Stay => {}
                        Leave::Nothing => return Err("nothing was added".into()),
                        Leave::AddDone => break,
                    }
                }
                None => at = before(&answers, at).unwrap_or(0),
            }
        }
        return Ok(taken(chosen, answers));
    }
}

fn taken(chosen: Vec<usize>, answers: Vec<Answers>) -> Vec<(usize, Answers)> {
    chosen
        .into_iter()
        .zip(answers)
        .filter(|(_, answers)| !answers.skip)
        .collect()
}

fn applies(draft: &Draft, answers: &Answers, step: Step) -> bool {
    let kind = draft.profile.kind;
    if step != Step::Name && answers.skip {
        return false;
    }
    match step {
        Step::Name => true,
        Step::User => {
            draft.profile.user.is_none() && has_server(kind) && !matches!(kind, DatabaseKind::Redis)
        }
        Step::Production => draft.production.is_some(),
        Step::Tls => draft.lax_tls.is_some(),
        Step::Password => has_server(kind) && !draft.no_password,
    }
}

fn question(
    console: &mut Console,
    vault: &Vault,
    drafts: &[Draft],
    chosen: &[usize],
    answers: &mut [Answers],
    (index, step): (usize, Step),
) -> Asked<()> {
    let draft = &drafts[chosen[index]];
    let chosen_name = |answers: &[Answers], other: usize| {
        let name = answers[other].name.clone();
        name.unwrap_or_else(|| drafts[chosen[other]].name.clone())
    };
    match step {
        Step::Name => {
            let old = chosen_name(answers, index);
            let label = "Name for it, or `-` to skip this one";
            let is_skipped = answers[index].skip;
            let shown = if is_skipped { "-" } else { &old };
            let label = format!("{label} [{shown}]");
            let name = questions::answer(console, &label, |answer| {
                let name = match answer {
                    "" if is_skipped => "-",
                    "" => &old,
                    answer => answer,
                };
                if name == "-" {
                    return Ok(None);
                }
                let is_taken = (0..answers.len()).any(|other| {
                    other != index
                        && !answers[other].skip
                        && chosen_name(answers, other).eq_ignore_ascii_case(name)
                });
                if is_taken {
                    return Err("another one of these gets this name".to_owned());
                }
                let checked = vault.check_new_name(name, None);
                checked.map_err(|error| error.to_string())?;
                Ok(Some(name.to_owned()))
            })?;
            answers[index].skip = name.is_none();
            if name.is_some() {
                answers[index].name = name;
            }
            Ok(())
        }
        Step::User => {
            let old = answers[index].user.clone();
            let check = |user: &str| match user.contains(char::is_whitespace) {
                true => Err("a user name has no blanks".to_owned()),
                false => Ok(()),
            };
            answers[index].user =
                questions::text(console, "User", old.as_deref(), Needed::Yes, check)?;
            Ok(())
        }
        Step::Production => {
            let why = draft.production.unwrap_or_default();
            let label = format!("It looks like production: {why}. Ask before each change there?");
            let old = answers[index].production.unwrap_or(true);
            answers[index].production = Some(choose(console, &label, &YES_NO, old)?);
            Ok(())
        }
        Step::Tls => {
            let mode = name_of(&TLS, draft.lax_tls.unwrap_or_default());
            let host = quoted(draft.profile.host.as_deref().unwrap_or_default());
            let label =
                format!("The file says TLS `{mode}` for {host}, which is another computer. TLS");
            let old = answers[index].tls.unwrap_or(TlsMode::Require);
            answers[index].tls = Some(choose(console, &label, &TLS, old)?);
            Ok(())
        }
        Step::Password => {
            let mut profile = draft.profile.clone();
            profile.tls = answers[index].tls.unwrap_or(profile.tls);
            let user = profile.user.clone().or(answers[index].user.clone());
            // The nearest one before that has a password for the same server.
            let source = (0..index).rev().find_map(|other| {
                let same = server_of(&drafts[chosen[other]].profile) == server_of(&profile);
                match &answers[other].password {
                    Password::Typed(password) | Password::Copied(password, _)
                        if same && !answers[other].skip =>
                    {
                        Some((other, password.clone()))
                    }
                    _ => None,
                }
            });
            let enter = match &answers[index].password {
                Password::Later => "Enter: later".to_owned(),
                Password::None => "Enter: none".to_owned(),
                Password::Typed(_) => "Enter keeps it".to_owned(),
                Password::Copied(_, from) => {
                    let from = chosen_name(answers, *from);
                    format!("Enter keeps the copy from `{from}`")
                }
            };
            let offered = source.as_ref().filter(|(_, password)| {
                !matches!(&answers[index].password, Password::Copied(old, _) if old == password)
            });
            let same = offered.map_or_else(String::new, |(from, _)| {
                format!("`=`: the one of `{}`, ", chosen_name(answers, *from))
            });
            let at = quoted(profile.host.as_deref().unwrap_or("this server"));
            let ssh = profile.ssh.as_ref();
            let behind =
                ssh.map_or_else(String::new, |ssh| format!(" behind {}", quoted(&ssh.host)));
            let user = user.map_or_else(String::new, |user| format!("for {} ", value(&user)));
            let label = format!("Password {user}at {at}{behind} ({enter}, {same}`-`: none)");
            describe_way(&profile);
            loop {
                let password = secret(console, &label)?;
                answers[index].password = match password.expose() {
                    "" => return Ok(()),
                    "-" => Password::None,
                    "=" => match &source {
                        Some((from, password)) => Password::Copied(password.clone(), *from),
                        None => {
                            say(
                                "  `=` repeats the password of a connection to the same server, \
                                 and there is none before this one. Please type it",
                            );
                            continue;
                        }
                    },
                    _ => Password::Typed(password),
                };
                return Ok(());
            }
        }
    }
}

/// A name from a file, short and safe to show.
fn label(name: &str) -> String {
    let short: String = name.chars().take(60).collect();
    match short.is_empty() {
        true => "one without a name".to_owned(),
        false => terminal::quoted(&short),
    }
}

/// A name that Querent takes, close to the one in DataGrip.
fn base_name(original: &str) -> String {
    let mut name = String::new();
    for c in original.chars() {
        let c = match c {
            c if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') => c,
            'ç' => 'c',
            'Ç' => 'C',
            'ğ' => 'g',
            'Ğ' => 'G',
            'ı' | 'í' | 'ì' | 'î' | 'ï' => 'i',
            'İ' | 'Í' => 'I',
            'ö' | 'ó' | 'ô' | 'ø' => 'o',
            'Ö' | 'Ó' => 'O',
            'ş' => 's',
            'Ş' => 'S',
            'ü' | 'ú' | 'û' => 'u',
            'Ü' | 'Ú' => 'U',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'á' | 'à' | 'â' | 'ä' | 'å' => 'a',
            'ñ' => 'n',
            _ => '-',
        };
        if !(c == '-' && name.ends_with('-')) {
            name.push(c);
        }
    }
    let name: String = name
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .chars()
        .take(60)
        .collect();
    let name = name.trim_end_matches(['-', '.', '_']);
    match name.is_empty() {
        true => "datagrip".to_owned(),
        false => name.to_owned(),
    }
}

/// `base`, else the first of `base-2`, `base-3` that no connection and none of these has.
fn free_name(vault: &Vault, base: &str, used: &HashSet<String>) -> String {
    let mut name = base.to_owned();
    let mut number = 2;
    while used.contains(&name.to_ascii_lowercase()) || vault.check_new_name(&name, None).is_err() {
        name = format!("{base}-{number}");
        number += 1;
        // Something else is wrong then, and the question for the name says what.
        if number > 1000 {
            break;
        }
    }
    name
}

impl Draft {
    /// Whether all that would become of them is the same.
    fn is_same_as(&self, other: &Self) -> bool {
        self.original == other.original
            && self.profile == other.profile
            && self.production == other.production
    }
}

/// Whether the name, the color or the folder says that it is a production database.
fn looks_like_production(source: &Source, host: Option<&str>) -> Option<&'static str> {
    let is_production = |text: &str| {
        // `shop-prod`, `shopProd` and `prod2`, but not `products`.
        let mut spaced = String::new();
        let mut was_lower = false;
        for c in text.chars() {
            if was_lower && c.is_uppercase() {
                spaced.push(' ');
            }
            was_lower = c.is_lowercase();
            spaced.push(c);
        }
        spaced
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .map(|word| word.trim_end_matches(|c: char| c.is_ascii_digit()))
            .any(|word| matches!(word, "prod" | "production" | "prd" | "live"))
    };
    let color = source.color.as_deref().unwrap_or_default();
    if matches!(color.to_ascii_lowercase().as_str(), "red" | "rose") {
        Some("its color in DataGrip is red")
    } else if is_production(&source.name) {
        Some("its name says so")
    } else if source.group.as_deref().is_some_and(is_production) {
        Some("its folder in DataGrip says so")
    } else if host.is_some_and(is_production) {
        Some("the name of its host says so")
    } else {
        None
    }
}

/// What one data source becomes, or why it can't be taken over.
fn draft(source: &Source, found: &Found) -> Result<Draft, String> {
    let url = source.url.as_deref().ok_or("it has no address")?;
    if let Some(setting) = &source.forwarded_by {
        return Err(format!(
            "DataGrip makes the way to its server itself, with {}, which Querent can't",
            value(setting)
        ));
    }
    let mut notes = Vec::new();
    let mut no_password = false;
    match source.sign_in.as_deref() {
        None | Some("user-pass") => {}
        Some("no-auth") => {
            no_password = true;
            notes.push("DataGrip signs in without a password.".to_owned());
        }
        Some("pgpass") => notes.push(
            "DataGrip takes the password from a pgpass file, which Querent doesn't read."
                .to_owned(),
        ),
        // Such as with a key of a cloud, where there is no password to type.
        Some(other) => {
            return Err(format!(
                "DataGrip signs in there with {}, which Querent can't",
                value(other)
            ));
        }
    }
    // `$PROJECT_DIR$` in the path of a file has no place in an address.
    let lower = url.to_ascii_lowercase();
    let address = if let Some(path) = lower
        .starts_with("jdbc:sqlite:")
        .then(|| &url["jdbc:sqlite:".len()..])
    {
        let mut address = address::parse(&format!("jdbc:sqlite:{}", path.replace('$', "%24")))?;
        address.database = address.database.map(|path| path.replace("%24", "$"));
        address
    } else {
        // What it says about typing is for the questions of `connection add`.
        address::parse(url).map_err(|problem| {
            problem.replace(
                address::BY_QUESTIONS,
                "`querent connection add` asks for the host, the port and the service one by one",
            )
        })?
    };
    let kind = address
        .kind
        .ok_or("its address doesn't say which database it is")?;
    let mut lax_tls = None;
    let mut profile = Profile::new(kind);
    profile.access = match source.read_only {
        true => Access::ReadOnly,
        false => Access::ReadWrite,
    };
    let mut ignored = address.ignored;
    let mut has_password = address.password.is_some();
    let mut tls = address.tls;
    let mut property_user = None;
    for (name, setting) in &source.properties {
        match name.to_ascii_lowercase().as_str() {
            "user" => property_user = Some(setting.clone()),
            "password" => has_password |= !setting.is_empty(),
            lower => match address::tls_of(Some(kind), lower, setting, true) {
                Some(mode) => tls = tls.max(Some(mode)),
                // Those of DataGrip itself say nothing about the database.
                None if lower.starts_with("com.intellij.") => {}
                None => ignored.push(address::plain_name(name).to_owned()),
            },
        }
    }
    if has_password {
        notes.push("It has a password written into the file, which is not taken over.".to_owned());
    }
    if kind == DatabaseKind::Sqlite {
        if source.ssh.as_ref().is_some_and(|ssh| ssh.is_on) {
            return Err("it is a file behind SSH, which Querent can't open".to_owned());
        }
        let path = address.database.as_deref().ok_or("it names no file")?;
        let (path, note) = sqlite_path(path, &source.project)?;
        if !Path::new(&path).starts_with(&source.project) {
            notes.push("This file is outside of the folder that you have named.".to_owned());
        }
        profile.database = Some(path);
        notes.extend(note);
    } else {
        let host = address.host.ok_or("its address names no host")?;
        check_host(&host)?;
        if host.starts_with('/') {
            return Err("its host is a path of a socket".to_owned());
        }
        // Letters of other alphabets can look like these.
        if !host.is_ascii() {
            return Err("its host has characters that can pass for others".to_owned());
        }
        profile.host = Some(host);
        profile.port = address
            .port
            .filter(|port| Some(*port) != kind.default_port());
        profile.database = address.database;
        profile.user = source
            .user
            .clone()
            .or(address.user)
            .or(property_user)
            .filter(|user| !user.is_empty());
        // Blanks would let it look like the words around it.
        let has_blanks = |user: &String| user.contains(char::is_whitespace);
        if profile.user.as_ref().is_some_and(has_blanks) {
            return Err("its user name has blanks in it".to_owned());
        }
        if let Some(sid) = address.sid {
            profile.options.insert("sid".to_owned(), sid);
        }
        profile.tls = tls_mode(source, tls, &mut notes);
        profile.ssh = ssh_of(source, found, &mut notes)?;
        check_oracle(&profile)?;
        let is_alias = |ssh: &SshTunnel| is_short_name(&ssh.host);
        if profile.ssh.as_ref().is_some_and(is_alias) {
            notes.push(
                "The SSH server has no dot, so it may be a name from your ~/.ssh/config."
                    .to_owned(),
            );
        }
        // Only what a file says is asked about, not what is the default without it.
        let host = profile.host.as_deref().unwrap_or_default();
        if tls.is_some() && profile.tls <= TlsMode::Prefer && !is_this_computer(host) {
            lax_tls = Some(profile.tls);
        }
    }
    let values = [
        &profile.host,
        &profile.database,
        &profile.user,
        &profile.options.get("sid").cloned(),
    ];
    for value in values.into_iter().flatten() {
        if value.len() > LONGEST || value.chars().any(char::is_control) {
            return Err("one of its values is too long or has a control character".to_owned());
        }
    }
    if !ignored.is_empty() {
        let mut names: Vec<&str> = Vec::new();
        for name in &ignored {
            if names.join(", ").len() + name.len() > SHOWN {
                break;
            }
            names.push(name);
        }
        let more = match ignored.len() - names.len() {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        notes.push(format!("Left out: {}{more}.", names.join(", ")));
    }
    let production = looks_like_production(source, profile.host.as_deref());
    Ok(Draft {
        original: source.name.clone(),
        name: base_name(&source.name),
        profile,
        notes,
        production,
        lax_tls,
        no_password,
        existing: None,
    })
}

fn is_this_computer(host: &str) -> bool {
    // A name can begin with `127.` and lead anywhere.
    let is_loopback = |address: IpAddr| address.to_canonical().is_loopback();
    host.eq_ignore_ascii_case("localhost") || host.parse().is_ok_and(is_loopback)
}

/// A host that `~/.ssh/config` could name.
fn is_short_name(host: &str) -> bool {
    !host.contains(['.', ':']) && !is_this_computer(host)
}

/// The stricter of what the address and the settings of DataGrip say.
fn tls_mode(source: &Source, from_address: Option<TlsMode>, notes: &mut Vec<String>) -> TlsMode {
    let Some(ssl) = source.ssl.as_ref().filter(|ssl| ssl.is_on) else {
        return from_address.unwrap_or_default();
    };
    let mode = match ssl.mode.as_deref() {
        Some("VERIFY_CA") => TlsMode::VerifyCa,
        Some("VERIFY_FULL" | "VERIFY_IDENTITY") => TlsMode::VerifyFull,
        _ => TlsMode::Require,
    };
    let mode = from_address.map_or(mode, |other| other.max(mode));
    if let Some(file) = &ssl.ca_file {
        notes.push(format!(
            "Not taken over: the certificates in {}.",
            value(file)
        ));
    }
    if ssl.has_client_certificate {
        notes.push("Its certificate for signing in is left out: Querent can't use one.".to_owned());
    }
    mode
}

fn ssh_of(
    source: &Source,
    found: &Found,
    notes: &mut Vec<String>,
) -> Result<Option<SshTunnel>, String> {
    let Some(used) = source.ssh.as_ref().filter(|ssh| ssh.is_on) else {
        return Ok(None);
    };
    // Never without its tunnel: the password would go another way.
    let config = ssh_config_of(source, used, found, notes)?;
    if config.has_proxy {
        return Err("its SSH connection goes through a proxy, which Querent can't".to_owned());
    }
    let port = match config.port.as_deref() {
        // DataGrip writes 0 for none. A 22 is kept: without it, `~/.ssh/config` would decide.
        None | Some("0") => None,
        Some(port) => Some(
            port.parse::<u16>()
                .map_err(|_| "the port of its SSH server is no number".to_owned())?,
        ),
    };
    let tunnel = SshTunnel {
        host: config.host.clone(),
        port,
        user: config.user.clone().filter(|user| !user.is_empty()),
    };
    // So that nothing in a file becomes an option of `ssh` or a part of a command.
    tunnel
        .check()
        .map_err(|error| format!("Querent can't use its SSH server: {error}"))?;
    match (config.auth.as_deref(), &config.key_file) {
        (Some("PASSWORD"), _) => {
            notes.push("The SSH server asks for a password, so sign in with `login`.".to_owned());
        }
        (_, Some(_)) => notes.push(
            "DataGrip signs in at the SSH server with a key file. `ssh` uses your own settings, \
             so put it into ~/.ssh/config if it is not your usual key."
                .to_owned(),
        ),
        _ => {}
    }
    Ok(Some(tunnel))
}

/// The SSH server of a source: from its own folder, else from another one, which is then named.
fn ssh_config_of<'a>(
    source: &Source,
    used: &'a SshUse,
    found: &'a Found,
    notes: &mut Vec<String>,
) -> Result<&'a SshConfig, String> {
    let missing = "it goes through SSH, and the SSH server is in the settings of DataGrip. Name \
                   that folder as well";
    let Some(id) = &used.config else {
        return Ok(used.server.as_ref().ok_or(missing)?);
    };
    if let Some(config) = found.folders[source.folder].ssh.get(id) {
        return Ok(config);
    }
    let others: Vec<_> = found
        .folders
        .iter()
        .filter_map(|folder| Some((&folder.path, folder.ssh.get(id)?)))
        .collect();
    let Some((path, config)) = others.first() else {
        return Ok(used.server.as_ref().ok_or(missing)?);
    };
    if others.iter().any(|(_, other)| other != config) {
        return Err(
            "it goes through SSH, and the folders that you have named disagree about \
                    its SSH server. Name only the one that is right"
                .to_owned(),
        );
    }
    notes.push(format!(
        "Its SSH server is the one of this folder:\n{}",
        set_apart(&printable(&path.display().to_string()))
    ));
    Ok(config)
}

/// The name of a service or SID goes into a text with parentheses.
fn check_oracle(profile: &Profile) -> Result<(), String> {
    if profile.kind != DatabaseKind::Oracle {
        return Ok(());
    }
    let sid = profile.options.get("sid");
    let name = profile.database.as_ref().or(sid);
    let name = name.ok_or("its address names no service or SID")?;
    let wrong = |c: char| c.is_whitespace() || "()='\"\\#".contains(c);
    match name.contains(wrong) {
        true => Err("the name of its service or SID has characters that can't be one".to_owned()),
        false => Ok(()),
    }
}

/// The file as an absolute path without links, so that what is shown is what is opened.
fn sqlite_path(path: &str, project: &Path) -> Result<(String, Option<String>), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let project_text = project.to_str().unwrap_or_default();
    let mut path = path.to_owned();
    for (name, value) in [
        ("$PROJECT_DIR$", project_text),
        ("$ProjectFileDir$", project_text),
        ("$USER_HOME$", &home),
    ] {
        path = path.replace(name, value);
    }
    if let Some(rest) = path.strip_prefix("~/") {
        path = format!("{home}/{rest}");
    }
    if path.matches('$').count() > 1 && !Path::new(&path).exists() {
        return Err("its path names a variable of DataGrip that Querent doesn't know".to_owned());
    }
    let path = project.join(path);
    let (path, note) = match fs::canonicalize(&path) {
        Ok(real) if real.is_file() => (real, None),
        Ok(_) => return Err("its path is not a file".to_owned()),
        Err(_) => (path, Some("There is no such file now.".to_owned())),
    };
    let path = path.into_os_string().into_string();
    let path = path.map_err(|_| "its path is not UTF-8 text".to_owned())?;
    if path.chars().any(char::is_control) || path.len() > 1000 {
        return Err("its path is too long or has a control character".to_owned());
    }
    Ok((path, note))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_addresses_and_localhost_are_this_computer() {
        for near in [
            "localhost",
            "LocalHost",
            "127.0.0.1",
            "127.8.9.1",
            "::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_this_computer(near), "{near}");
        }
        for far in [
            "127.evil.net",
            "127.0.0.1.example.com",
            "localhost.example.com",
            "10.0.0.1",
            "::2",
            "127",
        ] {
            assert!(!is_this_computer(far), "{far}");
        }
    }

    #[test]
    fn another_way_or_another_sid_is_another_database() {
        let mut one = Profile::new(DatabaseKind::Oracle);
        one.host = Some("db".to_owned());
        one.options.insert("sid".to_owned(), "ONE".to_owned());
        let mut other = one.clone();
        other.options.insert("sid".to_owned(), "TWO".to_owned());
        assert!(place_of(&one) != place_of(&other));
        let mut other = one.clone();
        other.ssh = Some(SshTunnel {
            host: "jump".to_owned(),
            port: None,
            user: None,
        });
        assert!(place_of(&one) != place_of(&other));
        let mut same = other.clone();
        same.port = Some(1521);
        assert!(place_of(&same) == place_of(&other));
    }
}
