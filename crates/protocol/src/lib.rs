//! What the engine and its clients say to each other: JSON-RPC 2.0 with the framing of the
//! Language Server Protocol, over a Unix socket. "Protocol" in `docs/design.md` describes it.

mod client;
mod connect;
mod frame;
mod message;
pub mod methods;

pub use client::{Client, ClientError, Pending};
pub use connect::{
    ConnectError, Connector, MAX_SOCKET_PATH, SOCKET_NAME, START_TIMEOUT, check_socket_path,
};
pub use frame::{Frame, FrameError, FrameReader, MAX_MESSAGE, encode};
pub use message::{Incoming, Notification, Request, RequestId, Response, RpcError, code};
pub use methods::{ClientKind, Method};

/// Raised when an old client and a new engine would misunderstand each other.
pub const PROTOCOL: u32 = 1;

/// Grows with every request or field that is new, so that a client can tell an older engine of the
/// same version from its own. The Neovim plugin compares it with the number it was written for.
pub const REQUESTS: u32 = 10;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
