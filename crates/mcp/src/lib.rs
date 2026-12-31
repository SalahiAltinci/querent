//! `querent mcp`: a server of the Model Context Protocol on stdin and stdout, which gives AI
//! agents tools to look into the databases, and to ask the user for a change. It is a client of the engine like any other, and all
//! rules for agents are there. Nothing here protects anything, it only explains.

pub mod change;
mod objects;
mod output;
pub mod plan;
mod problem;
mod tools;

use querent_protocol::Connector;
use rmcp::ServiceExt;

/// Serves one agent until it closes stdin.
pub async fn serve(connector: Connector) -> Result<(), String> {
    let failed = |error: String| format!("the connection to the agent broke: {error}");
    let server = tools::Tools::new(connector)
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|error| failed(error.to_string()))?;
    server
        .waiting()
        .await
        .map_err(|error| failed(error.to_string()))?;
    Ok(())
}
