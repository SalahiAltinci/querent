//! `querent status`, `querent stop` and `querent unlock`.

use querent_protocol::{
    Client, ClientKind, ConnectError, Connector,
    methods::{Empty, Shutdown, Status},
};

use crate::{
    Failure,
    client::{self, block_on},
    terminal,
};

pub fn status() -> Result<(), Failure> {
    block_on(async {
        let connector = Connector::from_environment()?.only_running();
        let client = connector.connect(ClientKind::Cli).await?;
        let status = client.request::<Status>(Empty {})?.await?;
        println!("version   {}", status.version);
        println!("process   {}", status.pid);
        println!("running   {}", duration(status.uptime_seconds));
        println!("socket    {}", connector.socket.display());
        // This command is a client too, but not one that anybody wants to know about.
        println!("clients   {}", status.clients.saturating_sub(1));
        println!("sessions  {}", status.sessions);
        println!(
            "SSH key   {}",
            if status.locked { "locked" } else { "open" }
        );
        Ok(())
    })?
}

pub fn stop() -> Result<(), Failure> {
    block_on(async {
        let connector = Connector::from_environment()?.only_running();
        let stream = match connector.open().await {
            Err(ConnectError::NotRunning) => {
                println!("No engine is running.");
                return Ok(());
            }
            stream => stream?,
        };
        // Without `initialize`, which an engine of another version might refuse.
        let client = Client::raw(stream);
        client.request::<Shutdown>(Empty {})?.await?;
        // Its sessions may take some seconds to roll back.
        client.closed().await;
        println!("Stopped.");
        Ok(())
    })?
}

pub fn unlock() -> Result<(), Failure> {
    block_on(async {
        let client = client::connect().await?;
        if !client.request::<Status>(Empty {})?.await?.locked {
            println!("The SSH key is already open.");
            return Ok(());
        }
        if !terminal::can_ask() {
            return Err(
                "run `querent unlock` in a terminal, it has to ask for a passphrase".into(),
            );
        }
        client::unlock(&client).await?;
        println!("The SSH key is open until the engine stops.");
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
