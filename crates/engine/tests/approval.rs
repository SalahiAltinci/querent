//! Changes that agents ask for, with a stand-in for the window of the system.
#![allow(clippy::unwrap_used)]

mod common;

use std::{path::PathBuf, time::Duration};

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
        loop {
            if let [one] = &self.list().await[..] {
                return one.clone();
            }
            sleep(Duration::from_millis(5)).await;
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.engine.folder.path().join(name)
    }

    /// What the window of the system says.
    async fn window(&self) -> String {
        loop {
            if let Ok(text) = std::fs::read_to_string(self.file("presence.question")) {
                return text;
            }
            sleep(Duration::from_millis(5)).await;
        }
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

    /// What has reached the database.
    fn ran(&self) -> Vec<String> {
        let events = self.engine.recorder.events().into_iter();
        events
            .filter_map(|event| event.strip_prefix("run ").map(str::to_owned))
            .collect()
    }
}

async fn list(user: &Client) -> Vec<ChangeRequest> {
    let params = ChangeRequestsParams { watch: true };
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
        statements: shown.statements.iter().map(|s| s.text.clone()).collect(),
    }
}

fn approve(user: &Client, shown: &ChangeRequest) -> Pending<ApproveChange> {
    user.request::<ApproveChange>(params(shown)).unwrap()
}

const DELETE: &str = "delete from orders where id = 1";

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_change_runs_once_in_a_transaction_of_the_user() {
    let scene = Scene::new(asking()).await;
    let sql = "-- why\ndelete from orders where id = 1;\ninsert into orders values (1); ";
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
    assert_eq!(scene.ran(), [""; 0], "not before the proof");
    scene.answer_window("yes").await;
    let (user, agent) = (user.await.unwrap(), agent.await.unwrap());
    assert_eq!(user.outcome, ChangeOutcome::Done, "{user:?}");
    assert_eq!(user, agent);
    assert_eq!(agent.affected.len(), 2);
    assert_eq!(scene.ran(), ["begin", DELETE, texts[1], "commit"]);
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
            let request = shown.request;
            let refuse = RefuseChangeParams { request };
            let refused = scene.user.request::<RefuseChange>(refuse).unwrap();
            refused.await.unwrap();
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
        if answer != "refuse" {
            // The next window doesn't come right after one that had no good end, and the request
            // goes on waiting.
            let (_agent, shown) = scene.asked(DELETE).await;
            let error = rpc(scene.approve(&shown).await);
            assert!(error.message.contains("seconds"), "{error}");
            assert_eq!(scene.list().await.len(), 1);
            assert!(!scene.has_window());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_was_on_the_screen_can_be_approved() {
    let scene = Scene::new(asking()).await;
    let (_agent, shown) = scene
        .asked("delete from orders where id = 1; drop table a")
        .await;
    let changes: [fn(&mut ApproveChangeParams); 5] = [
        |params| params.statements[0] = "delete from orders where id = 2".to_owned(),
        |params| params.statements[1].push(' '),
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
    let other = loop {
        if let [_, other] = &scene.list().await[..] {
            break other.clone();
        }
        sleep(Duration::from_millis(5)).await;
    };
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
    assert_eq!(scene.ran(), ["begin", DELETE, "commit"]);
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
    let mut scene = Scene::new(asking()).await;
    let (agent, shown) = scene.asked(DELETE).await;
    agent.cancel();
    assert_eq!(rpc(agent.await).code, code::CANCELLED);
    assert_eq!(rpc(scene.approve(&shown).await).code, code::NOT_FOUND);

    let (_agent, shown) = scene.asked(DELETE).await;
    let user = scene.approve(&shown);
    scene.window().await;
    // The process ends.
    scene.agent = scene.engine.client(ClientKind::Agent).await;
    let result = user.await.unwrap();
    assert_eq!(result.outcome, ChangeOutcome::Ended);
    assert!(result.message.contains("The agent has"), "{result:?}");
    assert!(!scene.has_window(), "the window closes");
    assert_eq!(scene.ran(), [""; 0]);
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
async fn a_server_that_goes_away_in_the_middle_leaves_nothing_behind() {
    let scene = Scene::new(asking()).await;
    let sql = "delete from orders; select disconnect(); delete from orders";
    let (agent, shown) = scene.asked(sql).await;
    let user = scene.approve(&shown);
    scene.answer_window("yes").await;
    assert_eq!(user.await.unwrap().outcome, ChangeOutcome::Failed);
    let agent = agent.await.unwrap();
    assert_eq!(agent.failed, Some(1));
    assert_eq!(agent.error.unwrap().kind, ErrorKind::Lost);
    assert_eq!(
        scene.ran(),
        ["begin", "delete from orders", "select disconnect()"]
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
    rpc(answer.await)
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_can_neither_see_nor_decide_about_requests() {
    let scene = Scene::new(asking()).await;
    let (_waiting, shown) = scene.asked(DELETE).await;
    let other = scene.engine.client(ClientKind::Agent).await;
    let watch = ChangeRequestsParams { watch: true };
    let listed = other.request::<ChangeRequests>(watch).unwrap().await;
    assert_eq!(rpc(listed).code, code::REFUSED);
    assert_eq!(rpc(approve(&other, &shown).await).code, code::REFUSED);
    let tried = other.request::<TryApproval>(Empty {}).unwrap().await;
    assert_eq!(rpc(tried).code, code::REFUSED);
    let request = shown.request;
    let refuse = RefuseChangeParams { request };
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
    for (sql, expected) in [
        (
            "delete from orders; commit; drop table a",
            "statement 2 is about the transaction",
        ),
        (
            "begin; delete from orders",
            "statement 1 is about the transaction",
        ),
        ("savepoint a", "about the transaction"),
        (
            "select * from orders; delete from orders",
            "statement 1 only reads",
        ),
        ("-- nothing", "no statement"),
        ("delete from orders\0 where id = 1", "number 0"),
        (&"delete from orders;".repeat(51), "51 statements"),
        (
            &format!("delete from {}", "x".repeat(20_000)),
            "20012 characters",
        ),
    ] {
        let error = refusal(scene.ask(sql)).await;
        assert!(error.message.contains(expected), "{sql:.40}: {error}");
    }
    for reason in [" ", &"x".repeat(501)] {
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
    while scene.list().await.len() < 5 {
        sleep(Duration::from_millis(5)).await;
    }
    let other = scene.engine.client(ClientKind::Agent).await;
    let error = refusal(ask(&other, DELETE)).await;
    assert!(error.message.contains("5 requests are waiting"), "{error}");
    let first = waiting.remove(0);
    first.cancel();
    rpc(first.await);
    let _next = ask(&other, DELETE);
    while scene.list().await.len() < 5 {
        sleep(Duration::from_millis(5)).await;
    }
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
    let error = loop {
        let answer = scene.ask(DELETE);
        tokio::select! {
            answer = answer => break rpc(answer),
            () = sleep(Duration::from_millis(100)) => {}
        }
    };
    assert!(error.message.contains("`querent approve`"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_can_look_at_the_window_without_a_request() {
    let scene = Scene::new(asking()).await;
    let tried = scene.user.request::<TryApproval>(Empty {}).unwrap();
    assert!(scene.window().await.contains("Nothing runs"));
    scene.answer_window("yes").await;
    assert!(tried.await.unwrap().proven);
    let tried = scene.user.request::<TryApproval>(Empty {}).unwrap();
    scene.answer_window("cancel").await;
    assert!(!tried.await.unwrap().proven);
    let tried = scene.user.request::<TryApproval>(Empty {}).unwrap().await;
    assert!(matches!(tried, Err(ClientError::Rpc(_))));
}
