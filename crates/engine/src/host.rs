//! What the engine offers to the parts that serve one client: the databases, and a way to talk
//! to the client.

use std::sync::Arc;

use querent_core::catalog::{Catalog, ObjectPath};
use querent_protocol::{Frame, Notification, RpcError, encode, methods::ConnectionRules};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    Engine,
    catalogs::Change,
    policy::{self, Need, Role},
};

/// Cheap to clone. Every call follows the rules for this client.
#[derive(Clone)]
pub struct Host {
    pub(crate) engine: Arc<Engine>,
    pub(crate) role: Role,
    pub(crate) output: mpsc::Sender<Frame>,
    /// Everything that runs for this client. The client isn't gone before they have ended.
    pub(crate) tasks: TaskTracker,
    /// Fires when the client goes away.
    pub(crate) gone: CancellationToken,
}

#[allow(dead_code, reason = "the language server of task 4 uses the rest")]
impl Host {
    /// Kind and rules of a connection. Reads its file every time.
    pub async fn rules(&self, connection: &str) -> Result<ConnectionRules, RpcError> {
        let profile = self.engine.profile(connection).await?;
        policy::check_connection(self.role, connection, &profile, Need::Name)?;
        Ok(rules(&profile))
    }

    /// The catalog that the engine remembers, or a fresh one. Everybody shares the same value,
    /// so `Arc::ptr_eq` tells whether it is still the one from the last time.
    pub async fn catalog(&self, connection: &str, refresh: bool) -> Result<Arc<Catalog>, RpcError> {
        let profile = self.engine.profile(connection).await?;
        policy::check_connection(self.role, connection, &profile, Need::Schema)?;
        let purpose = self.role.purpose();
        self.engine
            .catalog(connection, profile, purpose, refresh)
            .await
    }

    pub async fn definition(
        &self,
        connection: &str,
        object: ObjectPath,
    ) -> Result<String, RpcError> {
        let profile = self.engine.profile(connection).await?;
        policy::check_connection(self.role, connection, &profile, Need::Schema)?;
        let purpose = self.role.purpose();
        self.engine
            .definition(connection, profile, purpose, object)
            .await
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
            let _ = self.output.send(frame).await;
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
