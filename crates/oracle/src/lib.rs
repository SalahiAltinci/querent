//! The driver for Oracle, from version 12.1 on.
//!
//! It speaks the protocol of the server itself, so nothing of Oracle has to be installed.
//! `wire.rs` moves packets, `call.rs` writes requests and reads answers, `server.rs` holds the
//! two together, and `session.rs` is what the engine talks to.

mod buffer;
mod call;
mod capabilities;
mod catalog;
mod column;
mod connect;
mod definition;
mod error;
mod facts;
mod load;
mod login;
mod names;
mod object;
mod rights;
mod server;
mod session;
mod statement;
mod value;
mod wire;
mod words;

use async_trait::async_trait;
use querent_core::{DatabaseKind, Driver, Error, Profile, Purpose, Session};

#[doc(hidden)]
pub use facts::KNOWN_COLUMNS;

pub struct OracleDriver;

#[async_trait]
impl Driver for OracleDriver {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Oracle
    }

    fn knows_tunnels(&self) -> bool {
        true
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        let connected = connect::connect(profile, purpose).await?;
        let session = session::OracleSession::new(connected, purpose, profile.access).await?;
        Ok(Box::new(session))
    }
}
