//! The language server: documents, completion, marks and hover for one editor.
//!
//! What the SQL means is up to `querent-sql`. Here is what it needs from the engine: the text of
//! the buffers, the catalogs of their connections, and when to look again.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use querent_core::{DatabaseKind, catalog::ObjectKind};
use querent_protocol::{
    Method, RpcError, code,
    methods::{
        Attach, AttachParams, Empty, Position, Range, StatementAt, StatementAtParams,
        StatementAtResult,
    },
};
use querent_sql::{
    Completions, Dialect, Document, Encoding, Index, Item, ItemKind, Mark, MarkKind, check,
    classify, complete, hover, touched,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};
use tokio::{
    sync::{Mutex as AsyncMutex, broadcast::error::RecvError},
    time::{sleep, timeout},
};

use crate::{catalogs::Change, host::Host, policy::Role};

/// Marks wait until the user pauses, because half a word is always wrong.
const PAUSE: Duration = Duration::from_millis(250);

/// How long completion waits for a catalog that is still being loaded.
const PATIENCE: Duration = Duration::from_millis(500);

/// How long hover waits for the definition from the database before it shows what the catalog
/// says.
const DEFINITION: Duration = Duration::from_secs(1);

/// Before something is called missing, the catalog may be this old. Tables can also be created by
/// other programs, of which the engine doesn't hear.
const FRESH: Duration = Duration::from_secs(300);

/// A window for more than this would fill the screen.
const HOVER_LINES: usize = 60;

/// What the language servers of all clients have in common.
#[derive(Default)]
pub struct Shared {
    /// One index can take a lot of memory, so everybody uses the same. It goes away with the last
    /// one who does.
    indexes: Mutex<Vec<Weak<Index>>>,
    /// When a connection's catalog was last loaded to be sure that something is missing, and
    /// whether that worked.
    confirmed: Mutex<HashMap<String, (Instant, bool)>>,
}

/// The language server of one client.
pub struct Language {
    inner: Arc<Inner>,
}

struct Inner {
    host: Host,
    shared: Arc<Shared>,
    encoding: Encoding,
    /// The editor understands `count($0)`.
    snippets: bool,
    state: Mutex<State>,
    /// Held while marks are sent, so that older ones never overwrite newer ones.
    publishing: AsyncMutex<()>,
    /// Somebody listens for changes of the catalogs.
    listening: AtomicBool,
}

#[derive(Default)]
struct State {
    documents: HashMap<String, Open>,
    /// The connection of each buffer, also of those that aren't open yet.
    attached: HashMap<String, String>,
    connections: HashMap<String, Known>,
}

/// An open buffer.
struct Open {
    document: Document,
    version: Option<i64>,
    /// Counts the changes, so that an analysis knows when it is outdated.
    generation: u64,
    /// By the numbers of the statements.
    checked: HashMap<u64, Arc<Checked>>,
    /// The editor shows marks for this buffer.
    marked: bool,
}

struct Checked {
    marks: Vec<Mark>,
    /// Tables that the statement creates or changes.
    touched: Vec<String>,
}

/// What is known about a connection.
#[derive(Clone, Default)]
struct Known {
    kind: Option<DatabaseKind>,
    index: Option<Arc<Index>>,
    /// Something has changed since the index was made.
    outdated: bool,
}

pub type Answer = Result<Box<RawValue>, RpcError>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Language {
    /// Called for `initialize`, whose parameters are given. Returns what goes into
    /// `capabilities` of the answer.
    pub fn new(host: Host, shared: Arc<Shared>, initialize: Option<&RawValue>) -> (Self, Value) {
        let options: Value = initialize
            .and_then(|params| serde_json::from_str(params.get()).ok())
            .unwrap_or_default();
        let capabilities = &options["capabilities"];
        let encodings = capabilities["general"]["positionEncodings"].as_array();
        let utf8 = encodings.is_some_and(|all| all.iter().any(|encoding| encoding == "utf-8"));
        let item = &capabilities["textDocument"]["completion"]["completionItem"];
        // Agents have tools of their own and may not call any of this.
        let offered = match host.role {
            Role::Agent => json!({}),
            _ => json!({
                "positionEncoding": if utf8 { "utf-8" } else { "utf-16" },
                "textDocumentSync": {"openClose": true, "change": 2},
                "completionProvider": {"triggerCharacters": ["."]},
                "hoverProvider": true,
            }),
        };
        let inner = Inner {
            host,
            shared,
            encoding: if utf8 {
                Encoding::Utf8
            } else {
                Encoding::Utf16
            },
            snippets: item["snippetSupport"] == true,
            state: Mutex::default(),
            publishing: AsyncMutex::default(),
            listening: AtomicBool::new(false),
        };
        let inner = Arc::new(inner);
        (Self { inner }, offered)
    }

    /// Called in the order in which the messages arrive, and nothing else from this client is
    /// read meanwhile. So change the document here, and leave slow work to [`Host::spawn`].
    pub fn notification(&self, method: &str, params: Option<&RawValue>) {
        match method {
            "textDocument/didOpen" => {
                if let Ok(params) = read(params) {
                    self.inner.open(params);
                }
            }
            "textDocument/didChange" => {
                if let Ok(params) = read(params) {
                    self.inner.change(params);
                }
            }
            "textDocument/didClose" => {
                if let Ok(params) = read(params) {
                    self.inner.close(params);
                }
            }
            _ => {}
        }
    }

    /// Requests that the engine doesn't handle itself, `querent/attach` among them. `None`
    /// when the method is unknown.
    ///
    /// The function is called in order like [`Self::notification`], so it can take a snapshot
    /// of the document or note an attached connection. The future that it returns then runs
    /// next to everything else, and is dropped when the client cancels the request.
    pub fn request(
        &self,
        method: &str,
        params: Option<&RawValue>,
    ) -> Option<impl Future<Output = Answer> + Send + 'static> {
        let inner = &self.inner;
        // Boxed, because each has a type of its own.
        let answer: std::pin::Pin<Box<dyn Future<Output = Answer> + Send>> = match method {
            Attach::NAME => match read(params) {
                Ok(params) => {
                    inner.attach(&params);
                    Box::pin(Arc::clone(inner).attached(params))
                }
                Err(error) => Box::pin(async { Err(error) }),
            },
            StatementAt::NAME => {
                let snapshot = read(params).and_then(|params: StatementAtParams| {
                    inner.whole(&params.uri, params.position)
                });
                let inner = Arc::clone(inner);
                Box::pin(async move { inner.statement_at(snapshot?).await })
            }
            "textDocument/completion" => {
                let snapshot = read(params).and_then(|params| inner.snapshot(&params));
                let inner = Arc::clone(inner);
                Box::pin(async move { inner.completion(snapshot?).await })
            }
            "textDocument/hover" => {
                let snapshot = read(params).and_then(|params| inner.snapshot(&params));
                let inner = Arc::clone(inner);
                Box::pin(async move { inner.hover(snapshot?).await })
            }
            _ => return None,
        };
        Some(answer)
    }
}

// Parts of the Language Server Protocol

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenParams {
    text_document: OpenedDocument,
}

#[derive(Deserialize)]
struct OpenedDocument {
    uri: String,
    version: Option<i64>,
    text: String,
}

#[derive(Deserialize)]
struct DocumentId {
    uri: String,
    #[serde(default)]
    version: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeParams {
    text_document: DocumentId,
    content_changes: Vec<TextChange>,
}

#[derive(Deserialize)]
struct TextChange {
    /// Missing when `text` is the whole document.
    range: Option<Range>,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseParams {
    text_document: DocumentId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PositionParams {
    text_document: DocumentId,
    position: Position,
}

fn read<T: DeserializeOwned>(params: Option<&RawValue>) -> Result<T, RpcError> {
    let text = params.map_or("null", RawValue::get);
    serde_json::from_str(text)
        .map_err(|error| RpcError::new(code::INVALID_PARAMS, format!("wrong parameters: {error}")))
}

fn raw(value: &impl Serialize) -> Answer {
    to_raw_value(value).map_err(|error| RpcError::new(code::INTERNAL_ERROR, error.to_string()))
}

/// The statement around a position, as it was when the request came.
struct Snapshot {
    connection: Option<String>,
    text: String,
    /// Of the position in this text.
    offset: usize,
    /// Where the text begins in the document: the line, and the column in characters of the
    /// agreed encoding.
    line: usize,
    column: usize,
}

/// The whole document, for the case that the rules for splitting it aren't known yet.
struct Whole {
    connection: Option<String>,
    known: Option<StatementAtAnswer>,
    text: Option<String>,
    position: Position,
}

type StatementAtAnswer = Option<StatementAtResult>;

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    // Documents

    fn open(self: &Arc<Self>, params: OpenParams) {
        let OpenedDocument { uri, version, text } = params.text_document;
        {
            let mut state = self.state();
            let dialect = state.dialect(&uri);
            let open = Open {
                document: Document::new(text, dialect),
                version,
                generation: 0,
                checked: HashMap::new(),
                marked: false,
            };
            state.documents.insert(uri.clone(), open);
        }
        self.check_later(uri);
    }

    fn change(self: &Arc<Self>, params: ChangeParams) {
        let uri = params.text_document.uri;
        {
            let mut state = self.state();
            let Some(open) = state.documents.get_mut(&uri) else {
                return;
            };
            for change in params.content_changes {
                let document = &mut open.document;
                let range = match change.range {
                    Some(range) => {
                        offset(document, range.start, self.encoding)
                            ..offset(document, range.end, self.encoding)
                    }
                    None => 0..document.text().len(),
                };
                document.replace(range, &change.text);
            }
            open.version = params.text_document.version;
        }
        self.check_later(uri);
    }

    fn close(self: &Arc<Self>, params: CloseParams) {
        let uri = params.text_document.uri;
        let mut state = self.state();
        let marked = state.documents.remove(&uri).is_some_and(|open| open.marked);
        state.attached.remove(&uri);
        state.forget_unused();
        drop(state);
        if marked {
            let inner = Arc::clone(self);
            self.host.spawn(async move {
                let _alone = inner.publishing.lock().await;
                if !inner.state().documents.contains_key(&uri) {
                    inner.publish(&uri, None, &[]).await;
                }
            });
        }
    }

    fn snapshot(&self, params: &PositionParams) -> Result<Snapshot, RpcError> {
        let state = self.state();
        let uri = &params.text_document.uri;
        let open = state.document(uri)?;
        let document = &open.document;
        let offset = offset(document, params.position, self.encoding);
        let piece = document.piece_around(offset);
        let range = piece.map_or(offset..offset, |piece| piece.start..piece.end);
        let (line, column) = document.position(range.start, self.encoding);
        Ok(Snapshot {
            connection: state.attached.get(uri).cloned(),
            text: document.text()[range.clone()].to_owned(),
            offset: offset.clamp(range.start, range.end) - range.start,
            line,
            column,
        })
    }

    /// A range in the text of a snapshot, as a range in the document.
    fn range(&self, snapshot: &Snapshot, range: std::ops::Range<usize>) -> Range {
        let position = |offset: usize| {
            let before = &snapshot.text[..offset];
            let start = before.rfind('\n').map_or(0, |at| at + 1);
            let line = before.matches('\n').count();
            let column = match self.encoding {
                Encoding::Utf8 => before.len() - start,
                Encoding::Utf16 => before[start..].encode_utf16().count(),
            };
            let first = if line == 0 { snapshot.column } else { 0 };
            position((snapshot.line + line, first + column))
        };
        Range {
            start: position(range.start),
            end: position(range.end),
        }
    }

    // Connections

    /// Notes at once which connection belongs to a buffer, so that the next request knows it.
    fn attach(self: &Arc<Self>, params: &AttachParams) {
        let mut state = self.state();
        let AttachParams { uri, connection } = params.clone();
        state.attached.insert(uri.clone(), connection.clone());
        state.connections.entry(connection).or_default();
        state.forget_unused();
        state.use_dialect(&uri);
        drop(state);
        self.listen();
        // What was marked belonged to another database.
        self.check_later(uri);
    }

    async fn attached(self: Arc<Self>, params: AttachParams) -> Answer {
        let AttachParams { uri, connection } = params;
        if let Err(error) = self.learn_kind(&connection).await {
            // Behind a locked key the connection may well be there. It works once the key is open.
            if error.code != code::LOCKED {
                let mut state = self.state();
                if state.attached.get(&uri) == Some(&connection) {
                    state.attached.remove(&uri);
                    state.forget_unused();
                    state.use_dialect(&uri);
                }
                drop(state);
                self.check_later(uri);
            }
            return Err(error);
        }
        let inner = Arc::clone(&self);
        self.host.spawn(async move {
            inner.load(&connection).await;
        });
        raw(&Empty {})
    }

    /// Asks for the kind of a database, and splits its buffers by its rules.
    async fn learn_kind(self: &Arc<Self>, connection: &str) -> Result<DatabaseKind, RpcError> {
        let kind = self.host.rules(connection).await?.kind;
        let mut state = self.state();
        if let Some(known) = state.connections.get_mut(connection)
            && known.kind != Some(kind)
        {
            known.kind = Some(kind);
            known.index = None;
            let uris = state.uris(connection);
            for uri in &uris {
                state.use_dialect(uri);
            }
            drop(state);
            uris.into_iter().for_each(|uri| self.check_later(uri));
        }
        Ok(kind)
    }

    /// Brings the index of a connection up to date. Quiet when that doesn't work: without a
    /// catalog there are fewer proposals and marks, and the user hears of the reason as soon as
    /// they open the connection.
    async fn load(self: &Arc<Self>, connection: &str) -> Option<Arc<Index>> {
        let kind = self.learn_kind(connection).await.ok()?;
        let catalog = self.host.catalog(connection, false).await.ok()?;
        let known = self.state().connections.get(connection)?.index.clone();
        if let Some(index) = known.filter(|index| Arc::ptr_eq(index.catalog(), &catalog)) {
            let mut state = self.state();
            let known = state.connections.get_mut(connection)?;
            if std::mem::take(&mut known.outdated) {
                let uris = state.uris(connection);
                drop(state);
                uris.into_iter().for_each(|uri| self.check_later(uri));
            }
            return Some(index);
        }
        let shared = Arc::clone(&self.shared);
        // For a large database this takes a while.
        let index = tokio::task::spawn_blocking(move || shared.index(catalog, kind));
        let index = index.await.ok()??;
        let mut state = self.state();
        let known = state.connections.get_mut(connection)?;
        known.index = Some(Arc::clone(&index));
        known.outdated = false;
        let uris = state.uris(connection);
        for uri in &uris {
            if let Some(open) = state.documents.get_mut(uri) {
                open.checked.clear();
            }
        }
        drop(state);
        uris.into_iter().for_each(|uri| self.check_later(uri));
        Some(index)
    }

    /// Follows the changes of all attached connections, from the first one on.
    fn listen(self: &Arc<Self>) {
        if self.listening.swap(true, Ordering::Relaxed) {
            return;
        }
        let mut changes = self.host.changes();
        let inner = Arc::clone(self);
        self.host.spawn(async move {
            loop {
                let changed = match changes.recv().await {
                    Ok(Change::Catalog(name)) => Some(name),
                    // Whatever was missed can concern every connection.
                    Ok(Change::Unlocked) | Err(RecvError::Lagged(_)) => None,
                    Err(RecvError::Closed) => return,
                };
                let names: Vec<String> = {
                    let mut state = inner.state();
                    let known = state.connections.iter_mut();
                    known
                        .filter(|(name, _)| changed.as_ref().is_none_or(|changed| changed == *name))
                        .map(|(name, known)| {
                            known.outdated = true;
                            name.clone()
                        })
                        .collect()
                };
                for name in names {
                    // Side by side, because one server may not answer.
                    let inner_again = Arc::clone(&inner);
                    inner.host.spawn(async move {
                        inner_again.load(&name).await;
                    });
                }
            }
        });
    }

    /// The kind and index of a connection. Waits a moment for one that is still loading.
    async fn known(self: &Arc<Self>, connection: Option<&str>) -> Known {
        let Some(connection) = connection else {
            return Known::default();
        };
        let known = self.state().connections.get(connection).cloned();
        let known = known.unwrap_or_default();
        if known.index.is_some() {
            return known;
        }
        let _ = timeout(PATIENCE, self.load(connection)).await;
        let known = self.state().connections.get(connection).cloned();
        known.unwrap_or_default()
    }

    // Requests

    /// Everything that [`Self::statement_at`] needs. The document can be large, so its text is
    /// copied only if it can't be avoided.
    fn whole(&self, uri: &str, position: Position) -> Result<Whole, RpcError> {
        let state = self.state();
        let open = state.document(uri)?;
        let connection = state.attached.get(uri).cloned();
        let kind = match &connection {
            Some(name) => state.connections.get(name).and_then(|known| known.kind),
            None => Some(WITHOUT_CONNECTION),
        };
        let known = kind.map(|kind| statement_at(&open.document, position, self.encoding, kind));
        let text = known.is_none().then(|| open.document.text().to_owned());
        Ok(Whole {
            connection,
            known,
            text,
            position,
        })
    }

    async fn statement_at(self: Arc<Self>, whole: Whole) -> Answer {
        if let Some(known) = whole.known {
            return raw(&known);
        }
        // Splitting by the rules of another database could cut a statement in two.
        let connection = whole.connection.unwrap_or_default();
        let kind = self.learn_kind(&connection).await?;
        let document = Document::new(whole.text.unwrap_or_default(), Dialect::of(kind));
        raw(&statement_at(
            &document,
            whole.position,
            self.encoding,
            kind,
        ))
    }

    async fn completion(self: Arc<Self>, snapshot: Snapshot) -> Answer {
        let known = self.known(snapshot.connection.as_deref()).await;
        let Some(dialect) = Dialect::of(known.kind.unwrap_or(WITHOUT_CONNECTION)) else {
            return raw(&json!({"isIncomplete": false, "items": []}));
        };
        let index = known.index.as_deref();
        let Completions {
            items,
            replace,
            incomplete,
        } = complete(&snapshot.text, snapshot.offset, dialect, index);
        let range = self.range(&snapshot, replace);
        let items: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(order, item)| self.item(order, item, range))
            .collect();
        // The catalog may be there when the next letter comes.
        let waiting = snapshot.connection.is_some() && index.is_none();
        raw(&json!({"isIncomplete": incomplete || waiting, "items": items}))
    }

    fn item(&self, order: usize, item: &Item, range: Range) -> Value {
        // The numbers of the Language Server Protocol.
        let kind = match item.kind {
            ItemKind::Keyword => 14,
            ItemKind::Schema => 9,
            ItemKind::Table => 22,
            ItemKind::View => 8,
            ItemKind::Alias => 6,
            ItemKind::Column => 5,
            ItemKind::Function => 3,
            ItemKind::Type => 25,
            ItemKind::Condition => 18,
        };
        let mut value = json!({
            "label": item.label,
            "kind": kind,
            // Editors sort by the alphabet otherwise.
            "sortText": format!("{order:04}"),
            "filterText": item.filter,
            "textEdit": {"range": range, "newText": item.insert},
        });
        if let Some(detail) = &item.detail {
            value["detail"] = json!(detail);
        }
        if item.wants_arguments && self.snippets {
            let mut name = String::new();
            for char in item.insert.chars() {
                if matches!(char, '$' | '}' | '\\') {
                    name.push('\\');
                }
                name.push(char);
            }
            value["textEdit"]["newText"] = json!(format!("{name}($0)"));
            value["insertTextFormat"] = json!(2);
        }
        value
    }

    async fn hover(self: Arc<Self>, snapshot: Snapshot) -> Answer {
        let nothing = || raw(&Value::Null);
        let known = self.known(snapshot.connection.as_deref()).await;
        let (Some(kind), Some(index)) = (known.kind, known.index) else {
            return nothing();
        };
        let Some(dialect) = Dialect::of(kind) else {
            return nothing();
        };
        let Some(found) = hover(&snapshot.text, snapshot.offset, dialect, &index) else {
            return nothing();
        };
        let mut text = found.text;
        if let (Some(object), Some(connection)) = (found.object, &snapshot.connection) {
            let is_relation = object.kind == ObjectKind::Relation;
            let definition = self.host.definition(connection, object);
            if let Ok(Ok(sql)) = timeout(DEFINITION, definition).await {
                let sql = format!("```sql\n{}\n```", sql.trim_end());
                // The definition of a function doesn't always repeat its comment.
                text = if is_relation {
                    sql
                } else {
                    format!("{text}\n{sql}")
                };
            }
        }
        raw(&json!({
            "contents": {"kind": "markdown", "value": shorten(&text)},
            "range": self.range(&snapshot, found.at),
        }))
    }

    // Marks

    /// Looks for mistakes when the buffer hasn't changed for a moment.
    fn check_later(self: &Arc<Self>, uri: String) {
        let generation = {
            let mut state = self.state();
            let Some(open) = state.documents.get_mut(&uri) else {
                return;
            };
            open.generation += 1;
            open.generation
        };
        let inner = Arc::clone(self);
        self.host.spawn(async move {
            sleep(PAUSE).await;
            inner.check(&uri, generation).await;
        });
    }

    async fn check(self: &Arc<Self>, uri: &str, generation: u64) {
        let Some(work) = self.unchecked(uri, generation) else {
            // Takes away the marks of a buffer that has lost its database.
            self.send_marks(uri, generation, false).await;
            return;
        };
        let Work {
            connection,
            dialect,
            index,
            outdated,
            statements,
        } = work;
        let checked = tokio::task::spawn_blocking(move || {
            let check = |(id, text): (u64, String)| {
                let checked = Checked {
                    marks: check(&text, dialect, index.as_deref()),
                    touched: touched(&text, dialect),
                };
                (id, Arc::new(checked))
            };
            statements.into_iter().map(check).collect::<Vec<_>>()
        });
        let Ok(checked) = checked.await else { return };
        {
            let mut state = self.state();
            let Some(open) = state.current(uri, generation) else {
                return;
            };
            open.checked.extend(checked);
        }
        let confirmed = !outdated && self.shared.is_confirmed(&connection);
        // What is certain comes first, the rest when the catalog says so too.
        let doubtful = self.send_marks(uri, generation, confirmed).await;
        if outdated {
            // The last attempt must have failed.
            self.load(&connection).await;
        } else if doubtful && self.shared.may_confirm(&connection) {
            self.confirm(&connection).await;
        }
    }

    /// The statements of a buffer that nobody has looked at yet. `None` when the buffer has
    /// changed again, or belongs to no database.
    fn unchecked(&self, uri: &str, generation: u64) -> Option<Work> {
        let mut state = self.state();
        let connection = state.attached.get(uri).cloned();
        let known = connection
            .as_ref()
            .and_then(|name| state.connections.get(name))
            .cloned()
            .unwrap_or_default();
        let dialect = known.kind.and_then(Dialect::of);
        let open = state.current(uri, generation)?;
        let ids: HashSet<u64> = open
            .document
            .pieces()
            .iter()
            .map(|piece| piece.id)
            .collect();
        open.checked.retain(|id, _| ids.contains(id));
        let (Some(connection), Some(dialect)) = (connection, dialect) else {
            // Without a database nobody knows which rules hold.
            open.checked.clear();
            return None;
        };
        let text = open.document.text();
        let statements = open
            .document
            .pieces()
            .iter()
            .filter(|numbered| !open.checked.contains_key(&numbered.id))
            .filter(|numbered| !numbered.piece.is_empty())
            .map(|numbered| (numbered.id, text[numbered.piece.body.clone()].to_owned()))
            .collect();
        Some(Work {
            connection,
            dialect,
            index: known.index,
            outdated: known.outdated,
            statements,
        })
    }

    /// Sends the marks of a buffer. Those that depend on the catalog only if it is `confirmed`.
    /// Returns whether some were held back.
    async fn send_marks(&self, uri: &str, generation: u64, confirmed: bool) -> bool {
        let _alone = self.publishing.lock().await;
        let mut held_back = false;
        let (version, marks) = {
            let mut state = self.state();
            let Some(open) = state.current(uri, generation) else {
                return false;
            };
            let touched: HashSet<&str> = open
                .checked
                .values()
                .flat_map(|checked| &checked.touched)
                .map(String::as_str)
                .collect();
            let document = &open.document;
            let mut marks = Vec::new();
            for numbered in document.pieces() {
                let Some(checked) = open.checked.get(&numbered.id) else {
                    continue;
                };
                for mark in &checked.marks {
                    if mark
                        .relations
                        .iter()
                        .any(|name| touched.contains(name.as_str()))
                    {
                        continue;
                    }
                    if !confirmed && mark.kind != MarkKind::Syntax {
                        held_back = true;
                        continue;
                    }
                    let start = numbered.piece.body.start;
                    let place = |at| position(document.position(start + at, self.encoding));
                    marks.push(json!({
                        "range": Range {
                            start: place(mark.at.start),
                            end: place(mark.at.end),
                        },
                        "severity": 1,
                        "source": "querent",
                        "code": mark.kind.as_str(),
                        "message": mark.message,
                    }));
                }
            }
            if marks.is_empty() && !open.marked {
                return held_back;
            }
            open.marked = !marks.is_empty();
            (open.version, marks)
        };
        self.publish(uri, version, &marks).await;
        held_back
    }

    async fn publish(&self, uri: &str, version: Option<i64>, marks: &[Value]) {
        let params = marks_of(uri, version, marks);
        self.host
            .notify("textDocument/publishDiagnostics", params)
            .await;
    }

    /// Loads the catalog again before something is called missing.
    async fn confirm(self: &Arc<Self>, connection: &str) {
        let worked = self.host.catalog(connection, true).await.is_ok();
        let now = Instant::now();
        lock(&self.shared.confirmed).insert(connection.to_owned(), (now, worked));
        if worked {
            // Checks the buffers again, because the catalog is another one now.
            self.load(connection).await;
        }
    }
}

/// What an analysis needs.
struct Work {
    connection: String,
    dialect: Dialect,
    index: Option<Arc<Index>>,
    outdated: bool,
    /// With their numbers.
    statements: Vec<(u64, String)>,
}

/// The rules for buffers without a connection.
const WITHOUT_CONNECTION: DatabaseKind = DatabaseKind::Postgres;

impl Shared {
    /// The index of a catalog, or `None` for a database without SQL.
    fn index(
        &self,
        catalog: Arc<querent_core::catalog::Catalog>,
        kind: DatabaseKind,
    ) -> Option<Arc<Index>> {
        // Held while the index is made, so that others wait for it instead of making their own.
        let mut indexes = lock(&self.indexes);
        indexes.retain(|index| index.strong_count() > 0);
        let known = indexes.iter().filter_map(Weak::upgrade);
        let mut same = known.filter(|index| Arc::ptr_eq(index.catalog(), &catalog));
        if let Some(index) = same.next() {
            return Some(index);
        }
        let index = Arc::new(Index::new(catalog, kind)?);
        indexes.push(Arc::downgrade(&index));
        Some(index)
    }

    /// False when somebody has done it a moment ago or is doing it. Notes that the caller will.
    fn may_confirm(&self, connection: &str) -> bool {
        let mut confirmed = lock(&self.confirmed);
        let recent = confirmed
            .get(connection)
            .is_some_and(|(at, _)| at.elapsed() < FRESH);
        if !recent {
            confirmed.insert(connection.to_owned(), (Instant::now(), false));
        }
        !recent
    }

    fn is_confirmed(&self, connection: &str) -> bool {
        let confirmed = lock(&self.confirmed);
        confirmed
            .get(connection)
            .is_some_and(|(at, worked)| *worked && at.elapsed() < FRESH)
    }
}

impl State {
    fn document(&self, uri: &str) -> Result<&Open, RpcError> {
        self.documents.get(uri).ok_or_else(|| {
            let message = "this document isn't open. Send `textDocument/didOpen` first";
            RpcError::new(code::INVALID_PARAMS, message)
        })
    }

    /// The document, unless it has changed since.
    fn current(&mut self, uri: &str, generation: u64) -> Option<&mut Open> {
        let open = self.documents.get_mut(uri)?;
        (open.generation == generation).then_some(open)
    }

    fn uris(&self, connection: &str) -> Vec<String> {
        let attached = self.attached.iter();
        let uris = attached.filter(|(_, name)| *name == connection);
        uris.map(|(uri, _)| uri.clone()).collect()
    }

    fn dialect(&self, uri: &str) -> Option<Dialect> {
        let known = self
            .attached
            .get(uri)
            .and_then(|name| self.connections.get(name));
        let kind = known.and_then(|known| known.kind);
        Dialect::of(kind.unwrap_or(WITHOUT_CONNECTION))
    }

    /// Splits a buffer by the rules of its database, and forgets what others have said about it.
    fn use_dialect(&mut self, uri: &str) {
        let dialect = self.dialect(uri);
        if let Some(open) = self.documents.get_mut(uri) {
            open.document.set_dialect(dialect);
            open.checked.clear();
        }
    }

    fn forget_unused(&mut self) {
        let used: HashSet<&String> = self.attached.values().collect();
        self.connections.retain(|name, _| used.contains(name));
    }
}

fn statement_at(
    document: &Document,
    at: Position,
    encoding: Encoding,
    kind: DatabaseKind,
) -> StatementAtAnswer {
    let piece = document.statement_at(offset(document, at, encoding))?;
    let text = &document.text()[piece.body.clone()];
    Some(StatementAtResult {
        range: Range {
            start: position(document.position(piece.body.start, encoding)),
            end: position(document.position(piece.body.end, encoding)),
        },
        text: text.to_owned(),
        class: classify(text, kind),
    })
}

fn offset(document: &Document, at: Position, encoding: Encoding) -> usize {
    document.offset(at.line as usize, at.character as usize, encoding)
}

fn position((line, column): (usize, usize)) -> Position {
    let number = |number| u32::try_from(number).unwrap_or(u32::MAX);
    Position {
        line: number(line),
        character: number(column),
    }
}

fn marks_of(uri: &str, version: Option<i64>, marks: &[Value]) -> Value {
    let mut params = json!({"uri": uri, "diagnostics": marks});
    if let Some(version) = version {
        params["version"] = json!(version);
    }
    params
}

/// Cuts a long text and closes its code block.
fn shorten(text: &str) -> String {
    let mut lines = text.lines();
    let mut short: Vec<&str> = lines.by_ref().take(HOVER_LINES).collect();
    let more = lines.count();
    if more == 0 {
        return text.to_owned();
    }
    let open = short.iter().filter(|line| line.starts_with("```")).count() % 2 == 1;
    if open {
        short.push("```");
    }
    format!("{}\n\n… {more} more lines", short.join("\n"))
}
