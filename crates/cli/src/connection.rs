//! `querent connection`: adds, shows and shares connection files.
//!
//! These commands read and write the files themselves. The engine hands out no passwords, so it
//! can't do it for them, and they ask for the passphrase of the SSH key again each time. Only
//! `list` and `test` ask the engine, because they are about what it can use.

mod address;
mod changes;
pub mod console;
mod datagrip;
mod import;
mod login;
mod questions;
mod shown;

use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use querent_core::{
    Access, AgentAccess, AgentChanges, DatabaseKind, Profile, ProfileStore, SshTunnel, StoreError,
    paths,
};
use querent_protocol::{
    Client, ClientError, code,
    methods::{
        CheckChanges, Close, CloseParams, ConnectionInfo, Connections, Empty, Open, OpenParams,
        SshLogin, SshLoginDone, SshLoginDoneParams, SshLoginResult, Status, TestAgentLogin,
    },
};
use querent_vault::{ConnectionFile, Content, PublicKey, Vault};

use self::console::{Console, say};
use self::questions::Stop;
use crate::{
    Failure, caller,
    client::{self, block_on},
    hidden::Hidden,
    memory,
    run::describe,
    terminal::{
        self, note, note_wrapped, out, out_wrapped, printable, printable_lines, quoted, set_apart,
    },
};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Show all connections
    List,
    /// Add a connection, asking for its values
    Add {
        name: String,
        /// Read the connection as TOML from stdin instead, for scripts
        #[arg(long)]
        stdin: bool,
    },
    /// Take over the connections of another program
    Import {
        #[command(subcommand)]
        from: From,
    },
    /// Change a connection, starting from its present values
    Edit {
        name: String,
        /// Replace the connection with the TOML from stdin. It can be the output of `show`, with
        /// changes. Passwords and options that it doesn't mention stay as they are, and so do
        /// the SSH keys that open it
        #[arg(long)]
        stdin: bool,
        /// Don't ask whether the old values are right
        #[arg(long, requires = "stdin")]
        yes: bool,
    },
    /// Print a connection as TOML, without its passwords
    Show { name: String },
    /// Give a connection another name
    Rename { old: String, new: String },
    /// Delete a connection
    Remove {
        name: String,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
    /// Let another SSH key open a connection, for example the one of a server
    Share {
        name: String,
        /// A public key, or the file that holds it
        // With hyphens, because a private key begins with some. Without this, the error of the
        // argument parser would print it.
        #[arg(long, value_name = "KEY OR FILE", allow_hyphen_values = true)]
        key: String,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
    /// Take a connection away from another SSH key
    Unshare {
        name: String,
        /// A public key, the file that holds it, or its fingerprint as `show` prints it
        #[arg(long, value_name = "KEY OR FILE", allow_hyphen_values = true)]
        key: String,
    },
    /// Connect to the database and disconnect again, also with the login for AI agents
    Test { name: String },
    /// Sign in at the SSH server of a connection, if it is new or wants a password, a passphrase or
    /// a code. The connection to it then stays open for as long as it is used
    Login { name: String },
}

#[derive(clap::Subcommand)]
enum From {
    /// Take over the data sources of DataGrip or IntelliJ, asking for their passwords. Without a
    /// path it says where to find them
    Datagrip {
        /// The folder of a project, or of the settings of DataGrip itself, or both
        paths: Vec<PathBuf>,
    },
}

/// An error as text, with everything that a database has said about it.
fn message(error: Failure) -> String {
    match client::cause(error).downcast::<ClientError>() {
        Ok(error) => describe(*error, "").to_string(),
        Err(error) => error.to_string(),
    }
}

pub fn run(args: Args) -> Result<(), Failure> {
    // These work on the files, where no rule holds back an agent. The others ask the engine.
    let own_work = match args.command {
        Command::List | Command::Test { .. } | Command::Login { .. } => None,
        Command::Add { .. } => Some("add"),
        Command::Import { .. } => Some("import"),
        Command::Edit { .. } => Some("edit"),
        Command::Show { .. } => Some("show"),
        Command::Rename { .. } => Some("rename"),
        Command::Remove { .. } => Some("remove"),
        Command::Share { .. } => Some("share"),
        Command::Unshare { .. } => Some("unshare"),
    };
    if let Some(name) = own_work {
        caller::refuse_agents(&format!("connection {name}"))?;
        memory::protect()?;
    }
    let vault = Vault::new(paths::config_dir()?, paths::ssh_key()?);
    match args.command {
        Command::List => list(),
        Command::Add { name, stdin } => add(&vault, &name, stdin),
        Command::Import {
            from: From::Datagrip { paths },
        } => import::datagrip(&vault, &paths),
        Command::Edit { name, stdin, yes } if stdin => replace(&vault, &name, yes),
        Command::Edit { name, .. } => edit(&vault, &name),
        Command::Show { name } => show(&vault, &name),
        Command::Rename { old, new } => rename(&vault, &old, &new),
        Command::Remove { name, yes } => remove(&vault, &name, yes),
        Command::Share { name, key, yes } => share(&vault, &name, &key, yes),
        Command::Unshare { name, key } => unshare(&vault, &name, &key),
        Command::Test { name } => test(name),
        Command::Login { name } => login(name),
    }
}

fn list() -> Result<(), Failure> {
    let (answer, is_agent) = block_on(async {
        let client = client::connect().await?;
        let answer = client.request::<Connections>(Empty {})?.await?;
        let agent = client.request::<Status>(Empty {})?.await?.agent;
        // Otherwise `connect` has said so already.
        if let Some(reason) = agent.as_ref().filter(|_| caller::sign().is_none()) {
            note!("The engine takes this program for an AI agent: {reason}");
        }
        Ok::<_, Failure>((answer, agent.is_some()))
    })??;
    if is_agent && answer.locked {
        note!(
            "The SSH key is locked, so nobody can tell yet which connections an agent may see. The \
             user can open it with `querent unlock` in a terminal."
        );
    } else if is_agent {
        note!("Connections that agents may not see are left out.");
    }
    if answer.connections.is_empty() && is_agent {
        return Ok(());
    }
    if answer.connections.is_empty() {
        note!("There are no connections. `querent connection add <name>` adds one.");
        return Ok(());
    }
    // Behind `QUERENT_SOCKET` anybody can answer, so the names are texts from outside too.
    let header = ["NAME", "KIND", "ACCESS", "AGENTS SEE", "PRODUCTION"];
    let mut rows = vec![header.map(ToOwned::to_owned)];
    let mut problems = Vec::new();
    for ConnectionInfo {
        name,
        rules,
        problem,
        takes_requests,
        ..
    } in answer.connections
    {
        let mut row = [
            printable(&name),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ];
        if let Some(rules) = rules {
            row[1] = rules.kind.to_string();
            row[2] = questions::name_of(&questions::ACCESS, rules.access).to_owned();
            row[3] = questions::name_of(&questions::AGENTS, rules.agents).to_owned();
            if takes_requests {
                row[3] += ", may ask";
            }
            row[4] = if rules.production { "yes" } else { "no" }.to_owned();
        } else if problem.is_some() {
            "(problem)".clone_into(&mut row[1]);
        }
        rows.push(row);
        problems.extend(problem);
    }
    let widths: [usize; 5] =
        std::array::from_fn(|column| rows.iter().map(|row| row[column].len()).max().unwrap_or(0));
    for row in &rows {
        let cells: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        out!("{}", cells.join("  ").trim_end())?;
    }
    for problem in problems {
        note_wrapped(&set_apart(&problem));
    }
    if answer.locked && !is_agent {
        note!("The SSH key is locked. After `querent unlock` this shows more than names.");
    }
    Ok(())
}

fn add(vault: &Vault, name: &str, from_stdin: bool) -> Result<(), Failure> {
    // Before anybody types a lot for nothing.
    vault.check_new_name(name, None)?;
    let own = vault.own_key()?;
    vault.check_writable(None)?;
    let (profile, readers) = if from_stdin {
        let content = read_stdin(name)?;
        (content.profile, content.readers)
    } else if terminal::can_ask() {
        let mut console = Console::new()?;
        (questions::ask(&mut console, None)?, Vec::new())
    } else {
        return Err("run this in a terminal, or use --stdin to read the connection as TOML".into());
    };
    questions::check(&profile)?;
    let file = vault.create_file(name, &profile, readers)?;
    tell(&format!("Added `{name}`."))?;
    if file.readers.len() > 1 {
        tell(&list_readers(name, &file.readers, &own.public))?;
    }
    if !own.has_passphrase {
        note_missing_passphrase()?;
    }
    if from_stdin {
        return Ok(());
    }
    offer_test(vault, name, file, None)
}

fn note_missing_passphrase() -> Result<(), Failure> {
    let key = paths::ssh_key()?;
    say(&format!(
        "\nThe SSH key has no passphrase, so every program that you run can open the \
         connection files. This adds one:\n  ssh-keygen -p -f {}",
        for_shell(&key)
    ));
    Ok(())
}

/// Prints to stdout, broken between words when that is a terminal.
fn tell(text: &str) -> io::Result<()> {
    out_wrapped(text)
}

/// Offers to try a new or changed connection, and to change the answers when it doesn't work.
/// `before` is what the file of a changed connection held until now, encrypted.
fn offer_test(
    vault: &Vault,
    name: &str,
    mut file: ConnectionFile,
    before: Option<&[u8]>,
) -> Result<(), Failure> {
    let kept = format!(
        "`{name}` has the new values. `querent connection edit {name}` changes it, `querent \
         connection test {name}` tries it again."
    );
    loop {
        let mut console = Console::new()?;
        if console.confirm("Test it now?", true)? != Some(Some(true)) {
            return Ok(());
        }
        // The test asks for the passphrase itself, and Ctrl-C has to end a long wait.
        drop(console);
        say(&format!(
            "Connecting to `{name}`. Ctrl-C stops waiting, and `{name}` stays saved."
        ));
        let Err(error) = test(name.to_owned()) else {
            return Ok(());
        };
        let is_untried = error.is::<client::KeyClosed>();
        // The engine doesn't say the name in its advice.
        let why = message(error).replace("<name>", name);
        say(&format!("It didn't work:\n{}", printable_lines(&why)));
        // Nothing says that the answers are wrong when the database was never tried, or when
        // the SSH server only wants to be signed in.
        let is_right = is_untried || why.contains("querent connection login");
        let mut console = Console::new()?;
        // Until a change is written, or the person is done with it.
        loop {
            if let Some(before) = before {
                let choices = [("back", 0), ("keep", 1), ("change", 2)];
                let question = "Put the old values back, keep the new ones, or change them?";
                let choice =
                    match questions::choose(&mut console, question, &choices, u8::from(is_right)) {
                        Ok(choice) => choice,
                        // Esc leaves without changing anything, and so does the end of the input.
                        Err(stop @ (Stop::Leave | Stop::Failed(_))) => {
                            vault.put_back(name, &mut file, before)?;
                            tell(&format!("`{name}` is as it was before."))?;
                            return match stop {
                                Stop::Failed(error) => Err(error),
                                _ => Ok(()),
                            };
                        }
                        Err(Stop::Back) => continue,
                    };
                match choice {
                    0 => match vault.put_back(name, &mut file, before) {
                        Ok(()) => {
                            tell(&format!("`{name}` is as it was before."))?;
                            return Ok(());
                        }
                        Err(error) => {
                            say(&error.to_string());
                            continue;
                        }
                    },
                    1 => {
                        tell(&kept)?;
                        return Ok(());
                    }
                    _ => {}
                }
            } else if console.confirm("Change the answers?", !is_right)? != Some(Some(true)) {
                tell(&format!(
                    "Kept `{name}` as it is. `querent connection edit {name}` changes it, \
                     `querent connection test {name}` tries it again."
                ))?;
                return Ok(());
            }
            match change(&mut console, vault, name, &mut file) {
                Ok(()) => break,
                // Back to the choices, where the old values still are one of them.
                Err(error) if before.is_some() => say(&error.to_string()),
                Err(error) => {
                    say(&format!("{error}. `{name}` stays as it is."));
                    return Ok(());
                }
            }
        }
    }
}

/// Asks for the values once more and writes what has changed. The file, and `file` with it, stay
/// as they are when this fails.
fn change(
    console: &mut Console,
    vault: &Vault,
    name: &str,
    file: &mut ConnectionFile,
) -> Result<(), Failure> {
    let profile = questions::ask(console, Some(&file.profile))?;
    questions::check(&profile)?;
    if profile == file.profile {
        return Ok(());
    }
    let old = std::mem::replace(&mut file.profile, profile);
    if let Err(error) = vault.save(name, file) {
        file.profile = old;
        return Err(error.into());
    }
    // It is written, so nothing from here on may say that the change has failed.
    let _ = print_changes(name, &old, &file.profile);
    Ok(())
}

fn edit(vault: &Vault, name: &str) -> Result<(), Failure> {
    if !terminal::can_ask() {
        return Err("run this in a terminal, or use --stdin to read the connection as TOML".into());
    }
    let mut file = read_for_writing(vault, name)?;
    vault.check_readers(name, &file)?;
    vault.check_writable(Some(&file))?;
    questions::check_unasked(&file.profile).map_err(|error| {
        format!("{error}. `querent connection edit {name} --stdin` can correct it")
    })?;
    let mut console = Console::new()?;
    if let Some(origin) = doubts(vault, name, &file)? {
        say(&origin);
        if console.confirm("Is all of this right?", false)? != Some(Some(true)) {
            return Err(format!(
                "nothing was changed. `querent connection unshare {name} --key <fingerprint>` \
                 takes the connection away from a key, and `querent connection edit {name} \
                 --stdin` replaces the other values"
            )
            .into());
        }
    }
    let profile = questions::ask(&mut console, Some(&file.profile))?;
    drop(console);
    questions::check(&profile)?;
    let old = std::mem::replace(&mut file.profile, profile);
    if old == file.profile {
        tell("Nothing has changed.")?;
        return Ok(());
    }
    let before = vault.sealed(name)?;
    vault.save(name, &mut file)?;
    print_changes(name, &old, &file.profile)?;
    offer_test(vault, name, file, Some(&before))
}

/// `edit --stdin`
fn replace(vault: &Vault, name: &str, yes: bool) -> Result<(), Failure> {
    let mut content = read_stdin(name)?;
    let mut file = read_for_writing(vault, name)?;
    vault.check_readers(name, &file)?;
    let same_readers = content.readers.len() == file.readers.len()
        && content.readers.iter().all(|key| file.readers.contains(key));
    if !content.readers.is_empty() && !same_readers {
        return Err(
            "this doesn't change who can open the connection. Leave out `readers`, and use \
             `querent connection share` and `unshare`"
                .into(),
        );
    }
    let mut kept = changes::keep_secrets(&file.profile, &mut content.profile);
    // A password that the text doesn't name must not follow to a server that nobody will be
    // asked about.
    let was_kept = kept.iter().position(|what| what == changes::AGENT_PASSWORD);
    if let Some(at) = was_kept
        && questions::drops_agent_login(&content.profile, Some(&file.profile))
    {
        kept.remove(at);
        content.profile.agent_login = None;
        tell(questions::BLIND_AGENT_LOGIN)?;
    }
    questions::check(&content.profile)?;
    if !yes && let Some(origin) = doubts(vault, name, &file)? {
        note!("{origin}");
        return Err("nothing was changed. Say --yes if all of this is right".into());
    }
    if !yes && !kept.is_empty() && content.profile.goes_another_way_than(&file.profile) {
        return Err(format!(
            "nothing was changed. Behind another SSH server is another machine, which would get \
             the old secrets, because the text doesn't mention them: {}. Put new ones into the \
             text, or say --yes to keep them",
            kept.join(", ")
        )
        .into());
    }
    let old = std::mem::replace(&mut file.profile, content.profile);
    if old == file.profile {
        out!("Nothing has changed.")?;
        return Ok(());
    }
    vault.update(name, &file)?;
    print_changes(name, &old, &file.profile)?;
    if !kept.is_empty() {
        out!(
            "Kept, because the text doesn't mention it: {}. An empty text removes a value, as in \
             `password = \"\"`.",
            kept.join(", ")
        )?;
    }
    Ok(())
}

/// Shows what somebody else could have put into the file. Whoever can write into the folder
/// could have made it, or brought back an old one, so that a new password reaches a key or a
/// server that shouldn't have it. `None` when there is nothing like that.
fn doubts(vault: &Vault, name: &str, file: &ConnectionFile) -> Result<Option<String>, Failure> {
    let mut parts = Vec::new();
    if file.readers.len() > 1 {
        parts.push(format!(
            "{}\nAll of them can read what is written now. If you have taken `{name}` away from one of \
             them before, somebody has brought back an old file.",
            list_readers(name, &file.readers, &vault.own_key()?.public)
        ));
    }
    if let Some(values) = shown::without_question(&file.profile) {
        parts.push(format!(
            "These values have a say in where the password goes:\n{values}\n`querent connection \
             edit {name} --stdin` changes those that have no question."
        ));
    }
    Ok((!parts.is_empty()).then(|| parts.join("\n")))
}

fn print_changes(name: &str, old: &Profile, new: &Profile) -> Result<(), Failure> {
    let changed = changes::changed(old, new).join(", ");
    let what = if changed.is_empty() { "" } else { ": " };
    tell(&format!(
        "Changed `{name}`{what}{changed}. Open sessions go on as before."
    ))?;
    let passwords = changes::passwords(old, new);
    if !passwords.is_empty() {
        tell(&passwords)?;
    }
    Ok(())
}

/// A connection as TOML from stdin.
fn read_stdin(name: &str) -> Result<Content, Failure> {
    // The allocator wipes it.
    let mut text = Vec::new();
    io::stdin().read_to_end(&mut text)?;
    let mut content = querent_vault::parse(&text)?;
    // `questions::check` has a better answer for a text that nobody typed on purpose.
    let has_control = |ssh: &SshTunnel| ssh.host.contains(char::is_control);
    if let Some(ssh) = content.profile.ssh.take_if(|ssh| !has_control(ssh)) {
        let apart = ssh.clone().take_apart()?;
        if apart != ssh {
            let port = apart.port.map(|port| format!(", port {port}"));
            let user = apart.user.as_ref().map(|user| format!(", user `{user}`"));
            note!(
                "The SSH server is `{}`{}{}.",
                apart.host,
                port.unwrap_or_default(),
                user.unwrap_or_default()
            );
        }
        content.profile.ssh = Some(apart);
    }
    if let Some(inside) = content.name.as_deref().filter(|inside| *inside != name) {
        return Err(format!("`name` is `{inside}` in this text, not `{name}`").into());
    }
    let profile = &content.profile;
    if profile.agent_changes == AgentChanges::Ask && !profile.takes_requests() {
        note!(
            "`agent-changes = \"ask\"` has no effect here: {}.",
            match profile.access {
                Access::ReadOnly => "with `access = \"read-only\"` nobody changes anything",
                Access::ReadWrite => "with `agents = \"none\"` agents don't see the connection",
            }
        );
    }
    if profile.takes_requests() && profile.kind == DatabaseKind::Mysql {
        note!(
            "`querent connection test {name}` says whether this login can see all triggers. \
             Without that, each question of an agent for a change says MAYBE MORE."
        );
    }
    Ok(content)
}

fn show(vault: &Vault, name: &str) -> Result<(), Failure> {
    let file = with_key(vault, || vault.read(name))?;
    out!("{}\n", shown::toml(name, &file.profile))?;
    if file.readers.is_empty() {
        out!("# The file doesn't say which SSH keys open it.")?;
    } else {
        out!("# SSH keys that open the file:")?;
        let own = vault.own_key()?.public;
        for reader in &file.readers {
            out!("#   {}", describe_key(reader, &own))?;
        }
    }
    Ok(())
}

fn rename(vault: &Vault, old: &str, new: &str) -> Result<(), Failure> {
    // Before anybody types a passphrase for nothing.
    vault.check_new_name(new, Some(old))?;
    let file = read_for_writing(vault, old)?;
    let target = vault.rename(old, &file, new)?;
    out!("`{old}` is now `{new}`.")?;
    print_target(target);
    Ok(())
}

/// Tells that something is left when a link was deleted.
fn print_target(target: Option<PathBuf>) {
    if let Some(target) = target {
        note_wrapped(&format!(
            "It was a link. The file that it pointed to is still there:\n{}",
            set_apart(&target.display().to_string())
        ));
    }
}

fn remove(vault: &Vault, name: &str, yes: bool) -> Result<(), Failure> {
    if !vault.exists(name) {
        return Err(StoreError::NotFound(name.to_owned()).into());
    }
    if !yes {
        if !terminal::can_ask() {
            return Err("this deletes the connection for good. Say --yes to do it".into());
        }
        let question = format!("Delete `{name}` with its password for good?");
        if !terminal::confirm(&question)? {
            return Err("nothing was deleted".into());
        }
    }
    let target = vault.remove(name)?;
    out!("Removed `{name}`.")?;
    print_target(target);
    Ok(())
}

fn share(vault: &Vault, name: &str, key: &str, yes: bool) -> Result<(), Failure> {
    let key = public_key(key)?;
    let mut file = read_for_writing(vault, name)?;
    let own = vault.own_key()?.public;
    if file.readers.contains(&key) {
        tell(&format!("This key opens `{name}` already."))?;
        return Ok(tell(&list_readers(name, &file.readers, &own))?);
    }
    // With its comment, which whoever made the key has written, on an indented line of its own.
    let added = describe_key(&key, &own);
    say(&format!("`{name}` is:\n{}", shown::summary(&file.profile)));
    if !yes {
        say(&list_readers(name, &file.readers, &own));
        if !terminal::can_ask() {
            return Err("this hands out the passwords in it. Say --yes to do it".into());
        }
        say(&format!("The new key:\n  {added}"));
        let question = "Let this key read it too, with its passwords?";
        if !terminal::confirm(question)? {
            return Err("nothing was changed".into());
        }
    }
    file.readers.push(key);
    vault.update(name, &file)?;
    tell(&format!("Shared `{name}` with:\n  {added}"))?;
    Ok(tell(&list_readers(name, &file.readers, &own))?)
}

fn unshare(vault: &Vault, name: &str, key: &str) -> Result<(), Failure> {
    let wanted: Box<dyn Fn(&PublicKey) -> bool> = if key.starts_with("SHA256:") {
        let fingerprint = key.to_owned();
        Box::new(move |reader| reader.fingerprint() == fingerprint)
    } else {
        let key = public_key(key)?;
        Box::new(move |reader| *reader == key)
    };
    let own = vault.own_key()?.public;
    if wanted(&own) {
        return Err(format!(
            "this is your own key. Without it you could not open `{name}` any more"
        )
        .into());
    }
    let mut file = read_for_writing(vault, name)?;
    let Some(at) = file.readers.iter().position(wanted) else {
        return Err(format!(
            "this key is not one that opens `{name}`. `querent connection show {name}` lists them"
        )
        .into());
    };
    let removed = file.readers.remove(at);
    vault.update(name, &file)?;
    tell(&format!(
        "Took `{name}` away from:\n  {}",
        describe_key(&removed, &own)
    ))?;
    tell(&list_readers(name, &file.readers, &own))?;
    note!(
        "\nOld copies of the file still open with that key, for example in a backup or a Git \
         history.\nChange the password in the database, then tell Querent with `querent \
         connection edit {name}`."
    );
    Ok(())
}

fn test(name: String) -> Result<(), Failure> {
    block_on(async {
        let client = client::connect().await?;
        let params = OpenParams {
            connection: name.clone(),
        };
        let (opened, elapsed) = client::timed_request::<Open>(&client, params).await?;
        let elapsed = elapsed.as_millis();
        let session = opened.session;
        // It works, whatever becomes of this.
        let _ = client.request::<Close>(CloseParams { session })?.await;
        tell(&format!("Connected to `{name}` in {elapsed} ms."))?;
        if caller::sign().is_none() {
            check_changes(&client, name.clone()).await?;
        }
        // A login that agents can't use stays where it is: nothing sends its password.
        let found = client.request::<Connections>(Empty {})?.await?.connections;
        let is_blind = found.iter().any(|found| {
            found.name == name
                && found
                    .rules
                    .is_some_and(|rules| rules.agents == AgentAccess::None)
        });
        if caller::sign().is_none() && !is_blind {
            test_agent_login(&client, name).await?;
        }
        Ok(())
    })?
}

/// `ssh` asks its questions itself, so no password goes through Querent.
fn login(name: String) -> Result<(), Failure> {
    caller::refuse_agents("connection login")?;
    if !terminal::can_ask() {
        return Err("run this in a terminal, ssh may have to ask you something".into());
    }
    // The engine says what to run, and that must not be one on another machine.
    if client::is_elsewhere()? {
        return Err(
            "run this on the machine where the engine runs. With `QUERENT_SOCKET`, that \
                    is another one"
                .into(),
        );
    }
    block_on(async {
        let client = client::connect().await?;
        let params = OpenParams { connection: name };
        let SshLoginResult { server, command } =
            client::request::<SshLogin>(&client, params).await?;
        let Some(command) = command else {
            let server = printable(&server);
            tell(&format!(
                "The connection to the SSH server `{server}` is open already."
            ))?;
            return Ok(());
        };
        // A program that the user's configuration names may need the real display.
        let environment = command.environment.iter().filter(|(name, _)| {
            name.as_str() != "DISPLAY" || std::env::var_os("DISPLAY").is_none_or(|it| it.is_empty())
        });
        // It goes on in the background once it is connected.
        let mut program = std::process::Command::new(&command.program);
        program
            .args(&command.arguments)
            .envs(environment)
            .current_dir(&command.folder);
        if !login::run(&mut program, &command.folder.join("log"))?.success() {
            let server = printable(&server);
            return Err(format!("there is no connection to the SSH server `{server}`").into());
        }
        let done = SshLoginDoneParams {
            login: command.login,
        };
        let taken = async { client.request::<SshLoginDone>(done)?.await }.await;
        if let Err(error) = taken {
            // Nobody else knows of this `ssh` if the engine is gone.
            if !matches!(error, ClientError::Rpc(_)) {
                querent_engine::end_login(&command.folder);
            }
            return Err(error.into());
        }
        let server = printable(&server);
        tell(&format!(
            "Connected to the SSH server `{server}`. The connection stays open while a database \
             is in use, and 30 minutes longer."
        ))?;
        Ok(())
    })?
}

/// Says what would make every question about a change a warning, where somebody can end it. The
/// connection itself works, so nothing here is an error.
async fn check_changes(client: &Client, name: String) -> Result<(), Failure> {
    let params = OpenParams { connection: name };
    let Ok(found) = client.request::<CheckChanges>(params)?.await else {
        return Ok(());
    };
    if let Some(missing) = found.missing {
        note_wrapped(&format!(
            "AI agents may ask you for changes here, and each question will say MAYBE MORE: this \
             login has no right `{}`, so the database doesn't show it all triggers. An \
             administrator can give it the right, with which it can also create triggers:\n{}",
            printable(&missing.right),
            set_apart(&missing.grant)
        ));
    }
    Ok(())
}

/// Agents only learn that their login doesn't work. Here the user sees why.
async fn test_agent_login(client: &Client, name: String) -> Result<(), Failure> {
    let params = OpenParams { connection: name };
    match client.request::<TestAgentLogin>(params)?.await {
        Ok(tested) => {
            if tested.exists {
                tell("The login for AI agents works too.")?;
            }
            Ok(())
        }
        // The engine takes the user for an agent, and has just tried that login.
        Err(ClientError::Rpc(error)) if error.code == code::REFUSED => Ok(()),
        Err(error) => {
            let text = describe(error, "").to_string();
            // Without the line that says that it doesn't work.
            let text = text.split_once('\n').map_or(&*text, |(_, reason)| reason);
            Err(format!("the login for AI agents doesn't work:\n{text}").into())
        }
    }
}

/// A file whose own list of readers can be used to write it again.
fn read_for_writing(vault: &Vault, name: &str) -> Result<ConnectionFile, Failure> {
    let mut file = with_key(vault, || vault.read(name))?;
    if file.readers.is_empty() {
        note!(
            "The file doesn't say which SSH keys open it. If others than yours do, they lose \
             it now, until you share it with them again."
        );
        file.readers.push(vault.own_key()?.public);
    }
    Ok(file)
}

/// Does something that needs the private key. If it is locked, asks for its passphrase.
fn with_key<T>(vault: &Vault, work: impl Fn() -> Result<T, StoreError>) -> Result<T, Failure> {
    match work() {
        Err(StoreError::Locked) if terminal::can_ask_secret() => {}
        Err(StoreError::Locked) => {
            return Err(
                "the SSH key is locked. Run this in a terminal, it has to ask for the passphrase"
                    .into(),
            );
        }
        result => return Ok(result?),
    }
    unlock(vault)?;
    Ok(work()?)
}

/// Asks for the passphrase up to three times.
fn unlock(vault: &Vault) -> Result<(), Failure> {
    // Hidden until the last answer is checked: the next one may be typed already.
    let mut terminal = Hidden::new()?;
    let mut attempts = 3;
    loop {
        attempts -= 1;
        match vault.unlock(&terminal.ask(client::ASK_PASSPHRASE)?) {
            Err(error @ StoreError::WrongPassphrase) if attempts > 0 => {
                terminal.say(&printable(&format!("{error}, try again")))?;
            }
            result => return Ok(result?),
        }
    }
}

fn list_readers(name: &str, readers: &[PublicKey], own: &PublicKey) -> String {
    let mut lines = vec![format!("These SSH keys open `{name}`:")];
    lines.extend(
        readers
            .iter()
            .map(|reader| format!("  {}", describe_key(reader, own))),
    );
    lines.join("\n")
}

/// Whoever made the key has chosen its comment. So the comment comes last and in quotes, where it
/// can't pose as the mark of the user's own key.
fn describe_key(key: &PublicKey, own: &PublicKey) -> String {
    let mark = if key == own { "(your own) " } else { "" };
    let comment = match key.comment() {
        "" => String::new(),
        comment => format!(" {}", quoted(comment)),
    };
    format!("{mark}{}{comment}", key.fingerprint())
}

/// Reads the value of `--key`. No error quotes it, because it can be a private key.
fn public_key(key_or_file: &str) -> Result<PublicKey, Failure> {
    let is_key = ["ssh-", "ecdsa-", "sk-"]
        .iter()
        .any(|start| key_or_file.starts_with(start))
        && key_or_file.contains(' ');
    if is_key || key_or_file.contains("PRIVATE KEY") {
        return Ok(PublicKey::parse(key_or_file)?);
    }
    let mut text = String::new();
    absolute(key_or_file)
        .and_then(File::open)
        .and_then(|file| file.take(64 * 1024).read_to_string(&mut text))
        .map_err(|error| format!("cannot read the file with the public key: {error}"))?;
    let mut lines = text
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'));
    let key = PublicKey::parse(lines.next().unwrap_or_default())?;
    if lines.next().is_some() {
        return Err(
            "this file holds several keys. Give the one you mean in quotes instead of the file"
                .into(),
        );
    }
    Ok(key)
}

/// A path that can be pasted into a shell.
fn for_shell(path: &Path) -> String {
    let path = path.display().to_string();
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-');
    if path.chars().all(is_plain) {
        path
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

/// What the user means with a path, for the engine, which runs in another folder.
fn absolute(path: &str) -> io::Result<PathBuf> {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return Ok(Path::new(&home).join(rest));
    }
    std::path::absolute(path)
}
