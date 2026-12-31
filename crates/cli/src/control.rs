//! `querent status`, `querent stop` and `querent unlock`.

use querent_protocol::{
    Client, ClientKind, ConnectError, Connector,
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
        let kind = match caller::sign() {
            None => ClientKind::Cli,
            Some(_) => ClientKind::Agent,
        };
        let client = connector.connect(kind).await?;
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
            out!("caller    an AI agent: {}", terminal::printable(&reason))?;
        }
        Ok(())
    })?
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
        // Without `initialize`, which an engine of another version might refuse.
        let client = Client::raw(stream);
        client.request::<Shutdown>(Empty {})?.await?;
        // Its sessions may take some seconds to roll back.
        client.closed().await;
        out!("Stopped.")?;
        Ok(())
    })?
}

pub fn unlock() -> Result<(), Failure> {
    caller::refuse_agents("unlock")?;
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
