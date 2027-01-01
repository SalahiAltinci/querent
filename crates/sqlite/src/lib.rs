//! The SQLite driver. The library is built in, and each session has a thread of its own,
//! because every call into SQLite blocks.

mod catalog;
mod connect;
mod ddl;
mod error;
mod facts;
mod load;
mod run;
mod session;
mod text;

use async_trait::async_trait;
use querent_core::{DatabaseKind, Driver, Error, Profile, Purpose, Session};

#[doc(hidden)]
pub use facts::KNOWN_COLUMNS;

pub struct SqliteDriver;

#[async_trait]
impl Driver for SqliteDriver {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Sqlite
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        Ok(Box::new(
            session::SqliteSession::open(profile, purpose).await?,
        ))
    }
}
