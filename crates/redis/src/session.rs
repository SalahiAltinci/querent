//! A session: one connection, with the state of `multi`, and what stops a command.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use querent_core::{
    Access, Cancel, Error, ErrorKind, Limits, Notice, Output, Profile, Purpose, Session, Summary,
    TransactionState,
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

    /// Notes what a command has done to the transaction.
    fn follow(&mut self, name: &str, failed: bool) {
        match name {
            "EXEC" | "DISCARD" => self.transaction = TransactionState::Idle,
            "MULTI" if !failed => self.transaction = TransactionState::Open,
            "MULTI" | "WATCH" => {}
            _ if failed && self.transaction == TransactionState::Open => {
                self.transaction = TransactionState::Failed;
            }
            _ => {}
        }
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
        message += ". The server may still carry it out, so whether it took effect is unknown";
    }
    Error::new(why, message)
}

struct Canceler(Arc<watch::Sender<bool>>);

#[async_trait]
impl Cancel for Canceler {
    async fn cancel(&self) -> Result<(), Error> {
        self.0.send_replace(true);
        Ok(())
    }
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
        // Until the answer has been read, the connection is in the middle of it.
        self.lost = true;
        let id = self.connection.id;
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
                connection.send(&arguments).await?;
                let head = resp::head(&mut connection.stream).await?;
                let mut table = Table::new(&mut connection.stream, limits, &output, receiver);
                table.answer(head, shape).await?;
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
                    let ended = timeout(GRACE, async {
                        tokio::join!(unblock(target, id), &mut exchange).1
                    });
                    match ended.await {
                        Ok(result) => (result, Some(why), false),
                        Err(_) => (Err(stopped_error(why, true)), Some(why), true),
                    }
                }
            }
        };
        let broken = result.as_ref().is_err_and(|e| e.kind == ErrorKind::Lost);
        self.lost = gone || broken;
        let failed = result.is_err();
        self.follow(&name, failed);
        // Rows that were left out because of a cancel must not pass for the whole answer, also
        // when the rest was read before anybody noticed.
        let cut = *self.cancel.borrow() && result.as_ref().is_ok_and(|s| s.truncated);
        match (result, stop) {
            (Ok(_), _) if cut => Err(stopped_error(ErrorKind::Cancelled, false)),
            (Err(error), Some(why)) if error.code.as_deref() == Some("UNBLOCKED") => {
                Err(stopped_error(why, false))
            }
            (Ok(summary), Some(why)) if summary.truncated => Err(stopped_error(why, false)),
            (result, _) => result,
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
        let work = catalog::load(
            &mut self.connection,
            self.target.database,
            self.purpose == Purpose::Agent,
        );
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
