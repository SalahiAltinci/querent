//! Tools that let AI agents look into databases, as an MCP server. A client of the engine like
//! any other. Task 5 fills this in.

// In Cargo.toml from the start, so that Cargo.lock doesn't change in several tasks at once.
// Remove a line as soon as the crate is really used.
use querent_core as _;
use querent_protocol as _;
use rmcp as _;
use schemars as _;
use serde as _;
use serde_json as _;
use tokio as _;
