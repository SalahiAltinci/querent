//! What every database driver implements. The numbered rules under "Drivers" in
//! `docs/design.md` belong to these traits.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{
    Column, Converted, DatabaseKind, Error, ErrorKind, LoadError, LoadRow, LoadTarget, Profile,
    Row,
    catalog::{Catalog, ObjectPath},
    facts::{Facts, MissingRight, ObjectName, Question},
};

#[async_trait]
pub trait Driver: Send + Sync {
    fn kind(&self) -> DatabaseKind;

    /// Whether the driver connects to `profile.tunnel_socket` when there is one. The engine gives
    /// it no profile with `ssh` otherwise: it would connect to `host` from here, and send the
    /// password to whoever answers.
    fn knows_tunnels(&self) -> bool {
        false
    }

    /// Opens a connection, or gives up within 15 seconds or so. The caller may drop the future
    /// at any time.
    ///
    /// A session for [`Purpose::Agent`] signs in with `profile.agent_login` when there is one.
    /// It is read-only, and so is any session when `profile.access` says so.
    async fn connect(&self, profile: &Profile, purpose: Purpose)
    -> Result<Box<dyn Session>, Error>;
}

/// One connection to a database.
#[async_trait]
pub trait Session: Send {
    /// Runs one statement, which may end with a semicolon, and sends its output in batches:
    /// first the columns, if the statement returns rows, then the rows. Notices come whenever
    /// they come. A batch should stay below about 1,000 rows and 1 MB.
    ///
    /// When the receiver is closed, the caller has enough. This counts as reaching
    /// `limits.rows`: cancel the statement, or let it finish if `limits.may_write`.
    ///
    /// The engine normally waits for the end, also after cancelling. If it drops the future
    /// all the same, it drops the session right after.
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error>;

    /// Stops the running statement from another task.
    fn canceler(&self) -> Arc<dyn Cancel>;

    fn transaction(&self) -> TransactionState;

    /// True once the connection is unusable. The engine asks after every call and then drops
    /// the session.
    fn is_lost(&self) -> bool;

    /// Whether a statement that creates, changes or drops objects can fail and leave a part of its
    /// work behind, also after a rollback. Only a database that certainly undoes all of it says no.
    fn keeps_failed_schema_changes(&self) -> bool {
        true
    }

    /// The schema of tables that a statement names without one. Only for a database that doesn't
    /// tell which table a column comes from, see [`Column::source`](crate::Column).
    fn current_schema(&self) -> Option<String> {
        None
    }

    /// A condition that finds the row which the last `insert` has written, for a database that has
    /// no other way to tell its key.
    fn last_row(&self) -> Option<String> {
        None
    }

    /// Whether the server itself refuses every change in this session, also one that a function
    /// makes in a transaction of its own. Rows are counted only then.
    fn refuses_writes(&self) -> bool {
        false
    }

    /// What these names stand for right now, see [`Facts`]. It runs nothing that somebody has
    /// defined, and works within a transaction that is open.
    async fn facts(&mut self, question: &Question) -> Result<Facts, Error> {
        Ok(Facts::unknown(question))
    }

    /// The right without which [`Self::facts`] says of every table that it isn't simple.
    async fn missing_right(&mut self) -> Result<Option<MissingRight>, Error> {
        Ok(None)
    }

    /// Keeps others from giving these tables a trigger, a rule or the like until the transaction
    /// ends, for a database that can do that.
    async fn hold(&mut self, _tables: &[ObjectName]) -> Result<(), Error> {
        Ok(())
    }

    async fn catalog(&mut self) -> Result<Catalog, Error>;

    /// SQL that would create the object again.
    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error>;

    /// Changes the settings of the session for the way between a table and a file, for good. From
    /// then on `run` writes each value so that `load` can make the same value of it, whatever the
    /// settings were: dates in the ISO form, and numbers with all their digits. A text that isn't
    /// valid makes the statement fail, instead of a warning.
    async fn for_files(&mut self) -> Result<(), Error> {
        Ok(())
    }

    /// Writes rows into a table, in the transaction that is open and after `for_files`. Returns how
    /// many the database has taken, which can be fewer when a trigger refuses some. A value that
    /// the database would change on its way is an error wherever the database tells.
    async fn load(&mut self, target: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError> {
        let _ = (target, rows);
        let message = "Querent can't import rows into this kind of database";
        Err(Error::new(ErrorKind::Unsupported, message).into())
    }

    /// Everything about the columns of a table that has a say in what becomes of a value, as a text
    /// that is only good for comparing. It is empty when nobody can tell. With `lock`, nobody can
    /// change the table from here to the end of the transaction, and the text is from after that.
    async fn structure(&mut self, target: &LoadTarget, lock: bool) -> Result<String, Error> {
        let _ = (target, lock);
        Ok(String::new())
    }

    /// Lets the database convert values to the types of their columns, after `for_files` and outside
    /// of a transaction. Nobody has agreed to a change yet, so nothing in the database may become
    /// another one, whatever the types run. Rows with nothing but nulls ask whether it works at
    /// all. `exists` tells whether the table is there already. An empty place is a value that
    /// nobody asked for or that this database can't tell.
    async fn convert(
        &mut self,
        target: &LoadTarget,
        exists: bool,
        rows: &[LoadRow],
    ) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
        let _ = (target, exists, rows);
        let message = "this database doesn't tell what it makes of a value";
        Err(Error::new(ErrorKind::Unsupported, message).into())
    }

    /// Rolls back an open transaction and disconnects. The engine waits a few seconds at most,
    /// so dropping a session must have the same effect in the end.
    async fn close(self: Box<Self>);
}

#[async_trait]
pub trait Cancel: Send + Sync {
    /// Asks the database to stop what the session is running, and returns when the request is
    /// on its way. `run`, `load`, `catalog` or `definition` then ends with
    /// [`ErrorKind::Cancelled`], unless it was faster.
    ///
    /// The request can come too early, before the statement has reached the database. The
    /// engine therefore repeats it until the call ends. It never starts another call on the
    /// session before `cancel` has returned.
    ///
    /// [`ErrorKind::Cancelled`]: crate::ErrorKind::Cancelled
    async fn cancel(&self) -> Result<(), Error>;
}

/// Whom a session is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Purpose {
    User,
    /// The database itself has to prevent writes: every statement runs in a read-only
    /// transaction that is rolled back.
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Stop after this many rows.
    pub rows: usize,
    /// Cut longer values, see [`Cell::text`](crate::Cell::text). In characters.
    pub cell: usize,
    /// The driver ends a statement that takes longer with [`ErrorKind::Timeout`], best through
    /// the database's own setting.
    ///
    /// [`ErrorKind::Timeout`]: crate::ErrorKind::Timeout
    pub time: Option<Duration>,
    /// At the limit, let the statement finish and drop the extra rows, because cancelling
    /// would undo what it writes. When false, cancel the rest. It says nothing about whether
    /// the session is allowed to write.
    pub may_write: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rows: 5_000,
            cell: 10_000,
            time: None,
            // Taking a write for a read loses data, the opposite only takes longer.
            may_write: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Sent once by a statement that has a result, before the rows, also when there are none.
    Columns(Vec<Column>),
    Rows(Vec<Row>),
    Notice(Notice),
}

/// A message from the database that is not an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    /// As the database spells it, for example `NOTICE` or `WARNING`.
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// How a statement ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// Rows inserted, changed or deleted. `None` for statements that don't change rows.
    pub affected: Option<u64>,
    /// The statement had more rows than were sent.
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransactionState {
    #[default]
    Idle,
    Open,
    /// A statement failed, and the database accepts nothing but a rollback.
    Failed,
}
