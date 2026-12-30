//! The language server: documents, completion, marks and hover for one editor. Task 4 fills
//! this in. The rest of the engine calls it as described here.

use std::sync::Arc;

use querent_protocol::RpcError;
use serde_json::{Value, json, value::RawValue};

use crate::host::Host;

/// What the language servers of all clients have in common, such as an index of a catalog.
#[derive(Default)]
pub struct Shared {}

/// The language server of one client.
pub struct Language {
    _host: Host,
    _shared: Arc<Shared>,
}

pub type Answer = Result<Box<RawValue>, RpcError>;

impl Language {
    /// Called for `initialize`, whose parameters are given. Returns what goes into
    /// `capabilities` of the answer.
    pub fn new(host: Host, shared: Arc<Shared>, _initialize: Option<&RawValue>) -> (Self, Value) {
        let language = Self {
            _host: host,
            _shared: shared,
        };
        (language, json!({}))
    }

    /// Called in the order in which the messages arrive, and nothing else from this client is
    /// read meanwhile. So change the document here, and leave slow work to [`Host::spawn`].
    pub fn notification(&self, _method: &str, _params: Option<&RawValue>) {}

    /// Requests that the engine doesn't handle itself, `querent/attach` among them. `None`
    /// when the method is unknown.
    ///
    /// The function is called in order like [`Self::notification`], so it can take a snapshot
    /// of the document or note an attached connection. The future that it returns then runs
    /// next to everything else, and is dropped when the client cancels the request.
    pub fn request(
        &self,
        _method: &str,
        _params: Option<&RawValue>,
    ) -> Option<impl Future<Output = Answer> + Send + 'static> {
        None::<std::future::Ready<Answer>>
    }
}
