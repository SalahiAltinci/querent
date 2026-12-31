//! The envelopes of JSON-RPC 2.0.

use std::{borrow::Cow, fmt};

use querent_core::{Error, Notice};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};

/// Numbers for [`RpcError::code`].
pub mod code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// Not for a cancelled statement, which ends with an error from the database.
    pub const CANCELLED: i64 = -32800;

    /// The error of the database is in `data`.
    pub const DATABASE: i64 = -32001;
    /// The SSH key needs its passphrase first.
    pub const LOCKED: i64 = -32002;
    /// A rule of the profile forbids it.
    pub const REFUSED: i64 = -32003;
    /// The user has to confirm the statement, then `confirmed` lets it through.
    pub const NEEDS_CONFIRMATION: i64 = -32004;
    /// No such connection, session or result.
    pub const NOT_FOUND: i64 = -32005;
    /// The session belongs to another connection, or to one as it was before somebody has changed
    /// it. Nothing has run.
    pub const OUTDATED: i64 = -32006;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// The error that a driver reported, if this is one.
    pub fn database_error(&self) -> Option<Error> {
        (self.code == code::DATABASE)
            .then(|| serde_json::from_value(self.data.clone()?).ok())
            .flatten()
    }

    /// What the database said before the statement failed.
    pub fn notices(&self) -> Vec<Notice> {
        self.data
            .as_ref()
            .and_then(|data| serde_json::from_value(data.get("notices")?.clone()).ok())
            .unwrap_or_default()
    }
}

impl From<Error> for RpcError {
    fn from(error: Error) -> Self {
        Self {
            code: code::DATABASE,
            data: serde_json::to_value(&error).ok(),
            message: error.message,
        }
    }
}

/// Any message, as it arrives. With `method` and `id` it is a request, with only `method` a
/// notification, otherwise a response. The parameters stay unread, because only the receiver
/// of a method knows their type, and because a passphrase should not be copied around.
#[derive(Deserialize)]
pub struct Incoming<'a> {
    #[serde(default)]
    pub id: Option<RequestId>,
    #[serde(borrow, default)]
    pub method: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    pub params: Option<&'a RawValue>,
    #[serde(borrow, default)]
    pub result: Option<&'a RawValue>,
    #[serde(default)]
    pub error: Option<RpcError>,
}

/// Without the parameters and the result, which can contain the passphrase or rows.
impl fmt::Debug for Incoming<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Incoming")
            .field("id", &self.id)
            .field("method", &self.method)
            .field("error", &self.error.as_ref().map(|error| error.code))
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize)]
pub struct Request<'a, P> {
    jsonrpc: &'static str,
    id: RequestId,
    method: &'a str,
    params: P,
}

impl<'a, P: Serialize> Request<'a, P> {
    pub fn new(id: RequestId, method: &'a str, params: P) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            method,
            params,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Notification<'a, P> {
    jsonrpc: &'static str,
    method: &'a str,
    params: P,
}

impl<'a, P: Serialize> Notification<'a, P> {
    pub fn new(method: &'a str, params: P) -> Self {
        Self {
            jsonrpc: "2.0",
            method,
            params,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Response<R> {
    jsonrpc: &'static str,
    /// `None` when the request couldn't be read far enough to know.
    id: Option<RequestId>,
    #[serde(flatten)]
    outcome: Outcome<R>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Outcome<R> {
    Result(R),
    Error(RpcError),
}

impl<R: Serialize> Response<R> {
    pub fn new(id: Option<RequestId>, outcome: Result<R, RpcError>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            outcome: match outcome {
                Ok(result) => Outcome::Result(result),
                Err(error) => Outcome::Error(error),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use querent_core::ErrorKind;

    use super::*;

    #[test]
    fn envelopes_look_like_json_rpc() {
        let id = || RequestId::Number(1);
        let request = serde_json::to_string(&Request::new(id(), "a/b", [1])).unwrap();
        assert_eq!(
            request,
            r#"{"jsonrpc":"2.0","id":1,"method":"a/b","params":[1]}"#
        );
        let response = serde_json::to_string(&Response::new(Some(id()), Ok(Value::Null))).unwrap();
        assert_eq!(response, r#"{"jsonrpc":"2.0","id":1,"result":null}"#);
        let error = Err::<(), _>(RpcError::new(code::PARSE_ERROR, "no"));
        let response = serde_json::to_string(&Response::new(None, error)).unwrap();
        assert_eq!(
            response,
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"no"}}"#
        );
    }

    #[test]
    fn printing_a_message_hides_its_content() {
        let text = r#"{"id":1,"method":"querent/unlock","params":{"passphrase":"hunter2"},
            "result":"hunter3","error":{"code":1,"message":"hunter4"}}"#;
        let message: Incoming = serde_json::from_str(text).unwrap();
        let printed = format!("{message:?} {message:#?}");
        assert!(printed.contains("querent/unlock"), "{printed}");
        assert!(!printed.contains("hunter"), "{printed}");
    }

    #[test]
    fn a_method_may_be_written_with_escapes() {
        let message: Incoming =
            serde_json::from_str(r#"{"id":"x","method":"querent\/run"}"#).unwrap();
        assert_eq!(message.method.unwrap(), "querent/run");
        assert_eq!(message.id, Some(RequestId::Text("x".to_owned())));
    }

    #[test]
    fn a_database_error_survives_the_trip() {
        let error = Error::new(ErrorKind::Statement, "no table")
            .code("42P01")
            .position(3);
        let rpc = RpcError::from(error.clone());
        assert_eq!(rpc.code, code::DATABASE);
        assert_eq!(rpc.database_error(), Some(error));
    }
}
