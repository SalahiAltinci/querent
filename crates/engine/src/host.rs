//! What the engine offers to the parts that serve one client: the databases, and a way to talk
//! to the client.

use std::sync::Arc;

use querent_core::catalog::{Catalog, ObjectPath};
use querent_protocol::{
    Notification, RpcError, encode,
    methods::{ConnectionRules, ProfileVersion},
};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    Engine,
    catalogs::Change,
    client::Outgoing,
    policy::{Need, Role},
};

/// Cheap to clone. Every call follows the rules for this client.
#[derive(Clone)]
pub struct Host {
    pub(crate) engine: Arc<Engine>,
    pub(crate) role: Role,
    pub(crate) output: mpsc::Sender<Outgoing>,
    /// Everything that runs for this client. The client isn't gone before they have ended.
    pub(crate) tasks: TaskTracker,
    /// Fires when the client goes away.
    pub(crate) gone: CancellationToken,
}

impl Host {
    /// Kind and rules of a connection. Reads its file every time.
    pub async fn rules(&self, connection: &str) -> Result<ConnectionRules, RpcError> {
        let profile = self
            .engine
            .profile(self.role, connection, Need::Name)
            .await?;
        Ok(rules(&profile))
    }

    /// The catalog that the engine remembers, or a fresh one. Everybody shares the same value,
    /// so `Arc::ptr_eq` tells whether it is still the one from the last time.
    pub async fn catalog(&self, connection: &str, refresh: bool) -> Result<Arc<Catalog>, RpcError> {
        let profile = self
            .engine
            .profile(self.role, connection, Need::Schema)
            .await?;
        let purpose = self.role.purpose();
        self.engine
            .catalog(connection, profile, purpose, refresh)
            .await
    }

    /// The catalog that belongs to a session of this version, if there is one.
    pub async fn catalog_for(
        &self,
        connection: &str,
        version: ProfileVersion,
    ) -> Option<Arc<Catalog>> {
        let engine = &self.engine;
        let profile = engine.profile(self.role, connection, Need::Schema);
        let profile = profile.await.ok()?;
        if engine.catalogs.version(&profile) != version {
            return None;
        }
        let catalog = engine.catalog(connection, profile, self.role.purpose(), false);
        catalog.await.ok()
    }

    pub async fn definition(
        &self,
        connection: &str,
        object: ObjectPath,
    ) -> Result<String, RpcError> {
        let profile = self
            .engine
            .profile(self.role, connection, Need::Schema)
            .await?;
        let purpose = self.role.purpose();
        self.engine
            .definition(connection, profile, purpose, object)
            .await
    }

    /// The definition as it was the last time, if nothing has changed in the database since. Asks
    /// the database nothing.
    pub async fn kept_definition(&self, connection: &str, object: &ObjectPath) -> Option<String> {
        let profile = self
            .engine
            .profile(self.role, connection, Need::Schema)
            .await
            .ok()?;
        let purpose = self.role.purpose();
        let catalogs = &self.engine.catalogs;
        catalogs.kept_definition(connection, &profile, purpose, object)
    }

    /// Tells when a catalog should be asked for again.
    pub fn changes(&self) -> broadcast::Receiver<Change> {
        self.engine.catalogs.changes()
    }

    /// Sends a notification such as `textDocument/publishDiagnostics`. Waits while the client
    /// is slow to read, so notifications sent one after the other arrive in that order.
    pub async fn notify(&self, method: &str, params: impl Serialize) {
        if let Ok(frame) = encode(&Notification::new(method, params)) {
            // An error means that the client is gone.
            let _ = self.output.send(Outgoing::notification(frame)).await;
        }
    }

    /// Runs something in the background until it ends or the client goes away.
    pub fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        let gone = self.gone.clone();
        self.tasks.spawn(gone.run_until_cancelled_owned(work));
    }
}

pub fn rules(profile: &querent_core::Profile) -> ConnectionRules {
    ConnectionRules {
        kind: profile.kind,
        access: profile.access,
        agents: profile.agents,
        production: profile.production,
    }
}
