//! The driver for MySQL 8 and MariaDB.
//!
//! It speaks the protocol itself. The libraries that do it for Rust tell the server that a text
//! may hold several statements and that it may ask for files of this computer, and neither can
//! be turned off.

mod catalog;
mod connect;
mod definition;
mod error;
mod facts;
mod grants;
mod load;
mod session;
mod statement;
mod value;
mod wire;
mod words;

use async_trait::async_trait;
use querent_core::{DatabaseKind, Driver, Error, Profile, Purpose, Session};

use crate::session::MysqlSession;

#[doc(hidden)]
pub use facts::KNOWN_COLUMNS;

pub struct MysqlDriver;

#[async_trait]
impl Driver for MysqlDriver {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Mysql
    }

    fn knows_tunnels(&self) -> bool {
        true
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        let session = async {
            let (wire, canceler) = connect::connect(profile, purpose).await?;
            MysqlSession::new(wire, canceler, purpose, profile.access).await
        }
        .await
        .map_err(error::while_connecting)?;
        Ok(Box::new(session))
    }
}
