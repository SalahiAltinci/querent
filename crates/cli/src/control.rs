//! `querent status`, `querent stop` and `querent unlock`.

use querent_engine::is_engine_of;
use querent_protocol::{
    Client, ClientError, ClientKind, ConnectError, Connector, RpcError,
    methods::{Empty, Shutdown, Status},
};

use crate::{
    Failure, caller,
    client::{self, block_on},
    terminal::{self, out},
};

pub fn status() -> Result<(), Failure> {
    block_on(async {
        let connector = Connector::from_environment()?.only_running();
        let client = connector.connect(caller::kind(ClientKind::Cli)).await?;
        let status = client.request::<Status>(Empty {})?.await?;
        out!("version   {}", status.version)?;
        // Agents don't learn it.
        if status.pid != 0 {
            out!("process   {}", status.pid)?;
        }
        out!("running   {}", duration(status.uptime_seconds))?;
        out!("socket    {}", connector.socket.display())?;
        // This command is a client too, but not one that anybody wants to know about.
        out!("clients   {}", status.clients.saturating_sub(1))?;
        out!("sessions  {}", status.sessions)?;
        out!(
            "SSH key   {}",
            if status.locked { "locked" } else { "open" }
        )?;
        // The engine and this program can come to different results, and either is enough.
        let own = caller::sign().map(ToString::to_string);
        if let Some(reason) = own.or(status.agent) {
            labelled("caller    ", &format!("an AI agent: {reason}"))?;
        }
        for note in status.notes {
            labelled("note      ", &note)?;
        }
        Ok(())
    })?
}

/// A line of `status` with a text of the engine, which can be another machine's: it is broken
/// under its label, never at the edge of the screen.
fn labelled(label: &str, text: &str) -> std::io::Result<()> {
    let line = format!("{label}{}", terminal::printable(text));
    terminal::out_hanging(&line, label.len())
}

pub fn stop() -> Result<(), Failure> {
    caller::refuse_agents("stop")?;
    block_on(async {
        let connector = Connector::from_environment()?.only_running();
        let stream = match connector.open().await {
            Err(ConnectError::NotRunning) => {
                out!("No engine is running.")?;
                return Ok(());
            }
            stream => stream?,
        };
        let process = stream.peer_cred()?.pid();
        // Without `initialize`, which an engine of another version might refuse.
        let client = Client::raw(stream);
        match client.request::<Shutdown>(Empty {})?.await {
            Ok(_) => {}
            // It takes everybody for an agent when it lives in a sandbox.
            Err(ClientError::Rpc(error)) => end(&connector, process, &error)?,
            Err(error) => return Err(error.into()),
        }
        // Its sessions may take some seconds to roll back.
        client.closed().await;
        out!("Stopped.")?;
        Ok(())
    })?
}

/// Ends an engine that refuses to end. This program has made sure that the user has asked for it.
fn end(connector: &Connector, process: Option<i32>, error: &RpcError) -> Result<(), Failure> {
    if connector.foreign {
        return Err(format!(
            "the engine refuses to stop: {error}. `QUERENT_SOCKET` leads to it, so it can run on \
             another machine. Run `querent stop` there"
        )
        .into());
    }
    let folder = connector.socket.parent();
    let engine = folder.and_then(|folder| process.filter(|id| is_engine_of(folder, *id)));
    let Some(engine) = engine else {
        let process = process.map_or("unknown".to_owned(), |id| id.to_string());
        return Err(format!(
            "the engine refuses to stop: {error}. It may be process {process}, but Querent isn't \
             sure, so you have to end it yourself"
        )
        .into());
    };
    // SAFETY: takes no pointers. The connection to this process is still open, so its number
    // doesn't belong to another one by now.
    if unsafe { libc::kill(engine, libc::SIGTERM) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub fn unlock() -> Result<(), Failure> {
    caller::refuse_agents("unlock")?;
    // Before anything that the other side says can change what happens.
    client::refuse_to_unlock_elsewhere()?;
    block_on(async {
        let client = client::connect().await?;
        if !client.request::<Status>(Empty {})?.await?.locked {
            out!("There is nothing to unlock.")?;
            return Ok(());
        }
        if !terminal::can_ask_secret() {
            return Err(
                "run `querent unlock` in a terminal, it has to ask for a passphrase".into(),
            );
        }
        client::unlock(&client).await?;
        out!("The SSH key is open until the engine stops.")?;
        Ok(())
    })?
}

fn duration(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds} s"),
        (0, minutes, seconds) => format!("{minutes} min {seconds} s"),
        (hours, minutes, _) => format!("{hours} h {minutes} min"),
    }
}
