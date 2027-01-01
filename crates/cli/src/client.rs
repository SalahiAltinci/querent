//! What the commands share that talk to the engine.

use std::{
    fmt,
    time::{Duration, Instant},
};

use querent_core::paths;
use querent_protocol::{
    Client, ClientError, ClientKind, Connector, Method, REQUESTS, code,
    methods::{Connections, Empty, Open, OpenParams, OpenResult, Status, Unlock, UnlockParams},
};
use querent_sql::likely_name;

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

/// Starting an engine takes less.
pub const SLOW: Duration = Duration::from_secs(3);
pub const MAY_HAVE_WINDOW: &str = "Waiting for the engine. One that was stopped ends only when \
                                   nobody can type into its window for Touch ID or your password \
                                   any more, so close that if it is open.";

/// An engine that goes on running when a new version is installed.
pub const OLD_ENGINE: &str = "the running engine is older than this program and doesn't know this \
     yet. `querent stop` in a terminal of the user ends it, and the next command starts the new one";

/// Connects to the engine, and starts it if there is none.
pub async fn connect() -> Result<Client, Failure> {
    if let Some(sign) = caller::sign() {
        note!("Querent takes this program for an AI agent: {sign}");
    }
    connect_as_anybody().await
}

/// The same for a command that agents are meant to use.
pub async fn connect_as_anybody() -> Result<Client, Failure> {
    let connector = Connector::from_environment()?;
    let mut connected = std::pin::pin!(connector.connect(caller::kind(ClientKind::Cli)));
    let client = tokio::select! {
        client = &mut connected => client?,
        () = tokio::time::sleep(SLOW) => {
            note!("{MAY_HAVE_WINDOW}");
            connected.await?
        }
    };
    // The one on another computer is up to somebody else.
    if client.requests() < REQUESTS && !connector.foreign {
        note!(
            "Note: the running engine is older than this program. `querent stop` ends it, and the \
             next command starts the new one."
        );
    }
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

/// Opens a session. A name that is nearly right gets a hint.
pub async fn open(client: &Client, name: &str) -> Result<OpenResult, Failure> {
    let params = OpenParams {
        connection: name.to_owned(),
    };
    let error = match request::<Open>(client, params).await {
        Ok(opened) => return Ok(opened),
        Err(error) => error,
    };
    if !error.to_string().contains("there is no connection named") {
        return Err(error);
    }
    let known = client.request::<Connections>(Empty {})?.await?.connections;
    let names = known.iter().map(|info| &*info.name);
    Err(match likely_name(name, names) {
        Some(likely) => format!("{error}. Did you mean `{}`?", terminal::printable(likely)).into(),
        None => error,
    })
}

/// The key stayed closed, so the request has not been tried with any connection.
#[derive(Debug)]
pub struct KeyClosed(Failure);

impl fmt::Display for KeyClosed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for KeyClosed {}

/// The error itself, without the note that the key stayed closed.
pub fn cause(error: Failure) -> Failure {
    match error.downcast::<KeyClosed>() {
        Ok(closed) => closed.0,
        Err(error) => error,
    }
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
        && (terminal::can_ask_secret() || is_elsewhere()?)
    {
        unlock(client).await.map_err(KeyClosed)?;
        started = Instant::now();
        result = client.request::<M>(params)?.await;
    }
    Ok((result?, started.elapsed()))
}

/// Whether `QUERENT_SOCKET` names the engine. Anybody on a server can answer there in its place:
/// `ssh -R` doesn't replace a socket that somebody has put there before.
pub fn is_elsewhere() -> Result<bool, Failure> {
    Ok(paths::foreign_socket()?.is_some())
}

/// No secret goes to an engine elsewhere, whatever it says about itself.
pub fn refuse_to_unlock_elsewhere() -> Result<(), Failure> {
    if is_elsewhere()? {
        return Err(
            "run `querent unlock` on the computer where the engine runs. \
                    `QUERENT_SOCKET` leads to an engine that can be on another one, so the \
                    passphrase of your SSH key doesn't go there"
                .into(),
        );
    }
    Ok(())
}

/// Asks for the passphrase up to three times.
pub async fn unlock(client: &Client) -> Result<(), Failure> {
    refuse_to_unlock_elsewhere()?;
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
                terminal.say(&terminal::printable(&format!("{error}, try again")))?;
            }
            result => return Ok(result.map(|_| ())?),
        }
    }
}
