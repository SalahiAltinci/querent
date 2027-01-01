//! What an agent tries at the socket, and what it gets.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};

use common::{Recorder, TestEngine, TestStore, open, rpc, run, usual_store};
use querent_core::{
    AgentAccess, ErrorKind, Login, Profile, Secret,
    catalog::{ObjectKind, ObjectPath},
    demo,
};
use querent_engine::{Options, StartError};
use querent_protocol::{Client, ClientKind, RpcError, code, methods::*};
use tokio::time::{Instant, sleep};

const LONG: Duration = Duration::from_secs(60);

/// A connection to the database that the recorder watches.
fn watched(agents: AgentAccess) -> Profile {
    Profile {
        agents,
        ..usual_store().profiles["other"].clone()
    }
}

fn engine_with(profile: Profile) -> TestEngine {
    let store = TestStore::new([("shop", profile)]);
    TestEngine::with(store, Recorder::default(), LONG)
}

async fn catalog(client: &Client, connection: &str, refresh: bool) -> Result<(), RpcError> {
    let params = CatalogParams {
        connection: connection.to_owned(),
        refresh,
    };
    let answer = client.request::<GetCatalog>(params).unwrap().await;
    answer.map(|_| ()).map_err(|error| rpc::<()>(Err(error)))
}

fn count(engine: &TestEngine, event: &str) -> usize {
    let events = engine.recorder.events();
    events.iter().filter(|found| *found == event).count()
}

fn kind(error: &RpcError) -> ErrorKind {
    error.database_error().unwrap().kind
}

#[tokio::test(flavor = "multi_thread")]
async fn no_way_lets_an_agent_try_a_wrong_password_twice() {
    let engine = engine_with(watched(AgentAccess::Rows));
    engine.recorder.refuses.store(true, Ordering::SeqCst);
    let agent = engine.client(ClientKind::Agent).await;
    let start = |connection: &str| {
        let connection = connection.to_owned();
        agent.request::<Open>(OpenParams { connection }).unwrap()
    };
    // It leaves before the answer is there.
    let first = start("shop");
    engine.recorder.wait_for("refuse").await;
    first.cancel();
    assert_eq!(rpc(first.await).code, code::CANCELLED);
    // All at once, and as another client.
    let waiting: Vec<_> = (0..5).map(|_| start("shop")).collect();
    for answer in waiting {
        assert_eq!(kind(&rpc(answer.await)), ErrorKind::Authentication);
    }
    let other = engine.client(ClientKind::Agent).await;
    rpc(open(&other, "shop").await);
    // The other requests that sign in.
    for refresh in [false, true, true] {
        let error = catalog(&agent, "shop", refresh).await.unwrap_err();
        assert_eq!(kind(&error), ErrorKind::Authentication);
    }
    let object = ObjectPath::new(ObjectKind::Relation, "shop", "orders");
    let connection = "shop".to_owned();
    let params = DefinitionParams { connection, object };
    rpc(agent.request::<Definition>(params).unwrap().await);
    assert_eq!(count(&engine, "refuse"), 1);

    // The user has corrected the password in the database, and it is the one that agents use.
    engine.recorder.refuses.store(false, Ordering::SeqCst);
    rpc(open(&agent, "shop").await);
    let user = engine.client(ClientKind::Cli).await;
    open(&user, "shop").await.unwrap();
    open(&agent, "shop").await.unwrap();
    catalog(&agent, "shop", false).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_password_of_the_user_says_nothing_about_the_one_for_agents() {
    let login = |password: &str| Profile {
        agent_login: Some(Login {
            user: "agent".to_owned(),
            password: Some(Secret::new(password.to_owned())),
        }),
        ..watched(AgentAccess::Rows)
    };
    let engine = engine_with(login("wrong"));
    engine.recorder.refuses.store(true, Ordering::SeqCst);
    let agent = engine.client(ClientKind::Agent).await;
    let error = rpc(open(&agent, "shop").await);
    assert!(error.message.contains("for agents"), "{error}");
    engine.recorder.refuses.store(false, Ordering::SeqCst);
    let user = engine.client(ClientKind::Cli).await;
    open(&user, "shop").await.unwrap();
    assert_eq!(
        kind(&rpc(open(&agent, "shop").await)),
        ErrorKind::Authentication
    );
    // The user tries the login for agents itself, and sees what the server says.
    let test = || {
        let connection = "shop".to_owned();
        let params = OpenParams { connection };
        user.request::<TestAgentLogin>(params).unwrap()
    };
    engine.recorder.refuses.store(true, Ordering::SeqCst);
    let error = rpc(test().await);
    assert_eq!(
        error.database_error().unwrap().message,
        "wrong password",
        "{error}"
    );
    rpc(open(&agent, "shop").await);
    engine.recorder.refuses.store(false, Ordering::SeqCst);
    rpc(open(&agent, "shop").await);
    assert!(test().await.unwrap().exists);
    open(&agent, "shop").await.unwrap();
    engine.store.change("shop", Some(login("right")));
    open(&agent, "shop").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_with_the_same_login_share_a_refusal_but_not_their_names() {
    let names = ["secret", "shop", "copy", "test"];
    let store = TestStore::new(names.map(|name| {
        let agents = match name {
            "secret" => AgentAccess::None,
            _ => AgentAccess::Rows,
        };
        let database = Some(name.to_owned());
        (
            name,
            Profile {
                database,
                ..watched(agents)
            },
        )
    }));
    let engine = TestEngine::with(store, Recorder::default(), LONG);
    engine.recorder.refuses.store(true, Ordering::SeqCst);
    let agent = engine.client(ClientKind::Agent).await;
    for name in ["shop", "copy", "test", "shop"] {
        let error = rpc(open(&agent, name).await);
        assert_eq!(kind(&error), ErrorKind::Authentication);
        let hint = error.database_error().unwrap().hint.unwrap();
        assert!(hint.contains(&format!("test {name}`")), "{hint}");
        let error = catalog(&agent, name, true).await.unwrap_err();
        assert_eq!(kind(&error), ErrorKind::Authentication);
    }
    assert_eq!(count(&engine, "refuse"), 1);
    // Whichever of them the user opens, the login works.
    engine.recorder.refuses.store(false, Ordering::SeqCst);
    let user = engine.client(ClientKind::Cli).await;
    open(&user, "secret").await.unwrap();
    for name in ["shop", "copy", "test"] {
        open(&agent, name).await.unwrap();
        catalog(&agent, name, false).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_does_not_answer_blocks_only_its_own_connections() {
    let slow = Profile {
        database: Some("unreachable".to_owned()),
        host: Some("slow.example.com".to_owned()),
        ..watched(AgentAccess::Rows)
    };
    let store = TestStore::new([("slow", slow), ("shop", watched(AgentAccess::Rows))]);
    let recorder = Recorder {
        silence: Duration::from_secs(5),
        ..Recorder::default()
    };
    let engine = TestEngine::with(store, recorder, LONG);
    let agent = engine.client(ClientKind::Agent).await;
    let started = Instant::now();
    let connection = "slow".to_owned();
    let waiting: Vec<_> = (0..20)
        .map(|_| {
            let connection = connection.clone();
            agent.request::<Open>(OpenParams { connection }).unwrap()
        })
        .collect();
    engine.recorder.wait_for("no answer").await;
    open(&agent, "shop").await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    for answer in waiting {
        assert_eq!(kind(&rpc(answer.await)), ErrorKind::Unreachable);
    }
    // They didn't all wait for a try of their own.
    assert_eq!(count(&engine, "no answer"), 1);
    assert!(started.elapsed() < Duration::from_secs(40));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_that_is_taken_away_ends_the_sessions_of_agents() {
    for change in [
        Some(watched(AgentAccess::Schema)),
        Some(watched(AgentAccess::None)),
        Some(Profile {
            host: Some("other.example.com".to_owned()),
            ..watched(AgentAccess::Rows)
        }),
        None,
    ] {
        let engine = engine_with(watched(AgentAccess::Rows));
        let agent = engine.client(ClientKind::Agent).await;
        let user = engine.client(ClientKind::Cli).await;
        let kept = open(&user, "shop").await.unwrap();
        let read = open(&agent, "shop").await.unwrap();
        let sessions = [read, open(&agent, "shop").await.unwrap()];
        let result = run(&agent, read, "select rows(300)").await.unwrap();
        let rows = RowsParams {
            result: result.result.unwrap(),
            offset: 0,
            limit: 300,
        };
        agent.request::<Rows>(rows).unwrap().await.unwrap();

        engine.store.change("shop", change);
        rpc(agent.request::<Rows>(rows).unwrap().await);
        for session in sessions {
            let error = rpc(run(&agent, session, "select 1").await);
            assert!([code::REFUSED, code::NOT_FOUND].contains(&error.code));
            assert!(!error.message.contains("example.com"), "{error}");
        }
        assert_eq!(count(&engine, "run select 1"), 0);
        // The user may have a transaction open.
        run(&user, kept, "select 1").await.unwrap();
    }
}

/// A plan for the user begins and ends transactions in its session. What an agent runs stays in that
/// of its driver, whatever the agent says about it.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_cannot_have_a_statement_run_as_a_plan() {
    let engine = engine_with(watched(AgentAccess::Rows));
    for how in [PlanKind::Shown, PlanKind::Measured] {
        let asked = |session| RunParams {
            plan: Some(how),
            ..RunParams::new(session, "select rows(3)")
        };
        let agent = engine.client(ClientKind::Agent).await;
        let session = open(&agent, "shop").await.unwrap();
        let result = agent.request::<Run>(asked(session)).unwrap().await;
        let result = result.unwrap();
        assert_eq!((result.row_count, result.plan), (3, None));
        let user = engine.client(ClientKind::Editor).await;
        let session = open(&user, "shop").await.unwrap();
        let result = user.request::<Run>(asked(session)).unwrap().await;
        // For the user, it has to be the plan of something.
        assert!(result.is_err() || result.unwrap().plan.is_some());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_share_a_small_number_of_sessions() {
    let engine = engine_with(watched(AgentAccess::Rows));
    let agents = [
        engine.client(ClientKind::Agent).await,
        engine.client(ClientKind::Agent).await,
    ];
    let mut sessions = Vec::new();
    for number in 0..10 {
        sessions.push(open(&agents[number % 2], "shop").await.unwrap());
    }
    for agent in &agents {
        let error = rpc(open(agent, "shop").await);
        assert_eq!(error.code, code::REFUSED);
        assert!(error.message.contains("10 sessions"), "{error}");
    }
    // The user doesn't notice.
    let user = engine.client(ClientKind::Cli).await;
    open(&user, "shop").await.unwrap();
    let session = sessions[0];
    let close = agents[0].request::<Close>(CloseParams { session }).unwrap();
    close.await.unwrap();
    open(&agents[1], "shop").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_learns_no_host_when_connecting_fails() {
    let engine = engine_with(Profile {
        database: Some("unreachable".to_owned()),
        ..watched(AgentAccess::Rows)
    });
    let user = engine.client(ClientKind::Cli).await;
    let agent = engine.client(ClientKind::Agent).await;
    let error = rpc(open(&user, "shop").await);
    assert!(error.message.contains("db.example.com"), "{error}");
    let errors = [
        rpc(open(&agent, "shop").await),
        catalog(&agent, "shop", false).await.unwrap_err(),
        catalog(&agent, "shop", true).await.unwrap_err(),
    ];
    for error in errors {
        assert_eq!(kind(&error), ErrorKind::Unreachable);
        let text = format!("{error:?}");
        assert!(!text.contains("example.com"), "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_time_of_an_answer_does_not_tell_whether_a_name_exists() {
    let engine = engine_with(watched(AgentAccess::None));
    let agent = engine.client(ClientKind::Agent).await;
    for name in ["shop", "missing", "../wrong"] {
        let started = Instant::now();
        rpc(open(&agent, name).await);
        catalog(&agent, name, false).await.unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(200), "{name}");
    }
    let started = Instant::now();
    let list = agent.request::<Connections>(Empty {}).unwrap();
    assert_eq!(list.await.unwrap().connections, []);
    assert!(started.elapsed() >= Duration::from_millis(100));
}

#[tokio::test(flavor = "multi_thread")]
async fn many_requests_at_once_do_not_tell_whether_a_name_exists() {
    let store = TestStore {
        // As if decrypting kept every processor busy.
        slow: Some(Mutex::new(Duration::from_millis(15))),
        ..TestStore::new([("hidden", watched(AgentAccess::None))])
    };
    let engine = TestEngine::with(store, Recorder::default(), LONG);
    let agent = engine.client(ClientKind::Agent).await;
    let mut times = Vec::new();
    for name in ["hidden", "missing"] {
        let started = Instant::now();
        let requests: Vec<_> = (0..40)
            .map(|_| {
                let connection = name.to_owned();
                agent.request::<Open>(OpenParams { connection }).unwrap()
            })
            .collect();
        for request in requests {
            assert_eq!(rpc(request.await).code, code::NOT_FOUND);
        }
        times.push(started.elapsed());
    }
    let [hidden, missing] = times[..] else {
        unreachable!()
    };
    assert!(hidden < missing * 3 / 2, "{hidden:?} and {missing:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statement_of_an_agent_comes_before_the_end_of_its_session() {
    let engine = engine_with(watched(AgentAccess::Rows));
    let agent = engine.client(ClientKind::Agent).await;
    for _ in 0..20 {
        let session = open(&agent, "shop").await.unwrap();
        let first = agent.request::<Run>(RunParams::new(session, "select 1"));
        let second = agent.request::<Run>(RunParams::new(session, "select 2"));
        let close = agent.request::<Close>(CloseParams { session });
        first.unwrap().await.unwrap();
        second.unwrap().await.unwrap();
        close.unwrap().await.unwrap();
    }
    let events = engine.recorder.events();
    let runs: Vec<_> = events
        .iter()
        .filter(|event| event.starts_with("run "))
        .collect();
    assert_eq!(runs.len(), 40);
    assert!(runs.chunks(2).all(|two| two[0] < two[1]), "{runs:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_cannot_confirm_a_write_on_production() {
    let engine = engine_with(Profile {
        production: true,
        ..watched(AgentAccess::Rows)
    });
    let agent = engine.client(ClientKind::Agent).await;
    let session = open(&agent, "shop").await.unwrap();
    for confirmed in [false, true] {
        let params = RunParams {
            confirmed,
            ..RunParams::new(session, "delete from orders")
        };
        let error = rpc(agent.request::<Run>(params).unwrap().await);
        assert_eq!(error.code, code::REFUSED);
    }
    assert_eq!(count(&engine, "run delete from orders"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_cannot_stop_the_engine_or_open_the_key() {
    let engine = TestEngine::start();
    let agent = engine.client(ClientKind::Agent).await;
    let passphrase = Secret::new(common::PASSPHRASE.to_owned());
    let unlock = agent.request::<Unlock>(UnlockParams { passphrase });
    let stop = agent.request::<Shutdown>(Empty {});
    assert_eq!(rpc(unlock.unwrap().await).code, code::REFUSED);
    assert_eq!(rpc(stop.unwrap().await).code, code::REFUSED);
    sleep(Duration::from_millis(50)).await;
    let status = agent.request::<Status>(Empty {}).unwrap().await.unwrap();
    assert!(status.agent.is_some());
    assert_eq!(status.pid, 0);
    let user = engine.client(ClientKind::Editor).await;
    let status = user.request::<Status>(Empty {}).unwrap().await.unwrap();
    assert_eq!(status.agent, None);
    assert_eq!(status.pid, std::process::id());
}

/// `/usr` isn't writable either, but the engine must not even try.
#[tokio::test]
async fn an_engine_that_believes_its_clients_only_starts_among_temporary_files() {
    for folder in ["/usr/querent", env!("CARGO_MANIFEST_DIR")] {
        let options = Options {
            state_dir: folder.into(),
            store: Arc::new(usual_store()),
            files: None,
            drivers: Vec::new(),
            idle_exit: Duration::ZERO,
            log: false,
            trust_clients: true,
        };
        let error = querent_engine::run(options).await.unwrap_err();
        assert!(matches!(error, StartError::Trusting(_)), "{error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_sees_whether_it_has_a_login_of_its_own() {
    let own = Profile {
        agent_login: Some(Login {
            user: "agent".to_owned(),
            password: None,
        }),
        ..demo::profile()
    };
    let store = TestStore::new([("own", own), ("shared", demo::profile())]);
    let engine = TestEngine::with(store, Recorder::default(), LONG);
    let agent = engine.client(ClientKind::Agent).await;
    let list = agent.request::<Connections>(Empty {}).unwrap();
    let found = list.await.unwrap().connections;
    let logins: Vec<bool> = found.iter().map(|found| found.agent_login).collect();
    assert_eq!(logins, [true, false]);
}
