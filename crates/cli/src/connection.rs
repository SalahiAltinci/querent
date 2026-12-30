//! `querent connection`: adds, shows and shares connection files.
//!
//! These commands read and write the files themselves. The engine hands out no passwords, so it
//! can't do it for them, and they ask for the passphrase of the SSH key again each time. Only
//! `list` and `test` ask the engine, because they are about what it can use.

mod questions;
mod shown;

use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Instant,
};

use querent_core::{ProfileStore, Secret, StoreError, paths};
use querent_protocol::{
    ClientError,
    methods::{Close, CloseParams, ConnectionInfo, Connections, Empty, Open, OpenParams},
};
use querent_vault::{ConnectionFile, PublicKey, Vault};

use crate::{
    Failure,
    client::{self, block_on},
    hidden::Hidden,
    run::describe,
    terminal::{self, note, out, printable, printable_lines, quoted},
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
    /// Change a connection, starting from its present values
    Edit { name: String },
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
    /// Connect to the database and disconnect again
    Test { name: String },
}

pub fn run(args: Args) -> Result<(), Failure> {
    let vault = Vault::new(paths::config_dir()?, paths::ssh_key()?);
    match args.command {
        Command::List => list(),
        Command::Add { name, stdin } => add(&vault, &name, stdin),
        Command::Edit { name } => edit(&vault, &name),
        Command::Show { name } => show(&vault, &name),
        Command::Rename { old, new } => rename(&vault, &old, &new),
        Command::Remove { name, yes } => remove(&vault, &name, yes),
        Command::Share { name, key, yes } => share(&vault, &name, &key, yes),
        Command::Unshare { name, key } => unshare(&vault, &name, &key),
        Command::Test { name } => test(name),
    }
}

fn list() -> Result<(), Failure> {
    let answer = block_on(async {
        let client = client::connect().await?;
        Ok::<_, Failure>(client.request::<Connections>(Empty {})?.await?)
    })??;
    if answer.connections.is_empty() {
        note!("There are no connections. `querent connection add <name>` adds one.");
        return Ok(());
    }
    let header = ["NAME", "KIND", "ACCESS", "AGENTS SEE", "PRODUCTION"];
    let mut rows = vec![header.map(ToOwned::to_owned)];
    let mut problems = Vec::new();
    for ConnectionInfo {
        name,
        rules,
        problem,
    } in answer.connections
    {
        let mut row = [
            name,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ];
        if let Some(rules) = rules {
            row[1] = rules.kind.to_string();
            row[2] = questions::name_of(&questions::ACCESS, rules.access).to_owned();
            row[3] = questions::name_of(&questions::AGENTS, rules.agents).to_owned();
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
        note!("{}", printable_lines(&problem));
    }
    if answer.locked {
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
        let mut text = String::new();
        io::stdin().read_to_string(&mut text)?;
        let content = querent_vault::parse(Secret::new(text).expose().as_bytes())?;
        if let Some(inside) = content.name.filter(|inside| inside != name) {
            return Err(format!("`name` is `{inside}` in this text, not `{name}`").into());
        }
        (content.profile, content.readers)
    } else if terminal::can_ask() {
        (questions::ask(None)?, Vec::new())
    } else {
        return Err("run this in a terminal, or use --stdin to read the connection as TOML".into());
    };
    questions::check(&profile)?;
    let readers = vault.create(name, &profile, readers)?;
    out!("Added `{name}`.")?;
    if readers.len() > 1 {
        print_readers(name, &readers, &own.public)?;
    }
    if !own.has_passphrase {
        let key = paths::ssh_key()?;
        note!(
            "\nThe SSH key has no passphrase, so every program that you run can open this file. \
             This adds one:\n  ssh-keygen -p -f {}",
            for_shell(&key)
        );
    }
    Ok(())
}

fn edit(vault: &Vault, name: &str) -> Result<(), Failure> {
    if !terminal::can_ask() {
        return Err("run this in a terminal, it has to ask for the values".into());
    }
    let mut file = read_for_writing(vault, name)?;
    vault.check_readers(name, &file)?;
    vault.check_writable(Some(&file))?;
    // Before anything is typed. Whoever can write into the folder could have made this file, or
    // brought back an old one, so that a new password reaches a key that shouldn't have it.
    let own = vault.own_key()?.public;
    if file.readers.len() > 1 {
        print_readers(name, &file.readers, &own)?;
        note!(
            "All of them will read what you enter. If you have taken `{name}` away from one of \
             them before, somebody has brought back an old file."
        );
        if !terminal::confirm("Is each of them right?")? {
            return Err(format!(
                "nothing was changed. `querent connection unshare {name} --key <fingerprint>` \
                 takes it away from a key"
            )
            .into());
        }
    }
    if let Some(values) = shown::without_question(&file.profile) {
        note!(
            "These values are set too. `add --stdin` can write a connection with others:\n{values}"
        );
    }
    let profile = questions::ask(Some(&file.profile))?;
    questions::check(&profile)?;
    if profile == file.profile {
        out!("Nothing has changed.")?;
        return Ok(());
    }
    file.profile = profile;
    vault.update(name, &file)?;
    out!("Changed `{name}`. Open sessions go on as before.")?;
    Ok(())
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
        note!(
            "It was a link. The file that it pointed to is still there: {}",
            printable(&target.display().to_string())
        );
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
        out!("This key opens `{name}` already.")?;
        return print_readers(name, &file.readers, &own);
    }
    let added = describe_key(&key, &own);
    note!("`{name}` is:\n{}", shown::summary(&file.profile));
    if !yes {
        print_readers(name, &file.readers, &own)?;
        if !terminal::can_ask() {
            return Err("this hands out the passwords in it. Say --yes to do it".into());
        }
        let question = format!("Let {added} read it too, with its passwords?");
        if !terminal::confirm(&question)? {
            return Err("nothing was changed".into());
        }
    }
    file.readers.push(key);
    vault.update(name, &file)?;
    out!("Shared `{name}` with {added}.")?;
    print_readers(name, &file.readers, &own)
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
    out!("Took `{name}` away from {}.", describe_key(&removed, &own))?;
    print_readers(name, &file.readers, &own)?;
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
        let started = Instant::now();
        let params = OpenParams {
            connection: name.clone(),
        };
        let session = client::request::<Open>(&client, params)
            .await
            .map_err(|error| match error.downcast::<ClientError>() {
                // With the hints of the database.
                Ok(error) => describe(*error, ""),
                Err(other) => other,
            })?
            .session;
        let elapsed = started.elapsed().as_millis();
        // It works, whatever becomes of this.
        let _ = client.request::<Close>(CloseParams { session })?.await;
        out!("Connected to `{name}` in {elapsed} ms.")?;
        Ok(())
    })?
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
        Err(StoreError::Locked) if terminal::can_ask() => {}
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
                terminal.say(&format!("{error}, try again"))?;
            }
            result => return Ok(result?),
        }
    }
}

fn print_readers(name: &str, readers: &[PublicKey], own: &PublicKey) -> Result<(), Failure> {
    out!("These SSH keys open `{name}`:")?;
    for reader in readers {
        out!("  {}", describe_key(reader, own))?;
    }
    Ok(())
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
    File::open(key_or_file)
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
