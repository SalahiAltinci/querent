//! The client side of a connection to the engine.

use std::{
    collections::HashMap,
    marker::PhantomData,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
    task::{Context, Poll, ready},
};

use serde::Serialize;
use serde_json::{json, value::RawValue};
use tokio::{
    io::AsyncWriteExt,
    net::{UnixStream, unix::OwnedReadHalf},
    sync::{broadcast, mpsc, oneshot, watch},
    task::AbortHandle,
};

use crate::{
    ClientKind, Frame, FrameError, FrameReader, Incoming, Method, Notification, PROTOCOL, Request,
    RequestId, Response, RpcError, VERSION, code, encode, methods::InitializationOptions,
};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The engine answered with an error.
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error("the engine closed the connection")]
    Closed,
    #[error("the engine sent something that this version doesn't understand: {0}")]
    Unexpected(#[from] serde_json::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

type Answer = Result<Box<RawValue>, RpcError>;

/// A connection that has been initialized. Dropping it closes the connection, which makes the
/// engine end its sessions.
pub struct Client {
    shared: Arc<Shared>,
    next_id: AtomicI64,
    closed: watch::Receiver<bool>,
    /// What the engine has said about itself, see `Client::requests`.
    requests: u32,
    /// Of the engine, by their names.
    notifications: broadcast::Sender<String>,
    tasks: [AbortHandle; 2],
}

struct Shared {
    /// To the task that writes, so that a request that is dropped half-way can't leave half a
    /// message behind. Only a few small messages wait here, one per request.
    output: mpsc::UnboundedSender<Frame>,
    /// `None` once the connection is closed.
    waiting: Mutex<Option<HashMap<i64, oneshot::Sender<Answer>>>>,
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Option<HashMap<i64, oneshot::Sender<Answer>>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, message: &impl Serialize) -> Result<(), ClientError> {
        let frame = encode(message)?;
        self.output.send(frame).map_err(|_| ClientError::Closed)
    }
}

impl Client {
    /// Says hello to an engine. Must be called within a tokio runtime.
    pub async fn initialize(stream: UnixStream, kind: ClientKind) -> Result<Self, ClientError> {
        let options = InitializationOptions {
            client: kind,
            ..InitializationOptions::default()
        };
        Self::introduce(stream, options).await
    }

    /// The same, with more to say. The version of the protocol is added here.
    pub async fn introduce(
        stream: UnixStream,
        options: InitializationOptions,
    ) -> Result<Self, ClientError> {
        let options = InitializationOptions {
            protocol: Some(PROTOCOL),
            ..options
        };
        let mut client = Self::raw(stream);
        let hello = client
            .send::<()>(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": null,
                    "capabilities": {},
                    "clientInfo": {"name": "querent", "version": VERSION},
                    "initializationOptions": options,
                }),
            )?
            .answer()
            .await?;
        let hello: serde_json::Value = serde_json::from_str(hello.get())?;
        let requests = hello["experimental"]["querent"]["requests"].as_u64();
        client.requests = requests.and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
        client.notify("initialized", json!({}))?;
        Ok(client)
    }

    /// Without `initialize`. The engine then accepts nothing but `querent/shutdown`.
    pub fn raw(stream: UnixStream) -> Self {
        let (input, mut output) = stream.into_split();
        let (sender, mut frames) = mpsc::unbounded_channel::<Frame>();
        let (closed_sender, closed) = watch::channel(false);
        let shared = Arc::new(Shared {
            output: sender,
            waiting: Mutex::new(Some(HashMap::new())),
        });
        let write = tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                if output.write_all(&frame).await.is_err() {
                    break;
                }
            }
        });
        // Whoever is this far behind learns that something was missed, which says the same.
        let (notifications, _) = broadcast::channel(16);
        let read = tokio::spawn({
            let shared = Arc::clone(&shared);
            let notifications = notifications.clone();
            async move {
                read(input, &shared, &notifications).await;
                // Wakes everybody who still waits for an answer.
                *shared.waiting() = None;
                // Nobody listens when the client is already gone.
                let _ = closed_sender.send(true);
            }
        });
        Self {
            shared,
            next_id: AtomicI64::new(1),
            closed,
            requests: 0,
            notifications,
            tasks: [write.abort_handle(), read.abort_handle()],
        }
    }

    /// Sends a request. Its answer is [`Pending::await`]ed; dropping it before that cancels
    /// the request in the engine.
    ///
    /// [`Pending::await`]: Pending
    pub fn request<M: Method>(&self, params: M::Params) -> Result<Pending<M>, ClientError> {
        self.send(M::NAME, params)
    }

    pub fn notify(&self, method: &str, params: impl Serialize) -> Result<(), ClientError> {
        self.shared.send(&Notification::new(method, params))
    }

    /// [`REQUESTS`](crate::REQUESTS) of the engine. A smaller number than the own one means that it is
    /// older than this program and lacks something. 0 when it is too old to say.
    pub fn requests(&self) -> u32 {
        self.requests
    }

    /// The names of the notifications that arrive from now on. What they carry is left out: the
    /// ones for this client only say that it should ask again.
    pub fn notifications(&self) -> broadcast::Receiver<String> {
        self.notifications.subscribe()
    }

    /// Returns when the engine has closed the connection.
    pub async fn closed(&self) {
        // An error means that the reading task is gone, which is the same.
        let _ = self.closed.clone().wait_for(|closed| *closed).await;
    }

    fn send<M>(&self, method: &str, params: impl Serialize) -> Result<Pending<M>, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, answer) = oneshot::channel();
        match &mut *self.shared.waiting() {
            Some(waiting) => waiting.insert(id, sender),
            None => return Err(ClientError::Closed),
        };
        let pending = Pending {
            id,
            shared: Arc::clone(&self.shared),
            answer,
            method: PhantomData,
        };
        self.shared
            .send(&Request::new(RequestId::Number(id), method, params))?;
        Ok(pending)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        // The task that reads would do this at its end, but it has none now.
        *self.shared.waiting() = None;
    }
}

async fn read(input: OwnedReadHalf, shared: &Shared, notifications: &broadcast::Sender<String>) {
    let mut frames = FrameReader::new(input);
    while let Ok(Some(frame)) = frames.next().await {
        let Ok(message) = serde_json::from_slice::<Incoming>(&frame) else {
            break;
        };
        match (message.method, message.id) {
            // The engine may ask things that only an editor can answer. Staying silent would
            // make it wait forever.
            (Some(method), Some(id)) => {
                let error = RpcError::new(
                    code::METHOD_NOT_FOUND,
                    format!("this client doesn't know `{method}`"),
                );
                if shared
                    .send(&Response::<()>::new(Some(id), Err(error)))
                    .is_err()
                {
                    break;
                }
            }
            (Some(method), None) => {
                // It is fine when nobody listens.
                let _ = notifications.send(method.into_owned());
            }
            (None, Some(RequestId::Number(id))) => {
                let sender = shared
                    .waiting()
                    .as_mut()
                    .and_then(|waiting| waiting.remove(&id));
                if let Some(sender) = sender {
                    let answer = match message.error {
                        Some(error) => Err(error),
                        None => Ok(message
                            .result
                            .map_or_else(|| RawValue::NULL.to_owned(), ToOwned::to_owned)),
                    };
                    // Nobody waits for the answer to a cancelled request.
                    let _ = sender.send(answer);
                }
            }
            // An error without an id: the engine couldn't read what this client sent.
            (None, _) => break,
        }
    }
}

/// A request that is on its way. It ends with [`ClientError::Closed`] when the client is
/// dropped before the answer is there.
#[must_use = "dropping it cancels the request"]
pub struct Pending<M> {
    id: i64,
    shared: Arc<Shared>,
    answer: oneshot::Receiver<Answer>,
    method: PhantomData<fn() -> M>,
}

impl<M> Pending<M> {
    /// Asks the engine to stop. The answer still comes: the result when the request was
    /// faster, a database error of the kind `Cancelled` for `querent/run`, and an error with
    /// [`code::CANCELLED`] for anything else.
    pub fn cancel(&self) {
        // Without a connection there is nothing left to cancel.
        let _ = self.shared.send(&Notification::new(
            "$/cancelRequest",
            json!({"id": self.id}),
        ));
    }

    fn poll_answer(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Box<RawValue>, ClientError>> {
        let answer = ready!(Pin::new(&mut self.answer).poll(context));
        Poll::Ready(match answer {
            Ok(answer) => answer.map_err(ClientError::Rpc),
            Err(_) => Err(ClientError::Closed),
        })
    }

    async fn answer(mut self) -> Result<Box<RawValue>, ClientError> {
        std::future::poll_fn(|context| self.poll_answer(context)).await
    }
}

impl<M: Method> Future for Pending<M> {
    type Output = Result<M::Result, ClientError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let answer = ready!(self.poll_answer(context))?;
        Poll::Ready(Ok(serde_json::from_str(answer.get())?))
    }
}

impl<M> Drop for Pending<M> {
    fn drop(&mut self) {
        let unanswered = self
            .shared
            .waiting()
            .as_mut()
            .is_some_and(|waiting| waiting.remove(&self.id).is_some());
        if unanswered {
            self.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;
    use crate::methods::{Empty, Status};

    #[tokio::test]
    async fn a_request_ends_with_its_client() {
        // The other side never answers and never hangs up.
        let (stream, _other) = UnixStream::pair().unwrap();
        let client = Client::raw(stream);
        let pending = client.request::<Status>(Empty {}).unwrap();
        drop(client);
        let answer = timeout(Duration::from_secs(30), pending).await.unwrap();
        assert!(matches!(answer, Err(ClientError::Closed)), "{answer:?}");
    }
}
