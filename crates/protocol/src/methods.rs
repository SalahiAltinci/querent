//! The requests that the engine knows, with the types of their parameters and results.

use std::{collections::BTreeMap, path::PathBuf};

use querent_core::{
    Access, AgentAccess, Cell, ChangeProblem, Column, ColumnSource, Converted, DatabaseKind, Error,
    NewValue, Notice, Origin, Row, RowChange, RowOrder, Secret, Span, StatementClass,
    TransactionEnd, TransactionState, TransactionStep,
    catalog::{Catalog, ObjectPath, Relation},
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
    /// Ends the open transaction with whatever statement the database has for that. Choosing it is
    /// the user's agreement, so it needs no other.
    EndTransaction = "querent/endTransaction", EndTransactionParams => RunResult;
    Rows = "querent/rows", RowsParams => RowsResult;
    /// One whole value, for a client that asked for short ones with `show_cell`.
    GetCell = "querent/cell", CellParams => CellResult;
    /// Rows as a text that other programs understand.
    Export = "querent/export", ExportParams => ExportResult;
    Release = "querent/release", ReleaseParams => Empty;
    /// The rows of a result in another order, without the database. `code::REFUSED` when only the
    /// database can do it.
    Sort = "querent/sort", SortParams => SortResult;
    /// Runs the statement of a result again, with a condition and an order around it. Only if it
    /// certainly just reads.
    Arrange = "querent/arrange", ArrangeParams => RunResult;
    /// A condition that finds a value of a result, for the user to go on writing.
    GetCondition = "querent/condition", CellParams => ConditionResult;
    /// What can be typed in a condition.
    CompleteCondition = "querent/completeCondition", CompleteConditionParams => CompleteConditionResult;
    /// Which table the rows of a result belong to, and what of them can be changed.
    GetOrigin = "querent/origin", OriginParams => Origin;
    /// The values of a row that the result shows only rounded, for a copy of the row.
    GetExact = "querent/exact", ExactParams => ExactResult;
    /// The statements that read the rows that belong to a value by a foreign key. Nothing runs.
    Follow = "querent/follow", FollowParams => FollowResult;
    /// The statements that changes of rows mean, for the user to read. Nothing runs.
    Changes = "querent/changes", ChangesParams => ChangesResult;
    /// Runs these statements, all of them or none.
    Save = "querent/save", SaveParams => SaveResult;
    GetCatalog = "querent/catalog", CatalogParams => Catalog;
    /// The catalog with only the names of its objects, for a tree that shows them. What each
    /// relation has inside comes with `querent/relation`.
    Outline = "querent/outline", OutlineParams => Catalog;
    GetRelation = "querent/relation", RelationParams => RelationResult;
    Definition = "querent/definition", DefinitionParams => DefinitionResult;
    /// The Redis command that reads the value of a key.
    ReadKey = "querent/readKey", ReadKeyParams => ReadKeyResult;
    Attach = "querent/attach", AttachParams => Empty;
    /// `None` when there is no statement at the position.
    StatementAt = "querent/statementAt", StatementAtParams => Option<StatementAtResult>;
    /// The statements of a text, or the one at a position, and the connection as it is now. What
    /// comes back goes into `querent/run`, so that nothing else can run than what the user saw.
    Statements = "querent/statements", StatementsParams => StatementsResult;
    /// The statement that shows how the database would run another one, or how it does. Nothing
    /// runs: what comes back goes into `querent/run`, together with `plan`.
    Explain = "querent/explain", ExplainParams => ExplainResult;
    /// Puts values in the place of parameters such as `:id`. What comes back is what the user has
    /// to see before it goes into `querent/run`.
    Fill = "querent/fill", FillParams => FillResult;
    /// The table or view whose name is at a position in a buffer. `None` for anything else.
    TableAt = "querent/tableAt", StatementAtParams => Option<TableAtResult>;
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
    /// Runs a statement that only reads, for a file: nothing is kept in the engine, so there can be
    /// any number of rows. The session ends with the statement, however that ends, because it
    /// has settings that would surprise everybody else: in Oracle it can only read. A request that
    /// comes later gets `NOT_FOUND`. Only an open transaction leaves it as it was.
    Read = "querent/read", ReadParams => ReadResult;
    /// The next rows of a statement of `querent/read`. The database waits until somebody asks.
    More = "querent/more", MoreParams => MoreResult;
    /// Everything about the columns of a table that has a say in what becomes of a value, for
    /// `querent/import`, which refuses when it isn't the same any more.
    GetStructure = "querent/structure", StructureParams => StructureResult;
    /// What the database makes of values, for the types that nobody else understands completely.
    /// Nothing in the database changes, so it can be asked before the user has agreed. A type that
    /// wants to write can't be compared.
    Convert = "querent/convert", ConvertParams => ConvertResult;
    /// Begins to write rows of a file into a table, in a transaction of its own. The answer comes
    /// when nobody else can change the table any more, so it can take as long as others use it.
    Import = "querent/import", ImportParams => ImportResult;
    ImportRows = "querent/importRows", ImportRowsParams => ImportRowsResult;
    /// Keeps the rows. Without this request, none of them is kept, however the import ends.
    ImportEnd = "querent/importEnd", ImportEndParams => ImportEndResult;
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
    /// [`REQUESTS`](crate::REQUESTS) of the engine. 0 for one that is too old to say it.
    #[serde(default)]
    pub requests: u32,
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
    /// The SSH server on the way to the database, as the connection names it. Agents don't learn
    /// it, as they don't learn the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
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
    /// Changes when somebody edits the connection. See [`RunParams::version`].
    #[serde(default)]
    pub version: ProfileVersion,
}

/// Which state of a connection file something belongs to. Only good for comparing, and only until
/// the engine ends. A hash that says nothing about what is in the file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct ProfileVersion(pub u64);

/// As a text, because a number of this size loses its last digits in Lua and JavaScript.
impl From<ProfileVersion> for String {
    fn from(version: ProfileVersion) -> Self {
        format!("{:016x}", version.0)
    }
}

/// Anything else than a version of the engine is one that no connection has.
impl From<String> for ProfileVersion {
    fn from(text: String) -> Self {
        Self(u64::from_str_radix(&text, 16).unwrap_or_default())
    }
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
    /// How many characters of a cell go into an answer, here and in `querent/rows`. The rest
    /// stays in the engine, for `querent/cell` and `querent/export`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_cell: Option<usize>,
    /// The user has agreed to this statement on a production database.
    #[serde(default)]
    pub confirmed: bool,
    /// The connection that the user believes to use. If the session has another one, nothing runs
    /// and the error is `code::OUTDATED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// The version of that connection. Nothing runs if the session has another one, or if the file
    /// has changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<ProfileVersion>,
    /// A text in it has two backslashes for one. If the session doesn't read them so, as MySQL with
    /// `NO_BACKSLASH_ESCAPES`, nothing runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_escapes: bool,
    /// `sql` comes from `querent/explain`. What the database writes while it plans a statement is
    /// undone, and an open transaction stays as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanKind {
    /// How the database would run a statement.
    Shown,
    /// How it does run it, which takes as long as the statement and does what it does.
    Measured,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainParams {
    pub connection: String,
    /// One statement, without `explain` and without a comment in front.
    pub sql: String,
    pub how: PlanKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainResult {
    pub text: String,
    /// What it does when it runs with `plan`. Whatever is only shown changes nothing that stays.
    pub class: StatementClass,
    /// Nobody is certain that the text changes nothing, also because a database can call a function to
    /// plan a statement. On production, `querent/run` wants the agreement of the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub doubtful: bool,
}

/// What a client shows of an answer with a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanResult {
    /// The plan as lines. `None` where it is a table, which is in the rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// What has become of a statement that was measured, for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl RunParams {
    pub fn new(session: u64, sql: impl Into<String>) -> Self {
        Self {
            session,
            sql: sql.into(),
            max_rows: None,
            max_cell: None,
            show_cell: None,
            confirmed: false,
            connection: None,
            version: None,
            needs_escapes: false,
            plan: None,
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
    /// The table of which each row is one row, or a part of it. `None` if there are other columns
    /// too, or if the statement uses the table more than once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<TableName>,
    /// How many rows the engine keeps.
    pub row_count: usize,
    /// The statement had more rows than the engine keeps.
    pub truncated: bool,
    pub affected: Option<u64>,
    pub elapsed_ms: u64,
    pub notices: Vec<Notice>,
    pub transaction: TransactionState,
    /// For [`RunParams::plan`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanResult>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndTransactionParams {
    pub session: u64,
    pub how: TransactionEnd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadKeyParams {
    pub key: String,
    /// As `scan` shows it: `string`, `hash` and so on.
    #[serde(rename = "type")]
    pub type_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadKeyResult {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableName {
    pub schema: String,
    pub name: String,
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
pub struct CellParams {
    pub result: u64,
    /// Both count from 0.
    pub row: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellResult {
    /// Still cut when it was longer than `max_cell` of the statement.
    pub value: Cell,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SortParams {
    pub result: u64,
    /// Missing means the order in which the database has sent the rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<RowOrder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SortResult {
    /// A new one. The old one stays as it is.
    pub result: u64,
    /// The first ones, as in [`RunResult`].
    pub rows: Vec<Row>,
    pub row_count: usize,
}

/// The fields that [`RunParams`] has too mean the same here.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrangeParams {
    /// Where it runs. The result can be from another one, which has lost its connection.
    pub session: u64,
    /// When the engine doesn't have it any more, the error is `code::OUTDATED`.
    pub result: u64,
    /// What stands behind `where`, in the words of this database. An error counts its position in
    /// here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<RowOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cell: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_cell: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<ProfileVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionResult {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteConditionParams {
    pub result: u64,
    pub text: String,
    /// In characters from 0.
    pub position: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteConditionResult {
    /// Where the word begins that an item replaces, in characters.
    pub start: usize,
    /// Where it ends, which can be behind the cursor.
    pub end: usize,
    pub items: Vec<ConditionItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionItem {
    pub label: String,
    /// In one word, such as `column`.
    pub kind: String,
    /// Such as the type of a column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub insert: String,
    /// A function whose arguments are still to be written, with their parentheses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wants_arguments: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportFormat {
    /// NULL is nothing at all, and an empty text is `""`.
    Csv,
    /// An array with an object for each row.
    Json,
    /// One `insert` for each row.
    Insert,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportParams {
    pub result: u64,
    pub format: ExportFormat,
    #[serde(default)]
    pub offset: usize,
    /// Missing means up to the last row that the engine keeps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Leaves out the line with the names of the columns in CSV.
    #[serde(default)]
    pub without_header: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub text: String,
    pub rows: usize,
    /// How many values in the text lack their end, because they were longer than `max_cell`.
    pub cut: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseParams {
    pub result: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginParams {
    pub result: u64,
    /// Somebody is about to change rows, so newer results don't push this one out.
    #[serde(default)]
    pub hold: bool,
}

/// What is at a position, if there is anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TableAtResult {
    Found(ObjectPath),
    /// Nobody knows yet, because the tables of the connection are still being read. Clients from
    /// before this was said take it for nothing.
    Reading {
        reading: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExactParams {
    pub result: u64,
    /// From 0.
    pub row: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExactResult {
    /// None for most rows. All others are exact as they are.
    pub values: Vec<ExactValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExactValue {
    /// The number of the column in the result, from 0.
    pub column: usize,
    /// `None` when the database doesn't say, because the row has changed since for example.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowParams {
    pub result: u64,
    /// From 0. `None` for a new row, which has only `values`.
    #[serde(default)]
    pub row: Option<usize>,
    /// From 0.
    pub column: usize,
    /// What the user has changed in this row and not saved yet.
    #[serde(default)]
    pub values: Vec<NewValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowResult {
    /// The column of a table that the value is from, if it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ColumnSource>,
    /// One for each foreign key, first those of the value itself.
    pub related: Vec<RelatedRows>,
    /// Without any: why there are none, for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedRows {
    pub table: TableName,
    /// Those of its columns that are compared.
    pub columns: Vec<String>,
    /// These rows point to the one with the value. Otherwise it points to them.
    pub points_here: bool,
    /// What tells these rows from the others of the table, such as `id = 3`.
    pub condition: String,
    /// Goes into `querent/run`, like a statement of the user.
    pub text: String,
    /// For [`RunParams::needs_escapes`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_escapes: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesParams {
    pub result: u64,
    pub changes: Vec<RowChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesResult {
    /// In the order in which they run.
    pub statements: Vec<ChangeStatement>,
    /// If there are any, nothing can be saved, and there are no statements.
    pub problems: Vec<ChangeProblem>,
    /// What else the database will change, in words for people.
    pub notes: Vec<String>,
    /// As the connection file is at this moment.
    pub rules: ConnectionRules,
    pub version: ProfileVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeStatement {
    pub text: String,
    /// The number of the change that it is for, from 0.
    pub change: usize,
    /// Where the values stand in the text.
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveParams {
    /// It can be another one than that of the result, which may have lost its connection.
    pub session: u64,
    pub result: u64,
    pub changes: Vec<RowChange>,
    /// Those that the user has seen, from `querent/changes`. If the changes mean anything else by
    /// now, nothing runs and the error is `code::OUTDATED`.
    pub statements: Vec<String>,
    /// The user has agreed to them. Only a production database insists on it.
    #[serde(default)]
    pub confirmed: bool,
    /// The user has agreed although some values, such as a time without its zone, mean what the
    /// settings of this session say, and they can be others than when the rows were read.
    #[serde(default)]
    pub any_settings: bool,
    /// As in [`RunParams`], but nobody can leave them out.
    pub connection: String,
    pub version: ProfileVersion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SaveOutcome {
    /// For good.
    Saved,
    /// In the transaction of the user, which is still open.
    Open,
    /// Nothing has changed, and what the transaction of the user had done before is still there.
    /// If `transaction` is idle although one was open, that one is undone as a whole.
    NotSaved,
    /// The connection ended while the changes were being kept. Nobody knows.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    pub outcome: SaveOutcome,
    /// Why single changes weren't saved. The others weren't either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<ChangeProblem>,
    /// What the database has said, if it was about none of the changes alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
    /// Takes the place of the old result, which is gone then: the same rows as they are in the
    /// database now, without those that are deleted, and new ones at the end. After a refusal, the
    /// rows that somebody else has changed are as they are now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<u64>,
    /// Of the new result, as in [`RunResult`].
    pub rows: Vec<Row>,
    pub row_count: usize,
    /// Some values couldn't be read again, because the statement computes them or takes them from
    /// another table. Only running it again shows them.
    pub incomplete: bool,
    /// Where the database has stored something else than it was given, in words for people.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub elapsed_ms: u64,
    pub notices: Vec<Notice>,
    pub transaction: TransactionState,
    /// The session has lost its connection.
    pub lost: bool,
    /// Nothing has run, only because the settings can be others. The `problems` say where that
    /// matters. The user can agree to it with `any_settings`.
    #[serde(default)]
    pub needs_settings: bool,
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
pub struct OutlineParams {
    pub connection: String,
    /// Ask the database again instead of using what the engine remembers.
    #[serde(default)]
    pub refresh: bool,
    /// Only this schema. Without it, the schemas that belong to the database itself come without
    /// their objects, which can be thousands that nobody looks at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationParams {
    pub connection: String,
    pub schema: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationResult {
    pub relation: Relation,
    /// A statement that reads all of it.
    pub select: String,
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementsParams {
    pub connection: String,
    pub text: String,
    /// Only the statement at this position, found as in `querent/statementAt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Position>,
    /// Only the text in here, as if there was nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementsResult {
    /// In their order. Empty when there is none.
    pub statements: Vec<StatementAtResult>,
    /// As the connection file is at this moment.
    pub rules: ConnectionRules,
    pub version: ProfileVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementAtResult {
    pub range: Range,
    /// What to send to `querent/run`: without the semicolon and the comments around it.
    pub text: String,
    pub class: StatementClass,
    /// It has a `truncate`, or an `update` or `delete` without a `where`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub every_row: bool,
    /// It could commit the open transaction or a part of it. When nobody hears how it has ended,
    /// nobody knows whether the changes before it are kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_commit: bool,
    /// What it does to the transaction as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<TransactionStep>,
    /// What needs a value before it can run, each once, in their order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<ParameterInfo>,
    /// It holds a password, so nobody should write it down.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParameterInfo {
    /// As it is written: `:id`, `$1` or `?`.
    pub name: String,
    /// The same one in another statement means the same, as `:id` does and `$1` doesn't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
    /// Several values make sense, because it stands alone in the brackets of `in (...)`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub list: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillParams {
    pub connection: String,
    pub statements: Vec<FillStatement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillStatement {
    pub text: String,
    /// What somebody has typed for each of its `parameters`, or null: `42`, `null`, `=now()` for an
    /// expression, and anything else for a text, with or without quotes.
    pub values: Vec<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillResult {
    /// One for each, in their order.
    pub statements: Vec<FilledStatement>,
    /// As the connection file is at this moment.
    pub rules: ConnectionRules,
    pub version: ProfileVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilledStatement {
    /// The finished statement, and what it does. Its `range` is that of the whole text.
    pub statement: StatementAtResult,
    /// Where the values are, in their order.
    pub places: Vec<FilledPlace>,
    pub problems: Vec<FillProblem>,
    /// For [`RunParams::needs_escapes`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_escapes: bool,
}

/// All numbers count characters from 0, as positions in errors do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilledPlace {
    /// The number of the parameter, from 0.
    pub parameter: usize,
    pub start: usize,
    pub end: usize,
    /// Of the parameter in the statement that was sent.
    pub source_start: usize,
    pub source_end: usize,
}

/// Why a value can't be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillProblem {
    pub parameter: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadParams {
    /// Without an open transaction.
    pub session: u64,
    /// One statement that certainly changes nothing. Any other is refused.
    pub sql: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadResult {
    pub reading: u64,
    pub columns: Vec<Column>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoreParams {
    pub reading: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoreResult {
    /// With all of their values.
    pub rows: Vec<Row>,
    /// These were the last rows, and the statement has ended well.
    pub done: bool,
    /// What the database has said since the last answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<Notice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureParams {
    /// Without an open transaction.
    pub session: u64,
    pub table: TableName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureResult {
    /// Only good for comparing.
    pub structure: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertParams {
    /// Without an open transaction.
    pub session: u64,
    pub table: TableName,
    /// The table is there already.
    pub exists: bool,
    pub columns: Vec<ImportColumn>,
    /// As in `querent/importRows`. Each has as many values as there are columns.
    pub rows: Vec<Vec<Option<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertResult {
    /// As many as were sent, unless there is a `failure`. An empty place is one that was empty, or
    /// that this database can't tell.
    pub rows: Vec<Vec<Option<Converted>>>,
    /// The first row that the database refuses, or why it can't tell anything
    /// (`ErrorKind::Unsupported`). That says nothing about the values: they can all be good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ConvertFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertFailure {
    pub error: Error,
    /// From 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportParams {
    /// Without an open transaction.
    pub session: u64,
    /// As in [`RunParams`], but nobody can leave them out.
    pub connection: String,
    pub version: ProfileVersion,
    /// An empty schema leaves it to the database where the table is.
    pub table: TableName,
    /// In the order of the values in each row.
    pub columns: Vec<ImportColumn>,
    /// From `querent/structure`, before the user has seen what will happen. If the table is another
    /// one by now, nothing is imported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure: Option<String>,
    /// A statement that makes the table first. When the import doesn't end well, the table is
    /// gone again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<String>,
    /// The user has agreed. Only a production database insists on it.
    #[serde(default)]
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportColumn {
    pub name: String,
    /// As the catalog spells it.
    #[serde(rename = "type")]
    pub type_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub import: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRowsParams {
    pub import: u64,
    /// In the forms that `querent_sql::fit` writes.
    pub rows: Vec<Vec<Option<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRowsResult {
    /// All rows until now.
    pub rows: u64,
    /// Why the import has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ImportFailure>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportEndParams {
    pub import: u64,
    /// How many rows were sent. With another number in the table, nothing is kept.
    pub rows: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportEndResult {
    pub rows: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ImportFailure>,
    /// What the database has said.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<Notice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFailure {
    pub error: Error,
    /// The row that is the reason, among all rows of the import and counted from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub left: ImportLeft,
}

/// What an import that has failed leaves behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportLeft {
    Nothing,
    /// The table that it has made, without rows. When the connection has ended, it can be missing
    /// too.
    EmptyTable,
    /// The database says that it couldn't undo everything, such as what a trigger has written into
    /// a table without transactions.
    Something,
    /// The connection ended while the rows were being kept. Nobody knows whether they are.
    Unknown,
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

    /// The types that these are made of live in `core`, and a change there isn't noticed.
    #[test]
    fn a_change_of_the_requests_raises_their_number() {
        let source = include_str!("methods.rs");
        let (requests, _) = source.split_once("#[cfg(test)]").unwrap();
        let lines = requests.lines().map(str::trim);
        let lines = lines.filter(|line| !line.is_empty() && !line.starts_with("//"));
        let hash = lines
            .flat_map(str::bytes)
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(
            (crate::REQUESTS, format!("{hash:016x}").as_str()),
            (9, "63126c5c9b132279"),
            "the requests or their fields have changed. If `main` had the ones from before, raise \
             REQUESTS in crates/protocol/src/lib.rs and in lua/querent/client.lua. Then write the \
             pair on the left into this test"
        );
        let plugin = include_str!("../../../lua/querent/client.lua");
        assert!(plugin.contains(&format!("M.REQUESTS = {}\n", crate::REQUESTS)));
    }
}
