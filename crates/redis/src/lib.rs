//! The Redis driver. It speaks the protocol itself, so that it can limit what it keeps of an
//! answer, however large that is.

mod agents;
mod catalog;
mod command;
mod connect;
mod error;
mod reply;
mod resp;
mod session;

use async_trait::async_trait;
use querent_core::{DatabaseKind, Driver, Error, Profile, Purpose, Session};

pub struct RedisDriver;

#[async_trait]
impl Driver for RedisDriver {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Redis
    }

    fn knows_tunnels(&self) -> bool {
        true
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        Ok(Box::new(
            session::RedisSession::open(profile, purpose).await?,
        ))
    }
}
