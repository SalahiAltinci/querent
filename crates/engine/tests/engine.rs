//! The engine through its socket, the way clients use it.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use common::{Recorder, TestEngine, TestStore, open, rpc, run, usual_store};
use querent_core::{
    AgentAccess, Cell, ErrorKind, Profile, RowOrder, TransactionEnd, TransactionState,
    catalog::ObjectKind, catalog::ObjectPath, demo,
};
use querent_engine::Outcome;
use querent_protocol::{
    Client, ClientError, ClientKind, FrameReader, Pending, RpcError, code, encode, methods::*,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::Semaphore,
    time::{Instant, sleep, timeout},
};

#[tokio::test(flavor = "multi_thread")]
async fn a_result_can_be_read_in_parts_until_it_is_released() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Cli).await;
    let session = open(&client, "demo").await.unwrap();
    let result = run(&client, session, "select rows(1000)").await.unwrap();
    assert_eq!((result.rows.len(), result.row_count), (200, 1000));
    assert!(!result.truncated);
    assert_eq!(result.columns.unwrap().len(), 2);

    let result = result.result.unwrap();
    let rows = |offset, limit| {
        client.request::<Rows>(RowsParams {
            result,
            offset,
            limit,
        })
    };
    let page = rows(990, 50).unwrap().await.unwrap().rows;
    assert_eq!(page.len(), 10);
    assert_eq!(page[9][0], Cell::Text("1000".to_owned()));

    let release = || client.request::<Release>(ReleaseParams { result }).unwrap();
    release().await.unwrap();
    assert_eq!(rpc(rows(0, 1).unwrap().await).code, code::NOT_FOUND);
    assert_eq!(rpc(release().await).code, code::NOT_FOUND);

    // Not even an empty result: there is nothing to keep.
    let written = run(&client, session, "delete from orders").await.unwrap();
    assert_eq!((written.result, written.columns), (None, None));
    assert_eq!(written.affected, Some(5));
}

/// It can only read then, and nobody would know why.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_with_the_statement_whose_rows_went_into_a_file() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Cli).await;
    let session = open(&client, "demo").await.unwrap();
    let params = ReadParams {
        session,
        sql: "select rows(3)".to_owned(),
    };
    let reading = client.request::<Read>(params).unwrap().await.unwrap();
    let mut count = 0;
    loop {
        let params = MoreParams {
            reading: reading.reading,
        };
        let more = client.request::<More>(params).unwrap().await.unwrap();
        count += more.rows.len();
        if more.done {
            break;
        }
    }
    assert_eq!(count, 3);
    let error = rpc(run(&client, session, "select 1").await);
    assert_eq!(error.code, code::NOT_FOUND);
    assert!(error.message.contains("Open a new one"), "{error}");
    let close = client.request::<Close>(CloseParams { session }).unwrap();
    close.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_apply_to_rows_cells_and_memory() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Cli).await;
    let session = open(&client, "demo").await.unwrap();
    let result = run(&client, session, "select rows(5001)").await.unwrap();
    assert_eq!((result.row_count, result.truncated), (5000, true));

    let result = run(&client, session, "select text(10001)").await.unwrap();
    let Cell::Cut { start, length } = &result.rows[0][0] else {
        panic!("not cut");
    };
    assert_eq!((start.len(), *length), (10_000, 10_001));

    // About 100 bytes for each row, so all of them wouldn't fit into 64 MB.
    let params = RunParams {
        max_rows: Some(usize::MAX),
        ..RunParams::new(session, "select rows(1000000)")
    };
    let result = client.request::<Run>(params).unwrap().await.unwrap();
    assert!(result.truncated);
    assert!((400_000..900_000).contains(&result.row_count));

    // A cell that doesn't fit at all.
    let params = RunParams {
        max_cell: Some(usize::MAX),
        ..RunParams::new(session, "select text(70000000)")
    };
    let result = client.request::<Run>(params).unwrap().await.unwrap();
    assert_eq!((result.row_count, result.truncated), (0, true));

    // It fits into the engine, but not into a message. The outcome arrives all the same.
    let params = RunParams {
        max_cell: Some(usize::MAX),
        ..RunParams::new(session, "select text(67108750)")
    };
    let result = client.request::<Run>(params).unwrap().await.unwrap();
    assert_eq!((result.row_count, result.rows.len()), (1, 0));
    let rows = RowsParams {
        result: result.result.unwrap(),
        offset: 0,
        limit: 1,
    };
    let error = rpc(client.request::<Rows>(rows).unwrap().await);
    assert_eq!(error.code, code::INTERNAL_ERROR);
    assert!(error.message.contains("64 MB"), "{error}");
    run(&client, session, "select 1").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_says_a_lot_still_tells_its_outcome() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Cli).await;
    let session = open(&client, "other").await.unwrap();
    run(&client, session, "begin").await.unwrap();
    let result = run(&client, session, "talk").await.unwrap();
    assert_eq!(result.affected, Some(5));
    assert_eq!(result.transaction, TransactionState::Open);
    let last = result.notices.last().unwrap();
    assert!(last.message.contains("left out 99 notices"), "{last:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_only_sends_is_limited_and_then_dropped() {
    let engine = TestEngine::start();
    let mut stream = engine.stream().await;
    talk(&mut stream, json!({"id": 1, "method": "initialize"})).await;
    let open = json!({"id": 2, "method": "querent/open", "params": {"connection": "other"}});
    let session = talk(&mut stream, open).await["result"]["session"].clone();
    let run = |id: usize| {
        let params = json!({"session": session, "sql": "select sleep(20)"});
        encode(&json!({"id": id, "method": "querent/run", "params": params})).unwrap()
    };
    for id in 0..1000 {
        stream.write_all(&run(id)).await.unwrap();
    }
    stream.write_all(&run(1000)).await.unwrap();
    let answer = read(&mut stream).await;
    assert_eq!(answer["id"], 1000);
    assert_eq!(answer["error"]["code"], code::INVALID_REQUEST);
    // It is still being listened to, and an answer makes room for a request.
    let cancel = json!({"method": "$/cancelRequest", "params": {"id": 0}});
    let answer = talk(&mut stream, cancel).await;
    assert_eq!(answer["id"], 0);
    let status = json!({"id": 0, "method": "querent/status"});
    assert_eq!(talk(&mut stream, status).await["result"]["clients"], 1);

    let flood = async {
        // The buffers of the kernel hold some of the refusals, but not that many.
        for id in 1000..100_000 {
            if stream.write_all(&run(id)).await.is_err() {
                return true;
            }
        }
        false
    };
    let dropped = timeout(Duration::from_secs(30), flood).await;
    assert!(dropped.expect("the engine stopped reading"));
    engine.recorder.wait_for("close Idle").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_clients_work_side_by_side_and_apart() {
    let engine = TestEngine::start();
    let first = engine.client(ClientKind::Editor).await;
    let second = engine.client(ClientKind::Cli).await;
    let session = open(&first, "demo").await.unwrap();
    let kept = run(&first, session, "select 1")
        .await
        .unwrap()
        .result
        .unwrap();
    let slow = first
        .request::<Run>(RunParams::new(session, "select sleep(20)"))
        .unwrap();

    // The second isn't held up, and can't touch what belongs to the first.
    let started = Instant::now();
    let own = open(&second, "demo").await.unwrap();
    run(&second, own, "select 1").await.unwrap();
    assert_eq!(
        rpc(run(&second, session, "select 1").await).code,
        code::NOT_FOUND
    );
    let rows = RowsParams {
        result: kept,
        offset: 0,
        limit: 1,
    };
    let stolen = second.request::<Rows>(rows).unwrap().await;
    assert_eq!(rpc(stolen).code, code::NOT_FOUND);
    let status = second.request::<Status>(Empty {}).unwrap().await.unwrap();
    assert_eq!((status.clients, status.sessions), (2, 2));
    assert!(started.elapsed() < Duration::from_secs(15));

    drop(slow);
}

#[tokio::test(flavor = "multi_thread")]
async fn other_requests_are_answered_while_a_statement_runs() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "other").await.unwrap();
    let slow = client
        .request::<Run>(RunParams::new(session, "select sleep(20)"))
        .unwrap();
    engine.recorder.wait_for("run select sleep(20)").await;

    let started = Instant::now();
    let catalog = client
        .request::<GetCatalog>(CatalogParams {
            connection: "other".to_owned(),
            refresh: false,
        })
        .unwrap()
        .await
        .unwrap();
    assert_eq!(catalog, demo::catalog());
    let definition = client
        .request::<Definition>(DefinitionParams {
            connection: "other".to_owned(),
            object: ObjectPath::new(ObjectKind::Relation, "shop", "orders"),
        })
        .unwrap()
        .await
        .unwrap();
    assert!(definition.sql.starts_with("CREATE TABLE shop.orders"));
    assert!(started.elapsed() < Duration::from_secs(15));
    drop(slow);
}

#[tokio::test(flavor = "multi_thread")]
async fn statements_of_one_session_run_in_the_order_they_came() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "other").await.unwrap();
    let mut expected = Vec::new();
    let pending: Vec<_> = (0..50)
        .map(|i| {
            // The first ones take longer, so that any disorder would show.
            let sql = format!("select sleep(0.0{:02})", 50 - i);
            expected.extend([format!("run {sql}"), format!("end {sql}")]);
            client.request::<Run>(RunParams::new(session, sql)).unwrap()
        })
        .collect();
    let close = client.request::<Close>(CloseParams { session }).unwrap();
    for answer in pending {
        answer.await.unwrap();
    }
    close.await.unwrap();
    let events = engine.recorder.events();
    assert_eq!(events[1..101], expected);
    assert_eq!(events[101], "close Idle");
    assert_eq!(
        rpc(run(&client, session, "select 1").await).code,
        code::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_statement_stops_in_the_database_and_the_session_lives_on() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "other").await.unwrap();
    run(&client, session, "begin").await.unwrap();
    let slow = client
        .request::<Run>(RunParams::new(session, "select sleep(20)"))
        .unwrap();
    let queued = client
        .request::<Run>(RunParams::new(session, "select sleep(21)"))
        .unwrap();
    engine.recorder.wait_for("run select sleep(20)").await;
    let started = Instant::now();
    queued.cancel();
    slow.cancel();
    let error = rpc(slow.await);
    assert_eq!(error.database_error().unwrap().kind, ErrorKind::Cancelled);
    assert_eq!(error.data.unwrap()["transaction"], "failed");
    let error = rpc(queued.await).database_error().unwrap();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(15));

    let result = run(&client, session, "rollback").await.unwrap();
    assert_eq!(result.transaction, TransactionState::Idle);
    let events = engine.recorder.events();
    assert!(!events.contains(&"run select sleep(21)".to_owned()));

    // An error carries what the database said.
    let error = rpc(run(&client, session, "select fail('no')").await);
    let error = error.database_error().unwrap();
    assert_eq!(
        (error.kind, error.position),
        (ErrorKind::Statement, Some(12))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_disappears_leaves_nothing_behind() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "other").await.unwrap();
    run(&client, session, "begin").await.unwrap();
    run(&client, session, "delete from orders").await.unwrap();
    let slow = client
        .request::<Run>(RunParams::new(session, "select sleep(20)"))
        .unwrap();
    let _queued = client
        .request::<Run>(RunParams::new(session, "select 2"))
        .unwrap();
    engine.recorder.wait_for("run select sleep(20)").await;
    // Not a polite goodbye and no request to cancel: the connection just ends.
    drop(client);
    std::mem::forget(slow);

    engine.recorder.wait_for("close Failed").await;
    let events = engine.recorder.events();
    assert!(events.contains(&"cancel".to_owned()), "{events:?}");
    assert!(!events.contains(&"run select 2".to_owned()), "{events:?}");
    let other = engine.client(ClientKind::Cli).await;
    let gone = async {
        loop {
            let status = other.request::<Status>(Empty {}).unwrap().await.unwrap();
            if (status.clients, status.sessions) == (1, 0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    // The client counts for a moment longer than its last session.
    tokio::time::timeout(Duration::from_secs(30), gone)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_ends_the_session_but_not_its_results() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "demo").await.unwrap();
    let kept = run(&client, session, "select 1")
        .await
        .unwrap()
        .result
        .unwrap();
    let error = rpc(run(&client, session, "select disconnect()").await);
    assert_eq!(error.database_error().unwrap().kind, ErrorKind::Lost);
    let error = rpc(run(&client, session, "select 1").await);
    assert_eq!(error.code, code::NOT_FOUND);
    assert!(error.message.contains("lost its connection"), "{error}");
    let rows = RowsParams {
        result: kept,
        offset: 0,
        limit: 1,
    };
    client.request::<Rows>(rows).unwrap().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_in_a_driver_costs_only_its_session() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let broken = open(&client, "other").await.unwrap();
    let healthy = open(&client, "other").await.unwrap();
    // Nobody knows whether the statement took effect, so it isn't a plain failure.
    let error = rpc(run(&client, broken, "panic").await);
    let error = error.database_error().unwrap();
    assert_eq!(error.kind, ErrorKind::Lost);
    assert!(error.message.contains("unknown"), "{error:?}");
    run(&client, healthy, "select 1").await.unwrap();
    let status = client.request::<Status>(Empty {}).unwrap().await.unwrap();
    assert_eq!(status.sessions, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_is_loaded_once_until_something_changes() {
    let permits = Arc::new(Semaphore::new(1));
    let recorder = Recorder {
        catalogs: Some(Arc::clone(&permits)),
        ..Recorder::default()
    };
    let engine = TestEngine::with(usual_store(), recorder, Duration::from_secs(60));
    let client = engine.client(ClientKind::Editor).await;
    let catalog = |refresh| {
        let connection = "other".to_owned();
        let params = CatalogParams {
            connection,
            refresh,
        };
        client.request::<GetCatalog>(params).unwrap()
    };
    let loads = || {
        let events = engine.recorder.events();
        events.iter().filter(|event| *event == "catalog").count()
    };
    catalog(false).await.unwrap();
    catalog(false).await.unwrap();
    assert_eq!(loads(), 1);

    // While a new one is loading, the old one is still there.
    let fresh = catalog(true);
    while loads() < 2 {
        sleep(Duration::from_millis(5)).await;
    }
    timeout(Duration::from_secs(30), catalog(false))
        .await
        .unwrap()
        .unwrap();
    // A client that loses patience doesn't stop the loading.
    fresh.cancel();
    assert_eq!(rpc(fresh.await).code, code::CANCELLED);
    permits.add_permits(1);
    catalog(false).await.unwrap();
    assert_eq!(loads(), 2);
    let connects = engine.recorder.events();
    let connects = connects.iter().filter(|event| event.starts_with("connect"));
    assert_eq!(connects.count(), 1, "all over the same session");
}

fn ask_catalog(client: &Client, refresh: bool) -> Pending<GetCatalog> {
    let connection = "other".to_owned();
    let params = CatalogParams {
        connection,
        refresh,
    };
    client.request::<GetCatalog>(params).unwrap()
}

fn ask_definition(client: &Client) -> Pending<Definition> {
    let params = DefinitionParams {
        connection: "other".to_owned(),
        object: ObjectPath::new(ObjectKind::Relation, "shop", "orders"),
    };
    client.request::<Definition>(params).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_password_is_not_tried_again_and_again() {
    let recorder = Recorder {
        refuses: AtomicBool::new(true),
        ..Recorder::default()
    };
    let engine = TestEngine::with(usual_store(), recorder, Duration::from_secs(60));
    let client = engine.client(ClientKind::Editor).await;
    let attempts = || {
        let events = engine.recorder.events();
        events.iter().filter(|event| *event == "refuse").count()
    };
    // As somebody types: each key makes the last question obsolete.
    for _ in 0..10 {
        let (catalog, definition) = (ask_catalog(&client, false), ask_definition(&client));
        sleep(Duration::from_millis(40)).await;
        drop((catalog, definition));
    }
    let kind = |error: RpcError| error.database_error().unwrap().kind;
    let (catalog, definition) = (ask_catalog(&client, false), ask_definition(&client));
    assert_eq!(kind(rpc(catalog.await)), ErrorKind::Authentication);
    assert_eq!(kind(rpc(definition.await)), ErrorKind::Authentication);
    assert_eq!(attempts(), 1);

    // Asking for a fresh one tries again, once for everybody who has asked before it started.
    let running = ask_catalog(&client, true);
    while attempts() < 2 {
        sleep(Duration::from_millis(5)).await;
    }
    let waiting: Vec<_> = (0..5).map(|_| ask_catalog(&client, true)).collect();
    for answer in std::iter::once(running).chain(waiting) {
        assert_eq!(kind(rpc(answer.await)), ErrorKind::Authentication);
    }
    assert_eq!(attempts(), 3);

    // Once it works for the user, it works for the catalog.
    engine.recorder.refuses.store(false, Ordering::SeqCst);
    assert_eq!(
        kind(rpc(ask_catalog(&client, false).await)),
        ErrorKind::Authentication
    );
    open(&client, "other").await.unwrap();
    ask_definition(&client).await.unwrap();
    ask_catalog(&client, false).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_that_nobody_waits_for_any_more_is_not_loaded() {
    let permits = Arc::new(Semaphore::new(0));
    let recorder = Recorder {
        catalogs: Some(Arc::clone(&permits)),
        ..Recorder::default()
    };
    let engine = TestEngine::with(usual_store(), recorder, Duration::from_secs(60));
    let client = engine.client(ClientKind::Editor).await;
    let first = ask_catalog(&client, false);
    engine.recorder.wait_for("catalog").await;
    for _ in 0..5 {
        let abandoned = ask_catalog(&client, true);
        // So that it is cancelled in the queue and not on the way there.
        sleep(Duration::from_millis(50)).await;
        abandoned.cancel();
        assert_eq!(rpc(abandoned.await).code, code::CANCELLED);
    }
    permits.add_permits(10);
    first.await.unwrap();
    // It waits for its turn behind all the others.
    ask_definition(&client).await.unwrap();
    let events = engine.recorder.events();
    let loads = events.iter().filter(|event| *event == "catalog").count();
    assert_eq!(loads, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_locked_key_is_opened_by_its_passphrase() {
    let store = usual_store();
    store.locked.store(true, Ordering::SeqCst);
    let engine = TestEngine::with(store, Recorder::default(), Duration::from_secs(60));
    let client = engine.client(ClientKind::Cli).await;
    let agent = engine.client(ClientKind::Agent).await;
    assert_eq!(rpc(open(&client, "other").await).code, code::LOCKED);
    let list = |client: &Client| client.request::<Connections>(Empty {}).unwrap();
    let found = list(&client).await.unwrap();
    assert!(found.locked);
    assert_eq!(found.connections.len(), 2);
    assert_eq!(found.connections[1].rules, None);
    // Whether an agent may know a name is not known yet.
    let found = list(&agent).await.unwrap();
    assert!(found.locked && found.connections.is_empty());

    let unlock = |client: &Client, text: &str| {
        let passphrase = querent_core::Secret::new(text.to_owned());
        client
            .request::<Unlock>(UnlockParams { passphrase })
            .unwrap()
    };
    assert_eq!(rpc(unlock(&client, "wrong").await).code, code::REFUSED);
    let error = rpc(unlock(&agent, common::PASSPHRASE).await);
    assert_eq!(error.code, code::REFUSED);
    unlock(&client, common::PASSPHRASE).await.unwrap();
    open(&client, "other").await.unwrap();
    let found = list(&client).await.unwrap();
    assert!(!found.locked && found.connections[1].rules.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_gets_what_the_profile_allows() {
    let with = |agents| Profile {
        agents,
        ..demo::profile()
    };
    let store = TestStore::new([
        ("hidden", with(AgentAccess::None)),
        ("rows", with(AgentAccess::Rows)),
        ("schema", with(AgentAccess::Schema)),
    ]);
    let engine = TestEngine::with(store, Recorder::default(), Duration::from_secs(60));
    let agent = engine.client(ClientKind::Agent).await;
    let found = agent
        .request::<Connections>(Empty {})
        .unwrap()
        .await
        .unwrap();
    let names: Vec<_> = found.connections.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["rows", "schema"]);
    assert_eq!(
        rpc(open(&agent, "hidden").await)
            .message
            .replace("hidden", "x"),
        rpc(open(&agent, "missing").await)
            .message
            .replace("missing", "x"),
    );
    assert_eq!(rpc(open(&agent, "schema").await).code, code::REFUSED);
    let session = open(&agent, "rows").await.unwrap();
    run(&agent, session, "select * from orders").await.unwrap();
    let error = rpc(run(&agent, session, "delete from orders").await);
    assert_eq!(error.database_error().unwrap().kind, ErrorKind::ReadOnly);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_cannot_find_out_which_names_exist() {
    let hidden = Profile {
        agents: AgentAccess::None,
        ..demo::profile()
    };
    let mut store = TestStore::new([("hidden", hidden), ("known", demo::profile())]);
    store.damaged = Some("damaged");
    store.locked.store(true, Ordering::SeqCst);
    let engine = TestEngine::with(store, Recorder::default(), Duration::from_secs(60));
    let agent = engine.client(ClientKind::Agent).await;
    let user = engine.client(ClientKind::Cli).await;
    // Every request that takes a name.
    let ask = async |client: &Client, name: &str| {
        let connection = || name.to_owned();
        let catalog = CatalogParams {
            connection: connection(),
            refresh: false,
        };
        let definition = DefinitionParams {
            connection: connection(),
            object: ObjectPath::new(ObjectKind::Relation, "shop", "orders"),
        };
        [
            rpc(open(client, name).await),
            rpc(client.request::<GetCatalog>(catalog).unwrap().await),
            rpc(client.request::<Definition>(definition).unwrap().await),
        ]
        .map(|error| (error.code, error.message.replace(name, "x"), error.data))
    };
    let names = ["hidden", "damaged", "missing", "../wrong"];
    let expected = ask(&agent, "known").await;
    assert!(expected.iter().all(|error| error.0 == code::LOCKED));
    for name in names {
        assert_eq!(ask(&agent, name).await, expected, "{name} while locked");
    }

    let passphrase = querent_core::Secret::new(common::PASSPHRASE.to_owned());
    let unlock = user.request::<Unlock>(UnlockParams { passphrase });
    unlock.unwrap().await.unwrap();
    let expected = ask(&agent, "missing").await;
    assert!(expected.iter().all(|error| error.0 == code::NOT_FOUND));
    for name in names {
        assert_eq!(ask(&agent, name).await, expected, "{name}");
    }
    // The user has to know what is wrong.
    for (_, message, _) in ask(&user, "damaged").await {
        assert_eq!(message, common::DAMAGE.replace("damaged", "x"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn production_asks_for_a_confirmation() {
    let profile = Profile {
        production: true,
        ..demo::profile()
    };
    let store = TestStore::new([("shop", profile)]);
    let engine = TestEngine::with(store, Recorder::default(), Duration::from_secs(60));
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "shop").await.unwrap();
    let error = rpc(run(&client, session, "delete from orders").await);
    assert_eq!(error.code, code::NEEDS_CONFIRMATION);
    let params = RunParams {
        confirmed: true,
        ..RunParams::new(session, "delete from orders")
    };
    client.request::<Run>(params).unwrap().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_engine_ends_when_nobody_has_used_it_for_a_while() {
    // Long enough for the client to get there first.
    let idle = Duration::from_secs(1);
    let engine = TestEngine::with(usual_store(), Recorder::default(), idle);
    let client = engine.client(ClientKind::Cli).await;
    sleep(idle * 2).await;
    // A client keeps it alive, whether it does something or not.
    client.request::<Status>(Empty {}).unwrap().await.unwrap();
    let left = Instant::now();
    drop(client);
    let socket = engine.socket();
    let outcome = timeout(Duration::from_secs(30), engine.task).await;
    assert_eq!(outcome.unwrap().unwrap().unwrap(), Outcome::Finished);
    assert!(left.elapsed() >= idle);
    assert!(!socket.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_rolls_back_first() {
    let engine = TestEngine::start();
    let editor = engine.client(ClientKind::Editor).await;
    let session = open(&editor, "other").await.unwrap();
    run(&editor, session, "begin").await.unwrap();
    // As `querent stop` does it, so that it works with an engine of any version.
    let client = Client::raw(engine.stream().await);
    client.request::<Shutdown>(Empty {}).unwrap().await.unwrap();
    client.closed().await;
    let outcome = timeout(Duration::from_secs(30), engine.task).await;
    assert_eq!(outcome.unwrap().unwrap().unwrap(), Outcome::Finished);
    assert!(engine.recorder.events().contains(&"close Open".to_owned()));
    assert!(matches!(
        run(&editor, session, "select 1").await,
        Err(ClientError::Closed)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_stops_the_engine_learns_when_it_has_really_ended() {
    let recorder = Recorder {
        stubborn: Duration::from_secs(2),
        ..Recorder::default()
    };
    let engine = TestEngine::with(usual_store(), recorder, Duration::from_secs(60));
    let editor = engine.client(ClientKind::Editor).await;
    let session = open(&editor, "other").await.unwrap();
    let _running = editor
        .request::<Run>(RunParams::new(session, "stubborn"))
        .unwrap();
    engine.recorder.wait_for("run stubborn").await;

    let client = Client::raw(engine.stream().await);
    client.request::<Shutdown>(Empty {}).unwrap().await.unwrap();
    assert!(!engine.has_let_go());
    client.closed().await;
    assert!(engine.has_let_go());
    let events = engine.recorder.events();
    assert!(events.contains(&"end stubborn".to_owned()), "{events:?}");
}

/// Sends one message by hand and returns the answer.
async fn talk(stream: &mut UnixStream, message: Value) -> Value {
    stream.write_all(&encode(&message).unwrap()).await.unwrap();
    read(stream).await
}

async fn read(stream: &mut UnixStream) -> Value {
    let mut messages = FrameReader::new(stream);
    let frame = timeout(Duration::from_secs(30), messages.next()).await;
    let frame = frame.expect("an answer in time").unwrap().unwrap();
    serde_json::from_slice(&frame).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_language_client_is_welcome() {
    let engine = TestEngine::start();
    let mut stream = engine.stream().await;
    let first = json!({"jsonrpc": "2.0", "id": "a", "method": "querent/status"});
    let answer = talk(&mut stream, first).await;
    assert_eq!(answer["error"]["code"], code::INVALID_REQUEST);
    // One byte at a time.
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"processId": null, "rootUri": null, "capabilities": {}}});
    for byte in encode(&hello).unwrap().iter() {
        stream.write_all(&[*byte]).await.unwrap();
    }
    let answer = read(&mut stream).await;
    assert_eq!(answer["id"], 1);
    assert!(answer["result"]["capabilities"].is_object(), "{answer}");
    assert_eq!(answer["result"]["experimental"]["querent"]["protocol"], 1);
    let unknown = json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/nothing"});
    let answer = talk(&mut stream, unknown).await;
    assert_eq!(answer["error"]["code"], code::METHOD_NOT_FOUND);
    let wrong = json!({"jsonrpc": "2.0", "id": 3, "method": "querent/open", "params": {}});
    let answer = talk(&mut stream, wrong).await;
    assert_eq!(answer["error"]["code"], code::INVALID_PARAMS);
    let shutdown = json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"});
    let answer = talk(&mut stream, shutdown).await;
    assert!(answer["error"].is_null() && answer.get("result").is_some());
    let exit = encode(&json!({"jsonrpc": "2.0", "method": "exit"})).unwrap();
    stream.write_all(&exit).await.unwrap();
    assert_eq!(stream.read(&mut [0; 10]).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_protocol_version_is_told_to_stop_the_engine() {
    let engine = TestEngine::start();
    let mut stream = engine.stream().await;
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"initializationOptions": {"client": "editor", "protocol": 99}}});
    let answer = talk(&mut stream, hello).await;
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.contains("querent stop"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn garbage_ends_one_connection_and_nothing_else() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    for garbage in [
        &b"GET / HTTP/1.1\r\n\r\n"[..],
        b"Content-Length: 99999999999\r\n\r\n",
        &[0xff; 100],
    ] {
        let mut stream = engine.stream().await;
        stream.write_all(garbage).await.unwrap();
        let answer = read(&mut stream).await;
        assert_eq!(answer["error"]["code"], code::PARSE_ERROR);
        let mut rest = Vec::new();
        // The engine may have hung up before it had read everything.
        let _ = stream.read_to_end(&mut rest).await;
        assert!(rest.is_empty());
    }
    // A well-framed message that makes no sense is answered, and the connection goes on.
    let mut stream = engine.stream().await;
    for (text, expected) in [
        ("{", code::PARSE_ERROR),
        ("[]", code::INVALID_REQUEST),
        ("{}", code::INVALID_REQUEST),
        ("3", code::PARSE_ERROR),
        (r#"{"id": {}, "method": "x"}"#, code::PARSE_ERROR),
    ] {
        let frame = format!("Content-Length: {}\r\n\r\n{text}", text.len());
        stream.write_all(frame.as_bytes()).await.unwrap();
        let answer = read(&mut stream).await;
        assert_eq!(answer["error"]["code"], expected, "{text}");
    }
    client.request::<Status>(Empty {}).unwrap().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn long_values_arrive_short_and_can_be_read_whole() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "demo").await.unwrap();
    let params = RunParams {
        max_cell: Some(15_000),
        show_cell: Some(10),
        ..RunParams::new(session, "select text(20000)")
    };
    let answer = client.request::<Run>(params).unwrap().await.unwrap();
    let result = answer.result.unwrap();
    let rows = RowsParams {
        result,
        offset: 0,
        limit: 1,
    };
    let again = client.request::<Rows>(rows).unwrap().await.unwrap();
    for rows in [answer.rows, again.rows] {
        let Cell::Cut { start, length } = &rows[0][0] else {
            panic!("not cut");
        };
        assert_eq!((start.len(), *length), (10, 20_000));
    }
    let cell = |row, column| {
        let params = CellParams {
            result,
            row,
            column,
        };
        client.request::<GetCell>(params).unwrap()
    };
    let Cell::Cut { start, length } = cell(0, 0).await.unwrap().value else {
        panic!("not cut");
    };
    assert_eq!((start.len(), length), (15_000, 20_000));
    for (row, column) in [(1, 0), (0, 1)] {
        assert_eq!(rpc(cell(row, column).await).code, code::INVALID_PARAMS);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_can_be_exported_in_three_formats() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "demo").await.unwrap();
    let result = async |sql: &str| {
        let params = RunParams {
            show_cell: Some(3),
            ..RunParams::new(session, sql)
        };
        let answer = client.request::<Run>(params).unwrap().await.unwrap();
        answer.result.unwrap()
    };
    let export = async |result, format, offset, limit| {
        let params = ExportParams {
            result,
            format,
            offset,
            limit,
            without_header: offset > 0,
        };
        client.request::<Export>(params).unwrap().await
    };
    let customers = result("select * from customers").await;
    let csv = export(customers, ExportFormat::Csv, 0, None).await.unwrap();
    assert_eq!((csv.rows, csv.cut), (4, 0));
    let lines: Vec<&str> = csv.text.lines().collect();
    assert_eq!(lines[0], "id,name,email,created_at");
    assert_eq!(lines[3], "3,Åsa Öberg,,2026-02-02 11:00:05");
    assert_eq!(lines[4], "4,李 小龙,\"\",2026-03-21 08:30:00");
    let last = export(customers, ExportFormat::Csv, 3, Some(1)).await;
    assert_eq!(last.unwrap().text, format!("{}\n", lines[4]));

    let orders = result("select * from orders").await;
    let insert = export(orders, ExportFormat::Insert, 2, Some(1)).await;
    assert_eq!(
        insert.unwrap().text,
        "insert into shop.orders (id, customer_id, placed_at, shipped, note) values (3, 1, \
         '2026-02-11 18:05:44', true, 'A gift.\nPlease wrap it.');\n"
    );

    let products = result("select * from products").await;
    let exported = export(products, ExportFormat::Json, 0, None).await.unwrap();
    let json: Value = serde_json::from_str(&exported.text).unwrap();
    assert_eq!(json[0]["attributes"]["grams"], 100);
    assert_eq!(json[3]["attributes"], Value::Null);
    // The digits stay as the database has written them.
    assert!(
        exported.text.contains("\"price\": 7.50"),
        "{}",
        exported.text
    );
    let none = export(products, ExportFormat::Json, 9, None).await.unwrap();
    assert_eq!((none.text.as_str(), none.rows), ("[]\n", 0));

    let cut = result("select text(10001)").await;
    assert_eq!(
        export(cut, ExportFormat::Csv, 0, None).await.unwrap().cut,
        1
    );
    let params = RunParams {
        max_rows: Some(1_000_000),
        ..RunParams::new(session, "select rows(500000)")
    };
    let many = client.request::<Run>(params).unwrap().await.unwrap();
    assert_eq!(many.table, None);
    let many = many.result.unwrap();
    let error = rpc(export(many, ExportFormat::Json, 0, None).await);
    assert!(error.message.contains("too much to copy"), "{error}");
    let error = rpc(export(many, ExportFormat::Insert, 0, None).await);
    assert!(
        error.message.contains("don't come from one table"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tree_gets_names_first_and_details_when_it_asks() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let outline = |schema: Option<&str>| {
        let params = OutlineParams {
            connection: "demo".to_owned(),
            refresh: false,
            schema: schema.map(str::to_owned),
        };
        client.request::<Outline>(params).unwrap()
    };
    let whole = outline(None).await.unwrap();
    assert_eq!(whole.server, "Querent demo");
    let shop = &whole.schemas[0];
    assert_eq!((shop.relations.len(), shop.routines.len()), (5, 6));
    assert_eq!(shop.relations[0].row_estimate, Some(4));
    assert!(shop.relations.iter().all(|found| found.columns.is_empty()));
    assert_eq!(outline(Some("shop")).await.unwrap().schemas[0], *shop);
    assert!(outline(Some("nope")).await.unwrap().schemas.is_empty());

    let relation = |name: &str| {
        let params = RelationParams {
            connection: "demo".to_owned(),
            schema: "shop".to_owned(),
            name: name.to_owned(),
        };
        client.request::<GetRelation>(params).unwrap()
    };
    let orders = relation("orders").await.unwrap();
    assert_eq!(orders.select, "select * from shop.orders");
    assert_eq!(orders.relation.columns.len(), 5);
    assert_eq!(orders.relation.foreign_keys.len(), 1);
    let error = rpc(relation("nope").await).database_error().unwrap();
    assert_eq!(error.kind, ErrorKind::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statement_runs_only_in_the_connection_that_its_client_means() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let ask = || async {
        let params = StatementsParams {
            connection: "other".to_owned(),
            text: "delete from orders".to_owned(),
            position: None,
            range: None,
        };
        let request = client.request::<Statements>(params).unwrap();
        request.await.unwrap()
    };
    let open = || async {
        let connection = "other".to_owned();
        let request = client.request::<Open>(OpenParams { connection }).unwrap();
        request.await.unwrap()
    };
    let run = |session: u64, connection: &str, version| {
        let params = RunParams {
            connection: Some(connection.to_owned()),
            version: Some(version),
            ..RunParams::new(session, "select 1")
        };
        client.request::<Run>(params).unwrap()
    };
    let (session, order) = (open().await, ask().await);
    assert_eq!(session.version, order.version);
    assert!(order.statements[0].every_row);
    run(session.session, "other", order.version).await.unwrap();
    let error = rpc(run(session.session, "demo", order.version).await);
    assert_eq!(error.code, code::OUTDATED);
    assert!(error.message.contains("belongs to `other`"), "{error}");

    // The file says something else now. The old session stays, but not for new statements.
    let changed = Profile {
        host: Some("elsewhere.example.com".to_owned()),
        production: true,
        ..engine.store.profiles["other"].clone()
    };
    engine.store.change("other", Some(changed));
    let error = rpc(run(session.session, "other", order.version).await);
    assert_eq!(error.code, code::OUTDATED);
    let now = ask().await;
    assert!(now.rules.production && now.version != order.version);
    let error = rpc(run(session.session, "other", now.version).await);
    assert_eq!(error.code, code::OUTDATED);
    let commit = RunParams::new(session.session, "commit");
    client.request::<Run>(commit).unwrap().await.unwrap();
    let again = open().await;
    run(again.session, "other", now.version).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transaction_ends_as_the_user_has_chosen() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "demo").await.unwrap();
    for how in [TransactionEnd::Commit, TransactionEnd::Rollback] {
        run(&client, session, "begin").await.unwrap();
        let params = EndTransactionParams { session, how };
        let request = client.request::<EndTransaction>(params).unwrap();
        assert_eq!(request.await.unwrap().transaction, TransactionState::Idle);
    }
    let agent = engine.client(ClientKind::Agent).await;
    let session = open(&agent, "demo").await.unwrap();
    let how = TransactionEnd::Commit;
    let params = EndTransactionParams { session, how };
    let error = rpc(agent.request::<EndTransaction>(params).unwrap().await);
    assert_eq!(error.code, code::REFUSED);
}

#[tokio::test(flavor = "multi_thread")]
async fn sorting_makes_a_new_result_while_a_statement_runs() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "demo").await.unwrap();
    let first = run(&client, session, "select rows(1000)").await.unwrap();
    let result = first.result.unwrap();
    // The session is busy for as long as this test needs.
    let busy = client
        .request::<Run>(RunParams::new(session, "select sleep(600)"))
        .unwrap();
    let sort = |result, column, descending| {
        let order = Some(RowOrder { column, descending });
        client.request::<Sort>(SortParams { result, order })
    };
    let sorted = sort(result, 0, true).unwrap().await.unwrap();
    assert_ne!(sorted.result, result);
    assert_eq!((sorted.rows.len(), sorted.row_count), (200, 1000));
    assert_eq!(sorted.rows[0][0], Cell::Text("1000".to_owned()));
    assert_eq!(sorted.rows[1][0], Cell::Text("999".to_owned()));
    let rows = async |result| {
        let params = RowsParams {
            result,
            offset: 999,
            limit: 1,
        };
        client.request::<Rows>(params).unwrap().await.unwrap().rows
    };
    assert_eq!(rows(sorted.result).await[0][0], Cell::Text("1".to_owned()));
    assert_eq!(rows(result).await[0][0], Cell::Text("1000".to_owned()));

    // Back to how they came, also from there.
    let params = SortParams {
        result: sorted.result,
        order: None,
    };
    let back = client.request::<Sort>(params).unwrap().await.unwrap();
    assert_eq!(back.rows, first.rows);

    let error = rpc(sort(result, 2, false).unwrap().await);
    assert_eq!(error.code, code::INVALID_PARAMS);
    let error = rpc(sort(result + 1000, 0, false).unwrap().await);
    assert_eq!(error.code, code::NOT_FOUND);
    busy.cancel();
    rpc(busy.await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_without_all_its_rows_is_not_sorted() {
    let engine = TestEngine::start();
    let client = engine.client(ClientKind::Editor).await;
    let session = open(&client, "demo").await.unwrap();
    let result = run(&client, session, "select rows(5001)").await.unwrap();
    let params = SortParams {
        result: result.result.unwrap(),
        order: Some(RowOrder {
            column: 0,
            descending: true,
        }),
    };
    let error = rpc(client.request::<Sort>(params).unwrap().await);
    assert_eq!(error.code, code::REFUSED);
    assert!(
        error.message.contains("only the first 5000 rows"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sorting_and_filtering_are_not_for_agents() {
    let engine = TestEngine::start();
    let agent = engine.client(ClientKind::Agent).await;
    let session = open(&agent, "demo").await.unwrap();
    let result = run(&agent, session, "select * from orders").await.unwrap();
    let result = result.result.unwrap();
    let params = SortParams {
        result,
        order: None,
    };
    let error = rpc(agent.request::<Sort>(params).unwrap().await);
    assert_eq!(error.code, code::REFUSED);
    let params = CellParams {
        result,
        row: 0,
        column: 0,
    };
    let error = rpc(agent.request::<GetCondition>(params).unwrap().await);
    assert_eq!(error.code, code::REFUSED);
}
