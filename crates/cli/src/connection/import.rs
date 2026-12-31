//! `querent connection import datagrip`: takes over the data sources of DataGrip.
//!
//! The files can come from a repository that somebody else has written. So only the values that
//! have a place in a connection are taken, everything that decides where a password goes is on
//! the screen before the question for it, and whatever else a file says, such as parameters that
//! name files or classes, is left out and named.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use querent_core::{Access, DatabaseKind, Profile, Secret, SshTunnel, TlsMode};
use querent_vault::{Vault, check_host};
use unicode_width::UnicodeWidthStr;

use super::{
    address,
    console::{Console, say},
    datagrip::{self, Found, Source, SshConfig},
    note_missing_passphrase,
    questions::{
        self, Asked, Needed, Stop, TLS, YES_NO, choose, name_of, password_label, secret, title,
    },
    shown::has_server,
    tell,
};
use crate::{
    Failure, terminal,
    terminal::{printable, width},
};

/// Names, hosts and users beyond this are not real.
const LONGEST: usize = 253;

/// What a data source becomes, before the passwords are asked.
struct Draft {
    /// Its name in DataGrip, and the one that it gets here.
    original: String,
    name: String,
    profile: Profile,
    /// What is left out, and what the person has to do.
    notes: Vec<String>,
    /// Why it looks like a production database.
    production: Option<&'static str>,
}

#[derive(Default, Clone)]
enum Password {
    /// Nothing is saved, and `edit` can ask for it.
    #[default]
    Later,
    /// The database wants none.
    None,
    Typed(Secret),
    /// The same as the one before.
    Same,
}

#[derive(Default, Clone)]
struct Answers {
    skip: bool,
    name: Option<String>,
    user: Option<String>,
    production: Option<bool>,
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
        return Err("there are no data sources in these files".into());
    }
    let mut drafts = Vec::new();
    let mut refused = Vec::new();
    let mut names = HashSet::new();
    for source in &found.sources {
        match draft(source, &found) {
            Ok(mut draft) => {
                draft.name = free_name(vault, &draft.name, &names);
                names.insert(draft.name.to_ascii_lowercase());
                drafts.push(draft);
            }
            Err(reason) => refused.push((label(&source.name), reason)),
        }
    }
    list(&drafts, &refused);
    if drafts.is_empty() {
        return Err("Querent can't take over any of them".into());
    }
    let chosen = ask(vault, &drafts)?;
    let mut added = Vec::new();
    let mut without_password = Vec::new();
    let mut problems = Vec::new();
    let mut last = None;
    for (at, answers) in chosen {
        let draft = &drafts[at];
        let mut profile = draft.profile.clone();
        let name = answers.name.unwrap_or_else(|| draft.name.clone());
        profile.user = answers.user.or(profile.user);
        profile.production = answers.production.unwrap_or(false);
        profile.password = match answers.password {
            Password::Typed(password) => {
                last = Some(password.clone());
                Some(password)
            }
            Password::Same => last.clone(),
            Password::None => None,
            Password::Later => {
                if has_server(profile.kind) {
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

/// Shows what was found, as a table where it fits.
fn list(drafts: &[Draft], refused: &[(String, String)]) {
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
                place(profile),
                printable(profile.user.as_deref().unwrap_or("-")),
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
    if !refused.is_empty() {
        say("\nQuerent can't take these over:");
        for (name, reason) in refused {
            say(&format!("  {name}: {reason}"));
        }
    }
    say("");
}

/// The host and port, or the file.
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
            printable(&format!("{host}{port}{database}"))
        }
        (None, database) => printable(database.as_deref().unwrap_or_default()),
    }
}

/// All that decides where a password goes, and what else is taken over.
fn describe(draft: &Draft) {
    let profile = &draft.profile;
    let mut lines = Vec::new();
    if draft.original != draft.name {
        lines.push(format!("In DataGrip: {}", label(&draft.original)));
    }
    if profile.kind == DatabaseKind::Sqlite {
        let file = printable(profile.database.as_deref().unwrap_or_default());
        lines.push(format!("SQLite, the file {file}"));
    } else {
        let port = profile.port.or(profile.kind.default_port());
        let port = port
            .map(|port| format!(", port {port}"))
            .unwrap_or_default();
        let host = printable(profile.host.as_deref().unwrap_or_default());
        lines.push(format!("{} at {host}{port}", title(profile.kind)));
        if let Some(database) = &profile.database {
            lines.push(format!("database {}", printable(database)));
        }
        if let Some(sid) = profile.options.get("sid") {
            lines.push(format!("SID {}", printable(sid)));
        }
        if let Some(user) = &profile.user {
            lines.push(format!("user {}", printable(user)));
        }
        lines.push(format!("TLS {}", name_of(&TLS, profile.tls)));
        if let Some(ssh) = &profile.ssh {
            let user = ssh.user.as_ref();
            let user = user.map(|user| format!(" as {}", printable(user)));
            let port = ssh.port.map(|port| format!(", port {port}"));
            lines.push(format!(
                "through the SSH server {}{}{}",
                printable(&ssh.host),
                port.unwrap_or_default(),
                user.unwrap_or_default()
            ));
        }
    }
    if profile.access == Access::ReadOnly {
        lines.push("your own sessions: read-only".to_owned());
    }
    lines.extend(draft.notes.iter().cloned());
    for line in lines {
        say(&format!("  {line}"));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Name,
    User,
    Production,
    Password,
}

/// The numbers that the person wants, from answers such as `1 3 5-7`.
fn numbers(answer: &str, count: usize) -> Option<Vec<usize>> {
    match answer {
        "" | "all" => return Some((0..count).collect()),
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

/// Which ones, and then the questions of each. Up goes back through all of them.
fn ask(vault: &Vault, drafts: &[Draft]) -> Result<Vec<(usize, Answers)>, Failure> {
    let mut console = Console::new()?;
    say(
        "Up goes back a question, Esc or Ctrl-C leaves without adding anything. Enter takes the \
         value in [brackets].",
    );
    let mut selection = String::from("all");
    'selection: loop {
        let chosen = loop {
            let label = format!("Which ones? Numbers such as 1 3 5-7, all or none [{selection}]");
            let answer = match questions::answer(&mut console, &label) {
                Ok(answer) if answer.is_empty() => selection.clone(),
                Ok(answer) => answer,
                Err(Stop::Back) => {
                    say("  this is the first question");
                    continue;
                }
                Err(Stop::Leave) => return Err("nothing was added".into()),
                Err(Stop::Failed(error)) => return Err(error),
            };
            match numbers(&answer, drafts.len()) {
                Some(chosen) if chosen.is_empty() => return Err("nothing was added".into()),
                Some(chosen) => {
                    selection = answer;
                    break chosen;
                }
                None => say(&format!(
                    "  please answer with numbers from 1 to {}, all or none",
                    drafts.len()
                )),
            }
        };
        let steps: Vec<(usize, Step)> = (0..chosen.len())
            .flat_map(|index| {
                [Step::Name, Step::User, Step::Production, Step::Password].map(|step| (index, step))
            })
            .collect();
        let mut answers = vec![Answers::default(); chosen.len()];
        let mut at = 0;
        // The connection whose values are on the screen.
        let mut shown = None;
        loop {
            while let Some(&(index, step)) = steps.get(at) {
                let draft = &drafts[chosen[index]];
                if !applies(draft, &answers[index], step) {
                    at += 1;
                    continue;
                }
                if shown != Some(index) {
                    shown = Some(index);
                    say(&format!(
                        "\n{} of {}: {}",
                        index + 1,
                        chosen.len(),
                        draft.name
                    ));
                    describe(draft);
                }
                let asked = question(
                    &mut console,
                    vault,
                    drafts,
                    &chosen,
                    &mut answers,
                    (index, step),
                );
                match asked {
                    Ok(()) => at += 1,
                    Err(Stop::Back) => {
                        let before = steps[..at].iter().rposition(|&(index, step)| {
                            applies(&drafts[chosen[index]], &answers[index], step)
                        });
                        match before {
                            Some(before) => at = before,
                            None => continue 'selection,
                        }
                    }
                    Err(Stop::Leave) => return Err("nothing was added".into()),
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
                Some(_) => return Err("nothing was added".into()),
                None => {
                    at = steps[..at]
                        .iter()
                        .rposition(|&(index, step)| {
                            applies(&drafts[chosen[index]], &answers[index], step)
                        })
                        .unwrap_or(0);
                }
            }
        }
        return Ok(chosen
            .into_iter()
            .zip(answers)
            .filter(|(_, answers)| !answers.skip)
            .collect());
    }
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
        Step::Password => has_server(kind),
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
    match step {
        Step::Name => loop {
            let old = answers[index]
                .name
                .clone()
                .unwrap_or_else(|| draft.name.clone());
            let label = "Name for it, or `-` to skip this one";
            let shown = if answers[index].skip { "-" } else { &old };
            let answer = questions::answer(console, &format!("{label} [{shown}]"))?;
            let name = match &*answer {
                "" if answers[index].skip => "-",
                "" => &old,
                answer => answer,
            };
            answers[index].skip = name == "-";
            if answers[index].skip {
                return Ok(());
            }
            let is_taken = answers.iter().enumerate().any(|(other, answers)| {
                let other_name = answers.name.as_deref();
                let other_name = other_name.unwrap_or(&drafts[chosen[other]].name);
                other != index && !answers.skip && other_name.eq_ignore_ascii_case(name)
            });
            if is_taken {
                say("  another one of these gets this name");
            } else if let Err(error) = vault.check_new_name(name, None) {
                say(&format!("  {error}"));
            } else {
                answers[index].name = Some(name.to_owned());
                return Ok(());
            }
        },
        Step::User => {
            let old = answers[index].user.clone();
            let check = |_: &str| Ok(());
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
        Step::Password => {
            let user = draft.profile.user.clone().or(answers[index].user.clone());
            let place = questions::place(&draft.profile);
            let has_before = answers[..index]
                .iter()
                .any(|other| !other.skip && matches!(other.password, Password::Typed(_)));
            let enter = match answers[index].password {
                Password::Later => "Enter: later",
                Password::None => "Enter: none",
                Password::Typed(_) => "Enter keeps it",
                Password::Same => "Enter: the same as before",
            };
            let is_same = matches!(answers[index].password, Password::Same);
            let same = if has_before && !is_same {
                "`=`: the same as before, "
            } else {
                ""
            };
            let hint = format!("{enter}, {same}`-`: none");
            let label = password_label(user.as_deref(), &place, &hint);
            loop {
                let password = secret(console, &label)?;
                answers[index].password = match password.expose() {
                    "" => return Ok(()),
                    "-" => Password::None,
                    "=" if has_before => Password::Same,
                    "=" => {
                        say("  there is no password before this one");
                        continue;
                    }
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

/// Whether the name or the color says that it is a production database.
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
    } else if host.is_some_and(is_production) {
        Some("the name of its host says so")
    } else {
        None
    }
}

/// What one data source becomes, or why it can't be taken over.
fn draft(source: &Source, found: &Found) -> Result<Draft, String> {
    let url = source.url.as_deref().ok_or("it has no address")?;
    let mut notes = Vec::new();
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
        address::parse(url)?
    };
    let kind = address
        .kind
        .ok_or("its address doesn't say which database it is")?;
    let mut profile = Profile::new(kind);
    profile.access = match source.read_only {
        true => Access::ReadOnly,
        false => Access::ReadWrite,
    };
    let mut ignored = address.ignored;
    let mut has_password = address.password.is_some();
    let mut tls = address.tls;
    let mut property_user = None;
    for (name, value) in &source.properties {
        match name.to_ascii_lowercase().as_str() {
            "user" => property_user = Some(value.clone()),
            "password" => has_password |= !value.is_empty(),
            lower => match address::tls_of(Some(kind), lower, value, true) {
                Some(mode) => tls = tls.max(Some(mode)),
                // Those of DataGrip itself say nothing about the database.
                None if lower.starts_with("com.intellij.") => {}
                None => ignored.push(printable(&name.chars().take(40).collect::<String>())),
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
        if let Some(sid) = address.sid {
            profile.options.insert("sid".to_owned(), sid);
        }
        profile.tls = tls_mode(source, tls, &mut notes);
        profile.ssh = ssh_of(source, found, &mut notes)?;
        check_oracle(&profile)?;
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
        ignored.truncate(12);
        notes.push(format!(
            "Left out, because Querent has no place for it: {}.",
            ignored.join(", ")
        ));
    }
    let production = looks_like_production(source, profile.host.as_deref());
    Ok(Draft {
        original: source.name.clone(),
        name: base_name(&source.name),
        profile,
        notes,
        production,
    })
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
            "DataGrip trusted the certificates in {}. That is not taken over: `querent \
             connection edit` asks for such a file.",
            printable(&file.chars().take(LONGEST).collect::<String>())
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
    let config: &SshConfig = used
        .config
        .as_ref()
        .and_then(|id| found.ssh.get(id))
        .or(used.server.as_ref())
        .ok_or(
            "it goes through SSH, and the SSH server is in the settings of DataGrip. Name that \
             folder as well",
        )?;
    if config.has_proxy {
        return Err("its SSH connection goes through a proxy, which Querent can't".to_owned());
    }
    let port = match config.port.as_deref() {
        // DataGrip writes 0 for none.
        None | Some("0" | "22") => None,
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
