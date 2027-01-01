//! The PostgreSQL driver, for version 13 and later.

mod catalog;
mod connect;
mod definition;
mod error;
mod facts;
mod load;
mod names;
mod session;
mod statement;
mod wire;
mod words;

use async_trait::async_trait;
use querent_core::{DatabaseKind, Driver, Error, Profile, Purpose, Session};

use crate::session::PostgresSession;

#[doc(hidden)]
pub use facts::KNOWN_COLUMNS;

pub struct PostgresDriver;

#[async_trait]
impl Driver for PostgresDriver {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Postgres
    }

    fn knows_tunnels(&self) -> bool {
        true
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        let (wire, canceler) = connect::connect(profile, purpose).await?;
        let session = PostgresSession::new(wire, canceler, purpose, profile.access);
        Ok(Box::new(session))
    }
}
