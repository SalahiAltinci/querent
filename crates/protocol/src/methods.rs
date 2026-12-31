//! The requests that the engine knows, with the types of their parameters and results.

use std::{collections::BTreeMap, path::PathBuf};

use querent_core::{
    Access, AgentAccess, Column, DatabaseKind, Notice, Row, Secret, StatementClass,
    TransactionState,
    catalog::{Catalog, ObjectPath},
    serialize_exposed,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Ties the name of a request to its types: `client.request::<Run>(RunParams { .. })`.
pub trait Method {
    const NAME: &'static str;
    type Params: Serialize + DeserializeOwned + Send;
    type Result: Serialize + DeserializeOwned + Send;
}

macro_rules! methods {
    ($($(#[$doc:meta])* $method:ident = $name:literal, $params:ty => $result:ty;)*) => {$(
        $(#[$doc])*
        pub enum $method {}

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = $params;
            type Result = $result;
        }
    )*};
}

methods! {
    Status = "querent/status", Empty => StatusResult;
    Unlock = "querent/unlock", UnlockParams => Empty;
    Connections = "querent/connections", Empty => ConnectionsResult;
    /// Opens a session. It ends with `querent/close` or when the client goes away.
    Open = "querent/open", OpenParams => OpenResult;
    Close = "querent/close", CloseParams => Empty;
    Run = "querent/run", RunParams => RunResult;
    Rows = "querent/rows", RowsParams => RowsResult;
    Release = "querent/release", ReleaseParams => Empty;
    GetCatalog = "querent/catalog", CatalogParams => Catalog;
    Definition = "querent/definition", DefinitionParams => DefinitionResult;
    Attach = "querent/attach", AttachParams => Empty;
    /// `None` when there is no statement at the position.
    StatementAt = "querent/statementAt", StatementAtParams => Option<StatementAtResult>;
    /// Ends the engine. It works without `initialize`, so that `querent stop` can always stop
    /// an engine that speaks another version of the protocol. Don't change it.
    Shutdown = "querent/shutdown", Empty => Empty;
    /// Signs in as agents do, if they have a login of their own, and tells the user what is wrong
    /// with it. If it works, agents may use it again at once.
    TestAgentLogin = "querent/testAgentLogin", OpenParams => TestAgentLoginResult;
    /// Asks how to sign in at the SSH server of a connection in a terminal, for a server that wants
    /// more than a key.
    SshLogin = "querent/sshLogin", OpenParams => SshLoginResult;
    /// Tells that the command of `querent/sshLogin` has worked. The engine takes over from there.
    SshLoginDone = "querent/sshLoginDone", SshLoginDoneParams => Empty;
}

/// Who a client says it is. The engine may know better, see "Rules for agents".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientKind {
    #[default]
    Editor,
    Agent,
    Cli,
}

/// `initializationOptions` of the `initialize` request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InitializationOptions {
    pub client: ClientKind,
    /// Missing means that the client uses only the Language Server Protocol.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    /// Which files this client would use, so that it notices an engine that uses others because
    /// somebody has started it with other settings. Missing for an engine on another machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<PathBuf>,
    /// The socket of the user's ssh-agent, for SSH tunnels. The engine believes only a person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_auth_sock: Option<PathBuf>,
}

/// No parameters, or nothing to say in return.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResult {
    pub version: String,
    /// 0 for an agent, which has no use for it.
    pub pid: u32,
    pub uptime_seconds: u64,
    /// Including the one that asks.
    pub clients: usize,
    pub sessions: usize,
    /// The SSH key still needs its passphrase.
    pub locked: bool,
    /// Why the client that asks counts as an agent, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// What a person should know about this engine, for example that it lives in a sandbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockParams {
    #[serde(serialize_with = "serialize_exposed")]
    pub passphrase: Secret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionsResult {
    /// The SSH key still needs its passphrase, so only names are known.
    pub locked: bool,
    pub connections: Vec<ConnectionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub name: String,
    /// `None` while the connection file can't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<ConnectionRules>,
    /// Agents sign in as somebody else than the user.
    #[serde(default)]
    pub agent_login: bool,
    /// Why the file can't be read, unless the key is just locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The part of a profile that clients may know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionRules {
    pub kind: DatabaseKind,
    pub access: Access,
    pub agents: AgentAccess,
    pub production: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenParams {
    pub connection: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenResult {
    pub session: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestAgentLoginResult {
    /// False when there is none, so nothing was tried.
    pub exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshLoginResult {
    /// The SSH server, as the connection names it.
    pub server: String,
    /// `None` when there is a tunnel already.
    pub command: Option<SshCommand>,
}

/// A command for a terminal on the computer where the engine runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshCommand {
    /// For `querent/sshLoginDone`.
    pub login: u64,
    pub program: PathBuf,
    pub arguments: Vec<String>,
    /// Variables to set.
    pub environment: BTreeMap<String, String>,
    /// Where it has to run. It also writes a file `log` there.
    pub folder: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshLoginDoneParams {
    pub login: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseParams {
    pub session: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunParams {
    pub session: u64,
    /// Exactly one statement.
    pub sql: String,
    /// How many rows the engine keeps at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<usize>,
    /// How many characters of a cell the engine keeps at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cell: Option<usize>,
    /// The user has agreed to this statement on a production database.
    #[serde(default)]
    pub confirmed: bool,
}

impl RunParams {
    pub fn new(session: u64, sql: impl Into<String>) -> Self {
        Self {
            session,
            sql: sql.into(),
            max_rows: None,
            max_cell: None,
            confirmed: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    /// For `querent/rows`. `None` for a statement that returns no rows, which is not the same
    /// as zero rows.
    pub result: Option<u64>,
    /// `None` together with `result`.
    pub columns: Option<Vec<Column>>,
    /// The first rows, at most 200, and fewer when they are large, even none. Get the others
    /// with `querent/rows`.
    pub rows: Vec<Row>,
    /// How many rows the engine keeps.
    pub row_count: usize,
    /// The statement had more rows than the engine keeps.
    pub truncated: bool,
    pub affected: Option<u64>,
    pub elapsed_ms: u64,
    pub notices: Vec<Notice>,
    pub transaction: TransactionState,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsParams {
    pub result: u64,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsResult {
    /// Fewer than asked for when they are large. Empty only behind the last row.
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseParams {
    pub result: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogParams {
    pub connection: String,
    /// Ask the database again instead of using what the engine remembers.
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionParams {
    pub connection: String,
    pub object: ObjectPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionResult {
    pub sql: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachParams {
    pub uri: String,
    pub connection: String,
}

/// As in the Language Server Protocol: both count from 0, and the units of `character` depend on
/// the position encoding agreed on in `initialize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementAtParams {
    pub uri: String,
    pub position: Position,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementAtResult {
    pub range: Range,
    /// What to send to `querent/run`: without the semicolon and the comments around it.
    pub text: String,
    pub class: StatementClass,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passphrase_shows_up_only_in_the_message_itself() {
        let params = UnlockParams {
            passphrase: Secret::new("hunter2".to_owned()),
        };
        assert!(!format!("{params:?}").contains("hunter2"));
        assert_eq!(
            serde_json::to_string(&params).unwrap(),
            r#"{"passphrase":"hunter2"}"#
        );
    }
}
