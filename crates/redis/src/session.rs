//! A session: one connection, with the state of `multi`, and what stops a command.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use querent_core::{
    Access, Cancel, DatabaseKind, Error, ErrorKind, Limits, Notice, Output, Profile, Purpose,
    Session, Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep_until, timeout},
};

use crate::{
    agents::{self, Commands, Who, upper},
    catalog, command,
    connect::{self, Connection, Target},
    error::lost,
    reply::{Shape, Table, shape},
    resp,
};

/// How long a command that was cancelled may take to end before its connection is dropped.
const GRACE: Duration = Duration::from_secs(2);
/// The longest that the catalog may take.
const CATALOG: Duration = Duration::from_secs(30);

pub struct RedisSession {
    connection: Connection,
    target: Target,
    purpose: Purpose,
    who: Who,
    commands: Commands,
    cancel: Arc<watch::Sender<bool>>,
    transaction: TransactionState,
    lost: bool,
}

impl RedisSession {
    pub async fn open(profile: &Profile, purpose: Purpose) -> Result<Self, Error> {
        let target = connect::target(profile, purpose)?;
        let mut connection = connect::connect(&target).await?;
        let who = match (purpose, profile.access) {
            (Purpose::Agent, _) => Who::Agent,
            (Purpose::User, Access::ReadOnly) => Who::ReadOnlyUser,
            (Purpose::User, Access::ReadWrite) => Who::User,
        };
        if who == Who::Agent {
            // Reading then doesn't change what the server evicts first. Not all servers or
            // logins allow this, and nothing depends on it.
            match connection.ask(&["CLIENT", "NO-TOUCH", "ON"]).await {
                Err(error) if error.kind == ErrorKind::Lost => return Err(error),
                _ => {}
            }
        }
        let commands = if who == Who::User {
            Commands::default()
        } else {
            // Before anything else: in the middle of `multi` the server would only queue the
            // question.
            Commands::load(&mut connection).await?
        };
        Ok(Self {
            connection,
            target,
            purpose,
            who,
            commands,
            cancel: Arc::new(watch::Sender::new(false)),
            transaction: TransactionState::Idle,
            lost: false,
        })
    }

    /// Notes what a command that the server has answered has done to the transaction.
    /// `refusal` is the error that it answered with.
    fn follow(&mut self, name: &str, refusal: Option<&str>) {
        self.transaction = match (name, refusal) {
            // Whatever the answer is, the server has discarded the queue.
            ("EXEC", _) | ("DISCARD", None) => TransactionState::Idle,
            ("MULTI", None) => TransactionState::Open,
            // A command that the server can't queue makes `exec` abort. These two run at once,
            // and their refusal changes nothing.
            (_, Some(message))
                if self.transaction == TransactionState::Open
                    && !message.contains("can not be nested")
                    && !message.contains("inside MULTI is not allowed") =>
            {
                TransactionState::Failed
            }
            _ => self.transaction,
        };
    }
}

/// The database that the session is in, which `select` may have changed. A server that doesn't
/// say is taken to be where the session began.
async fn current_database(connection: &mut Connection, first: u32) -> Result<u32, Error> {
    match connection.ask(&["CLIENT", "INFO"]).await {
        Ok(info) => Ok(info
            .as_str()
            .and_then(|line| line.split(' ').find_map(|part| part.strip_prefix("db=")))
            .and_then(|number| number.parse().ok())
            .unwrap_or(first)),
        Err(error) if error.kind == ErrorKind::Lost => Err(error),
        Err(_) => Ok(first),
    }
}

/// Resolves when the command shall stop, and says why.
async fn stopped(mut cancelled: watch::Receiver<bool>, deadline: Option<Instant>) -> ErrorKind {
    let cancel = async {
        // The sender lives as long as the session.
        let _ = cancelled.wait_for(|cancelled| *cancelled).await;
    };
    match deadline {
        Some(deadline) => tokio::select! {
            () = cancel => ErrorKind::Cancelled,
            () = sleep_until(deadline) => ErrorKind::Timeout,
        },
        None => {
            cancel.await;
            ErrorKind::Cancelled
        }
    }
}

/// Wakes a command that waits for data, which only another connection can do.
async fn unblock(target: &Target, id: Option<i64>) {
    let Some(id) = id else { return };
    let work = async {
        let mut other = connect::connect(target).await?;
        other
            .ask(&["CLIENT", "UNBLOCK", &id.to_string(), "ERROR"])
            .await
    };
    // If it doesn't work, the connection is dropped, which ends the wait too.
    let _ = timeout(GRACE, work).await;
}

fn stopped_error(why: ErrorKind, ran_on: bool) -> Error {
    let mut message = match why {
        ErrorKind::Timeout => "the command took too long".to_owned(),
        _ => "cancelled".to_owned(),
    };
    if ran_on {
        message += ". The command may have run, or may still run, so whether it took effect \
                    is unknown";
    }
    Error::new(why, message)
}

/// A notice on the way to a caller who may have stopped reading.
async fn notify(output: &mpsc::Sender<Output>, message: &str) {
    let notice = Notice {
        severity: "WARNING".to_owned(),
        code: None,
        message: message.to_owned(),
        detail: None,
        hint: None,
    };
    let _ = timeout(GRACE, output.send(Output::Notice(notice))).await;
}

struct Canceler(Arc<watch::Sender<bool>>);

#[async_trait]
impl Cancel for Canceler {
    async fn cancel(&self) -> Result<(), Error> {
        self.0.send_replace(true);
        Ok(())
    }
}

/// `Command 3`, or `2 commands (3, 5)`.
fn numbered(failed: &[usize]) -> String {
    const SHOWN: usize = 10;
    if let [only] = failed {
        return format!("Command {only}");
    }
    let shown = failed.iter().take(SHOWN).map(ToString::to_string);
    let shown = shown.collect::<Vec<_>>().join(", ");
    let more = if failed.len() > SHOWN { ", …" } else { "" };
    format!("{} commands ({shown}{more})", failed.len())
}

#[async_trait]
impl Session for RedisSession {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        let arguments = command::parse(statement)?;
        if arguments.is_empty() {
            return Ok(Summary::default());
        }
        if self.lost {
            return Err(lost("it is gone"));
        }
        self.cancel.send_replace(false);
        let deadline = limits.time.map(|time| Instant::now() + time);
        let cancelled = self.cancel.subscribe();
        if let Some(warning) = self.connection.warning.take() {
            let notice = Notice {
                severity: "WARNING".to_owned(),
                code: None,
                message: warning.to_owned(),
                detail: None,
                hint: None,
            };
            let _ = output.send(Output::Notice(notice)).await;
        }
        let name = upper(&arguments[0]);
        let shape = if self.transaction == TransactionState::Idle {
            shape(&arguments)
        } else {
            // Queued, or the answers of all that was queued.
            Shape::Plain
        };
        let is_exec = name == "EXEC";
        // Until the answer has been read, the connection is in the middle of it.
        self.lost = true;
        let id = self.connection.id;
        // A command that may write has taken effect once its answer comes.
        let reading = self.who != Who::User
            || !querent_sql::classify(statement, DatabaseKind::Redis).may_write();
        let sent = AtomicBool::new(false);
        let answered = AtomicBool::new(false);
        let (result, stop, gone) = {
            let connection = &mut self.connection;
            let commands = &self.commands;
            let who = self.who;
            let target = &self.target;
            let receiver = cancelled.clone();
            let exchange = async {
                agents::check(connection, commands, who, &arguments).await?;
                if *receiver.borrow() {
                    return Err(stopped_error(ErrorKind::Cancelled, false));
                }
                sent.store(true, Ordering::Relaxed);
                connection.send(&arguments).await?;
                let head = resp::head(&mut connection.stream).await?;
                answered.store(true, Ordering::Relaxed);
                let mut table = Table::new(&mut connection.stream, limits, &output, receiver);
                table.stoppable = reading;
                if is_exec {
                    if matches!(head, resp::Head::Null) {
                        return Err(Error::new(
                            ErrorKind::Statement,
                            "the transaction did nothing, because a key that it watches has \
                             changed. None of its commands ran",
                        ));
                    }
                    table.failures = Some(Default::default());
                }
                table.answer(head, shape).await?;
                if let Some((failed, first)) = table.failures.take()
                    && !failed.is_empty()
                {
                    let message = format!(
                        "{} of the transaction failed, and what the others changed stays \
                         changed. The first error: {first}",
                        numbered(&failed)
                    );
                    notify(&output, &message).await;
                }
                Ok(Summary {
                    affected: None,
                    truncated: table.truncated || !table.open,
                })
            };
            let mut exchange = std::pin::pin!(exchange);
            tokio::select! {
                biased;
                result = &mut exchange => (result, None, false),
                why = stopped(cancelled, deadline) => {
                    let mut ended = None;
                    let both = timeout(GRACE, async {
                        tokio::join!(unblock(target, id), async {
                            ended = Some((&mut exchange).await);
                        });
                    });
                    // A request to unblock that was given up halfway could still arrive and
                    // wake the next command, so then the connection has to go.
                    let gave_up = both.await.is_err();
                    match ended {
                        Some(result) => (result, Some(why), gave_up),
                        None => (Err(stopped_error(why, false)), Some(why), true),
                    }
                }
            }
        };
        let broken = result.as_ref().is_err_and(|e| e.kind == ErrorKind::Lost);
        self.lost = gone || broken;
        let answered = answered.load(Ordering::Relaxed);
        // What the driver refused itself never reached the server.
        if answered {
            self.follow(&name, result.as_ref().err().map(|e| e.message.as_str()));
        }
        let why = stop.or_else(|| self.cancel.borrow().then_some(ErrorKind::Cancelled));
        let Some(why) = why else {
            return result;
        };
        // Without an answer the command may still be on its way through the server.
        let unknown = gone && !answered && sent.load(Ordering::Relaxed) && !reading;
        match result {
            // Nothing happened: the server has woken it, or it changes nothing.
            Err(error) if error.code.as_deref() == Some("UNBLOCKED") => {
                Err(stopped_error(why, false))
            }
            Ok(summary) if reading && summary.truncated => Err(stopped_error(why, false)),
            Ok(summary) if reading => Ok(summary),
            Ok(summary) => {
                let message = "the command had run before it could be stopped, so what it has \
                               changed stays changed";
                notify(&output, message).await;
                Ok(summary)
            }
            // The answer had begun, and the rest of it is lost with the connection.
            Err(_) if gone && answered && !reading => {
                let message = "the command has run, so what it has changed stays changed, but \
                               the rest of its answer is lost";
                notify(&output, message).await;
                Ok(Summary {
                    affected: None,
                    truncated: true,
                })
            }
            Err(_) if gone => Err(stopped_error(why, unknown)),
            Err(error) => Err(error),
        }
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        Arc::new(Canceler(Arc::clone(&self.cancel)))
    }

    fn transaction(&self) -> TransactionState {
        self.transaction
    }

    fn is_lost(&self) -> bool {
        self.lost
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        if self.lost {
            return Err(lost("it is gone"));
        }
        if self.transaction != TransactionState::Idle {
            let message = "the catalog can't be read in the middle of `multi`";
            return Err(Error::new(ErrorKind::Statement, message));
        }
        self.cancel.send_replace(false);
        let deadline = Some(Instant::now() + CATALOG);
        let cancelled = self.cancel.subscribe();
        self.lost = true;
        let work = async {
            let current = current_database(&mut self.connection, self.target.database).await?;
            let agent = self.purpose == Purpose::Agent;
            catalog::load(&mut self.connection, current, agent).await
        };
        tokio::select! {
            biased;
            result = work => {
                self.lost = result.as_ref().is_err_and(|e| e.kind == ErrorKind::Lost);
                result
            }
            why = stopped(cancelled, deadline) => Err(stopped_error(why, false)),
        }
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        catalog::definition(object)
    }

    async fn close(self: Box<Self>) {
        // The server discards a `multi` when its connection goes.
    }
}
