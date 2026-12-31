//! What the commands share that talk to the engine.

use std::time::{Duration, Instant};

use querent_protocol::{
    Client, ClientError, ClientKind, Connector, Method, code,
    methods::{Empty, Status, Unlock, UnlockParams},
};

use crate::{
    Failure, caller,
    hidden::Hidden,
    memory,
    terminal::{self, note},
};

pub const ASK_PASSPHRASE: &str = "Passphrase of the SSH key: ";

/// Runs the asynchronous part of a command.
pub fn block_on<F: Future>(work: F) -> std::io::Result<F::Output> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let output = runtime.block_on(work);
    // Whatever still blocks a thread, such as reading from the terminal, isn't waited for.
    runtime.shutdown_background();
    Ok(output)
}

/// Connects to the engine, and starts it if there is none.
pub async fn connect() -> Result<Client, Failure> {
    let connector = Connector::from_environment()?;
    if let Some(sign) = caller::sign() {
        note!("Querent takes this program for an AI agent: {sign}");
    }
    let client = connector.connect(caller::kind(ClientKind::Cli)).await?;
    memory::protect()?;
    Ok(client)
}

/// Sends a request that may need a connection file. If the SSH key is locked, asks for its
/// passphrase and tries again.
pub async fn request<M: Method>(client: &Client, params: M::Params) -> Result<M::Result, Failure>
where
    M::Params: Clone,
{
    Ok(timed_request::<M>(client, params).await?.0)
}

/// Also tells how long the engine took, without the person who typed the passphrase.
pub async fn timed_request<M: Method>(
    client: &Client,
    params: M::Params,
) -> Result<(M::Result, Duration), Failure>
where
    M::Params: Clone,
{
    let mut started = Instant::now();
    let mut result = client.request::<M>(params.clone())?.await;
    if let Err(ClientError::Rpc(error)) = &result
        && error.code == code::LOCKED
        && caller::sign().is_none()
        && terminal::can_ask_secret()
    {
        unlock(client).await?;
        started = Instant::now();
        result = client.request::<M>(params)?.await;
    }
    Ok((result?, started.elapsed()))
}

/// Asks for the passphrase up to three times.
pub async fn unlock(client: &Client) -> Result<(), Failure> {
    // The engine can see an agent, or a relay, that this program doesn't see. It would refuse
    // the right passphrase too, and a relay shouldn't get it.
    if let Some(reason) = client.request::<Status>(Empty {})?.await?.agent {
        return Err(format!(
            "only the user can open the SSH key, and the engine takes this program for an AI \
             agent: {reason}"
        )
        .into());
    }
    // Hidden until the last answer is checked: the next one may be typed already.
    let mut terminal = Hidden::new()?;
    let mut attempts = 3;
    loop {
        attempts -= 1;
        let passphrase = terminal.ask(ASK_PASSPHRASE)?;
        match client.request::<Unlock>(UnlockParams { passphrase })?.await {
            Err(ClientError::Rpc(error)) if error.code == code::REFUSED && attempts > 0 => {
                terminal.say(&format!("{error}, try again"))?;
            }
            result => return Ok(result.map(|_| ())?),
        }
    }
}
