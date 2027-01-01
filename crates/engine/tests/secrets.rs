//! Passwords and passphrases stay out of messages, errors and the log. In a file of its own,
//! because the log belongs to the whole process.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::{PASSPHRASE, PASSWORD, Recorder, TestEngine, open, run, usual_store};
use querent_core::{AgentAccess, AgentChanges, Profile};
use querent_protocol::{ClientKind, FrameReader, encode, methods::*};
use serde_json::json;
use tokio::io::AsyncWriteExt;

#[tokio::test(flavor = "multi_thread")]
async fn no_answer_and_no_log_contains_a_secret() {
    let mut store = usual_store();
    let unreachable = Profile {
        database: Some("unreachable".to_owned()),
        ..store.profiles["other"].clone()
    };
    store.profiles.insert("unreachable".to_owned(), unreachable);
    store
        .locked
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let engine = TestEngine::with_log(store, Recorder::default(), Duration::from_secs(60), true);

    let mut stream = engine.stream().await;
    let wrong = format!("wrong {PASSPHRASE}");
    let messages = [
        json!({"method": "initialize", "params": {}}),
        json!({"method": "querent/unlock", "params": {"passphrase": wrong}}),
        // Mistakes that a careless error message would quote.
        json!({"method": "querent/unlock", "params": {"passphrase": [PASSPHRASE]}}),
        json!({"method": "querent/unlock", "params": PASSPHRASE}),
        json!({"method": "querent/unlock", "params": {"passphrase": PASSPHRASE}}),
        json!({"method": "querent/connections"}),
        json!({"method": "querent/status"}),
        json!({"method": "querent/open", "params": {"connection": "unreachable"}}),
        json!({"method": "querent/open", "params": {"connection": "other"}}),
        json!({"method": "querent/catalog", "params": {"connection": "other"}}),
        json!({"method": "querent/catalog", "params": {"connection": "unreachable"}}),
    ];
    let mut answers = String::new();
    for (id, mut message) in messages.into_iter().enumerate() {
        message["id"] = json!(id);
        stream.write_all(&encode(&message).unwrap()).await.unwrap();
        let frame = FrameReader::new(&mut stream).next().await;
        answers += std::str::from_utf8(&frame.unwrap().unwrap()).unwrap();
        answers.push('\n');
    }
    assert!(
        answers.contains("no answer from db.example.com"),
        "{answers}"
    );
    let garbage = format!("Content-Length: {}\r\n\r\n{PASSPHRASE}", PASSPHRASE.len());
    stream.write_all(garbage.as_bytes()).await.unwrap();
    let frame = FrameReader::new(&mut stream).next().await;
    answers += std::str::from_utf8(&frame.unwrap().unwrap()).unwrap();

    let client = engine.client(ClientKind::Cli).await;
    let session = open(&client, "other").await.unwrap();
    for sql in ["select 'secret-row'", "select fail('secret-row')", "panic"] {
        // Whether it works doesn't matter here.
        let _ = run(&client, session, sql).await;
    }

    // What an agent asks for, from its question to the end.
    let asking = Profile {
        agents: AgentAccess::Rows,
        agent_changes: AgentChanges::Ask,
        ..engine.store.profiles["other"].clone()
    };
    engine.store.change("other", Some(asking));
    let watch = ChangeRequestsParams { watch: Some(true) };
    client
        .request::<ChangeRequests>(watch)
        .unwrap()
        .await
        .unwrap();
    let agent = engine.client(ClientKind::Agent).await;
    let params = RequestChangeParams {
        connection: "other".to_owned(),
        sql: "delete from orders where note = 'secret-row'".to_owned(),
        reason: "secret-row".to_owned(),
    };
    let asked = agent.request::<RequestChange>(params).unwrap();
    let mut shown = None;
    for _ in 0..1000 {
        let look = ChangeRequestsParams::default();
        let found = client
            .request::<ChangeRequests>(look)
            .unwrap()
            .await
            .unwrap();
        shown = found.requests.into_iter().next();
        if shown.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let shown = shown.unwrap();
    let params = ApproveChangeParams {
        request: shown.request,
        connection: shown.connection,
        version: shown.version,
        statements: shown
            .statements
            .iter()
            .map(RequestedStatement::seen)
            .collect(),
    };
    let approved = client.request::<ApproveChange>(params).unwrap();
    let question = engine.folder.path().join("presence.question");
    for _ in 0..1000 {
        if question.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    std::fs::write(engine.folder.path().join("presence.answer"), "yes").unwrap();
    assert_eq!(approved.await.unwrap().outcome, ChangeOutcome::Done);
    asked.await.unwrap();

    let log = std::fs::read_to_string(engine.folder.path().join("engine.log")).unwrap();
    assert!(log.contains("a part of the engine crashed"), "{log}");
    assert!(log.contains("change decided"), "{log}");
    for secret in [PASSWORD, PASSPHRASE] {
        assert!(!answers.contains(secret), "{answers}");
        assert!(!log.contains(secret), "{log}");
    }
    assert!(!log.contains("secret-row"), "{log}");
    assert!(!log.contains("db.example.com"), "{log}");
}
