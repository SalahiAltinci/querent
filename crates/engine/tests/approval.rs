//! Changes that agents ask for, with a stand-in for the window of the system.
#![allow(clippy::unwrap_used)]

mod common;

use std::{path::PathBuf, sync::atomic::Ordering, time::Duration};

use common::{Recorder, TestEngine, TestStore, rpc, usual_store};
use querent_core::{Access, AgentAccess, AgentChanges, ErrorKind, Profile};
use querent_protocol::{Client, ClientError, ClientKind, Pending, RpcError, code, methods::*};
use tokio::time::sleep;

const LONG: Duration = Duration::from_secs(60);

/// A connection to the database that the recorder watches, where agents may ask for changes.
fn asking() -> Profile {
    Profile {
        agents: AgentAccess::Rows,
        agent_changes: AgentChanges::Ask,
        ..usual_store().profiles["other"].clone()
    }
}

struct Scene {
    engine: TestEngine,
    user: Client,
    agent: Client,
}

impl Scene {
    async fn new(profile: Profile) -> Self {
        let store = TestStore::new([("shop", profile)]);
        let engine = TestEngine::with(store, Recorder::default(), LONG);
        let user = engine.client(ClientKind::Editor).await;
        let agent = engine.client(ClientKind::Agent).await;
        let scene = Self {
            engine,
            user,
            agent,
        };
        assert_eq!(scene.list().await, []);
        scene
    }

    async fn list(&self) -> Vec<ChangeRequest> {
        list(&self.user).await
    }

    fn ask(&self, sql: &str) -> Pending<RequestChange> {
        ask(&self.agent, sql)
    }

    /// Asks, and returns what the user sees then.
    async fn asked(&self, sql: &str) -> (Pending<RequestChange>, ChangeRequest) {
        let answer = self.ask(sql);
        (answer, self.shown().await)
    }

    /// The only request, once it is there.
    async fn shown(&self) -> ChangeRequest {
        self.until("one request", |found| match found {
            [one] => Some(one.clone()),
            _ => None,
        })
        .await
    }

    /// Looks at the list until it is as expected.
    async fn until<T>(&self, what: &str, look: impl Fn(&[ChangeRequest]) -> Option<T>) -> T {
        in_time(what, async {
            loop {
                if let Some(found) = look(&self.list().await) {
                    return found;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
    }

    async fn is_in(&self, state: ChangeState) {
        self.until(&format!("{state:?}"), |found| {
            found.iter().any(|one| one.state == state).then_some(())
        })
        .await;
    }

    fn file(&self, name: &str) -> PathBuf {
        self.engine.folder.path().join(name)
    }

    /// What the window of the system says.
    async fn window(&self) -> String {
        in_time("the window", async {
            loop {
                if let Ok(text) = std::fs::read_to_string(self.file("presence.question")) {
                    return text;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
    }

    async fn window_is_gone(&self) {
        in_time("the end of the window", async {
            while self.has_window() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    async fn refuse(&self, shown: &ChangeRequest, message: Option<&str>) {
        let params = RefuseChangeParams {
            request: shown.request,
            message: message.map(str::to_owned),
        };
        let refused = self.user.request::<RefuseChange>(params).unwrap();
        refused.await.unwrap();
    }

    async fn answer_window(&self, answer: &str) {
        self.window().await;
        std::fs::write(self.file("presence.answer"), answer).unwrap();
    }

    fn has_window(&self) -> bool {
        self.file("presence.question").exists()
    }

    fn approve(&self, shown: &ChangeRequest) -> Pending<ApproveChange> {
        approve(&self.user, shown)
    }

    /// What has reached the database, apart from the counts before anybody was asked.
    fn ran(&self) -> Vec<String> {
        let events = self.engine.recorder.events().into_iter();
        events
            .filter_map(|event| event.strip_prefix("run ").map(str::to_owned))
            .filter(|sql| !is_count(sql))
            .collect()
    }
}

/// The queries that Querent has made itself, to find the number of rows.
fn is_count(sql: &str) -> bool {
    sql.starts_with("select count(*) from ") || sql.starts_with("select 1 from ")
}

/// So that a test that waits for nothing fails instead of standing still.
async fn in_time<T>(what: &str, work: impl Future<Output = T>) -> T {
    let limit = Duration::from_secs(30);
    match tokio::time::timeout(limit, work).await {
        Ok(found) => found,
        Err(_) => panic!("{what} didn't come"),
    }
}

async fn list(user: &Client) -> Vec<ChangeRequest> {
    let params = ChangeRequestsParams { watch: Some(true) };
    let answer = user.request::<ChangeRequests>(params).unwrap().await;
    answer.unwrap().requests
}

fn ask(agent: &Client, sql: &str) -> Pending<RequestChange> {
    let params = RequestChangeParams {
        connection: "shop".to_owned(),
        sql: sql.to_owned(),
        reason: "it was wrong".to_owned(),
    };
    agent.request::<RequestChange>(params).unwrap()
}

fn params(shown: &ChangeRequest) -> ApproveChangeParams {
    ApproveChangeParams {
        request: shown.request,
        connection: shown.connection.clone(),
        version: shown.version,
        statements: shown
            .statements
            .iter()
            .map(RequestedStatement::seen)
            .collect(),
    }
}

fn approve(user: &Client, shown: &ChangeRequest) -> Pending<ApproveChange> {
    user.request::<ApproveChange>(params(shown)).unwrap()
}

const DELETE: &str = "delete from orders where id = 1";

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_change_runs_once_in_a_transaction_of_the_user() {
    let scene = Scene::new(asking()).await;
    let sql = "delete from orders where id = 1;\ninsert into orders values (1); ";
    let (agent, shown) = scene.asked(sql).await;
    assert_eq!(shown.connection, "shop");
    assert_eq!(shown.reason, "it was wrong");
    assert!(
        shown.agent.contains("calls itself an AI agent"),
        "{shown:?}"
    );
    assert!(shown.login.contains("db.example.com"));
    assert_eq!(shown.undo, Undo::All);
    let texts: Vec<&str> = shown.statements.iter().map(|s| &*s.text).collect();
    assert_eq!(texts, [DELETE, "insert into orders values (1)"]);
    // Until somebody agrees, nothing of it goes to the database.
    assert_eq!(scene.ran(), [""; 0]);

    let user = scene.approve(&shown);
    assert_eq!(scene.window().await, shown.question);
    assert!(shown.question.contains("“shop”") && shown.question.contains(DELETE));
    assert_eq!(
        shown.statements[0].does[0].to_string(),
        "delete rows of “orders”, MAYBE ALL"
    );
    assert_eq!(scene.ran(), [""; 0], "not before the proof");
    scene.answer_window("yes").await;
    let (user, agent) = (user.await.unwrap(), agent.await.unwrap());
    assert_eq!(user.outcome, ChangeOutcome::Done, "{user:?}");
    assert_eq!(user, agent);
    assert_eq!(agent.affected.len(), 2);
    assert_eq!(scene.ran(), ["begin immediate", DELETE, texts[1], "commit"]);
    let events = scene.engine.recorder.events();
    assert!(events.contains(&"connect User".to_owned()));
    assert!(events.contains(&"close Idle".to_owned()), "{events:?}");
    assert_eq!(scene.list().await, []);

    // The same once more, by a user who has seen it or by a program that has kept it.
    assert_eq!(rpc(scene.approve(&shown).await).code, code::NOT_FOUND);
    assert_eq!(scene.ran().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_an_agreement_and_a_proof_nothing_reaches_the_database() {
    let cases = [
        ("refuse", ChangeOutcome::Refused),
        ("cancel", ChangeOutcome::Refused),
        ("no screen", ChangeOutcome::Unproven),
    ];
    for (answer, expected) in cases {
        let scene = Scene::new(asking()).await;
        let (agent, shown) = scene.asked(DELETE).await;
        if answer == "refuse" {
            scene.refuse(&shown, None).await;
        } else {
            let user = scene.approve(&shown);
            scene.answer_window(answer).await;
            assert_eq!(user.await.unwrap().outcome, expected);
        }
        let agent = agent.await.unwrap();
        assert_eq!(agent.outcome, expected);
        assert!(agent.message.contains("othing was run"), "{agent:?}");
        assert_eq!(scene.ran(), [""; 0]);
        assert_eq!(rpc(scene.approve(&shown).await).code, code::NOT_FOUND);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_second_window_in_a_row_without_a_proof_brings_a_pause() {
    let scene = Scene::new(asking()).await;
    let pause = async || {
        let params = ChangeRequestsParams { watch: None };
        let found = scene.user.request::<ChangeRequests>(params).unwrap().await;
        found.unwrap().pause_seconds
    };
    for table in ["a", "b"] {
        assert_eq!(pause().await, 0);
        let (_agent, shown) = scene.asked(&format!("drop table {table}")).await;
        let user = scene.approve(&shown);
        scene.answer_window("cancel").await;
        user.await.unwrap();
    }
    assert!(pause().await > 20);
    let (_agent, shown) = scene.asked("drop table c").await;
    let error = rpc(scene.approve(&shown).await);
    assert!(error.message.contains("seconds"), "{error}");
    assert!(error.data.unwrap()["pauseSeconds"].as_u64().unwrap() > 20);
    // It goes on waiting.
    assert_eq!(scene.shown().await.state, ChangeState::Waiting);
    assert!(!scene.has_window());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_holds_and_three_in_a_row_silence_an_agent_for_a_while() {
    let scene = Scene::new(asking()).await;
    let (agent, shown) = scene.asked("drop table a").await;
    assert_eq!((shown.asked, shown.refused), (1, 0));
    // A word along with it is an answer, after which the agent may ask for something else.
    scene.refuse(&shown, Some(" take b ")).await;
    assert_eq!(agent.await.unwrap().said.unwrap(), "take b");
    // They may have said that it's fine later.
    let (agent, shown) = scene.asked("drop table a").await;
    scene.refuse(&shown, Some("wait a bit")).await;
    agent.await.unwrap();
    for (number, table) in ["b", "c", "d"].into_iter().enumerate() {
        let (_agent, shown) = scene.asked(&format!("drop table {table}")).await;
        let number = u32::try_from(number).unwrap();
        assert_eq!((shown.asked, shown.refused), (number + 3, number + 2));
        scene.refuse(&shown, None).await;
        if number == 0 {
            let error = refusal(scene.ask("DROP  TABLE b")).await;
            assert!(error.message.contains("exactly this"), "{error}");
            assert!(error.message.contains("allow it with `o`"), "{error}");
        }
    }
    let error = refusal(scene.ask("drop table e")).await;
    assert!(error.message.contains("3 requests in a row"), "{error}");
    // Another program of the same agent is no way around it.
    let other = scene.engine.client(ClientKind::Agent).await;
    let error = refusal(ask(&other, "drop table e")).await;
    assert!(error.message.contains("Talk to them"), "{error}");
    // Nor for the user, who can take it back.
    let rests = async || {
        let params = ChangeRequestsParams { watch: None };
        let found = scene.user.request::<ChangeRequests>(params).unwrap().await;
        found.unwrap().resting_seconds
    };
    assert!((500..=600).contains(&rests().await));
    let open = SilenceChangesParams { silent: false };
    let opened = scene.user.request::<SilenceChanges>(open).unwrap().await;
    opened.unwrap();
    assert_eq!(rests().await, 0);
    let (_agent, _) = scene.asked("drop table b").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_can_silence_all_agents() {
    let scene = Scene::new(asking()).await;
    let silence = async |silent| {
        let params = SilenceChangesParams { silent };
        scene
            .user
            .request::<SilenceChanges>(params)
            .unwrap()
            .await
            .unwrap();
    };
    let (agent, _) = scene.asked(DELETE).await;
    silence(true).await;
    assert_eq!(agent.await.unwrap().outcome, ChangeOutcome::Refused);
    let error = refusal(scene.ask("drop table a")).await;
    assert!(
        error.message.contains("doesn't want to be asked"),
        "{error}"
    );
    silence(false).await;
    let (_agent, shown) = scene.asked("drop table a").await;
    assert_eq!(shown.asked, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_sees_when_the_same_has_run_a_moment_ago() {
    let scene = Scene::new(asking()).await;
    let (_agent, shown) = scene.asked(DELETE).await;
    assert_eq!(shown.ran_before, None);
    let user = scene.approve(&shown);
    scene.answer_window("yes").await;
    user.await.unwrap();
    let (_agent, shown) = scene.asked(DELETE).await;
    assert_eq!(shown.ran_before.unwrap().outcome, ChangeOutcome::Done);
    let request = scene.ask("drop table a");
    let other = scene
        .until("the other", |found| found.get(1).cloned())
        .await;
    assert_eq!(other.ran_before, None);
    drop(request);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_was_on_the_screen_can_be_approved() {
    let scene = Scene::new(asking()).await;
    let (_agent, shown) = scene
        .asked("delete from orders where id = 1; drop table a")
        .await;
    let changes: [fn(&mut ApproveChangeParams); 5] = [
        |params| params.statements[0].text = "delete from orders where id = 2".to_owned(),
        |params| params.statements[1].text.push(' '),
        |params| drop(params.statements.pop()),
        |params| params.connection = "other".to_owned(),
        |params| params.version = ProfileVersion(1),
    ];
    for change in changes {
        let mut params = params(&shown);
        change(&mut params);
        let answer = scene.user.request::<ApproveChange>(params).unwrap().await;
        assert_eq!(rpc(answer).code, code::OUTDATED);
    }
    assert!(!scene.has_window());
    assert_eq!(scene.shown().await.request, shown.request);
}

#[tokio::test(flavor = "multi_thread")]
async fn there_is_one_window_at_a_time_and_one_decision_for_each_request() {
    let scene = Scene::new(asking()).await;
    let (first, shown) = scene.asked(DELETE).await;
    let second = scene.ask("drop table a");
    let other = scene
        .until("the other", |found| found.get(1).cloned())
        .await;
    let another_user = scene.engine.client(ClientKind::Cli).await;
    let approved = scene.approve(&shown);
    scene.window().await;
    let error = rpc(approve(&another_user, &shown).await);
    assert_eq!(error.code, code::NOT_FOUND, "{error}");
    let error = rpc(approve(&another_user, &other).await);
    assert!(error.message.contains("already asking"), "{error}");
    scene.answer_window("yes").await;
    assert_eq!(approved.await.unwrap().outcome, ChangeOutcome::Done);
    assert_eq!(first.await.unwrap().outcome, ChangeOutcome::Done);
    // The other one still waits, and has its own proof.
    let approved = approve(&another_user, &other);
    assert!(scene.window().await.contains("drop table a"));
    assert_eq!(scene.ran(), ["begin immediate", DELETE, "commit"]);
    scene.answer_window("yes").await;
    assert_eq!(approved.await.unwrap().outcome, ChangeOutcome::Done);
    assert_eq!(second.await.unwrap().outcome, ChangeOutcome::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_ends_with_the_connection_that_it_was_made_for() {
    let edited = || Profile {
        database: Some("another".to_owned()),
        ..asking()
    };
    let forbidden = || Profile {
        agent_changes: AgentChanges::Never,
        ..asking()
    };
    for change in [Some(edited()), Some(forbidden()), None] {
        // While it waits, without anybody doing anything.
        let scene = Scene::new(asking()).await;
        let (agent, shown) = scene.asked(DELETE).await;
        scene.engine.store.change("shop", change.clone());
        assert_eq!(agent.await.unwrap().outcome, ChangeOutcome::Ended);
        assert_eq!(rpc(scene.approve(&shown).await).code, code::NOT_FOUND);
        // While the window is open.
        let scene = Scene::new(asking()).await;
        let (agent, shown) = scene.asked(DELETE).await;
        let user = scene.approve(&shown);
        scene.window().await;
        scene.engine.store.change("shop", change);
        scene.answer_window("yes").await;
        assert_eq!(user.await.unwrap().outcome, ChangeOutcome::Ended);
        assert_eq!(agent.await.unwrap().outcome, ChangeOutcome::Ended);
        assert_eq!(scene.ran(), [""; 0]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_leaves_takes_its_request_with_it() {
    let scene = Scene::new(asking()).await;
    let (agent, shown) = scene.asked(DELETE).await;
    agent.cancel();
    assert_eq!(rpc(agent.await).code, code::CANCELLED);
    assert_eq!(rpc(scene.approve(&shown).await).code, code::NOT_FOUND);
}

/// Whoever closed it while the user types would get the rest of the password.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_but_the_user_closes_the_window() {
    let ends: [(&str, &str); 4] = [
        ("the agent leaves", "The agent has"),
        ("the user stops it", "The user has stopped it"),
        ("the connection changes", "has been changed"),
        ("the client of the user leaves", ""),
    ];
    for (end, expected) in ends {
        let mut scene = Scene::new(asking()).await;
        let (agent, shown) = scene.asked(DELETE).await;
        let other = scene.engine.client(ClientKind::Editor).await;
        let user = scene.approve(&shown);
        scene.window().await;
        scene.is_in(ChangeState::Window).await;
        match end {
            "the agent leaves" => {
                scene.agent = scene.engine.client(ClientKind::Agent).await;
            }
            "the user stops it" => user.cancel(),
            "the connection changes" => scene.engine.store.change("shop", None),
            _ => scene.user = other,
        }
        // Longer than it takes to notice, and longer than the engine looks at connections.
        sleep(Duration::from_secs(1)).await;
        assert!(scene.has_window(), "{end}");
        // Meanwhile nothing else opens another one.
        let tried = scene.user.request::<TryApproval>(Empty {}).unwrap().await;
        assert!(rpc(tried).message.contains("already asking"), "{end}");
        scene.answer_window("yes").await;
        scene.window_is_gone().await;
        if !expected.is_empty() {
            let result = user.await.unwrap();
            assert_eq!(result.outcome, ChangeOutcome::Ended, "{end}: {result:?}");
            assert!(result.message.contains(expected), "{end}: {result:?}");
            assert!(
                result.message.contains("othing was run"),
                "{end}: {result:?}"
            );
        }
        drop(agent);
        scene
            .until("nothing", |found| found.is_empty().then_some(()))
            .await;
        assert_eq!(scene.ran(), [""; 0], "{end}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_engine_that_is_stopped_waits_for_the_window() {
    let scene = Scene::new(asking()).await;
    let (_agent, shown) = scene.asked(DELETE).await;
    let _user = scene.approve(&shown);
    scene.window().await;
    for (client, is_told) in [(&scene.user, true), (&scene.agent, false)] {
        let status = client.request::<Status>(Empty {}).unwrap().await.unwrap();
        assert_eq!(status.window_open, is_told);
    }
    let other = scene.engine.client(ClientKind::Cli).await;
    let stopped = other.request::<Shutdown>(Empty {}).unwrap().await.unwrap();
    assert!(stopped.window_open);
    // Sessions only get 10 seconds to say goodbye.
    sleep(Duration::from_secs(11)).await;
    assert!(scene.has_window() && !scene.engine.task.is_finished());
    scene.answer_window("yes").await;
    let Scene { engine, .. } = scene;
    in_time("the end of the engine", engine.task)
        .await
        .unwrap()
        .unwrap();
    let events = engine.recorder.events();
    assert!(
        !events
            .iter()
            .filter_map(|event| event.strip_prefix("run "))
            .any(|sql| !is_count(sql)),
        "{events:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_stops_it_while_it_runs_hears_what_became_of_it() {
    for agent_leaves in [true, false] {
        let mut scene = Scene::new(asking()).await;
        let sql = "delete from orders; select sleep(30)";
        let (agent, shown) = scene.asked(sql).await;
        let user = scene.approve(&shown);
        scene.answer_window("yes").await;
        scene.engine.recorder.wait_for("run select sleep(30)").await;
        scene.is_in(ChangeState::Running).await;
        if agent_leaves {
            scene.agent = scene.engine.client(ClientKind::Agent).await;
        } else {
            user.cancel();
        }
        let result = user.await.unwrap();
        assert_eq!(result.outcome, ChangeOutcome::Failed, "{result:?}");
        assert!(result.message.ends_with("Nothing is saved."), "{result:?}");
        assert_eq!(scene.ran().last().unwrap(), "rollback");
        if !agent_leaves {
            let agent = agent.await.unwrap();
            assert!(agent.message.starts_with("The user has stopped it."));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_fails_says_so_before_there_is_a_window() {
    let scene = Scene::new(asking()).await;
    let (agent, shown) = scene.asked(DELETE).await;
    scene.engine.recorder.refuses.store(true, Ordering::SeqCst);
    let user = scene.approve(&shown).await.unwrap();
    assert_eq!(user.outcome, ChangeOutcome::Ended);
    assert!(user.message.contains("no connection"), "{user:?}");
    assert_eq!(user.error.unwrap().message, "wrong password");
    let agent = agent.await.unwrap();
    assert_eq!((agent.outcome, agent.error), (ChangeOutcome::Ended, None));
    assert!(!scene.has_window());
}

/// Of a large database it can come too late for the request and be there for the approval.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_asked_when_the_database_cannot_say_what_the_names_are() {
    let scene = Scene::new(asking()).await;
    let refuses = &scene.engine.recorder.refuses;
    refuses.store(true, Ordering::SeqCst);
    let error = rpc(scene.ask(DELETE).await);
    assert_eq!(error.code, code::REFUSED);
    assert!(error.message.contains("couldn't be asked"), "{error}");
    assert!(!error.message.contains("password"), "{error}");
    assert_eq!(scene.list().await, []);
    refuses.store(false, Ordering::SeqCst);
    let (_agent, shown) = scene.asked(DELETE).await;
    assert!(!shown.statements[0].does[0].maybe_more, "{shown:?}");
}

/// Somebody else gives the table a rule after the agent has asked.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_runs_when_the_words_have_become_wrong() {
    // Before the window opens: then it stays closed.
    let scene = Scene::new(asking()).await;
    let (agent, shown) = scene.asked(DELETE).await;
    let has_rules = &scene.engine.recorder.has_rules;
    has_rules.store(true, Ordering::SeqCst);
    let user = scene.approve(&shown).await.unwrap();
    assert_eq!(user.outcome, ChangeOutcome::Ended);
    assert!(user.message.contains("has changed since"), "{user:?}");
    assert_eq!(agent.await.unwrap().outcome, ChangeOutcome::Ended);
    assert!(!scene.has_window());
    assert_eq!(scene.ran(), [""; 0]);

    // While it is open.
    let scene = Scene::new(asking()).await;
    let (agent, shown) = scene.asked(DELETE).await;
    let user = scene.approve(&shown);
    scene.window().await;
    let has_rules = &scene.engine.recorder.has_rules;
    has_rules.store(true, Ordering::SeqCst);
    scene.answer_window("yes").await;
    let user = user.await.unwrap();
    assert_eq!(user.outcome, ChangeOutcome::Ended);
    assert!(user.message.contains("has changed since"), "{user:?}");
    assert_eq!(agent.await.unwrap().outcome, ChangeOutcome::Ended);
    assert_eq!(scene.ran(), ["begin immediate"]);

    // Asked again, the words are new, and hold.
    let (_agent, shown) = scene.asked(DELETE).await;
    let does = &shown.statements[0].does[0];
    assert!(
        does.maybe_more && does.why[0].contains("has rules"),
        "{does:?}"
    );
    let user = scene.approve(&shown);
    scene.answer_window("yes").await;
    assert_eq!(user.await.unwrap().outcome, ChangeOutcome::Done);
}

/// The one that runs could give the table of the other one a trigger.
#[tokio::test(flavor = "multi_thread")]
async fn no_window_opens_while_another_change_runs_on_the_connection() {
    let scene = Scene::new(asking()).await;
    let (_first, shown) = scene
        .asked("delete from orders where id = 2; select sleep(1)")
        .await;
    let _second = scene.ask(DELETE);
    let other = scene
        .until("the other", |found| found.get(1).cloned())
        .await;
    let first = scene.approve(&shown);
    scene.answer_window("yes").await;
    scene.engine.recorder.wait_for("run select sleep(1)").await;
    let error = rpc(scene.approve(&other).await);
    assert_eq!(error.code, code::REFUSED);
    assert!(
        error.message.contains("another change is running"),
        "{error}"
    );
    assert!(!scene.has_window());
    assert_eq!(first.await.unwrap().outcome, ChangeOutcome::Done);
    // It still waits, and comes now.
    let second = scene.approve(&other);
    scene.answer_window("yes").await;
    assert_eq!(second.await.unwrap().outcome, ChangeOutcome::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_table_is_in_the_catalog_right_after_the_change() {
    let scene = Scene::new(asking()).await;
    let loads = async || {
        let params = CatalogParams {
            connection: "shop".to_owned(),
            refresh: false,
        };
        let catalog = scene.user.request::<GetCatalog>(params).unwrap();
        catalog.await.unwrap();
        let events = scene.engine.recorder.events();
        events.iter().filter(|event| *event == "catalog").count()
    };
    assert_eq!(loads().await, 1);
    for (sql, expected) in [
        ("delete from orders where id = 1", 1),
        // Whoever asks after this change gets the new one.
        ("create table b (c int)", 2),
    ] {
        let (_agent, shown) = scene.asked(sql).await;
        let user = scene.approve(&shown);
        scene.answer_window("yes").await;
        user.await.unwrap();
        assert_eq!(loads().await, expected, "{sql}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_goes_away_in_the_middle_leaves_nothing_behind() {
    let scene = Scene::new(asking()).await;
    let sql = "delete from orders; select disconnect()";
    let (agent, shown) = scene.asked(sql).await;
    let user = scene.approve(&shown);
    scene.answer_window("yes").await;
    assert_eq!(user.await.unwrap().outcome, ChangeOutcome::Failed);
    let agent = agent.await.unwrap();
    assert_eq!(agent.failed, Some(1));
    assert_eq!(agent.error.unwrap().kind, ErrorKind::Lost);
    assert_eq!(
        scene.ran(),
        [
            "begin immediate",
            "delete from orders",
            "select disconnect()"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_shows_no_rows_to_an_agent_that_may_not_see_them() {
    for agents in [AgentAccess::Rows, AgentAccess::Schema] {
        let scene = Scene::new(Profile { agents, ..asking() }).await;
        let sql = "delete from orders; select fail('a secret row', 'a secret notice')";
        let (agent, shown) = scene.asked(sql).await;
        let user = scene.approve(&shown);
        scene.answer_window("yes").await;
        let user = user.await.unwrap();
        let agent = agent.await.unwrap();
        assert_eq!(user.outcome, ChangeOutcome::Failed);
        assert_eq!(user.error.as_ref().unwrap().message, "a secret row");
        assert_eq!(user.notices[0].message, "a secret notice");
        assert_eq!(agent.outcome, ChangeOutcome::Failed);
        let text = format!("{agent:?}");
        assert!(!text.contains("notice\""), "{text}");
        let sees_text = text.contains("a secret row");
        assert_eq!(sees_text, agents == AgentAccess::Rows, "{text}");
        assert_eq!(agent.error.unwrap().code.unwrap(), "P0001");
        assert_eq!(scene.ran().last().unwrap(), "rollback");
    }
}

async fn refusal(answer: Pending<RequestChange>) -> RpcError {
    rpc(in_time("a refusal", answer).await)
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_can_neither_see_nor_decide_about_requests() {
    let scene = Scene::new(asking()).await;
    let (_waiting, shown) = scene.asked(DELETE).await;
    let other = scene.engine.client(ClientKind::Agent).await;
    let watch = ChangeRequestsParams { watch: Some(true) };
    let listed = other.request::<ChangeRequests>(watch).unwrap().await;
    assert_eq!(rpc(listed).code, code::REFUSED);
    assert_eq!(rpc(approve(&other, &shown).await).code, code::REFUSED);
    let tried = other.request::<TryApproval>(Empty {}).unwrap().await;
    assert_eq!(rpc(tried).code, code::REFUSED);
    let request = shown.request;
    let refuse = RefuseChangeParams {
        request,
        message: None,
    };
    let refused = other.request::<RefuseChange>(refuse).unwrap().await;
    assert_eq!(rpc(refused).code, code::REFUSED);
    assert!(!scene.has_window());
    assert_eq!(scene.shown().await.request, request);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_breaks_a_rule_never_reaches_the_user() {
    let with = |change: fn(&mut Profile)| {
        let mut profile = asking();
        change(&mut profile);
        profile
    };
    let rules: [(Profile, &str); 3] = [
        (
            with(|p| p.agent_changes = AgentChanges::Never),
            "doesn't let agents ask",
        ),
        (
            with(|p| p.access = Access::ReadOnly),
            "read-only connection",
        ),
        (
            with(|p| p.agents = AgentAccess::None),
            "no connection named",
        ),
    ];
    for (profile, expected) in rules {
        let scene = Scene::new(profile).await;
        let error = refusal(scene.ask(DELETE)).await;
        assert!(error.message.contains(expected), "{error}");
    }
    let scene = Scene::new(asking()).await;
    // The rest of these rules is tested in `querent-sql`.
    for (sql, expected) in [
        (
            "delete from orders; commit",
            "statement 2: it is about the transaction",
        ),
        ("delete /* one */ from orders", "a comment"),
        (&"delete from orders;".repeat(51), "51 statements"),
        (
            &format!("delete from {}", "x".repeat(20_000)),
            "20012 characters",
        ),
        (
            &format!("delete from orders{}", "\n".repeat(500)),
            "500 lines",
        ),
    ] {
        let error = refusal(scene.ask(sql)).await;
        assert!(error.message.contains(expected), "{sql:.40}: {error}");
    }
    for reason in [" ", &"x".repeat(501), &"x\n".repeat(11)] {
        let params = RequestChangeParams {
            connection: "shop".to_owned(),
            sql: DELETE.to_owned(),
            reason: reason.to_owned(),
        };
        let error = refusal(scene.agent.request::<RequestChange>(params).unwrap()).await;
        assert!(error.message.contains("a reason"), "{error}");
    }
    assert_eq!(scene.list().await, []);
    // The user has no use for it.
    let error = refusal(ask(&scene.user, DELETE)).await;
    assert!(error.message.contains("only agents"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_cannot_pile_up_requests() {
    let scene = Scene::new(asking()).await;
    let mut waiting: Vec<_> = (0..5).map(|_| scene.ask(DELETE)).collect();
    let all = |found: &[ChangeRequest]| (found.len() == 5).then_some(());
    scene.until("all of them", all).await;
    let other = scene.engine.client(ClientKind::Agent).await;
    let error = refusal(ask(&other, DELETE)).await;
    assert!(error.message.contains("5 requests are waiting"), "{error}");
    let first = waiting.remove(0);
    first.cancel();
    rpc(first.await);
    let _next = ask(&other, DELETE);
    let all = |found: &[ChangeRequest]| (found.len() == 5).then_some(());
    scene.until("all of them", all).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_hears_at_once_when_nobody_looks_at_requests() {
    let mut scene = Scene::new(asking()).await;
    let mut news = scene.user.notifications();
    let (agent, _) = scene.asked(DELETE).await;
    assert_eq!(news.recv().await.unwrap(), CHANGE_REQUESTS_CHANGED);
    drop(agent);
    assert_eq!(news.recv().await.unwrap(), CHANGE_REQUESTS_CHANGED);
    scene.user = scene.engine.client(ClientKind::Cli).await;
    // The client before has to be gone first.
    let error = in_time("the refusal", async {
        loop {
            let answer = scene.ask(DELETE);
            tokio::select! {
                answer = answer => break rpc(answer),
                () = sleep(Duration::from_millis(100)) => {}
            }
        }
    })
    .await;
    assert!(error.message.contains("`querent approve`"), "{error}");
    // Somebody who doesn't want to hear of them any more doesn't have to leave for that.
    scene.list().await;
    let (agent, _) = scene.asked(DELETE).await;
    drop(agent);
    let params = ChangeRequestsParams { watch: Some(false) };
    scene
        .user
        .request::<ChangeRequests>(params)
        .unwrap()
        .await
        .unwrap();
    let error = refusal(scene.ask(DELETE)).await;
    assert!(error.message.contains("`querent approve`"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_can_look_at_the_window_without_a_request() {
    let scene = Scene::new(asking()).await;
    let tried = scene.user.request::<TryApproval>(Empty {}).unwrap();
    assert!(scene.window().await.contains("Nothing runs"));
    assert_eq!(scene.list().await, []);
    scene.answer_window("yes").await;
    assert!(tried.await.unwrap().proven);
    for _ in 0..2 {
        let tried = scene.user.request::<TryApproval>(Empty {}).unwrap();
        scene.answer_window("cancel").await;
        assert!(!tried.await.unwrap().proven);
    }
    let tried = scene.user.request::<TryApproval>(Empty {}).unwrap().await;
    assert!(matches!(tried, Err(ClientError::Rpc(_))));
}
