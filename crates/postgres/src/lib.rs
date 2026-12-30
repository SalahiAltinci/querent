//! The PostgreSQL driver. Task 3 fills this in.

// In Cargo.toml from the start, so that Cargo.lock doesn't change in several tasks at once.
// Remove a line as soon as the crate is really used.
use async_trait as _;
use futures_util as _;
use querent_core as _;
use rustls as _;
use rustls_native_certs as _;
use tokio as _;
use tokio_postgres as _;
use tokio_rustls as _;
use tracing as _;
