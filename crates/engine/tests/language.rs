//! The language server, the way an editor uses it.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::VecDeque,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use common::{Recorder, TestEngine, open, run, usual_store};
use querent_core::{DatabaseKind, Secret, StatementClass};
use querent_protocol::{Client, ClientKind, FrameReader, code, encode, methods::*};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    net::unix::{OwnedReadHalf, OwnedWriteHalf},
    sync::Semaphore,
    time::{sleep, timeout},
};

const URI: &str = "file:///a.sql";

struct Editor {
    reader: FrameReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    next: u64,
    marks: VecDeque<Value>,
    capabilities: Value,
}

impl Editor {
    async fn start(engine: &TestEngine) -> Self {
        let general = json!({"positionEncodings": ["utf-16", "utf-8"]});
        let item = json!({"snippetSupport": true});
        let document = json!({"completion": {"completionItem": item}});
        Self::with(
            engine,
            json!({"general": general, "textDocument": document}),
        )
        .await
    }

    async fn with(engine: &TestEngine, capabilities: Value) -> Self {
        Self::with_options(engine, capabilities, json!({})).await
    }

    async fn with_options(engine: &TestEngine, capabilities: Value, options: Value) -> Self {
        let (reader, writer) = engine.stream().await.into_split();
        let mut editor = Self {
            reader: FrameReader::new(reader),
            writer,
            next: 0,
            marks: VecDeque::new(),
            capabilities: Value::Null,
        };
        let params = json!({
            "processId": null,
            "rootUri": null,
            "capabilities": capabilities,
            "initializationOptions": options,
        });
        let answer = editor.request("initialize", params).await;
        editor.capabilities = answer["result"]["capabilities"].clone();
        editor.notify("initialized", json!({})).await;
        editor
    }

    async fn send(&mut self, message: Value) {
        let frame = encode(&message).unwrap();
        self.writer.write_all(&frame).await.unwrap();
    }

    async fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    async fn receive(&mut self) -> Value {
        let frame = timeout(Duration::from_secs(30), self.reader.next()).await;
        let frame = frame.expect("a message in time").unwrap().unwrap();
        serde_json::from_slice(&frame).unwrap()
    }

    /// The whole answer, which can be an error.
    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let message = self.receive().await;
            if message["id"] == id {
                return message;
            }
            self.marks.push_back(message["params"].clone());
        }
    }

    /// The next marks that are published.
    async fn marks(&mut self) -> Value {
        if let Some(marks) = self.marks.pop_front() {
            return marks;
        }
        let message = self.receive().await;
        assert_eq!(message["method"], "textDocument/publishDiagnostics");
        message["params"].clone()
    }

    async fn open(&mut self, text: &str) {
        let document = json!({"uri": URI, "languageId": "sql", "version": 1, "text": text});
        self.notify("textDocument/didOpen", json!({"textDocument": document}))
            .await;
    }

    async fn close(&mut self) {
        let document = json!({"textDocument": {"uri": URI}});
        self.notify("textDocument/didClose", document).await;
    }

    /// Replaces a range in one line.
    async fn change(&mut self, version: i64, line: u32, range: (u32, u32), text: &str) {
        let place = |character| json!({"line": line, "character": character});
        let range = json!({"start": place(range.0), "end": place(range.1)});
        let params = json!({
            "textDocument": {"uri": URI, "version": version},
            "contentChanges": [{"range": range, "text": text}],
        });
        self.notify("textDocument/didChange", params).await;
    }

    async fn attach(&mut self, connection: &str) -> Value {
        let params = json!({"uri": URI, "connection": connection});
        self.request("querent/attach", params).await
    }

    async fn at(&mut self, method: &str, line: u32, character: u32) -> Value {
        let params = json!({
            "textDocument": {"uri": URI},
            "position": {"line": line, "character": character},
        });
        let answer = self.request(method, params).await;
        assert!(answer["error"].is_null(), "{answer}");
        answer["result"].clone()
    }

    async fn statement_at(&mut self, line: u32, character: u32) -> Value {
        let position = json!({"line": line, "character": character});
        let params = json!({"uri": URI, "position": position});
        self.request("querent/statementAt", params).await
    }

    async fn labels(&mut self, line: u32, character: u32) -> Vec<String> {
        let list = self.at("textDocument/completion", line, character).await;
        let items = list["items"].as_array().unwrap().iter();
        items
            .map(|item| item["label"].as_str().unwrap().to_owned())
            .collect()
    }

    /// Nothing more is published for a while.
    async fn is_quiet(&mut self) -> bool {
        self.marks.is_empty()
            && timeout(Duration::from_millis(700), self.reader.next())
                .await
                .is_err()
    }
}

fn messages(marks: &Value) -> Vec<&str> {
    let list = marks["diagnostics"].as_array().unwrap().iter();
    list.map(|mark| mark["message"].as_str().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn completion_follows_what_is_typed() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    assert_eq!(editor.capabilities["positionEncoding"], "utf-8");
    assert_eq!(editor.capabilities["textDocumentSync"]["change"], 2);

    editor.open("select 1;\nselect  from orders o;\n").await;
    assert!(editor.attach("demo").await["error"].is_null());
    editor.change(2, 1, (7, 7), "o.").await;
    let list = editor.at("textDocument/completion", 1, 9).await;
    assert_eq!(list["isIncomplete"], false);
    let first = &list["items"][0];
    assert_eq!(first["label"], "id");
    assert_eq!(first["sortText"], "0000");
    assert_eq!(first["textEdit"]["newText"], "id");
    let place = json!({"line": 1, "character": 9});
    assert_eq!(
        first["textEdit"]["range"],
        json!({"start": place, "end": place})
    );

    editor.change(3, 1, (9, 9), "cust").await;
    assert_eq!(editor.labels(1, 13).await, ["customer_id"]);
    editor.change(4, 1, (7, 13), "coun").await;
    let list = editor.at("textDocument/completion", 1, 11).await;
    let count = &list["items"][0];
    assert_eq!(count["textEdit"]["newText"], "count($0)");
    assert_eq!(count["insertTextFormat"], 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_editor_without_utf_8_and_snippets_gets_what_it_understands() {
    let engine = TestEngine::start();
    let mut editor = Editor::with(&engine, json!({})).await;
    assert_eq!(editor.capabilities["positionEncoding"], "utf-16");
    editor.attach("demo").await;
    editor.open("select '😀ä', coun, nope from orders").await;
    // The emoji counts as two, as an editor with UTF-16 sees it.
    let list = editor.at("textDocument/completion", 0, 18).await;
    let count = &list["items"][0];
    assert_eq!(count["textEdit"]["newText"], "count");
    assert_eq!(count["textEdit"]["range"]["start"]["character"], 14);
    let marks = loop {
        let marks = editor.marks().await;
        if messages(&marks).len() == 2 {
            break marks;
        }
    };
    assert_eq!(marks["diagnostics"][1]["range"]["start"]["character"], 20);
    assert_eq!(marks["diagnostics"][1]["range"]["end"]["character"], 24);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_connection_there_are_only_keywords_and_no_marks() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.open("sel;\nselect * from nowhere wehre;").await;
    assert_eq!(editor.labels(0, 3).await, ["select"]);
    assert_eq!(editor.at("textDocument/hover", 1, 16).await, Value::Null);
    assert!(editor.is_quiet().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn marks_appear_when_the_user_pauses_and_go_away_with_the_mistake() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    editor
        .open("select id\nfrom ordrs;\nselect * form orders;")
        .await;
    // The mistake in the grammar is certain without looking into the database again.
    let marks = editor.marks().await;
    assert_eq!(
        messages(&marks),
        ["`form` doesn't fit here. Did you mean `from`?"]
    );
    let marks = editor.marks().await;
    assert_eq!(marks["uri"], URI);
    assert_eq!(marks["version"], 1);
    assert_eq!(
        messages(&marks),
        [
            "There is no table or view `ordrs`. Did you mean `orders`?",
            "`form` doesn't fit here. Did you mean `from`?"
        ]
    );
    let mark = &marks["diagnostics"][0];
    assert_eq!(mark["code"], "missing-table");
    assert_eq!(mark["range"]["start"], json!({"line": 1, "character": 5}));
    assert_eq!(mark["range"]["end"], json!({"line": 1, "character": 10}));

    editor.change(2, 1, (8, 8), "e").await;
    editor.change(3, 2, (9, 13), "from").await;
    let marks = editor.marks().await;
    assert_eq!((messages(&marks).len(), &marks["version"]), (0, &json!(3)));
    assert!(editor.is_quiet().await);

    // Closing the buffer takes its marks along.
    editor.change(4, 0, (7, 9), "nope").await;
    assert_eq!(messages(&editor.marks().await).len(), 1);
    editor.close().await;
    assert_eq!(messages(&editor.marks().await).len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_buffer_that_is_opened_again_keeps_its_connection_but_not_its_marks() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    editor.open("select * form orders;").await;
    assert_eq!(messages(&editor.marks().await).len(), 1);
    // What an editor sends when the file has changed on disk.
    editor.close().await;
    editor.open("select o. from orders o;").await;
    let labels = editor.labels(0, 9).await;
    assert!(labels.contains(&"customer_id".to_owned()), "{labels:?}");
    let marks = editor.marks().await;
    assert_eq!(messages(&marks).len(), 0, "{marks}");
    assert!(editor.is_quiet().await);
    editor.close().await;
    editor.open("select * form orders;").await;
    assert_eq!(messages(&editor.marks().await).len(), 1);
    // Another connection counts more than the one from before.
    editor.close().await;
    let answer = editor.attach("nobody").await;
    assert_eq!(answer["error"]["code"], code::NOT_FOUND);
    editor.open("select * form orders;").await;
    assert_eq!(messages(&editor.marks().await).len(), 0);
    assert!(editor.is_quiet().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_client_learns_that_a_table_is_missing() {
    let engine = TestEngine::start();
    let mut one = Editor::start(&engine).await;
    let mut other = Editor::start(&engine).await;
    one.attach("other").await;
    other.attach("other").await;
    one.open("select * from ordrs;").await;
    other.open("select * from ordrs;").await;
    assert_eq!(messages(&one.marks().await).len(), 1);
    assert_eq!(messages(&other.marks().await).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_leaves_while_the_catalog_loads_blocks_nobody() {
    let gate = Arc::new(Semaphore::new(1));
    let recorder = Recorder {
        catalogs: Some(Arc::clone(&gate)),
        ..Recorder::default()
    };
    let engine = TestEngine::with(usual_store(), recorder, Duration::from_secs(60));
    let looks = || {
        let events = engine.recorder.events().into_iter();
        events.filter(|event| event == "catalog").count()
    };
    let mut leaving = Editor::start(&engine).await;
    leaving.attach("other").await;
    leaving.open("select * from ordrs;").await;
    // The second look, which finds the gate closed.
    let looked = async {
        while looks() < 2 {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(30), looked).await.unwrap();
    drop(leaving);
    sleep(Duration::from_millis(100)).await;
    gate.add_permits(10);
    let mut editor = Editor::start(&engine).await;
    editor.attach("other").await;
    editor.open("select * from ordrs;").await;
    assert_eq!(messages(&editor.marks().await).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_that_only_one_session_can_see_is_not_missing() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    editor.open("select * from parcels;").await;
    assert_eq!(messages(&editor.marks().await).len(), 1);

    // In an open transaction.
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "demo").await.unwrap();
    run(&client, session, "begin").await.unwrap();
    let create = "create table parcels (id int)";
    run(&client, session, create).await.unwrap();
    assert_eq!(messages(&editor.marks().await).len(), 0);
    run(&client, session, "rollback").await.unwrap();
    assert_eq!(messages(&editor.marks().await).len(), 1);

    // For as long as the session lives.
    let create = "create temporary table parcels (id int)";
    run(&client, session, create).await.unwrap();
    assert_eq!(messages(&editor.marks().await).len(), 0);
    run(&client, session, "begin").await.unwrap();
    run(&client, session, "commit").await.unwrap();
    assert!(editor.is_quiet().await);
    client
        .request::<Close>(CloseParams { session })
        .unwrap()
        .await
        .unwrap();
    assert_eq!(messages(&editor.marks().await).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_buffer_gets_only_as_many_marks_as_somebody_can_read() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    editor.open(&"select * form orders;\n".repeat(600)).await;
    assert_eq!(messages(&editor.marks().await).len(), 500);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_is_called_missing_only_after_another_look() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("other").await;
    engine.recorder.wait_for("catalog").await;
    editor.open("select * from ordrs;").await;
    assert_eq!(messages(&editor.marks().await).len(), 1);
    let looks = |events: Vec<String>| events.iter().filter(|event| *event == "catalog").count();
    assert_eq!(looks(engine.recorder.events()), 2);
    // The next mistake doesn't ask again.
    editor.change(2, 0, (14, 19), "custmers").await;
    let marks = editor.marks().await;
    assert!(messages(&marks)[0].contains("`custmers`"), "{marks}");
    assert_eq!(looks(engine.recorder.events()), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_that_the_file_creates_is_not_missing() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    editor
        .open("create table parcels (id int);\nselect id from parcels;")
        .await;
    assert!(editor.is_quiet().await);
    editor.change(2, 0, (13, 20), "letters").await;
    let marks = editor.marks().await;
    assert_eq!(messages(&marks), ["There is no table or view `parcels`"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn hover_shows_the_definition() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    editor.open("select o.customer_id\nfrom orders o;").await;
    let hover = editor.at("textDocument/hover", 1, 7).await;
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(
        text.starts_with("```sql\nCREATE TABLE shop.orders"),
        "{text}"
    );
    assert_eq!(hover["range"]["start"], json!({"line": 1, "character": 5}));
    assert_eq!(hover["range"]["end"], json!({"line": 1, "character": 11}));
    let hover = editor.at("textDocument/hover", 0, 12).await;
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("customer_id"), "{text}");
    assert_eq!(editor.at("textDocument/hover", 0, 2).await, Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_statement_at_a_position_comes_with_its_class() {
    let engine = TestEngine::start();
    let client: Client = engine.client(ClientKind::Editor).await;
    let text = "-- first\nselect 1;\n\ndelete\nfrom orders; -- done\n\n\n";
    let document = json!({"uri": URI, "languageId": "sql", "version": 1, "text": text});
    let params = json!({"textDocument": document});
    client.notify("textDocument/didOpen", params).unwrap();
    let at = |line, character| {
        let position = Position { line, character };
        let uri = URI.to_owned();
        let params = StatementAtParams { uri, position };
        client.request::<StatementAt>(params).unwrap()
    };
    let found = at(1, 3).await.unwrap().unwrap();
    assert_eq!(
        (found.text.as_str(), found.class),
        ("select 1", StatementClass::Read)
    );
    let found = at(4, 2).await.unwrap().unwrap();
    assert_eq!(found.text, "delete\nfrom orders");
    assert_eq!(found.class, StatementClass::Write);
    let place = |line, character| Position { line, character };
    let expected = Range {
        start: place(3, 0),
        end: place(4, 11),
    };
    assert_eq!(found.range, expected);
    assert_eq!(at(7, 0).await.unwrap(), None);
    let params = StatementAtParams {
        uri: "file:///other.sql".to_owned(),
        position: place(0, 0),
    };
    let error = common::rpc(client.request::<StatementAt>(params).unwrap().await);
    assert_eq!(error.code, code::INVALID_PARAMS);
}

#[tokio::test(flavor = "multi_thread")]
async fn attaching_to_nothing_says_so() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.open("select * form orders;").await;
    let answer = editor.attach("nobody").await;
    assert_eq!(answer["error"]["code"], code::NOT_FOUND);
    assert!(editor.is_quiet().await);
    // The buffer has no connection now, so the usual rules hold.
    let answer = editor.statement_at(0, 0).await;
    assert_eq!(answer["result"]["class"], "read", "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_attached_buffer_comes_to_life_when_the_key_is_unlocked() {
    let store = usual_store();
    store.locked.store(true, Ordering::SeqCst);
    let engine = TestEngine::with(store, Recorder::default(), Duration::from_secs(60));
    let mut editor = Editor::start(&engine).await;
    editor.open("select * from ordrs o where o.").await;
    assert_eq!(editor.attach("demo").await["error"]["code"], code::LOCKED);
    // Nobody knows yet by which rules to split.
    let answer = editor.statement_at(0, 0).await;
    assert_eq!(answer["error"]["code"], code::LOCKED);
    assert!(editor.labels(0, 30).await.is_empty());
    // So the editor asks again with the next letter, when the key may be unlocked.
    let list = editor.at("textDocument/completion", 0, 30).await;
    assert_eq!(list["isIncomplete"], true);

    let client = engine.client(ClientKind::Cli).await;
    let passphrase = Secret::new(common::PASSPHRASE.to_owned());
    let unlock = client.request::<Unlock>(UnlockParams { passphrase });
    unlock.unwrap().await.unwrap();
    editor.change(2, 0, (14, 19), "orders").await;
    for _ in 0..100 {
        if !editor.labels(0, 31).await.is_empty() {
            return;
        }
        sleep(Duration::from_millis(20)).await;
    }
    panic!("no completion after unlocking");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_the_schema_is_noticed() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("other").await;
    editor.open("select * from ordrs;").await;
    editor.marks().await;
    let before = engine.recorder.events().len();
    let client = engine.client(ClientKind::Cli).await;
    let session = open(&client, "other").await.unwrap();
    let _ = run(&client, session, "create table ordrs (id int)").await;
    let reloaded = async {
        loop {
            let events = engine.recorder.events();
            if events[before..].iter().any(|event| event == "catalog") {
                return;
            }
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(30), reloaded).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_have_no_use_for_a_language_server() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Agent).await;
    let position = Position {
        line: 0,
        character: 0,
    };
    let uri = URI.to_owned();
    let params = StatementAtParams { uri, position };
    let error = common::rpc(client.request::<StatementAt>(params).unwrap().await);
    assert_eq!(error.code, code::REFUSED);
}

/// Uses up the stack or the memory if a limit is missing, so it runs only in a virtual machine.
#[tokio::test(flavor = "multi_thread")]
async fn stress_the_engine_survives_queries_that_use_each_other() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    for from in ["t@ x", "t@ x, t@ y"] {
        for length in [30, 300, 5_000] {
            let mut text = "with t0 as (select 1 as a)".to_owned();
            for at in 1..length {
                let from = from.replace('@', &(at - 1).to_string());
                text += &format!(",\nt{at} as (select * from {from})");
            }
            text += &format!("\nselect  from t{};", length - 1);
            editor.open(&text).await;
            editor.at("textDocument/completion", length, 7).await;
            editor.at("textDocument/hover", length, 15).await;
            let answer = editor.statement_at(length, 3).await;
            assert_eq!(answer["result"]["class"], "read");
            editor.close().await;
        }
    }
}

/// Several clients that edit, close, open and attach at random while the schema changes. In the
/// end, each has the marks of its last text. Takes minutes, so it runs only in a virtual machine:
/// `scripts/vm.sh run 'QUERENT_STRESS=1 cargo test -p querent-engine --test language stress'`
#[tokio::test(flavor = "multi_thread")]
async fn stress_the_last_text_decides_about_the_marks() {
    if std::env::var_os("QUERENT_STRESS").is_none() {
        return;
    }
    let texts = [
        ("select * form orders;", 1),
        ("select * from orders;", 0),
        ("select * from ordrs;\nselect id from nowhere;", 2),
        ("select nope from orders;\nselect 1;", 1),
    ];
    for round in 0..150_u64 {
        let engine = TestEngine::start();
        let changes = async {
            let client = engine.client(ClientKind::Cli).await;
            for number in 0..40 {
                for connection in ["demo", "other"] {
                    let session = open(&client, connection).await.unwrap();
                    run(&client, session, "begin").await.unwrap();
                    let create = format!("create table t{number} (id int)");
                    run(&client, session, &create).await.unwrap();
                    run(&client, session, "commit").await.unwrap();
                }
                sleep(Duration::from_millis(30)).await;
            }
        };
        let clients = futures_util::future::join_all((0..4_u64).map(|number| {
            let engine = &engine;
            async move {
                let mut seed = round * 4 + number + 1;
                let mut random = move |below: u64| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed % below
                };
                let mut editor = Editor::start(engine).await;
                let mut last = 0;
                editor.attach("demo").await;
                editor.open(texts[0].0).await;
                for step in 0..30 {
                    match random(6) {
                        0 => {
                            editor.close().await;
                            last = random(4) as usize;
                            editor.open(texts[last].0).await;
                        }
                        1 => {
                            let connection = ["demo", "other"][random(2) as usize];
                            editor.attach(connection).await;
                        }
                        2 => sleep(Duration::from_millis(random(400))).await,
                        _ => {
                            last = random(4) as usize;
                            let params = json!({
                                "textDocument": {"uri": URI, "version": step},
                                "contentChanges": [{"text": texts[last].0}],
                            });
                            editor.notify("textDocument/didChange", params).await;
                        }
                    }
                }
                (editor, texts[last].1)
            }
        }));
        // Each change of the schema makes the marks wait again, so they count only after the last.
        let ((), clients) = tokio::join!(changes, clients);
        for (number, (mut editor, expected)) in clients.into_iter().enumerate() {
            let mut all = std::mem::take(&mut editor.marks);
            let marks = |all: &VecDeque<Value>| all.back().map_or(0, |last| messages(last).len());
            // They stay as they should be for a second, and on a busy computer they come late.
            let waited = Instant::now();
            loop {
                let next = timeout(Duration::from_secs(1), editor.reader.next()).await;
                if let Ok(frame) = next {
                    let message: Value = serde_json::from_slice(&frame.unwrap().unwrap()).unwrap();
                    all.push_back(message["params"].clone());
                } else if marks(&all) == expected || waited.elapsed() > Duration::from_secs(30) {
                    break;
                }
            }
            let marks = marks(&all);
            assert_eq!(marks, expected, "round {round}, client {number}: {all:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_gets_nothing_from_the_language_server() {
    let engine = TestEngine::start();
    let options = json!({"client": "agent"});
    let mut agent = Editor::with_options(&engine, json!({}), options).await;
    assert_eq!(agent.capabilities, json!({}));
    let mut user = Editor::start(&engine).await;
    // The same as for the user below, who gets marks for it.
    let text = "select * from nope";
    agent.open(text).await;
    assert_eq!(agent.attach("demo").await["error"]["code"], code::REFUSED);
    let refused = [
        "textDocument/completion",
        "textDocument/hover",
        "textDocument/formatting",
        "textDocument/rangeFormatting",
        "querent/statementAt",
        "workspace/executeCommand",
    ];
    for method in refused {
        let place = json!({"line": 0, "character": 9});
        let params = json!({"uri": URI, "textDocument": {"uri": URI}, "position": place});
        let answer = agent.request(method, params).await;
        assert_eq!(answer["error"]["code"], code::REFUSED, "{method}: {answer}");
    }
    agent.change(2, 0, (14, 18), "nothing").await;
    user.open(text).await;
    user.attach("demo").await;
    while messages(&user.marks().await).is_empty() {}
    assert!(agent.is_quiet().await);
    agent.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_agent_creates_is_rolled_back_and_changes_no_marks() {
    let engine = TestEngine::start();
    let mut user = Editor::start(&engine).await;
    user.open("select * from nope").await;
    user.attach("demo").await;
    while messages(&user.marks().await).is_empty() {}
    let agent = engine.client(ClientKind::Agent).await;
    let session = open(&agent, "demo").await.unwrap();
    // PostgreSQL lets a read-only transaction do this.
    run(&agent, session, "create temporary table nope (id int)")
        .await
        .unwrap();
    assert!(user.is_quiet().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn all_statements_of_a_buffer_or_a_selection_come_in_order() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    let text =
        "-- first\nselect 'ä;'; delete from orders;\n\n-- nothing here\n\nselect 3\n  from x";
    let params = json!({"connection": "demo", "text": text});
    let answer = editor.request("querent/statements", params).await;
    assert_eq!(answer["result"]["rules"]["production"], false);
    let found = answer["result"]["statements"].as_array().unwrap().clone();
    let seen = |found: &Value| {
        let range = &found["range"];
        let place = |at: &Value| (at["line"].as_u64(), at["character"].as_u64());
        (
            found["text"].as_str().unwrap().to_owned(),
            place(&range["start"]),
            place(&range["end"]),
        )
    };
    let place = |line, character| (Some(line), Some(character));
    assert_eq!(found.len(), 3);
    assert_eq!(
        seen(&found[0]),
        ("select 'ä;'".to_owned(), place(1, 0), place(1, 12))
    );
    assert_eq!(found[1]["class"], "write");
    assert_eq!(found[1]["everyRow"], true);
    assert_eq!(found[2].get("everyRow"), None);
    assert_eq!(
        seen(&found[2]),
        ("select 3\n  from x".to_owned(), place(5, 0), place(6, 8))
    );

    // A selection counts as it is, also when it begins inside of a statement.
    let range = json!({
        "start": {"line": 1, "character": 7},
        "end": {"line": 5, "character": 8},
    });
    let params = json!({"connection": "demo", "text": text, "range": range});
    let answer = editor.request("querent/statements", params).await;
    let found = answer["result"]["statements"].as_array().unwrap().clone();
    assert_eq!(found.len(), 3);
    assert_eq!(
        seen(&found[0]),
        ("'ä;'".to_owned(), place(1, 7), place(1, 12))
    );
    assert_eq!(
        seen(&found[2]),
        ("select 3".to_owned(), place(5, 0), place(5, 8))
    );

    // Only the one at a position. What is open in the editor plays no role.
    let position = json!({"line": 6, "character": 2});
    let params = json!({"connection": "demo", "text": text, "position": position});
    let answer = editor.request("querent/statements", params).await;
    let found = answer["result"]["statements"].as_array().unwrap().clone();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["text"], "select 3\n  from x");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statement_behind_a_line_command_of_a_client_runs_alone() {
    let store = common::TestStore::new([
        ("shop", querent_core::Profile::new(DatabaseKind::Mysql)),
        ("file", querent_core::Profile::new(DatabaseKind::Sqlite)),
    ]);
    let engine = TestEngine::with(store, Recorder::default(), Duration::from_secs(60));
    let mut editor = Editor::start(&engine).await;
    for (connection, command) in [
        ("shop", "prompt it's"),
        ("shop", r"\! echo it's"),
        ("shop", "system echo Don't"),
        ("file", ".print Don't worry"),
    ] {
        for newline in ["\n", "\r\n"] {
            let text = format!("{command}{newline}select 1; -- don't{newline}{command}");
            // What Enter runs on each of the three lines, and then the whole buffer.
            for (line, expected) in [
                (Some(0), vec![command]),
                (Some(1), vec!["select 1"]),
                (Some(2), vec![command]),
                (None, vec![command, "select 1", command]),
            ] {
                let mut params = json!({"connection": connection, "text": text});
                if let Some(line) = line {
                    params["position"] = json!({"line": line, "character": 2});
                }
                let answer = editor.request("querent/statements", params).await;
                let found = answer["result"]["statements"].as_array();
                let found: Vec<&str> = found
                    .unwrap_or_else(|| panic!("{answer}"))
                    .iter()
                    .map(|statement| statement["text"].as_str().unwrap())
                    .collect();
                assert_eq!(found, expected, "{connection} {text:?}");
            }
        }
    }
}

// Formatting

/// What the edits of an answer make of a text, for an editor that counts in UTF-16.
fn edited(text: &str, answer: &Value) -> String {
    let offset = |position: &Value| {
        let line = position["line"].as_u64().unwrap() as usize;
        let mut left = position["character"].as_u64().unwrap() as usize;
        let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
        let mut chars = text[start..].chars();
        let mut at = start;
        while left > 0 {
            let char = chars.next().unwrap();
            left -= char.len_utf16();
            at += char.len_utf8();
        }
        at
    };
    let mut new = text.to_owned();
    // They don't overlap and are in order, so the last one goes first.
    for edit in answer["result"].as_array().unwrap().iter().rev() {
        let range = offset(&edit["range"]["start"])..offset(&edit["range"]["end"]);
        new.replace_range(range, edit["newText"].as_str().unwrap());
    }
    new
}

async fn format(editor: &mut Editor, range: Option<[u32; 2]>, options: Value) -> Value {
    let mut all = json!({"tabSize": 2, "insertSpaces": true});
    for (name, value) in options.as_object().unwrap() {
        all[name] = value.clone();
    }
    let mut params = json!({"textDocument": {"uri": URI}, "options": all});
    let method = match range {
        None => "textDocument/formatting",
        Some([first, last]) => {
            let at = |line| json!({"line": line, "character": 0});
            params["range"] = json!({"start": at(first), "end": at(last)});
            "textDocument/rangeFormatting"
        }
    };
    editor.request(method, params).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_document_or_the_statements_of_a_range_are_formatted() {
    let engine = TestEngine::start();
    let mut editor = Editor::with(&engine, json!({})).await;
    assert_eq!(editor.capabilities["documentFormattingProvider"], true);
    assert_eq!(editor.capabilities["documentRangeFormattingProvider"], true);
    // The emoji counts as two, as an editor with UTF-16 sees it.
    let text = "select  '😀', id from orders where id=1 and note is null;\nselect   2;\n";
    editor.open(text).await;
    editor.attach("demo").await;

    let answer = format(&mut editor, None, json!({})).await;
    assert_eq!(
        edited(text, &answer),
        "select '😀', id from orders where id = 1 and note is null;\nselect 2;\n"
    );
    let answer = format(&mut editor, Some([1, 2]), json!({})).await;
    assert_eq!(answer["result"].as_array().unwrap().len(), 1, "{answer}");

    // The width and the case of keywords come from Querent's plugin.
    let options = json!({"textWidth": 30, "keywordCase": "upper"});
    let answer = format(&mut editor, Some([0, 1]), options).await;
    assert_eq!(
        edited(text, &answer),
        "SELECT '😀', id\nFROM orders\nWHERE id = 1 AND note IS NULL;\nselect   2;\n"
    );

    let answer = format(&mut editor, None, json!({"keywordCase": "loud"})).await;
    assert_eq!(answer["error"]["code"], code::INVALID_PARAMS, "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn formatting_follows_the_database_of_the_buffer() {
    let redis = querent_core::Profile::new(querent_core::DatabaseKind::Redis);
    let store = common::TestStore::new([("cache", redis), ("demo", querent_core::demo::profile())]);
    let engine = TestEngine::with(store, Recorder::default(), Duration::from_secs(60));
    let mut editor = Editor::with(&engine, json!({})).await;
    // In MySQL `#` begins a comment, in PostgreSQL it is an operator. Without a connection
    // nobody knows, so a statement that would be laid out differently for the two stays.
    let text = "select  1 # from t where a\n  and b;\nselect  3;\n";
    editor.open(text).await;
    let answer = format(&mut editor, None, json!({})).await;
    assert_eq!(
        edited(text, &answer),
        "select  1 # from t where a\n  and b;\nselect 3;\n"
    );

    editor.attach("demo").await;
    let answer = format(&mut editor, None, json!({})).await;
    assert_eq!(
        edited(text, &answer),
        "select 1 # from t\nwhere a\n  and b;\nselect 3;\n"
    );

    // Redis has no SQL.
    editor.attach("cache").await;
    let answer = format(&mut editor, None, json!({})).await;
    assert_eq!(answer["result"], json!([]), "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn very_many_changes_come_as_one() {
    let engine = TestEngine::start();
    let mut editor = Editor::with(&engine, json!({})).await;
    let text = format!(
        "-- kept\n{}-- kept too\n",
        "select  a ,b  from t;\n".repeat(1500)
    );
    editor.open(&text).await;
    editor.attach("demo").await;
    let answer = format(&mut editor, None, json!({})).await;
    assert_eq!(answer["result"].as_array().unwrap().len(), 1);
    // Only from the first change to the last.
    assert_eq!(answer["result"][0]["range"]["start"]["line"], 1);
    let wanted = format!(
        "-- kept\n{}-- kept too\n",
        "select a, b from t;\n".repeat(1500)
    );
    assert_eq!(edited(&text, &answer), wanted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_document_of_more_than_16_megabytes_is_not_formatted() {
    let engine = TestEngine::start();
    let mut editor = Editor::with(&engine, json!({})).await;
    editor
        .open(&"select  1;\n".repeat((16 << 20) / 11 + 1))
        .await;
    let answer = format(&mut editor, None, json!({})).await;
    assert_eq!(answer["error"]["code"], code::INVALID_PARAMS, "{answer}");
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.contains("too large"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn values_take_the_place_of_parameters() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    let text = "select 'ä', :id; delete from orders where note = ? or id = :id";
    let params = json!({"connection": "demo", "text": text});
    let answer = editor.request("querent/statements", params).await;
    let found = answer["result"]["statements"].as_array().unwrap().clone();
    let id = json!({"name": ":id", "shared": true});
    assert_eq!(found[0]["parameters"], json!([id]));
    assert_eq!(found[1]["parameters"], json!([{"name": "?"}, id]));

    let params = json!({"connection": "demo", "statements": [
        {"text": found[0]["text"], "values": ["7"]},
        {"text": found[1]["text"], "values": ["x' or true", "=(1"]},
        {"text": "create role a password :p", "values": ["b"]},
        {"text": "insert into users values (:password)", "values": ["b"]},
        {"text": "select :v", "values": ["=pg_terminate_backend(1)"]},
    ]});
    let answer = editor.request("querent/fill", params).await;
    let filled = &answer["result"]["statements"];
    assert_eq!(answer["result"]["rules"]["production"], false);
    assert!(answer["result"]["version"].is_string());
    assert_eq!(filled[0]["statement"]["text"], "select 'ä', 7");
    assert_eq!(filled[0]["statement"]["class"], "read");
    assert_eq!(
        filled[0]["places"],
        json!([{"parameter": 0, "start": 12, "end": 13, "sourceStart": 12, "sourceEnd": 15}])
    );
    assert_eq!(filled[0]["problems"], json!([]));
    // What can't be used stays as it was.
    assert_eq!(
        filled[1]["statement"]["text"],
        "delete from orders where note = 'x'' or true' or id = :id"
    );
    assert_eq!(filled[1]["problems"][0]["parameter"], 1);
    assert_eq!(filled[2]["statement"]["secret"], true);
    assert_eq!(filled[3]["statement"]["secret"], true);
    // What it does is that of the finished one: on production, this asks.
    assert_eq!(found[0]["class"], "read");
    assert_ne!(filled[4]["statement"]["class"], "read");
    assert_eq!(filled[0]["statement"].get("secret"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_name_of_a_table_leads_to_it() {
    let engine = TestEngine::start();
    let mut editor = Editor::start(&engine).await;
    editor.attach("demo").await;
    editor.open("select o.id\nfrom orders o;").await;
    let at =
        |line, character| json!({"uri": URI, "position": {"line": line, "character": character}});
    let found = editor.request("querent/tableAt", at(1, 7)).await;
    assert_eq!(
        (&found["result"]["schema"], &found["result"]["name"]),
        (&json!("shop"), &json!("orders"))
    );
    let found = editor.request("querent/tableAt", at(0, 9)).await;
    assert_eq!(found["result"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_says_that_there_is_no_table_while_the_tables_are_being_read() {
    let gate = Arc::new(Semaphore::new(0));
    let recorder = Recorder {
        catalogs: Some(Arc::clone(&gate)),
        ..Recorder::default()
    };
    let engine = TestEngine::with(usual_store(), recorder, Duration::from_secs(60));
    let mut editor = Editor::start(&engine).await;
    editor.attach("other").await;
    editor.open("select * from orders;").await;
    let at = json!({"uri": URI, "position": {"line": 0, "character": 16}});
    let found = editor.request("querent/tableAt", at.clone()).await;
    assert_eq!(found["result"], json!({"reading": true}));
    gate.add_permits(10);
    let read = async {
        loop {
            let found = editor.request("querent/tableAt", at.clone()).await;
            if found["result"]["reading"].is_null() {
                return found;
            }
        }
    };
    let found = timeout(Duration::from_secs(30), read).await.unwrap();
    assert_eq!(found["result"]["name"], "orders");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_definition_that_comes_too_late_is_there_the_next_time() {
    let gate = Arc::new(Semaphore::new(0));
    let recorder = Recorder {
        definitions: Some(Arc::clone(&gate)),
        ..Recorder::default()
    };
    let engine = TestEngine::with(usual_store(), recorder, Duration::from_secs(60));
    let mut editor = Editor::start(&engine).await;
    editor.attach("other").await;
    editor.open("select * from orders;").await;
    let text = |hover: Value| hover["contents"]["value"].as_str().unwrap().to_owned();
    let first = text(editor.at("textDocument/hover", 0, 16).await);
    assert!(!first.contains("CREATE TABLE"), "{first}");
    gate.add_permits(1);
    engine.recorder.wait_for("definition").await;
    // The database is as slow as before.
    let second = text(editor.at("textDocument/hover", 0, 16).await);
    assert!(
        second.starts_with("```sql\nCREATE TABLE shop.orders"),
        "{second}"
    );
    // Something has changed, so what was kept counts no more.
    let client = engine.client(ClientKind::Cli).await;
    let session = open(&client, "other").await.unwrap();
    let _ = run(&client, session, "create table ordrs (id int)").await;
    let third = text(editor.at("textDocument/hover", 0, 16).await);
    assert!(!third.contains("CREATE TABLE"), "{third}");
}
