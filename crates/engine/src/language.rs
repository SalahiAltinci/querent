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
        Attach, AttachParams, Empty, FillProblem, FillStatement, FilledPlace, FilledStatement,
        ParameterInfo, Position, Range, StatementAt, StatementAtParams, StatementAtResult,
        StatementsParams, TableAt, TableAtResult,
    },
};
use querent_sql::{
    Completions, Dialect, Document, Edit, Encoding, Index, Item, ItemKind, KeywordCase, Mark,
    MarkKind, Style, changes_every_row, check, classify, complete, fill, holds_password, hover,
    may_commit, parameters, table_at, touched, transaction_step,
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

/// Nobody reads more marks in one buffer.
const MOST_MARKS: usize = 500;

/// What the language servers of all clients have in common.
#[derive(Default)]
pub struct Shared {
    /// One index can take a lot of memory, so everybody uses the same. It goes away with the last
    /// one who does.
    indexes: Mutex<Vec<Weak<Index>>>,
    /// By connection. Whoever holds the inner lock loads the catalog to be sure that something is
    /// missing, and the others wait for the answer.
    confirmed: Mutex<HashMap<String, Arc<AsyncMutex<Option<Confirmed>>>>>,
    /// What sessions have created that no other session can see, by connection and session.
    unseen: Mutex<HashMap<(String, u64), HashSet<String>>>,
}

/// The last look at the database before something was called missing.
#[derive(Clone, Copy)]
struct Confirmed {
    at: Instant,
    worked: bool,
}

/// The tables that only one session can see, because its transaction is still open or because
/// they are temporary. The catalog comes from another session and lacks them.
#[derive(Default)]
pub struct Unseen {
    in_transaction: HashSet<String>,
    temporary: HashSet<String>,
}

impl Unseen {
    /// Notes a statement that has changed the schema.
    pub fn ran(&mut self, sql: &str, kind: DatabaseKind) {
        let Some(dialect) = Dialect::of(kind) else {
            return;
        };
        let names = touched(sql, dialect);
        let words = || sql.split_whitespace().take(20);
        let is = |word: &str, wanted: &str| word.eq_ignore_ascii_case(wanted);
        if words().any(|word| is(word, "temporary") || is(word, "temp")) {
            self.temporary.extend(names.iter().cloned());
        } else if words().next().is_some_and(|word| is(word, "drop")) {
            for name in &names {
                self.temporary.remove(name);
            }
        }
        self.in_transaction.extend(names);
    }

    /// From now on everybody sees what isn't temporary.
    pub fn transaction_ended(&mut self) {
        self.in_transaction.clear();
    }

    fn names(&self) -> HashSet<String> {
        let names = self.in_transaction.union(&self.temporary);
        names.cloned().collect()
    }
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
    /// The last connection of buffers that are closed. Editors close and open a buffer when its
    /// file has changed on disk, and say nothing about the connection then.
    closed: HashMap<String, String>,
    connections: HashMap<String, Known>,
    /// The buffers for which the editor shows marks. They outlast the buffer until somebody has
    /// taken them away.
    marked: HashSet<String>,
    /// Goes on over all buffers, so that a buffer that is opened again never gets the number of
    /// an analysis from before.
    generations: u64,
}

/// An open buffer.
struct Open {
    document: Document,
    version: Option<i64>,
    /// Another number after each change, so that an analysis knows when it is outdated.
    generation: u64,
    /// By the numbers of the statements.
    checked: HashMap<u64, Arc<Checked>>,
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
    /// Counts what was heard of changes in the database.
    changes: u64,
    /// How many of them the index knows of.
    seen: u64,
    /// Held while the index is loaded. Of two loads side by side, the one with the older catalog
    /// could end last.
    loading: Arc<AsyncMutex<()>>,
}

impl Known {
    /// Something has changed since the index was made.
    fn is_outdated(&self) -> bool {
        self.changes != self.seen
    }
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
                "documentFormattingProvider": true,
                "documentRangeFormattingProvider": true,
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

    /// How this client counts the characters of a line.
    pub fn encoding(&self) -> Encoding {
        self.inner.encoding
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
            TableAt::NAME => {
                let snapshot = read(params).and_then(|params: StatementAtParams| {
                    inner.snapshot(&PositionParams {
                        text_document: DocumentId {
                            uri: params.uri,
                            version: None,
                        },
                        position: params.position,
                    })
                });
                let inner = Arc::clone(inner);
                Box::pin(async move { inner.table_at(snapshot?).await })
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
            "textDocument/formatting" | "textDocument/rangeFormatting" => {
                let request = read(params).and_then(|params| inner.to_format(params));
                let inner = Arc::clone(inner);
                Box::pin(async move { inner.format(request?).await })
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
        let restored = {
            let mut state = self.state();
            let last = state.closed.remove(&uri);
            let restored = last.filter(|_| !state.attached.contains_key(&uri));
            if let Some(connection) = &restored {
                state.attached.insert(uri.clone(), connection.clone());
                state.connections.entry(connection.clone()).or_default();
            }
            let dialect = state.dialect(&uri);
            let open = Open {
                document: Document::new(text, dialect),
                version,
                generation: state.next_generation(),
                checked: HashMap::new(),
            };
            state.documents.insert(uri.clone(), open);
            restored
        };
        self.check_later(uri.clone());
        if let Some(connection) = restored {
            self.listen();
            let inner = Arc::clone(self);
            self.host.spawn(async move {
                // Nobody has asked, so nobody waits for an error. The buffer has no connection
                // then, as after an attempt to attach it.
                let _ = inner.attached(AttachParams { uri, connection }).await;
            });
        }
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
        state.documents.remove(&uri);
        if let Some(connection) = state.attached.remove(&uri) {
            state.closed.insert(uri.clone(), connection);
        }
        state.forget_unused();
        drop(state);
        let inner = Arc::clone(self);
        self.host.spawn(async move {
            let _alone = inner.publishing.lock().await;
            let left = {
                let mut state = inner.state();
                // When it is open again, the next check takes care of them.
                !state.documents.contains_key(&uri) && state.marked.remove(&uri)
            };
            if left {
                inner.publish(&uri, None, &[]).await;
            }
        });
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
        state.closed.remove(&uri);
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
        let loading = Arc::clone(&self.state().connections.get(connection)?.loading);
        let _alone = loading.lock().await;
        let (old, changes) = {
            let state = self.state();
            let known = state.connections.get(connection)?;
            (known.index.clone(), known.changes)
        };
        let catalog = self.host.catalog(connection, false).await.ok()?;
        let index = match old.filter(|index| Arc::ptr_eq(index.catalog(), &catalog)) {
            Some(index) => index,
            None => {
                let shared = Arc::clone(&self.shared);
                // For a large database this takes a while.
                let index = tokio::task::spawn_blocking(move || shared.index(catalog, kind));
                index.await.ok()??
            }
        };
        let mut state = self.state();
        let known = state.connections.get_mut(connection)?;
        // Meanwhile it can have been forgotten and attached again, or mean another database.
        if !Arc::ptr_eq(&known.loading, &loading) || known.kind != Some(kind) {
            return None;
        }
        let old = known.index.replace(Arc::clone(&index));
        let is_new = old.is_none_or(|old| !Arc::ptr_eq(&old, &index));
        let was_outdated = known.is_outdated();
        known.seen = changes;
        if is_new || was_outdated {
            let uris = state.uris(connection);
            if is_new {
                uris.iter().for_each(|uri| state.forget_checks(uri));
            }
            drop(state);
            uris.into_iter().for_each(|uri| self.check_later(uri));
        }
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
                            known.changes += 1;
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
        self.known_so_far(connection).await.0
    }

    /// The same, and whether it is still loading after that moment.
    async fn known_so_far(self: &Arc<Self>, connection: Option<&str>) -> (Known, bool) {
        let Some(connection) = connection else {
            return (Known::default(), false);
        };
        let known = self.state().connections.get(connection).cloned();
        let known = known.unwrap_or_default();
        if known.index.is_some() {
            return (known, false);
        }
        let is_over = timeout(PATIENCE, self.load(connection)).await.is_ok();
        let known = self.state().connections.get(connection).cloned();
        let known = known.unwrap_or_default();
        let is_loading = !is_over && known.index.is_none();
        (known, is_loading)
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
        let index = known.index.as_deref();
        let Completions {
            items,
            replace,
            incomplete,
            chosen,
        } = match Dialect::of(known.kind.unwrap_or(WITHOUT_CONNECTION)) {
            Some(dialect) => complete(&snapshot.text, snapshot.offset, dialect, index),
            None => querent_sql::redis::complete(&snapshot.text, snapshot.offset),
        };
        let range = self.range(&snapshot, replace);
        let mut items: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(order, item)| self.item(order, item, range))
            .collect();
        if let Some(first) = items.first_mut().filter(|_| chosen) {
            first["preselect"] = json!(true);
        }
        // Where no word has begun, the first letter can change what fits and what is chosen.
        let incomplete = incomplete || !chosen && range.start == range.end;
        // The catalog may be there when the next letter comes.
        let waiting = snapshot.connection.is_some()
            && index.is_none()
            // Redis has no catalog for completion. An unknown kind may still turn out to.
            && known.kind != Some(DatabaseKind::Redis);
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
            let definition = self.host.definition(connection, object.clone());
            let sql = match timeout(DEFINITION, definition).await {
                Ok(sql) => sql.ok(),
                // It still arrives, and is there for the next time.
                Err(_) => self.host.kept_definition(connection, &object).await,
            };
            if let Some(sql) = sql {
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

    async fn table_at(self: Arc<Self>, snapshot: Snapshot) -> Answer {
        let (known, is_loading) = self.known_so_far(snapshot.connection.as_deref()).await;
        let dialect = known.kind.and_then(Dialect::of);
        let found = match (dialect, known.index) {
            (Some(dialect), Some(index)) => {
                table_at(&snapshot.text, snapshot.offset, dialect, &index).map(TableAtResult::Found)
            }
            // Redis has no tables.
            _ if is_loading && known.kind != Some(DatabaseKind::Redis) => {
                Some(TableAtResult::Reading { reading: true })
            }
            _ => None,
        };
        raw(&found)
    }

    // Marks

    /// Looks for mistakes when the buffer hasn't changed for a moment.
    fn check_later(self: &Arc<Self>, uri: String) {
        let generation = {
            let mut state = self.state();
            let generation = state.next_generation();
            let Some(open) = state.documents.get_mut(&uri) else {
                return;
            };
            open.generation = generation;
            generation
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
        } else if doubtful && self.confirm(&connection).await {
            // Also when another client has asked the database, and this one has heard nothing.
            self.check_later(uri.to_owned());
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
        let outdated = known.is_outdated();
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
            outdated,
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
            let connection = state.attached.get(uri);
            let unseen = connection.map(|name| self.shared.unseen(name));
            let unseen = unseen.unwrap_or_default();
            let Some(open) = state.current(uri, generation) else {
                return false;
            };
            let touched = open.checked.values().flat_map(|checked| &checked.touched);
            let touched: HashSet<&str> = touched.chain(&unseen).map(String::as_str).collect();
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
                    if marks.len() == MOST_MARKS {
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
            let version = open.version;
            let marked = state.marked.remove(uri);
            if marks.is_empty() && !marked {
                return held_back;
            }
            if !marks.is_empty() {
                state.marked.insert(uri.to_owned());
            }
            (version, marks)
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

    /// Loads the catalog again before something is called missing, unless somebody has done it a
    /// moment ago. Returns whether that worked.
    async fn confirm(self: &Arc<Self>, connection: &str) -> bool {
        let confirmed = self.shared.confirmed(connection);
        // When the client goes away here, the next one takes its turn.
        let mut last = confirmed.lock().await;
        let worked = match last.filter(|last| last.at.elapsed() < FRESH) {
            Some(last) => last.worked,
            None => {
                let at = Instant::now();
                let worked = self.host.catalog(connection, true).await.is_ok();
                *last = Some(Confirmed { at, worked });
                worked
            }
        };
        drop(last);
        if worked {
            self.load(connection).await;
        }
        worked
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

    fn confirmed(&self, connection: &str) -> Arc<AsyncMutex<Option<Confirmed>>> {
        let mut confirmed = lock(&self.confirmed);
        Arc::clone(confirmed.entry(connection.to_owned()).or_default())
    }

    fn is_confirmed(&self, connection: &str) -> bool {
        // Nobody knows yet while somebody is asking.
        let confirmed = self.confirmed(connection);
        let last = confirmed.try_lock().ok().and_then(|last| *last);
        last.is_some_and(|last| last.worked && last.at.elapsed() < FRESH)
    }

    /// Notes what only this session can see. Returns whether that is news.
    pub fn set_unseen(&self, connection: &str, session: u64, unseen: &Unseen) -> bool {
        let names = unseen.names();
        let mut all = lock(&self.unseen);
        let key = (connection.to_owned(), session);
        if names.is_empty() {
            return all.remove(&key).is_some();
        }
        let old = all.insert(key, names.clone());
        old.is_none_or(|old| old != names)
    }

    fn unseen(&self, connection: &str) -> HashSet<String> {
        let all = lock(&self.unseen);
        let here = all.iter().filter(|((name, _), _)| name == connection);
        here.flat_map(|(_, names)| names).cloned().collect()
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

    fn next_generation(&mut self) -> u64 {
        self.generations += 1;
        self.generations
    }

    /// Forgets what was found in a buffer, also what an analysis that still runs will find.
    fn forget_checks(&mut self, uri: &str) {
        let generation = self.next_generation();
        if let Some(open) = self.documents.get_mut(uri) {
            open.checked.clear();
            open.generation = generation;
        }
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
        }
        self.forget_checks(uri);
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
    let range = Range {
        start: position(document.position(piece.body.start, encoding)),
        end: position(document.position(piece.body.end, encoding)),
    };
    Some(described(text, range, kind))
}

fn described(text: &str, range: Range, kind: DatabaseKind) -> StatementAtResult {
    let parameters = parameters(text, kind).into_iter();
    StatementAtResult {
        range,
        text: text.to_owned(),
        class: classify(text, kind),
        every_row: changes_every_row(text, kind),
        may_commit: may_commit(text, kind),
        step: transaction_step(text, kind),
        parameters: parameters
            .map(|found| ParameterInfo {
                name: found.name,
                shared: found.shared,
                list: found.list,
            })
            .collect(),
        secret: holds_password(text, kind),
    }
}

/// Puts the values of a client into its statements.
pub fn filled(
    statements: Vec<FillStatement>,
    encoding: Encoding,
    kind: DatabaseKind,
) -> Vec<FilledStatement> {
    let one = |FillStatement { text, values }| {
        let values: Vec<Option<&str>> = values.iter().map(Option::as_deref).collect();
        let found = fill(&text, kind, &values);
        let characters = |text: &str, at: usize| text[..at].chars().count();
        let places = found.places.iter().map(|place| FilledPlace {
            parameter: place.parameter,
            start: characters(&found.text, place.at.start),
            end: characters(&found.text, place.at.end),
            source_start: characters(&text, place.source.start),
            source_end: characters(&text, place.source.end),
        });
        let places = places.collect();
        let problems = found.problems.into_iter();
        let end = found.text.len();
        let whole = Document::new(found.text, Dialect::of(kind));
        let range = Range {
            start: Position::default(),
            end: position(whole.position(end, encoding)),
        };
        let mut statement = described(whole.text(), range, kind);
        // The name of a parameter can be all that says so, as in `values (:password)`, and it is gone.
        statement.secret |= !values.is_empty() && holds_password(&format!("{text}\n'x'"), kind);
        FilledStatement {
            statement,
            places,
            needs_escapes: found.needs_escapes,
            problems: problems
                .map(|(parameter, message)| FillProblem { parameter, message })
                .collect(),
        }
    };
    statements.into_iter().map(one).collect()
}

/// The statements of a text that a client has sent, or a part of it.
pub fn statements(
    params: StatementsParams,
    encoding: Encoding,
    kind: DatabaseKind,
) -> Vec<StatementAtResult> {
    let whole = Document::new(params.text, Dialect::of(kind));
    if let Some(at) = params.position {
        return statement_at(&whole, at, encoding, kind)
            .into_iter()
            .collect();
    }
    let (start, document) = match params.range {
        None => (Position::default(), whole),
        Some(range) => {
            let start = offset(&whole, range.start, encoding);
            let end = offset(&whole, range.end, encoding).max(start);
            let part = whole.text()[start..end].to_owned();
            let start = position(whole.position(start, encoding));
            (start, Document::new(part, Dialect::of(kind)))
        }
    };
    let place = |at| {
        let Position { line, character } = position(document.position(at, encoding));
        Position {
            line: start.line + line,
            // Only the first line of the part can begin in the middle of one.
            character: if line == 0 {
                start.character + character
            } else {
                character
            },
        }
    };
    let pieces = document.pieces().iter().map(|numbered| &numbered.piece);
    let statements = pieces.filter(|piece| !piece.is_empty()).map(|piece| {
        let text = &document.text()[piece.body.clone()];
        let range = Range {
            start: place(piece.body.start),
            end: place(piece.body.end),
        };
        described(text, range, kind)
    });
    statements.collect()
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

// Formatting

/// A larger document would take too much memory of the engine, which everybody shares.
const LARGEST_FORMATTED: usize = 16 << 20;

/// More single changes than this become one, which an editor applies much faster.
const MOST_EDITS: usize = 5000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatParams {
    text_document: DocumentId,
    /// Missing for the whole document.
    range: Option<Range>,
    options: FormatOptions,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatOptions {
    tab_size: u32,
    insert_spaces: bool,
    /// Querent's plugin adds these two: the protocol has no place for them.
    text_width: Option<u32>,
    keyword_case: Option<String>,
}

/// A document to format, as it was when the request came.
struct ToFormat {
    connection: Option<String>,
    text: String,
    range: Option<Range>,
    style: Style,
}

impl Inner {
    fn to_format(&self, params: FormatParams) -> Result<ToFormat, RpcError> {
        let state = self.state();
        let uri = &params.text_document.uri;
        let options = params.options;
        let keywords = match options.keyword_case.as_deref() {
            None | Some("keep") => KeywordCase::Keep,
            Some("upper") => KeywordCase::Upper,
            Some("lower") => KeywordCase::Lower,
            Some(_) => {
                let message = "`keywordCase` is `keep`, `upper` or `lower`";
                return Err(RpcError::new(code::INVALID_PARAMS, message));
            }
        };
        let document = &state.document(uri)?.document;
        if document.text().len() > LARGEST_FORMATTED {
            let message = "this document is too large to format. `querent format` has no limit";
            return Err(RpcError::new(code::INVALID_PARAMS, message));
        }
        let width = options.text_width.filter(|&width| width > 0);
        let style = Style {
            width: width.map_or(Style::default().width, |width| width as usize),
            tab_size: options.tab_size as usize,
            spaces: options.insert_spaces,
            keywords,
        };
        Ok(ToFormat {
            connection: state.attached.get(uri).cloned(),
            text: document.text().to_owned(),
            range: params.range,
            style,
        })
    }

    async fn format(self: Arc<Self>, request: ToFormat) -> Answer {
        // Without the kind of the database, only what means the same to all of them changes.
        let kind = match &request.connection {
            Some(name) => self.learn_kind(name).await.ok(),
            None => None,
        };
        let dialect = match kind {
            Some(kind) => match Dialect::of(kind) {
                Some(dialect) => dialect,
                // Redis has no SQL.
                None => return raw(&Vec::<Value>::new()),
            },
            None => Dialect::Postgres,
        };
        let encoding = self.encoding;
        let work = move || format_edits(request, dialect, kind.is_some(), encoding);
        let edits = tokio::task::spawn_blocking(work).await;
        let failed = |_| RpcError::new(code::INTERNAL_ERROR, "formatting has failed");
        raw(&edits.map_err(failed)?)
    }
}

/// The changes that format a document, as the protocol wants them.
fn format_edits(
    request: ToFormat,
    dialect: Dialect,
    known: bool,
    encoding: Encoding,
) -> Vec<Value> {
    let text = request.text;
    // Only for the positions.
    let document = Document::new(text.clone(), None);
    let range = request.range.map(|range| {
        offset(&document, range.start, encoding)..offset(&document, range.end, encoding)
    });
    let mut edits = querent_sql::format(&text, dialect, known, range, &request.style).edits;
    if edits.len() > MOST_EDITS
        && let (Some(first), Some(last)) = (edits.first(), edits.last())
    {
        let changed = first.range.start..last.range.end;
        let new = querent_sql::apply(&text, &edits);
        let end = new.len() - (text.len() - changed.end);
        edits = vec![Edit {
            range: changed.clone(),
            text: new[changed.start..end].to_owned(),
        }];
    }
    let place = |at| position(document.position(at, encoding));
    let edits = edits.into_iter().map(|edit| {
        let range = Range {
            start: place(edit.range.start),
            end: place(edit.range.end),
        };
        json!({"range": range, "newText": edit.text})
    });
    edits.collect()
}
