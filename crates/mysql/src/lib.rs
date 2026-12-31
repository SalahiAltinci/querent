//! The driver for MySQL 8 and MariaDB.
//!
//! It speaks the protocol itself. The libraries that do it for Rust tell the server that a text
//! may hold several statements and that it may ask for files of this computer, and neither can
//! be turned off.

mod catalog;
mod connect;
mod definition;
mod error;
mod grants;
mod session;
mod statement;
// The meaning of the TLS modes is the same for every database, so this is the PostgreSQL
// driver's file. It belongs in a shared crate.
#[path = "../../postgres/src/tls.rs"]
#[allow(dead_code, reason = "PostgreSQL also needs a hash of the certificate")]
mod tls;
mod value;
mod wire;
mod words;

use async_trait::async_trait;
use querent_core::{DatabaseKind, Driver, Error, Profile, Purpose, Session};

use crate::session::MysqlSession;

pub struct MysqlDriver;

#[async_trait]
impl Driver for MysqlDriver {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Mysql
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        let (wire, canceler) = connect::connect(profile, purpose).await?;
        let session = MysqlSession::new(wire, canceler, purpose, profile.access).await?;
        Ok(Box::new(session))
    }
}
